//! Windows sampler producing full `Snapshot`s from handle-free NT kernel
//! queries (`cpu_load`), PDH counters, and `sysinfo` memory/disk/network facts.
//!
//! Performance notes:
//! * Construction is intentionally cheap — the expensive first refresh runs
//!   on the engine thread so process startup is not blocked behind it.
//! * PDH counters are collected exactly once per tick and read multiple times.
//! * DXGI adapter info is probed once (it never changes at runtime).
//! * Slow-changing per-process attributes (session id, WOW64, priority,
//!   handle count) are cached across ticks instead of issuing 4 native
//!   queries per process per tick.

use crate::win::cpu_load::{CpuLoadAccountant, LoadSample};
use crate::win::{
    core_service, cpu_info, disk_etw, gpu, image_path, memory_info, net_etw, net_info,
    perfcounters, process_ops, version, windows_enum,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use sysinfo::{Disks, MemoryRefreshKind, RefreshKind, System};
use tm_core::classify;
use tm_core::demand::TelemetryDemand;
use tm_core::engine::SystemCollector;
use tm_core::error::Result;
use tm_core::i18n::{self, K};
use tm_core::model::*;

/// Base refresh cadence for slow-changing per-process attributes. Staggered
/// per PID (`ATTR_REFRESH_BASE_SECS..+6s`) so all processes do not expire on
/// the same tick and trigger a synchronized burst of handle opens.
const ATTR_REFRESH_BASE_SECS: u64 = 10;
const ATTR_REFRESH_SPREAD_SECS: u64 = 6;

fn attr_refresh_ttl(pid: u32) -> Duration {
    Duration::from_secs(ATTR_REFRESH_BASE_SECS + u64::from(pid) % ATTR_REFRESH_SPREAD_SECS)
}

/// How long the Performance page's first sample waits for the graphics adapters. The
/// probe takes some 300 ms; a driver that hangs must not take the page with it.
const GPU_PROBE_WAIT: Duration = Duration::from_secs(3);

/// How often mounted volume metadata (`GetVolumeInformationW`,
/// `GetDiskFreeSpaceExW`, `DeviceIoControl`) is refreshed. Live disk activity
/// and throughput come from PDH, so volume capacity does not need per-second
/// kernel/storage device queries (matching Linux's `DISK_TOPOLOGY_TTL`).
const DISK_REFRESH_TTL: Duration = Duration::from_secs(5);

/// Per-tick cap on synchronous LocalSystem broker identity calls so a cold
/// start or slow broker under heavy memory pressure can never stall a tick;
/// remaining processes are queried on subsequent ticks.
const IDENTITY_BROKER_MAX_PER_TICK: usize = 8;
const IDENTITY_BROKER_BUDGET_PER_TICK: Duration = Duration::from_millis(40);

/// Retry horizon for a broker identity read that produced no answer. See
/// [`PidAttrs::identity_broker`].
const IDENTITY_BROKER_RETRY: std::time::Duration = std::time::Duration::from_secs(60);
/// Efficiency mode (EcoQoS) is a live status column, not a slow-changing
/// attribute: browsers toggle it as tabs go background. Refresh it on its own
/// short TTL so the leaf is not up to [`ATTR_REFRESH_TTL`] stale.
const POWER_THROTTLE_REFRESH_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// CPU pseudo-rows ("System interrupts", "Terminated processes") only show
/// above this share of total capacity so an idle system gains no noise rows.
const PSEUDO_ROW_MIN_PCT: f32 = 0.5;
/// Ticks a pseudo row stays visible after it last exceeded the threshold, so
/// bursty churn between samples does not make the rows flicker on/off.
const PSEUDO_ROW_HOLD_TICKS: u32 = 5;
/// Sentinel pids for the CPU pseudo-rows. Real Windows pids are small
/// multiples of 4, so these can never collide; process actions must refuse
/// them (ProcessEntry::synthetic).
const PSEUDO_PID_INTERRUPTS: u32 = u32::MAX;
const PSEUDO_PID_TERMINATED: u32 = u32::MAX - 1;

/// Held display state of one CPU pseudo-row across ticks.
#[derive(Debug, Clone)]
struct HeldPseudoRow {
    pct: f32,
    /// Exited-image summary for the tooltip (empty for interrupts).
    detail: String,
    /// Number of exited processes (0 for interrupts).
    count: u32,
    ticks_left: u32,
}

/// Hold-decay slots for the two CPU pseudo-rows.
#[derive(Debug, Default, Clone)]
struct PseudoRowHold {
    interrupts: Option<HeldPseudoRow>,
    terminated: Option<HeldPseudoRow>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum IdentityBrokerState {
    #[default]
    Ready,
    /// Broker was unreachable or busy; retry after [`IDENTITY_BROKER_RETRY`].
    RetryAfter(Instant),
    /// Target is protected (PPL) or refused by a live broker for this process
    /// generation; never probe this `(pid, start_epoch_s)` again.
    PermanentlyRefused,
}

impl IdentityBrokerState {
    fn may_probe(self, now: Instant) -> bool {
        match self {
            Self::Ready => true,
            Self::RetryAfter(at) => now.saturating_duration_since(at) >= IDENTITY_BROKER_RETRY,
            Self::PermanentlyRefused => false,
        }
    }
}

#[derive(Clone)]
struct PidAttrs {
    session_id: Option<u32>,
    wow64: Option<bool>,
    priority: PriorityClass,
    handles: Option<u32>,
    elevated: Option<bool>,
    uac_virtualization: Option<UacVirtualization>,
    power_throttled: Option<bool>,
    /// Full command line (Details page); immutable after process start.
    command_line: Option<String>,
    /// Whether `command_line_from_handle` was already attempted for this
    /// `(pid, start_epoch_s)` generation, so unreadable SYSTEM/PPL processes do
    /// not retry PEB reads every attribute-TTL cycle forever.
    cmd_queried: bool,
    /// Package identity; immutable for a process generation, read once.
    package: Option<super::package::ProcessPackage>,
    /// Owning account ("DOMAIN\\user" / "SYSTEM"); immutable after process
    /// start. Read with minimal `PROCESS_QUERY_LIMITED_INFORMATION` rights
    /// locally, with broker / elevated fallback for other accounts' processes.
    user: Option<String>,
    /// String form of the token user SID; immutable like `user`.
    user_sid: Option<String>,
    /// `IsProcessCritical`; refreshed with the attribute TTL. Unknown is
    /// never treated as critical by the classifier.
    critical: Option<bool>,
    /// Process identity guard against PID reuse.
    start_epoch_s: Option<i64>,
    /// When these values were last queried natively.
    refreshed_at: Instant,
    /// Broker probe state for this process's token identity. Identity cannot
    /// change while a process lives, so a successful answer or a permanent
    /// protected-process refusal never repeats; only transient broker
    /// unavailability retries after [`IDENTITY_BROKER_RETRY`].
    identity_broker: IdentityBrokerState,
    /// Efficiency mode flips whenever a browser backgrounds a tab, so it
    /// gets its own short TTL — a single cheap
    /// OpenProcess/GetProcessInformation pair, unlike the PEB and token
    /// reads that justify the long TTL for everything else.
    power_refreshed_at: Instant,
}

/// How long a process must stay hung before it is reported as "Not
/// responding".
///
/// `IsHungAppWindow` is an EDGE trigger: it flips to true the moment a window's
/// thread has not pumped messages for 5 seconds, and back to false the moment
/// it pumps again. That is not the same question a status column asks. A
/// backgrounded borderless-windowed game throttled to a few frames per second
/// pumps once per frame, so every frame longer than 5 s trips the trigger even
/// though the game is rendering and will answer the next click immediately.
///
/// Requiring the hung state to hold CONTINUOUSLY separates the two: a process
/// that pumps at all clears the hold, so a frame interval below
/// `NOT_RESPONDING_GRACE + 5 s` can never be reported, while a genuinely
/// wedged process never clears it and is reported after the grace. The cost is
/// latency on a true hang, never a missed one.
const NOT_RESPONDING_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Per-process start of the current uninterrupted hang.
///
/// Keyed by pid with the creation time alongside, so a recycled pid starts its
/// own hold instead of inheriting the dead process's.
#[derive(Default)]
struct NotRespondingHold {
    since: HashMap<u32, (Option<i64>, Instant)>,
}

impl NotRespondingHold {
    /// Fold this tick's observation in and answer whether the process has now
    /// been hung long enough to report.
    fn observe(
        &mut self,
        pid: u32,
        start_epoch_s: Option<i64>,
        hung_now: bool,
        now: Instant,
    ) -> bool {
        if !hung_now {
            self.since.remove(&pid);
            return false;
        }
        let entry = self.since.entry(pid).or_insert((start_epoch_s, now));
        if entry.0 != start_epoch_s {
            *entry = (start_epoch_s, now);
        }
        now.duration_since(entry.1) >= NOT_RESPONDING_GRACE
    }

    /// Forget every pid that owns no window this tick: only a window can be
    /// hung, so nothing else can be holding, and the map stays bounded.
    fn retain_windowed(&mut self, windowed: &HashSet<u32>) {
        self.since.retain(|pid, _| windowed.contains(pid));
    }
}

struct CachedVersion {
    start_epoch_s: Option<i64>,
    path: std::path::PathBuf,
    strings: Arc<[String; 2]>,
}

/// Everything that carries state between ticks.
pub struct Sampler {
    sys: System,
    disks: Disks,
    /// The last table [`net_info::traffic`] delivered.
    networks: Vec<net_info::AdapterTraffic>,
    cpu_static: Option<cpu_info::CpuStatic>,
    prev_net_totals: HashMap<String, (u64, u64)>,
    last_tick: Option<Instant>,
    first_tick_done: bool,
    initialized: bool,
    tick_no: u64,
    attrs: HashMap<u32, PidAttrs>,
    /// Cached PE version strings (`FileDescription`, `CompanyName`) per live
    /// `(pid, start_epoch_s, exe_path)` so steady-state ticks skip the global
    /// `version` lock and UTF-16/UTF-8 path conversions.
    exe_versions: HashMap<u32, CachedVersion>,
    /// Every DXGI adapter, software renderers included: the LUIDs PDH may
    /// name. `collect_gpus` filters the displayed set from it each tick.
    gpu_adapters: Option<Vec<gpu::AdapterInfo>>,
    /// When `gpu_adapters` was last probed (re-probes are rate-limited).
    gpu_probed_at: Option<Instant>,
    /// A probe that is still running (see [`Sampler::start_gpu_probe`]).
    gpu_probe: Option<std::sync::mpsc::Receiver<Vec<gpu::AdapterInfo>>>,
    /// Static RAM hardware facts (SMBIOS), probed once.
    ram_static: Option<memory_info::RamStatic>,
    /// Static host/OS strings cached once in `lazy_init` instead of reading
    /// HKLM Registry keys on every sampling tick.
    static_hostname: String,
    static_os_name: String,
    static_os_version: String,
    static_kernel_version: String,
    /// When `self.disks.refresh(true)` last ran (see [`DISK_REFRESH_TTL`]).
    disks_refreshed_at: Option<Instant>,
    pdh: perfcounters::AsyncPdhCollector,
    /// Current telemetry demand from the UI (drives expensive providers).
    demand: TelemetryDemand,
    /// Cached native network adapter metadata with a wall-clock TTL so the
    /// description/address walk does not run every sampling tick.
    net_meta_cache: Option<(Instant, HashMap<String, net_info::AdapterInfo>)>,
    /// Cached Wi-Fi connection details (SSID/signal), collected separately
    /// from [`Self::net_meta_cache`] because `net_info::wifi_details` is the
    /// one location-gated call in the program: it runs only while
    /// `TelemetryDemand::WIFI_DETAILS` is set (explicit user opt-in, rows on
    /// screen) and at most once per [`WIFI_META_TTL`]. `None` whenever the
    /// demand is off — the collected SSID is forgotten, not just stale.
    wifi_cache: Option<(Instant, net_info::WifiDetails)>,
    /// The location-gated query was refused once; log that once, not per
    /// retry (the refusal is sticky until the user changes Location
    /// settings, and it is what a support conversation needs to see).
    wifi_denied_logged: bool,
    /// Time-based CPU accountant (see [`cpu_load`]); replaces sysinfo/PDH
    /// CPU usage which was noisy and mis-normalized.
    cpu_load: CpuLoadAccountant,
    /// Last valid CPU-load sample; held when a tick's window is unusable.
    last_load: Option<Arc<LoadSample>>,
    /// Hold-decay state of the CPU pseudo-rows.
    pseudo: PseudoRowHold,
    /// Where per-process network counters come from this session.
    net_source: NetSource,
    /// Previous cumulative per-process byte counters, keyed by identity so a
    /// recycled PID cannot inherit a dead process's totals.
    prev_proc_net: HashMap<u32, ProcNetSample>,
    disk_source: DiskSource,
    /// The last disk values a usable window produced, keyed by pid. A window
    /// too short to measure carries these forward for one tick instead of
    /// blanking the whole column; see [`Sampler::apply_process_disk`].
    last_proc_disk: HashMap<u32, ProcDiskSample>,
    /// How long each process has been continuously hung, so a momentary pump
    /// gap is not reported as "Not responding" (see [`NOT_RESPONDING_GRACE`]).
    not_responding_hold: NotRespondingHold,
    /// Image paths for the processes no handle can be opened for. Cached
    /// because the answer cannot change while a process lives.
    image_paths: image_path::ImagePaths,
    /// Whether the one-time "broker refused identity reads" line was written.
    /// One refusal explains the state; one per process does not.
    identity_rejection_logged: bool,
    /// Whether this sampler process itself runs elevated (cached once in
    /// `lazy_init`), used only as a fallback when no core service is available.
    self_elevated: bool,
}

/// One process's disk values from the last window that was long enough to
/// measure. Keyed by identity so a recycled PID cannot inherit them.
#[derive(Debug, Clone)]
struct ProcDiskSample {
    start_epoch_s: Option<i64>,
    /// Share (0..=1) of each disk's service time, not the resulting %: a
    /// carried reading is rescaled by the disks' CURRENT active time, so it
    /// can never sit above a header that has dropped since.
    shares: Vec<(u32, f64)>,
    read_bps: f64,
    write_bps: f64,
}

/// Where per-process network counters come from.
///
/// Starting an ETW session needs administrator rights, which the GUI
/// deliberately does not have. The protected LocalSystem service hosts the
/// trace instead and answers a read-only query, so the ordinary unelevated GUI
/// still gets real numbers; running the trace under our own token is only the
/// fallback for when the service is absent and we happen to be elevated.
enum NetSource {
    /// Not probed yet (also the state after the UI stops asking).
    Undecided,
    /// The protected service answers. `misses` counts consecutive ticks the
    /// broker could not be reached; see [`BROKER_MISS_TOLERANCE`].
    Broker { misses: u8 },
    /// Our own token runs the trace.
    Local(net_etw::NetworkUsage),
    /// Neither works; keep reporting unknown. `since` throttles retrying the
    /// LOCAL trace only - the broker is re-checked every tick, so installing
    /// the service later starts working without an app restart.
    Unavailable { since: Instant },
}

/// How long to wait before starting the LOCAL ETW trace again after it failed.
/// Only the local source is throttled: starting an ETW session is expensive
/// and an unelevated GUI will keep failing it, while asking an absent broker
/// costs one `CreateFileW` that fails immediately. Backing both off together
/// meant a service installed from the GUI's own Advanced settings took up to
/// this long to start filling the columns.
const NET_SOURCE_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// Consecutive unreachable ticks tolerated before a working broker source is
/// given up for the whole [`NET_SOURCE_RETRY`] window. One missed call is a
/// transient - a saturated accept path, a broker restarting under SCM
/// recovery - and dropping straight to "unknown for 30 s" made a healthy
/// service look like it had disappeared. The tick still reports unknown while
/// the misses accumulate; it is never a fabricated zero.
const BROKER_MISS_TOLERANCE: u8 = 3;

/// Minimum gap between two collections of the location-gated Wi-Fi details.
///
/// Every `WlanQueryInterface(current_connection)` call shows up in the
/// Windows "location in use" tray activity (and the first unconsented one
/// triggers the one-time location permission prompt), so this is
/// deliberately much slower than [`NET_META_TTL`]-style refreshes: SSID and
/// signal quality change rarely, and a consented user should not watch the
/// location icon blink every few seconds — the exact "permission spam" the
/// opt-in design exists to prevent.
const WIFI_META_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether THIS tick may touch the location-gated WLAN query at all.
///
/// Two gates, and the first one is a privacy contract: without
/// [`TelemetryDemand::WIFI_DETAILS`] demanded, the query is never due —
/// whatever the clock says. The bit is derived from the user's explicit
/// opt-in (`Settings.wifi_details`) plus the SSID rows being on screen, and
/// a hidden surface (tray) never sets it, so the default product never asks
/// Windows for location data. The second gate throttles consented use to
/// one collection per [`WIFI_META_TTL`]. Pure so the contract is pinnable;
/// the regression test below is the pin.
fn wifi_collection_due(demand: TelemetryDemand, last: Option<Instant>, now: Instant) -> bool {
    demand.wants(TelemetryDemand::WIFI_DETAILS)
        && last.is_none_or(|at| now.saturating_duration_since(at) >= WIFI_META_TTL)
}

/// Where per-process DISK activity comes from. Same three-way choice, and for
/// the same reason, as [`NetSource`]: the trace needs privileges the GUI
/// deliberately does not have, so the protected service hosts it and the GUI's
/// own token is only the fallback for an elevated run without a service.
enum DiskSource {
    Undecided,
    Broker { misses: u8 },
    Local(disk_etw::DiskUsage),
    Unavailable { since: Instant },
}

/// One process's share (0..=1) of each disk's service time in a window.
///
/// Per DISK: a share of the service time summed over every disk made a
/// process saturating a slow disk read a few percent next to a busy fast
/// one, and two processes each saturating their own disk read 50 % apiece.
/// A disk with no measured time has no share to give.
fn disk_shares(disk: &disk_etw::PidDisk, window: &disk_etw::DiskWindow) -> Vec<(u32, f64)> {
    disk.per_disk
        .iter()
        .filter_map(|time| {
            let total = window.disk_total(time.disk);
            (total > 0).then_some((time.disk, time.service_time as f64 / total as f64))
        })
        .collect()
}

/// The Disk active time one process gets on each disk: its share of THAT
/// disk's service time, expressed as a percentage of WALL TIME by scaling
/// with that disk's own active time. Disks without an active time (not in
/// the PhysicalDisk counters, so not in the header either) are left out;
/// zero values are dropped.
///
/// The bare share is not presentable on its own. On a nearly idle disk a
/// single request makes its issuer 100 % of all the disk work that happened,
/// so rows flapped between 0 % and 100 % underneath a header reading 0 %.
/// Scaling collapses that noise in proportion to how little the disk did,
/// and bounds every row by its disk — and so by the header, the busiest one.
fn disk_active_by_disk(
    shares: &[(u32, f64)],
    disk_active: &HashMap<u32, f32>,
) -> Vec<DiskActiveShare> {
    shares
        .iter()
        .filter_map(|&(disk, share)| {
            let active = *disk_active.get(&disk)?;
            let active_pct = (share * f64::from(active)).clamp(0.0, 100.0) as f32;
            (active_pct > 0.0).then_some(DiskActiveShare { disk, active_pct })
        })
        .collect()
}

/// Fill a process's Disk active time from its per-disk shares: the busiest
/// disk, like the header. A process that caused no disk time on a measured
/// machine really is at 0 %.
fn set_disk_active(
    process: &mut ProcessEntry,
    shares: &[(u32, f64)],
    disk_active: &HashMap<u32, f32>,
) {
    let by_disk = disk_active_by_disk(shares, disk_active);
    process.disk_active_pct = Some(
        by_disk
            .iter()
            .map(|share| share.active_pct)
            .fold(0.0, f32::max),
    );
    process.disk_active_by_disk = by_disk;
}

/// Physical disk number of a `PhysicalDisk` PDH instance ("0 C:", "2"), or
/// `None` for `_Total` and anything else that is not one disk.
fn physical_disk_number(instance: &str) -> Option<u32> {
    instance.split_whitespace().next()?.parse().ok()
}

/// Every physical disk's active time, keyed by disk number.
fn physical_disk_active(disk_perf: &[perfcounters::DiskPerf]) -> HashMap<u32, f32> {
    disk_perf
        .iter()
        .filter_map(|perf| Some((physical_disk_number(&perf.instance)?, perf.active_pct)))
        .collect()
}

/// Whether a PID-keyed entry in the cached SCM service catalog still describes
/// this live process rather than a stopped service whose PID was recycled.
///
/// The SCM catalog is refreshed asynchronously (every 2 s) and keyed by PID
/// alone (no process creation time). Comparing the service's configured image
/// filename against the live kernel image name / resolved `exe_path` prevents a
/// recycled PID from inheriting a stopped service's path, service name, account
/// or command line during that refresh window.
fn service_entry_matches_process(
    service_path: Option<&std::path::Path>,
    proc_name: &str,
    proc_exe: Option<&std::path::Path>,
) -> bool {
    let Some(service_file) = service_path.and_then(|p| p.file_name()) else {
        return true;
    };
    let service_file = service_file.to_string_lossy();
    if let Some(live_file) = proc_exe.and_then(|p| p.file_name()) {
        return live_file
            .to_string_lossy()
            .eq_ignore_ascii_case(&service_file);
    }
    if !proc_name.is_empty() {
        return proc_name.eq_ignore_ascii_case(&service_file);
    }
    true
}

/// What identifies a process as one of the fixed Windows system roles whose
/// account cannot be read from a token.
///
/// These processes refuse `OpenProcess`/`OpenProcessToken` to everything short
/// of a higher protection level (and several of them have no token at all), so
/// no query anywhere can produce their owner. The account is only asserted on
/// positive identity evidence — a name alone is trivially spoofable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoleEvidence {
    /// The image resolved under `%SystemRoot%` (or Defender's directories)
    /// with a Microsoft publisher: a spoofed `csrss.exe` from a user folder
    /// never qualifies.
    VerifiedWindowsImage,
    /// The KERNEL named the process itself as a pseudo-process (see
    /// [`kernel_pseudo_role`]): there is no image file behind the entry at all.
    KernelPseudoProcess,
    /// Nothing stood in for the unreadable token. The answer stays unknown.
    None,
}

fn fallback_user_for_known_role(
    stem: &str,
    session: Option<u32>,
    evidence: RoleEvidence,
) -> Option<String> {
    match evidence {
        RoleEvidence::VerifiedWindowsImage => {
            if stem == "dwm" {
                return Some(format!("DWM-{}", session.unwrap_or(1)));
            }
            if stem == "fontdrvhost" {
                return Some(format!("UMFD-{}", session.unwrap_or(0)));
            }
            matches!(
                stem,
                "[system process]"
                    | "system"
                    | "secure system"
                    | "registry"
                    | "memory compression"
                    | "smss"
                    | "csrss"
                    | "wininit"
                    | "services"
                    | "lsass"
                    | "winlogon"
            )
            .then(|| "SYSTEM".to_string())
        }
        // Kernel pseudo-processes run in kernel context and never carry a
        // user token; Windows' own tools attribute them to SYSTEM.
        RoleEvidence::KernelPseudoProcess => matches!(
            stem,
            "registry" | "memory compression" | "secure system" | "memcompression"
        )
        .then(|| "SYSTEM".to_string()),
        RoleEvidence::None => None,
    }
}

/// One process's cumulative network counters at the previous tick.
#[derive(Debug, Clone, Copy)]
struct ProcNetSample {
    start_epoch_s: Option<i64>,
    bytes: net_etw::PidBytes,
    /// When the counters were read. Not always one tick ago: a tick without an
    /// answer from the broker leaves the older reading in place.
    at: Instant,
}

/// Received and sent bytes per second since the previous reading of the same
/// process, over the time that really passed between the two.
fn process_net_rates(
    previous: Option<&ProcNetSample>,
    start_epoch_s: Option<i64>,
    bytes: net_etw::PidBytes,
    now: Instant,
) -> (f64, f64) {
    let Some(prev) = previous.filter(|prev| prev.start_epoch_s == start_epoch_s) else {
        // First observation of this process: totals are known, but a rate
        // needs two points.
        return (0.0, 0.0);
    };
    let seconds = now
        .saturating_duration_since(prev.at)
        .as_secs_f64()
        .max(0.05);
    // saturating_sub also covers the first tick after a pruned PID reappears,
    // where the counter restarts at zero.
    let rate = |now: u64, before: u64| now.saturating_sub(before) as f64 / seconds;
    (
        rate(bytes.received, prev.bytes.received),
        rate(bytes.sent, prev.bytes.sent),
    )
}

/// Run `work` for each item on a few threads and wait for all of them.
fn in_parallel<T: Sync>(items: &[T], work: impl Fn(&T) + Sync) {
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let run = || {
        while let Some(item) = items.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            work(item);
        }
    };
    std::thread::scope(|scope| {
        // This thread works too, so a thread that does not start costs only time.
        for _ in 1..threads.min(8).min(items.len()) {
            let _ = std::thread::Builder::new().spawn_scoped(scope, run);
        }
        run();
    });
}

impl Sampler {
    /// Cheap construction: no blocking system queries here. All heavy state
    /// (user map, disk/network lists, first full refresh) is built lazily on
    /// the first `sample()` call, which runs on the engine thread.
    pub fn new() -> Self {
        let mut sys = System::new().expect("sysinfo supports this system");
        // Lightweight warmup only. Even the static CPU/SMBIOS probes are
        // deferred: they parse firmware tables and must not run on whatever
        // thread constructed us (implement.md §6.1).
        sys.refresh_specifics(
            RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram().with_swap()),
        );

        Self {
            sys,
            disks: Disks::new().expect("sysinfo supports this system"),
            networks: Vec::new(),
            cpu_static: None,
            prev_net_totals: HashMap::new(),
            last_tick: None,
            first_tick_done: false,
            initialized: false,
            tick_no: 0,
            attrs: HashMap::new(),
            exe_versions: HashMap::new(),
            gpu_adapters: None,
            gpu_probed_at: None,
            gpu_probe: None,
            ram_static: None,
            static_hostname: String::new(),
            static_os_name: "Windows".into(),
            static_os_version: String::new(),
            static_kernel_version: String::new(),
            disks_refreshed_at: None,
            pdh: perfcounters::AsyncPdhCollector::new(),
            demand: TelemetryDemand::core(),
            net_meta_cache: None,
            wifi_cache: None,
            wifi_denied_logged: false,
            cpu_load: CpuLoadAccountant::new(),
            last_load: None,
            pseudo: PseudoRowHold::default(),
            net_source: NetSource::Undecided,
            disk_source: DiskSource::Undecided,
            image_paths: image_path::ImagePaths::default(),
            prev_proc_net: HashMap::new(),
            last_proc_disk: HashMap::new(),
            identity_rejection_logged: false,
            self_elevated: false,
            not_responding_hold: NotRespondingHold::default(),
        }
    }

    /// One-time heavy initialization on the engine thread.
    fn lazy_init(&mut self) {
        if self.initialized {
            return;
        }
        // These take a while on threads of their own, so they start first.
        process_ops::warm_service_catalog();
        let _ = self.pdh.request_and_read(self.demand, Instant::now());
        if self.demand.any_gpu() {
            self.start_gpu_probe();
        }
        // Static hardware facts: SMBIOS parsing + CPUID topology probing.
        self.cpu_static = Some(cpu_info::CpuStatic::probe());
        self.ram_static = Some(memory_info::probe());
        self.static_hostname = hostname();
        self.static_os_name = System::name().unwrap_or_else(|_| "Windows".into());
        self.static_os_version = System::long_os_version().unwrap_or_default();
        self.static_kernel_version = System::kernel_version().unwrap_or_default();
        // Do NOT enable SeDebugPrivilege globally here: background sampling is
        // handle-free or uses PROCESS_QUERY_LIMITED_INFORMATION only, and
        // holding SeDebugPrivilege idle on a sampler process is an unnecessary
        // anti-cheat / EDR heuristic signal.
        self.self_elevated = process_ops::is_elevated();
        self.disks = Disks::new_with_refreshed_list().expect("sysinfo supports this system");
        self.disks_refreshed_at = Some(Instant::now());
        self.initialized = true;
    }

    fn refresh_raw(&mut self, started: Instant) {
        // NOTE: Do NOT call `self.sys.refresh_processes_specifics(...)` on
        // Windows. `sysinfo` opens and retains `PROCESS_QUERY_INFORMATION |
        // PROCESS_VM_READ` handles to every enumerated process, which pins
        // crashed EPROCESS objects and triggers anti-cheat ObRegisterCallbacks
        // handle monitoring. Process enumeration, CPU, memory, I/O counters,
        // threads, handles, session IDs, and base priorities all come from
        // `cpu_load` (one handle-free NtQuerySystemInformation call).
        self.sys.refresh_specifics(
            RefreshKind::nothing()
                .with_cpu(sysinfo::CpuRefreshKind::nothing().with_frequency())
                .with_memory(MemoryRefreshKind::nothing().with_ram().with_swap()),
        );
        if self
            .disks_refreshed_at
            .is_none_or(|at| started.saturating_duration_since(at) >= DISK_REFRESH_TTL)
        {
            self.disks.refresh(true);
            self.disks_refreshed_at = Some(started);
        }
        if let Some(traffic) = net_info::traffic() {
            self.networks = traffic;
        }
    }

    /// Cached slow-changing attributes for one pid; refreshes them natively
    /// on a staggered TTL (`attr_refresh_ttl(pid)`).
    fn version_for(
        &mut self,
        pid: u32,
        start_epoch_s: Option<i64>,
        exe: &std::path::Path,
    ) -> Arc<[String; 2]> {
        if let Some(cached) = self.exe_versions.get(&pid)
            && cached.start_epoch_s == start_epoch_s
            && cached.path == exe
        {
            return Arc::clone(&cached.strings);
        }
        let ver = version::query_arc(&exe.to_string_lossy());
        self.exe_versions.insert(
            pid,
            CachedVersion {
                start_epoch_s,
                path: exe.to_path_buf(),
                strings: Arc::clone(&ver),
            },
        );
        ver
    }

    fn attrs_for(
        &mut self,
        pid: u32,
        start_epoch_s: Option<i64>,
        broker_calls_used: &mut usize,
        broker_time_used: &mut Duration,
    ) -> PidAttrs {
        let ttl = attr_refresh_ttl(pid);
        if let Some(a) = self.attrs.get_mut(&pid)
            && a.refreshed_at.elapsed() < ttl
            && a.start_epoch_s == start_epoch_s
        {
            if a.power_refreshed_at.elapsed() >= POWER_THROTTLE_REFRESH_TTL {
                a.power_throttled = process_ops::efficiency_mode_state(pid);
                a.power_refreshed_at = Instant::now();
            }
            return a.clone();
        }
        // The owning account, WOW64 bitness, and command line cannot change
        // while a process lives, so a TTL refresh of the mutable attributes
        // must not pay for token/PEB/PE-header queries again. Only a different
        // identity forces a re-read.
        let (known_user, known_sid, known_cmd, known_cmd_queried, known_wow64, known_broker_state) =
            self.attrs
                .get(&pid)
                .filter(|a| a.start_epoch_s == start_epoch_s)
                .map(|a| {
                    (
                        a.user.clone(),
                        a.user_sid.clone(),
                        a.command_line.clone(),
                        a.cmd_queried,
                        a.wow64,
                        a.identity_broker,
                    )
                })
                .unwrap_or((None, None, None, false, None, IdentityBrokerState::Ready));
        // Read with the command line: both are fixed at process creation, so a
        // generation that was already asked never pays for the handle again.
        let known_package = self
            .attrs
            .get(&pid)
            .filter(|a| a.start_epoch_s == start_epoch_s && a.cmd_queried)
            .map(|a| a.package.clone());
        let identity_missing = known_user.is_none() || known_sid.is_none();
        let mut identity = identity_missing
            .then(|| process_ops::token_identity(pid))
            .flatten();
        let mut security = if self.demand.wants(TelemetryDemand::TOKEN_SECURITY) {
            process_ops::token_security(pid)
        } else {
            process_ops::TokenSecurity {
                elevated: None,
                virtualization: None,
            }
        };
        // Local token reads fail for exactly the rows that need the answer
        // most: processes and tokens owned by SYSTEM or a service account
        // deny an interactive user everything. The LocalSystem broker opens
        // the unprotected ones, so it is asked instead — bounded per process
        // by the retry horizon and per tick by a count/time budget so a slow
        // broker can never stall a sampling tick.
        let wants_identity = identity_missing && identity.is_none();
        let wants_security = self.demand.wants(TelemetryDemand::TOKEN_SECURITY)
            && security.elevated.is_none()
            && security.virtualization.is_none();
        let mut identity_broker = known_broker_state;
        let mut is_protected_cached: Option<bool> = None;
        let mut is_protected = || -> bool {
            *is_protected_cached.get_or_insert_with(|| {
                process_ops::check_protected_process(pid, start_epoch_s).unwrap_or(false)
            })
        };
        let broker_budget_available = *broker_calls_used < IDENTITY_BROKER_MAX_PER_TICK
            && *broker_time_used < IDENTITY_BROKER_BUDGET_PER_TICK;
        if (wants_identity || wants_security)
            && pid > 4
            && start_epoch_s.is_some()
            && identity_broker.may_probe(Instant::now())
            && broker_budget_available
        {
            // Protected (PPL) targets refuse token queries even from
            // LocalSystem; detect them locally with minimal rights so neither
            // the broker nor an elevated GUI probes anti-cheat / PPL services.
            if is_protected() {
                identity_broker = IdentityBrokerState::PermanentlyRefused;
            } else {
                *broker_calls_used += 1;
                let broker_started = Instant::now();
                match core_service::brokered_process_identity(pid, start_epoch_s) {
                    core_service::BrokeredIdentity::Token(token) => {
                        identity_broker = IdentityBrokerState::Ready;
                        if wants_identity {
                            identity = Some(process_ops::TokenIdentity {
                                name: token.name.clone(),
                                sid: token.sid.clone(),
                            });
                        }
                        if security.elevated.is_none() {
                            security.elevated = token.elevated;
                        }
                        if security.virtualization.is_none() {
                            security.virtualization = token.virtualization;
                        }
                    }
                    core_service::BrokeredIdentity::Busy => {
                        // Broker is live but its work queue was momentarily
                        // full: never fall back locally and never mark
                        // permanently refused; the next staggered attribute
                        // TTL refresh (10-16 s) retries cleanly.
                        identity_broker = IdentityBrokerState::Ready;
                    }
                    core_service::BrokeredIdentity::Unavailable => {
                        if self.self_elevated {
                            // No core service is available, but this GUI is
                            // elevated: read the non-PPL target's token once
                            // under a scoped SeDebugPrivilege guard so other
                            // accounts' User / Elevated columns still resolve
                            // without holding SeDebugPrivilege idle.
                            match process_ops::process_identity_checked(pid, start_epoch_s) {
                                Ok(token) => {
                                    identity_broker = IdentityBrokerState::Ready;
                                    if wants_identity {
                                        identity = Some(process_ops::TokenIdentity {
                                            name: token.name.clone(),
                                            sid: token.sid.clone(),
                                        });
                                    }
                                    if security.elevated.is_none() {
                                        security.elevated = token.elevated;
                                    }
                                    if security.virtualization.is_none() {
                                        security.virtualization = token.virtualization;
                                    }
                                }
                                Err(tm_core::error::TmError::ProcessNotFound { .. }) => {
                                    identity_broker = IdentityBrokerState::Ready;
                                }
                                Err(_) => {
                                    identity_broker = IdentityBrokerState::PermanentlyRefused;
                                }
                            }
                        } else {
                            identity_broker = IdentityBrokerState::RetryAfter(Instant::now());
                        }
                    }
                    core_service::BrokeredIdentity::Rejected(detail) => {
                        if !self.identity_rejection_logged {
                            self.identity_rejection_logged = true;
                            tracing::debug!(%detail, "broker refused a process identity read");
                        }
                        identity_broker = IdentityBrokerState::PermanentlyRefused;
                    }
                }
                *broker_time_used = broker_time_used.saturating_add(broker_started.elapsed());
            }
        }
        // Prefer the handle-free kernel table for session_id and handle count
        // when available, avoiding redundant OpenProcess calls per PID.
        let session_id = self
            .cpu_load
            .session_id_of(pid, start_epoch_s)
            .or_else(|| process_ops::session_id_of(pid));
        let handles = self
            .cpu_load
            .handle_count_of(pid, start_epoch_s)
            .or_else(|| process_ops::handle_count(pid));
        let wow64 = known_wow64.or_else(|| process_ops::is_wow64(pid));
        let command_line = if known_cmd.is_some() || known_cmd_queried {
            known_cmd
        } else {
            process_ops::command_line_from_handle(pid).or_else(|| {
                if self.self_elevated && pid > 4 && !is_protected() {
                    let _debug_priv = process_ops::acquire_debug_privilege();
                    process_ops::command_line_from_handle(pid)
                } else {
                    None
                }
            })
        };
        let fresh = PidAttrs {
            session_id,
            user: known_user.or_else(|| identity.as_ref().map(|i| i.name.clone())),
            user_sid: known_sid.or_else(|| identity.as_ref().and_then(|i| i.sid.clone())),
            critical: process_ops::is_critical(pid),
            wow64,
            priority: process_ops::priority_class_of(pid),
            handles,
            elevated: security.elevated,
            uac_virtualization: security.virtualization,
            power_throttled: process_ops::efficiency_mode_state(pid),
            command_line,
            cmd_queried: true,
            package: known_package.unwrap_or_else(|| super::package::process_package(pid)),
            start_epoch_s,
            refreshed_at: Instant::now(),
            power_refreshed_at: Instant::now(),
            identity_broker,
        };
        self.attrs.insert(pid, fresh.clone());
        fresh
    }

    /// Demand update from the UI (cheap atomic handoff upstream).
    pub fn set_demand(&mut self, d: TelemetryDemand) {
        self.demand = d;
    }

    /// Cumulative per-process counters for this tick, or `None` when the
    /// answer is genuinely unknown.
    ///
    /// Never returns an empty map to mean "no traffic": an unknown answer and
    /// a measured zero are different, and only the caller's `None` branch may
    /// leave the snapshot fields unset.
    fn net_totals(&mut self, live: &HashSet<u32>) -> Option<HashMap<u32, net_etw::PidBytes>> {
        if !self.demand.wants(TelemetryDemand::PROCESS_NET) {
            // Dropping a local session here stops it and joins its consumer.
            self.net_source = NetSource::Undecided;
            self.prev_proc_net.clear();
            return None;
        }
        if let NetSource::Unavailable { since } = &self.net_source {
            let since = *since;
            // The service may have been installed or restarted since the last
            // tick. Asking is cheap while it is absent, and the answer is the
            // one the user is waiting for, so it is not part of the backoff.
            match core_service::brokered_process_network() {
                core_service::BrokeredNetwork::Sample(sample) => {
                    self.net_source = NetSource::Broker { misses: 0 };
                    return sample.active.then(|| sample_to_map(&sample));
                }
                // Already logged when this source was given up; a refusal does
                // not become permission by being asked again.
                core_service::BrokeredNetwork::Rejected(_) => return None,
                core_service::BrokeredNetwork::Unavailable => {}
            }
            if since.elapsed() < NET_SOURCE_RETRY {
                return None;
            }
            self.net_source = NetSource::Undecided;
        }
        if matches!(self.net_source, NetSource::Undecided) {
            let (source, first) = probe_net_source();
            self.net_source = source;
            // The probe already answered for this tick, and "nothing to publish"
            // is one of its legitimate answers: a session the probe started has
            // not delivered an event yet. Asking again would answer from that
            // same session - an EMPTY map, which the caller reads as "measured
            // no traffic" and renders as 0 B/s with a zeroed total for every
            // process.
            return first;
        }
        match &self.net_source {
            NetSource::Broker { misses } => {
                let misses = *misses;
                match core_service::brokered_process_network() {
                    core_service::BrokeredNetwork::Sample(sample) if sample.active => {
                        self.net_source = NetSource::Broker { misses: 0 };
                        Some(sample_to_map(&sample))
                    }
                    // The service is there but its own trace failed: unknown.
                    core_service::BrokeredNetwork::Sample(_) => {
                        self.net_source = NetSource::Broker { misses: 0 };
                        None
                    }
                    // A refusal is a policy decision and is final; an
                    // unreachable broker gets a few ticks of grace first.
                    core_service::BrokeredNetwork::Rejected(detail) => {
                        tracing::warn!(%detail, "broker refused network counters");
                        self.net_source = NetSource::Unavailable {
                            since: Instant::now(),
                        };
                        None
                    }
                    core_service::BrokeredNetwork::Unavailable => {
                        self.net_source = if misses + 1 >= BROKER_MISS_TOLERANCE {
                            NetSource::Unavailable {
                                since: Instant::now(),
                            }
                        } else {
                            NetSource::Broker { misses: misses + 1 }
                        };
                        None
                    }
                }
            }
            NetSource::Local(usage) if usage.is_running() => Some(usage.totals_pruned(live)),
            NetSource::Local(_) => {
                // Stopped underneath us: frozen totals would read as idle.
                tracing::warn!("per-process network trace ended unexpectedly; reporting unknown");
                self.net_source = NetSource::Unavailable {
                    since: Instant::now(),
                };
                None
            }
            _ => None,
        }
    }

    /// Fill per-process network rates from the ETW totals.
    ///
    /// Every process gets a value while the trace runs — an idle process
    /// really did move zero bytes — and every process keeps `None` while it
    /// does not, because "unknown" and "zero" are different answers.
    fn apply_process_network(&mut self, processes: &mut [ProcessEntry], now: Instant) {
        let live: HashSet<u32> = processes.iter().map(|p| p.pid).collect();
        let Some(totals) = self.net_totals(&live) else {
            return;
        };
        let mut next = HashMap::with_capacity(processes.len());
        for process in processes.iter_mut() {
            if process.synthetic {
                continue;
            }
            let bytes = totals.get(&process.pid).copied().unwrap_or_default();
            let (recv_bps, sent_bps) = process_net_rates(
                self.prev_proc_net.get(&process.pid),
                process.start_epoch_s,
                bytes,
                now,
            );
            process.net_recv_total = Some(bytes.received);
            process.net_sent_total = Some(bytes.sent);
            process.net_recv_bps = Some(recv_bps);
            process.net_sent_bps = Some(sent_bps);
            next.insert(
                process.pid,
                ProcNetSample {
                    start_epoch_s: process.start_epoch_s,
                    bytes,
                    at: now,
                },
            );
        }
        self.prev_proc_net = next;
    }

    /// One drained disk window for this tick, or `None` when the answer is
    /// genuinely unknown.
    fn disk_window(&mut self, live: &HashSet<u32>) -> Option<disk_etw::DiskWindow> {
        if !self.demand.wants(TelemetryDemand::PROCESS_DISK) {
            // Dropping a local session here stops it and joins its consumer.
            self.disk_source = DiskSource::Undecided;
            // Nothing may be carried across a gap of unknown length: the next
            // reading has to be measured, not inherited from minutes ago.
            self.last_proc_disk.clear();
            return None;
        }
        if let DiskSource::Unavailable { since } = &self.disk_source {
            let since = *since;
            // Same reasoning as `net_totals`: only the local trace is backed
            // off, so a service installed mid-session is picked up next tick.
            match core_service::brokered_process_disk() {
                core_service::BrokeredDisk::Sample(sample) => {
                    self.disk_source = DiskSource::Broker { misses: 0 };
                    return sample.active.then(|| disk_sample_to_window(sample));
                }
                core_service::BrokeredDisk::Rejected(_) => return None,
                core_service::BrokeredDisk::Unavailable => {}
            }
            if since.elapsed() < NET_SOURCE_RETRY {
                return None;
            }
            self.disk_source = DiskSource::Undecided;
        }
        if matches!(self.disk_source, DiskSource::Undecided) {
            let (source, first) = probe_disk_source();
            self.disk_source = source;
            if let Some(sample) = first.filter(|sample| sample.active) {
                return Some(disk_sample_to_window(sample));
            }
        }
        match &self.disk_source {
            DiskSource::Broker { misses } => {
                let misses = *misses;
                match core_service::brokered_process_disk() {
                    core_service::BrokeredDisk::Sample(sample) if sample.active => {
                        self.disk_source = DiskSource::Broker { misses: 0 };
                        Some(disk_sample_to_window(sample))
                    }
                    // The service is there but its own trace failed: unknown.
                    core_service::BrokeredDisk::Sample(_) => {
                        self.disk_source = DiskSource::Broker { misses: 0 };
                        None
                    }
                    core_service::BrokeredDisk::Rejected(detail) => {
                        tracing::warn!(%detail, "broker refused disk counters");
                        self.disk_source = DiskSource::Unavailable {
                            since: Instant::now(),
                        };
                        None
                    }
                    core_service::BrokeredDisk::Unavailable => {
                        self.disk_source = if misses + 1 >= BROKER_MISS_TOLERANCE {
                            DiskSource::Unavailable {
                                since: Instant::now(),
                            }
                        } else {
                            DiskSource::Broker { misses: misses + 1 }
                        };
                        None
                    }
                }
            }
            DiskSource::Local(usage) if usage.is_running() => Some(usage.take_window(live)),
            DiskSource::Local(_) => {
                // Stopped underneath us: an empty window would read as idle.
                tracing::warn!("per-process disk trace ended unexpectedly; reporting unknown");
                self.disk_source = DiskSource::Unavailable {
                    since: Instant::now(),
                };
                None
            }
            _ => None,
        }
    }

    /// Fill per-process disk activity from the drained ETW window.
    ///
    /// `disk_active_pct` is the percentage of WALL TIME the busiest disk it
    /// used was busy on this process's behalf: per disk, its share of that
    /// disk's service time scaled by that disk's active time from
    /// `disk_active` — the same records the header's busiest disk comes from. It is deliberately NOT derived from
    /// `disk_read_bps`/`disk_write_bps`: those are the kernel's per-process
    /// I/O byte counters, which count cache hits and miss paging I/O, so the
    /// process at the top of that column is routinely not the one keeping the
    /// disk busy.
    ///
    /// The scaling is what makes a row readable on its own. The bare share is
    /// a share of whatever disk work happened in the window, so on an idle
    /// disk a single request makes its issuer 100 % of it — a true statement
    /// about a denominator carrying no information, which showed up as rows
    /// flapping between 0 % and 100 % under a header reading 0 %. Scaling
    /// collapses that noise in proportion to how little the disks actually
    /// did, and makes rows sum to the header instead of needing it as context.
    ///
    /// Every live process gets a value while the trace runs — a process that
    /// issued nothing really did cause zero disk time — and every process
    /// keeps `None` while it does not. Unmeasured disks likewise leave every
    /// row unknown: a share of an unknown total is not a number.
    fn apply_process_disk(
        &mut self,
        processes: &mut [ProcessEntry],
        disk_active: &HashMap<u32, f32>,
    ) {
        let live: HashSet<u32> = processes.iter().map(|p| p.pid).collect();
        let Some(window) = self.disk_window(&live) else {
            return;
        };
        // A window can be too short to measure: the first one after a trace
        // starts covers the microseconds since it started, and two ticks
        // landing close together (the sampler thread starved while the window
        // is restored, say) leave the second one with almost no interval.
        // Rates from those would be absurd, so they are not measured — but
        // blanking the whole column is a worse answer than the reading from
        // one tick ago, which was really measured. Carry it forward; only a
        // process with nothing to carry stays unknown.
        const MIN_WINDOW_MS: u64 = 100;
        if window.since_ms < MIN_WINDOW_MS {
            carry_process_disk(&self.last_proc_disk, disk_active, processes);
            return;
        }
        // Records arrived and not one of them could be read: the payload does
        // not look the way the decoder expects. Leaving every process at 0 %
        // would claim nobody touched the disk while it sits at 100 % — the
        // fabricated measurement this program must never produce.
        if !window.decoded() {
            return;
        }
        let seconds = window.since_ms as f64 / 1000.0;
        let idle = disk_etw::PidDisk::default();
        for process in processes.iter_mut() {
            if process.synthetic {
                continue;
            }
            let disk = window.procs.get(&process.pid).unwrap_or(&idle);
            let shares = disk_shares(disk, &window);
            // Unmeasured disks leave the row unknown: a share of an unknown
            // total is not a number.
            if !disk_active.is_empty() {
                set_disk_active(process, &shares, disk_active);
            }
            if seconds > 0.0 {
                process.disk_phys_read_bps = Some(disk.read_bytes as f64 / seconds);
                process.disk_phys_write_bps = Some(disk.write_bytes as f64 / seconds);
            }
            if let (Some(_), Some(read_bps), Some(write_bps)) = (
                process.disk_active_pct,
                process.disk_phys_read_bps,
                process.disk_phys_write_bps,
            ) {
                self.last_proc_disk.insert(
                    process.pid,
                    ProcDiskSample {
                        start_epoch_s: process.start_epoch_s,
                        shares,
                        read_bps,
                        write_bps,
                    },
                );
            }
        }
        // Keyed by pid, so it has to be pruned to the processes that still
        // exist or a recycled PID would inherit a dead one's numbers.
        let live: HashSet<u32> = processes.iter().map(|p| p.pid).collect();
        self.last_proc_disk.retain(|pid, _| live.contains(pid));
    }
}

/// Re-apply the last measured disk values over a window too short to produce
/// new ones.
///
/// The identity check is what keeps this honest: a PID that has been recycled
/// since the reading was taken is a different process and gets unknown, not
/// the dead one's numbers.
///
/// What is carried is each process's SHARE of each disk; the percentage is
/// rebuilt from the disks' current active time. Carrying the old percentage
/// left a row at 100 % under a header that had dropped to 0 %.
fn carry_process_disk(
    last_proc_disk: &HashMap<u32, ProcDiskSample>,
    disk_active: &HashMap<u32, f32>,
    processes: &mut [ProcessEntry],
) {
    for process in processes.iter_mut() {
        if process.synthetic {
            continue;
        }
        let Some(last) = last_proc_disk.get(&process.pid) else {
            continue;
        };
        if last.start_epoch_s != process.start_epoch_s {
            continue;
        }
        if !disk_active.is_empty() {
            set_disk_active(process, &last.shares, disk_active);
        }
        process.disk_phys_read_bps = Some(last.read_bps);
        process.disk_phys_write_bps = Some(last.write_bps);
    }
}

/// Whether a process sysinfo still enumerates has actually gone away.
///
/// On Windows NT the kernel process table
/// (`NtQuerySystemInformation(SystemProcessInformation)`) is the authoritative
/// source for active processes, matching native Task Manager. When an
/// application crashes or exits (a game closing, a GPU driver TDR, an
/// unhandled exception) the kernel removes it from that list — but if any
/// other process (or sysinfo's own query handle) still holds a handle to it,
/// ToolHelp32 snapshots keep enumerating the lingering EPROCESS object as a
/// zombie. Rendering those is the visible bug: rows for programs the user
/// already closed.
///
/// `threads` is the count the kernel table reports for this exact process
/// identity (`None` when the table does not list it). A process is omitted
/// from the snapshot, and its caches purged, when:
/// 1. it has 0 threads, OR
/// 2. (only when the table did not list it) it is explicitly signaled or
///    carries an exit code, OR
/// 3. it is absent from the kernel's active process table AND was not
///    freshly spawned within the last 2 seconds. That grace window exists
///    because a process created between the kernel-table read and this check
///    is legitimately missing from the table, and evicting it would make new
///    processes flicker.
///
/// A process the table lists with running threads has not exited, which
/// decides practically every row without a probe. `terminated` and
/// `live_in_kernel_table` are closures, not `bool`s, so they stay behind
/// that check: `is_process_terminated` opens up to three handles, and asking
/// it for every live process put that many `OpenProcess` calls per process
/// per tick on the sampler's hot path (three failing ones for each process
/// an unelevated session cannot open).
///
/// pids 0 and 4 (`[System Process]`, `System`) are never evicted: they have
/// no ordinary lifetime and fail several of these probes by construction.
fn is_zombie(
    pid: u32,
    threads: Option<u32>,
    start_epoch_s: Option<i64>,
    now_s: i64,
    terminated: impl FnOnce() -> bool,
    live_in_kernel_table: impl FnOnce() -> bool,
) -> bool {
    if pid <= 4 {
        return false;
    }
    match threads {
        Some(0) => return true,
        Some(_) => return false,
        None => {}
    }
    if terminated() {
        return true;
    }
    if !live_in_kernel_table() {
        let is_recent = start_epoch_s.is_some_and(|s| {
            (now_s - tm_core::model::epoch_timestamp_to_unix_seconds(s)).abs() <= 2
        });
        return !is_recent;
    }
    false
}

/// Fold the per-process GPU view into the rows.
///
/// Busiest-engine utilization plus the dominant engine label ("GPU 0 - 3D"),
/// the per-engine shares group rows aggregate, and dedicated/shared memory —
/// all over `gpus`, the adapters the machine totals come from. A row the
/// view does not mention keeps its `None`s: an unmeasured process is not an
/// idle one.
fn apply_process_gpu(
    processes: &mut [ProcessEntry],
    gpus: &[GpuInfo],
    engine_records: &[perfcounters::GpuEngineRecord],
    mem_records: &[perfcounters::GpuMemRecord],
) {
    if engine_records.is_empty() && mem_records.is_empty() {
        return;
    }
    let mut per_pid: HashMap<u32, gpu::ProcessGpuView> =
        gpu::process_gpu_view(gpus, engine_records, mem_records)
            .into_iter()
            .map(|v| (v.pid, v))
            .collect();
    for e in processes.iter_mut() {
        if let Some(g) = per_pid.remove(&e.pid) {
            e.gpu_util_pct = Some(g.util_pct);
            e.gpu_dedicated_bytes = Some(g.dedicated_bytes);
            e.gpu_shared_bytes = Some(g.shared_bytes);
            e.gpu_mem_bytes = Some(g.dedicated_bytes);
            e.gpu_engine_label = g.dominant_engine;
            e.gpu_engines = g.engines;
        }
    }
}

impl SystemCollector for Sampler {
    fn backend_name(&self) -> &'static str {
        "windows/sysinfo+pdh+nt-cpu"
    }

    fn sample(&mut self, started: Instant) -> Result<Snapshot> {
        self.lazy_init();
        self.tick_no += 1;
        self.sample_inner(started)
    }
}

impl Sampler {
    /// Merged adapter view for the Performance page.
    ///
    /// Static adapter info is probed once, and again only when the counters
    /// name an adapter the cached list does not know: a driver update or PnP
    /// restart gives the GPU a new LUID, and an eGPU can arrive later. Never
    /// re-probing left every record unmatched and the Performance GPU card
    /// at a fabricated 0 % until restart. Re-probes are rate-limited because
    /// PDH can also report LUIDs DXGI never enumerates.
    /// DXGI enumeration is skipped entirely until GPU telemetry is first
    /// demanded so a default Processes page cannot wake a dormant dGPU —
    /// which is why the probe is gated on the demand AND on any of the three
    /// record sets having produced something.
    fn collect_gpus(
        &mut self,
        engine_records: &[perfcounters::GpuEngineRecord],
        adapter_mem_records: &[perfcounters::GpuAdapterMemRecord],
        mem_records: &[perfcounters::GpuMemRecord],
    ) -> Vec<GpuInfo> {
        const GPU_REPROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
        let wanted = !engine_records.is_empty()
            || !adapter_mem_records.is_empty()
            || !mem_records.is_empty()
            || self.demand.any_gpu();
        let unknown_adapter = self.gpu_adapters.as_ref().is_some_and(|known| {
            engine_records
                .iter()
                .map(|r| r.luid)
                .chain(adapter_mem_records.iter().map(|r| r.luid))
                .any(|luid| !known.iter().any(|a| luid == a.luid))
        });
        let reprobe_due = self
            .gpu_probed_at
            .is_none_or(|at| at.elapsed() >= GPU_REPROBE_INTERVAL);
        if (wanted && self.gpu_adapters.is_none()) || (unknown_adapter && reprobe_due) {
            self.start_gpu_probe();
        }
        self.finish_gpu_probe();
        match self.gpu_adapters.clone() {
            Some(adapters) => gpu::merge(
                gpu::filter_adapters(adapters),
                engine_records,
                adapter_mem_records,
            ),
            None => Vec::new(),
        }
    }

    /// List the graphics adapters on a thread of its own, unless one already does.
    ///
    /// DXGI loads every graphics driver for this, which takes some 300 ms. The first
    /// process list must not wait for that: it was ready long before.
    fn start_gpu_probe(&mut self) {
        if self.gpu_probe.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tm-gpu-probe".into())
            .spawn(move || {
                let _ = tx.send(gpu::adapters());
            });
        match spawned {
            Ok(_) => self.gpu_probe = Some(rx),
            Err(error) => {
                tracing::warn!(%error, "could not start the graphics adapter probe thread");
                self.gpu_adapters = Some(gpu::adapters());
            }
        }
        self.gpu_probed_at = Some(Instant::now());
    }

    /// Take over the list of a finished probe.
    ///
    /// Only the Performance page waits for the very first one. It has a card per
    /// adapter, and it falls back to another card when the selected one is missing.
    fn finish_gpu_probe(&mut self) {
        use std::sync::mpsc::RecvTimeoutError;
        let Some(probe) = &self.gpu_probe else {
            return;
        };
        let wait = if self.gpu_adapters.is_none() && self.demand.wants(TelemetryDemand::GPU_ADAPTER)
        {
            GPU_PROBE_WAIT
        } else {
            Duration::ZERO
        };
        match probe.recv_timeout(wait) {
            Ok(adapters) => {
                self.gpu_adapters = Some(adapters);
                self.gpu_probe = None;
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The probe died. The next tick may start another one.
            Err(RecvTimeoutError::Disconnected) => self.gpu_probe = None,
        }
    }

    /// Read the file description of every running program, several files at a time.
    ///
    /// Each one is read once and cached. The first tick needs all of them, and reading
    /// them one after the other kept a new window waiting for its process list.
    fn warm_program_versions(&mut self) {
        let mut programs = HashSet::new();
        for process in self.cpu_load.live_processes() {
            let path = self.image_paths.get(process.pid, process.start_epoch_s);
            programs.extend(path.map(|path| path.to_string_lossy().into_owned()));
        }
        let programs: Vec<String> = programs.into_iter().collect();
        in_parallel(&programs, |path| {
            version::query(path);
        });
    }

    /// One entry per physical disk ("Disk 0 (C: D:)", like Task Manager), with
    /// the PDH PhysicalDisk rates and the capacity of the volumes on it.
    ///
    /// Per physical disk, not per volume: two volumes on one disk were two
    /// cards each claiming the whole disk's active time and throughput, and a
    /// disk without a drive letter had no card — while the per-process Disk
    /// active time column is per physical disk. A volume no counter instance
    /// claims (the counters are asleep or still warming) keeps a card of its
    /// own with unknown activity.
    fn collect_disks(
        &self,
        disk_perf: &[perfcounters::DiskPerf],
    ) -> (Vec<DiskInfo>, Vec<VolumeInfo>) {
        let volumes: Vec<(String, MediaKind, u64, u64)> = self
            .disks
            .iter()
            .map(|d| {
                let media = match d.kind() {
                    sysinfo::DiskKind::SSD | sysinfo::DiskKind::HDD if d.is_removable() => {
                        MediaKind::Usb
                    }
                    sysinfo::DiskKind::SSD => MediaKind::Ssd,
                    sysinfo::DiskKind::HDD => MediaKind::Hdd,
                    _ => MediaKind::Unknown,
                };
                (
                    d.mount_point().to_string_lossy().to_string(),
                    media,
                    d.total_space(),
                    d.available_space(),
                )
            })
            .collect();
        let volume_infos: Vec<VolumeInfo> = volumes
            .iter()
            .map(|(mount, _, total_bytes, free_bytes)| VolumeInfo {
                mount: mount.clone(),
                total_bytes: *total_bytes,
                free_bytes: *free_bytes,
            })
            .collect();
        let mut physical: Vec<(u32, &perfcounters::DiskPerf)> = disk_perf
            .iter()
            .filter_map(|perf| Some((physical_disk_number(&perf.instance)?, perf)))
            .collect();
        physical.sort_by_key(|(number, _)| *number);
        let mut claimed = vec![false; volumes.len()];
        let mut disks = Vec::new();
        for (number, perf) in physical {
            let members: Vec<usize> = (0..volumes.len())
                .filter(|&i| perf.matches_mount(&volumes[i].0))
                .collect();
            for &i in &members {
                claimed[i] = true;
            }
            let letters: Vec<String> = members
                .iter()
                .map(|&i| disk_id_for_mount(&volumes[i].0))
                .collect();
            let first = members.first().map(|&i| &volumes[i]);
            let probe = if self.demand.wants(TelemetryDemand::DISK_HEALTH) {
                super::storage_temp::read_disk_smart(number)
            } else {
                super::storage_temp::DiskProbeResult::default()
            };
            disks.push(DiskInfo {
                id: if letters.is_empty() {
                    number.to_string()
                } else {
                    format!("{number} ({})", letters.join(" "))
                },
                number: Some(number),
                // A disk without a mounted volume still needs a unique key.
                mount: first.map_or_else(
                    || format!(r"\\.\PhysicalDrive{number}"),
                    |volume| volume.0.clone(),
                ),
                label: String::new(),
                media: first.map_or(MediaKind::Unknown, |volume| volume.1),
                // Formatted capacity of its volumes; 0 (rendered as unknown)
                // for a disk none of them sit on.
                total_bytes: members.iter().map(|&i| volumes[i].2).sum(),
                free_bytes: members.iter().map(|&i| volumes[i].3).sum(),
                active_pct: Some(perf.active_pct),
                // The rates come from this PDH instance, so they are measured.
                rates_measured: true,
                read_bps: perf.read_bps,
                write_bps: perf.write_bps,
                avg_resp_ms: perf.avg_resp_ms,
                total_read_bytes: 0,
                total_written_bytes: 0,
                model: probe.model,
                volumes: Vec::new(),
                temperature_c: probe.smart.as_ref().and_then(|s| s.temperature_c),
                smart: probe.smart.map(|b| *b),
            });
        }
        for (i, (mount, media, total_bytes, free_bytes)) in volumes.into_iter().enumerate() {
            if claimed[i] {
                continue;
            }
            disks.push(DiskInfo {
                id: disk_id_for_mount(&mount),
                number: None,
                mount,
                label: String::new(),
                media,
                total_bytes,
                free_bytes,
                // `None` while the PhysicalDisk PDH group is asleep or
                // still warming: an unmeasured disk is not an idle one.
                active_pct: None,
                // No PDH instance, so the rates below are placeholders.
                rates_measured: false,
                read_bps: 0.0,
                write_bps: 0.0,
                avg_resp_ms: 0.0,
                total_read_bytes: 0,
                total_written_bytes: 0,
                model: String::new(),
                volumes: Vec::new(),
                temperature_c: None,
                smart: None,
            });
        }
        (disks, volume_infos)
    }

    /// Adapter rates for this tick, and the running totals the next tick
    /// differences against.
    ///
    /// Byte-rate counters run on the sampling cadence; the native adapter
    /// metadata walk (desc/link/IP) is cached for `NET_META_TTL` so it does
    /// not run every tick. The Wi-Fi connection details are NOT part of that
    /// walk — see [`Self::collect_wifi`].
    fn collect_networks(&mut self, interval_s: f64) -> Vec<NetworkInfo> {
        const NET_META_TTL: std::time::Duration = std::time::Duration::from_secs(5);
        let adapter_info = match &self.net_meta_cache {
            Some((at, map)) if at.elapsed() < NET_META_TTL => map.clone(),
            _ => {
                let fresh = net_info::adapters();
                self.net_meta_cache = Some((Instant::now(), fresh.clone()));
                fresh
            }
        };
        let wifi = self.collect_wifi(Instant::now());
        let mut nets = Vec::new();
        for net_info::AdapterTraffic {
            name,
            received,
            sent,
        } in &self.networks
        {
            let (recv_total, sent_total) = (*received, *sent);
            let (recv_bps, sent_bps) = match (
                self.prev_net_totals.get(name).copied(),
                self.first_tick_done,
            ) {
                (Some((pr, ps)), true) => (
                    recv_total.saturating_sub(pr) as f64 / interval_s,
                    sent_total.saturating_sub(ps) as f64 / interval_s,
                ),
                _ => (0.0, 0.0),
            };
            let ai = adapter_info.get(name);
            let wifi_info =
                ai.and_then(|a| wifi.as_ref().and_then(|w| w.by_guid.get(&a.interface_guid)));
            nets.push(NetworkInfo {
                name: name.to_string(),
                desc: ai.map_or_else(String::new, |a| a.desc.clone()),
                kind: classify_adapter(name),
                oper_up: ai.is_some_and(|a| a.oper_up),
                recv_bps,
                sent_bps,
                total_recv_bytes: recv_total,
                total_sent_bytes: sent_total,
                link_bps: ai.map_or(0, |a| a.link_bps),
                ssid: wifi_info.map(|w| w.ssid.clone()),
                ipv4: ai.and_then(|a| a.ipv4.clone()),
                ipv6: ai.and_then(|a| a.ipv6.clone()),
                signal_quality_pct: wifi_info.map(|w| w.signal_quality_pct),
                wifi_access_denied: wifi.as_ref().is_some_and(|w| w.access_denied),
            });
        }
        self.prev_net_totals.clear();
        for n in &nets {
            self.prev_net_totals
                .insert(n.name.clone(), (n.total_recv_bytes, n.total_sent_bytes));
        }
        nets
    }

    /// Wi-Fi connection facts (SSID, signal) — the one location-gated call
    /// in the program, see [`net_info::wifi_details`].
    ///
    /// Two gates, both mandatory:
    ///
    /// 1. `TelemetryDemand::WIFI_DETAILS` must be set. The UI derives it
    ///    from the user's explicit opt-in (`Settings.wifi_details`) AND the
    ///    rows being on screen; a hidden window (tray) demands only
    ///    [`TelemetryDemand::hidden`], which never contains the bit. No
    ///    demand means the gated API is never called: no location permission
    ///    prompt, no "location in use" tray activity.
    /// 2. At most one collection per [`WIFI_META_TTL`], so consented use
    ///    does not re-surface the location activity every tick.
    ///
    /// With the demand off the cache is dropped, not kept: turning the
    /// opt-in off must stop DISPLAYING the SSID, not merely stop refreshing
    /// it.
    fn collect_wifi(&mut self, now: Instant) -> Option<net_info::WifiDetails> {
        let last = self.wifi_cache.as_ref().map(|(at, _)| *at);
        if !wifi_collection_due(self.demand, last, now) {
            if !self.demand.wants(TelemetryDemand::WIFI_DETAILS) {
                self.wifi_cache = None;
            }
            return self.wifi_cache.as_ref().map(|(_, w)| w.clone());
        }
        let fresh = net_info::wifi_details();
        if fresh.access_denied && !self.wifi_denied_logged {
            self.wifi_denied_logged = true;
            tracing::warn!(
                "Wi-Fi details unavailable: Windows denied the location-gated WLAN query \
                 (precise-location consent missing or declined)"
            );
        }
        self.wifi_cache = Some((now, fresh.clone()));
        Some(fresh)
    }

    fn sample_inner(&mut self, started: Instant) -> Result<Snapshot> {
        let interval_s = self
            .last_tick
            .map_or(1.0, |t| started.duration_since(t).as_secs_f64())
            .clamp(0.05, 3600.0);

        // ---- CPU load first ---------------------------------------------------
        // Sampled before everything else so its delta window stays tight and
        // independent of how long the rest of the tick takes. Time-based and
        // therefore immune to boost clocks (see win/cpu_load.rs). When a
        // window is too short to be trustworthy we keep the previous sample.
        if let Some(s) = self.cpu_load.sample() {
            self.last_load = Some(s);
        }
        if !self.cpu_load.last_process_table_fresh() {
            return Err(tm_core::error::TmError::platform(
                "NtQuerySystemInformation(SystemProcessInformation)",
                "kernel process table query failed; refusing to publish a stale process list",
            ));
        }
        // Only a tick that goes on to read the counters ends the interval; one
        // that failed above leaves its time to the next.
        self.last_tick = Some(started);
        let load = self.last_load.clone();

        if self.tick_no == 1 {
            self.warm_program_versions();
        }

        // ---- refresh raw data --------------------------------------------------
        self.refresh_raw(started);

        let window_owners = windows_enum::window_owners();
        self.not_responding_hold
            .retain_windowed(&window_owners.visible);

        // ---- CPU -----------------------------------------------------------------
        // Static identity/frequency from sysinfo; load numbers exclusively
        // from the time-based accountant above.
        let (cpu_brand, cpu_vendor, sysinfo_freq_mhz) = {
            let cpus = self.sys.cpus();
            (
                cpus.first()
                    .map(|c| c.brand().to_string())
                    .unwrap_or_default(),
                cpus.first()
                    .map(|c| c.vendor_id().to_string())
                    .unwrap_or_default(),
                cpus.iter().map(|c| c.frequency() as f32).sum::<f32>() / cpus.len().max(1) as f32,
            )
        };
        let logical = load
            .as_ref()
            .map(|l| l.per_core_pct.len())
            .filter(|n| *n > 0)
            .unwrap_or_else(|| self.sys.cpus().len())
            .max(1);
        let (utilization, per_core_pct) = match load.as_ref() {
            Some(l) => (l.global_pct.clamp(0.0, 100.0), l.per_core_pct.clone()),
            None => (0.0, Vec::new()),
        };
        let cpu_available = load.is_some();

        // ---- memory ----------------------------------------------------------------
        let mem_total = self.sys.total_memory();
        let mem_used = self.sys.used_memory();
        let mem_avail = self.sys.available_memory();
        let win_mem = perfcounters::query_windows_memory();
        // The page-list breakdown is one extra NT query per tick; it is cheap
        // and constant-size, unlike the grow-and-retry process table.
        let page_lists = perfcounters::query_windows_memory_lists();

        // ---- PDH: asynchronous demand-gated collection ------------------------
        // Collecting wildcard GPU/Disk/Perflib PDH queries on a dedicated
        // worker keeps `tm-engine` publishing live CPU, RAM, process, and
        // taskbar updates even when PDH stalls under extreme memory pressure.
        // Snapshots older than `PDH_STALE_AFTER` expire cleanly to unavailable.
        let pdh_snap = self.pdh.request_and_read(self.demand, started);
        let (
            gpu_engine_records,
            gpu_adapter_mem_records,
            gpu_mem_records,
            disk_perf,
            cpu_perf_pct,
            cpu_pdh_failed,
            interrupt_pct,
        ) = match pdh_snap.as_deref() {
            Some(s) => (
                s.gpu_engines.as_slice(),
                s.gpu_adapter_memory.as_slice(),
                s.gpu_memory.as_slice(),
                s.disks.as_slice(),
                s.cpu_perf_pct,
                s.cpu_counter_failed,
                s.interrupt_pct,
            ),
            None => (&[][..], &[][..], &[][..], &[][..], None, false, None),
        };

        // Current speed, Task-Manager style: base clock × average
        // "% Processor Performance" across all cores. sysinfo's frequency
        // (CallNtPowerInformation CurrentMhz) reports the fixed nominal clock
        // on modern Windows, so it is only a fallback when the counter is
        // unavailable on this system. While the counter warms up we report
        // 0 — the UI renders that as "—" instead of pretending the nominal
        // clock were the measured speed.
        let freq_base_mhz = self.cpu_static.as_ref().map_or(0.0, |c| c.base_mhz);
        let freq = match cpu_perf_pct {
            Some(pct) if freq_base_mhz > 0.0 => freq_base_mhz * pct / 100.0,
            _ if cpu_pdh_failed => sysinfo_freq_mhz,
            _ => 0.0,
        };

        // ---- processes ------------------------------------------------------------
        let kernel_procs = self.cpu_load.live_processes();
        let n_procs = kernel_procs.len();

        // Purge attribute-cache entries of processes that no longer exist.
        if self.tick_no.is_multiple_of(16) {
            let alive: HashSet<u32> = kernel_procs.iter().map(|p| p.pid).collect();
            self.attrs.retain(|pid, _| alive.contains(pid));
            self.exe_versions.retain(|pid, _| alive.contains(pid));
            // A recycled PID must never inherit the previous process's path.
            self.image_paths.retain_live(&alive);
        }

        // Drop cached attributes for processes WE just changed. Priority,
        // EcoQoS and UAC virtualization otherwise stay stale for the rest of
        // [`ATTR_REFRESH_TTL`], which is what made a context-menu priority
        // change take up to ten seconds to show up (and made the immediate
        // post-action refresh re-read the cache instead of the process).
        for pid in process_ops::take_changed_attrs() {
            self.attrs.remove(&pid);
        }

        let mut processes: Vec<ProcessEntry> = Vec::with_capacity(n_procs);
        let service_catalog = process_ops::service_catalog_cached();

        let now_s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        for kp in kernel_procs {
            let pid_u = kp.pid;
            let start_epoch_s = kp
                .start_epoch_s
                .or_else(|| super::process_ops::creation_epoch_of_pid(pid_u));
            let threads = Some(kp.thread_count);

            let is_dead = is_zombie(
                pid_u,
                threads,
                start_epoch_s,
                now_s,
                || is_process_terminated(pid_u),
                || self.cpu_load.is_process_live(pid_u, start_epoch_s),
            );

            if is_dead {
                self.attrs.remove(&pid_u);
                self.exe_versions.remove(&pid_u);
                self.image_paths.remove(pid_u);
                self.prev_proc_net.remove(&pid_u);
                self.last_proc_disk.remove(&pid_u);
                continue;
            }

            let service_path = service_catalog.paths_by_pid.get(&pid_u);
            let kernel_exe = self
                .image_paths
                .get(pid_u, start_epoch_s)
                .filter(|p| !p.as_os_str().is_empty());
            let service_matches = service_entry_matches_process(
                service_path.map(std::path::PathBuf::as_path),
                &kp.name,
                kernel_exe.as_deref(),
            );
            let exe_owned = kernel_exe
                .or_else(|| service_matches.then(|| service_path.cloned()).flatten())
                .filter(|p| !p.as_os_str().is_empty());
            let name = if !kp.name.is_empty() {
                kp.name
            } else if let Some(file_name) = exe_owned.as_ref().and_then(|p| p.file_name()) {
                file_name.to_string_lossy().into_owned()
            } else {
                format!("pid {pid_u}")
            };
            let has_window = window_owners.visible.contains(&pid_u);

            let mut entry = ProcessEntry::new(pid_u, name);
            // Friendly name (FileDescription) like TM: "Windows-Explorer".
            if let Some(exe) = exe_owned.as_ref() {
                let ver = self.version_for(pid_u, start_epoch_s, exe);
                if !ver[0].is_empty() {
                    entry.display = ver[0].clone();
                }
                if !ver[1].is_empty() {
                    entry.company = Some(ver[1].clone());
                }
            }
            entry.start_epoch_s = start_epoch_s;
            entry.ppid = kp.parent_pid;

            entry.status = ProcStatus::Running;
            // The hung observation is folded in for EVERY process, not only the
            // ones about to be labelled: a process that pumped again this tick
            // has to clear its hold, or the next hang would inherit the old
            // one's start and be reported instantly.
            let hung_long_enough = self.not_responding_hold.observe(
                pid_u,
                entry.start_epoch_s,
                window_owners.not_responding.contains(&pid_u),
                started,
            );
            if kp.suspended {
                entry.status = ProcStatus::Suspended;
            } else if hung_long_enough {
                entry.status = ProcStatus::NotResponding;
            }
            // Time-based share of total machine capacity + absolute CPU time,
            // both straight from the kernel's accumulators (cpu_load.rs).
            let pc = load.as_ref().and_then(|l| l.procs.get(&pid_u));
            entry.cpu_pct = pc.map(|c| c.pct);
            let ws_total = Some(kp.working_set);
            entry.working_set_bytes = ws_total;

            let ws_private = Some(kp.working_set_private);
            entry.private_working_set_bytes = ws_private;
            entry.mem_bytes = kp.working_set_private;
            entry.commit_bytes = Some(kp.commit);
            entry.peak_mem_bytes = Some(kp.peak_working_set);
            entry.cpu_time_s = pc.map(|c| c.total_time_100ns as f64 / 10_000_000.0);
            // The honest disk-pressure pair, straight from the same kernel
            // table as the CPU times: how many requests this process issued,
            // and how many of its page faults had to come off a disk. The byte
            // counters below cannot answer either question.
            entry.io_ops_per_s = pc.and_then(|c| c.io_ops_per_s);
            entry.hard_faults_per_s = pc.and_then(|c| c.hard_faults_per_s);
            entry.disk_read_bps = pc.and_then(|c| c.io_read_bps).unwrap_or(0.0);
            entry.disk_write_bps = pc.and_then(|c| c.io_write_bps).unwrap_or(0.0);
            entry.disk_read_total = pc
                .and_then(|c| c.io_read_total)
                .or(kp.io_read_total)
                .unwrap_or(0);
            entry.disk_write_total = pc
                .and_then(|c| c.io_write_total)
                .or(kp.io_write_total)
                .unwrap_or(0);
            entry.io_other_bps = pc.and_then(|c| c.io_other_bps);
            entry.io_other_total = pc.and_then(|c| c.io_other_total).or(kp.io_other_total);
            entry.io_read_ops = pc.and_then(|c| c.io_read_ops).or(kp.io_read_ops);
            entry.io_write_ops = pc.and_then(|c| c.io_write_ops).or(kp.io_write_ops);
            entry.io_other_ops = pc.and_then(|c| c.io_other_ops).or(kp.io_other_ops);
            entry.io_read_bytes_delta = pc.and_then(|c| c.io_read_bytes_delta);
            entry.io_write_bytes_delta = pc.and_then(|c| c.io_write_bytes_delta);
            entry.io_other_bytes_delta = pc.and_then(|c| c.io_other_bytes_delta);
            entry.io_read_ops_delta = pc.and_then(|c| c.io_read_ops_delta);
            entry.io_write_ops_delta = pc.and_then(|c| c.io_write_ops_delta);
            entry.io_other_ops_delta = pc.and_then(|c| c.io_other_ops_delta);
            entry.has_window = has_window;
            if let Some(windows) = window_owners.windows.get(&pid_u) {
                entry.windows = windows.clone();
            }
            entry.service_name = service_matches
                .then(|| service_catalog.names_by_pid.get(&pid_u))
                .flatten()
                .map(|names| names.join(", "));
            entry.exe_path = exe_owned;
            entry.threads = threads;
            processes.push(entry);
        }

        // ---- slow-changing native attributes (cached, staggered TTL) ----------
        // Applied in a separate pass to keep `&mut self` attribute caching
        // separate from the kernel process-table construction pass above.
        let mut broker_calls_used = 0usize;
        let mut broker_time_used = Duration::ZERO;
        let mut packages: HashMap<u32, super::package::ProcessPackage> = HashMap::new();
        for p in processes.iter_mut() {
            let a = self.attrs_for(
                p.pid,
                p.start_epoch_s,
                &mut broker_calls_used,
                &mut broker_time_used,
            );
            // Same story as the image path: `session_id_of` needs a handle, so
            // every process this token cannot open reported "—" even though
            // the kernel process table carries a session for ALL of them. The
            // fallback existed but was only ever used to infer the user name.
            p.session_id = a
                .session_id
                .or_else(|| self.cpu_load.session_id_of(p.pid, p.start_epoch_s));
            p.priority = a.priority;
            // Protected processes (System, Registry, Secure System, csrss,
            // PPL services) refuse OpenProcess, so GetPriorityClass cannot
            // see them and `a.priority` is Unknown — the Details column read
            // "—" and the context menu ticked nothing. The kernel process
            // table already carries a base priority for EVERY process; map
            // that instead of reporting the value as unknowable.
            if p.priority == PriorityClass::Unknown
                && let Some(base) = self.cpu_load.base_priority(p.pid, p.start_epoch_s)
            {
                p.priority = process_ops::priority_class_from_base(base);
            }
            p.handles = a
                .handles
                .or_else(|| self.cpu_load.handle_count_of(p.pid, p.start_epoch_s));
            let norm = p.name.to_ascii_lowercase();
            let stem = norm.strip_suffix(".exe").unwrap_or(&norm);
            // Ask the kernel when handle/SCM lookups failed. A path guessed
            // from another process with the same image name is not identity:
            // it could replay that executable's saved scheduling rules onto
            // this unrelated process.
            if p.exe_path.is_none() {
                p.exe_path = self
                    .image_paths
                    .get(p.pid, p.start_epoch_s)
                    .filter(|exe| !exe.as_os_str().is_empty());
                if let Some(exe) = p.exe_path.as_ref() {
                    let ver = self.version_for(p.pid, p.start_epoch_s, exe);
                    if p.display == p.name && !ver[0].is_empty() {
                        p.display = ver[0].clone();
                    }
                    if p.company.is_none() && !ver[1].is_empty() {
                        p.company = Some(ver[1].clone());
                    }
                }
            }

            let verified_windows_image = is_windows_owned_image(p) == Some(true);
            // The kernel names pseudo-processes itself (bare pseudo-name,
            // never a path), which is the only identity evidence they have:
            // there is no image file to verify and no token to read.
            let kernel_pseudo = kernel_pseudo_role(p.exe_path.as_deref()).is_some();
            let is_kernel_or_system = p.pid == 0
                || p.pid == 4
                || kernel_pseudo
                || (classify::is_core_os_image(&p.name) && verified_windows_image);

            p.wow64 = a.wow64;
            if p.wow64.is_none() {
                if kernel_pseudo {
                    // No image file exists to inspect, and kernel context is
                    // never a WOW64 process.
                    p.wow64 = Some(false);
                } else if let Some(exe_path) = &p.exe_path {
                    p.wow64 = process_ops::pe_is_wow64(exe_path);
                } else if is_kernel_or_system {
                    p.wow64 = Some(false);
                }
                if p.wow64.is_some()
                    && let Some(entry) = self.attrs.get_mut(&p.pid)
                {
                    entry.wow64 = p.wow64;
                }
            }
            if let Some(package) = &a.package {
                p.package_full_name = Some(package.full_name.clone());
                packages.insert(p.pid, package.clone());
            }
            p.elevated = a.elevated;
            p.uac_virtualization = a.uac_virtualization;
            p.power_throttled = a.power_throttled;
            let service_matches = service_entry_matches_process(
                service_catalog
                    .paths_by_pid
                    .get(&p.pid)
                    .map(std::path::PathBuf::as_path),
                &p.name,
                p.exe_path.as_deref(),
            );
            p.command_line = a.command_line;
            if p.command_line.is_none() && service_matches {
                p.command_line = service_catalog.command_lines_by_pid.get(&p.pid).cloned();
                if p.command_line.is_some()
                    && let Some(entry) = self.attrs.get_mut(&p.pid)
                {
                    entry.command_line = p.command_line.clone();
                }
            }
            p.critical = a.critical;
            if p.user_sid.is_none() {
                p.user_sid = a.user_sid.clone();
            }
            // The User column is filled from strongest to weakest source:
            // local `PROCESS_QUERY_LIMITED_INFORMATION` token read (plus
            // LocalSystem broker / elevated fallback for other accounts'
            // processes), the per-PID service account from the SCM catalog
            // (guarded against PID reuse via image-name matching), and known
            // system/kernel session roles. Anything else stays unknown; a
            // guessed account is worse than "—".
            if p.user.is_none() {
                p.user = a.user.clone();
            }
            if p.user.is_none() && service_matches {
                p.user = service_catalog.accounts_by_pid.get(&p.pid).cloned();
            }
            if p.user.is_none() {
                let session = a
                    .session_id
                    .or_else(|| self.cpu_load.session_id_of(p.pid, p.start_epoch_s));
                p.user = if p.pid == 0 || p.pid == 4 {
                    Some("SYSTEM".to_string())
                } else {
                    let evidence = if verified_windows_image {
                        RoleEvidence::VerifiedWindowsImage
                    } else if kernel_pseudo {
                        RoleEvidence::KernelPseudoProcess
                    } else {
                        RoleEvidence::None
                    };
                    fallback_user_for_known_role(stem, session, evidence)
                };
            }
            canonicalize_machine_account(p, &self.static_hostname);
            // The SID column stays useful for session-0 hosts whose token
            // cannot be opened: the three well-known service accounts have
            // fixed SIDs.
            if p.user_sid.is_none()
                && let Some(sid) = p
                    .user
                    .as_deref()
                    .and_then(process_ops::well_known_sid_for_account)
            {
                p.user_sid = Some(sid.to_string());
            }

            // If token_security could not query elevation (e.g. kernel processes,
            // protected processes or session 0 services), infer it from identity:
            // kernel pseudo-processes, verified core OS images and known
            // privileged accounts run without UAC virtualization.
            if p.elevated.is_none() && is_kernel_or_system {
                p.elevated = Some(true);
                if p.uac_virtualization.is_none() {
                    p.uac_virtualization = Some(tm_core::model::UacVirtualization::NotAllowed);
                }
            }
            infer_elevation_from_account(p);
        }

        // A per-session helper of a service often runs under the same
        // protected account the service does, which no handle query reaches
        // (NVIDIA's session container). The SCM catalog names the service
        // account authoritatively, so a same-image child may inherit it.
        inherit_same_image_service_accounts(&mut processes, &service_catalog);
        // Inheritance above can hand a privileged account to a row AFTER its
        // elevation inference already ran (a same-image child of a service
        // host shows "SYSTEM" with "Unknown" elevation otherwise). The same
        // account means the same UAC state, so infer again for the rows that
        // gained one.
        for p in processes.iter_mut() {
            infer_elevation_from_account(p);
        }

        // ---- classification refinement + App grouping (TM semantics) -------------
        // Every process with a visible window is an app root; windowless
        // ancestors below system boundaries fold in ("Steam (2)" absorbs
        // steamwebhelper's window; Terminal absorbs its shell children).
        // The ancestor walk stops at windowed processes and at system
        // processes (svchost/services/...), matching Task Manager.
        refine_categories_and_group_apps(&mut processes, window_owners.complete);
        if self.tick_no == 1 {
            // The same as `warm_program_versions`, for the manifests of the Store apps.
            let apps: HashSet<&super::package::ProcessPackage> = packages.values().collect();
            let apps: Vec<_> = apps.into_iter().collect();
            in_parallel(&apps, |app| {
                super::package::app_visuals(app);
            });
        }
        name_package_entries(&mut processes, &packages, super::package::app_visuals);

        // ---- per-process network (ETW) --------------------------------------------
        // Runs after the process list is final so pruning sees exactly the
        // live PIDs, and after categories so synthetic rows can be skipped.
        self.apply_process_network(&mut processes, started);
        // The per-disk totals the Disk active time column is a share OF. Built
        // from the same perf records `collect_disks` turns into `snap.disks`
        // (one per physical disk), so no row can exceed its disk's active
        // time, nor the header — the busiest disk.
        let disk_active = physical_disk_active(disk_perf);
        self.apply_process_disk(&mut processes, &disk_active);

        // ---- CPU attribution pseudo-rows ------------------------------------------
        // The per-core accumulators see ALL busy time; live processes cannot
        // be charged with interrupt/DPC servicing or with work of processes
        // that terminated during the window (compiler churn). Surface both
        // as synthetic rows so sorted-by-CPU pages never show load that no
        // row owns. Appended AFTER grouping so the classifier never touches
        // them; they carry fixed categories.
        let (interrupt_row, terminated_row) =
            self.update_pseudo_rows(load.as_deref(), interrupt_pct);
        append_pseudo_rows(
            &mut processes,
            interrupt_row.as_ref(),
            terminated_row.as_ref(),
        );

        // ---- GPU ---------------------------------------------------------------
        let gpus = self.collect_gpus(gpu_engine_records, gpu_adapter_mem_records, gpu_mem_records);
        apply_process_gpu(&mut processes, &gpus, gpu_engine_records, gpu_mem_records);

        // ---- disks -----------------------------------------------------------------
        let (disks, volumes) = self.collect_disks(disk_perf);

        // ---- networks -----------------------------------------------------------------
        let nets = self.collect_networks(interval_s);

        // ---- assemble --------------------------------------------------------------------
        let (handles_global, threads_global) = perfcounters::global_handle_thread_count();
        let snap = Snapshot {
            timestamp_ms: now_ms(),
            sample_duration_ms: started.elapsed().as_millis() as u64,
            cpu: CpuInfo {
                brand: cpu_brand,
                vendor: cpu_vendor,
                architecture: std::env::consts::ARCH.to_string(),
                utilization_pct_available: cpu_available,
                utilization_pct: utilization.clamp(0.0, 100.0),
                per_core_pct,
                per_core_kernel_pct: load
                    .as_ref()
                    .map_or_else(Vec::new, |l| l.per_core_kernel_pct.clone()),
                kernel_pct: load.as_ref().map_or(0.0, |l| l.global_kernel_pct),
                freq_mhz: freq,
                freq_base_mhz: self.cpu_static.as_ref().map_or(0.0, |c| c.base_mhz),
                logical_count: logical,
                physical_cores: self.cpu_static.as_ref().map_or(0, |c| c.physical_cores),
                sockets: self.cpu_static.as_ref().map_or(0, |c| c.sockets),
                l1_kb: self.cpu_static.as_ref().map_or(0, |c| c.l1_kb_total),
                l2_kb: self.cpu_static.as_ref().map_or(0, |c| c.l2_kb_total),
                l3_kb: self.cpu_static.as_ref().map_or(0, |c| c.l3_kb_total),
                virtualization: self
                    .cpu_static
                    .as_ref()
                    .map_or_else(String::new, |c| c.virtualization.clone()),
            },
            memory: MemoryInfo {
                total_bytes: mem_total,
                used_bytes: mem_used,
                available_bytes: mem_avail,
                cached_bytes: win_mem.cached,
                // 0 when the kernel refuses the page-list query; the
                // composition bar is then simply not drawn.
                modified_bytes: page_lists.map_or(0, |lists| lists.modified_bytes),
                standby_bytes: page_lists.map_or(0, |lists| lists.standby_bytes),
                free_bytes: page_lists.map_or(0, |lists| lists.free_bytes),
                commit_total_bytes: win_mem.commit_limit,
                commit_used_bytes: win_mem.commit_total,
                paged_pool_bytes: win_mem.paged_pool,
                non_paged_pool_bytes: win_mem.non_paged_pool,
                swap_total_bytes: 0,
                swap_used_bytes: 0,
                installed_bytes: self.ram_static.as_ref().map_or(0, |r| r.installed_bytes),
                hw_reserved_bytes: self
                    .ram_static
                    .as_ref()
                    .map_or(0, |r| r.installed_bytes)
                    .saturating_sub(mem_total),
                speed_mts: self.ram_static.as_ref().map_or(0, |r| r.speed_mts),
                speed_max_mts: self.ram_static.as_ref().map_or(0, |r| r.speed_max_mts),
                slots_used: self.ram_static.as_ref().map_or(0, |r| r.slots_used),
                slots_total: self.ram_static.as_ref().map_or(0, |r| r.slots_total),
                form_factor: self
                    .ram_static
                    .as_ref()
                    .map_or_else(String::new, |r| r.form_factor.clone()),
                manufacturer: self
                    .ram_static
                    .as_ref()
                    .map_or_else(String::new, |r| r.manufacturer.clone()),
                part_number: self
                    .ram_static
                    .as_ref()
                    .map_or_else(String::new, |r| r.part_number.clone()),
            },
            disks,
            volumes,
            networks: nets,
            gpus,
            processes,
            system: SystemMisc {
                hostname: self.static_hostname.clone(),
                os_name: self.static_os_name.clone(),
                os_version: self.static_os_version.clone(),
                kernel_version: self.static_kernel_version.clone(),
                uptime_s: System::uptime().ok(),
                boot_epoch_s: System::boot_time()
                    .ok()
                    .and_then(|boot| i64::try_from(boot).ok()),
                process_count: n_procs,
                thread_count: threads_global,
                handle_count: handles_global,
            },
        };
        self.first_tick_done = true;
        Ok(snap)
    }

    /// Refresh the hold-decay slots of the CPU pseudo-rows and return the
    /// rows to display this tick.
    ///
    /// The interrupt share (DPC + ISR) comes from the load sample's own
    /// per-core records when they carry it, so it is split against the
    /// residual of the SAME window; `pdh_interrupts` is only the fallback.
    /// A measured interrupt value is authoritative (low → row hides
    /// immediately); only an UNKNOWN measurement (`None`, e.g. counter
    /// warming up or unavailable) keeps the held value decaying. The
    /// terminated-processes share is the unattributed CPU residual minus
    /// the measured interrupt share, so the same busy time is never shown
    /// twice; when interrupts are unknown the residual is shown whole
    /// rather than being silently dropped. A terminated row held through
    /// quiet ticks shows the CURRENT share, not the one that armed the hold:
    /// a stale 35 % under a 2 % CPU total made the rows outgrow the header.
    fn update_pseudo_rows(
        &mut self,
        load: Option<&LoadSample>,
        pdh_interrupts: Option<f32>,
    ) -> (Option<HeldPseudoRow>, Option<HeldPseudoRow>) {
        let interrupt_meas = load.and_then(|l| l.interrupt_pct).or(pdh_interrupts);
        match interrupt_meas {
            Some(v) if v >= PSEUDO_ROW_MIN_PCT => {
                self.pseudo.interrupts = Some(HeldPseudoRow {
                    pct: v,
                    detail: String::new(),
                    count: 0,
                    ticks_left: PSEUDO_ROW_HOLD_TICKS,
                });
            }
            Some(_) => self.pseudo.interrupts = None,
            None => decay_pseudo(&mut self.pseudo.interrupts),
        }

        match load {
            Some(l) => {
                let terminated = (l.unattributed_pct - interrupt_meas.unwrap_or(0.0)).max(0.0);
                let current = HeldPseudoRow {
                    pct: terminated,
                    detail: l
                        .exited_images
                        .iter()
                        .map(|e| format!("{} ×{}", e.name, e.count))
                        .collect::<Vec<_>>()
                        .join(", "),
                    count: l.exited_count,
                    ticks_left: PSEUDO_ROW_HOLD_TICKS,
                };
                if terminated >= PSEUDO_ROW_MIN_PCT {
                    self.pseudo.terminated = Some(current);
                } else {
                    decay_pseudo(&mut self.pseudo.terminated);
                    // Still held: keep the row, but with what was measured.
                    if let Some(held) = &mut self.pseudo.terminated {
                        held.pct = current.pct;
                        held.detail = current.detail;
                        held.count = current.count;
                    }
                }
            }
            None => decay_pseudo(&mut self.pseudo.terminated),
        }

        (
            self.pseudo.interrupts.clone(),
            self.pseudo.terminated.clone(),
        )
    }
}

/// Probe both sources once, returning the chosen one plus the sample it
/// already produced (so the probe does not cost an extra round trip).
fn probe_net_source() -> (NetSource, Option<HashMap<u32, net_etw::PidBytes>>) {
    match core_service::brokered_process_network() {
        // A broker answer keeps the broker even when it is unknown. Its value
        // is decided by the caller, not here: a session that was just started
        // or replaced has delivered nothing yet, and reading that as "no
        // service" would start a second machine-wide session on our own token
        // (when elevated) and stop asking the service — which keeps running its
        // own — for as long as the column is up. `probe_disk_source` reads its
        // answer the same way.
        core_service::BrokeredNetwork::Sample(sample) => (
            NetSource::Broker { misses: 0 },
            sample.active.then(|| sample_to_map(&sample)),
        ),
        // An explicit refusal is a policy decision; do not route around it.
        core_service::BrokeredNetwork::Rejected(detail) => {
            tracing::warn!(%detail, "broker refused network counters");
            (
                NetSource::Unavailable {
                    since: Instant::now(),
                },
                None,
            )
        }
        // No service (or one too old to know the request), and no trace of its
        // own: fall back to our token, which only works when elevated.
        core_service::BrokeredNetwork::Unavailable => {
            match net_etw::NetworkUsage::start(net_etw::TraceRole::App) {
                Some(usage) => (NetSource::Local(usage), None),
                None => (
                    NetSource::Unavailable {
                        since: Instant::now(),
                    },
                    None,
                ),
            }
        }
    }
}

/// Probe both disk sources once, returning the chosen one plus the sample it
/// already produced.
///
/// The disk answer DRAINS its window, so throwing the probe's sample away does
/// not merely waste a round trip the way it would for network: it leaves the
/// NEXT drain covering only the microseconds since this one, which
/// `apply_process_disk` then has to reject as too short. Keeping it means a
/// probe tick reports real values whenever the trace was already running.
fn probe_disk_source() -> (DiskSource, Option<core_service::ProcessDiskSample>) {
    match core_service::brokered_process_disk() {
        core_service::BrokeredDisk::Sample(sample) => {
            (DiskSource::Broker { misses: 0 }, Some(sample))
        }
        // An explicit refusal is a policy decision; do not route around it.
        core_service::BrokeredDisk::Rejected(detail) => {
            tracing::warn!(%detail, "broker refused disk counters");
            (
                DiskSource::Unavailable {
                    since: Instant::now(),
                },
                None,
            )
        }
        // No service (or one too old to know the request): fall back to our
        // own token, which only works when elevated.
        core_service::BrokeredDisk::Unavailable => {
            match disk_etw::DiskUsage::start(super::etw::TraceRole::App) {
                Some(usage) => (DiskSource::Local(usage), None),
                None => (
                    DiskSource::Unavailable {
                        since: Instant::now(),
                    },
                    None,
                ),
            }
        }
    }
}

fn disk_sample_to_window(sample: core_service::ProcessDiskSample) -> disk_etw::DiskWindow {
    let attributed: u64 = sample
        .entries
        .iter()
        .fold(0u64, |acc, entry| acc.saturating_add(entry.service_time));
    disk_etw::DiskWindow {
        // The service reports the FULL denominator, including the requests it
        // could not charge to a live process and any entries its response cap
        // truncated. Reconstructing it from the entries alone would inflate
        // every share on a busy machine.
        unattributed_service_time: sample.total_service_time.saturating_sub(attributed),
        disk_totals: sample
            .disk_totals
            .iter()
            .map(|time| disk_etw::DiskTime {
                disk: time.disk,
                service_time: time.service_time,
            })
            .collect(),
        procs: sample
            .entries
            .into_iter()
            .map(|entry| {
                (
                    entry.pid,
                    disk_etw::PidDisk {
                        service_time: entry.service_time,
                        per_disk: entry
                            .disks
                            .iter()
                            .map(|time| disk_etw::DiskTime {
                                disk: time.disk,
                                service_time: time.service_time,
                            })
                            .collect(),
                        read_bytes: entry.read_bytes,
                        write_bytes: entry.write_bytes,
                        ops: entry.ops,
                    },
                )
            })
            .collect(),
        since_ms: sample.window_ms,
        events_seen: sample.events_seen,
        events_decoded: sample.events_decoded,
    }
}

fn sample_to_map(sample: &core_service::ProcessNetworkSample) -> HashMap<u32, net_etw::PidBytes> {
    sample
        .entries
        .iter()
        .map(|entry| {
            (
                entry.pid,
                net_etw::PidBytes {
                    received: entry.received,
                    sent: entry.sent,
                },
            )
        })
        .collect()
}

fn normalize_windows_path(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn microsoft_company(company: Option<&str>) -> bool {
    company.is_some_and(|company| {
        let company = company.trim();
        company.eq_ignore_ascii_case("Microsoft Corporation")
            || company.eq_ignore_ascii_case("Microsoft Windows")
    })
}

/// Kernel pseudo-processes ("Registry", "Memory Compression", "Secure
/// System") and Hyper-V's minimal utility-VM memory processes ("vmmem",
/// "vmmemWSL") have no image file and no user token; every handle-based API
/// refuses them. `NtQuerySystemInformation(SystemProcessIdInformation)` —
/// the kernel's own answer, see [`crate::win::image_path`] — names them as a
/// BARE name: no NT device prefix, no directory, no extension. Every real
/// image resolves to a full device path instead (even one named `Registry`),
/// so this is positive kernel evidence, not a spoofable name match.
fn kernel_pseudo_role(exe_path: Option<&std::path::Path>) -> Option<&str> {
    let text = exe_path?.to_str()?;
    if text.contains(['\\', '/']) || text.contains('.') {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "registry" | "memcompression" | "secure system" | "[system process]" | "vmmem" | "vmmemwsl"
    )
    .then_some(text)
}

/// Publisher evidence for a process named like one of the kernel's
/// pseudo-processes.
///
/// Such a row has no image file, so no publisher exists to verify and `None`
/// ("unknown") is the only honest answer — which is exactly what `classify`'s
/// kernel-name rule needs to keep it a System process, since a bare
/// pseudo-name is not a path under `%SystemRoot%` and asking the ownership test
/// about it answers "a file that is not ours". `Some(false)` is reserved for a
/// real image that merely borrowed the name: that is the spoof the name rule
/// must not reward.
fn kernel_pseudo_ownership(exe_path: Option<&std::path::Path>) -> Option<bool> {
    if exe_path.is_none() || kernel_pseudo_role(exe_path).is_some() {
        None
    } else {
        Some(false)
    }
}

/// Show LocalSystem as "SYSTEM" where Windows names it by the machine account
/// (`HOST$`), as it does for some logon sessions.
///
/// A trailing `$` alone proves nothing: group managed service accounts end in
/// one, and an ordinary account can be given such a name to look like the
/// system. The SID decides; without one, only this computer's own name does.
fn canonicalize_machine_account(p: &mut ProcessEntry, computer: &str) {
    let Some(name) = p.user.as_deref().and_then(|user| user.strip_suffix('$')) else {
        return;
    };
    let is_system = match p.user_sid.as_deref() {
        Some(sid) => sid == "S-1-5-18",
        None => {
            let account = name.rsplit('\\').next().unwrap_or(name);
            !computer.is_empty() && account.eq_ignore_ascii_case(computer)
        }
    };
    if is_system {
        p.user = Some("SYSTEM".to_string());
        p.user_sid = Some("S-1-5-18".to_string());
    }
}

/// Infer elevation/UAC state from a KNOWN privileged account when the token
/// itself cannot be queried. SYSTEM, the three service accounts, `NT SERVICE\`
/// hosts and the DWM/UMFD session accounts all run full tokens without UAC
/// virtualization, which is exactly what the Elevated column reports for
/// them. Unknown accounts stay unknown.
fn infer_elevation_from_account(p: &mut ProcessEntry) {
    if p.elevated.is_some() {
        return;
    }
    let Some(user) = p.user.as_deref() else {
        return;
    };
    let upper = user.to_ascii_uppercase();
    let is_service_account = user.eq_ignore_ascii_case("SYSTEM")
        || user.eq_ignore_ascii_case("LOCAL SERVICE")
        || user.eq_ignore_ascii_case("NETWORK SERVICE")
        || upper.starts_with("NT SERVICE\\")
        || upper.starts_with("DWM-")
        || upper.starts_with("UMFD-");
    if is_service_account {
        p.elevated = Some(true);
        if p.uac_virtualization.is_none() {
            p.uac_virtualization = Some(tm_core::model::UacVirtualization::NotAllowed);
        }
    }
}

/// Tests whether a process has terminated.
///
/// Under Windows NT, a process object transitions to the signaled state
/// (`WAIT_OBJECT_0`) the instant all its threads terminate or the process exits.
/// Checking `WaitForSingleObject` with `PROCESS_SYNCHRONIZE` rights or verifying
/// `GetExitCodeProcess != STILL_ACTIVE` (259) provides an infallible kernel
/// determination of whether the process has exited.
fn is_process_terminated(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    };

    if pid <= 4 {
        return false;
    }

    // SAFETY: every call below operates on a HANDLE returned by a successful
    // `OpenProcess` (the `Ok` arms), takes no raw pointers from callers, and
    // each opened handle is closed on ALL paths before returning — including
    // the fallback chain, which opens at most one handle per branch. `pid` is
    // a plain `u32` from the kernel process table. `WaitForSingleObject` uses
    // a zero timeout, so nothing here can block the sampler tick.
    unsafe {
        // Try opening with PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
        if let Ok(handle) = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        ) {
            let signaled = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
            let mut exit_code = 0u32;
            let has_exit_code =
                GetExitCodeProcess(handle, &mut exit_code).is_ok() && exit_code != 259; // STILL_ACTIVE
            let _ = CloseHandle(handle);
            return signaled || has_exit_code;
        }

        // Fallback: try just PROCESS_QUERY_LIMITED_INFORMATION
        if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut exit_code = 0u32;
            let exited = GetExitCodeProcess(handle, &mut exit_code).is_ok() && exit_code != 259; // STILL_ACTIVE
            let _ = CloseHandle(handle);
            return exited;
        }

        // Fallback: try just PROCESS_SYNCHRONIZE
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let signaled = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
            let _ = CloseHandle(handle);
            return signaled;
        }

        // ERROR_INVALID_PARAMETER: PID does not exist in kernel process table.
        let err = windows::Win32::Foundation::GetLastError();
        err.0 == 87
    }
}

/// Evidence that an image is Microsoft-published from a Windows-owned path.
///
/// This is the spoof guard for core image names, NOT a classification rule:
/// native Task Manager keeps Microsoft background machinery (WMI Provider
/// Host, SmartScreen, shell brokers, windowless user tools) in Background
/// processes. `None` = the location could not be resolved, so a known core
/// name is trusted; `Some(false)` = the image is provably not Windows-owned
/// (vendor publisher, or a user-writable location).
fn is_windows_owned_image(p: &ProcessEntry) -> Option<bool> {
    let system_root = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    windows_owned_evidence(p.company.as_deref(), p.exe_path.as_deref(), &system_root)
}

fn windows_owned_evidence(
    company: Option<&str>,
    exe_path: Option<&std::path::Path>,
    system_root: &std::path::Path,
) -> Option<bool> {
    let path = normalize_windows_path(exe_path?);
    let root = normalize_windows_path(system_root);
    let in_windows_location = path == root
        || path.starts_with(&(root + "\\"))
        // Defender's engine is intentionally outside %SystemRoot% on current
        // Windows builds, but it is still first-party Windows infrastructure.
        || path.contains(r"\programdata\microsoft\windows defender\")
        || path.contains(r"\program files\windows defender\")
        || path.contains(r"\program files (x86)\windows defender\");
    if !in_windows_location {
        return Some(false);
    }
    // Location is right; the publisher decides. Missing version metadata
    // leaves the answer unknown instead of rejecting a protected process.
    company.map(|company| microsoft_company(Some(company)))
}

fn decay_pseudo(slot: &mut Option<HeldPseudoRow>) {
    if let Some(h) = slot {
        h.ticks_left -= 1;
        if h.ticks_left == 0 {
            *slot = None;
        }
    }
}

/// Append the CPU pseudo-rows as synthetic process entries. "System
/// interrupts" lives in the Windows-processes group (TM parity), the
/// terminated processes in Background — both sort and heat-map like any
/// other row, so high unattributable CPU is never invisible.
fn append_pseudo_rows(
    processes: &mut Vec<ProcessEntry>,
    interrupts: Option<&HeldPseudoRow>,
    terminated: Option<&HeldPseudoRow>,
) {
    if let Some(h) = interrupts {
        let mut e = ProcessEntry::new(PSEUDO_PID_INTERRUPTS, "System Interrupts");
        e.display = i18n::tr(K::SystemInterrupts).to_string();
        e.category = ProcCategory::System;
        e.cpu_pct = Some(h.pct.clamp(0.0, 100.0));
        e.synthetic = true;
        e.description = Some(h.detail.clone());
        processes.push(e);
    }
    if let Some(h) = terminated {
        let mut e = ProcessEntry::new(PSEUDO_PID_TERMINATED, "Terminated Processes");
        // A residual can exist without observed exits (born-and-dead-inside-
        // one-window churn is never sampled alive, plus accounting tail) —
        // showing "(0)" would read as a bug, so the count is only shown
        // when there is one.
        e.display = if h.count > 0 {
            i18n::trf(K::TerminatedProcesses, &[&h.count.to_string()])
        } else {
            i18n::tr(K::TerminatedProcessesPlain).to_string()
        };
        e.category = ProcCategory::Background;
        e.cpu_pct = Some(h.pct.clamp(0.0, 100.0));
        e.synthetic = true;
        e.description = Some(h.detail.clone());
        processes.push(e);
    }
}

/// Walk ancestors for each process (bounded hops, zero extra allocations —
/// names are borrowed from the vec itself), then run the classifier with the
/// real ancestor chain and fold app subtrees together.
/// Fill an unknown owner from the SCM catalog when the process is a
/// windowless, same-image child of a catalogued service process.
///
/// Protected per-session helpers (NVIDIA's `NVDisplay.Container.exe`) refuse
/// `OpenProcess` entirely, and even `WTSEnumerateProcessesEx` returns a null
/// SID for them, so the service's configured account is the only
/// authoritative source. The rule is deliberately narrow: same image, no
/// window, parent known from the service catalog. A service that spawns a
/// differently-accounted copy of its own image is not a real pattern, while
/// the common same-image cases (per-session replicas, self-elevated helpers)
/// keep the same account.
fn inherit_same_image_service_accounts(
    processes: &mut [ProcessEntry],
    catalog: &process_ops::ServiceCatalog,
) {
    if catalog.accounts_by_pid.is_empty() {
        return;
    }
    let parents: HashMap<u32, &ProcessEntry> = processes
        .iter()
        .filter(|p| catalog.accounts_by_pid.contains_key(&p.pid) && p.user.is_some())
        .map(|p| (p.pid, p))
        .collect();
    if parents.is_empty() {
        return;
    }
    let inherited: Vec<(usize, String, Option<String>)> = processes
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| {
            if p.user.is_some() || p.has_window || p.synthetic {
                return None;
            }
            let parent = p.ppid.and_then(|ppid| parents.get(&ppid).copied())?;
            if !tm_core::model::is_plausible_parent(parent, p)
                || !parent.name.eq_ignore_ascii_case(&p.name)
            {
                return None;
            }
            let user = parent.user.clone()?;
            Some((idx, user, parent.user_sid.clone()))
        })
        .collect();
    for (idx, user, user_sid) in inherited {
        processes[idx].user = Some(user);
        if processes[idx].user_sid.is_none() {
            processes[idx].user_sid = user_sid;
        }
    }
}

/// Name each package's entry process after the application it runs.
///
/// A packaged process passes its identity to every child it starts, so
/// SearchHost's WebView2 renderers all carry the Search package. Only the
/// topmost process of a package in the tree — one whose parent does not share
/// it — takes the application's name; its helpers keep their own, as in
/// native Task Manager. `resolve` returns `None` when the name is unknown,
/// which leaves the row's own description in place.
fn name_package_entries(
    processes: &mut [ProcessEntry],
    packages: &HashMap<u32, super::package::ProcessPackage>,
    resolve: impl Fn(&super::package::ProcessPackage) -> super::package::AppVisuals,
) {
    if packages.is_empty() {
        return;
    }
    let by_pid: HashMap<u32, &ProcessEntry> = processes.iter().map(|p| (p.pid, p)).collect();
    let mut entries: HashMap<u32, super::package::AppVisuals> = processes
        .iter()
        .filter_map(|p| {
            let package = packages.get(&p.pid)?;
            let inherited = p
                .ppid
                .filter(|ppid| *ppid != p.pid)
                .and_then(|ppid| by_pid.get(&ppid))
                .is_some_and(|parent| {
                    is_plausible_parent(parent, p)
                        && parent.package_full_name.as_deref() == Some(package.full_name.as_str())
                });
            if inherited {
                return None;
            }
            Some((p.pid, resolve(package)))
        })
        .collect();
    for p in processes.iter_mut() {
        let visuals = entries.remove(&p.pid).unwrap_or_default();
        // The logo belongs to the row that is named after the app; a package
        // whose name is unknown keeps its image's name and icon together.
        p.package_logo = visuals.name.is_some().then_some(visuals.logo).flatten();
        p.package_app_name = visuals.name;
    }
}

fn refine_categories_and_group_apps(processes: &mut [ProcessEntry], window_scan_complete: bool) {
    // pid -> index for O(1) parent lookups.
    let idx_by_pid: HashMap<u32, usize> = processes
        .iter()
        .enumerate()
        .map(|(i, p)| (p.pid, i))
        .collect();

    // --- refined classification ---------------------------------------------
    // Native Task Manager semantics: a visible window makes an App, a
    // critical process or a core OS image is System, everything else is
    // Background. "Microsoft-signed under %SystemRoot%" is deliberately NOT
    // an entry ticket — it mislabelled WMI Provider Host, SmartScreen, the
    // font driver and the per-session shell brokers as Windows processes.
    // The ownership test only rejects a spoofed core image name.
    for p in processes.iter_mut() {
        // `Registry` and the other bare pseudo-process names have no image
        // path at all: the kernel names them itself. Their ownership evidence
        // is therefore UNKNOWN, which is what keeps `classify`'s name rule
        // reading them as System; a kernel-like name backed by a real file is
        // rejected instead, even when version metadata cannot establish a
        // publisher.
        let windows_owned = if classify::is_kernel_pseudo_name(&p.name) {
            kernel_pseudo_ownership(p.exe_path.as_deref())
        } else {
            is_windows_owned_image(p)
        };
        let name = p.name.clone();
        let has_window = if p.has_window {
            Some(true)
        } else if window_scan_complete {
            Some(false)
        } else {
            None
        };
        p.category = classify::classify(classify::ClassifyInput {
            platform: classify::ProcessPlatform::Windows,
            pid: p.pid,
            name: &name,
            has_window,
            critical: p.critical,
            windows_owned,
            desktop_role: None,
        });
    }

    // --- app-root grouping -----------------------------------------------
    let children: HashMap<usize, Vec<usize>> = {
        let mut m: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, p) in processes.iter().enumerate() {
            if let Some(ppid) = p.ppid
                && ppid != p.pid
                && let Some(&pi) = idx_by_pid.get(&ppid)
                && is_plausible_parent(&processes[pi], p)
            {
                m.entry(pi).or_default().push(i);
            }
        }
        m
    };
    // App roots: windowed processes walked up to the topmost
    // non-windowed, non-system ancestor. Core OS images are never app roots
    // even when they own a window (classic conhost).
    //
    // PPID graphs on Windows can be cyclic due to PID reuse or parent spoofing;
    // `seen_in_walk` prevents cycles from spinning indefinitely.
    let mut roots: Vec<usize> = Vec::new();
    let mut seen_in_walk: HashSet<usize> = HashSet::new();
    for (i, p) in processes.iter().enumerate() {
        if !p.has_window || classify::is_core_os_image(&p.name) {
            continue;
        }
        let mut cur = i;
        seen_in_walk.clear();
        seen_in_walk.insert(cur);
        loop {
            let next = processes[cur]
                .ppid
                .and_then(|pp| idx_by_pid.get(&pp).copied());
            match next {
                Some(pi)
                    if pi != cur
                        && !seen_in_walk.contains(&pi)
                        && is_plausible_parent(&processes[pi], &processes[cur])
                        && !processes[pi].has_window
                        && !classify::is_core_os_image(&processes[pi].name) =>
                {
                    seen_in_walk.insert(pi);
                    cur = pi;
                }
                _ => break,
            }
        }
        if !roots.contains(&cur) {
            roots.push(cur);
        }
    }
    // Propagate App from roots down through descendants. Windowed
    // children are roots themselves and are not descended into.
    let root_set: HashSet<usize> = roots.iter().copied().collect();
    for &r in &root_set {
        processes[r].app_root = true;
    }
    let mut stack: Vec<usize> = roots;
    let mut seen: Vec<usize> = stack.clone();
    while let Some(i) = stack.pop() {
        // A system image keeps its category and is not descended into: its
        // subtree is OS infrastructure, not part of the app that happens to
        // sit above it.
        if processes[i].category == ProcCategory::System {
            continue;
        }
        processes[i].category = ProcCategory::App;
        if let Some(kids) = children.get(&i) {
            for &k in kids {
                if !root_set.contains(&k)
                    && !seen.contains(&k)
                    && processes[k].category != ProcCategory::System
                {
                    seen.push(k);
                    stack.push(k);
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn canonical_account_name(sid_str: &str, raw_name: &str) -> String {
    if let Some(canonical) = process_ops::well_known_sid_name(sid_str) {
        canonical.to_string()
    } else {
        process_ops::account_name_of_sid_string(sid_str).unwrap_or_else(|| raw_name.to_string())
    }
}

fn disk_id_for_mount(mount: &str) -> String {
    mount.trim_end_matches(['\\', '/']).to_uppercase()
}

fn classify_adapter(internal: &str) -> String {
    let lower = internal.to_ascii_lowercase();
    if lower.contains("loopback") || lower == "lo" {
        "Loopback".into()
    } else if lower.contains("wi-fi")
        || lower.contains("wifi")
        || lower.contains("wlan")
        || lower.contains("802.11")
    {
        "Wi-Fi".into()
    } else {
        "Ethernet".into()
    }
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

fn now_ms() -> u64 {
    tm_core::monotonic_epoch_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::cpu_load::ExitedImage;

    /// Regression pin for the Windows location-permission spam: the SSID/
    /// signal query (`WlanQueryInterface(current_connection)`) is gated by
    /// Windows behind precise-location consent — an unconsented call pops
    /// the one-time location permission prompt and every call registers in
    /// the "location in use" tray activity. It used to run on every 5 s
    /// metadata refresh regardless of settings or what was on screen. The
    /// contract now: WITHOUT the opt-in demand the gated query is never due,
    /// whatever the clock says; with it, it is throttled to one collection
    /// per [`WIFI_META_TTL`] (due immediately the first time, so the consent
    /// prompt appears at the user's opt-in action, not a minute later).
    #[test]
    fn the_location_gated_wifi_query_never_runs_without_the_opt_in() {
        let now = Instant::now();
        let long_ago = Some(now - WIFI_META_TTL * 10);
        let opted_in = TelemetryDemand::core().union(TelemetryDemand::WIFI_DETAILS);
        for (name, demand) in [
            ("core", TelemetryDemand::core()),
            ("hidden (tray)", TelemetryDemand::hidden()),
            ("all (selfcheck)", TelemetryDemand::all()),
        ] {
            assert!(
                !wifi_collection_due(demand, long_ago, now),
                "{name} demand must never reach the location-gated query"
            );
            assert!(
                !wifi_collection_due(demand, None, now),
                "{name} demand must never reach the location-gated query"
            );
        }
        // Opted in: due at once (the first collection is the user action
        // aligned to the consent prompt), then throttled.
        assert!(wifi_collection_due(opted_in, None, now));
        assert!(
            !wifi_collection_due(opted_in, Some(now - WIFI_META_TTL / 2), now),
            "consented collection must stay throttled to one per WIFI_META_TTL"
        );
        assert!(wifi_collection_due(
            opted_in,
            Some(now - WIFI_META_TTL),
            now
        ));
    }

    #[test]
    fn session_zero_alone_does_not_assert_system_account() {
        assert_eq!(
            fallback_user_for_known_role("thirdparty", Some(0), RoleEvidence::VerifiedWindowsImage),
            None
        );
        assert_eq!(
            fallback_user_for_known_role("services", Some(0), RoleEvidence::None),
            None
        );
        assert_eq!(
            fallback_user_for_known_role("services", Some(0), RoleEvidence::VerifiedWindowsImage)
                .as_deref(),
            Some("SYSTEM")
        );
    }

    /// A spoofed image name must never earn a system role: only the kernel's
    /// own bare pseudo-name (or a verified Windows image) is evidence.
    #[test]
    fn a_system_role_needs_identity_evidence() {
        for stem in ["registry", "memory compression", "csrss", "lsass"] {
            assert_eq!(
                fallback_user_for_known_role(stem, Some(0), RoleEvidence::None),
                None,
                "{stem} without evidence"
            );
        }
        // The kernel named these itself; they have no image and no token.
        for stem in ["registry", "memory compression", "secure system"] {
            assert_eq!(
                fallback_user_for_known_role(stem, Some(0), RoleEvidence::KernelPseudoProcess)
                    .as_deref(),
                Some("SYSTEM"),
                "{stem} as a kernel pseudo-process"
            );
        }
        // A verified Windows image with a core name is the other accepted
        // form of evidence (csrss.exe and friends).
        assert_eq!(
            fallback_user_for_known_role("csrss", Some(0), RoleEvidence::VerifiedWindowsImage)
                .as_deref(),
            Some("SYSTEM")
        );
    }

    /// The pseudo-process evidence is a kernel-answered BARE name; anything
    /// with a directory or an extension is a real image file, whatever it is
    /// called.
    #[test]
    fn kernel_pseudo_evidence_rejects_real_image_paths() {
        use std::path::Path;
        assert!(kernel_pseudo_role(Some(Path::new("Registry"))).is_some());
        assert!(kernel_pseudo_role(Some(Path::new("MemCompression"))).is_some());
        assert!(kernel_pseudo_role(Some(Path::new("Secure System"))).is_some());
        assert!(kernel_pseudo_role(Some(Path::new("vmmemWSL"))).is_some());
        assert!(kernel_pseudo_role(Some(Path::new(r"C:\Tools\vmmemWSL.exe"))).is_none());
        assert!(kernel_pseudo_role(None).is_none());
        assert!(kernel_pseudo_role(Some(Path::new(r"\Device\HarddiskVolume3\Registry"))).is_none());
        assert!(kernel_pseudo_role(Some(Path::new(r"C:\Users\dev\Registry"))).is_none());
        assert!(kernel_pseudo_role(Some(Path::new(r"C:\Tools\Registry.exe"))).is_none());
        assert!(kernel_pseudo_role(Some(Path::new("svchost.exe"))).is_none());
    }

    /// The kernel's own pseudo-processes keep their System group.
    ///
    /// Regression: `Registry`, `Memory Compression` and `Secure System` were
    /// classified with `Some(false)` ownership evidence because their bare
    /// kernel names are not paths under `%SystemRoot%`. `classify`'s name rule
    /// needs UNKNOWN ownership for a kernel pseudo-name, so all three silently
    /// fell out of the Windows-processes group into Background.
    #[test]
    fn kernel_pseudo_processes_stay_system() {
        use std::path::Path;
        // The bare kernel name is the whole identity evidence: there is no
        // image file, so nothing can be verified and nothing is rejected.
        assert_eq!(kernel_pseudo_ownership(None), None);
        assert_eq!(kernel_pseudo_ownership(Some(Path::new("Registry"))), None);
        assert_eq!(
            kernel_pseudo_ownership(Some(Path::new("MemCompression"))),
            None
        );
        assert_eq!(
            kernel_pseudo_ownership(Some(Path::new("Secure System"))),
            None
        );
        // A real image that borrowed the name is rejected whether or not the
        // metadata called it Microsoft's.
        assert_eq!(
            kernel_pseudo_ownership(Some(Path::new(r"C:\Users\dev\Registry"))),
            Some(false)
        );
        assert_eq!(
            kernel_pseudo_ownership(Some(Path::new(
                r"\Device\HarddiskVolume3\Users\dev\Registry"
            ))),
            Some(false)
        );

        // End to end through the classifier the page uses, with the evidence
        // the sampler now supplies.
        for (pid, name, exe) in [
            (96u32, "Registry", "Registry"),
            (120, "Memory Compression", "MemCompression"),
            (140, "Secure System", "Secure System"),
        ] {
            let mut process = ProcessEntry::new(pid, name);
            process.exe_path = Some(exe.into());
            let mut processes = vec![process];
            refine_categories_and_group_apps(&mut processes, true);
            assert_eq!(
                processes[0].category,
                ProcCategory::System,
                "{name} is a kernel pseudo-process"
            );
        }
    }

    /// Elevation falls out of a known privileged account when the token
    /// cannot be queried — including for rows that inherited the account from
    /// a same-image service parent AFTER the per-row inference ran.
    #[test]
    fn a_known_privileged_account_implies_elevation() {
        let mut system = ProcessEntry::new(1, "child.exe");
        system.user = Some("SYSTEM".into());
        infer_elevation_from_account(&mut system);
        assert_eq!(system.elevated, Some(true));
        assert_eq!(
            system.uac_virtualization,
            Some(tm_core::model::UacVirtualization::NotAllowed)
        );

        let mut user = ProcessEntry::new(2, "app.exe");
        user.user = Some("alice".into());
        infer_elevation_from_account(&mut user);
        assert_eq!(user.elevated, None, "a plain account proves nothing");
        assert_eq!(user.uac_virtualization, None);

        // A token-sourced answer is authoritative and never overwritten.
        let mut known = ProcessEntry::new(3, "app.exe");
        known.user = Some("SYSTEM".into());
        known.elevated = Some(false);
        infer_elevation_from_account(&mut known);
        assert_eq!(known.elevated, Some(false));
    }

    fn sample(unattributed_pct: f32, exited: u32) -> LoadSample {
        LoadSample {
            global_pct: 0.0,
            per_core_pct: Vec::new(),
            per_core_kernel_pct: Vec::new(),
            global_kernel_pct: 0.0,
            procs: HashMap::new(),
            unattributed_pct,
            interrupt_pct: None,
            exited_count: exited,
            exited_images: if exited > 0 {
                vec![ExitedImage {
                    name: "rustc.exe".into(),
                    count: exited,
                }]
            } else {
                Vec::new()
            },
        }
    }

    #[test]
    fn classification_matches_native_windows_groups() {
        let mut services = ProcessEntry::new(100, "services.exe");
        services.session_id = Some(0);

        let mut battle = ProcessEntry::new(200, "Agent.exe");
        battle.display = "Battle.net Update Agent".into();
        battle.ppid = Some(100);
        battle.session_id = Some(0);
        battle.company = Some("Blizzard Entertainment".into());
        battle.exe_path = Some(r"C:\ProgramData\Battle.net\Agent\Agent.exe".into());

        let mut steam = ProcessEntry::new(300, "steamwebhelper.exe");
        steam.display = "Steam Client WebHelper".into();
        steam.ppid = Some(100);
        steam.session_id = Some(0);
        steam.company = Some("Valve Corporation".into());
        steam.exe_path = Some(r"C:\Program Files (x86)\Steam\bin\cef\steamwebhelper.exe".into());

        let mut taskman = ProcessEntry::new(400, "taskman.exe");
        taskman.ppid = Some(100);
        taskman.session_id = Some(1);
        taskman.has_window = true;
        taskman.exe_path = Some(r"C:\Users\dev\taskman.exe".into());

        let mut wmi = ProcessEntry::new(500, "WmiPrvSE.exe");
        wmi.ppid = Some(100);
        wmi.session_id = Some(0);
        wmi.company = Some("Microsoft Corporation".into());
        wmi.exe_path = Some(r"C:\Windows\System32\wbem\WmiPrvSE.exe".into());

        let mut shell = ProcessEntry::new(600, "powershell.exe");
        shell.ppid = Some(100);
        shell.session_id = Some(0);
        shell.company = Some("Microsoft Corporation".into());
        shell.exe_path = Some(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into());

        let mut critical = ProcessEntry::new(700, "vendor-protector.exe");
        critical.critical = Some(true);

        let mut processes = vec![services, battle, steam, taskman, wmi, shell, critical];
        refine_categories_and_group_apps(&mut processes, true);

        let category = |pid| processes.iter().find(|p| p.pid == pid).unwrap().category;
        assert_eq!(category(100), ProcCategory::System);
        assert_eq!(category(200), ProcCategory::Background);
        assert_eq!(category(300), ProcCategory::Background);
        assert_eq!(category(400), ProcCategory::App);
        // Native Task Manager lists WMI Provider Host and windowless
        // PowerShell under Background processes, not Windows processes.
        assert_eq!(category(500), ProcCategory::Background);
        assert_eq!(category(600), ProcCategory::Background);
        assert_eq!(category(700), ProcCategory::System);
    }

    #[test]
    fn only_the_topmost_process_of_a_package_takes_the_application_name() {
        use super::super::package::ProcessPackage;
        let search = |app: &str| ProcessPackage {
            full_name: "MicrosoftWindows.Client.CBS_1000.26100.505.0_x64__cw5n1h2txyewy".into(),
            app_id: Some(format!("MicrosoftWindows.Client.CBS_cw5n1h2txyewy!{app}")),
        };
        let mut host = ProcessEntry::new(10, "SearchHost.exe");
        host.ppid = Some(1);
        let mut webview = ProcessEntry::new(11, "msedgewebview2.exe");
        webview.ppid = Some(10);
        // Same package, started elsewhere: an entry of its own.
        let mut input = ProcessEntry::new(12, "TextInputHost.exe");
        input.ppid = Some(1);
        let plain = ProcessEntry::new(13, "notepad.exe");
        let mut processes = vec![host, webview, input, plain];
        let packages: HashMap<u32, ProcessPackage> = [
            (10, search("CortanaUI")),
            (11, search("CortanaUI")),
            (12, search("InputApp")),
        ]
        .into_iter()
        .collect();
        for p in &mut processes {
            p.package_full_name = packages
                .get(&p.pid)
                .map(|package| package.full_name.clone());
        }
        name_package_entries(&mut processes, &packages, |package| {
            let app = package
                .app_id
                .as_deref()
                .and_then(|id| id.rsplit_once('!'))
                .map(|(_, app)| app.to_string());
            super::super::package::AppVisuals {
                name: app.as_ref().map(|app| format!("name of {app}")),
                logo: app.map(|app| tm_core::model::PackageLogo {
                    dark: format!("{app}-dark.png"),
                    light: format!("{app}-light.png"),
                }),
            }
        });
        let name = |pid| {
            processes
                .iter()
                .find(|p| p.pid == pid)
                .unwrap()
                .package_app_name
                .clone()
        };
        assert_eq!(name(10).as_deref(), Some("name of CortanaUI"));
        assert_eq!(
            name(11),
            None,
            "a helper inheriting the package keeps its own name"
        );
        assert_eq!(name(12).as_deref(), Some("name of InputApp"));
        assert_eq!(name(13), None);
        // The logo goes with the name, to the entry only.
        let logo = |pid| {
            processes
                .iter()
                .find(|p| p.pid == pid)
                .unwrap()
                .package_logo
                .as_ref()
                .map(|logo| logo.dark.clone())
        };
        assert_eq!(logo(10).as_deref(), Some("CortanaUI-dark.png"));
        assert_eq!(logo(11), None);
        assert_eq!(logo(13), None);
    }

    #[test]
    fn not_responding_needs_an_uninterrupted_hang() {
        let mut hold = NotRespondingHold::default();
        let t0 = Instant::now();
        let after = |secs: u64| t0 + std::time::Duration::from_secs(secs);

        // A hang shorter than the grace is not reported.
        assert!(!hold.observe(100, Some(1), true, t0));
        assert!(!hold.observe(100, Some(1), true, after(9)));
        // Held continuously past the grace: reported.
        assert!(hold.observe(100, Some(1), true, after(10)));

        // One pumped tick clears the hold - this is the throttled background
        // game whose frame straddles the 5 s IsHungAppWindow threshold.
        assert!(!hold.observe(100, Some(1), false, after(11)));
        assert!(!hold.observe(100, Some(1), true, after(12)));
        assert!(!hold.observe(100, Some(1), true, after(21)));
        assert!(hold.observe(100, Some(1), true, after(22)));

        // A recycled pid starts its own hold instead of inheriting one.
        assert!(!hold.observe(100, Some(2), true, after(23)));

        // A pid with no window this tick cannot be hung; its hold is dropped.
        hold.retain_windowed(&HashSet::from([999]));
        assert!(!hold.observe(100, Some(2), true, after(40)));
    }

    #[test]
    fn sampler_enumerates_processes_without_sysinfo_holding_handles() {
        let mut sampler = Sampler::new();
        let snap = sampler.sample(Instant::now()).expect("sampler tick");
        let self_pid = std::process::id();
        let own = snap
            .processes
            .iter()
            .find(|p| p.pid == self_pid)
            .expect("handle-free kernel table must enumerate the current process");
        assert!(
            own.exe_path.is_some(),
            "current process exe_path must still resolve via handle-free SystemProcessIdInformation"
        );
        assert!(
            own.user.is_some(),
            "current process user must still resolve via PROCESS_QUERY_LIMITED_INFORMATION"
        );
        assert!(
            own.working_set_bytes.is_some_and(|ws| ws > 0),
            "current process working set must come from kernel table"
        );
        assert!(
            sampler.sys.processes().is_empty(),
            "sysinfo must never enumerate processes or retain PROCESS_VM_READ handles on Windows"
        );
    }

    #[test]
    fn identity_broker_state_stops_retrying_permanently_refused_targets() {
        let now = Instant::now();
        assert!(IdentityBrokerState::Ready.may_probe(now));
        assert!(!IdentityBrokerState::RetryAfter(now).may_probe(now));
        assert!(
            IdentityBrokerState::RetryAfter(now)
                .may_probe(now + IDENTITY_BROKER_RETRY + Duration::from_secs(1))
        );
        assert!(
            !IdentityBrokerState::PermanentlyRefused.may_probe(now + IDENTITY_BROKER_RETRY * 100),
            "protected or rejected targets must never be re-probed"
        );
    }

    #[test]
    fn service_entry_matches_process_rejects_recycled_pid_with_different_image() {
        let svc_path = std::path::Path::new(r"C:\Windows\System32\svchost.exe");
        let matching_exe = std::path::Path::new(r"C:\WINDOWS\system32\SVCHOST.EXE");
        let recycled_exe = std::path::Path::new(r"C:\Windows\System32\notepad.exe");

        assert!(service_entry_matches_process(
            Some(svc_path),
            "svchost.exe",
            Some(matching_exe)
        ));
        assert!(service_entry_matches_process(
            Some(svc_path),
            "svchost.exe",
            None
        ));
        assert!(
            !service_entry_matches_process(Some(svc_path), "notepad.exe", Some(recycled_exe)),
            "a recycled PID running notepad.exe must not inherit a stopped svchost service entry"
        );
        assert!(
            !service_entry_matches_process(Some(svc_path), "notepad.exe", None),
            "even without a resolved kernel path, kernel image name mismatch must reject stale SCM path"
        );
        assert!(service_entry_matches_process(
            None,
            "notepad.exe",
            Some(recycled_exe)
        ));
    }

    #[test]
    fn refine_categories_and_group_apps_handles_ppid_cycles_without_infinite_loop() {
        // App with a window pointing to a cyclic background parent graph (PID reuse / spoofing)
        let mut app = ProcessEntry::new(1000, "game.exe");
        app.has_window = true;
        app.ppid = Some(2000);

        let mut bg1 = ProcessEntry::new(2000, "launcher_helper.exe");
        bg1.has_window = false;
        bg1.ppid = Some(3000);

        // bg2 points back to bg1, forming a 2-node cycle 2000 <-> 3000
        let mut bg2 = ProcessEntry::new(3000, "crash_reporter.exe");
        bg2.has_window = false;
        bg2.ppid = Some(2000);

        let mut processes = vec![app, bg1, bg2];
        refine_categories_and_group_apps(&mut processes, true);

        // Must complete without hanging in an infinite loop.
        let category = |pid| processes.iter().find(|p| p.pid == pid).unwrap().category;
        assert_eq!(category(1000), ProcCategory::App);
    }

    #[test]
    fn incomplete_window_scan_keeps_window_absence_unknown() {
        let mut process = ProcessEntry::new(1000, "user-app.exe");
        process.exe_path = Some(r"C:\Users\dev\user-app.exe".into());
        let mut processes = vec![process];

        refine_categories_and_group_apps(&mut processes, false);
        assert_eq!(processes[0].category, ProcCategory::Unknown);

        // A positive window fact remains usable even when the rest of the
        // enumeration failed; only absence is downgraded to unknown.
        processes[0].has_window = true;
        refine_categories_and_group_apps(&mut processes, false);
        assert_eq!(processes[0].category, ProcCategory::App);
    }

    #[test]
    fn windows_owned_evidence_rejects_spoofed_core_images() {
        let root = std::path::Path::new(r"C:\Windows");
        assert_eq!(
            windows_owned_evidence(
                Some("Microsoft Corporation"),
                Some(std::path::Path::new(r"C:\Windows\System32\svchost.exe")),
                root,
            ),
            Some(true)
        );
        assert_eq!(
            windows_owned_evidence(
                Some("Microsoft Corporation"),
                Some(std::path::Path::new(
                    r"C:\ProgramData\Microsoft\Windows Defender\Platform\MsMpEng.exe"
                )),
                root,
            ),
            Some(true)
        );
        assert_eq!(
            windows_owned_evidence(
                Some("Valve Corporation"),
                Some(std::path::Path::new(r"C:\Windows\System32\vendor.exe")),
                root,
            ),
            Some(false)
        );
        assert_eq!(
            windows_owned_evidence(
                Some("Microsoft Corporation"),
                Some(std::path::Path::new(
                    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
                )),
                root,
            ),
            Some(false)
        );
        // Unknown location must not reject a known core image.
        assert_eq!(
            windows_owned_evidence(Some("Microsoft Corporation"), None, root),
            None
        );
    }

    #[test]
    fn same_image_service_children_inherit_the_catalogued_account() {
        let mut catalog = process_ops::ServiceCatalog::default();
        catalog.accounts_by_pid.insert(2324, "SYSTEM".to_string());

        let mut parent = ProcessEntry::new(2324, "NVDisplay.Container.exe");
        parent.user = Some("SYSTEM".into());
        parent.user_sid = Some("S-1-5-18".into());

        // Same image, windowless, unknown owner: NVIDIA's session container.
        let mut child = ProcessEntry::new(8420, "NVDisplay.Container.exe");
        child.ppid = Some(2324);

        // Same parent but a different image must NOT inherit.
        let mut other = ProcessEntry::new(8421, "other.exe");
        other.ppid = Some(2324);

        // Same image but windowed must NOT inherit.
        let mut windowed = ProcessEntry::new(8422, "NVDisplay.Container.exe");
        windowed.ppid = Some(2324);
        windowed.has_window = true;

        let mut processes = vec![parent, child, other, windowed];
        inherit_same_image_service_accounts(&mut processes, &catalog);

        let find = |pid| processes.iter().find(|p| p.pid == pid).unwrap();
        assert_eq!(find(8420).user.as_deref(), Some("SYSTEM"));
        assert_eq!(find(8420).user_sid.as_deref(), Some("S-1-5-18"));
        assert_eq!(find(8421).user, None);
        assert_eq!(find(8422).user, None);
    }

    #[test]
    fn interrupt_measurement_is_authoritative_and_residual_never_double_counts() {
        let mut s = Sampler::new();

        // Measured high → row appears.
        let (irq, _) = s.update_pseudo_rows(Some(&sample(0.0, 0)), Some(7.0));
        assert_eq!(irq.unwrap().pct, 7.0);

        // Measured low → row hides immediately, no stale hold.
        let (irq, _) = s.update_pseudo_rows(None, Some(0.1));
        assert!(irq.is_none());

        // Unattributed residual is split against the measured interrupts:
        // 12 % residual − 4 % interrupts = 8 % terminated.
        let (_, term) = s.update_pseudo_rows(Some(&sample(12.0, 3)), Some(4.0));
        let t = term.expect("terminated row shown");
        assert!((t.pct - 8.0).abs() < 1e-4, "got {}", t.pct);
        assert_eq!(t.count, 3);
        assert!(t.detail.contains("rustc.exe"));

        // Unknown interrupt measurement must never be read as zero: the full
        // residual stays visible instead of being silently dropped.
        let (_, term) = s.update_pseudo_rows(Some(&sample(12.0, 3)), None);
        assert_eq!(term.unwrap().pct, 12.0);

        // The load sample's own DPC + ISR share (same window) wins over the
        // PDH fallback.
        let mut own = sample(12.0, 3);
        own.interrupt_pct = Some(5.0);
        let (irq, term) = s.update_pseudo_rows(Some(&own), Some(1.0));
        assert_eq!(irq.unwrap().pct, 5.0);
        assert!((term.unwrap().pct - 7.0).abs() < 1e-4);
    }

    #[test]
    fn pseudo_rows_hold_between_ticks_then_expire() {
        let mut s = Sampler::new();
        let (irq, term) = s.update_pseudo_rows(Some(&sample(9.0, 1)), None);
        assert!(irq.is_none(), "below threshold");
        assert_eq!(term.as_ref().unwrap().pct, 9.0);

        // Quiet ticks keep the rows visible while the hold lasts, showing
        // what is measured NOW — a held 9 % over an idle machine made the
        // rows add up to more than the CPU header.
        for _ in 1..PSEUDO_ROW_HOLD_TICKS {
            let (_, term) = s.update_pseudo_rows(Some(&sample(0.2, 0)), None);
            let term = term.expect("row must not flicker off");
            assert!((term.pct - 0.2).abs() < 1e-6, "stale {}", term.pct);
            assert_eq!(term.count, 0);
        }
        // …and disappear once the hold expires.
        for _ in 0..2 {
            let (_, term) = s.update_pseudo_rows(Some(&sample(0.0, 0)), None);
            if term.is_none() {
                return;
            }
        }
        panic!("terminated row never expired after hold");
    }

    #[test]
    fn appended_pseudo_rows_are_marked_and_categorized() {
        let irq = HeldPseudoRow {
            pct: 2.0,
            detail: String::new(),
            count: 0,
            ticks_left: 1,
        };
        let term = HeldPseudoRow {
            pct: 40.0,
            detail: "rustc.exe ×5".into(),
            count: 5,
            ticks_left: 1,
        };
        let mut processes: Vec<ProcessEntry> = Vec::new();
        append_pseudo_rows(&mut processes, Some(&irq), Some(&term));
        assert_eq!(processes.len(), 2);
        assert!(processes.iter().all(|p| p.synthetic));
        let by_pid = |pid: u32| processes.iter().find(|p| p.pid == pid).unwrap();
        let i = by_pid(PSEUDO_PID_INTERRUPTS);
        assert_eq!(i.category, ProcCategory::System);
        assert_eq!(i.cpu_pct, Some(2.0));
        let t = by_pid(PSEUDO_PID_TERMINATED);
        assert_eq!(t.category, ProcCategory::Background);
        assert_eq!(t.cpu_pct, Some(40.0));
        assert!(t.display.contains('5'), "count in label: {}", t.display);
        assert_eq!(t.description.as_deref(), Some("rustc.exe ×5"));
    }

    fn window_with(
        procs: &[(u32, &[(u32, u64)])],
        unattributed: &[(u32, u64)],
    ) -> disk_etw::DiskWindow {
        let mut window = disk_etw::DiskWindow::default();
        for &(pid, times) in procs {
            let mut disk = disk_etw::PidDisk::default();
            for &(number, service_time) in times {
                disk.service_time += service_time;
                disk_etw::add_disk_time(&mut disk.per_disk, number, service_time);
                disk_etw::add_disk_time(&mut window.disk_totals, number, service_time);
            }
            window.procs.insert(pid, disk);
        }
        for &(number, service_time) in unattributed {
            disk_etw::add_disk_time(&mut window.disk_totals, number, service_time);
        }
        window
    }

    fn active_of(window: &disk_etw::DiskWindow, pid: u32, disk_active: &HashMap<u32, f32>) -> f32 {
        let mut process = ProcessEntry::new(pid, "io.exe");
        set_disk_active(
            &mut process,
            &disk_shares(&window.procs[&pid], window),
            disk_active,
        );
        process.disk_active_pct.expect("measured")
    }

    /// A row in the Disk active time column must be readable on its own, and
    /// must never exceed the machine total in the header above it.
    ///
    /// The numbers here are a real measurement taken from this machine while
    /// it was idle: the PhysicalDisk counters reported the busiest disk at
    /// 0.00 % and 2.32 % active, while the ETW window attributed essentially
    /// all of its (tiny) service time to one process. The bare share reported
    /// that process at 91 % and 93 %; scaled, it reports what the disks
    /// actually did on its behalf.
    #[test]
    fn disk_active_time_is_wall_time_not_a_share_of_an_idle_disk() {
        // Idle disk, one process responsible for every request in the window.
        let window = window_with(&[(1, &[(0, 1_000)])], &[]);
        assert_eq!(active_of(&window, 1, &HashMap::from([(0, 0.0)])), 0.0);
        let window = window_with(&[(1, &[(0, 9_118)])], &[(0, 882)]);
        assert!(
            active_of(&window, 1, &HashMap::from([(0, 2.32)])) < 2.33,
            "a 91 % share of a 2.32 %-busy disk is at most 2.32 % of wall time"
        );

        // A saturated disk still reads the way it always did.
        let window = window_with(&[(1, &[(0, 500)]), (2, &[(0, 500)])], &[]);
        assert_eq!(active_of(&window, 1, &HashMap::from([(0, 80.0)])), 40.0);

        // No measured service time is zero for everyone, not a division by
        // zero and not an inherited machine total.
        let window = window_with(&[(1, &[])], &[]);
        assert_eq!(active_of(&window, 1, &HashMap::from([(0, 47.0)])), 0.0);

        // Whatever the split, the rows on one disk are bounded by it and sum
        // to it — that is what lets the header state a machine total.
        let machine = 43.0;
        let parts = [120u64, 3_400, 77, 9_003, 1];
        let procs: Vec<(u32, Vec<(u32, u64)>)> = parts
            .iter()
            .enumerate()
            .map(|(i, &part)| (i as u32 + 10, vec![(0, part)]))
            .collect();
        let refs: Vec<(u32, &[(u32, u64)])> =
            procs.iter().map(|(p, t)| (*p, t.as_slice())).collect();
        let window = window_with(&refs, &[]);
        let disk_active = HashMap::from([(0, machine)]);
        let mut sum = 0.0f32;
        for (pid, _) in &procs {
            let row = active_of(&window, *pid, &disk_active);
            assert!(row <= machine, "row {row} exceeded header {machine}");
            sum += row;
        }
        assert!(
            (sum - machine).abs() < 0.01,
            "rows summed to {sum}, header says {machine}"
        );
    }

    /// Shares are per DISK. Summed over every disk and scaled by the busiest,
    /// a process alone on a saturated slow disk read ~3 % next to a fast disk
    /// serving 32 s of request time per second, and two processes each
    /// saturating their own disk read 50 % apiece.
    #[test]
    fn disk_active_time_is_a_share_of_the_disk_that_served_it() {
        // Disk 0: an HDD at queue depth 1 (1 s of service time per second);
        // disk 1: NVMe at depth 32. Both 100 % active.
        let window = window_with(&[(1, &[(0, 1_000)]), (2, &[(1, 32_000)])], &[]);
        let disk_active = HashMap::from([(0, 100.0), (1, 100.0)]);
        assert_eq!(active_of(&window, 1, &disk_active), 100.0);
        assert_eq!(active_of(&window, 2, &disk_active), 100.0);

        // A process on both disks is its busiest one, and keeps both shares
        // for group rows.
        let window = window_with(
            &[(3, &[(0, 250), (1, 3_000)]), (4, &[(0, 750)])],
            &[(1, 1_000)],
        );
        let disk_active = HashMap::from([(0, 80.0), (1, 40.0)]);
        let mut both = ProcessEntry::new(3, "both.exe");
        set_disk_active(
            &mut both,
            &disk_shares(&window.procs[&3], &window),
            &disk_active,
        );
        assert_eq!(both.disk_active_pct, Some(30.0));
        assert_eq!(
            both.disk_active_by_disk,
            vec![
                DiskActiveShare {
                    disk: 0,
                    active_pct: 20.0
                },
                DiskActiveShare {
                    disk: 1,
                    active_pct: 30.0
                },
            ]
        );
        // A disk the counters do not list is in no header and in no row.
        let only_zero = HashMap::from([(0, 80.0)]);
        set_disk_active(
            &mut both,
            &disk_shares(&window.procs[&3], &window),
            &only_zero,
        );
        assert_eq!(both.disk_active_pct, Some(20.0));
    }

    #[test]
    fn physical_disk_numbers_come_from_the_instance_name() {
        assert_eq!(physical_disk_number("0 C:"), Some(0));
        assert_eq!(physical_disk_number("12 D: E:"), Some(12));
        assert_eq!(physical_disk_number("3"), Some(3));
        assert_eq!(physical_disk_number("_Total"), None);
        assert_eq!(physical_disk_number(""), None);
    }

    /// Restoring a minimized window starves the sampler thread, so the next
    /// tick can land only milliseconds after the last one. That window is too
    /// short to measure, and blanking the whole Disk active time column for it
    /// is what made the column flash "—" on restore. The reading from one tick
    /// ago was really measured, so it is carried forward — but only for the
    /// same process, never for a recycled PID, and as a SHARE of the disks'
    /// current activity: a carried 100 % sat under a header that had dropped
    /// to 0 %.
    #[test]
    fn a_window_too_short_to_measure_carries_the_last_reading_forward() {
        let mut last = HashMap::new();
        last.insert(
            7,
            ProcDiskSample {
                start_epoch_s: Some(1_000),
                shares: vec![(0, 0.25)],
                read_bps: 2048.0,
                write_bps: 1024.0,
            },
        );
        // A PID that has since been recycled: same pid, different process.
        last.insert(
            8,
            ProcDiskSample {
                start_epoch_s: Some(1_000),
                shares: vec![(0, 0.99)],
                read_bps: 1.0,
                write_bps: 1.0,
            },
        );

        let mut same = ProcessEntry::new(7, "same.exe");
        same.start_epoch_s = Some(1_000);
        let mut recycled = ProcessEntry::new(8, "recycled.exe");
        recycled.start_epoch_s = Some(2_000);
        let never_seen = ProcessEntry::new(9, "new.exe");
        let mut processes = vec![same, recycled, never_seen];

        carry_process_disk(&last, &HashMap::from([(0, 50.0)]), &mut processes);

        assert_eq!(processes[0].disk_active_pct, Some(12.5));
        assert_eq!(processes[0].disk_phys_read_bps, Some(2048.0));
        assert_eq!(processes[0].disk_phys_write_bps, Some(1024.0));
        assert_eq!(
            processes[1].disk_active_pct, None,
            "a recycled PID must not inherit the dead process's disk numbers"
        );
        assert_eq!(
            processes[2].disk_active_pct, None,
            "a process with nothing measured yet stays unknown"
        );

        // The disk went quiet since: the carried share follows it down.
        let mut again = vec![ProcessEntry::new(7, "same.exe")];
        again[0].start_epoch_s = Some(1_000);
        carry_process_disk(&last, &HashMap::from([(0, 0.0)]), &mut again);
        assert_eq!(again[0].disk_active_pct, Some(0.0));
    }

    // ---------------------------------------------------------- is_zombie
    //
    // The eviction rule decides whether a row the user closed keeps being
    // drawn. Every case below is one way that went wrong before.

    const NOW: i64 = 1_700_000_000;

    fn never() -> bool {
        panic!("probe must stay behind the cheap checks");
    }

    #[test]
    fn zombie_rule_never_evicts_the_system_pseudo_processes() {
        // pid 0/4 have no ordinary lifetime and fail several probes by
        // construction; evicting them would empty the top of the tree.
        for pid in [0, 4] {
            assert!(
                !is_zombie(pid, Some(0), None, NOW, never, never),
                "pid {pid} must never be evicted"
            );
        }
    }

    #[test]
    fn zombie_rule_evicts_a_threadless_process_without_opening_a_handle() {
        // `never` asserts the laziness: a threadless process is already
        // decided, so `is_process_terminated` (an OpenProcess per call) must
        // not run for it on the sampler's hot path.
        assert!(is_zombie(1234, Some(0), Some(NOW - 60), NOW, never, never));
    }

    #[test]
    fn zombie_rule_keeps_a_process_with_running_threads_without_probing() {
        // The kernel table lists this identity with live threads: it has not
        // exited, and deciding that must not open a single handle.
        assert!(!is_zombie(1234, Some(4), Some(NOW - 60), NOW, never, never));
    }

    #[test]
    fn zombie_rule_evicts_a_signaled_process() {
        assert!(is_zombie(1234, None, Some(NOW - 60), NOW, || true, never));
    }

    #[test]
    fn zombie_rule_keeps_a_process_the_kernel_table_still_lists() {
        assert!(!is_zombie(
            1234,
            None,
            Some(NOW - 60),
            NOW,
            || false,
            || true
        ));
    }

    #[test]
    fn zombie_rule_evicts_a_process_the_kernel_table_dropped() {
        // Handle-pinned zombie: ToolHelp still enumerates it, the kernel
        // table does not, and it is far too old to be a spawn race.
        assert!(is_zombie(
            1234,
            None,
            Some(NOW - 60),
            NOW,
            || false,
            || false
        ));
    }

    #[test]
    fn zombie_rule_grants_a_freshly_spawned_process_its_grace_window() {
        // Created between the kernel-table read and this check: legitimately
        // absent from the table. Evicting it makes new processes flicker.
        for age in [0, 1, 2] {
            assert!(
                !is_zombie(1234, None, Some(NOW - age), NOW, || false, || false),
                "a process {age}s old must survive the spawn race"
            );
        }
        assert!(
            is_zombie(1234, None, Some(NOW - 3), NOW, || false, || false),
            "past the window the absence is real"
        );
    }

    #[test]
    fn zombie_rule_evicts_when_the_start_time_is_unknown() {
        // No creation time means no way to prove a spawn race, and the
        // kernel table has already disowned it.
        assert!(is_zombie(1234, None, None, NOW, || false, || false));
    }

    /// Managed service accounts end in `$` too, and so can an ordinary account
    /// that wants to pass for the system. Neither is SYSTEM, nor elevated.
    #[test]
    fn a_dollar_account_with_its_own_sid_keeps_its_name() {
        let sid = "S-1-5-21-1-2-3-1105";
        for (user, sid) in [
            ("CORP\\svc-sql$", Some(sid)),
            // Even this computer's own name does not outweigh a SID.
            ("HOST$", Some(sid)),
            ("CORP\\svc-sql$", None),
        ] {
            let mut p = ProcessEntry::new(6300, "sqlservr.exe");
            p.user = Some(user.to_string());
            p.user_sid = sid.map(str::to_string);
            canonicalize_machine_account(&mut p, "HOST");
            infer_elevation_from_account(&mut p);
            assert_eq!(p.user.as_deref(), Some(user));
            assert_eq!(p.user_sid.as_deref(), sid);
            assert_eq!(p.elevated, None);
        }
    }

    /// A tick without an answer must not squeeze two ticks of traffic into one.
    #[test]
    fn network_rate_covers_the_time_since_the_last_reading() {
        let at = Instant::now();
        let bytes = |received, sent| net_etw::PidBytes { received, sent };
        let previous = ProcNetSample {
            start_epoch_s: Some(7),
            bytes: bytes(1_000, 500),
            at,
        };
        let later = at + std::time::Duration::from_secs(4);
        let rates = |start| process_net_rates(Some(&previous), start, bytes(9_000, 2_500), later);
        assert_eq!(rates(Some(7)), (2_000.0, 500.0));
        assert_eq!(rates(Some(8)), (0.0, 0.0), "another process");
        assert_eq!(
            process_net_rates(Some(&previous), Some(7), bytes(0, 0), later),
            (0.0, 0.0),
            "restarted counters"
        );
    }

    #[test]
    fn machine_account_from_sysinfo_is_canonicalized_to_system() {
        // CI failure simulation: In GitHub Actions Windows runners, sysinfo
        // enumerates LSA logon sessions and returns machine accounts like
        // "runnervmuzpk7$" for SID S-1-5-18.
        let name = canonical_account_name("S-1-5-18", "runnervmuzpk7$");
        assert_eq!(name, "SYSTEM");

        // Localized account names for well-known SIDs are also canonicalized.
        assert_eq!(
            canonical_account_name("S-1-5-19", "Lokaler Dienst"),
            "LOCAL SERVICE"
        );
        assert_eq!(
            canonical_account_name("S-1-5-20", "Netzwerkdienst"),
            "NETWORK SERVICE"
        );

        // A process entry with a machine account username is canonicalized to SYSTEM.
        let mut p = ProcessEntry::new(6200, "csrss.exe");
        p.user = Some("runnervmuzpk7$".to_string());
        canonicalize_machine_account(&mut p, "RUNNERVMUZPK7");
        infer_elevation_from_account(&mut p);
        assert_eq!(p.user.as_deref(), Some("SYSTEM"));
        assert_eq!(p.user_sid.as_deref(), Some("S-1-5-18"));
        assert_eq!(p.elevated, Some(true));
        assert_eq!(
            p.uac_virtualization,
            Some(tm_core::model::UacVirtualization::NotAllowed)
        );
    }

    #[test]
    fn attr_refresh_ttl_staggers_by_pid() {
        let ttls: HashSet<Duration> = (0..ATTR_REFRESH_SPREAD_SECS as u32)
            .map(attr_refresh_ttl)
            .collect();
        assert_eq!(ttls.len(), ATTR_REFRESH_SPREAD_SECS as usize);
        for ttl in ttls {
            assert!(ttl >= Duration::from_secs(ATTR_REFRESH_BASE_SECS));
            assert!(ttl < Duration::from_secs(ATTR_REFRESH_BASE_SECS + ATTR_REFRESH_SPREAD_SECS));
        }
    }
}
