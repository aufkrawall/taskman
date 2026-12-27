//! The few Linux system calls the backend needs beyond `std` and `rustix`,
//! behind functions that check their inputs.
//!
//! `rustix` covers most of the kernel interface without `unsafe`; call it
//! directly. What is here is either a small convenience over it or a call it
//! does not have.

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags};
use rustix::fs::Timespec;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};
use rustix::process::{Pid, PidfdFlags};

/// A process or thread id as the kernel takes it. Zero, which most calls read
/// as "the caller", is refused like any other id that cannot exist.
pub(crate) fn pid(id: u32) -> io::Result<Pid> {
    i32::try_from(id)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))
}

/// `poll`. `None` waits forever; `Ok(0)` is a timeout.
pub(crate) fn poll(descriptors: &mut [PollFd<'_>], timeout: Option<Duration>) -> io::Result<usize> {
    // A wait too long for the kernel's type is as good as forever.
    let timeout = timeout.and_then(|timeout| Timespec::try_from(timeout).ok());
    Ok(rustix::event::poll(descriptors, timeout.as_ref())?)
}

/// Wait for `events` on one descriptor. No flags mean the time ran out.
pub(crate) fn wait(fd: impl AsFd, events: PollFlags, timeout: Duration) -> io::Result<PollFlags> {
    let mut polled = [PollFd::new(&fd, events)];
    poll(&mut polled, Some(timeout))?;
    Ok(polled[0].revents())
}

/// A descriptor that becomes readable when the process exits. `None` where the
/// kernel or a seccomp profile refuses it.
pub(crate) fn exit_descriptor(process: u32) -> Option<OwnedFd> {
    rustix::process::pidfd_open(pid(process).ok()?, PidfdFlags::empty()).ok()
}

/// Time since boot, including time asleep.
pub(crate) fn time_since_boot() -> Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    Duration::try_from(now).unwrap_or_default()
}

/// Who is at the other end of a Unix socket, as the kernel recorded it.
pub(crate) struct Peer {
    /// Zero when the peer's PID namespace is not visible from here.
    pub(crate) pid: libc::pid_t,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
}

/// `SO_PEERCRED`. Not rustix's: that one stores the pid in a type for which
/// zero is undefined behavior, and the kernel does report zero.
pub(crate) fn peer(stream: &UnixStream) -> io::Result<Peer> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the pointer and the length describe `credentials`, three plain
    // numbers.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete Unix peer credentials",
        ));
    }
    Ok(Peer {
        pid: credentials.pid,
        uid: credentials.uid,
        gid: credentials.gid,
    })
}

/// Send bytes with one descriptor attached.
pub(crate) fn send_with_fd(
    socket: &UnixStream,
    bytes: &[u8],
    fd: BorrowedFd<'_>,
) -> io::Result<usize> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [fd];
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(io::Error::other("no room for the attached descriptor"));
    }
    Ok(rustix::net::sendmsg(
        socket,
        &[IoSlice::new(bytes)],
        &mut control,
        SendFlags::empty(),
    )?)
}

/// Receive bytes and at most one attached descriptor. More of them, or control
/// data that did not fit, is an error, and every descriptor is closed.
pub(crate) fn recv_with_fd(
    socket: &UnixStream,
    bytes: &mut [u8],
) -> io::Result<(usize, Option<OwnedFd>)> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = rustix::io::retry_on_intr(|| {
        rustix::net::recvmsg(
            socket,
            &mut [IoSliceMut::new(bytes)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        )
    })?;
    let mut fds: Vec<OwnedFd> = Vec::new();
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(attached) = message {
            fds.extend(attached);
        }
    }
    if received.flags.contains(ReturnFlags::CTRUNC) || fds.len() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected SCM_RIGHTS control data",
        ));
    }
    Ok((received.bytes, fds.pop()))
}

/// Change the CPU scheduling policy of a thread, with priority zero.
pub(crate) fn set_scheduler(thread: u32, policy: libc::c_int) -> io::Result<()> {
    // The kernel's own `struct sched_param`: the priority and nothing else.
    let priority: libc::c_int = 0;
    // SAFETY: the pointer is to that structure and outlives the call. The
    // system call itself, because musl's wrapper only ever returns ENOSYS.
    let result = unsafe {
        libc::syscall(
            libc::SYS_sched_setscheduler,
            pid(thread)?.as_raw_pid() as libc::c_long,
            policy as libc::c_long,
            &raw const priority,
        )
    };
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Change the I/O priority of a thread.
pub(crate) fn set_io_priority(thread: u32, priority: libc::c_long) -> io::Result<()> {
    const IOPRIO_WHO_PROCESS: libc::c_long = 1;
    // SAFETY: takes numbers only.
    let result = unsafe {
        libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS,
            pid(thread)?.as_raw_pid() as libc::c_long,
            priority,
        )
    };
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Memory shared with the kernel, which may write to it at any time.
///
/// That rules out references into it, so there are none: positions are read and
/// written as atomics, and everything else is copied out. Every offset is
/// checked against the mapping.
pub(crate) struct SharedMemory {
    base: NonNull<u8>,
    len: usize,
    writable: bool,
}

// SAFETY: the mapping belongs to this value and can be used from any thread.
unsafe impl Send for SharedMemory {}

impl SharedMemory {
    /// Map `len` bytes of `fd` from `offset`, both multiples of the page size.
    pub(crate) fn map(
        fd: impl AsFd,
        offset: usize,
        len: usize,
        writable: bool,
    ) -> io::Result<Self> {
        use rustix::mm::{MapFlags, ProtFlags};
        let access = if writable {
            ProtFlags::READ | ProtFlags::WRITE
        } else {
            ProtFlags::READ
        };
        // SAFETY: a new mapping at an address of the kernel's choice, which
        // touches no existing memory.
        let base = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                access,
                MapFlags::SHARED,
                fd,
                offset as u64,
            )
        }?;
        Self::own(base, len, writable)
    }

    /// Zeroed memory of this process, to play the kernel's part in tests.
    #[cfg(test)]
    pub(crate) fn private(len: usize) -> Self {
        use rustix::mm::{MapFlags, ProtFlags};
        // SAFETY: as in `map`.
        let base = unsafe {
            rustix::mm::mmap_anonymous(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::PRIVATE,
            )
        }
        .expect("anonymous mapping");
        Self::own(base, len, true).expect("mapping address")
    }

    fn own(base: *mut std::ffi::c_void, len: usize, writable: bool) -> io::Result<Self> {
        let base = NonNull::new(base.cast()).ok_or(io::ErrorKind::AddrNotAvailable)?;
        Ok(Self {
            base,
            len,
            writable,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The address of `size` bytes at `offset`, which must lie in the mapping.
    fn at(&self, offset: usize, size: usize) -> *mut u8 {
        assert!(
            offset.checked_add(size).is_some_and(|end| end <= self.len),
            "{size} bytes at {offset} are outside a mapping of {}",
            self.len
        );
        // SAFETY: the offset is inside the mapping, as just checked.
        unsafe { self.base.as_ptr().add(offset) }
    }

    /// Read a number the kernel publishes. What it wrote before is visible
    /// afterwards.
    pub(crate) fn load(&self, offset: usize) -> u64 {
        assert!(offset.is_multiple_of(align_of::<AtomicU64>()));
        // SAFETY: mapped and, as mappings start at a page, aligned.
        unsafe { AtomicU64::from_ptr(self.at(offset, 8).cast()) }.load(Ordering::Acquire)
    }

    /// [`Self::load`] for 32 bits.
    pub(crate) fn load_u32(&self, offset: usize) -> u32 {
        assert!(offset.is_multiple_of(align_of::<AtomicU32>()));
        // SAFETY: as above.
        unsafe { AtomicU32::from_ptr(self.at(offset, 4).cast()) }.load(Ordering::Acquire)
    }

    /// Publish a number to the kernel, after everything read before.
    pub(crate) fn store(&self, offset: usize, value: u64) {
        assert!(self.writable && offset.is_multiple_of(align_of::<AtomicU64>()));
        // SAFETY: as above, and the mapping is writable.
        unsafe { AtomicU64::from_ptr(self.at(offset, 8).cast()) }.store(value, Ordering::Release);
    }

    /// Copy bytes out. The caller's protocol with the kernel says that they are
    /// complete; if that is wrong, the values are wrong and nothing else.
    pub(crate) fn read(&self, offset: usize, out: &mut [u8]) {
        // SAFETY: the source is mapped for that length, and `out` is memory of
        // this process, so they do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.at(offset, out.len()).cast_const(),
                out.as_mut_ptr(),
                out.len(),
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn write(&self, offset: usize, bytes: &[u8]) {
        assert!(self.writable);
        // SAFETY: as in `read`, with the roles exchanged.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.at(offset, bytes.len()),
                bytes.len(),
            );
        }
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // SAFETY: mapped by `map` with this length, and nothing refers to it.
        let _ = unsafe { rustix::mm::munmap(self.base.as_ptr().cast(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn shared_memory_reads_back_what_was_written() {
        let memory = SharedMemory::private(rustix::param::page_size());
        memory.store(8, 0x0102_0304_0506_0708);
        assert_eq!(memory.load(8), 0x0102_0304_0506_0708);
        let mut bytes = [0u8; 8];
        memory.read(8, &mut bytes);
        assert_eq!(u64::from_ne_bytes(bytes), 0x0102_0304_0506_0708);
    }

    #[test]
    #[should_panic(expected = "outside a mapping")]
    fn shared_memory_refuses_to_read_past_its_end() {
        let memory = SharedMemory::private(rustix::param::page_size());
        memory.read(memory.len() - 4, &mut [0; 8]);
    }

    #[test]
    #[should_panic(expected = "outside a mapping")]
    fn shared_memory_refuses_an_offset_that_wraps() {
        SharedMemory::private(rustix::param::page_size()).read(usize::MAX - 3, &mut [0; 8]);
    }

    #[test]
    fn one_descriptor_travels_and_two_are_refused() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let (mut far, near) = UnixStream::pair().unwrap();
        assert_eq!(send_with_fd(&sender, b"data", near.as_fd()).unwrap(), 4);
        let mut bytes = [0u8; 4];
        let (count, fd) = recv_with_fd(&receiver, &mut bytes).unwrap();
        assert_eq!((count, &bytes), (4, b"data"));
        let received = UnixStream::from(fd.expect("the descriptor"));

        // Two at once: refused, and neither copy stays open, so the other end
        // sees the connection close once the originals are gone.
        let fds = [near.as_fd(), received.as_fd()];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        rustix::net::sendmsg(
            &sender,
            &[IoSlice::new(b"more")],
            &mut control,
            SendFlags::empty(),
        )
        .unwrap();
        assert!(recv_with_fd(&receiver, &mut bytes).is_err());
        drop((near, received));
        far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(far.read(&mut bytes).unwrap(), 0);
    }

    #[test]
    fn a_peer_is_this_process() {
        let (_one, other) = UnixStream::pair().unwrap();
        let peer = peer(&other).unwrap();
        assert_eq!(peer.pid as u32, std::process::id());
        assert_eq!(peer.uid, rustix::process::getuid().as_raw());
        assert_eq!(peer.gid, rustix::process::getgid().as_raw());
    }

    #[test]
    fn a_wait_reports_readiness_and_time_running_out() {
        let (one, mut other) = UnixStream::pair().unwrap();
        let timeout = Duration::from_millis(1);
        assert!(wait(&one, PollFlags::IN, timeout).unwrap().is_empty());
        std::io::Write::write_all(&mut other, b"x").unwrap();
        let ready = wait(&one, PollFlags::IN, Duration::from_secs(5)).unwrap();
        assert!(ready.contains(PollFlags::IN));
    }

    #[test]
    fn ids_that_mean_the_caller_are_refused() {
        assert!(pid(0).is_err());
        assert!(pid(u32::MAX).is_err());
        assert_eq!(pid(std::process::id()).unwrap(), rustix::process::getpid());
    }
}
