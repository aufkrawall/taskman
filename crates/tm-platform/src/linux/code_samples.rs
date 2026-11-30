//! Sampled instruction-pointer attribution for Linux, per exact process.
//!
//! `perf_event_open` gives the kernel's own sampler: one software event per
//! thread of the target process (`PERF_COUNT_SW_CPU_CLOCK`), whose samples
//! carry the interrupted instruction pointer. The samples arrive through a
//! shared ring buffer owned by each event, so no eBPF program and no kernel
//! tracepoint is involved.
//!
//! One event per thread instead of one inheriting process-wide event is not a
//! preference: the kernel refuses `mmap` of a ring belonging to an event with
//! `inherit` set (`EINVAL`), and a ring is the only way to read samples
//! without polling a counter.
//!
//! These are execution samples, not thread-origin evidence: a library can have
//! no threads of its own and still appear here. Nothing is symbolized — the
//! instruction pointer is only mapped to the file its page belongs to, exactly
//! like the Windows system-profile path.
//!
//! Two honest limits are part of the contract:
//!
//! * Sampling needs `CAP_PERFMON` (or root) unless the host lowered
//!   `kernel.perf_event_paranoid`. The kernel's refusal is reported as an
//!   error naming the knob, never as a measured zero.
//! * A throttled event (the kernel silenced it for exceeding its limit) makes
//!   the window a lower bound, so its loss count is `None`, not `Some(0)`.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Mutex;
use std::sync::atomic::{Ordering, fence};
use std::time::{Duration, Instant};

use crate::actions::{ProcessModule, ProcessModuleCodeSamples, ProcessModuleCodeWindow};
use tm_core::error::{Result, TmError};

/// Software timer: task CPU time in nanoseconds. Chosen over hardware cycles
/// because it needs no PMU, and over `PERF_COUNT_SW_TASK_CLOCK` because the
/// period then counts scheduled time rather than instructions retired.
const PERF_TYPE_SOFTWARE: u32 = 1;
const PERF_COUNT_SW_CPU_CLOCK: u64 = 0;

const PERF_SAMPLE_IP: u64 = 1 << 0;
const PERF_SAMPLE_TID: u64 = 1 << 1;
const PERF_SAMPLE_TIME: u64 = 1 << 2;

const PERF_ATTR_EXCLUDE_KERNEL: u64 = 1 << 5;
const PERF_ATTR_EXCLUDE_HV: u64 = 1 << 6;
const PERF_ATTR_MMAP: u64 = 1 << 8;
const PERF_FLAG_FD_CLOEXEC: u64 = 1 << 3;

const PERF_RECORD_LOST: u32 = 2;
const PERF_RECORD_THROTTLE: u32 = 5;
const PERF_RECORD_UNTHROTTLE: u32 = 6;
const PERF_RECORD_SAMPLE: u32 = 9;
/// The kernel numbers `PERF_RECORD_LOST_SAMPLES` 13. Number 14 is
/// `PERF_RECORD_SWITCH`, which this decoder must never read as lost samples.
const PERF_RECORD_LOST_SAMPLES: u32 = 13;

const PERF_EVENT_HEADER_BYTES: usize = 8;
const SAMPLE_PAYLOAD_BYTES: usize = 8 + 4 + 4 + 8;

/// ~200 samples per second of CPU time per thread: fine enough to separate a
/// busy render thread's modules, coarse enough not to flood the ring.
const SAMPLE_PERIOD_NS: u64 = 5_000_000;
/// 32 KiB of sample records per thread event. At 200 samples/s that is several
/// seconds of a continuously running thread, well past the 2 s page refresh.
const RING_DATA_PAGES: usize = 8;
/// Bounded so a client asking for many pids cannot grow the service.
const MAX_SESSIONS: usize = 4;
/// Per process. A page refresh must not turn a 5000-thread process into 5000
/// kernel events; the lowest thread ids are sampled and the window reports how
/// many threads it actually covered.
const MAX_THREADS_PER_SESSION: usize = 64;
/// Windows stops its profile session after 30 s idle; the same budget applies
/// to a page the user has walked away from.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// `struct perf_event_attr` up to `PERF_ATTR_SIZE_VER5`. The layout is part of
/// the kernel ABI; `size` tells the kernel how much of it to read, so a newer
/// kernel zero-fills the fields this build does not name.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PerfEventAttr {
    type_: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
    config2: u64,
    branch_sample_type: u64,
    sample_regs_user: u64,
    sample_stack_user: u32,
    clockid: i32,
    sample_regs_intr: u64,
    aux_watermark: u32,
    __reserved_2: u16,
    sample_max_stack: u16,
}

/// The metadata page `perf_event_open` maps before the data pages. Only the
/// ring cursors are read; everything else is the kernel's bookkeeping.
#[repr(C)]
struct PerfMmapPage {
    version: u32,
    compat_version: u32,
    lock: u32,
    index: u32,
    offset: i64,
    time_enabled: u64,
    time_running: u64,
    capabilities: u64,
    pmc_width: u16,
    time_shift: u16,
    time_mult: u32,
    time_offset: u64,
    time_zero: u64,
    size: u32,
    __reserved_1: u32,
    time_cycles: u64,
    time_mask: u64,
    __reserved: [u8; 116 * 8],
    data_head: u64,
    data_tail: u64,
    data_offset: u64,
    data_size: u64,
}

/// The shared ring buffer of one event.
struct RingBuffer {
    base: *mut u8,
    len: usize,
    data_offset: usize,
    data_size: usize,
}

// The pointer is owned by this struct alone and only dereferenced inside the
// session mutex; `Send` lets that mutex carry it between service threads.
unsafe impl Send for RingBuffer {}

impl RingBuffer {
    fn map(fd: RawFd) -> Result<Self> {
        // SAFETY: `sysconf` has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = if page > 0 { page as usize } else { 4096 };
        let data_size = page * RING_DATA_PAGES;
        let len = page + data_size;
        // SAFETY: a fresh anonymous shared mapping of a page-aligned length;
        // the address is checked against MAP_FAILED below.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(TmError::platform(
                "perf mmap",
                format!(
                    "ring buffer of {len} bytes: {}",
                    std::io::Error::last_os_error()
                ),
            ));
        }
        let mut ring = Self {
            base: base.cast::<u8>(),
            len,
            data_offset: page,
            data_size,
        };
        // Kernels before 3.12 do not publish `data_offset`; the classic layout
        // is one metadata page followed by the data pages.
        let published = ring.page().data_offset as usize;
        if published > 0 && published + ring.page().data_size as usize <= len {
            ring.data_offset = published;
            ring.data_size = ring.page().data_size as usize;
        }
        Ok(ring)
    }

    /// Ring over caller-owned memory. Tests build one to decode real records
    /// without any kernel privilege.
    #[cfg(test)]
    fn over_anonymous(page: usize, data_pages: usize) -> Self {
        let data_size = page * data_pages;
        let len = page + data_size;
        // SAFETY: a private anonymous mapping of a page-aligned length.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED, "anonymous ring mapping failed");
        Self {
            base: base.cast::<u8>(),
            len,
            data_offset: page,
            data_size,
        }
    }

    fn page(&self) -> &PerfMmapPage {
        // SAFETY: the mapping starts with one zeroed metadata page.
        unsafe { &*self.base.cast::<PerfMmapPage>() }
    }

    fn head(&self) -> u64 {
        // SAFETY: `data_head` is written by the kernel inside the mapping.
        unsafe { std::ptr::read_volatile(std::ptr::addr_of!(self.page().data_head)) }
    }

    fn tail(&self) -> u64 {
        // SAFETY: `data_tail` is this side's cursor.
        unsafe { std::ptr::read_volatile(std::ptr::addr_of!(self.page().data_tail)) }
    }

    fn store_tail(&self, value: u64) {
        // SAFETY: publishing the consumed cursor is this side's only write.
        unsafe {
            std::ptr::write_volatile(
                std::ptr::addr_of_mut!((*self.base.cast::<PerfMmapPage>()).data_tail),
                value,
            );
        }
    }

    /// Copy `len` bytes starting at ring offset `offset`, wrapping at the end.
    fn copy_out(&self, offset: usize, len: usize, out: &mut [u8]) {
        let start = self.data_offset + offset;
        let first = len.min(self.data_size - offset);
        // SAFETY: `start + first` stays inside the data area by construction,
        // and the destination is a caller slice of `len >= first` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(self.base.add(start), out.as_mut_ptr(), first);
            if first < len {
                // SAFETY: the wrapped remainder is the next `len - first`
                // bytes of the same data area.
                std::ptr::copy_nonoverlapping(
                    self.base.add(self.data_offset),
                    out.as_mut_ptr().add(first),
                    len - first,
                );
            }
        }
    }
}

impl Drop for RingBuffer {
    fn drop(&mut self) {
        // SAFETY: the mapping was created by `mmap` in this module.
        unsafe {
            libc::munmap(self.base.cast(), self.len);
        }
    }
}

/// What one drained window contained.
#[derive(Debug, Default)]
struct WindowCounts {
    seen: u64,
    decoded: u64,
    lost: u64,
    target: u64,
    attributed: u64,
    modules: HashMap<u64, u64>,
    /// The kernel silenced this event during the window, so the counts below
    /// are lower bounds rather than a complete measurement.
    throttled: bool,
}

/// One record the decoder understood.
#[derive(Debug, PartialEq, Eq)]
enum Record {
    Sample {
        pid: u32,
        ip: u64,
    },
    Lost(u64),
    Throttle,
    Unthrottle,
    /// A record this decoder does not need (comm, mmap, fork, exit, ...). It
    /// still counts as seen, exactly like an event ETW handed over.
    Other,
}

fn read_u16(bytes: &[u8]) -> u16 {
    u16::from_ne_bytes([bytes[0], bytes[1]])
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_ne_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

/// Decode one record body (the header is already consumed).
///
/// Returns `None` only for a body too short for its own type: a truncated
/// record is not evidence of anything, so it is dropped and not counted.
fn decode_record(kind: u32, body: &[u8]) -> Option<Record> {
    match kind {
        PERF_RECORD_SAMPLE => {
            if body.len() < SAMPLE_PAYLOAD_BYTES {
                return None;
            }
            // `sample_type` order: IP, TID (pid, tid), TIME.
            let ip = read_u64(body);
            let pid = read_u32(&body[8..]);
            Some(Record::Sample { pid, ip })
        }
        PERF_RECORD_LOST | PERF_RECORD_LOST_SAMPLES => {
            if body.len() < 8 {
                return None;
            }
            // The payload starts with the sample id (0 here) and the count.
            Some(Record::Lost(if body.len() >= 16 {
                read_u64(&body[8..])
            } else {
                read_u64(body)
            }))
        }
        PERF_RECORD_THROTTLE => Some(Record::Throttle),
        PERF_RECORD_UNTHROTTLE => Some(Record::Unthrottle),
        _ => Some(Record::Other),
    }
}

/// The module whose span contains `ip`, as the inventory reports it.
///
/// The inventory is sorted by base address and each span covers its file's
/// contiguous mappings, so the last span starting at or below `ip` is the only
/// candidate.
fn attribute_ip(modules: &[ProcessModule], ip: u64) -> Option<u64> {
    let index = modules.partition_point(|module| module.base_address <= ip);
    let module = modules.get(index.checked_sub(1)?)?;
    (ip - module.base_address < module.size_bytes).then_some(module.base_address)
}

/// Drain every complete record the ring currently holds into `counts`.
fn drain_records(
    ring: &RingBuffer,
    pid: u32,
    modules: &[ProcessModule],
    counts: &mut WindowCounts,
) {
    let mut tail = ring.tail();
    let mut body = vec![0u8; 4096];
    loop {
        let head = ring.head();
        fence(Ordering::Acquire);
        if head <= tail {
            break;
        }
        let available = (head - tail) as usize;
        if available < PERF_EVENT_HEADER_BYTES {
            break;
        }
        let mut header = [0u8; PERF_EVENT_HEADER_BYTES];
        ring.copy_out(
            (tail % ring.data_size as u64) as usize,
            header.len(),
            &mut header,
        );
        let kind = read_u32(&header);
        let size = read_u16(&header[6..]) as usize;
        // A record the kernel is still writing cannot be consumed yet; a
        // nonsensical size is a corrupt ring, which this window must not treat
        // as measured silence, so both stop the drain where it is.
        if size < PERF_EVENT_HEADER_BYTES || size > available || size > ring.data_size {
            break;
        }
        let payload = size - PERF_EVENT_HEADER_BYTES;
        if body.len() < payload {
            body.resize(payload, 0);
        }
        if payload > 0 {
            ring.copy_out(
                ((tail + PERF_EVENT_HEADER_BYTES as u64) % ring.data_size as u64) as usize,
                payload,
                &mut body[..payload],
            );
        }
        counts.seen += 1;
        match decode_record(kind, &body[..payload]) {
            Some(Record::Sample {
                pid: sample_pid,
                ip,
            }) => {
                if sample_pid == pid {
                    counts.decoded += 1;
                    counts.target += 1;
                    if let Some(base) = attribute_ip(modules, ip) {
                        counts.attributed += 1;
                        *counts.modules.entry(base).or_insert(0) += 1;
                    }
                }
            }
            Some(Record::Lost(lost)) => counts.lost = counts.lost.saturating_add(lost),
            Some(Record::Throttle) => counts.throttled = true,
            Some(Record::Unthrottle) => counts.throttled = false,
            Some(Record::Other) | None => {}
        }
        tail += size as u64;
        ring.store_tail(tail);
    }
}
/// One open event for one thread, with the ring the kernel writes into.
///
/// `inherit` is deliberately NOT set: the kernel refuses `mmap` of an
/// inheriting event's ring (`EINVAL`), so coverage of a multi-threaded process
/// comes from one event per thread instead.
struct ThreadEvent {
    /// Kept open for the event's whole life: closing it detaches the event and
    /// the ring would stop receiving samples.
    _event: OwnedFd,
    ring: RingBuffer,
}

impl ThreadEvent {
    fn open(tid: u32) -> Result<Self> {
        let attr = PerfEventAttr {
            type_: PERF_TYPE_SOFTWARE,
            size: std::mem::size_of::<PerfEventAttr>() as u32,
            config: PERF_COUNT_SW_CPU_CLOCK,
            sample_period: SAMPLE_PERIOD_NS,
            sample_type: PERF_SAMPLE_IP | PERF_SAMPLE_TID | PERF_SAMPLE_TIME,
            read_format: 0,
            flags: PERF_ATTR_EXCLUDE_KERNEL | PERF_ATTR_EXCLUDE_HV | PERF_ATTR_MMAP,
            ..PerfEventAttr::default()
        };
        // SAFETY: `attr` is a fully initialized `perf_event_attr` of the size
        // it declares; the remaining arguments are plain integers.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                &attr as *const PerfEventAttr,
                tid as libc::pid_t,
                -1 as libc::c_int,
                -1 as libc::c_int,
                PERF_FLAG_FD_CLOEXEC as libc::c_ulong,
            )
        };
        if fd < 0 {
            return Err(perf_error(tid));
        }
        // SAFETY: `perf_event_open` returned a new descriptor this struct owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
        let ring = RingBuffer::map(fd.as_raw_fd())?;
        Ok(Self { _event: fd, ring })
    }
}

/// The kernel's refusal, with the knob that decides it.
/// The kernel's refusal, with the reason the user could act on.
///
/// `EPERM`/`EACCES` are decided by `kernel.perf_event_paranoid`, so that value
/// travels with the error; a kernel built without perf events answers `ENOSYS`
/// and no setting can help, which the message says instead of pointing at a
/// knob that does not exist.
fn perf_error(tid: u32) -> TmError {
    let error = std::io::Error::last_os_error();
    let hint = match error.raw_os_error() {
        Some(libc::ENOSYS) => " (this kernel has no perf event support)".to_string(),
        Some(libc::EPERM | libc::EACCES) => match perf_event_paranoid() {
            Some(level) => format!(" (kernel.perf_event_paranoid={level})"),
            None => String::new(),
        },
        _ => String::new(),
    };
    TmError::platform("perf_event_open", format!("thread {tid}: {error}{hint}"))
}

fn perf_event_paranoid() -> Option<i64> {
    std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// The thread ids of one process, sorted and bounded.
///
/// A cap keeps a 5000-thread process from turning one page refresh into 5000
/// kernel events; the lowest ids are sampled and `tracked_threads` reports how
/// many were actually covered, so the window never claims more than it has.
fn thread_ids(pid: u32) -> (Vec<u32>, usize) {
    let mut ids = std::fs::read_dir(format!("/proc/{pid}/task"))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    ids.sort_unstable();
    let total = ids.len();
    ids.truncate(MAX_THREADS_PER_SESSION);
    (ids, total)
}

/// One process's sampler: one event per thread of the exact process instance.
struct Session {
    threads: HashMap<u32, ThreadEvent>,
    last_drain: Instant,
    /// Why the newest thread could not be opened, kept so an all-denied
    /// session reports the kernel's reason instead of an empty window.
    last_error: Option<TmError>,
}

impl Session {
    fn open(pid: u32) -> Result<Self> {
        let mut session = Self {
            threads: HashMap::new(),
            last_drain: Instant::now(),
            last_error: None,
        };
        session.refresh_threads(pid);
        if session.threads.is_empty() {
            return Err(session.last_error.take().unwrap_or_else(|| {
                TmError::platform(
                    "module code samples",
                    format!("pid {pid} has no thread that could be sampled"),
                )
            }));
        }
        Ok(session)
    }

    /// Start sampling threads that appeared since the last drain and forget
    /// the ones that are gone. A thread that exits between the directory read
    /// and `perf_event_open` fails with `ESRCH`; that is not an error, only a
    /// thread this window does not cover.
    fn refresh_threads(&mut self, pid: u32) {
        let (ids, total) = thread_ids(pid);
        if total == 0 {
            self.threads.clear();
            return;
        }
        self.threads.retain(|tid, _| ids.contains(tid));
        for tid in ids {
            if self.threads.contains_key(&tid) {
                continue;
            }
            match ThreadEvent::open(tid) {
                Ok(event) => {
                    self.threads.insert(tid, event);
                }
                Err(error) => {
                    if matches!(error, TmError::ProcessNotFound { .. }) {
                        continue;
                    }
                    self.last_error = Some(error);
                }
            }
        }
    }
}

/// Bounded store of per-process sampler sessions.
///
/// The service owns one; the GUI owns one for its broker-less fallback. Every
/// session is keyed by the process creation identity, so a recycled pid can
/// never inherit another process's counts.
#[derive(Default)]
pub(crate) struct LinuxCodeSamples {
    sessions: Mutex<HashMap<(u32, u64), Session>>,
}

/// Drop sessions nothing has asked about for longer than `IDLE_TIMEOUT`.
///
/// A session holds one kernel event per target thread, so a page that was
/// closed must not keep root-owned events attached to someone else's processes.
fn retain_live(sessions: &mut HashMap<(u32, u64), Session>) {
    sessions.retain(|_, session| session.last_drain.elapsed() < IDLE_TIMEOUT);
}

impl LinuxCodeSamples {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Release sessions that have gone idle.
    ///
    /// `drain` reaps as well, but it only runs when a page asks again: without
    /// this the service would hold up to four processes' events until some
    /// unrelated request happened to arrive. The service calls it on a timer.
    pub(crate) fn reap(&self) {
        retain_live(&mut tm_core::sync::lock(&self.sessions));
    }

    /// Drain one window for the exact process `(pid, start_ticks)`.
    ///
    /// `modules` must be the inventory read under the caller's process
    /// bracket: attribution against a module list from another instant could
    /// credit a page to a library that has just been replaced.
    pub(crate) fn drain(
        &self,
        pid: u32,
        start_ticks: u64,
        modules: &[ProcessModule],
    ) -> Result<ProcessModuleCodeWindow> {
        let mut sessions = tm_core::sync::lock(&self.sessions);
        retain_live(&mut sessions);
        let key = (pid, start_ticks);
        if !sessions.contains_key(&key) {
            if sessions.len() >= MAX_SESSIONS
                && let Some(idlest) = sessions
                    .iter()
                    .max_by_key(|(_, session)| session.last_drain.elapsed())
                    .map(|(key, _)| *key)
            {
                sessions.remove(&idlest);
            }
            sessions.insert(key, Session::open(pid)?);
        }
        let Some(session) = sessions.get_mut(&key) else {
            return Err(TmError::platform(
                "module code samples",
                "the sampler session disappeared while it was being drained",
            ));
        };
        session.refresh_threads(pid);
        if session.threads.is_empty() {
            return Err(TmError::ProcessNotFound { pid });
        }
        let mut counts = WindowCounts::default();
        for event in session.threads.values() {
            drain_records(&event.ring, pid, modules, &mut counts);
        }
        let window_ms = session
            .last_drain
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        session.last_drain = Instant::now();

        let mut sampled = counts
            .modules
            .into_iter()
            .map(|(base_address, samples)| ProcessModuleCodeSamples {
                base_address,
                samples,
            })
            .collect::<Vec<_>>();
        sampled.sort_by_key(|entry| entry.base_address);

        Ok(ProcessModuleCodeWindow {
            window_ms,
            events_seen: counts.seen,
            events_decoded: counts.decoded,
            // A throttled event is still lossy after it resumes, so its loss
            // count stays unknown rather than claiming an exact total.
            events_lost: (!counts.throttled).then_some(counts.lost),
            target_samples: counts.target,
            attributed_samples: counts.attributed,
            tracked_threads: session.threads.len().min(u32::MAX as usize) as u32,
            modules: sampled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(base: u64, size: u64) -> ProcessModule {
        ProcessModule {
            name: "lib.so".into(),
            path: "/lib/lib.so".into(),
            base_address: base,
            size_bytes: size,
        }
    }

    #[test]
    fn attribute_ip_matches_only_the_span_that_contains_the_address() {
        let modules = [module(0x1000, 0x1000), module(0x5000, 0x2000)];
        assert_eq!(attribute_ip(&modules, 0x1000), Some(0x1000));
        assert_eq!(attribute_ip(&modules, 0x1fff), Some(0x1000));
        assert_eq!(attribute_ip(&modules, 0x2000), None);
        assert_eq!(attribute_ip(&modules, 0x6abc), Some(0x5000));
        assert_eq!(attribute_ip(&modules, 0x7000), None);
        assert_eq!(attribute_ip(&modules, 0x999), None);
        assert_eq!(attribute_ip(&[], 0x1000), None);
    }

    #[test]
    fn a_single_sample_record_decodes_ip_and_owner() {
        let mut body = [0u8; SAMPLE_PAYLOAD_BYTES];
        body[..8].copy_from_slice(&0x7f_abcd_u64.to_ne_bytes());
        body[8..12].copy_from_slice(&7_u32.to_ne_bytes());
        body[12..16].copy_from_slice(&9_u32.to_ne_bytes());
        body[16..24].copy_from_slice(&123_u64.to_ne_bytes());
        assert_eq!(
            decode_record(PERF_RECORD_SAMPLE, &body),
            Some(Record::Sample {
                pid: 7,
                ip: 0x7f_abcd
            })
        );
        // A truncated sample is not evidence of anything.
        assert_eq!(decode_record(PERF_RECORD_SAMPLE, &body[..16]), None);
    }

    #[test]
    fn lost_throttle_and_foreign_records_are_distinguished() {
        let mut lost = [0u8; 16];
        lost[8..16].copy_from_slice(&42_u64.to_ne_bytes());
        assert_eq!(
            decode_record(PERF_RECORD_LOST, &lost),
            Some(Record::Lost(42))
        );
        assert_eq!(
            decode_record(PERF_RECORD_LOST_SAMPLES, &lost),
            Some(Record::Lost(42))
        );
        assert_eq!(
            decode_record(PERF_RECORD_THROTTLE, &[]),
            Some(Record::Throttle)
        );
        assert_eq!(
            decode_record(PERF_RECORD_UNTHROTTLE, &[]),
            Some(Record::Unthrottle)
        );
        assert_eq!(decode_record(3, &[0u8; 32]), Some(Record::Other));
    }

    /// The kernel's `enum perf_event_type` numbers are ABI. `SWITCH` sits at
    /// 14 and carries a payload this decoder must never read as lost samples;
    /// a wrong constant here silently converts context switches into a loss
    /// count that reduces no window until switch records are enabled.
    #[test]
    fn record_numbers_match_the_kernel_abi() {
        assert_eq!(PERF_RECORD_LOST, 2);
        assert_eq!(PERF_RECORD_THROTTLE, 5);
        assert_eq!(PERF_RECORD_UNTHROTTLE, 6);
        assert_eq!(PERF_RECORD_SAMPLE, 9);
        assert_eq!(PERF_RECORD_LOST_SAMPLES, 13);
        assert_ne!(PERF_RECORD_LOST_SAMPLES, 14);
    }

    /// A page that is closed must lose its sessions without another request:
    /// the service reaps on a timer, and this is the rule it applies.
    #[test]
    fn idle_sessions_are_released_and_recent_ones_stay() {
        let stale = Session {
            threads: HashMap::new(),
            last_drain: Instant::now()
                .checked_sub(IDLE_TIMEOUT + Duration::from_secs(1))
                .expect("monotonic clock is older than the timeout"),
            last_error: None,
        };
        let fresh = Session {
            threads: HashMap::new(),
            last_drain: Instant::now(),
            last_error: None,
        };
        let mut sessions = HashMap::from([((1, 10), stale), ((2, 20), fresh)]);
        retain_live(&mut sessions);
        assert!(!sessions.contains_key(&(1, 10)), "an idle session must go");
        assert!(
            sessions.contains_key(&(2, 20)),
            "a session that was just drained must stay"
        );
    }

    /// A ring the kernel has not written yet must not look like measured
    /// silence, and a wrapped record must decode exactly once.
    #[test]
    fn drain_reads_records_across_the_wrap_and_stops_on_the_cursor() {
        let page = 4096;
        let ring = RingBuffer::over_anonymous(page, 2);
        let modules = [module(0x1000, 0x1000)];
        // One complete record that straddles the end of the two-page data
        // area, written where the kernel would put it: byte `i` of the record
        // lands at ring offset `(tail + i) % data_size`.
        let mut record = Vec::new();
        record.extend_from_slice(&PERF_RECORD_SAMPLE.to_ne_bytes());
        record.extend_from_slice(&0u16.to_ne_bytes());
        record.extend_from_slice(&(32u16).to_ne_bytes());
        record.extend_from_slice(&0x1000u64.to_ne_bytes());
        record.extend_from_slice(&1u32.to_ne_bytes());
        record.extend_from_slice(&1u32.to_ne_bytes());
        record.extend_from_slice(&0u64.to_ne_bytes());
        let tail = (page * 2 - 16) as u64;
        for (index, byte) in record.iter().enumerate() {
            let offset = ((tail + index as u64) % (page * 2) as u64) as usize;
            // SAFETY: every byte lands inside the mapped data area.
            unsafe {
                std::ptr::write(ring.base.add(page + offset), *byte);
            }
        }
        ring.store_tail(tail);
        // SAFETY: `data_head` is this test's own cursor here.
        unsafe {
            std::ptr::write_volatile(
                std::ptr::addr_of_mut!((*ring.base.cast::<PerfMmapPage>()).data_head),
                tail + record.len() as u64,
            );
        }
        let mut counts = WindowCounts::default();
        drain_records(&ring, 1, &modules, &mut counts);
        assert_eq!(counts.seen, 1);
        assert_eq!(counts.decoded, 1);
        assert_eq!(counts.target, 1);
        assert_eq!(counts.attributed, 1);
        assert_eq!(counts.modules.get(&0x1000), Some(&1));
        assert_eq!(ring.tail(), tail + record.len() as u64);
        // Nothing else arrives: the second drain reports an empty window, not
        // a new sample and not an error.
        let mut again = WindowCounts::default();
        drain_records(&ring, 1, &modules, &mut again);
        assert_eq!(again.seen, 0);
        assert_eq!(again.target, 0);
    }

    #[test]
    fn samples_from_another_process_are_seen_but_not_attributed_to_the_target() {
        let page = 4096;
        let ring = RingBuffer::over_anonymous(page, 1);
        let modules = [module(0x1000, 0x1000)];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&PERF_RECORD_SAMPLE.to_ne_bytes());
        bytes.extend_from_slice(&0u16.to_ne_bytes());
        bytes.extend_from_slice(&(32u16).to_ne_bytes());
        bytes.extend_from_slice(&0x1000u64.to_ne_bytes());
        bytes.extend_from_slice(&77u32.to_ne_bytes());
        bytes.extend_from_slice(&78u32.to_ne_bytes());
        bytes.extend_from_slice(&0u64.to_ne_bytes());
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ring.base.add(page), bytes.len());
            std::ptr::write_volatile(
                std::ptr::addr_of_mut!((*ring.base.cast::<PerfMmapPage>()).data_head),
                bytes.len() as u64,
            );
        }
        let mut counts = WindowCounts::default();
        drain_records(&ring, 1, &modules, &mut counts);
        assert_eq!(counts.seen, 1);
        assert_eq!(counts.decoded, 0);
        assert_eq!(counts.target, 0);
        assert_eq!(counts.attributed, 0);
    }

    /// The mapping page layout is kernel ABI, and reading the wrong offset
    /// would decode the ring as permanently empty.
    #[test]
    fn mmap_page_cursors_live_where_the_kernel_puts_them() {
        assert_eq!(std::mem::size_of::<PerfMmapPage>(), 1056);
        assert_eq!(std::mem::offset_of!(PerfMmapPage, data_head), 1024);
        assert_eq!(std::mem::offset_of!(PerfMmapPage, data_tail), 1032);
        assert_eq!(std::mem::offset_of!(PerfMmapPage, data_offset), 1040);
        assert_eq!(std::mem::offset_of!(PerfMmapPage, data_size), 1048);
        assert_eq!(std::mem::size_of::<PerfEventAttr>(), 112);
    }

    /// Needs `CAP_PERFMON` or root for another process; for itself it needs a
    /// permissive `kernel.perf_event_paranoid`. Run manually:
    /// `cargo test -p tm-platform -- --ignored sample_own_process`.
    #[test]
    #[ignore = "requires CAP_PERFMON/root or a permissive kernel.perf_event_paranoid"]
    fn sample_own_process_attributes_its_own_code() {
        let pid = std::process::id();
        let start = crate::linux::read_proc_start_ticks(pid).expect("own start ticks");
        let modules = crate::linux::process_modules::list_process_modules(pid).expect("own maps");
        let sampler = LinuxCodeSamples::new();
        // One 5 ms sample period means a single short window can legitimately
        // be empty; the test accumulates what several windows actually saw.
        let mut seen = 0;
        let mut target = 0;
        let mut attributed = 0;
        let mut tracked = 0;
        let mut modules_seen: Vec<u64> = Vec::new();
        let mut lost = Some(0);
        // Burn CPU for a moment so the software clock actually triggers.
        let until = Instant::now() + Duration::from_millis(400);
        while Instant::now() < until {
            let mut value = 0u64;
            for _ in 0..200_000 {
                value = value.wrapping_mul(6364136223846793005).wrapping_add(1);
            }
            std::hint::black_box(value);
            let window = sampler
                .drain(pid, start.max(0) as u64, &modules)
                .expect("own sample window");
            seen += window.events_seen;
            target += window.target_samples;
            attributed += window.attributed_samples;
            tracked = tracked.max(window.tracked_threads);
            modules_seen.extend(window.modules.iter().map(|entry| entry.base_address));
            lost = match (lost, window.events_lost) {
                (Some(total), Some(window_lost)) => Some(total + window_lost),
                _ => None,
            };
        }
        assert!(tracked >= 1, "the process's own threads must be known");
        assert!(
            seen > 0 && target > 0,
            "no samples arrived for the sampling process: seen {seen}, target {target}"
        );
        assert!(
            attributed > 0,
            "samples did not resolve to a mapped module: seen {seen}, target {target}"
        );
        assert!(!modules_seen.is_empty());
        assert_eq!(lost, Some(0), "the test ring must not have lost samples");
    }
}
