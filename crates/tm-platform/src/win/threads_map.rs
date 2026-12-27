//! One-shot thread snapshot: thread id -> owning process id.

use std::collections::HashMap;

/// Thread id -> owning process id for every thread in the system.
///
/// Seeds the per-process disk trace: every thread that already exists when a
/// trace starts predates its ThreadStart event, and the threads that do the
/// most disk I/O on a machine are exactly the long-lived ones.
pub fn thread_owners() -> HashMap<u32, u32> {
    match super::win32::handle::threads() {
        Ok(threads) => threads
            .iter()
            .map(|entry| (entry.th32ThreadID, entry.th32OwnerProcessID))
            .collect(),
        Err(error) => {
            tracing::debug!(%error, "CreateToolhelp32Snapshot(thread owners) failed");
            HashMap::new()
        }
    }
}
