//! Per-process TCP throughput from `NETLINK_SOCK_DIAG` and socket ownership.
//!
//! The decoding and the per-socket accountant live in the platform-neutral
//! [`crate::linux_net_accounting`]; this module owns the netlink socket and
//! the `/proc/<pid>/fd` walk that joins a socket inode to its process.
//!
//! A connection that stayed on this machine is not part of that accounting:
//! [`crate::linux_net_accounting::is_loopback_pair`] drops it while decoding,
//! so a local client/server pair is charged to neither end (Windows drops the
//! same traffic). A listening socket has no remote end, and a client bound to
//! a loopback address that talks to a remote server keeps its bytes.
//!
//! Ownership is cached: the descriptor walk only runs when a socket carrying
//! traffic has an inode no known process holds (a new connection), so a steady
//! state costs two netlink dumps per tick and no procfs walk at all. A socket
//! whose owner a walk could not find (a root daemon's, without the core service)
//! is looked for again on a growing interval, not on every tick it moves bytes.

use super::process_connections::process_socket_inodes;
use crate::linux_net_accounting::{self as accounting, TcpAccountant, TcpSocket};
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

/// Delay before a failed owner lookup is repeated, doubled per failure. The
/// first one is short because a descriptor can appear just after the dump.
const OWNER_RETRY_FIRST: Duration = Duration::from_secs(2);
const OWNER_RETRY_MAX: Duration = Duration::from_secs(60);

/// A dump that does not finish within this long is abandoned for the tick.
const RECV_TIMEOUT_US: u32 = 500_000;

/// Bytes each process received and sent in the last window.
pub(super) type Window = HashMap<u32, (u64, u64)>;

/// Unfinished per-process network sample waiting on optional privileged socket
/// ownership for processes whose `/proc/<pid>/fd` the GUI cannot list.
pub(super) struct PendingSample {
    per_pid: Window,
    unowned_deltas: Vec<accounting::SocketDelta>,
    /// Inodes whose owner is worth asking the core service for this tick.
    pub(super) unowned: Vec<u64>,
}

/// Sockets no process could be found for, and when to look again.
#[derive(Default)]
struct OwnerBackoff {
    /// Socket inode → failed lookups so far and the next one's earliest time.
    failures: HashMap<u64, (u32, Instant)>,
}

impl OwnerBackoff {
    fn due(&self, inode: u64, now: Instant) -> bool {
        self.failures
            .get(&inode)
            .is_none_or(|&(_, retry_at)| now >= retry_at)
    }

    fn failed(&mut self, inode: u64, now: Instant) {
        let (count, retry_at) = self.failures.entry(inode).or_insert((0, now));
        let delay = OWNER_RETRY_FIRST.saturating_mul(1 << (*count).min(5));
        *retry_at = now + delay.min(OWNER_RETRY_MAX);
        *count = count.saturating_add(1);
    }
}

#[derive(Default)]
pub(super) struct ProcessNet {
    accountant: TcpAccountant,
    /// Socket inode → owning pid, from the last descriptor walk.
    owners: HashMap<u64, u32>,
    backoff: OwnerBackoff,
    sequence: u32,
    failure_logged: bool,
}

impl ProcessNet {
    /// Start a window by dumping TCP sockets and attributing against cached and
    /// locally listable `/proc/<pid>/fd` entries. Returns `None` on the first
    /// dump or when `sock_diag` failed.
    pub(super) fn begin_sample(&mut self, live_pids: &HashSet<u32>) -> Option<PendingSample> {
        let sockets = match self.dump() {
            Ok(sockets) => sockets,
            Err(error) => {
                if !std::mem::replace(&mut self.failure_logged, true) {
                    tracing::warn!(%error, "sock_diag TCP dump failed; per-process network is unavailable");
                }
                self.accountant.forget();
                return None;
            }
        };
        let deltas = self.accountant.window(&sockets)?;
        let (mut per_pid, mut unowned) = accounting::attribute(&deltas, &self.owners);
        let now = Instant::now();
        unowned.retain(|&inode| self.backoff.due(inode, now));
        if unowned.is_empty() {
            return Some(PendingSample {
                per_pid,
                unowned_deltas: Vec::new(),
                unowned: Vec::new(),
            });
        }

        self.rescan_local_owners(live_pids, &sockets);
        let unowned_set: HashSet<u64> = unowned.into_iter().collect();
        let late_deltas: Vec<_> = deltas
            .iter()
            .filter(|delta| unowned_set.contains(&delta.inode))
            .copied()
            .collect();
        let (found, still_unowned) = accounting::attribute(&late_deltas, &self.owners);
        for (pid, (received, sent)) in found {
            let slot = per_pid.entry(pid).or_default();
            slot.0 = slot.0.saturating_add(received);
            slot.1 = slot.1.saturating_add(sent);
        }
        let still_set: HashSet<u64> = still_unowned.into_iter().collect();
        let unowned_deltas: Vec<_> = late_deltas
            .into_iter()
            .filter(|delta| still_set.contains(&delta.inode))
            .collect();
        let mut remaining: Vec<u64> = still_set.into_iter().collect();
        remaining.sort_unstable();
        Some(PendingSample {
            per_pid,
            unowned_deltas,
            unowned: remaining,
        })
    }

    /// Incorporate privileged socket ownership resolved by the core service
    /// and complete the window's attribution.
    pub(super) fn finish_sample(
        &mut self,
        mut pending: PendingSample,
        broker_owners: &[(u64, u32)],
    ) -> Window {
        for &(inode, pid) in broker_owners {
            self.owners.entry(inode).or_insert(pid);
        }
        let now = Instant::now();
        for inode in &pending.unowned {
            if self.owners.contains_key(inode) {
                self.backoff.failures.remove(inode);
            } else {
                self.backoff.failed(*inode, now);
            }
        }
        if broker_owners.is_empty() || pending.unowned_deltas.is_empty() {
            return pending.per_pid;
        }
        let (found, _) = accounting::attribute(&pending.unowned_deltas, &self.owners);
        for (pid, (received, sent)) in found {
            let slot = pending.per_pid.entry(pid).or_default();
            slot.0 = slot.0.saturating_add(received);
            slot.1 = slot.1.saturating_add(sent);
        }
        pending.per_pid
    }

    /// Stop measuring: the next sample starts a fresh window.
    pub(super) fn forget(&mut self) {
        self.accountant.forget();
        self.owners.clear();
        self.backoff.failures.clear();
    }

    /// Re-learn which locally readable process holds each live TCP socket,
    /// while retaining still-live cached entries (including privileged owners).
    fn rescan_local_owners(&mut self, live_pids: &HashSet<u32>, sockets: &[TcpSocket]) {
        let wanted: HashSet<u64> = sockets.iter().map(|socket| socket.inode).collect();
        self.owners
            .retain(|inode, pid| wanted.contains(inode) && live_pids.contains(pid));
        self.backoff
            .failures
            .retain(|inode, _| wanted.contains(inode));
        let mut pids: Vec<u32> = live_pids.iter().copied().collect();
        // Lowest pid first, so a socket inherited across fork is attributed
        // deterministically (to the parent that normally created it).
        pids.sort_unstable();
        for pid in pids {
            let Ok(inodes) = process_socket_inodes(pid) else {
                continue;
            };
            for inode in inodes {
                if wanted.contains(&inode) {
                    self.owners.entry(inode).or_insert(pid);
                }
            }
        }
    }

    fn dump(&mut self) -> std::io::Result<Vec<TcpSocket>> {
        let socket = open_sock_diag()?;
        let mut sockets = Vec::new();
        for family in [libc::AF_INET as u8, libc::AF_INET6 as u8] {
            self.sequence = self.sequence.wrapping_add(1);
            let request = accounting::tcp_dump_request(family, self.sequence);
            // SAFETY: `socket` is a live netlink socket and `request` a fully
            // initialized buffer of the length passed.
            let sent = unsafe {
                libc::send(
                    socket.as_raw_fd(),
                    request.as_ptr().cast(),
                    request.len(),
                    0,
                )
            };
            if sent < 0 {
                return Err(std::io::Error::last_os_error());
            }
            receive_dump(&socket, &mut sockets)?;
        }
        Ok(sockets)
    }
}

fn open_sock_diag() -> std::io::Result<OwnedFd> {
    // SAFETY: no pointer arguments; returns an owned descriptor or -1.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh descriptor owned by nobody else.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    let timeout = libc::timeval {
        tv_sec: 0,
        // The field's type differs between C libraries.
        tv_usec: RECV_TIMEOUT_US as _,
    };
    // SAFETY: `timeout` is a valid `timeval` for the duration of the call.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&timeout as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
    if set < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(socket)
}

fn receive_dump(socket: &OwnedFd, out: &mut Vec<TcpSocket>) -> std::io::Result<()> {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        // SAFETY: `buffer` is writable for its whole length.
        let received = unsafe {
            libc::recv(
                socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        if received < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if received == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "sock_diag closed the dump early",
            ));
        }
        let chunk = accounting::decode_dump(&buffer[..received as usize]);
        out.extend(chunk.sockets);
        if let Some(code) = chunk.error {
            return Err(std::io::Error::from_raw_os_error(-code));
        }
        if chunk.done {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A root daemon's connection is never found without the core service. One
    /// such busy socket used to walk every process' descriptors on every tick.
    #[test]
    fn an_owner_that_was_not_found_is_looked_for_ever_less_often() {
        let start = Instant::now();
        let mut backoff = OwnerBackoff::default();
        assert!(backoff.due(7, start), "a new socket is looked up at once");
        let mut now = start;
        let mut delays = Vec::new();
        for _ in 0..8 {
            backoff.failed(7, now);
            assert!(!backoff.due(7, now));
            let retry_at = backoff.failures[&7].1;
            assert!(backoff.due(7, retry_at));
            delays.push((retry_at - now).as_secs());
            now = retry_at;
        }
        assert_eq!(delays, [2, 4, 8, 16, 32, 60, 60, 60]);
        assert!(backoff.due(8, start), "other sockets are unaffected");
    }

    /// Failed lookups are recorded and successful ones forgotten, whichever side
    /// answered.
    #[test]
    fn a_finished_sample_records_which_owners_stayed_unknown() {
        let mut net = ProcessNet::default();
        let delta = |inode| accounting::SocketDelta {
            inode,
            sent: 1,
            received: 2,
        };
        let pending = PendingSample {
            per_pid: Window::new(),
            unowned_deltas: vec![delta(10), delta(11)],
            unowned: vec![10, 11],
        };
        let window = net.finish_sample(pending, &[(10, 99)]);
        assert_eq!(window.get(&99), Some(&(2, 1)));
        let now = Instant::now();
        assert!(net.backoff.due(10, now));
        assert!(!net.backoff.due(11, now));
    }
}
