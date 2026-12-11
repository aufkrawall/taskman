//! Time-based CPU load accounting (global, per-core, per-process).
//!
//! Everything here is derived from raw OS time accumulators obtained with
//! `NtQuerySystemInformation` and differenced over our own monotonic
//! sampling window:
//!
//! * global/per-core: `SystemProcessorPerformanceInformation` gives
//!   idle/kernel/user accumulators per logical CPU. The kernel accumulator
//!   *includes* idle time, so busy = (kernel − idle) + user and
//!   total = kernel + user.
//! * per-process: `SystemProcessInformation` returns every process'
//!   user/kernel accumulators (plus creation time) in a single syscall.
//!
//! Because all values are plain fractions of wall-clock time, the result is
//! completely independent of CPU frequency: boost clocks, park/unpark,
//! power schemes and driver games do not move it.
//!
//! Which Task Manager metric this matches (2026 status):
//! Since the 2025 Task Manager update, the Processes, Performance and Users
//! pages use the standardized TIME-BASED CPU workload this module computes.
//! The older frequency-weighted "% Processor Utility" no longer drives those
//! pages; it survives only as the optional **CPU Utility** column in the
//! Details tab. So this accountant is directionally aligned with CURRENT
//! Task Manager semantics. A separate legacy utility provider (frequency /
//! performance-state aware) is planned as an explicit second metric so both
//! can be offered side by side — do NOT rewrite this calculation to imitate
//! utility (it would silently break current-parity).
//!
//! Semantics produced here:
//! * global/per-core ∈ [0, 100] = fraction of time not in the idle thread.
//! * per-process ∈ [0, 100] = process' CPU-time delta divided by the whole
//!   machine's time capacity in the window ("share of total capacity",
//!   TM Processes/Details style).
//!
//! Attribution completeness: the per-core accumulators see ALL busy time,
//! but the process table only contains processes alive at sample time.
//! Two gaps are closed here so busy work is never left unidentified:
//! * Processes born inside the window are credited their full accumulated
//!   time since creation (which for them is exactly in-window time).
//! * Everything not chargeable to a live process — CPU of processes that
//!   terminated during the window (compilers, scripts, installers churn
//!   through whole generations per tick), plus kernel DPC/ISR servicing —
//!   is reported as `unattributed_pct` together with the image names of
//!   the processes that exited, so the UI can render honest pseudo-rows
//!   ("Terminated processes", "System interrupts") instead of silently
//!   dropping the load.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation, SystemProcessorPerformanceInformation,
};
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows::Win32::System::WindowsProgramming::{
    SYSTEM_PROCESS_INFORMATION, SYSTEM_THREAD_INFORMATION,
};

/// Deltas over windows shorter than this are dominated by quantization and
/// scheduling-accounting delay (process times are updated at context-switch
/// granularity), so we resync and keep the previous values instead.
const MIN_WINDOW_S: f64 = 0.12;

/// How old the cached kernel process table may be before its ABSENCE of a pid
/// stops being evidence of termination. Comfortably above the sampler's tick
/// so an ordinary tick always judges from a table queried moments earlier,
/// and short enough that a genuinely dead process is evicted on the next tick.
const PROC_TABLE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(5);

/// Hard cap for the process-table buffer growth (typical systems need
/// well under 1 MiB; hundreds of processes ≈ a few hundred KiB).
const MAX_BUFFER_BYTES: usize = 64 * 1024 * 1024;

const STATUS_SUCCESS: i32 = 0;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;

/// Per-logical-CPU raw time accumulators in 100 ns units (`kernel` includes idle).
#[derive(Debug, Clone, Copy)]
struct CoreRaw {
    idle: i64,
    kernel: i64,
    user: i64,
    /// DPC + interrupt servicing time (also inside `kernel`), from the 48 B
    /// record's `DpcTime`/`InterruptTime`; `None` for the 24 B layout.
    servicing: Option<i64>,
}

/// Per-process raw time accumulators in 100 ns units.
#[derive(Debug, Clone)]
struct ProcRaw {
    /// Creation time as reported by the kernel; guards against PID reuse.
    create_time: i64,
    kernel: i64,
    user: i64,
    /// Process base priority. The kernel reports it for EVERY process,
    /// including the protected ones no handle can be opened for.
    base_priority: i32,
    /// Terminal-services session the process runs in. Reported by the kernel
    /// for EVERY process, including the protected ones `OpenProcess` refuses
    /// — which is what makes session 0 identifiable without a handle.
    session_id: u32,
    handle_count: u32,
    thread_count: u32,
    working_set: u64,
    working_set_private: u64,
    peak_working_set: u64,
    commit: u64,
    /// Image base name from the kernel table (empty when unparseable).
    /// Remembered for processes that exit so their CPU churn can be named.
    name: Box<str>,
    /// InheritedFromUniqueProcessId recorded at process creation.
    parent_pid: u32,
    /// Hard page faults since process start — faults served from DISK.
    /// `None` when the record was too short to carry the field.
    hard_faults: Option<u64>,
    /// Read + write + other I/O operation counts since process start.
    io_ops: Option<u64>,
    /// `ReadTransferCount` / `WriteTransferCount` / `OtherTransferCount` since process start.
    io_read_bytes: Option<u64>,
    io_write_bytes: Option<u64>,
    io_other_bytes: Option<u64>,
    io_read_ops: Option<u64>,
    io_write_ops: Option<u64>,
    io_other_ops: Option<u64>,
}

/// One process row from the newest handle-free `SystemProcessInformation` table.
///
/// Used by the Windows sampler to enumerate processes without `sysinfo` opening
/// and retaining `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ` handles to every
/// process on the machine.
#[derive(Debug, Clone)]
pub struct KernelProcessRow {
    pub pid: u32,
    pub name: String,
    pub parent_pid: Option<u32>,
    pub start_epoch_s: Option<i64>,
    pub thread_count: u32,
    pub working_set: u64,
    pub working_set_private: u64,
    pub peak_working_set: u64,
    pub commit: u64,
    pub suspended: bool,
    pub io_read_total: Option<u64>,
    pub io_write_total: Option<u64>,
    pub io_other_total: Option<u64>,
    pub io_read_ops: Option<u64>,
    pub io_write_ops: Option<u64>,
    pub io_other_ops: Option<u64>,
}

/// Per-process load for one sampling window.
///
/// CPU plus the two disk-pressure rates, because all three come out of the
/// SAME kernel table: reading them here costs nothing beyond a few more
/// offsets, while a separate PDH/`GetProcessIoCounters` path would add a
/// per-process query per tick and would still miss the protected processes
/// no handle can be opened for.
#[derive(Debug, Clone, Copy)]
pub struct ProcCpu {
    /// Share of total machine capacity in [0, 100].
    pub pct: f32,
    /// Absolute user+kernel time since process start, 100 ns units.
    pub total_time_100ns: u64,
    /// I/O operations per second over this window (read + write + other).
    pub io_ops_per_s: Option<f64>,
    /// Hard page faults per second over this window.
    pub hard_faults_per_s: Option<f64>,
    /// I/O bytes per second over this window, read and written.
    pub io_read_bps: Option<f64>,
    pub io_write_bps: Option<f64>,
    /// Cumulative I/O bytes since process start.
    pub io_read_total: Option<u64>,
    pub io_write_total: Option<u64>,
    /// Inter-process/other I/O rate and total (ioctl, device control, named pipes, ALPC).
    pub io_other_bps: Option<f64>,
    pub io_other_total: Option<u64>,
    pub io_read_ops: Option<u64>,
    pub io_write_ops: Option<u64>,
    pub io_other_ops: Option<u64>,
    pub io_read_bytes_delta: Option<u64>,
    pub io_write_bytes_delta: Option<u64>,
    pub io_other_bytes_delta: Option<u64>,
    pub io_read_ops_delta: Option<u64>,
    pub io_write_ops_delta: Option<u64>,
    pub io_other_ops_delta: Option<u64>,
}

/// One executable image observed among the processes that terminated
/// during the sampling window.
#[derive(Debug, Clone)]
pub struct ExitedImage {
    pub name: String,
    pub count: u32,
}

/// One consistent CPU-load sample.
pub struct LoadSample {
    /// Average busy ratio across logical CPUs in [0, 100].
    pub global_pct: f32,
    /// Busy ratio per logical CPU in [0, 100], index == processor number.
    pub per_core_pct: Vec<f32>,
    /// Kernel-mode busy share per logical CPU in [0, 100] (the "kernel
    /// times" overlay; kernel includes idle so only the non-idle part is
    /// counted). Same length as `per_core_pct`.
    pub per_core_kernel_pct: Vec<f32>,
    /// Average kernel-mode busy share across CPUs [0, 100].
    pub global_kernel_pct: f32,
    /// Per-process values; PIDs absent here were not seen or are new.
    pub procs: HashMap<u32, ProcCpu>,
    /// Busy time in the window that could not be charged to any live
    /// process (terminated processes, DPC/ISR servicing, accounting
    /// residue), as share of total capacity in [0, 100].
    pub unattributed_pct: f32,
    /// DPC + interrupt servicing — Task Manager's "System interrupts" — as
    /// share of total capacity, from the SAME per-core records and window as
    /// `unattributed_pct`, so the split between the two never mixes windows.
    /// `None` when the records do not carry the servicing fields.
    pub interrupt_pct: Option<f32>,
    /// Number of processes that terminated during the window.
    pub exited_count: u32,
    /// Most frequently exited images (deduped, highest count first).
    pub exited_images: Vec<ExitedImage>,
}

struct PrevSample {
    at: Instant,
    cores: Vec<CoreRaw>,
    procs: HashMap<u32, ProcRaw>,
}

/// Stateful accountant; call [`sample`](Self::sample) once per tick.
pub struct CpuLoadAccountant {
    prev: Option<PrevSample>,
    proc_buf: Vec<u8>,
    core_buf: Vec<u8>,
    /// Suspended processes from the newest successful kernel table, keyed by
    /// PID and creation time so PID reuse cannot inherit stale state.
    suspended: HashMap<u32, i64>,
    /// Whether the most recent `sample()` call refreshed the kernel process
    /// table (`SystemProcessInformation`). `false` before the first sample or
    /// whenever the kernel query failed, so callers never silently serve a
    /// stale cached process list.
    last_proc_table_fresh: bool,
}

impl Default for CpuLoadAccountant {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuLoadAccountant {
    pub fn new() -> Self {
        Self {
            prev: None,
            // Typical desktop: ~300 processes * ~600 B + headroom.
            proc_buf: vec![0u8; 512 * 1024],
            // Generous for up to 640 logical processors (24 B each).
            core_buf: vec![0u8; 16 * 1024],
            suspended: HashMap::new(),
            last_proc_table_fresh: false,
        }
    }

    /// Whether the most recent [`sample`](Self::sample) call successfully
    /// refreshed the kernel process table.
    pub fn last_process_table_fresh(&self) -> bool {
        self.last_proc_table_fresh
    }

    /// Whether the newest native process table (from `NtQuerySystemInformation(SystemProcessInformation)`)
    /// contains this exact process identity.
    ///
    /// The NT kernel process table is the authoritative source for live processes on Windows
    /// (matching Windows Task Manager). If a process is absent from this table, it has
    /// terminated in the kernel, even if user-mode handle retention (by other apps or
    /// Toolhelp snapshots) temporarily keeps the `EPROCESS` executive object allocated.
    ///
    /// Absence only proves termination while the table is CURRENT. A failed
    /// `NtQuerySystemInformation` leaves the previous table in place, and every
    /// process created after it would be missing from it through no fault of its
    /// own — so a stale table answers "live" rather than evicting the innocent.
    pub fn is_process_live(&self, pid: u32, start_epoch_s: Option<i64>) -> bool {
        let Some(prev) = self.prev.as_ref() else {
            return true;
        };
        if prev.at.elapsed() > PROC_TABLE_MAX_AGE {
            return true;
        }
        let Some(raw) = prev.procs.get(&pid) else {
            return false;
        };
        matches_start_epoch(start_epoch_s, raw.create_time)
    }

    /// Process base priority from the newest native process table.
    ///
    /// The kernel reports this for EVERY process, including the protected
    /// ones that refuse `OpenProcess` — which makes it the only priority
    /// source that covers System, Registry, csrss and PPL services. Read from
    /// the retained raw table rather than from [`LoadSample`] on purpose: a
    /// load sample needs two ticks to exist, and the priority must be right
    /// on the FIRST snapshot the UI ever shows.
    ///
    /// Identity-guarded like [`Self::is_suspended`]: a recycled PID must not
    /// inherit the dead process's priority. Skew of up to 1 second is tolerated
    /// to accommodate rounding differences between sysinfo and the kernel table.
    pub fn base_priority(&self, pid: u32, start_epoch_s: Option<i64>) -> Option<i32> {
        let raw = self.prev.as_ref()?.procs.get(&pid)?;
        if !matches_start_epoch(start_epoch_s, raw.create_time) {
            return None;
        }
        Some(raw.base_priority)
    }

    /// Terminal-services session id from the newest native process table.
    ///
    /// `ProcessIdInformation`/`OpenProcess` answer this only for processes a
    /// handle can be opened for; the kernel table answers it for all of them,
    /// which is what lets a protected session-0 process still be attributed
    /// to a system account. Identity-guarded like [`Self::base_priority`].
    pub fn session_id_of(&self, pid: u32, start_epoch_s: Option<i64>) -> Option<u32> {
        let raw = self.prev.as_ref()?.procs.get(&pid)?;
        if !matches_start_epoch(start_epoch_s, raw.create_time) {
            return None;
        }
        Some(raw.session_id)
    }

    /// InheritedFromUniqueProcessId (parent PID recorded at creation) from the
    /// newest native kernel process table.
    ///
    /// Every Windows process has this recorded by the kernel; handle-based queries
    /// return nothing for elevated/protected processes, whereas the kernel table
    /// answers for all processes. Identity-guarded like [`Self::base_priority`].
    #[cfg(test)]
    pub fn parent_pid_of(&self, pid: u32, start_epoch_s: Option<i64>) -> Option<u32> {
        let raw = self.prev.as_ref()?.procs.get(&pid)?;
        if !matches_start_epoch(start_epoch_s, raw.create_time) {
            return None;
        }
        (raw.parent_pid > 0).then_some(raw.parent_pid)
    }

    /// Process working set (in bytes) from the newest native process table.
    #[cfg(test)]
    pub fn working_set_of(&self, pid: u32, start_epoch_s: Option<i64>) -> Option<u64> {
        let raw = self.prev.as_ref()?.procs.get(&pid)?;
        if !matches_start_epoch(start_epoch_s, raw.create_time) {
            return None;
        }
        Some(raw.working_set)
    }

    /// Process handle count from the newest native process table.
    pub fn handle_count_of(&self, pid: u32, start_epoch_s: Option<i64>) -> Option<u32> {
        let raw = self.prev.as_ref()?.procs.get(&pid)?;
        if !matches_start_epoch(start_epoch_s, raw.create_time) {
            return None;
        }
        Some(raw.handle_count)
    }

    /// Process thread count from the newest native process table.
    #[cfg(test)]
    pub fn thread_count_of(&self, pid: u32, start_epoch_s: Option<i64>) -> Option<u32> {
        let raw = self.prev.as_ref()?.procs.get(&pid)?;
        if !matches_start_epoch(start_epoch_s, raw.create_time) {
            return None;
        }
        Some(raw.thread_count)
    }

    /// Whether the newest native process table identifies this exact process
    /// as suspended. Unknown/malformed thread telemetry returns false rather
    /// than manufacturing a suspended state. Skew of up to 1 second is
    /// tolerated to accommodate rounding differences between sysinfo and
    /// the kernel process table.
    pub fn is_suspended(&self, pid: u32, start_epoch_s: Option<i64>) -> bool {
        let Some(&native_start) = self.suspended.get(&pid) else {
            return false;
        };
        let Some(expected) = start_epoch_s else {
            return true;
        };
        if native_start >= tm_core::model::HIGH_RES_EPOCH_THRESHOLD
            && expected >= tm_core::model::HIGH_RES_EPOCH_THRESHOLD
        {
            native_start == expected
        } else {
            (tm_core::model::epoch_timestamp_to_unix_seconds(native_start)
                - tm_core::model::epoch_timestamp_to_unix_seconds(expected))
            .abs()
                <= 1
        }
    }

    /// Return every process in the newest handle-free kernel process table.
    ///
    /// Returns an empty vector only if no kernel table has been read yet.
    pub fn live_processes(&self) -> Vec<KernelProcessRow> {
        let Some(prev) = self.prev.as_ref() else {
            return Vec::new();
        };
        let mut rows = Vec::with_capacity(prev.procs.len());
        for (&pid, raw) in &prev.procs {
            let start_epoch_s = filetime_to_unix_ticks(raw.create_time);
            let name = if !raw.name.is_empty() {
                raw.name.to_string()
            } else if pid == 0 {
                "System Idle Process".to_string()
            } else if pid == 4 {
                "System".to_string()
            } else {
                String::new()
            };
            rows.push(KernelProcessRow {
                pid,
                name,
                parent_pid: (raw.parent_pid > 0).then_some(raw.parent_pid),
                start_epoch_s,
                thread_count: raw.thread_count,
                working_set: raw.working_set,
                working_set_private: raw.working_set_private,
                peak_working_set: raw.peak_working_set,
                commit: raw.commit,
                suspended: self.is_suspended(pid, start_epoch_s),
                io_read_total: raw.io_read_bytes,
                io_write_total: raw.io_write_bytes,
                io_other_total: raw.io_other_bytes,
                io_read_ops: raw.io_read_ops,
                io_write_ops: raw.io_write_ops,
                io_other_ops: raw.io_other_ops,
            });
        }
        rows
    }

    /// Take one sample. Returns `None` for the first call (no reference
    /// window yet) or when the window is too short / the kernel refused to
    /// answer; in those cases internal state is resynced so the next call
    /// produces valid deltas again.
    pub fn sample(&mut self) -> Option<Arc<LoadSample>> {
        let now = Instant::now();

        // Query cores first, then the process table: keeps the bracket
        // between the two tables tight. Still refresh the process table even
        // when the per-core query fails so `live_processes()` stays current.
        let cores = self.query_cores();
        let Some(procs) = self.query_procs() else {
            self.last_proc_table_fresh = false;
            self.suspended.clear();
            return None;
        };
        self.last_proc_table_fresh = true;

        let Some(cores) = cores.filter(|c| !c.is_empty()) else {
            self.prev = Some(PrevSample {
                at: now,
                cores: Vec::new(),
                procs,
            });
            return None;
        };

        let Some(prev) = self.prev.take() else {
            self.prev = Some(PrevSample {
                at: now,
                cores,
                procs,
            });
            return None;
        };

        if prev.cores.is_empty() {
            self.prev = Some(PrevSample {
                at: now,
                cores,
                procs,
            });
            return None;
        }

        let dt_s = now.duration_since(prev.at).as_secs_f64();

        if dt_s < MIN_WINDOW_S {
            // Window too short for trustworthy ratios: resync only.
            self.prev = Some(PrevSample {
                at: now,
                cores,
                procs,
            });
            return None;
        }

        let out = build_sample(&prev, &cores, &procs, dt_s);
        self.prev = Some(PrevSample {
            at: now,
            cores,
            procs,
        });
        Some(Arc::new(out))
    }

    pub(crate) fn nt_query(
        buf: &mut Vec<u8>,
        class: windows::Wdk::System::SystemInformation::SYSTEM_INFORMATION_CLASS,
    ) -> Option<usize> {
        loop {
            let mut retlen: u32 = 0;
            let status = unsafe {
                NtQuerySystemInformation(
                    class,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut retlen,
                )
            };
            if status.0 == STATUS_SUCCESS {
                return Some(retlen.min(buf.len() as u32) as usize);
            }
            if status.0 != STATUS_INFO_LENGTH_MISMATCH || buf.len() >= MAX_BUFFER_BYTES {
                tracing::debug!(status = status.0, "NtQuerySystemInformation failed");
                return None;
            }
            // Grow and retry (the table can legitimately grow between calls).
            let grown = buf.len().saturating_mul(2).min(MAX_BUFFER_BYTES);
            buf.resize(grown.max(buf.len() + 4096), 0);
        }
    }

    fn query_cores(&mut self) -> Option<Vec<CoreRaw>> {
        // This info class is a minefield:
        //
        // * The record size is not fixed: classic builds use 24 B records
        //   `{idle, kernel, user}`, some builds append extra fields (48 B
        //   observed), so the required buffer is not derivable from the CPU
        //   count alone.
        // * The kernel reports the exact requirement via
        //   STATUS_INFO_LENGTH_MISMATCH + ReturnLength.
        // * WORSE: it also "succeeds" for smaller buffers that fit whole
        //   records and then silently returns TRUNCATED data (observed:
        //   half the CPUs missing, interleaved with garbage slots).
        //
        // Therefore: probe with a minimal buffer to learn the required
        // size, then ask again with exactly that size. Only a success at
        // the kernel-named size can be trusted.
        let nb_cpu = logical_processor_count();

        self.core_buf.resize(24, 0);
        let mut retlen: u32 = 0;
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessorPerformanceInformation,
                self.core_buf.as_mut_ptr().cast(),
                self.core_buf.len() as u32,
                &mut retlen,
            )
        };
        if status.0 == STATUS_INFO_LENGTH_MISMATCH && retlen >= 24 {
            self.core_buf.resize(retlen as usize, 0);
            let mut r2: u32 = 0;
            let st2 = unsafe {
                NtQuerySystemInformation(
                    SystemProcessorPerformanceInformation,
                    self.core_buf.as_mut_ptr().cast(),
                    self.core_buf.len() as u32,
                    &mut r2,
                )
            };
            if st2.0 == STATUS_SUCCESS {
                let written = (r2 as usize).min(self.core_buf.len());
                return parse_cores(&self.core_buf, written, nb_cpu);
            }
            tracing::debug!(status = st2.0, "core perf query at probed size failed");
            return None;
        }
        if status.0 == STATUS_SUCCESS && retlen >= 24 {
            // Exotic build accepted the tiny buffer; use what it gave us.
            return parse_cores(&self.core_buf, retlen as usize, nb_cpu);
        }
        tracing::debug!(status = status.0, "core perf probe failed");
        None
    }

    fn query_procs(&mut self) -> Option<HashMap<u32, ProcRaw>> {
        let written = Self::nt_query(&mut self.proc_buf, SystemProcessInformation)?;
        let off = Offsets::get();
        let buf = &self.proc_buf;

        let mut map = HashMap::with_capacity(256);
        let mut suspended = HashMap::new();
        let mut pos = 0usize;
        loop {
            if pos.checked_add(off.min_size)? > written {
                break;
            }
            let next = read_u32(buf, pos) as usize;
            let record_end = if next == 0 {
                written
            } else if next >= off.min_size {
                pos.checked_add(next).filter(|end| *end <= written)?
            } else {
                break;
            };
            let number_of_threads = read_u32(buf, pos + 4);
            let working_set_private = nonneg(read_i64(buf, pos + off.working_set_private));
            let create_time = read_i64(buf, pos + off.create_time);
            let user = read_i64(buf, pos + off.user_time);
            let kernel = read_i64(buf, pos + off.kernel_time);
            let pid = read_usize(buf, pos + off.pid) as u32;
            let parent_pid = read_usize(buf, pos + off.inherited_from) as u32;
            let base_priority = read_u32(buf, pos + off.base_priority) as i32;
            let session_id = read_u32(buf, pos + off.session_id);
            let handle_count = read_u32(buf, pos + off.handle_count);
            let peak_working_set = read_usize(buf, pos + off.peak_working_set) as u64;
            let working_set = read_usize(buf, pos + off.working_set) as u64;
            let commit = read_usize(buf, pos + off.commit) as u64;
            let hard_faults = (pos + off.hard_faults + 4 <= record_end)
                .then(|| u64::from(read_u32(buf, pos + off.hard_faults)));
            let raw_io = read_raw_io_counters(buf, pos, record_end, &off);
            let io_ops = raw_io.map(|io| {
                io.read_ops
                    .saturating_add(io.write_ops)
                    .saturating_add(io.other_ops)
            });
            let buf_base = buf.as_ptr() as usize;
            let name = parse_image_name(buf, buf_base, pos, written, &off);

            // Record telemetry for all processes. PID 0 is Idle (its CPU delta is
            // skipped in build_sample, but working set/commit/threads are valid).
            if kernel >= 0 && user >= 0 {
                if pid != 0
                    && process_suspended(buf, pos, record_end, number_of_threads) == Some(true)
                    && let Some(start_epoch_s) = filetime_to_unix_ticks(create_time)
                {
                    suspended.insert(pid, start_epoch_s);
                }
                map.insert(
                    pid,
                    ProcRaw {
                        create_time,
                        kernel,
                        user,
                        base_priority,
                        session_id,
                        handle_count,
                        thread_count: number_of_threads,
                        working_set,
                        working_set_private,
                        peak_working_set,
                        commit,
                        name,
                        parent_pid,
                        hard_faults,
                        io_ops,
                        io_read_bytes: raw_io.map(|io| io.read_bytes),
                        io_write_bytes: raw_io.map(|io| io.write_bytes),
                        io_other_bytes: raw_io.map(|io| io.other_bytes),
                        io_read_ops: raw_io.map(|io| io.read_ops),
                        io_write_ops: raw_io.map(|io| io.write_ops),
                        io_other_ops: raw_io.map(|io| io.other_ops),
                    },
                );
            }
            if next == 0 {
                break;
            }
            pos = record_end;
        }
        self.suspended = suspended;
        Some(map)
    }
}

/// Creation time of one exact PID from a fresh native process-table query.
///
/// The protected-process module fallback cannot use `OpenProcess` for its
/// identity check. `NtQuerySystemInformation(SystemProcessInformation)` still
/// names every process and carries its creation FILETIME, so this is the
/// handle-free identity authority used before returning cached ETW modules.
pub(crate) fn current_creation_epoch(pid: u32) -> Option<i64> {
    let mut accountant = CpuLoadAccountant::new();
    let procs = accountant.query_procs()?;
    let raw = procs.get(&pid)?;
    filetime_to_unix_ticks(raw.create_time)
}

/// Raw `IO_COUNTERS` read directly from the kernel process table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct RawIoCounters {
    pub(crate) read_ops: u64,
    pub(crate) write_ops: u64,
    pub(crate) other_ops: u64,
    pub(crate) read_bytes: u64,
    pub(crate) write_bytes: u64,
    pub(crate) other_bytes: u64,
}

/// The six `IO_COUNTERS` 64-bit integers: read/write/other operation counts,
/// followed by read/write/other transfer counts.
pub(crate) fn read_raw_io_counters(
    buf: &[u8],
    pos: usize,
    record_end: usize,
    off: &Offsets,
) -> Option<RawIoCounters> {
    let base = io_counters_base(pos, record_end, off)?;
    Some(RawIoCounters {
        read_ops: nonneg(read_i64(buf, base)),
        write_ops: nonneg(read_i64(buf, base + 8)),
        other_ops: nonneg(read_i64(buf, base + 16)),
        read_bytes: nonneg(read_i64(buf, base + 24)),
        write_bytes: nonneg(read_i64(buf, base + 32)),
        other_bytes: nonneg(read_i64(buf, base + 40)),
    })
}

fn io_counters_base(pos: usize, record_end: usize, off: &Offsets) -> Option<usize> {
    let base = pos.checked_add(off.io_counters)?;
    (base.checked_add(IO_COUNTERS_BYTES)? <= record_end).then_some(base)
}

const THREAD_STATE_WAITING: u32 = 5;
const WAIT_REASON_SUSPENDED: u32 = 5;
const WINDOWS_TO_UNIX_EPOCH_100NS: i64 = 116_444_736_000_000_000;

pub(crate) fn filetime_to_unix_ticks(create_time: i64) -> Option<i64> {
    create_time
        .checked_sub(WINDOWS_TO_UNIX_EPOCH_100NS)
        .filter(|value| *value >= 0)
}

#[cfg(test)]
pub(crate) fn filetime_to_unix_seconds(create_time: i64) -> Option<i64> {
    filetime_to_unix_ticks(create_time).map(|value| value / 10_000_000)
}

fn matches_start_epoch(expected: Option<i64>, actual_filetime: i64) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    let Some(actual) = filetime_to_unix_ticks(actual_filetime) else {
        return false;
    };
    if expected >= tm_core::model::HIGH_RES_EPOCH_THRESHOLD
        && actual >= tm_core::model::HIGH_RES_EPOCH_THRESHOLD
    {
        actual == expected
    } else {
        (tm_core::model::epoch_timestamp_to_unix_seconds(actual)
            - tm_core::model::epoch_timestamp_to_unix_seconds(expected))
        .abs()
            <= 1
    }
}

/// `SYSTEM_PROCESS_INFORMATION` is immediately followed by its thread array.
/// A process is suspended only when it has at least one thread and every
/// thread is waiting specifically because it is suspended. Bounds failures
/// remain unknown so corrupt/version-skewed data never becomes a false label.
fn process_suspended(
    buffer: &[u8],
    record: usize,
    record_end: usize,
    thread_count: u32,
) -> Option<bool> {
    if thread_count == 0 {
        return Some(false);
    }
    let thread_size = std::mem::size_of::<SYSTEM_THREAD_INFORMATION>();
    let threads = record.checked_add(std::mem::size_of::<SYSTEM_PROCESS_INFORMATION>())?;
    let bytes = (thread_count as usize).checked_mul(thread_size)?;
    let threads_end = threads.checked_add(bytes)?;
    if threads_end > record_end || threads_end > buffer.len() {
        return None;
    }

    let state_offset = std::mem::offset_of!(SYSTEM_THREAD_INFORMATION, ThreadState);
    let reason_offset = std::mem::offset_of!(SYSTEM_THREAD_INFORMATION, WaitReason);
    for index in 0..thread_count as usize {
        let base = threads + index * thread_size;
        if read_u32(buffer, base + state_offset) != THREAD_STATE_WAITING
            || read_u32(buffer, base + reason_offset) != WAIT_REASON_SUSPENDED
        {
            return Some(false);
        }
    }
    Some(true)
}

/// Byte offsets into `SYSTEM_PROCESS_INFORMATION`. The kernel does not
/// export the layout, so it is addressed manually; the field order has been
/// stable since Vista and matches Process Hacker's definition.
pub(crate) struct Offsets {
    /// WorkingSetPrivateSize, inside the crate's `Reserved1` blob.
    working_set_private: usize,
    /// HardFaultCount, inside the crate's `Reserved1` blob.
    hard_faults: usize,
    pub(crate) create_time: usize,
    user_time: usize,
    kernel_time: usize,
    pub(crate) pid: usize,
    /// UNICODE_STRING ImageName (Length @ +0, Buffer pointer field follows).
    image_name: usize,
    /// Field holding the name offset, relative to the record start.
    image_name_buffer: usize,
    pub(crate) base_priority: usize,
    /// InheritedFromUniqueProcessId: the parent PID recorded at creation.
    inherited_from: usize,
    session_id: usize,
    handle_count: usize,
    peak_working_set: usize,
    working_set: usize,
    commit: usize,
    /// Start of the trailing `IO_COUNTERS` block (six `LARGE_INTEGER`s:
    /// read/write/other operation counts, then read/write/other transfer
    /// counts). Present on every Windows this program supports, but read
    /// only when the record actually reaches that far — a short record means
    /// unknown, never zero.
    io_counters: usize,
    pub(crate) min_size: usize,
}

/// Size of the `IO_COUNTERS` block at [`Offsets::io_counters`].
const IO_COUNTERS_BYTES: usize = 48;

impl Offsets {
    pub(crate) const fn get() -> Self {
        if cfg!(target_pointer_width = "64") {
            // NextEntryOffset@0, NumberOfThreads@4, WorkingSetPrivateSize@8,
            // HardFaultCount@16, HighWatermark@20, CycleTime@24,
            // CreateTime@32, UserTime@40, KernelTime@48,
            // ImageName@56 (UNICODE_STRING, 16 B: Length@56, Buffer@64),
            // BasePriority@72, UniqueProcessId@80, InheritedFrom@88,
            // HandleCount@96, SessionId@100, PeakWorkingSet@136, WorkingSet@144,
            // PagefileUsage@184, PrivatePageCount@200, IO_COUNTERS@208.
            Self {
                working_set_private: 8,
                hard_faults: 16,
                create_time: 32,
                user_time: 40,
                kernel_time: 48,
                image_name: 56,
                image_name_buffer: 64,
                base_priority: 72,
                pid: 80,
                inherited_from: 88,
                handle_count: 96,
                session_id: 100,
                peak_working_set: 136,
                working_set: 144,
                commit: 184,
                io_counters: 208,
                min_size: 192,
            }
        } else {
            // Same order, pointer-sized handles/pointers.
            Self {
                working_set_private: 8,
                hard_faults: 16,
                create_time: 32,
                user_time: 40,
                kernel_time: 48,
                image_name: 56,
                image_name_buffer: 60,
                base_priority: 64,
                pid: 68,
                inherited_from: 72,
                handle_count: 76,
                session_id: 80,
                peak_working_set: 100,
                working_set: 104,
                commit: 124,
                // PagefileUsage@124, PeakPagefileUsage@128,
                // PrivatePageCount@132, then IO_COUNTERS on its 8-byte
                // alignment.
                io_counters: 136,
                min_size: 132,
            }
        }
    }
}

/// One process's link in the creation tree, as a single kernel snapshot
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TreeLink {
    pub pid: u32,
    /// Parent PID recorded when the process was created. That parent may
    /// have exited since and its PID been recycled by an unrelated process.
    pub parent_pid: u32,
    /// Creation time as a raw FILETIME (100 ns since 1601) — the same value
    /// `GetProcessTimes` returns through a handle.
    pub create_time: u64,
}

/// Every process's PID, recorded parent PID and creation time, all from ONE
/// `SystemProcessInformation` snapshot. `None` when the kernel refused or the
/// table did not parse: callers acting destructively must fail closed.
///
/// Parent links are only meaningful together with creation times from the
/// same instant — a child is never older than its parent, and a "child" that
/// is older than the process now holding its parent's PID belongs to a
/// recycled PID, not to this tree.
pub(crate) fn process_tree_snapshot() -> Option<Vec<TreeLink>> {
    let mut buf = vec![0u8; 512 * 1024];
    let written = CpuLoadAccountant::nt_query(&mut buf, SystemProcessInformation)?;
    let off = Offsets::get();
    let mut out = Vec::with_capacity(256);
    let mut pos = 0usize;
    loop {
        if pos.checked_add(off.min_size)? > written {
            return None;
        }
        out.push(TreeLink {
            pid: read_usize(&buf, pos + off.pid) as u32,
            parent_pid: read_usize(&buf, pos + off.inherited_from) as u32,
            create_time: u64::try_from(read_i64(&buf, pos + off.create_time)).unwrap_or(0),
        });
        let next = read_u32(&buf, pos) as usize;
        if next == 0 {
            return Some(out);
        }
        if next < off.min_size {
            return None;
        }
        pos = pos.checked_add(next)?;
    }
}

fn build_sample(
    prev: &PrevSample,
    cores: &[CoreRaw],
    procs: &HashMap<u32, ProcRaw>,
    dt_s: f64,
) -> LoadSample {
    let nb_cores = cores.len() as f64;

    let per_core_pct: Vec<f32> = cores
        .iter()
        .zip(prev.cores.iter())
        .map(|(c, p)| core_busy_pct(*p, *c))
        .collect();
    let global_pct = if per_core_pct.is_empty() {
        0.0
    } else {
        per_core_pct.iter().sum::<f32>() / per_core_pct.len() as f32
    };

    // Kernel overlay: fraction of each core's window spent in kernel mode
    // EXCLUDING idle (kernel accumulates idle time).
    let per_core_kernel_pct: Vec<f32> = cores
        .iter()
        .zip(prev.cores.iter())
        .map(|(c, p)| core_kernel_busy_pct(*p, *c))
        .collect();
    let global_kernel_pct = if per_core_kernel_pct.is_empty() {
        0.0
    } else {
        per_core_kernel_pct.iter().sum::<f32>() / per_core_kernel_pct.len() as f32
    };

    // Whole-machine time capacity within the window, 100 ns units.
    let capacity_100ns = dt_s * 1e7 * nb_cores;
    let capacity = |time_100ns: u64| -> f32 {
        if capacity_100ns <= f64::EPSILON {
            return 0.0;
        }
        ((time_100ns as f64 / capacity_100ns) * 100.0).clamp(0.0, 100.0) as f32
    };

    let mut out = HashMap::with_capacity(procs.len());
    // Sum of all in-window CPU time chargeable to LIVE processes.
    let mut accounted_100ns: u64 = 0;
    for (&pid, cur) in procs {
        if pid == 0 {
            out.insert(
                pid,
                ProcCpu {
                    pct: 0.0,
                    total_time_100ns: 0,
                    io_ops_per_s: None,
                    hard_faults_per_s: None,
                    io_read_bps: None,
                    io_write_bps: None,
                    io_read_total: None,
                    io_write_total: None,
                    io_other_bps: None,
                    io_other_total: None,
                    io_read_ops: None,
                    io_write_ops: None,
                    io_other_ops: None,
                    io_read_bytes_delta: None,
                    io_write_bytes_delta: None,
                    io_other_bytes_delta: None,
                    io_read_ops_delta: None,
                    io_write_ops_delta: None,
                    io_other_ops_delta: None,
                },
            );
            continue;
        }
        let total_now = nonneg(cur.kernel) + nonneg(cur.user);
        let previous = prev
            .procs
            .get(&pid)
            .filter(|p| p.create_time == cur.create_time);
        // Rates need a previous sample of the SAME process: the accumulators
        // run since process start, so charging a newborn's total to one window
        // would invent a rate no disk ever served. Unknown stays unknown.
        let rate = |now: Option<u64>, before: fn(&ProcRaw) -> Option<u64>| -> Option<f64> {
            let now = now?;
            let before = previous.and_then(before)?;
            (dt_s > 0.0).then(|| now.saturating_sub(before) as f64 / dt_s)
        };
        let delta = |now: Option<u64>, before: fn(&ProcRaw) -> Option<u64>| -> Option<u64> {
            let now = now?;
            let before = previous.and_then(before)?;
            Some(now.saturating_sub(before))
        };
        let io_ops_per_s = rate(cur.io_ops, |p| p.io_ops);
        let hard_faults_per_s = rate(cur.hard_faults, |p| p.hard_faults);
        let io_read_bps = rate(cur.io_read_bytes, |p| p.io_read_bytes);
        let io_write_bps = rate(cur.io_write_bytes, |p| p.io_write_bytes);
        let io_other_bps = rate(cur.io_other_bytes, |p| p.io_other_bytes);
        let io_read_bytes_delta = delta(cur.io_read_bytes, |p| p.io_read_bytes);
        let io_write_bytes_delta = delta(cur.io_write_bytes, |p| p.io_write_bytes);
        let io_other_bytes_delta = delta(cur.io_other_bytes, |p| p.io_other_bytes);
        let io_read_ops_delta = delta(cur.io_read_ops, |p| p.io_read_ops);
        let io_write_ops_delta = delta(cur.io_write_ops, |p| p.io_write_ops);
        let io_other_ops_delta = delta(cur.io_other_ops, |p| p.io_other_ops);
        let in_window = match prev.procs.get(&pid) {
            // Same identity: the delta since the previous sample.
            Some(p) if p.create_time == cur.create_time => {
                let t_prev = nonneg(p.kernel) + nonneg(p.user);
                total_now.saturating_sub(t_prev)
            }
            // Born (or reborn under a reused pid) inside the window: the
            // kernel accumulators run since creation, and creation happened
            // after the previous sample — so the full accumulator IS
            // in-window time. Crediting it here is what makes short-lived
            // but nontrivial processes (compilers!) visible on their first
            // sample instead of starting at a fabricated 0 %.
            _ => total_now,
        };
        accounted_100ns += in_window;
        out.insert(
            pid,
            ProcCpu {
                pct: capacity(in_window),
                total_time_100ns: total_now,
                io_ops_per_s,
                hard_faults_per_s,
                io_read_bps,
                io_write_bps,
                io_read_total: cur.io_read_bytes,
                io_write_total: cur.io_write_bytes,
                io_other_bps,
                io_other_total: cur.io_other_bytes,
                io_read_ops: cur.io_read_ops,
                io_write_ops: cur.io_write_ops,
                io_other_ops: cur.io_other_ops,
                io_read_bytes_delta,
                io_write_bytes_delta,
                io_other_bytes_delta,
                io_read_ops_delta,
                io_write_ops_delta,
                io_other_ops_delta,
            },
        );
    }

    // Processes that disappeared since the previous sample. Their final
    // accumulators are unobservable, so their in-window time cannot be
    // charged to a row — but they can be NAMED, and their share is captured
    // in the unattributed residual below.
    let mut exited_count: u32 = 0;
    let mut exited_by_name: HashMap<&str, u32> = HashMap::new();
    for (pid, p) in &prev.procs {
        if *pid == 0 {
            continue;
        }
        let gone = procs
            .get(pid)
            .is_none_or(|c| c.create_time != p.create_time);
        if gone {
            exited_count += 1;
            if !p.name.is_empty() {
                *exited_by_name.entry(&p.name).or_insert(0) += 1;
            }
        }
    }
    let mut exited_images: Vec<ExitedImage> = exited_by_name
        .into_iter()
        .map(|(name, count)| ExitedImage {
            name: name.to_string(),
            count,
        })
        .collect();
    exited_images.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    exited_images.truncate(8);

    // Global busy time straight from the per-core accumulators (what the
    // Performance page reports). Whatever it exceeds the live processes'
    // chargeable time belongs to terminated processes, interrupt/DPC
    // servicing and accounting residue — surfaced honestly instead of
    // vanishing between the rows.
    let busy_100ns: u64 = cores
        .iter()
        .zip(prev.cores.iter())
        .map(|(c, p)| {
            // Clamped like `core_busy_pct`: a counter that went backwards
            // cast straight to u64 wrapped to ~1.8e19, which overflowed the
            // sum (a panic in debug builds) and reported a "Terminated
            // processes" row near 100 %.
            let d_kernel = nonneg(c.kernel.saturating_sub(p.kernel));
            let d_user = nonneg(c.user.saturating_sub(p.user));
            let d_idle = nonneg(c.idle.saturating_sub(p.idle));
            d_kernel.saturating_add(d_user).saturating_sub(d_idle)
        })
        .sum();
    let unattributed_100ns = busy_100ns.saturating_sub(accounted_100ns);
    // Servicing time is part of kernel time, so it can never exceed what was
    // busy; a counter glitch must not produce more interrupts than load.
    let servicing_100ns: Option<u64> = cores
        .iter()
        .zip(prev.cores.iter())
        .map(|(c, p)| Some(nonneg(c.servicing?.saturating_sub(p.servicing?))))
        .sum();

    LoadSample {
        global_pct,
        per_core_pct,
        per_core_kernel_pct,
        global_kernel_pct,
        procs: out,
        unattributed_pct: capacity(unattributed_100ns),
        interrupt_pct: servicing_100ns.map(|t| capacity(t.min(busy_100ns))),
        exited_count,
        exited_images,
    }
}

/// Decode the ImageName of one process record.
///
/// The name payload lives inside the same output buffer, but WHERE the
/// UNICODE_STRING Buffer field points has varied across Windows builds:
/// modern NT (which writes the caller's buffer in place) stores an absolute
/// pointer, older conventions use an offset relative to the record start or
/// the table start. Every candidate is bounds-checked and must decode to
/// control-character-free text; any doubt yields an empty name rather than
/// garbage (see the live-kernel unit test pinning this down).
fn parse_image_name(
    buf: &[u8],
    buf_base: usize,
    record: usize,
    written: usize,
    off: &Offsets,
) -> Box<str> {
    if record + off.image_name_buffer + std::mem::size_of::<usize>() > written {
        return "".into();
    }
    let raw = read_usize(buf, record + off.image_name_buffer);
    let len_bytes = read_u32(buf, record + off.image_name) as usize & 0xFFFF;
    // Sanity: real image names are short, even-length UTF-16.
    if raw == 0
        || len_bytes == 0
        || len_bytes > 512
        || !len_bytes.is_multiple_of(2)
        || len_bytes > written
    {
        return "".into();
    }
    // Candidate name locations, tried in order:
    let candidates = [
        raw.checked_sub(buf_base), // absolute pointer into our buffer
        Some(raw),                 // offset from the table start
        record.checked_add(raw),   // offset from the record start
    ];
    for start in candidates.into_iter().flatten() {
        if start >= written || len_bytes > written - start {
            continue;
        }
        let units: Vec<u16> = buf[start..start + len_bytes]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_ne_bytes(*c))
            .collect();
        let s = String::from_utf16_lossy(&units);
        // Control characters would mean we misread the layout — reject.
        if !s.chars().any(char::is_control) {
            return s.into();
        }
    }
    "".into()
}

/// Kernel-mode (non-idle) fraction of one logical CPU in [0, 100].
fn core_kernel_busy_pct(p: CoreRaw, c: CoreRaw) -> f32 {
    let d_kernel = (c.kernel.saturating_sub(p.kernel)).max(0) as f64;
    let d_user = (c.user.saturating_sub(p.user)).max(0) as f64;
    let d_idle = (c.idle.saturating_sub(p.idle)).max(0) as f64;
    let total = d_kernel + d_user;
    if total <= f64::EPSILON {
        return 0.0;
    }
    ((((d_kernel - d_idle).max(0.0)) / total) * 100.0).clamp(0.0, 100.0) as f32
}

/// Busy fraction of one logical CPU between two readings in [0, 100].
/// Kernel time includes idle, hence busy = total − idle.
fn core_busy_pct(p: CoreRaw, c: CoreRaw) -> f32 {
    let d_kernel = (c.kernel.saturating_sub(p.kernel)).max(0) as f64;
    let d_user = (c.user.saturating_sub(p.user)).max(0) as f64;
    let d_idle = (c.idle.saturating_sub(p.idle)).max(0) as f64;
    let total = d_kernel + d_user;
    if total <= f64::EPSILON {
        return 0.0;
    }
    ((((total - d_idle) / total) * 100.0).clamp(0.0, 100.0)) as f32
}

fn nonneg(v: i64) -> u64 {
    v.max(0) as u64
}

/// Number of logical processors visible to the process. Matches what sysinfo
/// reports (`GetSystemInfo`), keeping per-core indices consistent app-wide.
fn logical_processor_count() -> usize {
    let mut si = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut si) };
    (si.dwNumberOfProcessors as usize).max(1)
}

/// Parse the `SystemProcessorPerformanceInformation` answer.
///
/// The canonical layout is packed 24-byte records `{idle, kernel, user}`;
/// some builds return wider records (extra fields appended). When the answer
/// does not divide into `nb_cpu` packed records we fall back to a stride of
/// `written / nb_cpu`. Both candidates are scored by the invariant
/// `0 <= idle <= kernel` (kernel time includes idle) and the winner wins.
fn parse_cores(buf: &[u8], written: usize, nb_cpu: usize) -> Option<Vec<CoreRaw>> {
    if written < 24 || buf.len() < written {
        return None;
    }

    // Candidate A: packed 24 B records.
    let max_packed = written / 24;
    let packed: Vec<CoreRaw> = (0..max_packed.min(nb_cpu))
        .map(|r| CoreRaw {
            idle: read_i64(buf, r * 24),
            kernel: read_i64(buf, r * 24 + 8),
            user: read_i64(buf, r * 24 + 16),
            servicing: None,
        })
        .collect();

    // Candidate B: wider records, one per CPU.
    let strided: Option<Vec<CoreRaw>> = if written.is_multiple_of(nb_cpu) && written / nb_cpu >= 24
    {
        let stride = written / nb_cpu;
        Some(
            (0..nb_cpu)
                .filter_map(|r| {
                    let base = r * stride;
                    if base + 24 > written {
                        return None;
                    }
                    Some(CoreRaw {
                        idle: read_i64(buf, base),
                        kernel: read_i64(buf, base + 8),
                        user: read_i64(buf, base + 16),
                        // DpcTime@24 + InterruptTime@32, both inside kernel.
                        servicing: (stride >= 40).then(|| {
                            nonneg(read_i64(buf, base + 24))
                                .saturating_add(nonneg(read_i64(buf, base + 32)))
                                .min(i64::MAX as u64) as i64
                        }),
                    })
                })
                .collect(),
        )
    } else {
        None
    };

    let sane = |cores: &[CoreRaw]| -> usize {
        cores
            .iter()
            .filter(|c| c.idle >= 0 && c.user >= 0 && c.kernel >= 0 && c.kernel >= c.idle)
            .count()
    };

    // A tie goes to the strided reading. The kernel named this size for
    // exactly `nb_cpu` records, and when the record is wider than 24 B the
    // packed reading interleaves each CPU's DPC/interrupt fields as if they
    // were the next CPU — which passes the sanity check whenever interrupt
    // time is at least DPC time, so a strict `>` picked garbage on a tie.
    let strided_sane = strided.as_ref().map(|sc| sane(sc)).unwrap_or(0);
    if strided.is_some() && strided_sane >= sane(&packed) {
        return strided;
    }
    if !packed.is_empty() {
        return Some(packed);
    }
    strided
}

// ---- little-endian-safe unchecked-free readers -----------------------------

pub(crate) fn read_u32(b: &[u8], o: usize) -> u32 {
    let mut s = [0u8; 4];
    s.copy_from_slice(&b[o..o + 4]);
    u32::from_ne_bytes(s)
}

pub(crate) fn read_i64(b: &[u8], o: usize) -> i64 {
    let mut s = [0u8; 8];
    s.copy_from_slice(&b[o..o + 8]);
    i64::from_ne_bytes(s)
}

pub(crate) fn read_usize(b: &[u8], o: usize) -> usize {
    let n = std::mem::size_of::<usize>();
    let mut s = [0u8; 8];
    s[..n].copy_from_slice(&b[o..o + n]);
    usize::from_ne_bytes(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(idle: i64, kernel: i64, user: i64) -> CoreRaw {
        CoreRaw {
            idle,
            kernel,
            user,
            servicing: None,
        }
    }

    /// Modern 48 B records (idle, kernel, user, DPC, interrupt, count) whose
    /// interrupt time is at least their DPC time: the packed 24 B reading is
    /// just as "sane", and the tie must go to the real layout.
    #[test]
    fn a_sanity_tie_prefers_the_kernel_named_stride() {
        let records = [[100i64, 400, 50, 3, 7, 9], [200, 900, 80, 4, 4, 2]];
        let mut buf = Vec::new();
        for record in records {
            for field in record {
                buf.extend_from_slice(&field.to_ne_bytes());
            }
        }
        let cores = parse_cores(&buf, buf.len(), 2).expect("parsed");
        assert_eq!(cores.len(), 2);
        assert_eq!(
            (cores[1].idle, cores[1].kernel, cores[1].user),
            (200, 900, 80)
        );
        // DPC + interrupt time ride along from the same record.
        assert_eq!(cores[0].servicing, Some(10));
        assert_eq!(cores[1].servicing, Some(8));
    }

    /// "System interrupts" is DPC AND interrupt time, taken from the same
    /// per-core window as the unattributed residual. Only `% Interrupt Time`
    /// was subtracted before, so every DPC landed in "Terminated processes".
    #[test]
    fn interrupt_share_counts_dpc_time_from_the_same_window() {
        let at = |idle, kernel, user, servicing| CoreRaw {
            idle,
            kernel,
            user,
            servicing: Some(servicing),
        };
        let prev = PrevSample {
            at: Instant::now(),
            cores: vec![at(0, 0, 0, 0), at(0, 0, 0, 0)],
            procs: HashMap::new(),
        };
        // 1 s on two cores = 2e7 capacity. Core 0: 6e6 busy kernel time of
        // which 2e6 DPC+ISR; core 1: 1e6 busy, all of it servicing.
        let cores = [
            at(4_000_000, 10_000_000, 0, 2_000_000),
            at(9_000_000, 10_000_000, 0, 1_000_000),
        ];
        let s = build_sample(&prev, &cores, &HashMap::new(), 1.0);
        assert!(
            (s.unattributed_pct - 35.0).abs() < 1e-3,
            "{}",
            s.unattributed_pct
        );
        assert!((s.interrupt_pct.unwrap() - 15.0).abs() < 1e-3);

        // A layout without the fields leaves the share unknown, not zero.
        let mut old = cores;
        old[1].servicing = None;
        assert_eq!(
            build_sample(&prev, &old, &HashMap::new(), 1.0).interrupt_pct,
            None
        );
    }

    /// Live kernel answer: the servicing fields are present on this build and
    /// obey their invariant (DPC + interrupt time is part of busy kernel time).
    #[cfg(target_os = "windows")]
    #[test]
    fn live_core_records_carry_servicing_time_inside_kernel_time() {
        let mut acc = CpuLoadAccountant::default();
        let cores = acc.query_cores().expect("core records");
        assert!(!cores.is_empty());
        for (i, c) in cores.iter().enumerate() {
            let servicing = c.servicing.expect("48 B records on this build");
            assert!(
                servicing >= 0 && servicing <= c.kernel - c.idle,
                "core {i}: servicing {servicing} outside busy kernel {}",
                c.kernel - c.idle
            );
        }
    }

    /// The hand-written offsets must agree with the layout the `windows`
    /// crate declares for `SYSTEM_PROCESS_INFORMATION`. They are written out
    /// by hand because the record is variable-length and read straight from a
    /// byte buffer, but that is no reason to guess: this pins every one of
    /// them, on 32- and 64-bit alike.
    #[test]
    fn hand_written_offsets_match_the_declared_layout() {
        use std::mem::offset_of;
        let off = Offsets::get();
        assert_eq!(
            off.working_set_private,
            offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1),
            "WorkingSetPrivateSize sits at the start of Reserved1"
        );
        assert_eq!(
            off.create_time,
            offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1) + 24,
            "CreateTime sits inside the crate's Reserved1 blob"
        );
        assert_eq!(
            off.image_name,
            offset_of!(SYSTEM_PROCESS_INFORMATION, ImageName)
        );
        assert_eq!(
            off.base_priority,
            offset_of!(SYSTEM_PROCESS_INFORMATION, BasePriority)
        );
        assert_eq!(
            off.pid,
            offset_of!(SYSTEM_PROCESS_INFORMATION, UniqueProcessId)
        );
        // The crate models InheritedFromUniqueProcessId as `Reserved2`.
        assert_eq!(
            off.inherited_from,
            offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved2)
        );
        assert_eq!(
            off.session_id,
            offset_of!(SYSTEM_PROCESS_INFORMATION, SessionId)
        );
        assert!(off.min_size >= offset_of!(SYSTEM_PROCESS_INFORMATION, SessionId) + 4);
        assert_eq!(
            off.hard_faults,
            offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1) + 8,
            "HardFaultCount sits inside the crate's Reserved1 blob"
        );
        // The crate models the trailing IO_COUNTERS block as `Reserved7`.
        assert_eq!(
            off.io_counters,
            offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved7)
        );
        assert_eq!(
            IO_COUNTERS_BYTES,
            std::mem::size_of_val(&SYSTEM_PROCESS_INFORMATION::default().Reserved7)
        );
    }

    /// The kernel table must name I/O bytes for processes `OpenProcess`
    /// refuses, because that is the entire reason the Disk column reads them
    /// from here: sysinfo's handle-based counters report a flat zero for most
    /// of session 0, and the Disk column printed "0 MB/s" for a process that
    /// was moving 200 KB/s.
    #[cfg(target_os = "windows")]
    #[test]
    fn live_kernel_table_yields_io_bytes_for_processes_that_will_not_open() {
        let mut acc = CpuLoadAccountant::new();
        let procs = acc.query_procs().expect("NtQuerySystemInformation");
        let with_bytes = procs
            .values()
            .filter(|p| p.io_read_bytes.unwrap_or(0) + p.io_write_bytes.unwrap_or(0) > 0)
            .count();
        assert!(
            with_bytes * 2 >= procs.len(),
            "only {with_bytes}/{} processes report I/O bytes",
            procs.len()
        );
        // Protected system processes are the ones sysinfo cannot see at all.
        let protected = procs.values().find(|p| {
            p.name.eq_ignore_ascii_case("services.exe")
                || p.name.eq_ignore_ascii_case("wininit.exe")
        });
        let protected = protected.expect("no protected system process in the table");
        assert!(
            protected.io_read_bytes.unwrap_or(0) + protected.io_write_bytes.unwrap_or(0) > 0,
            "{} reports no I/O bytes at all",
            protected.name
        );
    }

    /// The I/O and hard-fault counters must be REAL on a live machine: every
    /// desktop has processes doing I/O, and a wrong offset would either read
    /// garbage or hand every row the same number. Hard faults are allowed to
    /// be zero everywhere (a machine with no memory pressure), the operation
    /// counts are not.
    #[cfg(target_os = "windows")]
    #[test]
    fn live_kernel_table_yields_plausible_io_counters() {
        let mut acc = CpuLoadAccountant::new();
        let procs = acc.query_procs().expect("NtQuerySystemInformation");
        assert!(procs.len() > 10, "implausibly small process table");
        let with_ops = procs.values().filter(|p| p.io_ops.unwrap_or(0) > 0).count();
        assert!(
            with_ops >= 5,
            "only {with_ops} processes report I/O operations - offset is probably wrong"
        );
        // Nothing may report an absurd count: the field is a LARGE_INTEGER and
        // a misaligned read would produce values far beyond any real workload.
        for p in procs.values() {
            let ops = p.io_ops.unwrap_or(0);
            assert!(ops < 1 << 50, "{} reports {ops} I/O operations", p.name);
            let faults = p.hard_faults.unwrap_or(0);
            assert!(faults < 1 << 40, "{} reports {faults} hard faults", p.name);
        }
    }

    /// Session ids come from the same kernel table for the same reason base
    /// priorities do: it is the only source that covers the processes no
    /// handle can be opened for, and session 0 is what identifies a process
    /// as system-owned when its token cannot be read at all.
    #[test]
    fn live_kernel_table_yields_session_ids_for_every_process() {
        let mut acc = CpuLoadAccountant::new();
        let procs = acc.query_procs().expect("NtQuerySystemInformation");
        acc.prev = Some(PrevSample {
            at: Instant::now(),
            cores: Vec::new(),
            procs,
        });
        let own = acc
            .session_id_of(std::process::id(), None)
            .expect("this process is in the table");
        // Session 0 holds the service hosts; an interactive test run is not
        // in it, and either way at least one process must report each.
        let table = &acc.prev.as_ref().expect("sample").procs;
        assert!(
            table.values().any(|p| p.session_id == 0),
            "Windows always has session-0 processes"
        );
        assert!(
            table.values().any(|p| p.session_id == own),
            "this process's own session must be represented"
        );
        // A creation-time mismatch must refuse to answer rather than let a
        // recycled pid inherit a session.
        assert_eq!(acc.session_id_of(std::process::id(), Some(1)), None);
    }

    /// Base priority is the ONLY priority source for protected processes, so
    /// a wrong offset would silently mislabel every one of them. One live
    /// kernel table: every process must report a schedulable base priority
    /// and the well-known system processes must land in their known classes.
    #[test]
    fn live_kernel_table_yields_sane_base_priorities() {
        let mut acc = CpuLoadAccountant::new();
        let procs = acc.query_procs().expect("NtQuerySystemInformation");
        for (pid, p) in &procs {
            if *pid == 0 {
                assert_eq!(p.base_priority, 0, "pid 0 is the idle process");
                continue;
            }
            assert!(
                (1..=31).contains(&p.base_priority),
                "pid {pid} ({}) reports base priority {}",
                p.name,
                p.base_priority
            );
        }
        // The System process runs at the normal class base priority (8).
        assert_eq!(procs.get(&4).expect("pid 4 present").base_priority, 8);
        // A desktop always has at least one plain normal-class process.
        assert!(
            procs.values().any(|p| p.base_priority == 8),
            "no process at the normal base priority - offset is probably wrong"
        );
    }

    /// Validates the self-relative ImageName interpretation against the
    /// real kernel table: one live NtQuerySystemInformation call, decoded
    /// names must match known system processes.
    #[test]
    fn live_kernel_table_yields_sane_image_names() {
        let mut acc = CpuLoadAccountant::new();
        let procs = acc.query_procs().expect("NtQuerySystemInformation");
        assert!(procs.len() > 10, "suspiciously empty process table");
        let named = procs.values().filter(|p| !p.name.is_empty()).count();
        assert!(
            named > procs.len() / 2,
            "most processes must decode a name ({named}/{})",
            procs.len()
        );
        // The kernel's own name for the System process (always present).
        assert_eq!(&*procs.get(&4).expect("pid 4 present").name, "System");
        for p in procs.values() {
            assert!(
                !p.name.chars().any(char::is_control),
                "garbage: {:?}",
                p.name
            );
        }
    }

    /// The protected-process module fallback needs an identity check before
    /// any CPU delta window exists. Reusing `sample()` here returned `None` on
    /// its first call forever, so every protected module request was rejected.
    #[test]
    fn fresh_creation_identity_does_not_require_a_cpu_delta_window() {
        let pid = std::process::id();
        let mut acc = CpuLoadAccountant::new();
        let procs = acc.query_procs().expect("NtQuerySystemInformation");
        let expected = filetime_to_unix_ticks(
            procs
                .get(&pid)
                .expect("own process in kernel table")
                .create_time,
        )
        .expect("own creation time");
        assert_eq!(current_creation_epoch(pid), Some(expected));
    }

    #[test]
    fn suspended_state_requires_every_thread_and_rejects_truncation() {
        let header = std::mem::size_of::<SYSTEM_PROCESS_INFORMATION>();
        let thread = std::mem::size_of::<SYSTEM_THREAD_INFORMATION>();
        let state = std::mem::offset_of!(SYSTEM_THREAD_INFORMATION, ThreadState);
        let reason = std::mem::offset_of!(SYSTEM_THREAD_INFORMATION, WaitReason);
        let mut buffer = vec![0u8; header + 2 * thread];
        for index in 0..2 {
            let base = header + index * thread;
            buffer[base + state..base + state + 4]
                .copy_from_slice(&THREAD_STATE_WAITING.to_ne_bytes());
            buffer[base + reason..base + reason + 4]
                .copy_from_slice(&WAIT_REASON_SUSPENDED.to_ne_bytes());
        }
        assert_eq!(process_suspended(&buffer, 0, buffer.len(), 2), Some(true));

        buffer[header + thread + reason..header + thread + reason + 4]
            .copy_from_slice(&0u32.to_ne_bytes());
        assert_eq!(process_suspended(&buffer, 0, buffer.len(), 2), Some(false));
        assert_eq!(process_suspended(&buffer, 0, header + thread, 2), None);
        assert_eq!(process_suspended(&buffer, 0, header, 0), Some(false));
    }

    #[test]
    fn native_creation_time_matches_unix_seconds() {
        assert_eq!(
            filetime_to_unix_seconds(WINDOWS_TO_UNIX_EPOCH_100NS + 42 * 10_000_000),
            Some(42)
        );
        assert_eq!(
            filetime_to_unix_seconds(WINDOWS_TO_UNIX_EPOCH_100NS - 1),
            None
        );
    }

    #[test]
    fn idle_core_is_zero_and_busy_core_is_hundred() {
        // Window of exactly 1 s: each accumulator advanced by 1e7 (100 ns units).
        // Idle machine: kernel includes the idle time.
        let p = core(0, 0, 0);
        assert_eq!(core_busy_pct(p, core(10_000_000, 10_000_000, 0)), 0.0);
        // Fully busy (no idle progress): kernel advanced without idle.
        assert_eq!(core_busy_pct(p, core(0, 10_000_000, 0)), 100.0);
        // Half busy.
        assert_eq!(core_busy_pct(p, core(5_000_000, 10_000_000, 0)), 50.0);
        // User-mode only busy half.
        assert_eq!(
            core_busy_pct(p, core(5_000_000, 5_000_000, 5_000_000)),
            50.0
        );
    }

    #[test]
    fn counter_reset_does_not_explode() {
        let p = core(9_000_000, 10_000_000, 0);
        // Accumulators went backwards (resync elsewhere): must clamp to 0.
        assert_eq!(core_busy_pct(p, core(0, 0, 0)), 0.0);
    }

    #[test]
    fn boost_clocks_cannot_inflate_time_based_load() {
        // A core executing at any frequency still only has 1 second of wall
        // time per second; the math below contains no frequency input, so a
        // boosted-but-mostly-idle core stays at its true busy ratio:
        // idle 0.6 s of a 1.0 s window → 40 % busy, no matter the clock.
        let p = core(0, 0, 0);
        let pct = core_busy_pct(p, core(6_000_000, 8_000_000, 2_000_000));
        assert_eq!(pct, 40.0);
    }

    #[test]
    fn process_share_of_total_capacity_matches_tm_semantics() {
        // 8 logical CPUs, window 1 s → capacity = 8e7 * ... in 100 ns units.
        let dt = 1.0f64;
        let cap = dt * 1e7 * 8.0;
        // Process burned exactly one full core-second.
        let used_one_core = 1e7 as u64;
        let pct = (used_one_core as f64 / cap * 100.0).clamp(0.0, 100.0);
        assert_eq!(pct, 12.5);

        // Process burned all eight cores completely → capped at 100.
        let used_all = 8.0 * 1e7_f64;
        let pct = (used_all / cap * 100.0).clamp(0.0, 100.0);
        assert_eq!(pct, 100.0);
    }

    fn proc_raw(create_time: i64, kernel: i64, user: i64, name: &str) -> ProcRaw {
        ProcRaw {
            create_time,
            kernel,
            user,
            base_priority: 8,
            session_id: 0,
            handle_count: 0,
            thread_count: 1,
            working_set: 0,
            working_set_private: 0,
            peak_working_set: 0,
            commit: 0,
            name: name.into(),
            parent_pid: 0,
            hard_faults: None,
            io_ops: None,
            io_read_bytes: None,
            io_write_bytes: None,
            io_other_bytes: None,
            io_read_ops: None,
            io_write_ops: None,
            io_other_ops: None,
        }
    }

    #[test]
    fn build_sample_maps_processes_and_excludes_pid_reuse_ghosts() {
        let prev_procs: HashMap<u32, ProcRaw> = HashMap::from([
            (100, proc_raw(111, 1e7 as i64, 1e7 as i64, "stay.exe")),
            (200, proc_raw(222, 5e7 as i64, 0, "old.exe")),
        ]);
        let cur_procs: HashMap<u32, ProcRaw> = HashMap::from([
            (100, proc_raw(111, 3e7 as i64, 3e7 as i64, "stay.exe")),
            (200, proc_raw(999, 2e7 as i64, 0, "new.exe")),
        ]);
        let prev = PrevSample {
            at: Instant::now(),
            cores: vec![core(0, 0, 0)],
            procs: prev_procs,
        };
        let cores = vec![core(0, 6e7 as i64, 0)];
        let out = build_sample(&prev, &cores, &cur_procs, 4.0 /* s */);

        // Process 100: Δ(kernel+user) = 4e7 over 4 s on 1 core (cap = 4e7)
        // → exactly 100 % of capacity... clamped at 100.
        let p100 = out.procs.get(&100).unwrap();
        assert_eq!(p100.pct, 100.0);
        assert_eq!(p100.total_time_100ns, 6e7 as u64);

        // Reused pid: no matching predecessor → credited its full lifetime
        // (2e7 of 4e7 capacity = 50 %), never a fabricated 0.
        let p200 = out.procs.get(&200).unwrap();
        assert_eq!(p200.pct, 50.0);

        // One core busy 6e7 of 4e7-window capacity → global clamped to 100.
        assert_eq!(out.global_pct, 100.0);

        // old.exe exited during the window and is named.
        assert_eq!(out.exited_count, 1);
        assert_eq!(out.exited_images.len(), 1);
        assert_eq!(out.exited_images[0].name, "old.exe");
    }

    #[test]
    fn build_sample_computes_io_rates_and_deltas_including_other_ipc() {
        let mut prev_proc = proc_raw(111, 1e7 as i64, 1e7 as i64, "io.exe");
        prev_proc.io_ops = Some(50);
        prev_proc.io_read_ops = Some(20);
        prev_proc.io_write_ops = Some(10);
        prev_proc.io_other_ops = Some(20);
        prev_proc.io_read_bytes = Some(1_000);
        prev_proc.io_write_bytes = Some(500);
        prev_proc.io_other_bytes = Some(2_000);

        let mut cur_proc = proc_raw(111, 2e7 as i64, 2e7 as i64, "io.exe");
        cur_proc.io_ops = Some(80);
        cur_proc.io_read_ops = Some(35);
        cur_proc.io_write_ops = Some(15);
        cur_proc.io_other_ops = Some(30);
        cur_proc.io_read_bytes = Some(3_000);
        cur_proc.io_write_bytes = Some(1_500);
        cur_proc.io_other_bytes = Some(4_000);

        let prev = PrevSample {
            at: Instant::now(),
            cores: vec![core(0, 0, 0)],
            procs: HashMap::from([(100, prev_proc)]),
        };
        let cores = vec![core(0, 2e7 as i64, 0)];
        let out = build_sample(
            &prev,
            &cores,
            &HashMap::from([(100, cur_proc)]),
            2.0, /* s */
        );

        let p100 = out.procs.get(&100).expect("process 100 present");
        // Δread = 2000 B / 2.0 s = 1000 B/s
        assert_eq!(p100.io_read_bps, Some(1000.0));
        assert_eq!(p100.io_read_bytes_delta, Some(2000));
        assert_eq!(p100.io_read_ops_delta, Some(15));

        // Δwrite = 1000 B / 2.0 s = 500 B/s
        assert_eq!(p100.io_write_bps, Some(500.0));
        assert_eq!(p100.io_write_bytes_delta, Some(1000));
        assert_eq!(p100.io_write_ops_delta, Some(5));

        // Δother (IPC) = 2000 B / 2.0 s = 1000 B/s
        assert_eq!(p100.io_other_bps, Some(1000.0));
        assert_eq!(p100.io_other_bytes_delta, Some(2000));
        assert_eq!(p100.io_other_ops_delta, Some(10));

        // Totals
        assert_eq!(p100.io_read_total, Some(3_000));
        assert_eq!(p100.io_write_total, Some(1_500));
        assert_eq!(p100.io_other_total, Some(4_000));
        assert_eq!(p100.io_read_ops, Some(35));
        assert_eq!(p100.io_write_ops, Some(15));
        assert_eq!(p100.io_other_ops, Some(30));
    }

    #[test]
    fn process_born_inside_window_is_credited_from_creation() {
        // 4 logical CPUs, 1 s window → capacity 4e7 per core-second.
        let prev = PrevSample {
            at: Instant::now(),
            cores: vec![core(0, 0, 0); 4],
            procs: HashMap::new(),
        };
        // New process burned 2 full core-seconds before its first sample.
        let cur = HashMap::from([(7, proc_raw(1, 1e7 as i64, 1e7 as i64, "rustc.exe"))]);
        let cores = vec![core(0, 1e7 as i64, 0); 4];
        let out = build_sample(&prev, &cores, &cur, 1.0);
        assert_eq!(out.procs.get(&7).unwrap().pct, 50.0);
        // Busy cores account 4e7, live process accounts 2e7 → rest is
        // unattributed accounting residue.
        assert_eq!(out.unattributed_pct, 50.0);
    }

    #[test]
    fn terminated_process_time_becomes_unattributed_and_named() {
        // 1 core, 1 s window: total busy 1e7, of which the surviving
        // process burned 0.2e7. The exited rustc.exe owned the rest.
        let prev = PrevSample {
            at: Instant::now(),
            cores: vec![core(0, 0, 0)],
            procs: HashMap::from([
                (10, proc_raw(1, 0, 0, "rustc.exe")),
                (11, proc_raw(1, 0, 0, "rustc.exe")),
            ]),
        };
        let cur = HashMap::from([(12, proc_raw(1, 0.2e7 as i64, 0, "cargo.exe"))]);
        let cores = vec![core(0, 1e7 as i64, 0)];
        let out = build_sample(&prev, &cores, &cur, 1.0);
        assert_eq!(out.procs.get(&12).unwrap().pct, 20.0);
        assert_eq!(out.unattributed_pct, 80.0);
        assert_eq!(out.exited_count, 2);
        assert_eq!(out.exited_images.len(), 1);
        assert_eq!(out.exited_images[0].name, "rustc.exe");
        assert_eq!(out.exited_images[0].count, 2);
    }

    #[test]
    fn image_name_decodes_all_buffer_conventions() {
        let off = Offsets::get();
        let rec = vec![0u8; off.min_size];
        let name: Vec<u16> = "rustc.exe".encode_utf16().collect();

        // Convention A: absolute pointer into the output buffer.
        let base = 0x0001_0000_0000usize; // pretend buffer base address
        let mut buf = rec.clone();
        let abs_start = base + buf.len();
        for u in &name {
            buf.extend_from_slice(&u.to_ne_bytes());
        }
        let written = buf.len();
        buf[off.image_name..off.image_name + 2]
            .copy_from_slice(&((name.len() * 2) as u16).to_ne_bytes());
        buf[off.image_name_buffer..off.image_name_buffer + std::mem::size_of::<usize>()]
            .copy_from_slice(&abs_start.to_ne_bytes());
        assert_eq!(
            &*parse_image_name(&buf, base, 0, written, &off),
            "rustc.exe",
            "absolute-pointer convention"
        );

        // Convention B: offset relative to the record start (old builds).
        let mut buf = rec.clone();
        let name_off = buf.len();
        for u in &name {
            buf.extend_from_slice(&u.to_ne_bytes());
        }
        let written = buf.len();
        buf[off.image_name..off.image_name + 2]
            .copy_from_slice(&((name.len() * 2) as u16).to_ne_bytes());
        buf[off.image_name_buffer..off.image_name_buffer + std::mem::size_of::<usize>()]
            .copy_from_slice(&name_off.to_ne_bytes());
        assert_eq!(
            &*parse_image_name(&buf, base, 0, written, &off),
            "rustc.exe",
            "record-relative convention"
        );

        // Out-of-bounds pointer → empty, never garbage.
        buf[off.image_name_buffer..off.image_name_buffer + std::mem::size_of::<usize>()]
            .copy_from_slice(&999_999usize.to_ne_bytes());
        assert_eq!(&*parse_image_name(&buf, base, 0, written, &off), "");

        // Control characters (misread layout) → rejected.
        let mut bad = rec;
        bad[off.image_name..off.image_name + 2].copy_from_slice(&4u16.to_ne_bytes());
        bad.truncate(off.min_size);
        bad.extend_from_slice(&3u16.to_ne_bytes());
        bad.extend_from_slice(&7u16.to_ne_bytes());
        let bw = bad.len();
        bad[off.image_name_buffer..off.image_name_buffer + std::mem::size_of::<usize>()]
            .copy_from_slice(&off.min_size.to_ne_bytes());
        assert_eq!(&*parse_image_name(&bad, base, 0, bw, &off), "");
        let _ = rec; // rec cloned into bad above
    }

    #[test]
    fn spi_offsets_match_struct_layout() {
        let off = Offsets::get();
        assert_eq!(
            off.working_set_private,
            std::mem::offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1)
        );
        assert_eq!(
            off.working_set,
            std::mem::offset_of!(SYSTEM_PROCESS_INFORMATION, WorkingSetSize)
        );
        assert_eq!(
            off.peak_working_set,
            std::mem::offset_of!(SYSTEM_PROCESS_INFORMATION, PeakWorkingSetSize)
        );
        assert_eq!(
            off.commit,
            std::mem::offset_of!(SYSTEM_PROCESS_INFORMATION, PagefileUsage)
        );
        assert_eq!(
            off.handle_count,
            std::mem::offset_of!(SYSTEM_PROCESS_INFORMATION, HandleCount)
        );
        assert!(off.min_size <= std::mem::size_of::<SYSTEM_PROCESS_INFORMATION>());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn live_kernel_table_yields_plausible_working_set_private() {
        let mut acc = CpuLoadAccountant::new();
        let procs = acc.query_procs().expect("NtQuerySystemInformation");
        assert!(procs.len() > 10, "implausibly small process table");
        let with_pws = procs.values().filter(|p| p.working_set_private > 0).count();
        assert!(
            with_pws * 2 >= procs.len(),
            "only {with_pws}/{} processes report private working set",
            procs.len()
        );
        for p in procs.values() {
            if p.working_set > 0 {
                assert!(
                    p.working_set_private <= p.working_set,
                    "{} reports private ws {} > total ws {}",
                    p.name,
                    p.working_set_private,
                    p.working_set
                );
            }
        }
    }

    #[test]
    fn is_suspended_handles_identity_and_skew() {
        let mut load = CpuLoadAccountant::new();
        load.suspended.insert(1234, 1_700_000_000);

        // Unknown PID returns false
        assert!(!load.is_suspended(9999, Some(1_700_000_000)));

        // Exact match
        assert!(load.is_suspended(1234, Some(1_700_000_000)));

        // 1-second skew tolerated
        assert!(load.is_suspended(1234, Some(1_700_000_001)));
        assert!(load.is_suspended(1234, Some(1_699_999_999)));

        // 2-second difference rejected (e.g. recycled PID)
        assert!(!load.is_suspended(1234, Some(1_700_000_002)));
        assert!(!load.is_suspended(1234, Some(1_699_999_998)));

        // None expected start accepts current snapshot's kernel determination
        assert!(load.is_suspended(1234, None));
    }

    #[test]
    fn is_process_live_handles_identity_and_skew() {
        let mut load = CpuLoadAccountant::new();
        // Warm up with mock process table
        let mut procs = HashMap::new();
        procs.insert(
            1234,
            ProcRaw {
                // 1_700_000_000s in 100ns units since 1601
                create_time: (1_700_000_000 + 11_644_473_600) * 10_000_000,
                kernel: 0,
                user: 0,
                base_priority: 8,
                session_id: 1,
                handle_count: 10,
                thread_count: 4,
                working_set: 1024,
                working_set_private: 512,
                peak_working_set: 2048,
                commit: 1024,
                name: "test.exe".into(),
                parent_pid: 5678,
                hard_faults: None,
                io_ops: None,
                io_read_bytes: None,
                io_write_bytes: None,
                io_other_bytes: None,
                io_read_ops: None,
                io_write_ops: None,
                io_other_ops: None,
            },
        );
        load.prev = Some(PrevSample {
            at: Instant::now(),
            cores: vec![],
            procs,
        });

        // Unknown PID returns false (terminated / zombie)
        assert!(!load.is_process_live(9999, Some(1_700_000_000)));
        assert!(!load.is_process_live(9999, None));

        // Exact match
        assert!(load.is_process_live(1234, Some(1_700_000_000)));

        // 1-second skew tolerated
        assert!(load.is_process_live(1234, Some(1_700_000_001)));
        assert!(load.is_process_live(1234, Some(1_699_999_999)));
        assert_eq!(load.base_priority(1234, Some(1_700_000_001)), Some(8));
        assert_eq!(load.base_priority(1234, Some(1_699_999_999)), Some(8));
        assert_eq!(load.session_id_of(1234, Some(1_700_000_001)), Some(1));
        assert_eq!(load.working_set_of(1234, Some(1_700_000_001)), Some(1024));
        assert_eq!(load.handle_count_of(1234, Some(1_700_000_001)), Some(10));
        assert_eq!(load.thread_count_of(1234, Some(1_700_000_001)), Some(4));
        assert_eq!(load.parent_pid_of(1234, Some(1_700_000_001)), Some(5678));

        // 2-second difference rejected (recycled PID)
        assert!(!load.is_process_live(1234, Some(1_700_000_002)));
        assert!(!load.is_process_live(1234, Some(1_699_999_998)));
        assert_eq!(load.base_priority(1234, Some(1_700_000_002)), None);
        assert_eq!(load.session_id_of(1234, Some(1_700_000_002)), None);
        assert_eq!(load.working_set_of(1234, Some(1_700_000_002)), None);
        assert_eq!(load.handle_count_of(1234, Some(1_700_000_002)), None);
        assert_eq!(load.thread_count_of(1234, Some(1_700_000_002)), None);
        assert_eq!(load.parent_pid_of(1234, Some(1_700_000_002)), None);

        // None expected start accepts presence
        assert!(load.is_process_live(1234, None));

        // A table older than PROC_TABLE_MAX_AGE proves nothing: a process
        // created after the last successful query is legitimately missing
        // from it, and must not be evicted from the snapshot.
        let stale_at = Instant::now()
            .checked_sub(PROC_TABLE_MAX_AGE + std::time::Duration::from_secs(1))
            .expect("instant far enough from the epoch");
        load.prev.as_mut().expect("warmed up").at = stale_at;
        assert!(load.is_process_live(9999, Some(1_700_000_000)));
        assert!(load.is_process_live(1234, Some(1_700_000_002)));
    }

    #[test]
    fn high_res_matches_start_epoch_and_is_suspended_reject_same_second_reuse() {
        let ft_a = 133_500_000_000_000_000i64;
        let ft_b = ft_a + 10_000;
        let ts_a = filetime_to_unix_ticks(ft_a).expect("ticks A");
        let ts_b = filetime_to_unix_ticks(ft_b).expect("ticks B");

        assert!(matches_start_epoch(Some(ts_a), ft_a));
        assert!(
            !matches_start_epoch(Some(ts_a), ft_b),
            "same-second FILETIME must not match a recycled process"
        );

        let mut accountant = CpuLoadAccountant::new();
        accountant.suspended.insert(42, ts_a);
        assert!(accountant.is_suspended(42, Some(ts_a)));
        assert!(!accountant.is_suspended(42, Some(ts_b)));
    }

    #[test]
    fn process_table_freshness_starts_false_and_tracks_successful_sample() {
        let mut accountant = CpuLoadAccountant::new();
        assert!(
            !accountant.last_process_table_fresh(),
            "before any query, process table must not claim freshness"
        );
        let _ = accountant.sample();
        assert!(
            accountant.last_process_table_fresh(),
            "after a successful SystemProcessInformation query, freshness must be true even on tick 1"
        );
    }
}
