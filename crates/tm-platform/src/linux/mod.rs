//! Linux backend: sysinfo + procfs/sysfs + systemd desktop roles + XDG
//! autostart + X11/EWMH window evidence.

pub mod activation;

/// Format the ELF architecture label of an executable for the Process Properties
/// General/Security pages (`"x86_64 (64-bit)"`, etc.).
pub fn elf_machine_label(exe_path: &Path) -> Option<String> {
    process_evidence::elf_machine_label(exe_path)
}
mod autostart;
mod btf;
mod code_samples;
pub mod core_service;
mod cpu_stat;
mod desktop_session;
mod diskstats;
mod drm;
mod file_trace;
mod hwmon;
mod launch;
mod net_meta;
mod nvml;
pub mod polkit;
mod process_connections;
mod process_cpu;
mod process_dump;
mod process_evidence;
mod process_gpu;
mod process_io;
mod process_modules;
mod process_net;
mod process_threads;
mod process_tree;
mod sensors;
pub(crate) mod services;
mod sessions;
mod shell;
mod startup;
mod x11_windows;

use self::core_service::client::{self, ClientError};
use crate::actions::*;
use crate::linux_action_support::PrivilegedAction;
use crate::linux_core_bridge::{
    StatusProbe, client_error, code_window_from_wire, connections_from_wire, core_service_state,
    file_io_from_wire, merge_file_io, module_from_wire, response_label, service_verb,
    threads_from_wire,
};
use crate::linux_core_service::{
    ActionRequest, MANIFEST_PATH, MAX_TELEMETRY_TARGETS, MAX_WANTED_SOCKET_INODES,
    ProcessTelemetryEntry, Request, Response, TelemetryTarget, WireProcIo,
};
use crate::linux_telemetry;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use sysinfo::{Disks, MemoryRefreshKind, Networks, RefreshKind, System};
use tm_core::classify;
use tm_core::demand::TelemetryDemand;
use tm_core::engine::SystemCollector;
use tm_core::error::Result;
use tm_core::model::*;

/// Best-effort scheduling priority bump for the GUI and root core service on
/// Linux. Succeeds when running as root (`taskman-service`) or when the user
/// session grants `RLIMIT_NICE` headroom, and fails silently otherwise.
///
/// Deliberately never lowers priority (raises nice) when hidden, because an
/// unprivileged Linux process cannot lower its nice value back on restore.
pub fn prioritize_control_plane() {
    // SAFETY: `setpriority` for the current process (`who = 0`) has no memory
    // safety preconditions; EACCES/EPERM are expected for unprivileged sessions.
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -5) };
    if rc != 0 {
        let error = std::io::Error::last_os_error();
        tracing::debug!(%error, "could not adjust Linux control-plane nice value");
    }
}

/// `probe`'s answer, reused for `ttl`.
///
/// The lock is held across the probe, so callers that arrive together share one.
fn cached_for<T: Copy>(
    cache: &Mutex<Option<(Instant, T)>>,
    ttl: std::time::Duration,
    probe: impl FnOnce() -> T,
) -> T {
    let mut cache = tm_core::sync::lock(cache);
    if let Some((at, value)) = *cache
        && at.elapsed() < ttl
    {
        return value;
    }
    let value = probe();
    *cache = Some((Instant::now(), value));
    value
}

/// Whether this host offers the systemd service list and login sessions.
///
/// `capabilities()` is asked several times per frame, and each of these probes
/// resolves a tool and checks the owner and mode of every directory above it:
/// some 40 syscalls per call, thousands per second while the pointer moves. The
/// facts change when systemd or the bus starts, not between frames. Running
/// either tool still validates its path every time, so a cached answer decides
/// only what the GUI offers.
fn systemd_surfaces() -> (bool, bool) {
    const TTL: std::time::Duration = std::time::Duration::from_secs(10);
    static CACHE: Mutex<Option<(Instant, (bool, bool))>> = Mutex::new(None);
    cached_for(&CACHE, TTL, || {
        (services::available(), sessions::available())
    })
}

/// `btime` of `/proc/stat`: the wall-clock second this system booted.
///
/// The kernel renders every CPU's and every interrupt's counters to answer that
/// read, so a page that refreshes each second does not ask for it each time. The
/// value moves only when the wall clock is set, which the window bounds.
fn boot_time_s() -> Option<u64> {
    const TTL: std::time::Duration = std::time::Duration::from_secs(30);
    static CACHE: Mutex<Option<(Instant, Option<u64>)>> = Mutex::new(None);
    cached_for(&CACHE, TTL, || {
        std::fs::read_to_string("/proc/stat")
            .ok()
            .as_deref()
            .and_then(parse_proc_stat_btime)
    })
}

/// The GUI's own main window as its shell last reported it: 0 = no report
/// (a headless `--selfcheck`, or before the first frame), 1 = mapped, 2 =
/// hidden to the tray.
static OWN_WINDOW: AtomicU8 = AtomicU8::new(0);

/// Report whether this process's main window is on screen (mapped, including
/// minimized) or hidden to the tray.
///
/// Native Wayland has no window inventory a client can read, so without this
/// the collector could not tell that TaskMan itself has a window: its own row
/// fell back to launcher metadata and joined whatever app launched it. The
/// shell knows the answer exactly, the same fact Windows reads from the window
/// list: a mapped window makes an App, a window hidden to the tray a
/// Background process.
pub fn publish_own_window(mapped: bool) {
    OWN_WINDOW.store(if mapped { 1 } else { 2 }, Ordering::Relaxed);
}

/// The observed window evidence for `pid`, with this process's own window
/// state taking precedence: it is first-hand knowledge, not an observation.
fn with_own_window(pid: u32, observed: Option<bool>) -> Option<bool> {
    if pid != std::process::id() {
        return observed;
    }
    match OWN_WINDOW.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => observed,
    }
}

pub struct LinuxCollector {
    sys: System,
    disks: Disks,
    networks: Networks,
    /// UID -> username map built from `sysinfo::Users` for O(1) lookups per
    /// process instead of linearly scanning `/etc/passwd` entries every tick.
    uid_names: HashMap<u32, String>,
    /// System page size in bytes (`_SC_PAGESIZE`), cached once at construction.
    page_size: u64,
    cpu_stats: cpu_stat::CpuStatSampler,
    process_cpu: process_cpu::ProcessCpuSampler,
    prev_net_totals: HashMap<String, (u64, u64)>,
    last_tick: Option<Instant>,
    first_tick_done: bool,
    /// Which optional providers the UI currently needs. Cheap collectors stay
    /// on at every demand, exactly like the Windows sampler's core set.
    demand: TelemetryDemand,
    /// Whether the GUI window is hidden/minimized/occluded, letting heavy
    /// per-row walks that only paint on screen (like `smaps_rollup` and
    /// brokered I/O) pause until visibility returns.
    background: bool,
    /// Immutable per-generation process identity metadata (`uid`, `exe_path`)
    /// cached per `(pid, start_ticks)` so steady-state ticks never re-read
    /// `/proc/<pid>/status` for UID or retry `readlink("/proc/<pid>/exe")` on
    /// kernel threads / unreadable processes.
    proc_meta: HashMap<u32, ProcMetaEntry>,
    /// Command lines keyed by pid, with the start ticks and retry stamp.
    cmdlines: HashMap<u32, CmdlineEntry>,
    /// L1/L2/L3 totals in KB; cache geometry is static, so the sysfs walk
    /// over every CPU runs once instead of every tick.
    cache_kb: [u64; 3],
    window_observer: x11_windows::WindowObserver,
    desktop_evidence: desktop_session::DesktopEvidenceCache,
    /// Physical drives and the drives each mounted block device resolves to.
    /// Hotplug is rare and the sysfs walk is not free, so both are re-read on
    /// [`DISK_TOPOLOGY_TTL`], not every tick.
    disk_topology: Option<DiskTopology>,
    process_net: process_net::ProcessNet,
    process_gpu: process_gpu::ProcessGpu,
    /// Cached Private Working Set (`smaps_rollup`) per process generation,
    /// refreshed when RSS moves materially or on a staggered TTL.
    private_ws: HashMap<u32, PrivateWsEntry>,
    /// Cached `/proc/<pid>/status` memory facts (`VmHWM`, `VmData`) per
    /// process generation, refreshed when RSS exceeds the high-water mark or
    /// on a staggered TTL.
    status_mem: HashMap<u32, StatusMemEntry>,
    /// Whether each process generation's image is a 32-bit ELF (the Details
    /// Platform column); the header is read once per generation.
    elf_classes: HashMap<u32, (Option<i64>, Option<bool>)>,
    /// Previous I/O and fault counters per process generation.
    activity: HashMap<u32, Activity>,
    /// Per-process TCP byte totals since TaskMan first measured the process,
    /// keyed by pid with the start ticks that identify its generation.
    net_totals: HashMap<u32, (Option<i64>, u64, u64)>,
    /// Cooldown after a broker refusal/failure on sampler telemetry so an
    /// unauthorized binary (e.g. dev build) does not probe every tick.
    broker_refused_until: Option<std::time::Instant>,
    /// Static host/OS identity strings cached once at collector construction
    /// instead of re-reading `/etc/os-release` and `uname` on every tick.
    static_hostname: String,
    static_os_name: String,
    static_os_version: String,
    static_kernel_version: String,
}

/// How long the sampler pauses telemetry broker requests after a refusal/error.
const BROKER_REFUSAL_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(15);

/// Minimum RSS movement (bytes) that triggers an immediate `smaps_rollup`
/// rescan before the staggered TTL expires for ordinary processes.
const PRIVATE_WS_RSS_DELTA_BYTES: u64 = 64 * 1024;
/// Above this RSS (256 MiB), scale the immediate-rescan delta to 5% of RSS so
/// a growing multi-GB memory tester (`memtester`, `stress-ng`, etc.) does not
/// force a full multi-million-PTE kernel `smaps_rollup` walk on every tick.
const PRIVATE_WS_LARGE_PROCESS_BYTES: u64 = 256 * 1024 * 1024;
const PRIVATE_WS_BASE_TTL_SECS: u64 = 8;
/// Backed-off TTL for a PID whose last `smaps_rollup` read was slow
/// (`>= PRIVATE_WS_SLOW_READ_THRESHOLD`), keeping the sampler responsive under
/// heavy `mmap_lock` / memory-bandwidth contention.
const PRIVATE_WS_SLOW_TTL_SECS: u64 = 60;
/// Resident size from which a brokered walk is taken to exceed
/// [`PRIVATE_WS_SLOW_READ_THRESHOLD`]: 256 Ki pages at roughly 50 ns each.
const PRIVATE_WS_BROKER_SLOW_BYTES: u64 = 1024 * 1024 * 1024;
const PRIVATE_WS_SLOW_READ_THRESHOLD: std::time::Duration = std::time::Duration::from_millis(15);
/// Per-tick time budget for local `/proc/<pid>/smaps_rollup` reads. Remaining
/// stale PIDs keep their clamped cached PWS (or live RSS) and refresh on
/// subsequent ticks instead of stalling the sampling engine.
const PRIVATE_WS_TICK_BUDGET: std::time::Duration = std::time::Duration::from_millis(25);
const STATUS_MEM_BASE_TTL_SECS: u64 = 5;
const PROC_META_UID_TTL_SECS: u64 = 5;
const CMDLINE_NONE_RETRY_TTL: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone)]
struct ProcMetaEntry {
    start_ticks: i64,
    /// Last observed `/proc/<pid>/stat` `comm`; `execve()` preserves `pid` and
    /// `start_ticks`, so a `comm` change immediately invalidates cached
    /// `exe_path`, `uid`, `cmdline`, and ELF class.
    comm: String,
    uid: Option<u32>,
    exe_path: Option<std::path::PathBuf>,
    sampled_at: Instant,
}

fn proc_meta_matches_identity(entry: &ProcMetaEntry, start_ticks: i64, comm: &str) -> bool {
    entry.start_ticks == start_ticks && entry.comm == comm
}

fn proc_meta_uid_refresh_needed(
    entry: &ProcMetaEntry,
    pid: u32,
    now: Instant,
    background: bool,
) -> bool {
    !background
        && now.duration_since(entry.sampled_at) >= staggered_ttl(PROC_META_UID_TTL_SECS, pid, 5)
}

#[derive(Clone)]
struct CmdlineEntry {
    start_ticks: i64,
    value: Option<String>,
    sampled_at: Instant,
}

#[derive(Clone, Copy)]
struct PrivateWsEntry {
    start_ticks: i64,
    last_rss: u64,
    pws_bytes: Option<u64>,
    sampled_at: Instant,
    slow_read: bool,
}

/// One process generation's `/proc/<pid>/status` memory facts, as last read.
#[derive(Clone, Copy)]
struct StatusMemEntry {
    start_ticks: i64,
    peak_bytes: Option<u64>,
    commit_bytes: Option<u64>,
    sampled_at: Instant,
}

/// The two memory facts one `status` read answers. Both are `None` when the
/// file could not be read at all.
#[derive(Clone, Copy, Default)]
struct StatusMem {
    peak_bytes: Option<u64>,
    commit_bytes: Option<u64>,
}

fn staggered_ttl(base_secs: u64, pid: u32, spread: u64) -> std::time::Duration {
    std::time::Duration::from_secs(base_secs + u64::from(pid) % spread)
}

/// Stack-allocated `/proc/<pid>/<suffix>` buffer that avoids per-PID heap
/// allocations while serving both `Path` and NUL-terminated `CStr` callers.
struct ProcPath {
    buf: [u8; 64],
    len: usize,
}

impl ProcPath {
    fn for_pid(pid: u32, suffix: &str) -> Option<Self> {
        use std::io::Write as _;
        let mut buf = [0u8; 64];
        let mut cursor = std::io::Cursor::new(&mut buf[..63]);
        write!(cursor, "/proc/{pid}/{suffix}").ok()?;
        let len = cursor.position() as usize;
        buf[len] = 0;
        Some(Self { buf, len })
    }

    fn as_path(&self) -> &Path {
        use std::os::unix::ffi::OsStrExt as _;
        Path::new(std::ffi::OsStr::from_bytes(&self.buf[..self.len]))
    }

    fn as_cstr(&self) -> &std::ffi::CStr {
        // SAFETY: `for_pid` writes ASCII `/proc/<digits>/<suffix>` with no
        // interior NUL and terminates with NUL at `buf[len]`.
        unsafe { std::ffi::CStr::from_bytes_with_nul_unchecked(&self.buf[..=self.len]) }
    }
}

fn read_proc_bytes(pid: u32, suffix: &str, out: &mut Vec<u8>) -> Option<()> {
    use std::io::Read as _;
    let path = ProcPath::for_pid(pid, suffix)?;
    let mut file = std::fs::File::open(path.as_path()).ok()?;
    out.clear();
    file.read_to_end(out).ok()?;
    Some(())
}

fn read_proc_string(pid: u32, suffix: &str, out: &mut String) -> std::io::Result<()> {
    use std::io::Read as _;
    let path = ProcPath::for_pid(pid, suffix).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "proc path overflow")
    })?;
    let mut file = std::fs::File::open(path.as_path())?;
    out.clear();
    file.read_to_string(out)?;
    Ok(())
}

/// How long the physical-drive list and the volume → drive resolution stay
/// valid. A drive plugged in shows up within this long.
const DISK_TOPOLOGY_TTL: std::time::Duration = std::time::Duration::from_secs(5);

struct DiskTopology {
    read_at: Instant,
    disks: Vec<crate::linux_disks::PhysicalDisk>,
    backing: HashMap<String, std::collections::BTreeSet<String>>,
}

impl SystemCollector for LinuxCollector {
    fn backend_name(&self) -> &'static str {
        "linux/sysinfo+procfs+sysfs+systemd"
    }

    fn set_demand(&mut self, demand: TelemetryDemand) {
        self.demand = demand;
    }

    fn set_background(&mut self, background: bool) {
        self.background = background;
    }

    fn sample(&mut self, started: Instant) -> Result<Snapshot> {
        let interval_s = self
            .last_tick
            .map(|t| started.duration_since(t).as_secs_f64())
            .unwrap_or(1.0)
            .clamp(0.05, 3600.0);
        self.last_tick = Some(started);
        let providers = linux_telemetry::providers(self.demand);

        // The per-CPU current-frequency probe is the slow half of this refresh
        // (a `scaling_cur_freq` read per CPU, or the whole `/proc/cpuinfo` per
        // CPU when cpufreq is absent), and only the Performance page's CPU card
        // shows it, so it follows `CPU_SPEED`.
        let memory = MemoryRefreshKind::nothing().with_ram().with_swap();
        let mut refresh = RefreshKind::nothing().with_memory(memory);
        if providers.cpu_speed {
            refresh = refresh.with_cpu(sysinfo::CpuRefreshKind::nothing().with_frequency());
        }
        self.sys.refresh_specifics(refresh);
        let mut stat_buf = Vec::with_capacity(512);
        let mut verify_stat_buf = Vec::with_capacity(512);
        let mut text_buf = String::with_capacity(2048);
        let refresh_disk_list = self
            .disk_topology
            .as_ref()
            .is_none_or(|topology| started.duration_since(topology.read_at) >= DISK_TOPOLOGY_TTL);
        // Live disk throughput and active% come from `/proc/diskstats` every
        // tick; `statvfs` capacity refreshes only need to run on
        // `DISK_TOPOLOGY_TTL`, avoiding per-second VFS/mount stalls under
        // memory/swap pressure.
        if refresh_disk_list {
            self.disks.refresh(true);
        }
        self.networks.refresh(true);

        let cpus = self.sys.cpus();
        let proc_stat = std::fs::read_to_string("/proc/stat").ok();
        let cpu_sample = proc_stat
            .as_deref()
            .and_then(|text| self.cpu_stats.sample(text));
        // `/proc/stat` carries one `cpuN` line per logical processor, so its line count is the
        // live count. sysinfo's CPU list is a snapshot from construction that never shrinks and
        // only grows through `refresh_cpu_list`, so it is the fallback, not the source: a CPU
        // removed at runtime would otherwise be counted for the rest of the run, and a count
        // published as 1 would scale CPU time by the core count in App History and the threads
        // view.
        let logical = proc_stat
            .as_deref()
            .map(linux_telemetry::cpu_count)
            .filter(|count| *count > 0)
            .or_else(|| (!cpus.is_empty()).then_some(cpus.len()))
            .unwrap_or(1);
        // Zero when the current speed is not demanded, which the UI renders as
        // unavailable instead of reusing a stale or nominal clock.
        //
        // Averaged over the CPUs actually summed: a CPU hot-added at runtime raises `logical`
        // while sysinfo's list stays as it was.
        let freq = if providers.cpu_speed {
            let summed = cpus.iter().map(|c| c.frequency() as f32).sum::<f32>();
            summed / cpus.len().max(1) as f32
        } else {
            0.0
        };
        let (physical_cores, sockets) = cpu_topology();
        // The per-process window is the same two `/proc/stat` reads, so a
        // process' share and the machine's utilization cannot drift apart.
        self.process_cpu
            .start(cpu_sample.as_ref().map(|sample| sample.window_total_ticks));

        // EWMH makes the X11 client inventory available when DISPLAY is
        // usable. Native Wayland has no portable whole-window inventory, so a
        // Wayland session observes at most its XWayland clients. Per-process
        // systemd desktop-role evidence below supplies the native-Wayland
        // fallback without inventing window facts.
        let window_observation = self.window_observer.observe();

        // Direct single-pass `/proc` enumeration replaces `sysinfo`'s multi-file
        // refresh and the pre-refresh `/proc/<pid>/stat` bracket: every core
        // process field (`comm`, state, ppid, rss, CPU ticks, faults, threads,
        // nice, policy, kthread flag, start ticks) comes from ONE atomic
        // `/proc/<pid>/stat` read per thread-group leader.
        let pids = list_proc_pids();
        let n_procs = pids.len();
        let sessions_available = sessions::available();
        let btime_and_hz = proc_stat
            .as_deref()
            .and_then(parse_proc_stat_btime)
            .zip(linux_clk_tck());
        let mut processes = Vec::with_capacity(n_procs);
        let mut classification_ctx: Vec<(String, Option<bool>, desktop_session::DesktopEvidence)> =
            Vec::with_capacity(n_procs);
        let mut live_pids = HashSet::with_capacity(n_procs);
        // Block-layer bytes each readable process caused this window, for the
        // disk-time attribution after the drives are read.
        let mut block_bytes: HashMap<u32, u64> = HashMap::new();
        let mut attributable_net_pids: HashSet<u32> = HashSet::with_capacity(n_procs);
        let mut deferred_io: Vec<(usize, Option<(u64, u64)>)> = Vec::new();
        let mut need_broker_fd: HashSet<u32> = HashSet::new();
        let mut need_broker_private_ws: HashSet<u32> = HashSet::new();
        // One logind record read per user per tick, not per process.
        let mut display_sessions: HashMap<u32, Option<u32>> = HashMap::new();
        // SAFETY: getuid has no preconditions and cannot fail.
        let current_uid = unsafe { libc::getuid() };
        let mut thread_total = 0usize;
        let mut smaps_budget_used = std::time::Duration::ZERO;
        for pid_u in pids {
            // One `/proc/<pid>/stat` read provides every atomic field for this
            // process generation (`comm`, state, ppid, rss, CPU jiffies,
            // faults, nice, thread count, policy, kthread flag, starttime).
            if read_proc_bytes(pid_u, "stat", &mut stat_buf).is_none() {
                continue;
            }
            let Some(parsed) = linux_telemetry::parse_proc_stat_summary(&stat_buf, self.page_size)
            else {
                continue;
            };
            let boot_start_ticks = Some(parsed.start_ticks);
            let is_kthread = parsed.is_kthread;
            let name = parsed.comm;

            // Resolve cached generation metadata (`uid`, `exe_path`) and check
            // `/proc/<pid>/fd` in one pass. `execve()` preserves `pid` and
            // `start_ticks` on Linux, so a `comm` change invalidates immediately
            // and a staggered TTL piggybacks on the `/proc/<pid>/status` cadence
            // to catch `setuid()` privilege drops without touching
            // `readlink("exe")` for kernel threads or non-dumpable processes.
            let (proc_uid, exe_path, fd_handles, is_non_dumpable) = if is_kthread {
                let fresh = self
                    .proc_meta
                    .get(&pid_u)
                    .is_some_and(|m| proc_meta_matches_identity(m, parsed.start_ticks, &name));
                if !fresh {
                    self.proc_meta.insert(
                        pid_u,
                        ProcMetaEntry {
                            start_ticks: parsed.start_ticks,
                            comm: name.clone(),
                            uid: Some(0),
                            exe_path: None,
                            sampled_at: started,
                        },
                    );
                }
                (Some(0), None, None, false)
            } else if let Some(cached) = self
                .proc_meta
                .get(&pid_u)
                .filter(|m| proc_meta_matches_identity(m, parsed.start_ticks, &name))
                .cloned()
            {
                if proc_meta_uid_refresh_needed(&cached, pid_u, started, self.background) {
                    let status_ok = read_proc_string(pid_u, "status", &mut text_buf).is_ok();
                    let summary = if status_ok {
                        linux_telemetry::parse_proc_status_summary(&text_buf)
                    } else {
                        linux_telemetry::ProcStatusSummary::default()
                    };
                    let uid = summary.real_uid.or(cached.uid);
                    let uid_changed = summary.real_uid.is_some() && summary.real_uid != cached.uid;
                    let (handles, non_dumpable) = fd_info(
                        pid_u,
                        uid,
                        current_uid,
                        if status_ok {
                            StatusSource::Prefetched(&text_buf)
                        } else {
                            StatusSource::Scratch(&mut text_buf)
                        },
                    );
                    let exe = if uid_changed {
                        if non_dumpable {
                            None
                        } else {
                            read_proc_exe(pid_u)
                        }
                    } else {
                        cached.exe_path
                    };
                    if status_ok {
                        self.status_mem.insert(
                            pid_u,
                            StatusMemEntry {
                                start_ticks: parsed.start_ticks,
                                peak_bytes: summary.peak_bytes,
                                commit_bytes: summary.commit_bytes,
                                sampled_at: started,
                            },
                        );
                    }
                    self.proc_meta.insert(
                        pid_u,
                        ProcMetaEntry {
                            start_ticks: parsed.start_ticks,
                            comm: name.clone(),
                            uid,
                            exe_path: exe.clone(),
                            sampled_at: started,
                        },
                    );
                    (uid, exe, handles, non_dumpable)
                } else {
                    let (handles, non_dumpable) = fd_info(
                        pid_u,
                        cached.uid,
                        current_uid,
                        StatusSource::Scratch(&mut text_buf),
                    );
                    (cached.uid, cached.exe_path, handles, non_dumpable)
                }
            } else {
                let exec_in_place = self
                    .proc_meta
                    .get(&pid_u)
                    .is_some_and(|m| m.start_ticks == parsed.start_ticks && m.comm != name);
                let status_ok = read_proc_string(pid_u, "status", &mut text_buf).is_ok();
                let summary = if status_ok {
                    linux_telemetry::parse_proc_status_summary(&text_buf)
                } else {
                    linux_telemetry::ProcStatusSummary::default()
                };
                let uid = summary.real_uid;
                let (handles, non_dumpable) = fd_info(
                    pid_u,
                    uid,
                    current_uid,
                    if status_ok {
                        StatusSource::Prefetched(&text_buf)
                    } else {
                        StatusSource::Scratch(&mut text_buf)
                    },
                );
                let exe = if non_dumpable {
                    None
                } else {
                    read_proc_exe(pid_u)
                };
                // Verify the PID did not exit or recycle during the first-sight
                // reads before emitting a row or committing to caches.
                let still_same = linux_proc_start_ticks_into(pid_u, &mut verify_stat_buf)
                    == Some(parsed.start_ticks);
                if !still_same {
                    continue;
                }
                if exec_in_place {
                    self.cmdlines.remove(&pid_u);
                    self.elf_classes.remove(&pid_u);
                }
                self.proc_meta.insert(
                    pid_u,
                    ProcMetaEntry {
                        start_ticks: parsed.start_ticks,
                        comm: name.clone(),
                        uid,
                        exe_path: exe.clone(),
                        sampled_at: started,
                    },
                );
                if status_ok {
                    self.status_mem.insert(
                        pid_u,
                        StatusMemEntry {
                            start_ticks: parsed.start_ticks,
                            peak_bytes: summary.peak_bytes,
                            commit_bytes: summary.commit_bytes,
                            sampled_at: started,
                        },
                    );
                }
                (uid, exe, handles, non_dumpable)
            };
            live_pids.insert(pid_u);
            let proc_cpu = parsed.cpu_ticks.map(|cpu_ticks| {
                self.process_cpu.observe(
                    pid_u,
                    process_cpu::PidCpuStat {
                        cpu_ticks,
                        start_ticks: parsed.start_ticks,
                    },
                )
            });
            let desktop_evidence = if is_kthread {
                let mut evidence = desktop_session::DesktopEvidence::default();
                evidence.role = Some(classify::DesktopRoleEvidence::System);
                evidence
            } else {
                self.desktop_evidence
                    .evidence(pid_u, parsed.start_ticks, started, !is_non_dumpable)
            };
            let desktop_role = if is_kthread {
                Some(classify::DesktopRoleEvidence::System)
            } else {
                Some(desktop_evidence.role_marker())
            };
            let has_window = with_own_window(
                pid_u,
                window_evidence(
                    window_observation.owners.get(&pid_u).copied(),
                    boot_start_ticks,
                    window_observation.coverage,
                ),
            );
            let category = classify_collected_process(pid_u, &name, has_window, desktop_role);

            let command_line = if is_kthread {
                None
            } else {
                cached_cmdline(&mut self.cmdlines, pid_u, boot_start_ticks, started)
            };
            // The kernel's `comm` holds at most 15 bytes; the executable or
            // argv name it was cut from is what the user knows the process by.
            // Classification above keeps the kernel name it was written for.
            let full_name = linux_telemetry::untruncated_comm(
                &name,
                exe_path.as_deref(),
                command_line.as_deref(),
            );
            let mut entry = ProcessEntry::new(pid_u, full_name.clone());
            entry.display = full_name;
            entry.ppid = parsed.ppid;
            entry.category = category;
            entry.desktop_role = desktop_role;
            entry.cpu_pct = proc_cpu.and_then(|cpu| cpu.pct);
            let rss = parsed.rss_bytes;
            entry.working_set_bytes = Some(rss);
            if !is_kthread && !is_non_dumpable && rss > 0 {
                if let Some(ticks) = boot_start_ticks {
                    let cached = self
                        .private_ws
                        .get(&pid_u)
                        .copied()
                        .filter(|c| c.start_ticks == ticks);
                    if self.background {
                        if let Some(pws) = cached.and_then(|c| c.pws_bytes) {
                            let clamped = pws.min(rss);
                            entry.private_working_set_bytes = Some(clamped);
                            entry.mem_bytes = clamped;
                        } else {
                            entry.mem_bytes = rss;
                        }
                    } else if let Some(cached) =
                        cached.filter(|c| !private_ws_refresh_needed(c, pid_u, ticks, rss, started))
                    {
                        if let Some(pws) = cached.pws_bytes {
                            let clamped = pws.min(rss);
                            entry.private_working_set_bytes = Some(clamped);
                            entry.mem_bytes = clamped;
                        } else {
                            entry.mem_bytes = rss;
                        }
                    } else if smaps_budget_used >= PRIVATE_WS_TICK_BUDGET {
                        if let Some(pws) = cached.and_then(|c| c.pws_bytes) {
                            let clamped = pws.min(rss);
                            entry.private_working_set_bytes = Some(clamped);
                            entry.mem_bytes = clamped;
                        } else {
                            entry.mem_bytes = rss;
                        }
                    } else {
                        let smaps_started = Instant::now();
                        let read_res = read_local_private_working_set_into(pid_u, &mut text_buf);
                        let smaps_dur = smaps_started.elapsed();
                        smaps_budget_used = smaps_budget_used.saturating_add(smaps_dur);
                        let slow_read = smaps_dur >= PRIVATE_WS_SLOW_READ_THRESHOLD;
                        match read_res {
                            LocalPrivateWs::Measured(pws) => {
                                self.private_ws.insert(
                                    pid_u,
                                    PrivateWsEntry {
                                        start_ticks: ticks,
                                        last_rss: rss,
                                        pws_bytes: Some(pws),
                                        sampled_at: started,
                                        slow_read,
                                    },
                                );
                                entry.private_working_set_bytes = Some(pws);
                                entry.mem_bytes = pws;
                            }
                            LocalPrivateWs::PermissionDenied => {
                                self.private_ws.insert(
                                    pid_u,
                                    PrivateWsEntry {
                                        start_ticks: ticks,
                                        last_rss: rss,
                                        pws_bytes: cached.and_then(|c| c.pws_bytes),
                                        sampled_at: started,
                                        slow_read: cached.is_some_and(|c| c.slow_read),
                                    },
                                );
                                if let Some(pws) = cached.and_then(|c| c.pws_bytes) {
                                    let clamped = pws.min(rss);
                                    entry.private_working_set_bytes = Some(clamped);
                                    entry.mem_bytes = clamped;
                                } else {
                                    entry.mem_bytes = rss;
                                }
                                need_broker_private_ws.insert(pid_u);
                            }
                            LocalPrivateWs::Unavailable => {
                                entry.mem_bytes = rss;
                            }
                        }
                    }
                } else if !self.background && smaps_budget_used < PRIVATE_WS_TICK_BUDGET {
                    let smaps_started = Instant::now();
                    let read_res = read_local_private_working_set_into(pid_u, &mut text_buf);
                    smaps_budget_used = smaps_budget_used.saturating_add(smaps_started.elapsed());
                    match read_res {
                        LocalPrivateWs::Measured(pws) => {
                            entry.private_working_set_bytes = Some(pws);
                            entry.mem_bytes = pws;
                        }
                        LocalPrivateWs::PermissionDenied | LocalPrivateWs::Unavailable => {
                            entry.mem_bytes = rss;
                        }
                    }
                } else {
                    entry.mem_bytes = rss;
                }
            } else {
                entry.mem_bytes = rss;
            }
            // One `status` read answers both of these. `Commit size` is the
            // private writable mapping size, not the virtual size a `statm`
            // read would give; `proc_status_mem` documents the mapping and why
            // an absent `VmData` stays unknown. A kernel thread has no address
            // space, so it gets neither fact and costs no read.
            let status_mem = if is_kthread {
                StatusMem::default()
            } else {
                cached_status_mem(
                    &mut self.status_mem,
                    pid_u,
                    boot_start_ticks,
                    rss,
                    started,
                    self.background,
                    &mut text_buf,
                )
            };
            entry.commit_bytes = status_mem.commit_bytes;
            entry.peak_mem_bytes = status_mem.peak_bytes;
            entry.boot_start_ticks = boot_start_ticks;
            entry.start_epoch_s =
                entry
                    .boot_start_ticks
                    .zip(btime_and_hz)
                    .and_then(|(ticks, (btime_s, clk_tck))| {
                        linux_start_timestamp(btime_s, ticks, clk_tck)
                    });
            entry.cpu_time_s = proc_cpu.and_then(|cpu| cpu.cpu_time_s);
            let proc_idx = processes.len();
            let faults = parsed.faults;
            if is_kthread || is_non_dumpable {
                apply_activity(&mut self.activity, &mut entry, faults, None, interval_s);
            } else {
                match read_local_proc_io_into(pid_u, &mut text_buf) {
                    LocalProcIo::Measured(io) => {
                        if let Some(bytes) = apply_activity(
                            &mut self.activity,
                            &mut entry,
                            faults,
                            Some(io),
                            interval_s,
                        ) {
                            block_bytes.insert(pid_u, bytes);
                        }
                    }
                    LocalProcIo::PermissionDenied
                        if boot_start_ticks.is_some()
                            && (!self.background || providers.process_disk) =>
                    {
                        deferred_io.push((proc_idx, faults));
                    }
                    LocalProcIo::PermissionDenied | LocalProcIo::Unavailable => {
                        apply_activity(&mut self.activity, &mut entry, faults, None, interval_s);
                    }
                }
            }
            if providers.process_net && !is_non_dumpable {
                if descriptors_listable(pid_u) {
                    attributable_net_pids.insert(pid_u);
                } else if !is_kthread && boot_start_ticks.is_some() {
                    need_broker_fd.insert(pid_u);
                }
            }
            entry.has_window = has_window == Some(true);
            entry.app_group = if category == ProcCategory::App {
                desktop_evidence.app_group.clone()
            } else {
                None
            };
            entry.exe_path = exe_path;
            entry.description = entry
                .exe_path
                .as_deref()
                .and_then(crate::xdg_icons::app_display_name)
                .map(str::to_owned);
            entry.wow64 = if is_kthread || entry.exe_path.is_none() {
                None
            } else {
                cached_elf_32bit(
                    &mut self.elf_classes,
                    pid_u,
                    boot_start_ticks,
                    entry.exe_path.as_deref(),
                )
            };
            entry.user = proc_uid.and_then(|uid| self.uid_names.get(&uid).cloned());
            entry.status = match parsed.state {
                b'T' => ProcStatus::Suspended,
                _ => ProcStatus::Running,
            };
            if sessions_available {
                entry.session_id = desktop_evidence.session_id.or_else(|| {
                    desktop_evidence.manager_uid.and_then(|uid| {
                        *display_sessions
                            .entry(uid)
                            .or_insert_with(|| sessions::display_session_for_uid(uid))
                    })
                });
            }
            entry.threads = parsed.num_threads;
            thread_total += entry.threads.map_or(1, |n| n as usize);
            entry.handles = fd_handles;
            entry.command_line = command_line;
            entry.priority = parsed
                .nice
                .map_or(PriorityClass::Unknown, priority_for_nice);
            entry.power_throttled = if is_kthread {
                None
            } else {
                parsed.policy.map(|pol| pol == libc::SCHED_IDLE as u32)
            };
            entry.elevated = entry.user.as_deref().map(|u| u == "root");
            classification_ctx.push((name, has_window, desktop_evidence));
            processes.push(entry);
        }
        self.desktop_evidence.retain_live(&live_pids);
        self.process_cpu.retain_live(&live_pids);
        self.proc_meta.retain(|pid, _| live_pids.contains(pid));
        self.cmdlines.retain(|pid, _| live_pids.contains(pid));
        self.private_ws.retain(|pid, _| live_pids.contains(pid));
        self.status_mem.retain(|pid, _| live_pids.contains(pid));
        self.activity.retain(|pid, _| live_pids.contains(pid));
        self.elf_classes.retain(|pid, _| live_pids.contains(pid));
        let mut graphical_uids: HashSet<u32> = HashSet::new();
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        {
            graphical_uids.insert(current_uid);
        }
        for (&uid, session) in &display_sessions {
            if session.is_some() {
                graphical_uids.insert(uid);
            }
        }
        refine_linux_classification(
            &mut processes,
            &classification_ctx,
            &graphical_uids,
            crate::xdg_icons::visible_gui_desktop_id,
        );
        split_launched_windows(&mut processes, &classification_ctx);
        merge_child_app_groups(&mut processes);
        mark_desktop_app_roots(&mut processes);

        let pending_net = if providers.process_net {
            self.process_net.begin_sample(&live_pids)
        } else {
            self.process_net.forget();
            self.net_totals.clear();
            None
        };
        let wanted_socket_inodes = pending_net
            .as_ref()
            .map(|pending| pending.unowned.as_slice())
            .unwrap_or(&[]);
        let broker_entries = collect_broker_telemetry(
            &mut self.broker_refused_until,
            &processes,
            &deferred_io,
            &need_broker_fd,
            &need_broker_private_ws,
            wanted_socket_inodes,
            started,
        );
        if !need_broker_private_ws.is_empty() && !broker_entries.is_empty() {
            for entry in &mut processes {
                if let Some(pws) = broker_entries
                    .get(&entry.pid)
                    .filter(|telem| Some(telem.start_ticks) == entry.boot_start_ticks)
                    .and_then(|telem| telem.private_working_set_bytes)
                {
                    if let Some(ticks) = entry.boot_start_ticks {
                        let slow_read =
                            brokered_walk_is_slow(entry.working_set_bytes.unwrap_or(pws));
                        self.private_ws.insert(
                            entry.pid,
                            PrivateWsEntry {
                                start_ticks: ticks,
                                last_rss: entry.working_set_bytes.unwrap_or(pws),
                                pws_bytes: Some(pws),
                                sampled_at: started,
                                slow_read,
                            },
                        );
                    }
                    entry.private_working_set_bytes = Some(pws);
                    entry.mem_bytes = pws;
                }
            }
        }
        for (proc_idx, faults) in deferred_io {
            let entry = &mut processes[proc_idx];
            let broker_io = broker_entries
                .get(&entry.pid)
                .filter(|telem| Some(telem.start_ticks) == entry.boot_start_ticks)
                .and_then(|telem| telem.io)
                .map(proc_io_from_wire);
            if let Some(bytes) =
                apply_activity(&mut self.activity, entry, faults, broker_io, interval_s)
            {
                block_bytes.insert(entry.pid, bytes);
            }
        }
        let mut broker_owners: Vec<(u64, u32)> = Vec::new();
        for telem in broker_entries.values() {
            if telem.fd_readable == Some(true) {
                attributable_net_pids.insert(telem.pid);
                for &inode in &telem.socket_inodes {
                    broker_owners.push((inode, telem.pid));
                }
            }
        }
        broker_owners.sort_unstable_by_key(|&(_, pid)| pid);
        if let Some(pending) = pending_net {
            let window = self.process_net.finish_sample(pending, &broker_owners);
            apply_process_net_window(
                &mut self.net_totals,
                &mut processes,
                &live_pids,
                &attributable_net_pids,
                &window,
                interval_s,
            );
        }

        // Disk rates and active time are a single `/proc/diskstats` read per
        // tick; keep them active even while hidden to tray (like CPU and
        // network) so Performance disk graphs have no gaps on restore.
        let diskstats = diskstats::read();
        let (disks, volumes) = collect_disks(
            &self.disks,
            &mut self.disk_topology,
            &diskstats,
            interval_s,
            started,
        );
        if providers.process_disk && providers.disk_rates {
            apply_disk_time(&mut processes, &block_bytes, &disks, interval_s);
        }
        let network_metadata = net_meta::collect();
        let mut nets = Vec::new();
        for (name, data) in &self.networks {
            let name = name.to_string_lossy();
            let recv_total = data.total_received();
            let sent_total = data.total_transmitted();
            let (recv_bps, sent_bps) = match (
                self.prev_net_totals.get(name.as_ref()).copied(),
                self.first_tick_done,
            ) {
                (Some((pr, ps)), true) => (
                    recv_total.saturating_sub(pr) as f64 / interval_s,
                    sent_total.saturating_sub(ps) as f64 / interval_s,
                ),
                _ => (0.0, 0.0),
            };
            let meta = network_metadata
                .get(name.as_ref())
                .cloned()
                .unwrap_or_default();
            nets.push(NetworkInfo {
                name: name.to_string(),
                desc: meta.desc,
                kind: meta.kind,
                oper_up: meta.oper_up,
                recv_bps,
                sent_bps,
                total_recv_bytes: recv_total,
                total_sent_bytes: sent_total,
                link_bps: meta.link_bps,
                ssid: None,
                ipv4: meta.ipv4,
                ipv6: meta.ipv6,
                signal_quality_pct: None,
                wifi_access_denied: false,
            });
        }
        self.prev_net_totals = nets
            .iter()
            .map(|n| (n.name.clone(), (n.total_recv_bytes, n.total_sent_bytes)))
            .collect();

        // Every memory counter below comes from this one `/proc/meminfo` read;
        // a counter the kernel omits stays 0 in the model, which has no
        // "unknown" for it.
        let meminfo = std::fs::read_to_string("/proc/meminfo")
            .map(|text| linux_telemetry::parse_meminfo(&text))
            .unwrap_or_default();
        let page_lists = linux_telemetry::page_lists(&meminfo);
        // Device-level DRM/NVML stats are cheap to query and keep Performance
        // GPU graphs continuous while hidden to tray. The GPU readers follow
        // any GPU demand too: the adapters' engine lists are folded from the
        // per-process samples, and the Performance page charts them from the
        // adapter surface alone. Only the per-process columns wait for
        // `providers.process_gpu`, and the fd walk stays cached between ticks.
        // Starting NVML can take a second. Only the Performance page's GPU card
        // waits for that; for the others the readings follow a tick later.
        let wants_adapters = self.demand.wants(TelemetryDemand::GPU_ADAPTER);
        let nvml = || wants_adapters || nvml::loaded_or_start();
        let mut gpus = drm::gpus(true, nvml);
        if providers.measure_gpus {
            self.process_gpu.apply(
                &mut processes,
                &mut gpus,
                interval_s,
                started,
                providers.process_gpu,
                drm::has_nvidia_card() && nvml(),
            );
        } else {
            self.process_gpu.forget();
        }

        let snap = Snapshot {
            timestamp_ms: now_ms(),
            sample_duration_ms: started.elapsed().as_millis() as u64,
            cpu: CpuInfo {
                brand: cpus
                    .first()
                    .map(|c| c.brand().to_string())
                    .unwrap_or_default(),
                vendor: cpus
                    .first()
                    .map(|c| c.vendor_id().to_string())
                    .unwrap_or_default(),
                architecture: std::env::consts::ARCH.into(),
                utilization_pct_available: cpu_sample.is_some(),
                utilization_pct: cpu_sample
                    .as_ref()
                    .map_or(0.0, |sample| sample.utilization_pct),
                per_core_pct: cpu_sample
                    .as_ref()
                    .map_or_else(Vec::new, |sample| sample.per_core_pct.clone()),
                per_core_kernel_pct: cpu_sample
                    .as_ref()
                    .map_or_else(Vec::new, |sample| sample.per_core_kernel_pct.clone()),
                kernel_pct: cpu_sample.as_ref().map_or(0.0, |sample| sample.kernel_pct),
                freq_mhz: freq,
                freq_base_mhz: base_freq_from_cpufreq(),
                logical_count: logical,
                physical_cores,
                sockets,
                l1_kb: self.cache_kb[0],
                l2_kb: self.cache_kb[1],
                l3_kb: self.cache_kb[2],
                virtualization: cpu_virtualization().into(),
            },
            memory: {
                let ram = sensors::ram_static().unwrap_or_default();
                let total_bytes = self.sys.total_memory();
                let hardware_reserved_bytes = ram.installed_bytes.saturating_sub(total_bytes);
                MemoryInfo {
                    total_bytes,
                    used_bytes: self.sys.used_memory(),
                    available_bytes: self.sys.available_memory(),
                    cached_bytes: meminfo
                        .cached_bytes
                        .unwrap_or(0)
                        .saturating_add(meminfo.buffers_bytes.unwrap_or(0))
                        .saturating_add(meminfo.sreclaimable_bytes.unwrap_or(0)),
                    commit_total_bytes: meminfo.commit_limit_bytes.unwrap_or(0),
                    commit_used_bytes: meminfo.committed_as_bytes.unwrap_or(0),
                    paged_pool_bytes: 0,
                    non_paged_pool_bytes: 0,
                    swap_total_bytes: self.sys.total_swap(),
                    swap_used_bytes: self.sys.used_swap(),
                    modified_bytes: page_lists.map_or(0, |(modified, _, _)| modified),
                    standby_bytes: page_lists.map_or(0, |(_, standby, _)| standby),
                    free_bytes: page_lists.map_or(0, |(_, _, free)| free),
                    installed_bytes: ram.installed_bytes,
                    speed_mts: ram.speed_mts,
                    speed_max_mts: ram.speed_max_mts,
                    slots_used: ram.slots_used,
                    slots_total: ram.slots_total,
                    form_factor: ram.form_factor,
                    hw_reserved_bytes: hardware_reserved_bytes,
                    manufacturer: ram.manufacturer,
                    part_number: ram.part_number,
                }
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
                thread_count: thread_total,
                handle_count: open_file_handles(),
            },
        };
        self.first_tick_done = true;
        Ok(snap)
    }
}

/// Fill the per-process network columns from a completed TCP window.
///
/// Only processes whose descriptors were listable (either by this token or by
/// the root core service) are measured: no traffic is a real 0 B/s. One whose
/// descriptors are hidden keeps `None` — its sockets cannot be joined to it, so
/// a 0 would be invented.
fn apply_process_net_window(
    net_totals: &mut HashMap<u32, (Option<i64>, u64, u64)>,
    processes: &mut [ProcessEntry],
    live_pids: &HashSet<u32>,
    attributable_pids: &HashSet<u32>,
    window: &process_net::Window,
    interval_s: f64,
) {
    net_totals.retain(|pid, _| live_pids.contains(pid));
    for process in processes.iter_mut() {
        if !attributable_pids.contains(&process.pid) {
            continue;
        }
        let (received, sent) = window.get(&process.pid).copied().unwrap_or((0, 0));
        let totals = net_totals
            .entry(process.pid)
            .or_insert((process.boot_start_ticks, 0, 0));
        if totals.0 != process.boot_start_ticks {
            *totals = (process.boot_start_ticks, 0, 0);
        }
        totals.1 = totals.1.saturating_add(received);
        totals.2 = totals.2.saturating_add(sent);
        process.net_recv_bps = Some(received as f64 / interval_s);
        process.net_sent_bps = Some(sent as f64 / interval_s);
        process.net_recv_total = Some(totals.1);
        process.net_sent_total = Some(totals.2);
    }
}

enum LocalProcIo {
    Measured(linux_telemetry::ProcIo),
    PermissionDenied,
    Unavailable,
}

enum LocalPrivateWs {
    Measured(u64),
    PermissionDenied,
    Unavailable,
}

fn private_ws_rss_delta_threshold(rss: u64) -> u64 {
    if rss > PRIVATE_WS_LARGE_PROCESS_BYTES {
        (rss / 20).max(PRIVATE_WS_RSS_DELTA_BYTES)
    } else {
        PRIVATE_WS_RSS_DELTA_BYTES
    }
}

/// Whether the service's `smaps_rollup` walk of a process this large counts as a
/// slow read, i.e. belongs on the backed-off TTL.
///
/// Its duration does not travel with the answer, and the local attempt fails
/// before walking anything, so neither can be timed here. The walk visits every
/// mapped page, so resident size stands in for it.
fn brokered_walk_is_slow(rss: u64) -> bool {
    rss >= PRIVATE_WS_BROKER_SLOW_BYTES
}

fn private_ws_refresh_needed(
    entry: &PrivateWsEntry,
    pid: u32,
    start_ticks: i64,
    rss: u64,
    now: Instant,
) -> bool {
    if entry.start_ticks != start_ticks {
        return true;
    }
    let ttl = if entry.slow_read {
        staggered_ttl(PRIVATE_WS_SLOW_TTL_SECS, pid, 10)
    } else {
        staggered_ttl(PRIVATE_WS_BASE_TTL_SECS, pid, 5)
    };
    if now.duration_since(entry.sampled_at) >= ttl {
        return true;
    }
    // A PID whose previous `smaps_rollup` walk was slow (e.g. a multi-GB
    // memory tester holding `mmap_lock`) stays on its backed-off TTL instead
    // of re-walking every time RSS shifts; its displayed memory still tracks
    // live RSS via clamping every tick.
    !entry.slow_read && rss.abs_diff(entry.last_rss) >= private_ws_rss_delta_threshold(rss)
}

fn read_local_private_working_set_into(pid: u32, buf: &mut String) -> LocalPrivateWs {
    match read_proc_string(pid, "smaps_rollup", buf) {
        Ok(()) => match linux_telemetry::parse_smaps_rollup_private_bytes(buf) {
            Some(bytes) => LocalPrivateWs::Measured(bytes),
            None => LocalPrivateWs::Unavailable,
        },
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            LocalPrivateWs::PermissionDenied
        }
        Err(_) => LocalPrivateWs::Unavailable,
    }
}

fn read_local_proc_io_into(pid: u32, buf: &mut String) -> LocalProcIo {
    match read_proc_string(pid, "io", buf) {
        Ok(()) => match linux_telemetry::parse_proc_io(buf) {
            Some(io) => LocalProcIo::Measured(io),
            None => LocalProcIo::Unavailable,
        },
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            LocalProcIo::PermissionDenied
        }
        Err(_) => LocalProcIo::Unavailable,
    }
}

fn proc_io_from_wire(wire: WireProcIo) -> linux_telemetry::ProcIo {
    linux_telemetry::ProcIo {
        rchar: wire.rchar,
        wchar: wire.wchar,
        syscr: wire.syscr,
        syscw: wire.syscw,
        read_bytes: wire.read_bytes,
        write_bytes: wire.write_bytes,
    }
}

fn collect_broker_telemetry(
    refused_until: &mut Option<Instant>,
    processes: &[ProcessEntry],
    deferred_io: &[(usize, Option<(u64, u64)>)],
    need_broker_fd: &HashSet<u32>,
    need_broker_private_ws: &HashSet<u32>,
    wanted_socket_inodes: &[u64],
    now: Instant,
) -> HashMap<u32, ProcessTelemetryEntry> {
    if polkit::is_elevated() || !manifest_installed() {
        return HashMap::new();
    }
    if refused_until.is_some_and(|until| now < until) {
        return HashMap::new();
    }
    let need_io_pids: HashSet<u32> = deferred_io
        .iter()
        .map(|&(idx, _)| processes[idx].pid)
        .collect();
    if need_io_pids.is_empty() && need_broker_fd.is_empty() && need_broker_private_ws.is_empty() {
        return HashMap::new();
    }
    let mut targets = Vec::with_capacity(
        need_io_pids.len() + need_broker_fd.len() + need_broker_private_ws.len(),
    );
    for process in processes {
        let need_io = need_io_pids.contains(&process.pid);
        let check_fd = need_broker_fd.contains(&process.pid);
        let need_private_ws = need_broker_private_ws.contains(&process.pid);
        if (!need_io && !check_fd && !need_private_ws) || process.pid == 0 {
            continue;
        }
        let Some(start_ticks) = process.boot_start_ticks else {
            continue;
        };
        targets.push(TelemetryTarget {
            pid: process.pid,
            start_ticks,
            need_io,
            check_fd,
            need_private_ws,
        });
    }
    if targets.is_empty() {
        return HashMap::new();
    }

    let wanted: Vec<u64> = wanted_socket_inodes
        .iter()
        .copied()
        .take(MAX_WANTED_SOCKET_INODES)
        .collect();
    let mut results = HashMap::with_capacity(targets.len());
    for chunk in targets.chunks(MAX_TELEMETRY_TARGETS) {
        let request = Request::ProcessTelemetry {
            targets: chunk.to_vec(),
            wanted_socket_inodes: wanted.clone(),
        };
        match client::request(&request) {
            Ok(Response::Telemetry(entries)) => {
                *refused_until = None;
                for entry in entries {
                    results.insert(entry.pid, entry);
                }
            }
            Ok(other) => {
                *refused_until = Some(now + BROKER_REFUSAL_COOLDOWN);
                if broker_diagnostic_allowed() {
                    tracing::debug!(
                        payload = response_label(&other),
                        "core service answered process-telemetry with an unexpected payload"
                    );
                }
                break;
            }
            Err(ClientError::Unavailable(_)) => break,
            Err(error) => {
                *refused_until = Some(now + BROKER_REFUSAL_COOLDOWN);
                if broker_diagnostic_allowed() {
                    tracing::debug!(%error, "core service declined process-telemetry");
                }
                break;
            }
        }
    }
    results
}

/// Whether a process image is 32-bit on this 64-bit host — Windows' WOW64
/// "Platform" fact, read from the ELF header's class byte. `None` when the
/// image cannot be read (kernel threads, another user's process whose
/// executable link is hidden) or is not ELF.
fn cached_elf_32bit(
    cache: &mut HashMap<u32, (Option<i64>, Option<bool>)>,
    pid: u32,
    start_ticks: Option<i64>,
    exe: Option<&Path>,
) -> Option<bool> {
    if let Some((ticks, value)) = cache.get(&pid)
        && *ticks == start_ticks
    {
        return *value;
    }
    let value = exe.and_then(|exe| {
        use std::io::Read;
        let mut header = [0u8; 5];
        std::fs::File::open(exe)
            .ok()?
            .read_exact(&mut header)
            .ok()?;
        linux_telemetry::elf_is_32bit(&header)
    });
    cache.insert(pid, (start_ticks, value));
    value
}

/// One process generation's previous lifetime counters.
struct Activity {
    start_ticks: Option<i64>,
    io: Option<linux_telemetry::ProcIo>,
    faults: Option<(u64, u64)>,
}

/// Fill a row's I/O and fault columns from `/proc/<pid>/io` and its stat
/// record, differenced against the previous tick of the same generation.
///
/// `/proc/<pid>/io` publishes two byte families that answer different
/// questions, so this function carries both instead of letting one column
/// silently change meaning:
///
/// * `rchar`/`wchar` count every byte the file API moved — cached reads, pipes,
///   sockets, tmpfs included, paging I/O excluded. That is what Windows'
///   `IO_COUNTERS` reports, so it feeds the Disk column (`disk_read_bps` /
///   `disk_write_bps`), their totals and the read/write byte deltas: a cached
///   `grep` moves MB/s on both platforms instead of reading 0 B/s here.
/// * `read_bytes`/`write_bytes` count only the bytes that reached the block
///   layer, i.e. the I/O a drive actually served. The disk-time share
///   ([`linux_telemetry::disk_time_shares`]) is built on exactly those bytes
///   and must not be fed the logical ones, or reading a cached tree would claim
///   disk time the drive never spent.
///
/// The physical pair (`disk_phys_read_bps`/`disk_phys_write_bps`) keeps the
/// block bytes, which is the closest Linux gets to "measured at the disk";
/// writes are charged when dirtied, not when written back, as
/// [`linux_telemetry::disk_time_shares`] documents.
///
/// Returns the block-layer bytes the process caused this window, when that
/// was measured. A process whose `io` file this token cannot read (another
/// user's, without root) keeps every I/O column unknown; the byte columns,
/// which the model cannot mark unknown, stay 0.
fn apply_activity(
    activity: &mut HashMap<u32, Activity>,
    entry: &mut ProcessEntry,
    faults: Option<(u64, u64)>,
    io: Option<linux_telemetry::ProcIo>,
    interval_s: f64,
) -> Option<u64> {
    let previous = activity
        .get(&entry.pid)
        .filter(|previous| previous.start_ticks == entry.boot_start_ticks);
    let rate = |delta: u64| delta as f64 / interval_s;
    let mut block = None;
    if let Some(io) = io {
        // Totals come from the same family as the rates built below: a logical
        // rate under a block-layer total would make the column's own history
        // disagree with its current value.
        entry.disk_read_total = io.rchar;
        entry.disk_write_total = io.wchar;
        entry.io_read_ops = Some(io.syscr);
        entry.io_write_ops = Some(io.syscw);
        if let Some(before) = previous.and_then(|previous| previous.io) {
            let read = io.rchar.saturating_sub(before.rchar);
            let write = io.wchar.saturating_sub(before.wchar);
            let block_read = io.read_bytes.saturating_sub(before.read_bytes);
            let block_write = io.write_bytes.saturating_sub(before.write_bytes);
            let reads = io.syscr.saturating_sub(before.syscr);
            let writes = io.syscw.saturating_sub(before.syscw);
            entry.disk_read_bps = rate(read);
            entry.disk_write_bps = rate(write);
            entry.disk_phys_read_bps = Some(rate(block_read));
            entry.disk_phys_write_bps = Some(rate(block_write));
            entry.io_read_ops_delta = Some(reads);
            entry.io_write_ops_delta = Some(writes);
            entry.io_read_bytes_delta = Some(read);
            entry.io_write_bytes_delta = Some(write);
            entry.io_ops_per_s = Some(rate(reads.saturating_add(writes)));
            block = Some(block_read.saturating_add(block_write));
        }
    }
    if let (Some((minor, major)), Some((minor_before, major_before))) =
        (faults, previous.and_then(|previous| previous.faults))
    {
        let all = minor
            .saturating_add(major)
            .saturating_sub(minor_before.saturating_add(major_before));
        entry.page_faults_per_s = u32::try_from(rate(all).round() as u64).ok();
        entry.hard_faults_per_s = Some(rate(major.saturating_sub(major_before)));
    }
    activity.insert(
        entry.pid,
        Activity {
            start_ticks: entry.boot_start_ticks,
            io,
            faults,
        },
    );
    block
}

/// Share the drives' measured active time out to the processes that caused
/// block I/O (see [`linux_telemetry::disk_time_shares`] for the model). Only
/// processes whose block bytes were measured get a value; the rest stay
/// unknown.
fn apply_disk_time(
    processes: &mut [ProcessEntry],
    block_bytes: &HashMap<u32, u64>,
    disks: &[DiskInfo],
    interval_s: f64,
) {
    let measured: Vec<(u32, f32, u64)> = disks
        .iter()
        .filter_map(|disk| {
            let active = disk.active_pct?;
            let number = disk.number?;
            let moved = if disk.rates_measured {
                ((disk.read_bps + disk.write_bps) * interval_s) as u64
            } else {
                0
            };
            Some((number, active, moved))
        })
        .collect();
    if measured.is_empty() {
        return;
    }
    let order: Vec<usize> = (0..processes.len())
        .filter(|&index| block_bytes.contains_key(&processes[index].pid))
        .collect();
    let bytes: Vec<u64> = order
        .iter()
        .map(|&index| block_bytes[&processes[index].pid])
        .collect();
    for (index, (busiest, per_disk)) in order
        .into_iter()
        .zip(linux_telemetry::disk_time_shares(&bytes, &measured))
    {
        let process = &mut processes[index];
        process.disk_active_pct = Some(busiest);
        process.disk_active_by_disk = per_disk
            .into_iter()
            .map(|(disk, active_pct)| DiskActiveShare { disk, active_pct })
            .collect();
    }
}

/// One row per PHYSICAL drive, Windows-style: `id` is "<n> (<kernel
/// name>)", the mounted volumes on it are listed in `volumes`, and every
/// counter comes from that drive's own `/proc/diskstats` row. A partition,
/// an md array or a dm volume is never a row of its own — its I/O is the
/// I/O of the drives beneath it.
fn collect_disks(
    mounted: &Disks,
    topology_slot: &mut Option<DiskTopology>,
    diskstats: &[diskstats::DiskStat],
    interval_s: f64,
    now: Instant,
) -> (Vec<DiskInfo>, Vec<VolumeInfo>) {
    let sys = Path::new("/sys");
    let stale = topology_slot
        .as_ref()
        .is_none_or(|topology| now.duration_since(topology.read_at) >= DISK_TOPOLOGY_TTL);
    if stale {
        *topology_slot = Some(DiskTopology {
            read_at: now,
            disks: crate::linux_disks::physical_disks(sys),
            backing: HashMap::new(),
        });
    }
    let Some(topology) = topology_slot.as_mut() else {
        return (Vec::new(), Vec::new());
    };
    let volumes: Vec<crate::linux_disks::Volume> = mounted
        .iter()
        .map(|d| crate::linux_disks::Volume {
            device: block_device_name(&d.name().to_string_lossy()),
            mount: d.mount_point().to_string_lossy().into_owned(),
            total_bytes: d.total_space(),
            free_bytes: d.available_space(),
        })
        .collect();
    let volume_infos: Vec<VolumeInfo> = volumes
        .iter()
        .map(|volume| VolumeInfo {
            mount: volume.mount.clone(),
            total_bytes: volume.total_bytes,
            free_bytes: volume.free_bytes,
        })
        .collect();
    for volume in &volumes {
        if !topology.backing.contains_key(&volume.device) {
            let resolved = crate::linux_disks::backing_disks(sys, &volume.device);
            topology.backing.insert(volume.device.clone(), resolved);
        }
    }
    let backing = &topology.backing;
    let grouped = crate::linux_disks::group_volumes(&volumes, |device| {
        backing.get(device).cloned().unwrap_or_default()
    });

    let mut out = Vec::with_capacity(topology.disks.len());
    for (number, disk) in topology.disks.iter().enumerate() {
        let ds = diskstats.iter().find(|s| s.device == disk.name);
        // Both rates need the same previous sample, so they are measured
        // together or not at all.
        let read_bps = ds.and_then(|s| s.read_bps(interval_s));
        let write_bps = ds.and_then(|s| s.write_bps(interval_s));
        let on_disk = grouped.get(&disk.name).cloned().unwrap_or_default();
        out.push(DiskInfo {
            id: format!("{number} ({})", disk.name),
            number: Some(number as u32),
            // The device path is the stable history key; mount points can
            // come and go on the same drive.
            mount: format!("/dev/{}", disk.name),
            label: String::new(),
            media: disk.media,
            total_bytes: on_disk.total_bytes,
            free_bytes: on_disk.free_bytes,
            active_pct: ds.and_then(|s| s.active_pct(interval_s)),
            // The model has no "unknown" byte rate, so a first sample
            // still writes 0 B/s below — but it says so here, and the page
            // renders a gap and "—" instead.
            rates_measured: read_bps.is_some() && write_bps.is_some(),
            read_bps: read_bps.unwrap_or(0.0),
            write_bps: write_bps.unwrap_or(0.0),
            avg_resp_ms: ds.and_then(|s| s.avg_resp_ms()).unwrap_or(0.0) as f32,
            total_read_bytes: ds.map(|s| s.read_sectors * 512).unwrap_or(0),
            total_written_bytes: ds.map(|s| s.write_sectors * 512).unwrap_or(0),
            model: disk.model.clone(),
            volumes: on_disk.mounts,
            temperature_c: None,
            smart: None,
        });
    }
    (out, volume_infos)
}

fn parse_pid_bytes(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut pid: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        pid = pid.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(pid)
}

fn list_proc_pids() -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut pids = Vec::with_capacity(256);
    for entry in entries.flatten() {
        if let Some(pid) = parse_pid_bytes(entry.file_name().as_bytes()) {
            pids.push(pid);
        }
    }
    pids
}

fn read_proc_exe(pid: u32) -> Option<std::path::PathBuf> {
    let path = ProcPath::for_pid(pid, "exe")?;
    std::fs::read_link(path.as_path()).ok()
}

fn linux_page_size() -> u64 {
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no memory-safety preconditions.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(size).ok().filter(|&v| v > 0).unwrap_or(4096)
}

fn merge_child_app_groups(processes: &mut [ProcessEntry]) {
    let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(processes.len());
    let mut app_indices: Vec<usize> = Vec::new();
    for (index, process) in processes.iter().enumerate() {
        by_pid.insert(process.pid, index);
        if process.category == ProcCategory::App
            && process
                .app_group
                .as_deref()
                .is_some_and(|group| !group.is_empty())
        {
            app_indices.push(index);
        }
    }
    app_indices.sort_by_key(|&index| app_root_key(&processes[index]));

    // Check every member of each app_group, not only the group's oldest/root
    // process: Chromium/Brave's crashpad handler can be the earliest process
    // in the split `.service` unit while being reparented to `systemd --user`,
    // whereas sibling zygote/utility processes in the same unit still have
    // `ppid` pointing to the main browser process in the `.scope` unit.
    let mut remap: HashMap<String, String> = HashMap::new();
    for &member_idx in &app_indices {
        let Some(group) = processes[member_idx]
            .app_group
            .as_deref()
            .filter(|group| !group.is_empty())
        else {
            continue;
        };
        if remap.contains_key(group) {
            continue;
        }
        let mut cur_idx = member_idx;
        let mut target: Option<&str> = None;
        let mut seen = HashSet::new();
        seen.insert(processes[cur_idx].pid);
        while let Some(ppid) = processes[cur_idx].ppid {
            if !seen.insert(ppid) {
                break;
            }
            let Some(&parent_idx) = by_pid.get(&ppid) else {
                break;
            };
            let child = &processes[cur_idx];
            let parent = &processes[parent_idx];
            if parent.category != ProcCategory::App
                || !tm_core::model::is_plausible_parent(parent, child)
                || parent.exe_path.is_none()
                || parent.exe_path != child.exe_path
            {
                break;
            }
            let Some(parent_group) = parent.app_group.as_deref().filter(|g| !g.is_empty()) else {
                break;
            };
            if parent_group != group {
                target = Some(parent_group);
            }
            cur_idx = parent_idx;
        }
        if let Some(parent_group) = target
            && parent_group != group
        {
            remap.insert(group.to_owned(), parent_group.to_owned());
        }
    }

    if remap.is_empty() {
        return;
    }
    let resolved: HashMap<String, String> = remap
        .keys()
        .filter_map(|group| {
            let mut cur = group.as_str();
            let mut seen = HashSet::new();
            seen.insert(cur);
            while let Some(next) = remap.get(cur) {
                if !seen.insert(next.as_str()) {
                    break;
                }
                cur = next.as_str();
            }
            (cur != group.as_str()).then(|| (group.clone(), cur.to_owned()))
        })
        .collect();
    for process in processes.iter_mut() {
        if let Some(group) = process.app_group.as_deref()
            && let Some(target) = resolved.get(group)
        {
            process.app_group = Some(target.clone());
        }
    }
}

/// Promote desktop foreground applications whose own `/proc/<pid>/environ` was
/// clobbered (e.g. Chromium/Electron `setproctitle`) or unreadable, as well as
/// visible GUI `.desktop` applications running inside a graphical user session
/// without a systemd `app-*` scope.
fn refine_linux_classification<'a>(
    processes: &mut [ProcessEntry],
    ctx: &[(String, Option<bool>, desktop_session::DesktopEvidence)],
    extra_graphical_uids: &HashSet<u32>,
    gui_desktop_id: impl Fn(&Path) -> Option<&'a str>,
) {
    let mut graphical_unit_groups: HashSet<&str> = HashSet::new();
    let mut headless_unit_groups: HashSet<&str> = HashSet::new();
    let mut graphical_user_scopes: HashSet<&str> = HashSet::new();
    let mut graphical_uids: HashSet<u32> = extra_graphical_uids.clone();

    for (_, has_window, evidence) in ctx {
        let positive_graphical = evidence.graphical_env || *has_window == Some(true);
        if positive_graphical {
            if let Some(group) = evidence.app_unit_group.as_deref() {
                graphical_unit_groups.insert(group);
            }
            if let Some(scope) = evidence.user_scope.as_deref() {
                graphical_user_scopes.insert(scope);
            }
            if let Some(uid) = evidence.uid {
                graphical_uids.insert(uid);
            }
        } else if evidence.role == Some(classify::DesktopRoleEvidence::Background)
            && !evidence.environ_unreadable
            && let Some(group) = evidence.app_unit_group.as_deref()
        {
            headless_unit_groups.insert(group);
        }
    }

    for (entry, (raw_name, has_window, evidence)) in processes.iter_mut().zip(ctx.iter()) {
        if entry.category == ProcCategory::System {
            continue;
        }
        let user_is_graphical = evidence
            .user_scope
            .as_deref()
            .is_some_and(|scope| graphical_user_scopes.contains(scope))
            || evidence
                .uid
                .is_some_and(|uid| graphical_uids.contains(&uid));

        if evidence.role.is_none()
            && evidence.environ_unreadable
            && let Some(group) = evidence.app_unit_group.as_deref()
        {
            let unit_is_graphical = graphical_unit_groups.contains(group)
                || (!headless_unit_groups.contains(group) && user_is_graphical);
            if unit_is_graphical {
                let role = Some(classify::DesktopRoleEvidence::App);
                entry.desktop_role = role;
                entry.category = classify_collected_process(entry.pid, raw_name, *has_window, role);
                entry.app_group = (entry.category == ProcCategory::App).then(|| group.to_owned());
                continue;
            }
        }

        if entry.category != ProcCategory::App
            && evidence.user_session
            && evidence.app_unit_group.is_none()
            && (evidence.role.is_none() || evidence.session_scope_root)
        {
            let graphical = evidence.graphical_env
                || *has_window == Some(true)
                || ((evidence.environ_unreadable || evidence.session_scope_root)
                    && user_is_graphical);
            if graphical
                && let Some(user_scope) = evidence.user_scope.as_deref()
                && let Some(exe_path) = entry.exe_path.as_deref()
                && let Some(desktop_id) = gui_desktop_id(exe_path)
            {
                let role = Some(classify::DesktopRoleEvidence::App);
                entry.desktop_role = role;
                entry.category = classify_collected_process(entry.pid, raw_name, *has_window, role);
                entry.app_group = (entry.category == ProcCategory::App)
                    .then(|| format!("systemd:{user_scope}:desktop:{desktop_id}"));
            }
        }
    }
}

/// Interactive shells. A program one of them starts is something the user
/// launched, not part of the application hosting the shell — the Unix
/// counterpart of the console shells the Processes page treats as Windows
/// launch boundaries.
const UNIX_INTERACTIVE_SHELLS: &[&str] = &[
    "bash", "zsh", "fish", "sh", "dash", "ksh", "mksh", "yash", "tcsh", "csh", "nu", "xonsh",
    "elvish", "pwsh",
];

fn is_interactive_shell(name: &str) -> bool {
    UNIX_INTERACTIVE_SHELLS.contains(&name)
}

/// Give a windowed program launched from inside another application's unit
/// its own app family.
///
/// A terminal's systemd unit also holds everything started from its shells,
/// so without this a GUI started from Konsole joined the Konsole family — and,
/// being the family's only windowed member, became its head. A windowed
/// member is a launched program, not part of the unit's application, when
///
/// - it sits in a delegated sub-cgroup other than the one the unit's oldest
///   member (the application itself) runs in: Konsole runs in `main.scope`
///   and puts every tab in `tab(<pid>).scope`. This survives the launched
///   program being reparented to `systemd --user`; or
/// - walking up its own image's ancestors, the first different image is an
///   interactive shell that is not the unit's oldest member. A wrapper
///   script that IS the unit's first process (`sh` exec'ing a Java UI) keeps
///   its window in the family.
///
/// The members below a split window (its helpers) follow it. Windowless
/// members — shells and the console programs run in them — stay in the
/// terminal's family, as on Windows.
fn split_launched_windows(
    processes: &mut [ProcessEntry],
    ctx: &[(String, Option<bool>, desktop_session::DesktopEvidence)],
) {
    let by_pid: HashMap<u32, usize> = processes
        .iter()
        .enumerate()
        .map(|(index, process)| (process.pid, index))
        .collect();
    let mut families: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, process) in processes.iter().enumerate() {
        if process.category != ProcCategory::App {
            continue;
        }
        if let Some(group) = process.app_group.as_deref().filter(|g| !g.is_empty()) {
            families.entry(group.to_owned()).or_default().push(index);
        }
    }
    let subpath = |index: usize| {
        ctx.get(index)
            .and_then(|(_, _, evidence)| evidence.app_subpath.as_deref())
    };

    let mut new_group: HashMap<usize, String> = HashMap::new();
    for (group, members) in &families {
        if !members.iter().any(|&index| processes[index].has_window) {
            continue;
        }
        let Some(&primary) = members.iter().min_by_key(|&&index| {
            let process = &processes[index];
            (process.creation_identity().unwrap_or(i64::MAX), process.pid)
        }) else {
            continue;
        };
        let in_family = |index: usize| processes[index].app_group.as_deref() == Some(group);

        let mut launched: HashMap<usize, String> = HashMap::new();
        for &member in members {
            let window = &processes[member];
            if member == primary || !window.has_window {
                continue;
            }
            let context = match subpath(member) {
                Some(sub) if subpath(primary) != Some(sub) => Some(sub.to_owned()),
                _ => {
                    // The launching shell, if the first different image up
                    // this window's own chain is one.
                    let mut cur = member;
                    let mut seen = HashSet::from([window.pid]);
                    let mut shell = None;
                    while let Some(&parent) = processes[cur].ppid.and_then(|p| by_pid.get(&p)) {
                        let (child, up) = (&processes[cur], &processes[parent]);
                        if !seen.insert(up.pid)
                            || !in_family(parent)
                            || !tm_core::model::is_plausible_parent(up, child)
                        {
                            break;
                        }
                        if up.name != window.name {
                            if parent != primary && is_interactive_shell(&up.name) {
                                shell = Some(format!("shell-{}", up.pid));
                            }
                            break;
                        }
                        cur = parent;
                    }
                    shell
                }
            };
            if let Some(context) = context {
                launched.insert(
                    member,
                    format!("{group}#launched:{context}:{}", window.name),
                );
            }
        }
        if launched.is_empty() {
            continue;
        }

        // Helpers follow the nearest split window above them in the family.
        for &member in members {
            if let Some(key) = launched.get(&member) {
                new_group.insert(member, key.clone());
                continue;
            }
            let mut cur = member;
            let mut seen = HashSet::from([processes[member].pid]);
            while let Some(&parent) = processes[cur].ppid.and_then(|p| by_pid.get(&p)) {
                if parent == primary
                    || !seen.insert(processes[parent].pid)
                    || !in_family(parent)
                    || !tm_core::model::is_plausible_parent(&processes[parent], &processes[cur])
                {
                    break;
                }
                if let Some(key) = launched.get(&parent) {
                    new_group.insert(member, key.clone());
                    break;
                }
                cur = parent;
            }
        }
    }
    for (index, group) in new_group {
        processes[index].app_group = Some(group);
    }
}

fn app_root_key(process: &ProcessEntry) -> (bool, i64, u32) {
    (
        !process.has_window,
        process.creation_identity().unwrap_or(i64::MAX),
        process.pid,
    )
}

fn mark_desktop_app_roots(processes: &mut [ProcessEntry]) {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, process) in processes.iter().enumerate() {
        if process.category != ProcCategory::App {
            continue;
        }
        if let Some(group) = process
            .app_group
            .as_deref()
            .filter(|group| !group.is_empty())
        {
            groups.entry(group.to_owned()).or_default().push(index);
        }
    }
    for members in groups.values() {
        let Some(&root) = members
            .iter()
            .min_by_key(|&&index| app_root_key(&processes[index]))
        else {
            continue;
        };
        processes[root].app_root = true;
    }
}

/// Read the memory facts this collector takes from `/proc/<pid>/status`, in
/// one file read.
///
/// `VmHWM` is the resident high-water mark. `VmData` is the size of the
/// process' private writable mappings, which is the closest Linux analogue of
/// Windows' private COMMIT charge (`win/cpu_load.rs` `commit_of`, the kernel
/// table's `PagefileUsage`): the memory this process may grow into without
/// sharing it with anyone. It is deliberately not `statm`'s `size`: that is
/// `VmSize`, which also counts reserved-but-untouched mappings — a JVM or a
/// browser reads multi-GB there and a few hundred MB in `VmData`, which is the
/// order Windows shows for the same program. Nothing falls back to the virtual
/// size when `VmData` is missing (a kernel thread has no address space to
/// report), so the column stays unknown instead of silently reverting to the
/// 10x figure.
fn proc_status_mem(pid: u32, buf: &mut String) -> StatusMem {
    if read_proc_string(pid, "status", buf).is_err() {
        return StatusMem::default();
    }
    StatusMem {
        peak_bytes: linux_telemetry::parse_proc_status_bytes(buf, "VmHWM"),
        commit_bytes: linux_telemetry::parse_proc_status_bytes(buf, "VmData"),
    }
}

/// Whether the cached pair must be re-read: a new process generation, an RSS
/// above the recorded peak (which is exactly what raises `VmHWM`), or the
/// staggered TTL that bounds how stale `VmData` may get.
fn status_mem_refresh_needed(
    entry: &StatusMemEntry,
    pid: u32,
    start_ticks: i64,
    rss: u64,
    now: Instant,
) -> bool {
    entry.start_ticks != start_ticks
        || entry.peak_bytes.is_some_and(|peak| rss > peak)
        || now.duration_since(entry.sampled_at) >= staggered_ttl(STATUS_MEM_BASE_TTL_SECS, pid, 5)
}

/// Both `status` facts of one process generation, cached together because one
/// read produces them together.
///
/// A hit serves the cached pair: the peak is clamped up to a live RSS above it
/// (`VmHWM` only grows, so a newer RSS is already the high-water mark) and
/// `VmData` is the value the last read measured. That is what keeps the two
/// columns to ONE file read per generation instead of two, at the cost of a
/// `VmData` up to [`STATUS_MEM_BASE_TTL_SECS`] (plus the pid stagger) old on a
/// process whose RSS is not moving. A row this token cannot sample — a hidden
/// window, a kernel thread, an unreadable `status` — gets `None` for both, and
/// the columns render as unavailable.
fn cached_status_mem(
    cache: &mut HashMap<u32, StatusMemEntry>,
    pid: u32,
    start_ticks: Option<i64>,
    rss: u64,
    now: Instant,
    background: bool,
    buf: &mut String,
) -> StatusMem {
    let Some(ticks) = start_ticks else {
        return if background {
            StatusMem::default()
        } else {
            proc_status_mem(pid, buf)
        };
    };
    if let Some(cached) = cache.get(&pid).copied().filter(|c| c.start_ticks == ticks)
        && (background || !status_mem_refresh_needed(&cached, pid, ticks, rss, now))
    {
        return StatusMem {
            peak_bytes: cached.peak_bytes.map(|peak| peak.max(rss)),
            commit_bytes: cached.commit_bytes,
        };
    }
    if background {
        return StatusMem::default();
    }
    let measured = proc_status_mem(pid, buf);
    cache.insert(
        pid,
        StatusMemEntry {
            start_ticks: ticks,
            peak_bytes: measured.peak_bytes,
            commit_bytes: measured.commit_bytes,
            sampled_at: now,
        },
    );
    measured
}

/// Whether this token may list `/proc/<pid>/fd` -- the access the socket and
/// GPU descriptor walks need. One `access` call, no listing.
pub(super) fn descriptors_listable(pid: u32) -> bool {
    let Some(path) = ProcPath::for_pid(pid, "fd") else {
        return false;
    };
    // SAFETY: `path.as_cstr()` is a valid NUL-terminated string.
    unsafe { libc::access(path.as_cstr().as_ptr(), libc::R_OK | libc::X_OK) == 0 }
}

fn is_same_uid_non_dumpable_owner(proc_uid: Option<u32>, fd_uid: u32, current_uid: u32) -> bool {
    current_uid != 0 && proc_uid == Some(current_uid) && fd_uid != current_uid
}

enum StatusSource<'a> {
    Prefetched(&'a str),
    Scratch(&'a mut String),
}

/// Inspect `/proc/<pid>/fd` with one `stat` call to return
/// `(fd_count, is_unprivileged_non_dumpable)`.
///
/// On Linux, a process that sets `prctl(PR_SET_DUMPABLE, 0)` (such as
/// anti-cheat-protected games and credential agents) has its `/proc/<pid>/fd`
/// inode owned by `root` even while `/proc/<pid>` belongs to `current_uid`.
/// Detecting that from `stat` + world-readable `/proc/<pid>/status` avoids
/// triggering kernel `ptrace_may_access` checks on `smaps_rollup`, `io`,
/// `environ`, and `fd` listings, while still letting setuid, setgid, and
/// file-capability binaries (`sudo`, `kwin_wayland`, `gamescope`, `ping`)
/// route through `taskman-core.service` as before.
fn fd_info(
    pid: u32,
    proc_uid: Option<u32>,
    current_uid: u32,
    status_source: StatusSource<'_>,
) -> (Option<u32>, bool) {
    use std::os::unix::fs::MetadataExt;
    let Some(path) = ProcPath::for_pid(pid, "fd") else {
        return (None, false);
    };
    let dir = path.as_path();
    let Ok(meta) = std::fs::metadata(dir) else {
        return (None, false);
    };
    let same_uid_root_fd = is_same_uid_non_dumpable_owner(proc_uid, meta.uid(), current_uid);
    let unprivileged_non_dumpable = same_uid_root_fd
        && match status_source {
            StatusSource::Prefetched(status) => {
                linux_telemetry::status_is_unprivileged_same_uid(status, current_uid)
            }
            StatusSource::Scratch(status_buf) => {
                read_proc_string(pid, "status", status_buf).is_ok()
                    && linux_telemetry::status_is_unprivileged_same_uid(status_buf, current_uid)
            }
        };
    // Linux 6.2+ reports the number of open descriptors as the directory's
    // size, one `stat` instead of listing every descriptor. Older kernels
    // report 0, which is also what a process with no descriptors shows, so 0
    // falls back to counting only when `fd` is not root-restricted.
    let size = meta.len();
    let count = if size > 0 {
        usize::try_from(size).ok()
    } else if same_uid_root_fd {
        None
    } else {
        std::fs::read_dir(dir).ok().map(Iterator::count)
    };
    (
        count.and_then(|c| u32::try_from(c).ok()),
        unprivileged_non_dumpable,
    )
}

#[cfg(test)]
fn fd_count(pid: u32) -> Option<u32> {
    let mut buf = String::new();
    fd_info(pid, None, 0, StatusSource::Scratch(&mut buf)).0
}

fn proc_cmdline(pid: u32) -> Option<String> {
    let bytes = std::fs::read(ProcPath::for_pid(pid, "cmdline")?.as_path()).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let parts: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Command line of one process generation.
///
/// Read once per (pid, start ticks) instead of on every tick. Two honest limits: `execve`
/// keeps the creation ticks, so a process that re-execs itself keeps the command line it was
/// first seen with, and a `setproctitle`/`PR_SET_MM_ARG_START` rewrite is not observed until
/// it exits — Windows makes the same trade. A failed read is negative-cached briefly
/// ([`CMDLINE_NONE_RETRY_TTL`]) so `hidepid` or fork→`exec` races recover quickly without
/// reopening every empty/unreadable PID on every single tick.
fn cached_cmdline(
    cache: &mut HashMap<u32, CmdlineEntry>,
    pid: u32,
    start_ticks: Option<i64>,
    now: Instant,
) -> Option<String> {
    let Some(ticks) = start_ticks else {
        return proc_cmdline(pid);
    };
    if let Some(entry) = cache.get(&pid)
        && entry.start_ticks == ticks
        && (entry.value.is_some() || now.duration_since(entry.sampled_at) < CMDLINE_NONE_RETRY_TTL)
    {
        return entry.value.clone();
    }
    let cmdline = proc_cmdline(pid);
    cache.insert(
        pid,
        CmdlineEntry {
            start_ticks: ticks,
            value: cmdline.clone(),
            sampled_at: now,
        },
    );
    cmdline
}

/// The nice value `set_priority` writes for each class, and the anchors
/// `priority_for_nice` reads back against: one table, so a class that was
/// set always reads back as itself.
const NICE_TABLE: [(PriorityClass, i32); 5] = [
    (PriorityClass::High, -5),
    (PriorityClass::AboveNormal, -2),
    (PriorityClass::Normal, 0),
    (PriorityClass::BelowNormal, 5),
    (PriorityClass::Low, 10),
];

/// Nice value for a requested class. Nice has no realtime level, so Realtime
/// lands on High, the same silent downgrade Windows applies to callers that
/// lack the increase-base-priority privilege. `Unknown` is not a target.
fn nice_for_priority(priority: PriorityClass) -> Option<i32> {
    let class = match priority {
        PriorityClass::Realtime => PriorityClass::High,
        other => other,
    };
    NICE_TABLE
        .iter()
        .find(|(c, _)| *c == class)
        .map(|&(_, nice)| nice)
}

/// Class for an observed nice value: the most extreme table entry on the
/// same side of 0 that the value reaches. Values short of every entry on
/// their side (e.g. -1) still read as that side's mildest class, so a
/// raised or lowered process never reads as Normal.
fn priority_for_nice(nice: i32) -> PriorityClass {
    if nice == 0 {
        return PriorityClass::Normal;
    }
    let same_side = || {
        NICE_TABLE
            .iter()
            .filter(move |(_, v)| v.signum() == nice.signum())
    };
    same_side()
        .filter(|(_, v)| v.abs() <= nice.abs())
        .max_by_key(|(_, v)| v.abs())
        .or_else(|| same_side().min_by_key(|(_, v)| v.abs()))
        .map_or(PriorityClass::Unknown, |&(class, _)| class)
}

/// Thread ids of `pid`, leader first. Despite their names,
/// `setpriority(PRIO_PROCESS)` and `sched_setaffinity` act on the single
/// thread whose id they are given on Linux, so a process-wide change has to
/// visit every task. Falls back to the leader alone when the task list
/// cannot be read.
fn process_tids(pid: u32) -> Vec<u32> {
    let tids = std::fs::read_dir(format!("/proc/{pid}/task"))
        .map(|dir| {
            dir.flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    leader_first(pid, tids)
}

fn leader_first(pid: u32, tids: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let mut out = vec![pid];
    out.extend(tids.into_iter().filter(|&tid| tid != pid));
    out
}

/// Applies a per-thread call to every thread in `tids` (leader first). The
/// leader's failure is the process's failure and leaves the other threads
/// untouched. A thread that exited between listing and the call (ESRCH) is
/// not a miss; any other failure is reported so a permission denial can
/// reach the fail-closed elevation policy instead of being hidden.
fn apply_to_threads(
    op: &'static str,
    tids: &[u32],
    mut apply: impl FnMut(u32) -> std::io::Result<()>,
) -> Result<()> {
    let Some((&leader, rest)) = tids.split_first() else {
        return Err(tm_core::TmError::platform(op, "no thread to update"));
    };
    apply(leader).map_err(|error| action_io_error(op, error))?;
    let mut failed = 0usize;
    let mut first_failure = None;
    for &tid in rest {
        match apply(tid) {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {}
            Err(error) => {
                failed += 1;
                first_failure.get_or_insert(error);
            }
        }
    }
    if let Some(error) = first_failure {
        tracing::warn!(
            pid = leader,
            op,
            failed,
            threads = tids.len(),
            "process-wide change did not reach every thread"
        );
        return Err(action_io_error(op, error));
    }
    Ok(())
}

fn action_io_error(context: &'static str, error: std::io::Error) -> tm_core::TmError {
    if error.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(libc::EPERM | libc::EACCES))
    {
        tm_core::TmError::platform(context, format!("permission denied: {error}"))
    } else {
        tm_core::TmError::platform(context, error.to_string())
    }
}

/// Physical core and package counts. Both ids describe static hardware, so the
/// sysfs walk runs once per process; an unreadable tree stays `(0, 0)`.
fn cpu_topology() -> (usize, usize) {
    static TOPOLOGY: OnceLock<(usize, usize)> = OnceLock::new();
    let root = Path::new("/sys/devices/system/cpu");
    *TOPOLOGY.get_or_init(|| linux_telemetry::cpu_topology(root))
}

fn read_u32(path: impl AsRef<Path>) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// One `/sys/devices/system/cpu/cpuN/cache/indexM` entry. Unreadable fields
/// stay `None` so the level's total reads as unknown rather than silently
/// undercounting.
struct CacheIndex {
    level: u32,
    /// "Data", "Instruction" or "Unified".
    kind: Option<String>,
    shared_cpu_list: Option<String>,
    size_kb: Option<u64>,
}

fn read_cache_indexes() -> Vec<CacheIndex> {
    let Ok(cpus) = std::fs::read_dir("/sys/devices/system/cpu") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for cpu in cpus.flatten() {
        let name = cpu.file_name().to_string_lossy().to_string();
        if !name.starts_with("cpu") || !name[3..].chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(indexes) = std::fs::read_dir(cpu.path().join("cache")) else {
            continue;
        };
        for index in indexes.flatten() {
            if !index.file_name().to_string_lossy().starts_with("index") {
                continue;
            }
            let path = index.path();
            let Some(level) = read_u32(path.join("level")) else {
                continue;
            };
            let read = |file: &str| {
                std::fs::read_to_string(path.join(file))
                    .ok()
                    .map(|s| s.trim().to_string())
            };
            out.push(CacheIndex {
                level,
                kind: read("type"),
                shared_cpu_list: read("shared_cpu_list"),
                size_kb: read("size").and_then(|s| parse_cache_size(&s)),
            });
        }
    }
    out
}

/// L1/L2/L3 totals in KB, summing every distinct cache instance the way the
/// Windows collector totals each cache it enumerates. sysfs lists a cache
/// once per logical CPU that shares it, so an instance is identified by
/// (level, type, shared_cpu_list): SMT siblings collapse onto one core cache
/// while L1d and L1i, which share a CPU list, stay separate. A level with an
/// unreadable instance reports 0 (unknown).
fn cache_totals_kb(indexes: &[CacheIndex]) -> [u64; 3] {
    let mut seen = HashSet::new();
    let mut totals = [Some(0u64); 3];
    for index in indexes {
        let Some(total) = (index.level as usize)
            .checked_sub(1)
            .and_then(|i| totals.get_mut(i))
        else {
            continue;
        };
        match (&index.kind, &index.shared_cpu_list, index.size_kb) {
            (Some(kind), Some(shared), Some(size)) => {
                if seen.insert((index.level, kind.as_str(), shared.as_str())) {
                    *total = total.map(|t| t.saturating_add(size));
                }
            }
            _ => *total = None,
        }
    }
    totals.map(|t| t.unwrap_or(0))
}

fn parse_cache_size(text: &str) -> Option<u64> {
    let t = text.trim().to_ascii_lowercase();
    if let Some(num) = t.strip_suffix('k') {
        num.trim().parse().ok()
    } else if let Some(num) = t.strip_suffix('m') {
        num.trim().parse::<u64>().ok().map(|n| n * 1024)
    } else {
        None
    }
}

/// VT-x/AMD-V state; the CPU flags are static, so `/proc/cpuinfo` is read once.
fn cpu_virtualization() -> &'static str {
    static STATE: OnceLock<&'static str> = OnceLock::new();
    STATE.get_or_init(|| {
        std::fs::read_to_string("/proc/cpuinfo")
            .map(|text| linux_telemetry::virtualization_from_cpuinfo(&text))
            .unwrap_or("Unknown")
    })
}

/// Highest published base clock in MHz (see
/// [`linux_telemetry::base_frequency_mhz`]). The base clock describes static
/// hardware, so it is derived once; 0 (unknown) when the kernel publishes none.
fn base_freq_from_cpufreq() -> f32 {
    static BASE_MHZ: OnceLock<f32> = OnceLock::new();
    let root = Path::new("/sys/devices/system/cpu");
    *BASE_MHZ.get_or_init(|| linux_telemetry::base_frequency_mhz(root))
}

/// Kernel block device name for a mount source, as /proc/diskstats lists
/// it. LVM/LUKS volumes mount as `/dev/mapper/<name>` symlinks to
/// `/dev/dm-N`, and diskstats only knows `dm-N`, so resolve links first.
fn block_device_name(dev: &str) -> String {
    let resolved = std::fs::canonicalize(dev).ok();
    resolved
        .as_deref()
        .unwrap_or(Path::new(dev))
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| dev.to_string())
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|h| h.trim().to_string())
        .unwrap_or_else(|_| std::env::var("HOSTNAME").unwrap_or_default())
}

fn boot_clock_ms() -> Option<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out-pointer for `clock_gettime(CLOCK_BOOTTIME)`.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    if rc == 0 && ts.tv_sec >= 0 && ts.tv_nsec >= 0 {
        let secs = u64::try_from(ts.tv_sec).ok()?;
        let nsec = u64::try_from(ts.tv_nsec).ok()?;
        Some(secs.saturating_mul(1_000).saturating_add(nsec / 1_000_000))
    } else {
        None
    }
}

fn now_ms() -> u64 {
    static ANCHOR: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    let anchor = *ANCHOR.get_or_init(|| {
        let boot = boot_clock_ms()?;
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| (d.as_millis() as u64).max(1));
        Some((epoch, boot))
    });
    if let Some((epoch_ms, start_boot_ms)) = anchor
        && let Some(now_boot_ms) = boot_clock_ms()
    {
        return epoch_ms.saturating_add(now_boot_ms.saturating_sub(start_boot_ms));
    }
    tm_core::monotonic_epoch_ms()
}

/// System-wide open file handles: allocated `struct file`s (every fd,
/// socket and pipe) from /proc/sys/fs/file-nr, the Linux analog of the
/// Windows handle total. The model has no "unknown" for this counter, so an
/// unreadable file still yields 0.
fn open_file_handles() -> usize {
    std::fs::read_to_string("/proc/sys/fs/file-nr")
        .ok()
        .and_then(|text| parse_file_nr(&text))
        .unwrap_or(0)
}

/// First field of file-nr ("allocated  free  max").
fn parse_file_nr(text: &str) -> Option<usize> {
    text.split_whitespace().next()?.parse().ok()
}

// ------------------------------------------------------------------ actions

pub struct LinuxActions {
    /// Sampler used only when no broker answers: the GUI's own token can
    /// sample the processes the kernel already lets it inspect.
    code_samples: code_samples::LinuxCodeSamples,
}

impl PlatformActions for LinuxActions {
    fn capabilities(&self) -> Capabilities {
        // The process read/action flags describe surfaces this backend
        // delivers with the user's own token through procfs and syscalls, and
        // for other users' processes through the broker when it is installed.
        // They stay independent of the broker's presence on purpose: a missing
        // service must neither blank a tab nor disable an action the direct
        // path still delivers, and no flag here promises something no path can
        // carry (module unloading, a whole-machine network view).
        let (services, sessions) = systemd_surfaces();
        Capabilities {
            services_list: services,
            services_control: services,
            open_services_app: false,
            startup_toggle: true,
            end_process_tree: true,
            users_sessions: sessions,
            user_disconnect: false,
            manage_user_accounts: false,
            end_process: true,
            force_kill: true,
            // Wayland gives a client no handle to another client's window.
            switch_to_window: false,
            suspend_resume: true,
            set_priority: true,
            set_affinity: true,
            efficiency_mode: true,
            run_new_task: true,
            run_elevated: false,
            // TCP throughput per process through `sock_diag` (UDP is not
            // attributable without tracing; see `linux_net_accounting`).
            per_process_network: true,
            process_modules: true,
            process_threads: true,
            process_connections: true,
            process_file_io: true,
            // `perf_event_open` gives real instruction-pointer samples. It is
            // a platform capability either way: the kernel's own
            // `kernel.perf_event_paranoid` decides who may ask, and the service
            // holds CAP_PERFMON. A refusal is reported as an error naming that
            // knob, not as an empty column.
            code_samples: true,
            unload_module: false,
            start_with_system: autostart::supported(),
            elevation_status: true,
            relaunch_elevated: false,
            start_elevated: false,
        }
    }

    fn list_services(&self) -> Result<Vec<ServiceInfo>> {
        services::list_systemd_units()
    }
    fn control_service(&self, name: &str, action: ServiceAction) -> Result<()> {
        let direct = services::control_unit_direct(name, action);
        if direct.is_ok() {
            return direct;
        }
        // Only a real authorization failure is worth asking anyone else: a
        // missing unit or a broken systemctl must not become a prompt.
        if !direct
            .as_ref()
            .err()
            .is_some_and(polkit::is_permission_denied)
        {
            return direct;
        }
        let request = Request::Action {
            action: ActionRequest::Service {
                unit: name.to_string(),
                verb: service_verb(action),
            },
        };
        match client::request(&request) {
            // The broker runs as root, so its answer is the privileged one.
            Ok(Response::Done) => Ok(()),
            Ok(other) => Err(unexpected_response(request.label(), &other)),
            // No broker installed or answering: today's Polkit path, unchanged.
            Err(error) if error.may_fall_back() => polkit::direct_or_elevated(
                direct,
                PrivilegedAction::Service {
                    unit: name.to_string(),
                    action,
                },
            ),
            // Root itself declined. A Polkit prompt would only ask the user to
            // repeat what the privileged path already refused.
            Err(error) => Err(client_error(request.label(), &error)),
        }
    }
    fn list_startup(&self) -> Result<Vec<StartupItem>> {
        Ok(startup::list_autostart())
    }
    fn set_startup_enabled(&self, item_id: &str, _location: &str, enabled: bool) -> Result<()> {
        startup::set_enabled(item_id, enabled)
    }
    fn list_user_sessions(&self) -> Result<Vec<UserSession>> {
        sessions::list_sessions()
    }
    fn set_start_with_system(&self, enabled: bool, start_minimized: bool) -> Result<()> {
        // `start_minimized` becomes `--minimized-to-tray` in the entry's Exec.
        // That is safe where the icon cannot exist: the GUI hides itself only
        // once an icon really is registered and shows the window otherwise, so a
        // session that cannot hide behind a tray still starts visibly.
        autostart::set_enabled_for_start(enabled, start_minimized)
    }

    fn kill_single(&self, pid: u32) -> Result<()> {
        self.kill_process(pid, linux_proc_start_ticks(pid), false)
    }

    fn suspend_process(&self, pid: u32, suspend: bool) -> Result<()> {
        self.suspend_process_checked(pid, linux_proc_start_ticks(pid), suspend)
    }

    fn set_priority(&self, pid: u32, priority: PriorityClass) -> Result<()> {
        self.set_priority_checked(pid, linux_proc_start_ticks(pid), priority)
    }

    fn get_affinity_mask(&self, pid: u32) -> Result<u64> {
        self.get_affinity_mask_checked(pid, linux_proc_start_ticks(pid))
    }

    fn set_affinity_mask(&self, pid: u32, mask: u64) -> Result<()> {
        self.set_affinity_mask_checked(pid, linux_proc_start_ticks(pid), mask)
    }

    fn kill_process(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        tree: bool,
    ) -> Result<()> {
        kill_process_mode(
            pid,
            expected_start_epoch_s,
            tree,
            process_tree::KillMode::Graceful,
        )
    }
    fn terminate_process_forced(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        tree: bool,
    ) -> Result<()> {
        kill_process_mode(
            pid,
            expected_start_epoch_s,
            tree,
            process_tree::KillMode::Force,
        )
    }
    fn suspend_process_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        suspend: bool,
    ) -> Result<()> {
        validate_mutation_target(pid)?;
        let signal = if suspend {
            libc::SIGSTOP
        } else {
            libc::SIGCONT
        };
        let direct = send_signal_checked(pid, expected_start_epoch_s, signal);
        if let Some(result) = brokered_action(&direct, expected_start_epoch_s, |start_ticks| {
            if suspend {
                ActionRequest::Suspend { pid, start_ticks }
            } else {
                ActionRequest::Resume { pid, start_ticks }
            }
        }) {
            return result;
        }
        match (expected_start_epoch_s, suspend) {
            (Some(start_ticks), true) => {
                polkit::direct_or_elevated(direct, PrivilegedAction::Suspend { pid, start_ticks })
            }
            (Some(start_ticks), false) => {
                polkit::direct_or_elevated(direct, PrivilegedAction::Resume { pid, start_ticks })
            }
            (None, _) => direct,
        }
    }
    fn set_priority_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        priority: PriorityClass,
    ) -> Result<()> {
        validate_mutation_target(pid)?;
        let direct = set_priority_direct(pid, expected_start_epoch_s, priority);
        if let Some(result) = brokered_action(&direct, expected_start_epoch_s, |start_ticks| {
            ActionRequest::SetPriority {
                pid,
                start_ticks,
                priority,
            }
        }) {
            return result;
        }
        match expected_start_epoch_s {
            Some(start_ticks) => polkit::direct_or_elevated(
                direct,
                PrivilegedAction::SetPriority {
                    pid,
                    start_ticks,
                    priority,
                },
            ),
            None => direct,
        }
    }
    fn get_affinity_mask_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<u64> {
        verify_process_identity(pid, expected_start_epoch_s)?;
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(pid as i32, std::mem::size_of::<libc::cpu_set_t>(), &mut set)
                != 0
            {
                return Err(action_io_error(
                    "sched_getaffinity",
                    std::io::Error::last_os_error(),
                ));
            }
            let mut mask = 0u64;
            for cpu in 0usize..64 {
                if libc::CPU_ISSET(cpu, &set) {
                    mask |= 1 << cpu;
                }
            }
            Ok(mask)
        }
    }
    fn system_affinity_mask(&self) -> Result<u64> {
        self.get_affinity_mask(std::process::id())
    }
    fn set_affinity_mask_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        mask: u64,
    ) -> Result<()> {
        validate_mutation_target(pid)?;
        let direct = set_affinity_direct(pid, expected_start_epoch_s, mask);
        if let Some(result) = brokered_action(&direct, expected_start_epoch_s, |start_ticks| {
            ActionRequest::SetAffinity {
                pid,
                start_ticks,
                mask,
            }
        }) {
            return result;
        }
        match expected_start_epoch_s {
            Some(start_ticks) => polkit::direct_or_elevated(
                direct,
                PrivilegedAction::SetAffinity {
                    pid,
                    start_ticks,
                    mask,
                },
            ),
            None => direct,
        }
    }

    fn set_efficiency_mode_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        on: bool,
    ) -> Result<()> {
        validate_mutation_target(pid)?;
        let direct = set_efficiency_mode_direct(pid, expected_start_epoch_s, on);
        if let Some(result) = brokered_action(&direct, expected_start_epoch_s, |start_ticks| {
            ActionRequest::SetEfficiencyMode {
                pid,
                start_ticks,
                enabled: on,
            }
        }) {
            return result;
        }
        direct
    }

    fn run_new_task(&self, command_line: &str, elevate: bool) -> Result<()> {
        polkit::run_new_task(command_line, elevate)
    }

    // Deliberately no `run_new_task_probe` override: that contract is
    // non-launching on Linux. The Run dialog uses `run_new_task` above.
    fn is_elevated(&self) -> bool {
        polkit::is_elevated()
    }

    fn relaunch_elevated(&self) -> Result<()> {
        polkit::relaunch_elevated()
    }

    fn create_dump_file_with_progress(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
        path: &std::path::Path,
        dump_type: tm_core::model::DumpType,
        progress: Option<std::sync::Arc<tm_core::model::DumpProgressTracker>>,
    ) -> Result<()> {
        use std::os::fd::AsFd as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        validate_mutation_target(pid)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| tm_core::TmError::platform("create dump file", error.to_string()))?;

        let cb = |written: u64, _total: u64| {
            if let Some(tracker) = &progress {
                tracker.set_bytes_written(written);
            }
        };
        let direct = process_dump::write_core_dump(
            pid,
            expected_start_epoch_s,
            None,
            dump_type,
            &mut file,
            progress.as_ref().map(|_| &cb as &dyn Fn(u64, u64)),
        );
        if may_escalate(&direct, expected_start_epoch_s)
            && let Some(start_ticks) = expected_start_epoch_s
            && manifest_installed()
        {
            let wire_dump_type = match dump_type {
                tm_core::model::DumpType::Minimal => {
                    crate::linux_core_service::WireDumpType::Minimal
                }
                tm_core::model::DumpType::Limited => {
                    crate::linux_core_service::WireDumpType::Limited
                }
                tm_core::model::DumpType::Normal => crate::linux_core_service::WireDumpType::Normal,
                tm_core::model::DumpType::Full => crate::linux_core_service::WireDumpType::Full,
            };
            let req = crate::linux_core_service::Request::CreateProcessDump {
                pid,
                start_ticks,
                dump_type: wire_dump_type,
            };
            let res = match client::request_with_fd(&req, file.as_fd()) {
                Ok(Response::Done) => Ok(()),
                Ok(other) => Err(unexpected_response(req.label(), &other)),
                Err(error) if error.may_fall_back() => direct,
                Err(error) => Err(client_error(req.label(), &error)),
            };
            if res.is_err() {
                drop(file);
                let _ = std::fs::remove_file(path);
            }
            return res;
        }
        if direct.is_err() {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
        direct
    }

    fn core_service_state(&self) -> CoreServiceState {
        // Both inputs are cheap: the manifest is one `stat`, and `status()` is a
        // cache read that refreshes on its own thread, so this cannot block the
        // render path it is called from.
        let installed = manifest_installed();
        // A manifest-less machine has nothing to ask, so the probe is skipped
        // entirely; the manifest alone already decides the state.
        let probe = if installed {
            client::status()
        } else {
            StatusProbe::Pending
        };
        core_service_state(installed, probe)
    }

    fn open_file_location(&self, path: &str) -> Result<()> {
        shell::open_file_location(path)
    }

    fn open_properties(&self, path: &str) -> Result<()> {
        shell::open_properties(path)
    }

    fn open_url(&self, url: &str) -> Result<()> {
        shell::open_url(url)
    }

    fn list_process_modules(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<Vec<ProcessModule>> {
        let before = process_start_for_read(pid, expected_start_epoch_s)?;
        match process_modules::list_process_modules(pid) {
            Ok(modules) => {
                ensure_process_generation(pid, before)?;
                Ok(modules)
            }
            // `/proc/<pid>/maps` is readable only by the process' own user, so
            // another user's process is exactly the case the broker answers.
            Err(direct_error) if polkit::is_permission_denied(&direct_error) => {
                let request = Request::ProcessModules {
                    pid,
                    start_ticks: before,
                };
                let modules = brokered_read(&request, direct_error, |response| match response {
                    Response::Modules(wire) => Ok(wire.into_iter().map(module_from_wire).collect()),
                    other => Err(other),
                })?;
                // The service re-checked the generation inside the request; our
                // own bracket then proves the answer still describes the process
                // this read asked about.
                ensure_process_generation(pid, before)?;
                Ok(modules)
            }
            Err(error) => Err(error),
        }
    }

    /// Drain one sampled-code window for the exact process shown by a Modules
    /// page.
    ///
    /// The root service samples, because `perf_event_open` needs CAP_PERFMON
    /// for another user's process and for the default
    /// `kernel.perf_event_paranoid=4` even for one's own. Without a broker the
    /// GUI tries its own token, which the kernel permits only where it already
    /// allows inspection; either refusal is returned with its real reason
    /// rather than collapsed into "no samples".
    fn process_module_code_samples(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<Option<ProcessModuleCodeWindow>> {
        let Some(start_ticks) = expected_start_epoch_s.filter(|value| *value > 0) else {
            return Err(tm_core::TmError::platform(
                "module code samples",
                "a valid sampled process creation time is required",
            ));
        };
        let before = process_start_for_read(pid, Some(start_ticks))?;
        let request = Request::ProcessCodeSamples { pid, start_ticks };
        match client::request(&request) {
            Ok(Response::CodeSamples(window)) => {
                ensure_process_generation(pid, before)?;
                Ok(window.map(|window| code_window_from_wire(*window)))
            }
            Ok(other) => Err(unexpected_response(request.label(), &other)),
            Err(ClientError::Unavailable(_)) => {
                let modules = process_modules::list_process_modules(pid)?;
                let window = self
                    .code_samples
                    .drain(pid, start_ticks.max(0) as u64, &modules)?;
                ensure_process_generation(pid, before)?;
                Ok(Some(window))
            }
            Err(error) => Err(client_error(request.label(), &error)),
        }
    }

    fn list_process_threads(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<ProcessThreads> {
        let before = process_start_for_read(pid, expected_start_epoch_s)?;
        match process_threads::list_process_threads(pid, Some(before)) {
            Ok(threads) => {
                ensure_process_generation(pid, before)?;
                Ok(threads)
            }
            Err(direct_error) if polkit::is_permission_denied(&direct_error) => {
                let request = Request::ProcessThreads {
                    pid,
                    start_ticks: before,
                };
                let threads = brokered_read(&request, direct_error, |response| match response {
                    Response::Threads(wire) => Ok(threads_from_wire(wire)),
                    other => Err(other),
                })?;
                ensure_process_generation(pid, before)?;
                Ok(threads)
            }
            Err(error) => Err(error),
        }
    }

    fn list_process_connections(&self, pid: u32) -> Result<Vec<ProcessConnection>> {
        let before = process_start_for_read(pid, None)?;
        match process_connections::list_process_connections(pid) {
            Ok(connections) => {
                ensure_process_generation(pid, before)?;
                Ok(connections)
            }
            Err(direct_error) if polkit::is_permission_denied(&direct_error) => {
                // The connection table carries no creation time, so the sampled
                // generation travels with the request and is closed again below.
                let request = Request::ProcessConnections {
                    pid,
                    start_ticks: before,
                };
                let mapping = brokered_read(&request, direct_error, |response| match response {
                    Response::Connections(wire) => Ok(connections_from_wire(wire)),
                    other => Err(other),
                })?;
                if !mapping.unparsable.is_empty() && broker_diagnostic_allowed() {
                    // Dropping the row keeps the rest of the answer usable, but
                    // a defect must not be invisible: name the endpoint.
                    tracing::debug!(
                        pid,
                        dropped = mapping.unparsable.len(),
                        first = mapping.unparsable.first().map(String::as_str),
                        "core service answered endpoints this build cannot parse"
                    );
                }
                ensure_process_generation(pid, before)?;
                Ok(mapping.connections)
            }
            Err(error) => Err(error),
        }
    }

    fn backend_name(&self) -> &'static str {
        "linux"
    }

    fn process_icon_rgba(&self, exe_path: &str) -> Option<(u32, u32, Vec<u8>)> {
        // Adhere to the desktop's icon theme: resolve the exe through its
        // .desktop entry into the current icon theme (XDG spec), exactly what
        // the shell shows for the app.
        crate::xdg_icons::process_icon_rgba(exe_path)
    }

    fn default_app_icon_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        // Rows without an icon of their own (kernel threads, an app with no
        // desktop entry) keep the same theme: the standard executable icon.
        crate::xdg_icons::default_app_icon_rgba()
    }

    fn sync_file_io_tracking(&self, mode: tm_core::settings::FileIoTrackingMode) {
        let action = crate::linux_core_bridge::file_io_tracking_action_for(mode);
        let req = Request::SyncFileIoTracking { action };
        if let Err(error) = client::request(&req)
            && !error.may_fall_back()
        {
            tracing::debug!(%error, "linux core service rejected sync_file_io_tracking");
        }
    }

    fn release_file_io_tracking_lease(&self) {
        let req = Request::SyncFileIoTracking {
            action: crate::linux_core_service::WireFileIoTrackingAction::ReleaseLease,
        };
        let _ = client::request(&req);
    }

    fn list_process_file_io(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<crate::actions::ProcessFileIoSnapshot> {
        let before = process_start_for_read(pid, expected_start_epoch_s)?;
        // Ask the broker first whenever it is running: it hosts the root eBPF
        // per-file tracer, so even processes whose `/proc/<pid>/fd` is readable
        // under the GUI's own token get measured per-file read/write totals.
        let request = Request::ProcessFileIo {
            pid,
            start_ticks: before,
        };
        let brokered = match client::request(&request) {
            Ok(Response::FileIo(wire)) => Some(file_io_from_wire(*wire)),
            Ok(other) => return Err(unexpected_response(request.label(), &other)),
            Err(error) if error.may_fall_back() => None,
            Err(error) => return Err(client_error(request.label(), &error)),
        };
        if let Some(snapshot) = brokered {
            // The request pins the sampled generation, and closing our own
            // bracket proves the answer still describes the target process.
            ensure_process_generation(pid, before)?;
            if snapshot.accounting.counter_read_bytes.is_some()
                && snapshot.accounting.counter_write_bytes.is_some()
            {
                return Ok(snapshot);
            }
            return Ok(match process_io::list_process_file_io(pid, Some(before)) {
                Ok(read) => merge_file_io(snapshot, &read.snapshot),
                Err(_) => snapshot,
            });
        }
        process_io::list_process_file_io(pid, Some(before)).map(|read| read.snapshot)
    }

    fn process_evidence_checked(
        &self,
        pid: u32,
        expected_start_epoch_s: Option<i64>,
    ) -> Result<crate::linux_core_service::ProcessEvidence> {
        let before = process_start_for_read(pid, expected_start_epoch_s)?;
        let collect = || process_evidence::collect_evidence(pid, Some(before));
        // A withheld working directory already says the local answer would be
        // discarded for the service's, so that collection only runs when there
        // is no service to ask.
        let mut local = None;
        if !process_evidence::withheld_from_this_token(pid) {
            let read = collect();
            let needs_broker = match &read {
                Ok(ev) => ev.cwd.is_none() || ev.namespaces.is_empty() || ev.oom_score.is_none(),
                Err(err) => polkit::is_permission_denied(err),
            };
            if !needs_broker {
                return read;
            }
            local = Some(read);
        }
        let request = Request::ProcessEvidence {
            pid,
            start_ticks: before,
        };
        match client::request(&request) {
            Ok(Response::Evidence(ev)) => {
                ensure_process_generation(pid, before)?;
                Ok(*ev)
            }
            Ok(other) => Err(unexpected_response(request.label(), &other)),
            Err(ClientError::Unavailable(_)) => local.unwrap_or_else(collect),
            Err(error) => Err(client_error(request.label(), &error)),
        }
    }
}

// -------------------------------------------------------- core service bridge
//
// The broker is the only path that can reach another user's or a protected
// process: `/proc/<pid>/maps` is readable only by its owner, `/proc/<pid>/fd`
// and `/proc/<pid>/task` need CAP_SYS_PTRACE for a foreign process, and
// signalling one needs the same. Every call site above therefore keeps the
// direct procfs/syscall attempt first — a direct attempt that worked never pays
// a round trip — and asks the broker only where the kernel answered
// EPERM/EACCES.
//
// Two rules hold everywhere:
//
// - Only a permission failure escalates. A vanished process, a malformed record
//   or an exhausted budget is the same answer under either identity.
// - The broker's answer ends the decision. A refusal is returned with the
//   service's own reason; it never becomes a Polkit prompt or a local retry.

/// Whether a failed direct attempt may be handed to the broker.
///
/// Both conditions are necessary: the kernel refused for lack of privilege, and
/// the caller knows the creation identity the service has to re-check. An
/// action without one could address a recycled pid, so it stays local.
fn may_escalate(direct: &Result<()>, start_ticks: Option<i64>) -> bool {
    start_ticks.is_some()
        && direct
            .as_ref()
            .err()
            .is_some_and(polkit::is_permission_denied)
}

/// End a process (and, for a tree, its descendants) in the requested mode.
///
/// Every path — direct, brokered, elevated — receives the same mode, so an
/// action that failed directly cannot come back gentler from another identity:
/// a forced end stays forced, and a graceful one keeps its escalation.
fn kill_process_mode(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    tree: bool,
    mode: process_tree::KillMode,
) -> Result<()> {
    validate_mutation_target(pid)?;
    let (direct, delivered) =
        process_tree::kill_process_with_delivery(pid, expected_start_epoch_s, tree, mode);
    // The broker is the only path that can signal another user's process,
    // and it re-reads the creation ticks itself. The tree case is included:
    // the service walks the descendants as root, which a portable,
    // user-writable GUI image can never do safely.
    //
    // A walk that already signalled something is NOT retried: it exits part
    // way through (`Ok` for one descendant, EPERM for the next), and asking
    // the service to signal the whole tree again would deliver a second
    // SIGTERM to the part that is left standing.
    if !delivered
        && let Some(result) = brokered_action(&direct, expected_start_epoch_s, |start_ticks| {
            ActionRequest::Kill {
                pid,
                start_ticks,
                tree,
                force: mode.is_force(),
            }
        })
    {
        return result;
    }
    match (expected_start_epoch_s, tree) {
        (Some(start_ticks), false) => polkit::direct_or_elevated(
            direct,
            PrivilegedAction::Kill {
                pid,
                start_ticks,
                force: mode.is_force(),
            },
        ),
        // Portable builds cannot safely execute their user-writable image
        // as root to reproduce the tree walk. Preserve the direct
        // identity-checked result instead of killing only the root.
        _ => direct,
    }
}

/// Ask the broker for an action the direct attempt could not perform.
///
/// `None` means "continue with the pre-service path": no other identity would
/// change the outcome, or no broker is installed and answering. `Some(result)`
/// is final — the service either did it or gave its reason, and a reason must
/// never degrade into a second privileged attempt.
///
/// The caller decides whether a *partial* attempt may be retried: suspend,
/// resume, priority and affinity write absolute values, so re-applying one
/// cannot be observed twice, while a kill is gated on
/// [`process_tree::kill_process_with_delivery`] reporting that nothing was
/// delivered.
fn brokered_action(
    direct: &Result<()>,
    start_ticks: Option<i64>,
    action: impl FnOnce(i64) -> ActionRequest,
) -> Option<Result<()>> {
    if !may_escalate(direct, start_ticks) {
        return None;
    }
    // `start_ticks` is known here; `?` is the compiler's proof of it.
    let start_ticks = start_ticks?;
    let request = Request::Action {
        action: action(start_ticks),
    };
    match client::request(&request) {
        Ok(Response::Done) => Some(Ok(())),
        Ok(other) => Some(Err(unexpected_response(request.label(), &other))),
        // The broker never answered, so the caller's own path may still deliver
        // the operation the way it did before this service existed.
        Err(error) if error.may_fall_back() => None,
        // The context is the verb that failed, not a generic label.
        Err(error) => Some(Err(client_error(request.label(), &error))),
    }
}

/// Ask the broker for a per-process read the kernel refused.
///
/// A broker that never answered leaves the direct reason in place: it is the
/// honest one for this token, and the broker's absence is not a measurement. A
/// broker answer ends the decision — a refusal names itself instead of looking
/// like an empty result.
fn brokered_read<T>(
    request: &Request,
    direct_error: tm_core::TmError,
    decode: impl FnOnce(Response) -> std::result::Result<T, Response>,
) -> Result<T> {
    match client::request(request) {
        Ok(response) => match decode(response) {
            Ok(value) => Ok(value),
            Err(unexpected) => Err(unexpected_response(request.label(), &unexpected)),
        },
        Err(ClientError::Unavailable(_)) => Err(direct_error),
        Err(error) => Err(client_error(request.label(), &error)),
    }
}

fn unexpected_response(context: &'static str, response: &Response) -> tm_core::TmError {
    tm_core::TmError::platform(
        context,
        format!(
            "the core service answered with an unexpected {} payload",
            response_label(response)
        ),
    )
}

/// Whether a broker diagnostic may be logged now.
///
/// A per-process tab can ask several times per second and a defective answer
/// repeats identically, so one line per window is enough to diagnose it without
/// filling the log.
fn broker_diagnostic_allowed() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    const WINDOW_MS: u64 = 30_000;
    static START: OnceLock<Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(0);

    let now = START
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX - 1)) as u64
        + 1;
    let mut previous = LAST_MS.load(Ordering::Relaxed);
    loop {
        if previous != 0 && now.saturating_sub(previous) < WINDOW_MS {
            return false;
        }
        match LAST_MS.compare_exchange_weak(previous, now, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(actual) => previous = actual,
        }
    }
}

/// Whether the installer wrote the protected manifest. Its absence is the only
/// proof this machine has no core service; the socket alone could be stale.
fn manifest_installed() -> bool {
    std::fs::metadata(MANIFEST_PATH).is_ok()
}

fn set_priority_direct(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    priority: PriorityClass,
) -> Result<()> {
    verify_process_identity(pid, expected_start_epoch_s)?;
    let Some(nice) = nice_for_priority(priority) else {
        return Err(tm_core::TmError::platform(
            "setpriority",
            "an explicit priority class is required",
        ));
    };
    let tids = process_tids(pid);
    verify_process_identity(pid, expected_start_epoch_s)?;
    apply_to_threads("setpriority", &tids, |tid| {
        let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, nice) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

fn set_affinity_direct(pid: u32, expected_start_epoch_s: Option<i64>, mask: u64) -> Result<()> {
    verify_process_identity(pid, expected_start_epoch_s)?;
    let set = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        for cpu in 0usize..64 {
            if mask & (1u64 << cpu) != 0 {
                libc::CPU_SET(cpu, &mut set);
            }
        }
        set
    };
    let tids = process_tids(pid);
    verify_process_identity(pid, expected_start_epoch_s)?;
    apply_to_threads("sched_setaffinity", &tids, |tid| {
        let rc = unsafe {
            libc::sched_setaffinity(
                tid as libc::pid_t,
                std::mem::size_of::<libc::cpu_set_t>(),
                &set,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

pub(super) fn set_efficiency_mode_direct(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    enabled: bool,
) -> Result<()> {
    verify_process_identity(pid, expected_start_epoch_s)?;
    let policy = if enabled {
        libc::SCHED_IDLE
    } else {
        libc::SCHED_OTHER
    };
    // The kernel's own `struct sched_param`: the priority and nothing else.
    let sched_priority: libc::c_int = 0;
    // `IOPRIO_WHO_PROCESS = 1`, `IOPRIO_CLASS_IDLE = 3` (encoded as `3 << 13`),
    // `0` resets to `IOPRIO_CLASS_NONE`.
    let ioprio: libc::c_long = if enabled { 3 << 13 } else { 0 };
    let tids = process_tids(pid);
    verify_process_identity(pid, expected_start_epoch_s)?;
    apply_to_threads("sched_setscheduler", &tids, |tid| {
        // The system call itself: musl's `sched_setscheduler` only ever returns
        // ENOSYS, which left the static build without efficiency mode.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_sched_setscheduler,
                tid as libc::c_long,
                policy as libc::c_long,
                &raw const sched_priority,
            )
        };
        if rc == 0 {
            // I/O priority is best-effort alongside the CPU scheduling policy.
            let _ = unsafe {
                libc::syscall(
                    libc::SYS_ioprio_set,
                    1 as libc::c_long,
                    tid as libc::c_long,
                    ioprio,
                )
            };
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

fn send_signal(pid: u32, sig: i32) -> Result<()> {
    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return Err(tm_core::TmError::ProcessNotFound { pid });
    };
    let rc = unsafe { libc::kill(pid_t, sig) };
    if rc == 0 {
        Ok(())
    } else {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Err(tm_core::TmError::ProcessNotFound { pid })
        } else {
            Err(action_io_error("kill", error))
        }
    }
}

fn validate_mutation_target(pid: u32) -> Result<()> {
    if pid <= 1 || pid == std::process::id() {
        return Err(tm_core::TmError::platform(
            "process mutation",
            format!("pid {pid} is TRusty Task Man itself or the init process"),
        ));
    }
    Ok(())
}

pub(super) fn send_signal_checked(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    sig: i32,
) -> Result<()> {
    if pid == 0 {
        return Err(tm_core::TmError::platform("kill", "system process"));
    }
    let expected = expected_start_epoch_s.ok_or_else(|| {
        tm_core::TmError::platform("kill", "process creation identity unavailable")
    })?;
    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return Err(tm_core::TmError::ProcessNotFound { pid });
    };

    struct OwnedFd(libc::c_int);
    impl Drop for OwnedFd {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.0);
            }
        }
    }

    // Acquire a pidfd first so the kernel object identity is pinned across the
    // /proc/<pid>/stat verification and the signal delivery itself.
    let raw_fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid_t, 0 as libc::c_uint) };
    if raw_fd >= 0 {
        let fd = OwnedFd(raw_fd as libc::c_int);
        verify_process_identity(pid, Some(expected))?;
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.0,
                sig as libc::c_int,
                std::ptr::null::<libc::c_void>(),
                0 as libc::c_uint,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ESRCH) => Err(tm_core::TmError::ProcessNotFound { pid }),
            Some(libc::EPERM | libc::EACCES) => Err(action_io_error("pidfd_send_signal", error)),
            _ => Err(tm_core::TmError::platform(
                "pidfd_send_signal",
                format!("signal {sig} failed"),
            )),
        };
    }

    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => Err(tm_core::TmError::ProcessNotFound { pid }),
        // Old kernels (< 5.1) or restrictive seccomp profiles may block pidfd_open:
        // verify start time against /proc before falling back to kill(2).
        Some(libc::ENOSYS | libc::EPERM | libc::EACCES) => {
            verify_process_identity(pid, Some(expected))?;
            send_signal(pid, sig)
        }
        other => Err(tm_core::TmError::platform(
            "pidfd_open",
            format!("pidfd_open failed: {other:?}"),
        )),
    }
}

fn parse_proc_stat_btime(proc_stat: &str) -> Option<u64> {
    for line in proc_stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.split_ascii_whitespace().next()?.parse().ok();
        }
    }
    None
}

fn parse_proc_stat_starttime(pid_stat: &[u8]) -> Option<i64> {
    // Field 2 (comm) can contain spaces, right parentheses and non-UTF-8 bytes.
    let after_comm = pid_stat.iter().rposition(|&byte| byte == b')')? + 1;
    let ticks = pid_stat[after_comm..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .nth(19)?;
    std::str::from_utf8(ticks).ok()?.parse().ok()
}

/// True when `/proc/<pid>/stat` field 9 (`flags`) carries `PF_KTHREAD` (`0x00200000`).
#[cfg(test)]
fn parse_proc_stat_is_kthread(pid_stat: &[u8]) -> bool {
    const PF_KTHREAD: u64 = 0x0020_0000;
    let Some(after_comm) = pid_stat
        .iter()
        .rposition(|&byte| byte == b')')
        .map(|i| i + 1)
    else {
        return false;
    };
    let Some(flags) = pid_stat[after_comm..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .nth(6)
    else {
        return false;
    };
    std::str::from_utf8(flags)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .is_some_and(|f| (f & PF_KTHREAD) != 0)
}

fn linux_start_timestamp(btime_s: u64, ticks_since_boot: i64, clk_tck: u64) -> Option<i64> {
    if btime_s == 0 || clk_tck == 0 {
        return None;
    }
    let ticks_per_sec = i128::from(HIGH_RES_TICKS_PER_SECOND);
    let boot_ticks = i128::from(btime_s) * ticks_per_sec;
    let offset_ticks = i128::from(ticks_since_boot) * ticks_per_sec / i128::from(clk_tck);
    i64::try_from(boot_ticks + offset_ticks).ok()
}

fn linux_proc_start_ticks_into(pid: u32, buf: &mut Vec<u8>) -> Option<i64> {
    read_proc_bytes(pid, "stat", buf)?;
    parse_proc_stat_starttime(buf)
}

fn linux_proc_start_ticks(pid: u32) -> Option<i64> {
    let mut buf = Vec::with_capacity(512);
    linux_proc_start_ticks_into(pid, &mut buf)
}

fn read_proc_start_ticks(pid: u32) -> Result<i64> {
    let path = format!("/proc/{pid}/stat");
    let stat = match std::fs::read(&path) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(tm_core::TmError::ProcessNotFound { pid });
        }
        Err(error) => {
            return Err(tm_core::TmError::platform(
                "read process identity",
                format!("{path}: {error}"),
            ));
        }
    };
    parse_proc_stat_starttime(&stat).ok_or_else(|| {
        tm_core::TmError::platform(
            "read process identity",
            format!("{path}: malformed process record"),
        )
    })
}

fn linux_clk_tck() -> Option<u64> {
    let raw = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(raw).ok().filter(|&hz| hz > 0)
}

fn window_evidence(
    owner_start_ticks: Option<i64>,
    current_start_ticks: Option<i64>,
    coverage: x11_windows::WindowCoverage,
) -> Option<bool> {
    match (owner_start_ticks, current_start_ticks) {
        (Some(owner), Some(current)) if owner == current => Some(true),
        // The owner existed but belongs to another process generation.
        (Some(_), _) => None,
        (None, Some(_)) if coverage == x11_windows::WindowCoverage::Complete => Some(false),
        _ => None,
    }
}

/// Classify with the desktop role this tick actually observed.
///
/// `desktop_role` is `Some` only when the sample bracketed the process's
/// generation, and then it is authoritative even when it is Unknown (an
/// app.slice unit with no graphical evidence, or a cgroup this build cannot
/// read). `None` means nothing was observed — the process appeared after the
/// bracket, or its `/proc/<pid>/stat` read failed — and only then may `classify`
/// take its Unix userspace-name fallback, which keeps a debuting
/// `dbus-daemon`/`systemd` from rendering as Unknown for a tick.
fn classify_collected_process(
    pid: u32,
    name: &str,
    has_window: Option<bool>,
    desktop_role: Option<classify::DesktopRoleEvidence>,
) -> ProcCategory {
    classify::classify(classify::ClassifyInput {
        platform: classify::ProcessPlatform::Unix,
        pid,
        name,
        has_window,
        critical: None,
        windows_owned: None,
        desktop_role,
    })
}

pub(super) fn verify_process_identity(pid: u32, expected_start_ticks: Option<i64>) -> Result<()> {
    let expected = expected_start_ticks.ok_or_else(|| {
        tm_core::TmError::platform(
            "verify process identity",
            "process creation identity unavailable",
        )
    })?;
    if read_proc_start_ticks(pid)? != expected {
        return Err(tm_core::TmError::ProcessNotFound { pid });
    }
    Ok(())
}

/// Read the process generation for a read-only procfs inspection. A supplied
/// sampled token must match exactly; it is a boot-relative start tick on
/// Linux, despite the shared trait's historical parameter name.
fn process_start_for_read(pid: u32, expected_start_ticks: Option<i64>) -> Result<i64> {
    let before = read_proc_start_ticks(pid)?;
    if expected_start_ticks.is_some_and(|expected| expected != before) {
        return Err(tm_core::TmError::ProcessNotFound { pid });
    }
    Ok(before)
}

fn ensure_process_generation(pid: u32, before: i64) -> Result<()> {
    if read_proc_start_ticks(pid)? != before {
        return Err(tm_core::TmError::ProcessNotFound { pid });
    }
    Ok(())
}

pub(super) fn process_start_ticks_optional(pid: u32) -> Option<u64> {
    read_proc_start_ticks(pid)
        .ok()
        .and_then(|ticks| u64::try_from(ticks).ok())
}

pub fn create_collector() -> LinuxCollector {
    let users = sysinfo::Users::new_with_refreshed_list().expect("sysinfo supports this system");
    let uid_names: HashMap<u32, String> = users
        .iter()
        .map(|u| (**u.id(), u.name().to_string()))
        .collect();
    LinuxCollector {
        // Not `System::new_all()`: process enumeration runs directly over
        // `/proc` in one pass; `sysinfo::System` supplies only RAM/swap and
        // the CPU list (fallback core count and frequency probe).
        sys: System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(sysinfo::CpuRefreshKind::nothing())
                .with_memory(MemoryRefreshKind::nothing().with_ram().with_swap()),
        )
        .expect("sysinfo supports this system"),
        disks: Disks::new_with_refreshed_list().expect("sysinfo supports this system"),
        networks: Networks::new_with_refreshed_list().expect("sysinfo supports this system"),
        uid_names,
        page_size: linux_page_size(),
        cpu_stats: cpu_stat::CpuStatSampler::default(),
        process_cpu: process_cpu::ProcessCpuSampler::new(linux_clk_tck()),
        prev_net_totals: HashMap::new(),
        last_tick: None,
        first_tick_done: false,
        demand: TelemetryDemand::core(),
        background: false,
        proc_meta: HashMap::new(),
        cmdlines: HashMap::new(),
        cache_kb: cache_totals_kb(&read_cache_indexes()),
        window_observer: x11_windows::WindowObserver::new(),
        desktop_evidence: desktop_session::DesktopEvidenceCache::new(),
        disk_topology: None,
        process_net: process_net::ProcessNet::default(),
        process_gpu: process_gpu::ProcessGpu::default(),
        private_ws: HashMap::new(),
        status_mem: HashMap::new(),
        activity: HashMap::new(),
        elf_classes: HashMap::new(),
        net_totals: HashMap::new(),
        broker_refused_until: None,
        static_hostname: hostname(),
        static_os_name: System::name().unwrap_or_else(|_| "Linux".into()),
        static_os_version: System::os_version().unwrap_or_default(),
        static_kernel_version: System::kernel_version().unwrap_or_default(),
    }
}

pub fn create_actions() -> LinuxActions {
    LinuxActions {
        code_samples: code_samples::LinuxCodeSamples::new(),
    }
}

/// Whether this Linux process has effective uid 0.
pub fn is_elevated() -> bool {
    polkit::is_elevated()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `capabilities()` runs several times per frame; its filesystem probes must
    /// not.
    #[test]
    fn a_cached_probe_runs_once_per_window() {
        let cache = Mutex::new(None);
        let runs = std::cell::Cell::new(0);
        let probe = || {
            runs.set(runs.get() + 1);
            runs.get()
        };
        let hour = std::time::Duration::from_secs(3600);
        assert_eq!(cached_for(&cache, hour, probe), 1);
        assert_eq!(cached_for(&cache, hour, probe), 1);
        // An expired answer is replaced, not kept.
        assert_eq!(cached_for(&cache, std::time::Duration::ZERO, probe), 2);
        assert_eq!(cached_for(&cache, hour, probe), 2);
    }

    #[test]
    fn process_inspection_capabilities_match_the_read_only_procfs_backend() {
        let capabilities = create_actions().capabilities();
        assert!(capabilities.process_modules);
        assert!(capabilities.process_threads);
        assert!(capabilities.process_connections);
        assert!(capabilities.end_process_tree);
        assert!(!capabilities.unload_module);
        // Instruction-pointer sampling exists on this platform; whether the
        // kernel permits it is a runtime answer, not a capability.
        assert!(capabilities.code_samples);
        assert!(capabilities.run_new_task);
        assert!(!capabilities.run_elevated);
        assert!(capabilities.elevation_status);
        assert!(!capabilities.relaunch_elevated);
        assert!(!capabilities.start_elevated);
        assert_eq!(capabilities.start_with_system, autostart::supported());
        assert!(!capabilities.open_services_app);
        assert!(!capabilities.manage_user_accounts);
    }

    #[test]
    fn elevated_run_is_rejected_before_spawning_anything() {
        let error = create_actions().run_new_task("true", true).unwrap_err();
        assert!(matches!(error, tm_core::TmError::Unsupported(_)));
    }

    #[test]
    fn x11_evidence_requires_identity_and_complete_coverage_for_negatives() {
        use x11_windows::WindowCoverage::{Complete, Partial, Unavailable};
        assert_eq!(window_evidence(Some(7), Some(7), Partial), Some(true));
        assert_eq!(window_evidence(Some(7), Some(8), Complete), None);
        assert_eq!(window_evidence(None, Some(7), Complete), Some(false));
        assert_eq!(window_evidence(None, Some(7), Partial), None);
        assert_eq!(window_evidence(None, Some(7), Unavailable), None);
    }

    #[test]
    fn app_role_survives_partial_or_unavailable_x11_coverage() {
        use x11_windows::WindowCoverage::{Complete, Partial, Unavailable};
        for coverage in [Partial, Unavailable] {
            let has_window = window_evidence(None, Some(7), coverage);
            assert_eq!(has_window, None);
            assert_eq!(
                classify::classify(classify::ClassifyInput {
                    platform: classify::ProcessPlatform::Unix,
                    pid: 3000,
                    name: "gnome-terminal",
                    has_window,
                    critical: None,
                    windows_owned: None,
                    desktop_role: Some(classify::DesktopRoleEvidence::App),
                }),
                ProcCategory::App
            );
        }
        let has_window = window_evidence(None, Some(7), Complete);
        assert_eq!(
            classify::classify(classify::ClassifyInput {
                platform: classify::ProcessPlatform::Unix,
                pid: 3000,
                name: "gnome-terminal",
                has_window,
                critical: None,
                windows_owned: None,
                desktop_role: Some(classify::DesktopRoleEvidence::App),
            }),
            ProcCategory::Background
        );
    }

    #[test]
    fn collector_classifier_preserves_authoritative_unknown_for_userspace_names() {
        let evidence = desktop_session::DesktopEvidence::default();
        assert_eq!(evidence.role, None, "the collector saw no positive role");
        for name in ["systemd", "dbus-daemon"] {
            assert_eq!(
                classify_collected_process(3000, name, None, Some(evidence.role_marker())),
                ProcCategory::Unknown,
                "a bracketed process must pass its authoritative Unknown marker for {name}, not None"
            );
            // The same row before a tick bracketed its generation: nothing was
            // observed, so the Unix userspace-name fallback still decides.
            assert_eq!(
                classify_collected_process(3000, name, None, None),
                ProcCategory::System,
                "an unobserved {name} must not render as Unknown"
            );
        }

        let mut background = desktop_session::DesktopEvidence::default();
        background.role = Some(classify::DesktopRoleEvidence::Background);
        assert_eq!(
            classify_collected_process(1, "systemd", None, Some(background.role_marker())),
            ProcCategory::Background,
            "an explicit user-session role must beat the Unix userspace-name fallback"
        );
    }

    #[test]
    fn desktop_app_roots_are_stable_within_one_scope_and_distinct_between_scopes() {
        let mut first = ProcessEntry::new(100, "app");
        first.category = ProcCategory::App;
        first.boot_start_ticks = Some(10);
        first.app_group = Some("scope-a".into());
        let mut second = ProcessEntry::new(101, "helper");
        second.category = ProcCategory::App;
        second.boot_start_ticks = Some(20);
        second.app_group = Some("scope-a".into());
        let mut other = ProcessEntry::new(200, "other");
        other.category = ProcCategory::App;
        other.boot_start_ticks = Some(30);
        other.app_group = Some("scope-b".into());
        let mut processes = vec![second, other, first];

        mark_desktop_app_roots(&mut processes);

        assert!(processes.iter().any(|p| p.pid == 100 && p.app_root));
        assert!(!processes.iter().any(|p| p.pid == 101 && p.app_root));
        assert!(processes.iter().any(|p| p.pid == 200 && p.app_root));
    }

    #[test]
    fn desktop_app_root_prefers_a_windowed_member_over_an_older_wrapper() {
        let mut wrapper = ProcessEntry::new(100, "wrapper");
        wrapper.category = ProcCategory::App;
        wrapper.boot_start_ticks = Some(10);
        wrapper.app_group = Some("scope-a".into());
        let mut windowed = ProcessEntry::new(101, "windowed-app");
        windowed.category = ProcCategory::App;
        windowed.boot_start_ticks = Some(20);
        windowed.has_window = true;
        windowed.app_group = Some("scope-a".into());
        let mut processes = vec![wrapper, windowed];

        mark_desktop_app_roots(&mut processes);

        assert!(
            !processes[0].app_root,
            "the short-lived wrapper is not the app"
        );
        assert!(
            processes[1].app_root,
            "the positively windowed member is the app"
        );
    }

    #[test]
    fn every_settable_priority_reads_back_as_itself() {
        for class in [
            PriorityClass::High,
            PriorityClass::AboveNormal,
            PriorityClass::Normal,
            PriorityClass::BelowNormal,
            PriorityClass::Low,
        ] {
            let nice = nice_for_priority(class).expect("settable class");
            assert_eq!(priority_for_nice(nice), class, "nice {nice}");
        }
        // Realtime has no nice level: it is written as High and reads so.
        assert_eq!(
            nice_for_priority(PriorityClass::Realtime),
            nice_for_priority(PriorityClass::High)
        );
        assert_eq!(nice_for_priority(PriorityClass::Unknown), None);
    }

    #[test]
    fn nice_between_anchors_rounds_toward_normal_but_never_to_it() {
        assert_eq!(priority_for_nice(-20), PriorityClass::High);
        assert_eq!(priority_for_nice(-4), PriorityClass::AboveNormal);
        assert_eq!(priority_for_nice(-1), PriorityClass::AboveNormal);
        assert_eq!(priority_for_nice(1), PriorityClass::BelowNormal);
        assert_eq!(priority_for_nice(9), PriorityClass::BelowNormal);
        assert_eq!(priority_for_nice(19), PriorityClass::Low);
    }

    #[test]
    fn process_wide_change_visits_every_thread_leader_first() {
        let tids = leader_first(100, [102, 100, 101]);
        assert_eq!(tids, [100, 102, 101]);

        let mut visited = Vec::new();
        let gone = |tid| (tid == 102).then(|| std::io::Error::from_raw_os_error(libc::ESRCH));
        apply_to_threads("test", &tids, |tid| {
            visited.push(tid);
            gone(tid).map_or(Ok(()), Err)
        })
        .expect("a thread that exited mid-change is not a failure");
        assert_eq!(visited, [100, 102, 101]);
    }

    #[test]
    fn leader_failure_fails_the_change_and_spares_other_threads() {
        let mut visited = Vec::new();
        let result = apply_to_threads("test", &[100, 101], |tid| {
            visited.push(tid);
            Err(std::io::Error::from_raw_os_error(libc::EPERM))
        });
        assert!(result.is_err());
        assert_eq!(visited, [100]);
    }

    fn cache(level: u32, kind: &str, shared: &str, size_kb: u64) -> CacheIndex {
        CacheIndex {
            level,
            kind: Some(kind.into()),
            shared_cpu_list: Some(shared.into()),
            size_kb: Some(size_kb),
        }
    }

    /// 8 SMT cores (16 logical CPUs): per-core 32K L1d + 32K L1i and 512K
    /// L2, one 32M L3; each listed under every logical CPU, as sysfs does.
    fn smt_8_core_caches() -> Vec<CacheIndex> {
        let mut out = Vec::new();
        for cpu in 0..16 {
            let core = cpu % 8;
            let siblings = format!("{core},{}", core + 8);
            out.push(cache(1, "Data", &siblings, 32));
            out.push(cache(1, "Instruction", &siblings, 32));
            out.push(cache(2, "Unified", &siblings, 512));
            out.push(cache(3, "Unified", "0-15", 32 * 1024));
        }
        out
    }

    #[test]
    fn cache_totals_sum_every_distinct_instance() {
        assert_eq!(cache_totals_kb(&smt_8_core_caches()), [512, 4096, 32768]);
    }

    #[test]
    fn cache_level_with_unreadable_instance_is_unknown() {
        let mut caches = smt_8_core_caches();
        caches[2].size_kb = None; // one L2 instance
        assert_eq!(cache_totals_kb(&caches), [512, 0, 32768]);
    }

    #[test]
    fn cache_size_parses_sysfs_units() {
        assert_eq!(parse_cache_size("48K\n"), Some(48));
        assert_eq!(parse_cache_size("32M"), Some(32 * 1024));
        assert_eq!(parse_cache_size("garbage"), None);
    }

    #[test]
    fn mapper_mount_resolves_to_kernel_dm_name() {
        let dir = std::env::temp_dir().join(format!("tm-blockdev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mapper")).unwrap();
        std::fs::write(dir.join("dm-3"), b"").unwrap();
        let link = dir.join("mapper/vg-root");
        std::os::unix::fs::symlink("../dm-3", &link).unwrap();
        let name = block_device_name(&link.to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(name, "dm-3");
        assert_eq!(block_device_name("/nonexistent/sda1"), "sda1");
    }

    #[test]
    fn file_nr_first_field_is_the_open_handle_count() {
        assert_eq!(
            parse_file_nr("12345\t0\t9223372036854775807\n"),
            Some(12345)
        );
        assert_eq!(parse_file_nr(""), None);
    }

    #[test]
    fn parses_proc_stat_btime_and_comm_with_parens_and_spaces() {
        let stat = "cpu  1 2 3 4\nbtime 1700000000\n";
        assert_eq!(parse_proc_stat_btime(stat), Some(1_700_000_000));

        let pid_stat =
            b"42 (Web Content (\xff)) S 1 42 42 0 -1 4194304 10 0 2 0 1 0 0 0 20 0 4 0 12345 1000 50";
        assert_eq!(parse_proc_stat_starttime(pid_stat), Some(12_345));

        let ts_a = linux_start_timestamp(1_700_000_000, 12_345, 100).unwrap();
        let ts_b = linux_start_timestamp(1_700_000_000, 12_346, 100).unwrap();
        assert!(ts_a >= tm_core::model::HIGH_RES_EPOCH_THRESHOLD);
        assert!(!tm_core::model::creation_timestamps_match(ts_a, ts_b));
        assert_eq!(
            tm_core::model::epoch_timestamp_to_unix_seconds(ts_a),
            1_700_000_123
        );
    }

    /// A child blocked reading its stdin: a process nothing else in this
    /// test binary touches, whose descriptors and threads hold still.
    fn quiet_child() -> std::process::Child {
        use std::io::{Read as _, Write as _};
        let mut child = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn cat");
        // `spawn` returns at the exec, while the loader still opens and closes
        // libraries. An echoed byte proves that `cat` has got past that.
        let mut byte = [0u8];
        child
            .stdin
            .as_mut()
            .expect("piped stdin")
            .write_all(b"x")
            .expect("write to cat");
        child
            .stdout
            .as_mut()
            .expect("piped stdout")
            .read_exact(&mut byte)
            .expect("cat echoes");
        child
    }

    /// The Handles column counts the process' open descriptors, whether the
    /// kernel reports them as the directory size or they are listed.
    #[test]
    fn descriptor_count_matches_the_descriptor_list() {
        let mut child = quiet_child();
        let pid = child.id();
        let listed = std::fs::read_dir(format!("/proc/{pid}/fd"))
            .expect("child descriptors")
            .count();
        assert!(listed >= 3, "{listed}");
        assert_eq!(fd_count(pid), Some(listed as u32));
        drop(child.stdin.take());
        child.wait().expect("cat exits");
    }

    /// A count is not a listing: another user's process reports its handle
    /// count through `stat` while its descriptors stay unlistable, so the
    /// network column must not treat a known count as socket coverage.
    #[test]
    fn a_known_handle_count_does_not_imply_listable_descriptors() {
        let mut child = quiet_child();
        assert!(descriptors_listable(child.id()));
        drop(child.stdin.take());
        child.wait().expect("cat exits");
        // SAFETY: plain getter.
        if unsafe { libc::geteuid() } != 0 {
            assert!(!descriptors_listable(1));
            assert!(std::fs::read_dir("/proc/1/fd").is_err());
        }
    }

    /// The thread count read from a live stat record matches the kernel's
    /// task list -- the source sysinfo's per-thread walk used to provide.
    #[test]
    fn thread_count_comes_from_the_stat_record() {
        let mut child = quiet_child();
        let pid = child.id();
        let stat = std::fs::read(format!("/proc/{pid}/stat")).expect("stat");
        let listed = std::fs::read_dir(format!("/proc/{pid}/task"))
            .expect("tasks")
            .count();
        assert_eq!(
            linux_telemetry::parse_proc_stat_num_threads(&stat),
            Some(listed as u32)
        );
        drop(child.stdin.take());
        child.wait().expect("cat exits");
    }

    #[test]
    fn linux_identity_uses_raw_ticks_and_requires_observed_evidence() {
        let pid = std::process::id();
        let ticks = linux_proc_start_ticks(pid).unwrap();
        assert!(verify_process_identity(pid, Some(ticks)).is_ok());
        assert!(verify_process_identity(pid, Some(ticks + 1)).is_err());
        assert!(verify_process_identity(pid, None).is_err());
        let mut process = ProcessEntry::new(pid, "test");
        process.boot_start_ticks = Some(ticks);
        process.start_epoch_s = linux_start_timestamp(1_700_000_000, ticks, 100);
        let corrected_time = linux_start_timestamp(1_700_000_010, ticks, 100);
        assert_ne!(process.start_epoch_s, corrected_time);
        process.start_epoch_s = corrected_time;
        assert_eq!(process.creation_identity(), Some(ticks));
    }

    #[test]
    fn only_a_permission_failure_with_a_known_identity_reaches_the_broker() {
        let denied: Result<()> = Err(tm_core::TmError::platform(
            "read /proc/pid/maps",
            "/proc/4242/maps: Permission denied (os error 13)",
        ));
        assert!(may_escalate(&denied, Some(9)));
        assert!(
            !may_escalate(&denied, None),
            "an action without a creation identity must stay local"
        );
        let io_denied: Result<()> = Err(tm_core::TmError::Io(std::io::Error::from_raw_os_error(
            libc::EPERM,
        )));
        assert!(may_escalate(&io_denied, Some(9)));
        assert!(
            !may_escalate(&Ok(()), Some(9)),
            "a direct success must never pay a round trip"
        );
        let vanished: Result<()> = Err(tm_core::TmError::ProcessNotFound { pid: 4242 });
        assert!(
            !may_escalate(&vanished, Some(9)),
            "a vanished target answers the same under any identity"
        );
    }

    #[test]
    fn kernel_threads_are_detected_from_proc_stat_flags() {
        // Real `/proc/22/stat` shape: PF_KTHREAD (0x00200000 = 2097152) in flags (field 9).
        let kthread = b"23 (idle_inject/0) S 2 0 0 0 -1 69238848 0 0 0 0 0 0 0 0 -51 0 1 0 21 0";
        assert!(parse_proc_stat_is_kthread(kthread));
        assert_eq!(
            classify_collected_process(
                23,
                "idle_inject/0",
                None,
                Some(classify::DesktopRoleEvidence::System),
            ),
            ProcCategory::System
        );

        // Normal user process without PF_KTHREAD (even with spaces/parens in comm).
        let user = b"1234 (my (app)) S 1000 1234 1234 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 99 0";
        assert!(!parse_proc_stat_is_kthread(user));
    }

    #[test]
    fn clobbered_environ_app_units_promote_when_session_is_graphical_and_headless_stays_background()
    {
        let user_scope = "/user.slice/user-1000.slice/user@1000.service".to_string();
        let brave_scope =
            format!("systemd:{user_scope}/app.slice/app-org.chromium.Chromium-100.scope");
        let brave_svc = format!("systemd:{user_scope}/app.slice/app-brave\\x2dbrowser@abc.service");
        let headless_scope = format!("systemd:{user_scope}/app.slice/app-headless@1.service");

        let mut brave_main = ProcessEntry::new(100, "brave");
        brave_main.exe_path = Some(std::path::PathBuf::from("/opt/brave-bin/brave"));
        brave_main.category = ProcCategory::Unknown;
        brave_main.desktop_role = Some(classify::DesktopRoleEvidence::Unknown);

        let mut brave_zygote = ProcessEntry::new(101, "brave");
        brave_zygote.ppid = Some(100);
        brave_zygote.exe_path = Some(std::path::PathBuf::from("/opt/brave-bin/brave"));
        brave_zygote.category = ProcCategory::Unknown;
        brave_zygote.desktop_role = Some(classify::DesktopRoleEvidence::Unknown);

        let mut headless = ProcessEntry::new(102, "worker");
        headless.category = ProcCategory::Background;
        headless.desktop_role = Some(classify::DesktopRoleEvidence::Background);

        let mut sway_app = ProcessEntry::new(103, "firefox");
        sway_app.exe_path = Some(std::path::PathBuf::from("/usr/lib/firefox/firefox"));
        sway_app.category = ProcCategory::Background;
        sway_app.desktop_role = Some(classify::DesktopRoleEvidence::Background);

        let mut sway_wm = ProcessEntry::new(104, "startplasma-wayland");
        sway_wm.exe_path = Some(std::path::PathBuf::from("/usr/bin/startplasma-wayland"));
        sway_wm.category = ProcCategory::Background;
        sway_wm.desktop_role = Some(classify::DesktopRoleEvidence::Background);

        let mut ev_main = desktop_session::DesktopEvidence::default();
        ev_main.uid = Some(1000);
        ev_main.user_session = true;
        ev_main.user_scope = Some(user_scope.clone());
        ev_main.app_unit_group = Some(brave_scope.clone());
        ev_main.environ_unreadable = true;

        let mut ev_zygote = desktop_session::DesktopEvidence::default();
        ev_zygote.uid = Some(1000);
        ev_zygote.user_session = true;
        ev_zygote.user_scope = Some(user_scope.clone());
        ev_zygote.app_unit_group = Some(brave_svc.clone());
        ev_zygote.environ_unreadable = true;

        let mut ev_headless = desktop_session::DesktopEvidence::default();
        ev_headless.uid = Some(1000);
        ev_headless.user_session = true;
        ev_headless.user_scope = Some(user_scope.clone());
        ev_headless.app_unit_group = Some(headless_scope);
        ev_headless.role = Some(classify::DesktopRoleEvidence::Background);
        ev_headless.environ_unreadable = false;

        let mut ev_sway_app = desktop_session::DesktopEvidence::default();
        ev_sway_app.uid = Some(1000);
        ev_sway_app.user_session = true;
        ev_sway_app.user_scope = Some("/user.slice/user-1000.slice/session-2.scope".into());
        ev_sway_app.role = Some(classify::DesktopRoleEvidence::Background);
        ev_sway_app.session_scope_root = true;

        let ev_sway_wm = ev_sway_app.clone();

        let mut processes = vec![brave_main, brave_zygote, headless, sway_app, sway_wm];
        let ctx = vec![
            ("brave".into(), None, ev_main),
            ("brave".into(), None, ev_zygote),
            ("worker".into(), None, ev_headless),
            ("firefox".into(), None, ev_sway_app),
            ("startplasma-way".into(), None, ev_sway_wm),
        ];
        let graphical_uids = HashSet::from([1000]);
        refine_linux_classification(&mut processes, &ctx, &graphical_uids, |exe| {
            (exe == Path::new("/usr/lib/firefox/firefox")).then_some("firefox.desktop")
        });
        merge_child_app_groups(&mut processes);
        mark_desktop_app_roots(&mut processes);

        assert_eq!(processes[0].category, ProcCategory::App);
        assert_eq!(processes[1].category, ProcCategory::App);
        assert_eq!(
            processes[0].app_group, processes[1].app_group,
            "split child app unit with matching executable must merge into parent app group"
        );
        assert!(processes[0].app_root);
        assert!(!processes[1].app_root);
        assert_eq!(processes[2].category, ProcCategory::Background);
        assert_eq!(processes[3].category, ProcCategory::App);
        assert_eq!(processes[4].category, ProcCategory::Background);
    }

    fn family_member(
        pid: u32,
        ppid: Option<u32>,
        name: &str,
        started: i64,
        group: &str,
        window: bool,
    ) -> ProcessEntry {
        let mut process = ProcessEntry::new(pid, name);
        process.ppid = ppid;
        process.category = ProcCategory::App;
        process.boot_start_ticks = Some(started);
        process.exe_path = Some(std::path::PathBuf::from(format!("/usr/bin/{name}")));
        process.app_group = Some(group.into());
        process.has_window = window;
        process
    }

    fn launch_ctx(
        processes: &[ProcessEntry],
        subpaths: &[Option<&str>],
    ) -> Vec<(String, Option<bool>, desktop_session::DesktopEvidence)> {
        processes
            .iter()
            .zip(subpaths)
            .map(|(process, sub)| {
                let mut evidence = desktop_session::DesktopEvidence::default();
                evidence.app_subpath = sub.map(str::to_owned);
                (
                    process.name.clone(),
                    Some(process.has_window).filter(|w| *w),
                    evidence,
                )
            })
            .collect()
    }

    #[test]
    fn a_window_in_another_konsole_tab_scope_is_its_own_app_even_when_reparented() {
        // Live layout: Konsole in `main.scope`, the tab's shell and the GUI
        // started from it in `tab(<shell pid>).scope`, the GUI reparented to
        // `systemd --user` (not an App, so absent from the family).
        let konsole_unit = "systemd:/user/app.slice/app-org.kde.konsole-10.scope";
        let mut processes = vec![
            family_member(10, Some(1), "konsole", 100, konsole_unit, false),
            family_member(11, Some(10), "bash", 110, konsole_unit, false),
            family_member(12, Some(11), "cargo", 120, konsole_unit, false),
            family_member(20, Some(2), "taskman", 200, konsole_unit, true),
        ];
        let tab = Some("tab(11).scope");
        let ctx = launch_ctx(&processes, &[Some("main.scope"), tab, tab, tab]);

        split_launched_windows(&mut processes, &ctx);
        merge_child_app_groups(&mut processes);
        mark_desktop_app_roots(&mut processes);

        for process in &processes[..3] {
            assert_eq!(
                process.app_group.as_deref(),
                Some(konsole_unit),
                "windowless {} stays in the terminal's family",
                process.name
            );
        }
        assert_ne!(processes[3].app_group.as_deref(), Some(konsole_unit));
        assert!(processes[0].app_root, "Konsole still heads its family");
        assert!(processes[3].app_root, "the launched GUI heads its own");
    }

    #[test]
    fn a_window_started_from_a_terminal_shell_takes_its_helpers_but_not_the_shell() {
        // Terminals that create no sub-cgroups (kitty, Alacritty, foot).
        let unit = "systemd:/user/app.slice/app-kitty-10.scope";
        let mut processes = vec![
            family_member(10, Some(1), "kitty", 100, unit, false),
            family_member(11, Some(10), "bash", 110, unit, false),
            family_member(12, Some(11), "gimp", 120, unit, true),
            family_member(13, Some(12), "script-fu", 130, unit, false),
        ];
        let ctx = launch_ctx(&processes, &[None, None, None, None]);

        split_launched_windows(&mut processes, &ctx);
        mark_desktop_app_roots(&mut processes);

        assert_eq!(processes[1].app_group.as_deref(), Some(unit));
        assert_ne!(processes[2].app_group.as_deref(), Some(unit));
        assert_eq!(processes[3].app_group, processes[2].app_group);
        assert!(processes[0].app_root);
        assert!(processes[2].app_root);
        assert!(!processes[3].app_root);
    }

    #[test]
    fn a_wrapper_script_that_is_the_unit_keeps_its_window_in_the_family() {
        let unit = "systemd:/user/app.slice/app-foo-10.scope";
        let mut processes = vec![
            family_member(10, Some(1), "sh", 100, unit, false),
            family_member(11, Some(10), "java", 110, unit, true),
        ];
        let ctx = launch_ctx(&processes, &[None, None]);

        split_launched_windows(&mut processes, &ctx);
        mark_desktop_app_roots(&mut processes);

        assert_eq!(processes[0].app_group, processes[1].app_group);
        assert!(
            processes[1].app_root,
            "the windowed member heads the family"
        );
    }

    #[test]
    fn the_own_window_report_overrides_only_this_process() {
        let me = std::process::id();
        let other = me.wrapping_add(1);
        assert_eq!(with_own_window(other, None), None);
        publish_own_window(true);
        assert_eq!(with_own_window(me, None), Some(true));
        assert_eq!(with_own_window(other, Some(false)), Some(false));
        publish_own_window(false);
        assert_eq!(
            with_own_window(me, Some(true)),
            Some(false),
            "a window hidden to the tray is a Background process, as on Windows"
        );
        OWN_WINDOW.store(0, Ordering::Relaxed);
        assert_eq!(with_own_window(me, None), None, "no report, no fact");
    }

    #[test]
    fn independent_konsole_instances_separated_by_shell_do_not_merge() {
        let mut k1 = ProcessEntry::new(10, "konsole");
        k1.category = ProcCategory::App;
        k1.exe_path = Some(std::path::PathBuf::from("/usr/bin/konsole"));
        k1.app_group = Some("systemd:/user/app-org.kde.konsole-10.scope".into());

        let mut shell = ProcessEntry::new(11, "bash");
        shell.ppid = Some(10);
        shell.category = ProcCategory::App;
        shell.exe_path = Some(std::path::PathBuf::from("/usr/bin/bash"));
        shell.app_group = k1.app_group.clone();

        let mut k2 = ProcessEntry::new(12, "konsole");
        k2.ppid = Some(11);
        k2.category = ProcCategory::App;
        k2.exe_path = Some(std::path::PathBuf::from("/usr/bin/konsole"));
        k2.app_group = Some("systemd:/user/app-org.kde.konsole-12.scope".into());

        let mut processes = vec![k1, shell, k2];
        merge_child_app_groups(&mut processes);
        mark_desktop_app_roots(&mut processes);
        assert_ne!(processes[0].app_group, processes[2].app_group);
        assert!(processes[0].app_root);
        assert!(processes[2].app_root);
    }

    #[test]
    fn split_app_unit_with_reparented_earlier_crashpad_still_merges_via_browser_children() {
        let brave_scope = "systemd:/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.chromium.Chromium-100.scope";
        let brave_svc = "systemd:/user.slice/user-1000.slice/user@1000.service/app.slice/app-brave\\x2dbrowser@abc.service";

        let mut brave_main = ProcessEntry::new(100, "brave");
        brave_main.ppid = Some(1);
        brave_main.category = ProcCategory::App;
        brave_main.has_window = true;
        brave_main.exe_path = Some(std::path::PathBuf::from("/opt/brave-bin/brave"));
        brave_main.app_group = Some(brave_scope.into());

        // Crashpad was reparented to systemd --user (ppid = 1) and started
        // before the zygote, so it would be picked first by app_root_key.
        let mut crashpad = ProcessEntry::new(101, "chrome_crashpad_handler");
        crashpad.ppid = Some(1);
        crashpad.category = ProcCategory::App;
        crashpad.exe_path = Some(std::path::PathBuf::from(
            "/opt/brave-bin/chrome_crashpad_handler",
        ));
        crashpad.app_group = Some(brave_svc.into());

        let mut zygote = ProcessEntry::new(102, "brave");
        zygote.ppid = Some(100);
        zygote.category = ProcCategory::App;
        zygote.exe_path = Some(std::path::PathBuf::from("/opt/brave-bin/brave"));
        zygote.app_group = Some(brave_svc.into());

        let mut renderer = ProcessEntry::new(103, "brave");
        renderer.ppid = Some(102);
        renderer.category = ProcCategory::App;
        renderer.exe_path = Some(std::path::PathBuf::from("/opt/brave-bin/brave"));
        renderer.app_group = Some(brave_svc.into());

        let mut processes = vec![brave_main, crashpad, zygote, renderer];
        merge_child_app_groups(&mut processes);
        mark_desktop_app_roots(&mut processes);

        for process in &processes {
            assert_eq!(
                process.app_group.as_deref(),
                Some(brave_scope),
                "pid {} should merge into the main browser scope",
                process.pid
            );
        }
        assert!(processes[0].app_root);
        assert!(!processes[1].app_root);
        assert!(!processes[2].app_root);
        assert!(!processes[3].app_root);
    }

    #[test]
    fn network_attribution_keeps_unreadable_processes_unknown_until_broker_confirms_access() {
        let mut root_idle = ProcessEntry::new(200, "systemd-journald");
        root_idle.boot_start_ticks = Some(5);
        let mut root_active = ProcessEntry::new(201, "NetworkManager");
        root_active.boot_start_ticks = Some(6);
        let mut opaque = ProcessEntry::new(202, "secret-daemon");
        opaque.boot_start_ticks = Some(7);

        let mut processes = vec![root_idle, root_active, opaque];
        let live_pids = HashSet::from([200, 201, 202]);
        let attributable_pids = HashSet::from([200, 201]);
        let window = HashMap::from([(201, (1000, 500))]);
        let mut totals = HashMap::new();

        apply_process_net_window(
            &mut totals,
            &mut processes,
            &live_pids,
            &attributable_pids,
            &window,
            1.0,
        );

        assert_eq!(processes[0].net_recv_bps, Some(0.0));
        assert_eq!(processes[0].net_sent_bps, Some(0.0));
        assert_eq!(processes[1].net_recv_bps, Some(1000.0));
        assert_eq!(processes[1].net_sent_bps, Some(500.0));
        assert_eq!(processes[2].net_recv_bps, None);
        assert_eq!(processes[2].net_sent_bps, None);
    }

    #[test]
    fn private_ws_refresh_triggers_on_generation_delta_or_staggered_ttl() {
        let base = Instant::now();
        let entry = PrivateWsEntry {
            start_ticks: 100,
            last_rss: 10 * 1024 * 1024,
            pws_bytes: Some(8 * 1024 * 1024),
            sampled_at: base,
            slow_read: false,
        };
        assert!(!private_ws_refresh_needed(
            &entry,
            42,
            100,
            10 * 1024 * 1024 + PRIVATE_WS_RSS_DELTA_BYTES - 1,
            base + std::time::Duration::from_secs(1),
        ));
        assert!(private_ws_refresh_needed(
            &entry,
            42,
            100,
            10 * 1024 * 1024 + PRIVATE_WS_RSS_DELTA_BYTES,
            base + std::time::Duration::from_secs(1),
        ));
        assert!(private_ws_refresh_needed(
            &entry,
            42,
            100,
            10 * 1024 * 1024 - PRIVATE_WS_RSS_DELTA_BYTES,
            base + std::time::Duration::from_secs(1),
        ));
        assert!(private_ws_refresh_needed(
            &entry,
            42,
            101,
            10 * 1024 * 1024,
            base + std::time::Duration::from_secs(1),
        ));
        let pid_ttl = staggered_ttl(PRIVATE_WS_BASE_TTL_SECS, 42, 5);
        assert!(!private_ws_refresh_needed(
            &entry,
            42,
            100,
            10 * 1024 * 1024,
            base + pid_ttl - std::time::Duration::from_millis(1),
        ));
        assert!(private_ws_refresh_needed(
            &entry,
            42,
            100,
            10 * 1024 * 1024,
            base + pid_ttl,
        ));

        // Large processes (>256 MiB, e.g. a 16 GiB RAM tester) scale the
        // delta threshold to 5% of RSS so tiny allocation steps do not force
        // per-tick kernel PTE walks.
        let large_rss = 16 * 1024 * 1024 * 1024u64;
        let large_entry = PrivateWsEntry {
            start_ticks: 200,
            last_rss: large_rss,
            pws_bytes: Some(large_rss),
            sampled_at: base,
            slow_read: false,
        };
        assert!(!private_ws_refresh_needed(
            &large_entry,
            7,
            200,
            large_rss + 100 * 1024 * 1024,
            base + std::time::Duration::from_secs(1),
        ));
        // The threshold scales with the RSS being sampled, so the growth that
        // clears it is 5 % of the *new* value: growing the old value by exactly
        // `large_rss / 20` is only ~4.76 % of the result and stays below it.
        assert!(private_ws_refresh_needed(
            &large_entry,
            7,
            200,
            large_rss + large_rss / 10,
            base + std::time::Duration::from_secs(1),
        ));

        // A PID whose previous smaps_rollup walk was slow stays on the
        // backed-off TTL even when RSS changes.
        let slow_entry = PrivateWsEntry {
            slow_read: true,
            ..large_entry
        };
        let slow_ttl = staggered_ttl(PRIVATE_WS_SLOW_TTL_SECS, 7, 10);
        assert!(!private_ws_refresh_needed(
            &slow_entry,
            7,
            200,
            large_rss + large_rss / 2,
            base + slow_ttl - std::time::Duration::from_millis(1),
        ));
        assert!(private_ws_refresh_needed(
            &slow_entry,
            7,
            200,
            large_rss,
            base + slow_ttl,
        ));
    }

    #[test]
    fn status_mem_refresh_triggers_only_when_rss_exceeds_peak_or_ttl_expires() {
        let base = Instant::now();
        let entry = StatusMemEntry {
            start_ticks: 77,
            peak_bytes: Some(2048),
            commit_bytes: Some(1024),
            sampled_at: base,
        };
        assert!(!status_mem_refresh_needed(
            &entry,
            10,
            77,
            2048,
            base + std::time::Duration::from_secs(1),
        ));
        assert!(status_mem_refresh_needed(
            &entry,
            10,
            77,
            2049,
            base + std::time::Duration::from_secs(1),
        ));
        let ttl = staggered_ttl(STATUS_MEM_BASE_TTL_SECS, 10, 5);
        assert!(status_mem_refresh_needed(&entry, 10, 77, 1024, base + ttl,));
    }

    /// Regression: the Disk column and its totals are the logical (file-API)
    /// family, the one Windows' `IO_COUNTERS` reports. Reading `read_bytes`
    /// there showed 0 B/s for every cached read and every tmpfs write; only
    /// the physical pair and the disk-time share keep the block bytes.
    #[test]
    fn io_columns_are_logical_and_the_drive_share_keeps_the_block_bytes() {
        let mut activity = HashMap::new();
        let mut entry = ProcessEntry::new(4242, "grep");
        entry.boot_start_ticks = Some(100);
        let baseline = linux_telemetry::ProcIo {
            rchar: 1_000,
            wchar: 2_000,
            syscr: 10,
            syscw: 20,
            read_bytes: 0,
            write_bytes: 0,
        };
        // A cache-hit read: a megabyte through the file API, nothing at the
        // block layer.
        let cached_read = linux_telemetry::ProcIo {
            rchar: 1_000_000,
            wchar: 2_000,
            syscr: 110,
            syscw: 20,
            read_bytes: 0,
            write_bytes: 0,
        };
        assert_eq!(
            apply_activity(&mut activity, &mut entry, None, Some(baseline), 2.0),
            None,
            "a first tick has no previous counters to difference"
        );
        assert_eq!(
            apply_activity(&mut activity, &mut entry, None, Some(cached_read), 2.0),
            Some(0)
        );
        assert_eq!(entry.disk_read_total, 1_000_000);
        assert_eq!(entry.disk_write_total, 2_000);
        assert_eq!(entry.disk_read_bps, 499_500.0);
        assert_eq!(entry.disk_write_bps, 0.0);
        assert_eq!(entry.io_read_bytes_delta, Some(999_000));
        assert_eq!(entry.io_write_bytes_delta, Some(0));
        // Nothing reached a drive, so the physical pair is a measured zero and
        // the disk-time share is handed no bytes at all.
        assert_eq!(entry.disk_phys_read_bps, Some(0.0));
        assert_eq!(entry.disk_phys_write_bps, Some(0.0));

        // A write that does reach the block layer: both families move, and the
        // drive share is charged its block bytes, not the larger logical ones.
        let block_write = linux_telemetry::ProcIo {
            rchar: 1_000_000,
            wchar: 4_002_000,
            syscr: 110,
            syscw: 21,
            read_bytes: 0,
            write_bytes: 4_096,
        };
        assert_eq!(
            apply_activity(&mut activity, &mut entry, None, Some(block_write), 2.0),
            Some(4_096)
        );
        assert_eq!(entry.disk_write_total, 4_002_000);
        assert_eq!(entry.disk_write_bps, 2_000_000.0);
        assert_eq!(entry.disk_phys_write_bps, Some(2_048.0));
    }

    #[test]
    fn proc_path_formats_pid_paths_without_truncation() {
        let path = ProcPath::for_pid(u32::MAX, "smaps_rollup").expect("fits in buffer");
        assert_eq!(path.as_path(), Path::new("/proc/4294967295/smaps_rollup"));
        assert_eq!(
            path.as_cstr().to_str().unwrap(),
            "/proc/4294967295/smaps_rollup"
        );
    }

    #[test]
    fn cached_elf_32bit_negative_caches_unreadable_paths_per_generation() {
        let dir =
            std::env::temp_dir().join(format!("tm_elf_neg_cache_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bin = dir.join("probe.bin");
        let _ = std::fs::remove_file(&bin);

        let mut cache = HashMap::new();
        assert_eq!(
            cached_elf_32bit(&mut cache, 77, Some(100), Some(&bin)),
            None
        );

        // Even if the file appears later, the same (pid, start_ticks) must
        // serve the negative cache instead of reopening on every tick.
        std::fs::write(&bin, [0x7F, b'E', b'L', b'F', 1]).expect("write fake ELF32");
        assert_eq!(
            cached_elf_32bit(&mut cache, 77, Some(100), Some(&bin)),
            None
        );

        // A recycled PID (new start_ticks) invalidates the cache and reads fresh.
        assert_eq!(
            cached_elf_32bit(&mut cache, 77, Some(101), Some(&bin)),
            Some(true)
        );
        let _ = std::fs::remove_file(&bin);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn efficiency_mode_toggles_sched_idle_on_child() {
        let Ok(mut child) = std::process::Command::new("/bin/sleep").arg("10").spawn() else {
            return;
        };
        let pid = child.id();
        let start_ticks = read_proc_start_ticks(pid).expect("child start ticks");
        let stat_path = format!("/proc/{pid}/stat");

        set_efficiency_mode_direct(pid, Some(start_ticks), true).expect("enable efficiency mode");
        let stat_on = std::fs::read(&stat_path).expect("read stat after enable");
        assert_eq!(
            linux_telemetry::parse_proc_stat_policy(&stat_on),
            Some(libc::SCHED_IDLE as u32)
        );

        // Restoring the priority is a promotion: the kernel lets an unprivileged
        // caller lower a task to SCHED_IDLE, then refuses to raise it back
        // (EPERM) unless it may change nice. That denial is exactly what the
        // elevation policy forwards to the root broker, so both outcomes are
        // pinned here — a privileged round trip must restore SCHED_OTHER, and an
        // unprivileged one must leave the task idle and fail for a reason
        // escalation recognizes, never with a silently unchanged policy.
        match set_efficiency_mode_direct(pid, Some(start_ticks), false) {
            Ok(()) => {
                let stat_off = std::fs::read(&stat_path).expect("read stat after disable");
                assert_eq!(
                    linux_telemetry::parse_proc_stat_policy(&stat_off),
                    Some(libc::SCHED_OTHER as u32)
                );
            }
            Err(error) => {
                assert!(
                    polkit::is_permission_denied(&error),
                    "only a permission denial may reach the broker: {error}"
                );
                let stat_off = std::fs::read(&stat_path).expect("read stat after refusal");
                assert_eq!(
                    linux_telemetry::parse_proc_stat_policy(&stat_off),
                    Some(libc::SCHED_IDLE as u32)
                );
            }
        }

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn non_dumpable_owner_predicate_flags_same_uid_root_fd_only() {
        // Same-UID process whose /proc/<pid>/fd is owned by root (PR_SET_DUMPABLE=0).
        assert!(is_same_uid_non_dumpable_owner(Some(1000), 0, 1000));
        // Ordinary same-UID user process.
        assert!(!is_same_uid_non_dumpable_owner(Some(1000), 1000, 1000));
        // Genuine root/system service (still eligible for root broker telemetry).
        assert!(!is_same_uid_non_dumpable_owner(Some(0), 0, 1000));
        // Other non-root user's process.
        assert!(!is_same_uid_non_dumpable_owner(Some(1001), 1001, 1000));
        // Caller itself is root.
        assert!(!is_same_uid_non_dumpable_owner(Some(0), 0, 0));
        // Unknown UID stays conservative.
        assert!(!is_same_uid_non_dumpable_owner(None, 0, 1000));
    }

    #[test]
    fn proc_meta_invalidates_on_execve_comm_change_and_uid_ttl() {
        let t0 = Instant::now();
        let entry = ProcMetaEntry {
            start_ticks: 12345,
            comm: "sh".to_string(),
            uid: Some(0),
            exe_path: Some(std::path::PathBuf::from("/usr/bin/sh")),
            sampled_at: t0,
        };
        assert!(proc_meta_matches_identity(&entry, 12345, "sh"));
        // execve() keeps (pid, start_ticks) identical while replacing comm.
        assert!(!proc_meta_matches_identity(&entry, 12345, "nginx"));
        // PID recycling changes start_ticks.
        assert!(!proc_meta_matches_identity(&entry, 99999, "sh"));

        // UID refresh stays quiet within the staggered TTL and in background mode,
        // then triggers in foreground once the TTL elapses (catching setuid drops).
        assert!(!proc_meta_uid_refresh_needed(&entry, 42, t0, false));
        let after_ttl = t0 + staggered_ttl(PROC_META_UID_TTL_SECS, 42, 5);
        assert!(proc_meta_uid_refresh_needed(&entry, 42, after_ttl, false));
        assert!(!proc_meta_uid_refresh_needed(&entry, 42, after_ttl, true));
    }
}
