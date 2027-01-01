//! PDH (Performance Data Helper) wrappers.
//!
//! Architecture (implement.md §6.4/§13): counters are split into independent
//! query groups — [`GpuPdh`] (GPU Engine + GPU Process Memory) and
//! [`DiskPdh`] (PhysicalDisk). Each group opens its own query lazily and is
//! only kept warm while the UI's [`TelemetryDemand`] asks for it (+ a
//! keep-alive window), so the default Processes page never initializes GPU
//! wildcard counters at all.
//!
//! GPU engine identity is preserved: PDH instance strings carry pid, LUID,
//! physical adapter index, engine index and engine type, parsed into typed
//! records ([`GpuEngineRecord`]/[`GpuMemRecord`]) instead of being summed
//! into one global number.

use std::collections::HashMap;
use std::time::{Duration, Instant};
use tm_core::demand::TelemetryDemand;
use windows::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::core::PCWSTR;

use super::win32::buffer::{AlignedBuf, pod, read_unaligned};
use super::win32::{info, wide};

pod! { MemoryListInformation, PDH_FMT_COUNTERVALUE_ITEM_W }

/// Keep an expensive provider warm this long after its demand disappeared,
/// so tab flips do not rebuild PDH queries constantly.
const KEEPALIVE: Duration = Duration::from_secs(30);

/// Adapter LUID parsed out of PDH instance names / reported by DXGI.
pub type RawLuid = tm_core::model::AdapterLuid;

// ------------------------------------------------------------------ parsing

/// Typed parse of a GPU Engine PDH instance string, e.g.
/// `pid_1276_luid_0x00000000_0x0000E1A5_phys_0_eng_3_engtype_VideoDecode`.
/// Fields after `engtype_` may contain further underscores; `phys`, `eng`
/// and `engtype` are optional on some builds/instances — unknown shapes are
/// preserved as far as possible instead of dropped.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedGpuInstance {
    pub pid: Option<u32>,
    pub luid: Option<RawLuid>,
    pub phys_index: Option<u32>,
    /// Preserved from the instance string; used by tests and future
    /// engine-level displays.
    #[allow(dead_code)]
    pub engine_index: Option<u32>,
    pub engine_type: Option<String>,
}

pub fn parse_gpu_instance(instance: &str) -> ParsedGpuInstance {
    let mut out = ParsedGpuInstance::default();
    let parts: Vec<&str> = instance.split('_').collect();
    let mut i = 0;
    while i < parts.len() {
        match parts[i] {
            "pid" if i + 1 < parts.len() => {
                out.pid = parts[i + 1].parse().ok();
            }
            "luid" if i + 2 < parts.len() => {
                // Two hex chunks: high part first ("0x00000000"), then low.
                let hi = u32::from_str_radix(parts[i + 1].trim_start_matches("0x"), 16).ok();
                let lo = u32::from_str_radix(parts[i + 2].trim_start_matches("0x"), 16).ok();
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    // DXGI LUID HighPart is an i32 bit pattern.
                    out.luid = Some(RawLuid {
                        high: hi as i32,
                        low: lo,
                    });
                } else {
                    // Non-hex LUID chunks: skip the second chunk so we do not
                    // misparse it as another field.
                    i += 1;
                }
            }
            "phys" if i + 1 < parts.len() => {
                out.phys_index = parts[i + 1].parse().ok();
            }
            "eng" if i + 1 < parts.len() => {
                out.engine_index = parts[i + 1].parse().ok();
            }
            "engtype" => {
                // Everything until the end belongs to the type name.
                out.engine_type = Some(parts[i + 1..].join("_"));
                break;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Utilization of one engine instance of one process on one adapter.
#[derive(Debug, Clone)]
pub struct GpuEngineRecord {
    pub luid: RawLuid,
    pub pid: Option<u32>,
    pub phys_index: Option<u32>,
    /// Preserved from the instance string; used by tests and future
    /// engine-level displays.
    #[allow(dead_code)]
    pub engine_index: Option<u32>,
    /// e.g. "3D", "Copy", "VideoDecode"; unknown types are preserved.
    pub engine_type: String,
    pub utilization_pct: f32,
}

/// Memory usage of one adapter (from `\GPU Adapter Memory(*)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuAdapterMemRecord {
    pub luid: RawLuid,
    pub dedicated_available: bool,
    pub shared_available: bool,
    pub dedicated_bytes: u64,
    pub shared_bytes: u64,
}

/// Memory usage of one process on one adapter (from `\GPU Process Memory(*)`).
#[derive(Debug, Clone, Copy, Default)]
pub struct GpuMemRecord {
    pub luid: Option<RawLuid>,
    pub pid: Option<u32>,
    pub dedicated_bytes: u64,
    pub shared_bytes: u64,
}

// ------------------------------------------------------------------ disk

/// Per-disk performance sample.
#[derive(Debug, Clone, Default)]
pub struct DiskPerf {
    /// Raw instance name, e.g. "0 C:".
    pub instance: String,
    pub active_pct: f32,
    pub read_bps: f64,
    pub write_bps: f64,
    pub avg_resp_ms: f32,
}

impl DiskPerf {
    pub fn matches_mount(&self, mount: &str) -> bool {
        let m = mount.trim_end_matches(['\\', '/']);
        if m.is_empty() {
            return false;
        }
        // The instance is the disk number followed by EVERY volume on it:
        // "0 C:" or "0 C: D:". Matching only the tail left C: without
        // counters whenever a second partition shared its disk.
        self.instance
            .split_whitespace()
            .skip(1)
            .any(|volume| volume.eq_ignore_ascii_case(m))
    }
}

// ------------------------------------------------------------------ plumbing

struct Counter {
    handle: PDH_HCOUNTER,
    path: &'static str,
}

/// A single lazily-opened PDH query group with rate-counter warm-up.
struct QueryGroup {
    query: Option<PDH_HQUERY>,
    counters: Vec<Counter>,
    collections_done: u32,
    warm: bool,
    scratch: AlignedBuf,
    last_needed: Instant,
}

impl QueryGroup {
    fn new() -> Self {
        Self {
            query: None,
            counters: Vec::new(),
            collections_done: 0,
            warm: false,
            scratch: AlignedBuf::zeroed(0),
            last_needed: Instant::now(),
        }
    }

    fn open(&mut self, paths: &[&'static str]) {
        if self.query.is_some() || paths.is_empty() {
            return;
        }
        let mut query = PDH_HQUERY::default();
        // SAFETY: `query` is a live output and the data source is absent.
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if status != 0 {
            tracing::debug!(
                status,
                "PdhOpenQueryW failed; perf counter group unavailable"
            );
            return;
        }
        for path in paths {
            let name = wide(path);
            let mut handle = PDH_HCOUNTER::default();
            // SAFETY: the query is open, `name` is NUL-terminated, and
            // `handle` is a live output.
            let status =
                unsafe { PdhAddEnglishCounterW(query, PCWSTR(name.as_ptr()), 0, &mut handle) };
            if status != 0 {
                tracing::debug!(status, path, "PdhAddEnglishCounterW failed");
                continue;
            }
            self.counters.push(Counter { handle, path });
        }
        tracing::info!(counters = self.counters.len(), "PDH query group opened");
        self.query = Some(query);
        self.collections_done = 0;
        self.warm = false;
    }

    fn close(&mut self) {
        if let Some(q) = self.query.take() {
            // SAFETY: the query is open and is closed once. That frees its
            // counters too, whose handles are dropped right below.
            unsafe {
                let _ = PdhCloseQuery(q);
            }
        }
        self.counters.clear();
        self.warm = false;
        self.collections_done = 0;
    }

    fn is_open(&self) -> bool {
        self.query.is_some()
    }

    /// Collect exactly once per tick; returns false while unavailable or
    /// still warming (rate counters need two samples).
    fn collect(&mut self) -> bool {
        if !self.is_open() {
            return false;
        }
        self.last_needed = Instant::now();
        let q = self.query.expect("checked");
        // SAFETY: the query is open.
        if unsafe { PdhCollectQueryData(q) } != 0 {
            return false;
        }
        self.collections_done = self.collections_done.saturating_add(1);
        if !self.warm {
            if self.collections_done >= 2 {
                self.warm = true;
            } else {
                return false;
            }
        }
        true
    }

    /// Tear down when demand has been gone for longer than the keep-alive.
    fn maybe_sleep(&mut self, needed: bool) {
        if needed {
            self.last_needed = Instant::now();
        } else if self.is_open() && self.last_needed.elapsed() > KEEPALIVE {
            tracing::debug!("PDH query group going to sleep (no demand)");
            self.close();
        }
    }

    /// The value of each instance that has one. An instance that was not there at the
    /// previous collection has no rate yet: PDH reports 0 for it, marked as invalid.
    /// Taken at its word, a drive that was just plugged in would be 0 % idle.
    fn read_pairs(&mut self, handle: PDH_HCOUNTER) -> Vec<(String, f64)> {
        let mut size: u32 = 0;
        let mut count: u32 = 0;
        // SAFETY: `handle` is a counter of this group's open query. Without a
        // buffer the call only reports the size it needs.
        let _status = unsafe {
            PdhGetFormattedCounterArrayW(handle, PDH_FMT_DOUBLE, &mut size, &mut count, None)
        };
        if size == 0 {
            return Vec::new();
        }
        self.scratch.resize(size as usize);
        let buf = &mut self.scratch;
        // SAFETY: as above, and `size` is the length of the buffer.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                handle,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                Some(buf.as_mut_ptr().cast()),
            )
        };
        if status != 0 {
            return Vec::new();
        }
        let items: &[PDH_FMT_COUNTERVALUE_ITEM_W] =
            buf.records(0, count as usize).unwrap_or_default();
        items
            .iter()
            .filter(|item| {
                matches!(
                    item.FmtValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                )
            })
            .map(|item| {
                // SAFETY: `PDH_FMT_DOUBLE` asks for this member of the union,
                // and any eight bytes are a valid `f64`.
                let value = unsafe { item.FmtValue.Anonymous.doubleValue };
                (buf.text(item.szName).unwrap_or_default(), value)
            })
            .collect()
    }
}

// SAFETY: a PDH handle is not tied to the thread that opened it, and the group
// owns its handles: moving it moves every use of them.
unsafe impl Send for QueryGroup {}

const GPU_ENGINE_PATH: &str = "\\GPU Engine(*)\\Utilization Percentage";
const GPU_ADAPTER_MEM_DEDICATED: &str = "\\GPU Adapter Memory(*)\\Dedicated Usage";
const GPU_ADAPTER_MEM_SHARED: &str = "\\GPU Adapter Memory(*)\\Shared Usage";
const GPU_PROCESS_MEM_DEDICATED: &str = "\\GPU Process Memory(*)\\Dedicated Usage";
const GPU_PROCESS_MEM_SHARED: &str = "\\GPU Process Memory(*)\\Shared Usage";
const DISK_IDLE: &str = "\\PhysicalDisk(*)\\% Idle Time";
const DISK_READ: &str = "\\PhysicalDisk(*)\\Disk Read Bytes/sec";
const DISK_WRITE: &str = "\\PhysicalDisk(*)\\Disk Write Bytes/sec";
const DISK_SEC: &str = "\\PhysicalDisk(*)\\Avg. Disk sec/Transfer";
/// Task-Manager-style current speed source: base clock × this percentage.
/// sysinfo's frequency (CallNtPowerInformation CurrentMhz) reports the fixed
/// nominal clock on modern Windows, so it cannot show real-time speed.
const CPU_PERF_PCT: &str = "\\Processor Information(_Total)\\% Processor Performance";
/// Interrupt and DPC servicing shares. Not chargeable to any process, so
/// without them heavy driver work would look like unexplained "ghost" CPU on
/// the process pages (native TM shows their sum as the "System interrupts"
/// row). Only the fallback for core records without the servicing fields —
/// see `cpu_load::LoadSample::interrupt_pct`.
const CPU_INTERRUPT_PCT: &str = "\\Processor Information(_Total)\\% Interrupt Time";
const CPU_DPC_PCT: &str = "\\Processor Information(_Total)\\% DPC Time";

/// Open a wanted group, or re-open one that went to sleep.
///
/// A sleeping group stays in its slot (closed) so its failure state and
/// scratch buffer survive; checking the slot for `None` therefore never
/// woke it again, and GPU, disk and CPU-speed telemetry stayed "—" for the
/// rest of the session after one 30 s spell without demand (window hidden to
/// the tray, or another page shown). A group whose query cannot be opened at
/// all — or, with `require_counters`, opens without any counter — is marked
/// failed so it is not retried every tick.
fn wake(
    slot: &mut Option<QueryGroup>,
    failed: &mut bool,
    paths: &[&'static str],
    require_counters: bool,
) {
    let group = slot.get_or_insert_with(QueryGroup::new);
    if group.is_open() {
        return;
    }
    group.open(paths);
    if !group.is_open() || (require_counters && group.counters.is_empty()) {
        *failed = true;
    }
}

/// Split PDH state: each expensive provider warms up only on demand.
pub struct PdhCounters {
    gpu: Option<QueryGroup>,
    disk: Option<QueryGroup>,
    /// Single-instance CPU speed counter (cheap, but demand-gated like the
    /// rest so the sampling tick stays free of unneeded collections).
    cpu: Option<QueryGroup>,
    /// Interrupt-time counter, kept warm whenever the process tables are
    /// shown so the CPU residual can be split into interrupts vs. rest.
    interrupt: Option<QueryGroup>,
    gpu_failed: bool,
    disk_failed: bool,
    cpu_failed: bool,
    interrupt_failed: bool,
}

impl Default for PdhCounters {
    fn default() -> Self {
        Self::new()
    }
}

impl PdhCounters {
    pub fn new() -> Self {
        Self {
            gpu: None,
            disk: None,
            cpu: None,
            interrupt: None,
            gpu_failed: false,
            disk_failed: false,
            cpu_failed: false,
            interrupt_failed: false,
        }
    }

    /// Collect all *open* groups once per tick. Opening happens here based on
    /// demand; closing (after keep-alive) also happens here.
    pub fn tick(&mut self, demand: TelemetryDemand) {
        // --- GPU group ---
        let want_gpu = demand.any_gpu() && !self.gpu_failed;
        if want_gpu {
            wake(
                &mut self.gpu,
                &mut self.gpu_failed,
                &[
                    GPU_ENGINE_PATH,
                    GPU_ADAPTER_MEM_DEDICATED,
                    GPU_ADAPTER_MEM_SHARED,
                    GPU_PROCESS_MEM_DEDICATED,
                    GPU_PROCESS_MEM_SHARED,
                ],
                false,
            );
        }
        if let Some(g) = &mut self.gpu {
            if g.is_open() {
                g.collect();
            }
            g.maybe_sleep(want_gpu);
        }

        // --- Disk group ---
        let want_disk = demand.wants(TelemetryDemand::DISK_RATE) && !self.disk_failed;
        if want_disk {
            wake(
                &mut self.disk,
                &mut self.disk_failed,
                &[DISK_IDLE, DISK_READ, DISK_WRITE, DISK_SEC],
                false,
            );
        }
        if let Some(d) = &mut self.disk {
            if d.is_open() {
                d.collect();
            }
            d.maybe_sleep(want_disk);
        }

        // --- CPU speed group ---
        let want_cpu = demand.wants(TelemetryDemand::CPU_SPEED) && !self.cpu_failed;
        if want_cpu {
            // A missing counter path (not just a failed query) also counts as
            // failure here → fall back to the nominal frequency instead of
            // rendering "—" forever.
            wake(&mut self.cpu, &mut self.cpu_failed, &[CPU_PERF_PCT], true);
        }
        if let Some(c) = &mut self.cpu {
            if c.is_open() {
                c.collect();
            }
            c.maybe_sleep(want_cpu);
        }

        // --- Interrupt time group (core demand: needed to explain the CPU
        // residual on the Processes page, not only the Performance page) ---
        let want_interrupt = demand.wants(TelemetryDemand::CORE_PROCESS) && !self.interrupt_failed;
        if want_interrupt {
            wake(
                &mut self.interrupt,
                &mut self.interrupt_failed,
                &[CPU_INTERRUPT_PCT, CPU_DPC_PCT],
                true,
            );
        }
        if let Some(g) = &mut self.interrupt {
            if g.is_open() {
                g.collect();
            }
            g.maybe_sleep(want_interrupt);
        }
    }

    fn counters_snapshot(g: &mut QueryGroup) -> Vec<(PDH_HCOUNTER, &'static str)> {
        g.counters.iter().map(|c| (c.handle, c.path)).collect()
    }

    /// LUID-preserving GPU engine samples from data already collected this
    /// tick via [`tick`]. Returns None while GPU counters unavailable/warming.
    pub fn read_gpu_engines(&mut self) -> Option<Vec<GpuEngineRecord>> {
        let g = self.gpu.as_mut()?;
        if !g.is_open() || !g.warm {
            return None;
        }
        let mut out = Vec::new();
        for (handle, path) in Self::counters_snapshot(g) {
            if path != GPU_ENGINE_PATH {
                continue;
            }
            for (instance, v) in g.read_pairs(handle) {
                if v < 0.0 {
                    continue;
                }
                let p = parse_gpu_instance(&instance);
                let Some(luid) = p.luid else { continue };
                out.push(GpuEngineRecord {
                    luid,
                    pid: p.pid,
                    phys_index: p.phys_index,
                    engine_index: p.engine_index,
                    engine_type: p.engine_type.unwrap_or_else(|| "Unknown".into()),
                    utilization_pct: v.clamp(0.0, 100.0) as f32,
                });
            }
        }
        Some(out)
    }

    /// Per-adapter GPU memory records (dedicated/shared per LUID from `\GPU Adapter Memory`).
    pub fn read_gpu_adapter_memory(&mut self) -> Option<Vec<GpuAdapterMemRecord>> {
        let g = self.gpu.as_mut()?;
        if !g.is_open() || !g.warm {
            return None;
        }
        let mut ded: HashMap<RawLuid, u64> = HashMap::new();
        let mut shared: HashMap<RawLuid, u64> = HashMap::new();
        let mut luids: Vec<RawLuid> = Vec::new();

        for (handle, path) in Self::counters_snapshot(g) {
            match path {
                GPU_ADAPTER_MEM_DEDICATED | GPU_ADAPTER_MEM_SHARED => {}
                _ => continue,
            }
            let dedicated = path == GPU_ADAPTER_MEM_DEDICATED;
            for (instance, v) in g.read_pairs(handle) {
                let p = parse_gpu_instance(&instance);
                let Some(luid) = p.luid else { continue };
                let slot = if dedicated { &mut ded } else { &mut shared };
                *slot.entry(luid).or_insert(0) += v.max(0.0) as u64;
                if !luids.contains(&luid) {
                    luids.push(luid);
                }
            }
        }
        let mut out: Vec<GpuAdapterMemRecord> = luids
            .into_iter()
            .map(|luid| GpuAdapterMemRecord {
                luid,
                dedicated_available: ded.contains_key(&luid),
                shared_available: shared.contains_key(&luid),
                dedicated_bytes: ded.get(&luid).copied().unwrap_or(0),
                shared_bytes: shared.get(&luid).copied().unwrap_or(0),
            })
            .collect();
        out.sort_by_key(|r| (r.luid.high, r.luid.low));
        Some(out)
    }

    /// Per-process GPU memory records (dedicated/shared per LUID+PID).
    pub fn read_gpu_memory(&mut self) -> Option<Vec<GpuMemRecord>> {
        let g = self.gpu.as_mut()?;
        if !g.is_open() || !g.warm {
            return None;
        }
        // key: (luid bits, pid)
        let key = |l: Option<RawLuid>, pid: Option<u32>| {
            (
                l.map(|x| ((x.high as i64) << 32) | x.low as i64)
                    .unwrap_or(-1),
                pid.unwrap_or(u32::MAX),
            )
        };
        let mut ded: HashMap<(i64, u32), u64> = HashMap::new();
        let mut shared: HashMap<(i64, u32), u64> = HashMap::new();
        let mut meta: HashMap<(i64, u32), (Option<RawLuid>, Option<u32>)> = HashMap::new();

        for (handle, path) in Self::counters_snapshot(g) {
            match path {
                GPU_PROCESS_MEM_DEDICATED | GPU_PROCESS_MEM_SHARED => {}
                _ => continue,
            }
            let dedicated = path == GPU_PROCESS_MEM_DEDICATED;
            for (instance, v) in g.read_pairs(handle) {
                let p = parse_gpu_instance(&instance);
                let k = key(p.luid, p.pid);
                let slot = if dedicated { &mut ded } else { &mut shared };
                *slot.entry(k).or_insert(0) += v.max(0.0) as u64;
                meta.insert(k, (p.luid, p.pid));
            }
        }
        let mut out: Vec<GpuMemRecord> = meta
            .into_iter()
            .map(|(k, (luid, pid))| GpuMemRecord {
                luid,
                pid,
                dedicated_bytes: ded.get(&k).copied().unwrap_or(0),
                shared_bytes: shared.get(&k).copied().unwrap_or(0),
            })
            .collect();
        out.sort_by_key(|r| (r.luid.map(|l| l.low).unwrap_or(0), r.pid.unwrap_or(0)));
        Some(out)
    }

    /// Average `% Processor Performance` (percent of nominal frequency) from
    /// data already collected this tick. None while the counter is warming
    /// up, sleeping, or unavailable on this system; non-positive raw values
    /// are treated as unusable rather than reported.
    pub fn read_cpu_perf_pct(&mut self) -> Option<f32> {
        let g = self.cpu.as_mut()?;
        if !g.is_open() || !g.warm {
            return None;
        }
        for (handle, path) in Self::counters_snapshot(g) {
            if path != CPU_PERF_PCT {
                continue;
            }
            let pairs = g.read_pairs(handle);
            if pairs.is_empty() {
                continue;
            }
            let usable: Vec<f64> = pairs
                .into_iter()
                .map(|(_, v)| v)
                .filter(|v| *v > 0.0)
                .collect();
            if !usable.is_empty() {
                let avg = usable.iter().sum::<f64>() / usable.len() as f64;
                return Some(avg as f32);
            }
        }
        None
    }

    /// True when the CPU speed counter could not be opened at all this
    /// session (system without the counter) — callers fall back to the
    /// nominal frequency instead of showing "—" forever.
    pub fn cpu_counter_failed(&self) -> bool {
        self.cpu_failed
    }

    /// Interrupt + DPC servicing share (percent of total capacity) from data
    /// already collected this tick. None while unavailable or warming up, or
    /// when either counter is missing — interrupt time alone left every DPC
    /// in "Terminated processes". Callers must treat None as unknown, never
    /// as zero.
    pub fn read_interrupt_pct(&mut self) -> Option<f32> {
        let g = self.interrupt.as_mut()?;
        if !g.is_open() || !g.warm {
            return None;
        }
        let mut read = |wanted: &str| -> Option<f64> {
            for (handle, path) in Self::counters_snapshot(g) {
                if path != wanted {
                    continue;
                }
                let usable: Vec<f64> = g
                    .read_pairs(handle)
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(|v| *v >= 0.0)
                    .collect();
                if !usable.is_empty() {
                    return Some(usable.iter().sum::<f64>() / usable.len() as f64);
                }
            }
            None
        };
        let interrupts = read(CPU_INTERRUPT_PCT)?;
        let dpcs = read(CPU_DPC_PCT)?;
        Some(((interrupts + dpcs) as f32).clamp(0.0, 100.0))
    }

    /// Disk performance samples from data already collected this tick.
    pub fn read_disks(&mut self) -> Vec<DiskPerf> {
        let Some(d) = self.disk.as_mut() else {
            return Vec::new();
        };
        if !d.is_open() || !d.warm {
            return Vec::new();
        }
        let mut idle: HashMap<String, f64> = HashMap::new();
        let mut read: HashMap<String, f64> = HashMap::new();
        let mut write: HashMap<String, f64> = HashMap::new();
        let mut sec: HashMap<String, f64> = HashMap::new();
        for (handle, path) in Self::counters_snapshot(d) {
            match path {
                DISK_IDLE => {
                    for (n, v) in d.read_pairs(handle) {
                        idle.insert(n, v);
                    }
                }
                DISK_READ => {
                    for (n, v) in d.read_pairs(handle) {
                        read.insert(n, v);
                    }
                }
                DISK_WRITE => {
                    for (n, v) in d.read_pairs(handle) {
                        write.insert(n, v);
                    }
                }
                DISK_SEC => {
                    for (n, v) in d.read_pairs(handle) {
                        sec.insert(n, v);
                    }
                }
                _ => {}
            }
        }
        let mut instances: Vec<String> = idle.keys().cloned().collect();
        instances.sort();
        instances
            .into_iter()
            .map(|inst| {
                let idle_pct = idle.get(&inst).copied().unwrap_or(100.0);
                DiskPerf {
                    active_pct: (100.0 - idle_pct).clamp(0.0, 100.0) as f32,
                    read_bps: read.get(&inst).copied().unwrap_or(0.0).max(0.0),
                    write_bps: write.get(&inst).copied().unwrap_or(0.0).max(0.0),
                    avg_resp_ms: (sec.get(&inst).copied().unwrap_or(0.0).max(0.0) * 1000.0) as f32,
                    instance: inst,
                }
            })
            .collect()
    }
}

impl Drop for PdhCounters {
    fn drop(&mut self) {
        if let Some(mut g) = self.gpu.take() {
            g.close();
        }
        if let Some(mut d) = self.disk.take() {
            d.close();
        }
        if let Some(mut c) = self.cpu.take() {
            c.close();
        }
        if let Some(mut g) = self.interrupt.take() {
            g.close();
        }
    }
}

impl Drop for QueryGroup {
    fn drop(&mut self) {
        self.close();
    }
}

/// How long an asynchronously collected PDH snapshot remains usable before the
/// sampler treats it as unavailable ("—") instead of presenting frozen rates.
pub const PDH_STALE_AFTER: Duration = Duration::from_secs(15);

/// The shortest time between two collections.
///
/// A rate is the difference of two collections, and PDH dates them with the coarse system
/// clock. Two within one of its ticks are no time apart: PDH then reports every rate as a
/// valid 0, so each drive was 0 % idle, i.e. 100 % active. That happened when requests
/// piled up behind a slow one, such as the first, which opens the counters (450 ms).
const MIN_RATE_WINDOW: Duration = Duration::from_millis(100);

/// Immutable snapshot of all PDH-derived metrics from one collection cycle.
#[derive(Debug, Clone)]
pub struct PdhSnapshot {
    pub collected_at: Instant,
    pub gpu_engines: Vec<GpuEngineRecord>,
    pub gpu_adapter_memory: Vec<GpuAdapterMemRecord>,
    pub gpu_memory: Vec<GpuMemRecord>,
    pub disks: Vec<DiskPerf>,
    pub cpu_perf_pct: Option<f32>,
    pub cpu_counter_failed: bool,
    pub interrupt_pct: Option<f32>,
}

impl PdhSnapshot {
    pub fn is_fresh_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.collected_at) <= PDH_STALE_AFTER
    }
}

struct AsyncPdhState {
    pending_demand: Option<TelemetryDemand>,
    latest: Option<std::sync::Arc<PdhSnapshot>>,
    shutdown: bool,
}

/// Non-blocking wrapper around [`PdhCounters`].
///
/// `PdhCollectQueryData` on wildcard GPU/Disk/Perflib counters can block for
/// multiple seconds when the machine is under extreme memory pressure or
/// DxgKrnl/Perflib lock contention. Running PDH collection on its own
/// event-driven worker thread guarantees `tm-engine` keeps publishing live
/// CPU, RAM, network, and process snapshots even if PDH stalls; stale PDH
/// readings expire cleanly to unavailable rather than freezing the app or
/// fabricating zeros.
pub struct AsyncPdhCollector {
    state: std::sync::Arc<(std::sync::Mutex<AsyncPdhState>, std::sync::Condvar)>,
    worker_started: std::sync::atomic::AtomicBool,
}

impl Default for AsyncPdhCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncPdhCollector {
    pub fn new() -> Self {
        Self {
            state: std::sync::Arc::new((
                std::sync::Mutex::new(AsyncPdhState {
                    pending_demand: None,
                    latest: None,
                    shutdown: false,
                }),
                std::sync::Condvar::new(),
            )),
            worker_started: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn ensure_worker(&self) {
        use std::sync::atomic::Ordering;
        if self.worker_started.load(Ordering::Acquire) {
            return;
        }
        if self.worker_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let shared = std::sync::Arc::clone(&self.state);
        if let Err(error) = std::thread::Builder::new()
            .name("tm-pdh".into())
            .spawn(move || pdh_worker_main(shared))
        {
            self.worker_started.store(false, Ordering::Release);
            tracing::warn!(%error, "could not start async PDH collector thread");
        }
    }

    /// Trigger a PDH collection for `demand` (coalesced if one is already
    /// pending or in flight) and immediately return the newest fresh snapshot
    /// without blocking the caller.
    pub fn request_and_read(
        &self,
        demand: TelemetryDemand,
        now: Instant,
    ) -> Option<std::sync::Arc<PdhSnapshot>> {
        self.ensure_worker();
        let (lock, condvar) = &*self.state;
        let mut guard = tm_core::sync::lock(lock);
        guard.pending_demand = Some(demand);
        let latest = guard
            .latest
            .as_ref()
            .filter(|snap| snap.is_fresh_at(now))
            .cloned();
        drop(guard);
        condvar.notify_one();
        latest
    }
}

impl Drop for AsyncPdhCollector {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.state;
        tm_core::sync::lock(lock).shutdown = true;
        condvar.notify_all();
    }
}

/// Wait for a request, and in any case until `not_before`. Requests that arrive meanwhile
/// become one, with the newest demand. `None` means the collector is gone.
fn next_request(
    (lock, condvar): &(std::sync::Mutex<AsyncPdhState>, std::sync::Condvar),
    not_before: Option<Instant>,
) -> Option<TelemetryDemand> {
    let mut guard = tm_core::sync::lock(lock);
    loop {
        if guard.shutdown {
            return None;
        }
        let too_early = not_before
            .map(|at| at.saturating_duration_since(Instant::now()))
            .filter(|left| !left.is_zero());
        guard = match too_early {
            Some(left) => {
                condvar
                    .wait_timeout(guard, left)
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0
            }
            None => {
                if let Some(demand) = guard.pending_demand.take() {
                    return Some(demand);
                }
                condvar
                    .wait(guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            }
        };
    }
}

fn pdh_worker_main(shared: std::sync::Arc<(std::sync::Mutex<AsyncPdhState>, std::sync::Condvar)>) {
    super::prioritize_current_thread();
    let mut pdh = PdhCounters::new();
    let (lock, _) = &*shared;
    let mut not_before = None;
    while let Some(demand) = next_request(&shared, not_before) {
        pdh.tick(demand);
        not_before = Some(Instant::now() + MIN_RATE_WINDOW);
        let snapshot = std::sync::Arc::new(PdhSnapshot {
            collected_at: Instant::now(),
            gpu_engines: pdh.read_gpu_engines().unwrap_or_default(),
            gpu_adapter_memory: pdh.read_gpu_adapter_memory().unwrap_or_default(),
            gpu_memory: pdh.read_gpu_memory().unwrap_or_default(),
            disks: pdh.read_disks(),
            cpu_perf_pct: pdh.read_cpu_perf_pct(),
            cpu_counter_failed: pdh.cpu_counter_failed(),
            interrupt_pct: pdh.read_interrupt_pct(),
        });

        let mut guard = tm_core::sync::lock(lock);
        if guard.shutdown {
            break;
        }
        guard.latest = Some(snapshot);
    }
}

// ------------------------------------------------------------------ misc

/// Memory details via GlobalMemoryStatusEx + GetPerformanceInfo.
pub struct WinMemory {
    pub cached: u64,
    pub commit_total: u64,
    pub commit_limit: u64,
    pub paged_pool: u64,
    pub non_paged_pool: u64,
}

pub fn query_windows_memory() -> WinMemory {
    let Some(perf) = info::performance_information() else {
        return WinMemory {
            cached: 0,
            commit_total: 0,
            commit_limit: 0,
            paged_pool: 0,
            non_paged_pool: 0,
        };
    };
    let page = perf.PageSize as u64;
    WinMemory {
        cached: perf.SystemCache as u64 * page,
        commit_total: perf.CommitTotal as u64 * page,
        commit_limit: perf.CommitLimit as u64 * page,
        paged_pool: perf.KernelPaged as u64 * page,
        non_paged_pool: perf.KernelNonpaged as u64 * page,
    }
}

/// Page-list breakdown behind the memory composition bar.
///
/// `SystemMemoryListInformation` (class 80) is not in the `windows` crate's
/// enum, so the class constant and the buffer layout are hand-written — the
/// same approach `image_path.rs` uses for its NT class. The layout is a list
/// of `SIZE_T` page counts; the priority-indexed lists are summed into single
/// figures because the bar has one segment per list, not per priority.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WinMemoryLists {
    /// Pages written to disk and now free for reuse.
    pub modified_bytes: u64,
    /// Standby (cached-but-evictable) pages, all priorities.
    pub standby_bytes: u64,
    /// Free and zeroed pages.
    pub free_bytes: u64,
}

/// `SystemMemoryListInformation`.
const SYSTEM_MEMORY_LIST_INFORMATION_CLASS: i32 = 80;
const PRIORITY_BUCKETS: usize = 8;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct MemoryListInformation {
    zero_page_count: usize,
    free_page_count: usize,
    modified_page_count: usize,
    modified_no_write_page_count: usize,
    bad_page_count: usize,
    page_count_by_priority: [usize; PRIORITY_BUCKETS],
    repurposed_count_by_priority: [usize; PRIORITY_BUCKETS],
    modified_page_count_page_file: usize,
}

/// Returns `None` when the kernel rejects the query or reports no page size;
/// the caller then leaves the model fields at 0 and the bar is not drawn —
/// never a fabricated empty list.
pub fn query_windows_memory_lists() -> Option<WinMemoryLists> {
    use windows::Wdk::System::SystemInformation::SYSTEM_INFORMATION_CLASS;

    let info: MemoryListInformation = info::nt_system(SYSTEM_INFORMATION_CLASS(
        SYSTEM_MEMORY_LIST_INFORMATION_CLASS,
    ))?;
    let page_size = info::performance_information()?.PageSize as u64;
    if page_size == 0 {
        return None;
    }
    let pages = |count: usize| count as u64 * page_size;
    let standby = info.page_count_by_priority.iter().copied().sum::<usize>();
    Some(WinMemoryLists {
        // Pages on their way to the pagefile still hold data; counting the
        // no-write variant with them keeps the bar total honest against the
        // in-use figure next to it.
        modified_bytes: pages(info.modified_page_count + info.modified_no_write_page_count),
        standby_bytes: pages(standby),
        free_bytes: pages(info.free_page_count + info.zero_page_count),
    })
}

/// System-wide handle/thread counts from GetPerformanceInfo.
pub fn global_handle_thread_count() -> (usize, usize) {
    info::performance_information().map_or((0, 0), |perf| {
        (perf.HandleCount as usize, perf.ThreadCount as usize)
    })
}

// ------------------------------------------------------------------ pagefiles

/// `SystemPageFileInformation` (class 18). Not in the `windows` crate's
/// enum; the layout has been stable since Windows NT and is what every
/// process viewer uses. Returns a `NextEntryOffset`-linked array of these
/// structs, each followed by its `PageFileName` UTF-16 bytes in the same
/// buffer.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct SystemPagefileInformation {
    next_entry_offset: u32,
    total_size_pages: u32,
    total_in_use_pages: u32,
    peak_usage_pages: u32,
    page_file_name: windows::Win32::Foundation::UNICODE_STRING,
}

pod! { SystemPagefileInformation }

/// `SystemPageFileInformation`.
const SYSTEM_PAGEFILE_INFORMATION_CLASS: i32 = 18;

/// One pagefile's raw record parsed out of the kernel buffer, before page
/// counts are multiplied by the page size and the NT path is translated.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawPagefileEntry {
    total_pages: u64,
    used_pages: u64,
    peak_pages: u64,
    /// Raw NT path as the kernel reported it ("\\??\\C:\\pagefile.sys" or
    /// "\\Device\\HarddiskVolume3\\pagefile.sys").
    nt_path: String,
}

/// Parse the `SystemPageFileInformation` buffer into raw entries.
///
/// Pure function of the buffer bytes so unit tests can hand it a synthetic
/// layout. Walks the `NextEntryOffset` chain with bounds checking at every
/// step; a corrupt offset or a name pointer outside the buffer ends the walk
/// rather than reading out of bounds. The name is read through the
/// `UNICODE_STRING`'s own `Length` field, not by scanning for a terminator.
fn parse_pagefile_buffer(buf: &[u8]) -> Vec<RawPagefileEntry> {
    let mut entries = Vec::new();
    let mut offset: usize = 0;
    let record_size = size_of::<SystemPagefileInformation>();
    while let Some(record_end) = offset.checked_add(record_size) {
        let Some(record_bytes) = buf.get(offset..record_end) else {
            break;
        };
        let Some(record) = read_unaligned::<SystemPagefileInformation>(record_bytes) else {
            break;
        };
        // The name buffer pointer is absolute (into this same allocation).
        // Validate it lies inside the buffer before reading through it.
        let name = if record.page_file_name.Buffer.is_null() {
            None
        } else {
            let ptr = record.page_file_name.Buffer.0 as usize;
            let base = buf.as_ptr() as usize;
            match ptr.checked_sub(base) {
                Some(name_offset) => {
                    let name_len = record.page_file_name.Length as usize;
                    match name_offset.checked_add(name_len) {
                        Some(name_end) => buf.get(name_offset..name_end).map(|bytes| {
                            let units: Vec<u16> = bytes
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|pair| u16::from_ne_bytes(*pair))
                                .collect();
                            String::from_utf16_lossy(&units)
                        }),
                        None => None,
                    }
                }
                None => None,
            }
        };
        entries.push(RawPagefileEntry {
            total_pages: u64::from(record.total_size_pages),
            used_pages: u64::from(record.total_in_use_pages),
            peak_pages: u64::from(record.peak_usage_pages),
            nt_path: name.unwrap_or_default(),
        });
        if record.next_entry_offset == 0 {
            break;
        }
        let Some(next) = offset.checked_add(record.next_entry_offset as usize) else {
            break;
        };
        if next <= offset {
            break;
        }
        offset = next;
    }
    entries
}

/// Strip the `\??\` prefix the kernel puts on DOS-style pagefile paths.
/// `\Device\HarddiskVolumeN\...` paths are left for the caller's device map.
fn strip_nt_prefix(path: &str) -> &str {
    path.strip_prefix("\\??\\").unwrap_or(path)
}

/// Actual per-pagefile usage from `NtQuerySystemInformation(SystemPageFileInformation)`.
///
/// Returns `None` when the kernel refuses the query or reports no page size;
/// the caller then marks pagefiles unavailable rather than showing an empty
/// list. An empty `Vec` inside `Some` means the query succeeded and the
/// system simply has no pagefile configured.
pub fn query_page_files() -> Option<Vec<tm_core::model::PageFileInfo>> {
    use windows::Wdk::System::SystemInformation::SYSTEM_INFORMATION_CLASS;

    let (buf, needed) = info::nt_system_buffer_len(
        SYSTEM_INFORMATION_CLASS(SYSTEM_PAGEFILE_INFORMATION_CLASS),
        256,
        1 << 20,
    )?;
    // When no pagefile exists, Windows returns SUCCESS with ReturnLength==0
    // and leaves the buffer zeroed. Parsing that would yield one phantom
    // empty record; zero bytes written means zero pagefiles.
    if needed == 0 {
        return Some(Vec::new());
    }
    let page_size = info::performance_information()?.PageSize as u64;
    if page_size == 0 {
        return None;
    }
    // Clamp to the buffer as defense in depth: never slice past the
    // allocation even if the reported length exceeds the bytes written.
    let needed = needed.min(buf.len());
    let raw_entries = parse_pagefile_buffer(&buf.as_slice()[..needed]);
    let entries = raw_entries
        .iter()
        .map(|raw| {
            let stripped = strip_nt_prefix(&raw.nt_path);
            let path = super::image_path::etw_dos_path(stripped);
            tm_core::model::PageFileInfo {
                path,
                total_bytes: raw.total_pages * page_size,
                used_bytes: raw.used_pages * page_size,
                peak_bytes: (raw.peak_pages > 0).then_some(raw.peak_pages * page_size),
            }
        })
        .collect();
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live kernel check of the hand-written `MEMORY_LIST_INFORMATION`
    /// layout: the page lists must sum to at most the physical total (they
    /// overlap `cached`/`used` by construction, so equality is NOT the
    /// invariant — a layout mistake shows up as a wildly larger sum).
    ///
    /// Ignored: it needs a real kernel, not a sandbox, and the counts move
    /// between the two queries.
    #[test]
    #[ignore = "reads live kernel page lists"]
    fn memory_list_layout_decodes_plausible_page_counts() {
        let Some(lists) = query_windows_memory_lists() else {
            eprintln!("kernel refused the page-list query; nothing to verify");
            return;
        };
        let perf = info::performance_information().expect("performance information");
        let total_bytes = perf.PhysicalTotal as u64 * perf.PageSize as u64;
        let sum = lists.standby_bytes + lists.free_bytes + lists.modified_bytes;
        assert!(
            sum <= total_bytes,
            "page lists sum to {sum} bytes, more than the {total_bytes} bytes of RAM"
        );
        assert!(
            lists.standby_bytes > 0 || lists.free_bytes > 0,
            "a running system always has standby or free pages; decoded {lists:?}"
        );
    }

    #[test]
    fn disk_instance_matches_every_volume_on_the_disk() {
        let perf = DiskPerf {
            instance: "0 C: D:".into(),
            ..DiskPerf::default()
        };
        assert!(perf.matches_mount("C:\\"));
        assert!(perf.matches_mount("d:"));
        assert!(!perf.matches_mount("E:\\"));
        // The disk number is not a volume.
        assert!(!perf.matches_mount("0"));
        let total = DiskPerf {
            instance: "_Total".into(),
            ..DiskPerf::default()
        };
        assert!(!total.matches_mount("C:\\"));
    }

    /// Regression: a group that slept after its keep-alive must open again
    /// once demand returns. Driven through `tick` with a real PDH query; the
    /// sleep itself is forced because the keep-alive is 30 s.
    #[test]
    fn a_sleeping_group_reopens_when_demand_returns() {
        let mut pdh = PdhCounters::new();
        pdh.tick(TelemetryDemand::CPU_SPEED);
        if pdh.cpu_failed {
            eprintln!("no Processor Information counters here; nothing to verify");
            return;
        }
        let cpu = pdh.cpu.as_mut().expect("group created on demand");
        assert!(cpu.is_open());
        cpu.close();
        pdh.tick(TelemetryDemand::CPU_SPEED);
        assert!(
            pdh.cpu.as_ref().is_some_and(QueryGroup::is_open),
            "a slept group must wake on renewed demand"
        );
    }

    #[test]
    fn gpu_pdh_instance_parser_extracts_pid_luid_engine() {
        let p = parse_gpu_instance(
            "pid_1276_luid_0x00000000_0x0000E1A5_phys_0_eng_3_engtype_VideoDecode",
        );
        assert_eq!(p.pid, Some(1276));
        assert_eq!(
            p.luid,
            Some(RawLuid {
                high: 0,
                low: 0xE1A5
            })
        );
        assert_eq!(p.phys_index, Some(0));
        assert_eq!(p.engine_index, Some(3));
        assert_eq!(p.engine_type.as_deref(), Some("VideoDecode"));

        // Real-world shape with a nonzero high part.
        let p2 = parse_gpu_instance("pid_4_luid_0x000012AB_0x0000DEAD_phys_1_eng_0_engtype_3D");
        assert_eq!(
            p2.luid,
            Some(RawLuid {
                high: 0x12AB,
                low: 0xDEAD
            })
        );
        assert_eq!(p2.phys_index, Some(1));
        assert_eq!(p2.engine_type.as_deref(), Some("3D"));

        // Unknown engine types are preserved verbatim (not dropped).
        let p3 = parse_gpu_instance(
            "pid_99_luid_0x00000000_0x00000001_phys_0_eng_7_engtype_Something_New",
        );
        assert_eq!(p3.engine_type.as_deref(), Some("Something_New"));

        // Degraded shapes still yield what they can.
        let p4 = parse_gpu_instance("pid_42_luid_0x00000000_0x00000002");
        assert_eq!(p4.pid, Some(42));
        assert_eq!(p4.engine_type, None);
        assert_eq!(p4.phys_index, None);

        // Adapter-level instance shape (from \GPU Adapter Memory(*)).
        let p5 = parse_gpu_instance("luid_0x00000000_0x0000BE0F_phys_0");
        assert_eq!(p5.pid, None);
        assert_eq!(
            p5.luid,
            Some(RawLuid {
                high: 0,
                low: 0xBE0F
            })
        );
        assert_eq!(p5.phys_index, Some(0));
    }

    // Live counter: needs two collections before a format succeeds, then
    // reports a sane percentage of the nominal frequency (real system, fast).
    #[test]
    fn cpu_perf_counter_warms_and_reads_sane_percentage() {
        let mut pdh = PdhCounters::new();
        let demand = TelemetryDemand::core().union(TelemetryDemand::CPU_SPEED);
        pdh.tick(demand);
        assert!(pdh.read_cpu_perf_pct().is_none(), "must be warming");
        if pdh.cpu_counter_failed() {
            // Exotic system without Processor Information counters.
            return;
        }
        // The counter is usable after the second collection; poll with a
        // bounded deadline instead of assuming one more tick always suffices.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let pct = loop {
            pdh.tick(demand);
            if let Some(pct) = pdh.read_cpu_perf_pct() {
                break pct;
            }
            assert!(std::time::Instant::now() < deadline, "counter never warmed");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(pct > 0.0 && pct < 10_000.0, "implausible {pct}%");
    }

    /// PDH instance strings are produced by arbitrary drivers and can contain
    /// any UTF-16 content; the parser must never panic or allocate wildly.
    #[test]
    fn arbitrary_gpu_instance_strings_never_panic() {
        let mut state = 0xDEAD_BEEF_CAFE_F00Du64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as u8
        };
        for len in 0..512 {
            let text: String = (0..len).map(|_| char::from(b' ' + (next() % 95))).collect();
            let _ = parse_gpu_instance(&text);
        }
        for probe in [
            "pid_",
            "pid__luid_",
            "luid_0x_0x_",
            "engtype_",
            "pid_4294967295_luid_0xffffffff_0xffffffff",
            "pid_99999999999999999999999",
        ] {
            let _ = parse_gpu_instance(probe);
        }
    }

    #[test]
    fn gpu_adapter_mem_counter_warms_and_reads_plausible_vram() {
        let mut pdh = PdhCounters::new();
        let demand = TelemetryDemand::core().union(TelemetryDemand::GPU_ADAPTER);
        pdh.tick(demand);
        assert!(pdh.read_gpu_adapter_memory().is_none(), "must be warming");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mems = loop {
            pdh.tick(demand);
            if let Some(mems) = pdh.read_gpu_adapter_memory() {
                break mems;
            }
            if std::time::Instant::now() >= deadline {
                // In headless VM / CI without GPU counters, return cleanly
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        for m in mems {
            assert!(m.dedicated_bytes < 1024 * 1024 * 1024 * 1024);
        }
    }

    /// Requests that queued up behind a slow collection must not be collected back to
    /// back.
    #[test]
    fn a_queued_request_waits_for_the_rate_window() {
        let state = AsyncPdhState {
            pending_demand: None,
            latest: None,
            shutdown: false,
        };
        let shared = (std::sync::Mutex::new(state), std::sync::Condvar::new());
        let not_before = Instant::now() + Duration::from_millis(60);
        let taken = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let demand = next_request(&shared, Some(not_before));
                (demand, Instant::now())
            });
            tm_core::sync::lock(&shared.0).pending_demand = Some(TelemetryDemand::DISK_RATE);
            shared.1.notify_one();
            worker.join().expect("worker")
        });
        assert_eq!(taken.0, Some(TelemetryDemand::DISK_RATE));
        assert!(taken.1 >= not_before, "collected inside the window");
        assert_eq!(tm_core::sync::lock(&shared.0).pending_demand, None);

        // Closing does not wait for the window.
        tm_core::sync::lock(&shared.0).shutdown = true;
        let hour = Instant::now() + Duration::from_secs(3600);
        assert_eq!(next_request(&shared, Some(hour)), None);
    }

    /// PDH itself: a rate over [`MIN_RATE_WINDOW`] is one, and the drives of a test
    /// machine are not all busy for its whole length.
    #[test]
    fn the_rate_window_is_long_enough_for_the_disk_counters() {
        let mut group = QueryGroup::new();
        group.open(&[DISK_IDLE]);
        let Some(handle) = group.counters.first().map(|counter| counter.handle) else {
            return; // No disk counters on this machine.
        };
        group.collect();
        let deadline = Instant::now() + MIN_RATE_WINDOW;
        while Instant::now() < deadline {
            std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
        }
        assert!(group.collect());
        let idle = group.read_pairs(handle);
        assert!(
            idle.is_empty() || idle.iter().any(|(_, pct)| *pct > 0.0),
            "{idle:?}"
        );
    }

    #[test]
    fn pdh_snapshot_expires_after_staleness_window() {
        let t0 = Instant::now();
        let snap = PdhSnapshot {
            collected_at: t0,
            gpu_engines: Vec::new(),
            gpu_adapter_memory: Vec::new(),
            gpu_memory: Vec::new(),
            disks: Vec::new(),
            cpu_perf_pct: Some(100.0),
            cpu_counter_failed: false,
            interrupt_pct: Some(1.0),
        };
        assert!(snap.is_fresh_at(t0));
        assert!(snap.is_fresh_at(t0 + PDH_STALE_AFTER));
        assert!(
            !snap.is_fresh_at(t0 + PDH_STALE_AFTER + Duration::from_millis(1)),
            "stale PDH snapshots must expire to unavailable instead of serving frozen values"
        );
    }

    /// Build a synthetic `SystemPageFileInformation` buffer with `entries`
    /// records, each followed by its UTF-16 name. The buffer is pre-allocated
    /// so the name pointers can be absolute addresses into it.
    ///
    /// `SystemPagefileInformation` layout (64-bit, `#[repr(C)]`):
    /// ```text
    ///   0..4   next_entry_offset: u32
    ///   4..8   total_size_pages: u32
    ///   8..12  total_in_use_pages: u32
    ///  12..16  peak_usage_pages: u32
    ///  16..18  UNICODE_STRING.Length: u16
    ///  18..20  UNICODE_STRING.MaximumLength: u16
    ///  20..24  padding
    ///  24..32  UNICODE_STRING.Buffer: *mut u16
    /// ```
    fn build_pagefile_buffer(entries: &[(u32, u32, u32, &str)]) -> Vec<u8> {
        const RECORD_SIZE: usize = 32;
        // First pass: compute total size and per-entry offsets.
        let mut total_size = 0usize;
        let mut offsets = Vec::new();
        for &(_, _, _, name) in entries.iter() {
            let name_bytes = name.encode_utf16().count() * 2;
            let entry_size = (RECORD_SIZE + name_bytes).div_ceil(8) * 8;
            offsets.push((total_size, entry_size, name_bytes));
            total_size += entry_size;
        }
        let mut buf = vec![0u8; total_size];
        let base = buf.as_ptr() as usize;
        for (i, &(total, used, peak, name)) in entries.iter().enumerate() {
            let (entry_offset, entry_size, name_bytes) = offsets[i];
            let name_units: Vec<u16> = name.encode_utf16().collect();
            let next_offset = if i + 1 < entries.len() {
                entry_size as u32
            } else {
                0
            };
            let name_ptr = (base + entry_offset + RECORD_SIZE) as u64;
            // Write the record fields at their exact offsets.
            buf[entry_offset..entry_offset + 4].copy_from_slice(&next_offset.to_ne_bytes());
            buf[entry_offset + 4..entry_offset + 8].copy_from_slice(&total.to_ne_bytes());
            buf[entry_offset + 8..entry_offset + 12].copy_from_slice(&used.to_ne_bytes());
            buf[entry_offset + 12..entry_offset + 16].copy_from_slice(&peak.to_ne_bytes());
            buf[entry_offset + 16..entry_offset + 18]
                .copy_from_slice(&(name_bytes as u16).to_ne_bytes());
            buf[entry_offset + 18..entry_offset + 20]
                .copy_from_slice(&(name_bytes as u16).to_ne_bytes());
            // Bytes 20..24 are padding (already zero).
            buf[entry_offset + 24..entry_offset + 32].copy_from_slice(&name_ptr.to_ne_bytes());
            // Write the name bytes right after the record.
            let name_offset = entry_offset + RECORD_SIZE;
            for (j, unit) in name_units.iter().enumerate() {
                buf[name_offset + j * 2..name_offset + j * 2 + 2]
                    .copy_from_slice(&unit.to_ne_bytes());
            }
        }
        buf
    }

    #[test]
    fn pagefile_buffer_parses_two_entries_with_byte_math() {
        let buf = build_pagefile_buffer(&[
            (1000, 250, 500, "\\??\\C:\\pagefile.sys"),
            (2000, 1000, 1500, "\\??\\D:\\pagefile.sys"),
        ]);
        let entries = parse_pagefile_buffer(&buf);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].total_pages, 1000);
        assert_eq!(entries[0].used_pages, 250);
        assert_eq!(entries[0].peak_pages, 500);
        assert_eq!(entries[0].nt_path, "\\??\\C:\\pagefile.sys");
        assert_eq!(entries[1].total_pages, 2000);
        assert_eq!(entries[1].used_pages, 1000);
        assert_eq!(entries[1].peak_pages, 1500);
        assert_eq!(entries[1].nt_path, "\\??\\D:\\pagefile.sys");
    }

    #[test]
    fn pagefile_buffer_stops_at_zero_next_entry_offset() {
        // Single entry: next_entry_offset = 0 terminates the walk.
        let buf = build_pagefile_buffer(&[(4096, 128, 256, "\\??\\C:\\pagefile.sys")]);
        let entries = parse_pagefile_buffer(&buf);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].nt_path, "\\??\\C:\\pagefile.sys");
    }

    #[test]
    fn pagefile_buffer_empty_input_yields_no_entries() {
        assert!(parse_pagefile_buffer(&[]).is_empty());
        assert!(parse_pagefile_buffer(&[0u8; 8]).is_empty());
    }

    /// Regression: when no pagefile exists, Windows returns SUCCESS with
    /// ReturnLength==0 and leaves the buffer zeroed. Parsing the full
    /// zeroed buffer yields one phantom all-zero record; slicing to the
    /// reported length (0) yields none. `query_page_files` now slices.
    #[test]
    fn pagefile_zeroed_buffer_sliced_to_zero_yields_no_phantom_entry() {
        let zeroed = vec![0u8; 256];
        // The bug: parsing the full zeroed buffer reads one phantom record.
        assert_eq!(parse_pagefile_buffer(&zeroed).len(), 1);
        // The fix: slice to the length Windows actually wrote (0).
        assert!(parse_pagefile_buffer(&zeroed[..0]).is_empty());
    }

    #[test]
    fn pagefile_buffer_truncated_record_stops_walk() {
        // A buffer too small for even one record yields nothing.
        let buf = vec![0u8; 4];
        assert!(parse_pagefile_buffer(&buf).is_empty());
    }

    #[test]
    fn strip_nt_prefix_removes_object_manager_prefix() {
        assert_eq!(
            strip_nt_prefix("\\??\\C:\\pagefile.sys"),
            "C:\\pagefile.sys"
        );
        assert_eq!(
            strip_nt_prefix("\\Device\\HarddiskVolume3\\pagefile.sys"),
            "\\Device\\HarddiskVolume3\\pagefile.sys"
        );
        assert_eq!(strip_nt_prefix("C:\\pagefile.sys"), "C:\\pagefile.sys");
        assert_eq!(strip_nt_prefix(""), "");
    }

    /// Live kernel check of the hand-written `SYSTEM_PAGEFILE_INFORMATION`
    /// layout: on a real Windows machine with a pagefile, the query must
    /// return at least one entry with a plausible path and non-zero total.
    #[test]
    #[ignore = "reads live kernel pagefile info"]
    fn pagefile_layout_decodes_plausible_entries() {
        let Some(pagefiles) = query_page_files() else {
            eprintln!("kernel refused the pagefile query; nothing to verify");
            return;
        };
        if pagefiles.is_empty() {
            eprintln!("system has no pagefile configured; nothing to verify");
            return;
        }
        for pf in &pagefiles {
            assert!(!pf.path.is_empty(), "pagefile path must not be empty");
            assert!(
                pf.total_bytes > 0,
                "pagefile total must be non-zero: {pf:?}"
            );
            assert!(pf.used_bytes <= pf.total_bytes, "used {pf:?} exceeds total");
        }
    }
}
