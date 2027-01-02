//! Root application state & layout: navigation rail, top search, per-tab
//! command bars, dialogs, toasts.
//!
//! Startup/responsiveness architecture (implement.md §4/§7):
//! * No collector construction here — the GUI gets actions cheaply and hands
//!   a lazy factory to the engine, which starts **after the first frame**.
//! * Engine publications and background-worker completions wake the UI via
//!   `Context::request_repaint`; there is no interval-based polling loop.
//! * App history loads asynchronously; settings/history writes run on single
//!   dedicated writer threads so no disk hiccup can hitch a frame.
//! * Short platform control actions (kill/priority/service/session/...) run
//!   on two bounded action lanes; long dump/module work gets lazy, dedicated
//!   workers so it cannot block unrelated controls.

use crate::action_executor::ActionExecutor;
use crate::app_ui::apply_theme;
use crate::widgets::tablekit::{TmColumn, TmTable};
use eframe::egui;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tm_core::demand::TelemetryDemand;
use tm_core::engine::EngineHandle;
use tm_core::i18n::{self, K};
use tm_core::model::{PriorityClass, Snapshot};
use tm_core::settings::{
    ChildCoreTypePolicy, ChildPriorityPolicy, CoreTypePreference, ProcessRule, Settings,
    SettingsWriter,
};
use tm_platform::actions::PlatformActions;

/// One tick of history used to drive all Performance-tab charts.
#[derive(Debug, Clone, Default)]
pub struct HistoryPoint {
    pub t_ms: u64,
    pub cpu_available: bool,
    pub cpu_total: f32,
    pub cpu_kernel: f32,
    pub per_core: Vec<f32>,
    pub per_core_kernel: Vec<f32>,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub commit_used_bytes: u64,
    #[allow(dead_code)] // kept for future committed-limit charts
    pub commit_limit_bytes: u64,
    /// `(mount, active %, read bps, write bps, rates measured)`. The last flag
    /// travels with the rates because it is not the same fact as the activity
    /// percentage: macOS reports throughput with no busy-time source at all.
    pub disks: Vec<(String, Option<f32>, f64, f64, bool)>,
    pub nets: Vec<(String, f64, f64)>,
    /// Per-adapter GPU history. A named struct (not a tuple) because the
    /// memory split is what the GPU page plots: `mem_used_bytes` on Windows
    /// equals the dedicated total, and shared memory is its own series.
    pub gpus: Vec<GpuHistoryPoint>,
    /// Per-adapter, per-engine utilization: `(gpu id, engine name, util %)`.
    ///
    /// Kept alongside `gpus` rather than inside it because the engine set is
    /// discovered from PDH and can differ between ticks — a laptop's discrete
    /// GPU has no engine instances at all until something uses it. Names are
    /// owned per point for the same reason `disks` and `nets` own theirs: the
    /// alternative is an index into a registry that must then be kept in sync
    /// with a history buffer that outlives any single snapshot.
    pub gpu_engines: Vec<(usize, String, f32)>,
}

/// One adapter's per-tick values.
#[derive(Debug, Clone, Copy, Default)]
pub struct GpuHistoryPoint {
    pub id: usize,
    pub util_pct_available: bool,
    pub util_pct: f32,
    pub dedicated_mem_available: bool,
    pub shared_mem_available: bool,
    /// Dedicated (VRAM) bytes in use.
    pub dedicated_used_bytes: u64,
    /// Shared (system-memory-backed) bytes in use.
    pub shared_used_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Processes,
    Performance,
    AppHistory,
    Startup,
    Users,
    Details,
    Services,
    Drivers,
}

impl Tab {
    pub const ALL: [Tab; 8] = [
        Tab::Processes,
        Tab::Performance,
        Tab::AppHistory,
        Tab::Startup,
        Tab::Users,
        Tab::Details,
        Tab::Services,
        Tab::Drivers,
    ];

    /// Canonical key used by `--tab=`, the default-start-page setting and
    /// persistence.
    pub fn key(self) -> &'static str {
        match self {
            Tab::Processes => "processes",
            Tab::Performance => "performance",
            Tab::AppHistory => "apphistory",
            Tab::Startup => "startup",
            Tab::Users => "users",
            Tab::Details => "details",
            Tab::Services => "services",
            Tab::Drivers => "drivers",
        }
    }

    fn from_key(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.key() == s)
    }

    /// Localized label for the active UI language.
    pub fn label(self) -> &'static str {
        match self {
            Tab::Processes => i18n::tr(K::TabProcesses),
            Tab::Performance => i18n::tr(K::TabPerformance),
            Tab::AppHistory => i18n::tr(K::TabAppHistory),
            Tab::Startup => i18n::tr(K::TabStartup),
            Tab::Users => i18n::tr(K::TabUsers),
            Tab::Details => i18n::tr(K::TabDetails),
            Tab::Services => i18n::tr(K::TabServices),
            Tab::Drivers => i18n::tr(K::TabDrivers),
        }
    }

    pub fn icon(self) -> crate::icons::Icon {
        use crate::icons::Icon::*;
        match self {
            Tab::Processes => Processes,
            Tab::Performance => Performance,
            Tab::AppHistory => History,
            Tab::Startup => Startup,
            Tab::Users => Users,
            Tab::Details => Details,
            Tab::Services => Services,
            Tab::Drivers => Drivers,
        }
    }
}

/// Exact process identity for selection/navigation/destructive actions —
/// never a bare PID (PID reuse, implement.md §11.5/§19.2).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// The sampled creation token, in boot-relative ticks on Linux.
    pub start_epoch_s: Option<i64>,
}

// ---------------------------------------------------------------- toasts

static TOAST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Severity of a toast, which controls how long it stays visible unattended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    /// Routine confirmation or info ("Copied", "Started …", "History cleared").
    /// Disappears automatically after [`TOAST_INFO_TTL`] (a few seconds).
    Info,
    /// Warning or error (failed action, busy queue, stale repair, partial
    /// failure). Stays visible for [`TOAST_TTL`] so it is not missed.
    Alert,
}

/// A toast with a stable monotonic id (an identity derived from elapsed time
/// changes across frames and breaks egui's layout state).
#[derive(Debug, Clone)]
pub struct Toast {
    pub id: u64,
    pub msg: String,
    pub born: std::time::Instant,
    pub kind: ToastKind,
}

impl Toast {
    pub fn ttl(&self) -> std::time::Duration {
        match self.kind {
            ToastKind::Info => TOAST_INFO_TTL,
            ToastKind::Alert => TOAST_TTL,
        }
    }
}

/// How long an informational/confirmation toast stays on screen.
pub const TOAST_INFO_TTL: std::time::Duration = std::time::Duration::from_secs(4);

/// How long a warning or error toast stays on screen. Long enough to read a
/// failure the user was not watching for, short enough that ignoring one does
/// not leave the corner occupied for the rest of the session. The close button
/// stays the way to dismiss one sooner.
pub const TOAST_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a toast fades before it expires, so it does not vanish mid-glance.
pub const TOAST_FADE: std::time::Duration = std::time::Duration::from_millis(600);

const MAX_TOASTS: usize = 6;

pub type ToastQueue = Mutex<Vec<Toast>>;

fn push_toast(queue: &ToastQueue, msg: impl Into<String>, kind: ToastKind) {
    let mut t = tm_core::sync::lock(queue);
    t.push(Toast {
        id: TOAST_SEQ.fetch_add(1, Ordering::Relaxed),
        msg: msg.into(),
        born: std::time::Instant::now(),
        kind,
    });
    if t.len() > MAX_TOASTS {
        t.remove(0);
    }
}

/// Push an informational/confirmation toast (auto-dismisses after a few
/// seconds) from any thread.
pub fn toast_from(queue: &ToastQueue, msg: impl Into<String>) {
    push_toast(queue, msg, ToastKind::Info);
}

/// Push a warning or error toast (stays visible longer) from any thread.
pub fn toast_alert_from(queue: &ToastQueue, msg: impl Into<String>) {
    push_toast(queue, msg, ToastKind::Alert);
}

// ---------------------------------------------------------------- guards

type CachedVec<T> = Arc<Mutex<Option<(Vec<T>, std::time::Instant)>>>;

/// Guard against duplicate background operations for one resource.
/// Cloneable so worker threads can clear their own flag when done.
#[derive(Default, Clone, Debug)]
pub struct InFlight(Arc<AtomicBool>);

impl InFlight {
    /// Returns true only for the caller that won the race.
    pub fn begin(&self) -> bool {
        !self.0.swap(true, Ordering::Relaxed)
    }
    pub fn end(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
    pub fn busy(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    /// Handle for a worker thread to call [`InFlight::end`] itself.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
}

/// Shared UI-side caches that individual tabs mutate. All mutable state lives
/// behind locks so worker threads can publish results without blocking frames.
pub struct SharedState {
    pub settings: Settings,
    /// Debounced disk writer for settings (single worker thread).
    pub settings_writer: SettingsWriter,
    /// Cached service/startup/user lists refreshed lazily in the background.
    pub services_cache: Arc<Mutex<Option<crate::tabs::services::Cache>>>,
    pub startup_cache: CachedVec<tm_core::model::StartupItem>,
    pub startup_error: Arc<Mutex<Option<String>>>,
    /// Per-list facts the Startup page needs every frame, computed by the
    /// fetch job (see `tabs::startup::Derived`).
    pub startup_derived: Arc<Mutex<Arc<crate::tabs::startup::Derived>>>,
    pub sessions_cache: CachedVec<tm_core::model::UserSession>,
    pub sessions_error: Arc<Mutex<Option<String>>>,
    /// Shell icon textures keyed by executable path (lazy worker inside).
    pub icons: crate::icon_cache::IconCache,
    /// Toast queue. Workers push, the UI drains.
    pub toasts: Arc<ToastQueue>,
    /// Bounded executor for platform control actions (never the UI thread).
    /// `None` only if no worker thread could be created; controls then fail
    /// visibly while the monitor remains responsive.
    pub executor: Option<ActionExecutor>,
    // In-flight markers so slow platform queries run off the UI thread exactly once.
    pub services_fetch: InFlight,
    pub startup_fetch: InFlight,
    pub sessions_fetch: InFlight,
    pub service_control: InFlight,
    /// Guard for the dedicated, lazily spawned long-running dump worker.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub dump_write: InFlight,
}

impl SharedState {
    /// Push an informational/confirmation toast from UI code.
    pub fn toast(&self, msg: impl Into<String>) {
        crate::app::toast_from(&self.toasts, msg);
    }

    /// Push a warning or error toast from UI code.
    pub fn toast_alert(&self, msg: impl Into<String>) {
        crate::app::toast_alert_from(&self.toasts, msg);
    }

    pub fn service_control_busy(&self) -> bool {
        self.service_control.busy()
    }
}

impl Drop for SharedState {
    fn drop(&mut self) {
        // Final bounded flush so the last changes survive shutdown without
        // blocking arbitrarily long (implement.md §17.1).
        self.settings_writer.flush();
    }
}

/// Cross-tab navigation target: select these processes in Details. The first
/// entry is the primary (the row the user pointed at and the scroll target);
/// a Processes group row carries every member, so opening a group lands with
/// the whole group selected — native Task Manager's double-click gesture.
#[derive(Debug, Clone)]
pub struct PendingDetailsFocus(pub Vec<ProcessIdentity>);

/// Destructive action parked behind an explicit confirmation.
///
/// Carries every target, because a multi-row selection is exactly when a
/// confirmation earns its place: the Delete key over 30 selected rows would
/// otherwise be one keystroke away from ending 30 processes.
#[derive(Debug, Clone)]
pub struct PendingProcessEnd {
    /// Identity plus the display name to report, per target.
    pub targets: Vec<(ProcessIdentity, String)>,
    pub tree: bool,
    /// Skip the graceful phase instead of asking first. Only a deliberate
    /// context-menu choice sets it; the keyboard path never does.
    pub force: bool,
}

/// Token virtualization changes can alter legacy file/registry behavior, so
/// the Details context menu parks them behind an explicit warning.
#[derive(Debug, Clone)]
pub struct PendingUacVirtualization {
    pub identity: ProcessIdentity,
    pub name: String,
    pub enabled: bool,
}

/// Active in-flight process crash dump operation with progress tracking and cooperative cancellation.
#[derive(Clone)]
pub struct ActiveDump {
    pub dump_type: tm_core::model::DumpType,
    pub is_live_kernel: bool,
    pub tracker: Arc<tm_core::model::DumpProgressTracker>,
    pub started_at: std::time::Instant,
    pub current: Arc<Mutex<ActiveDumpTargetInfo>>,
    pub outcome: Arc<Mutex<Option<tm_core::Result<()>>>>,
}

#[derive(Clone, Debug)]
pub struct ActiveDumpTargetInfo {
    pub index: usize,
    pub total: usize,
    pub pid: u32,
    pub process_name: String,
    pub path: std::path::PathBuf,
    pub total_bytes_estimate: Option<u64>,
}

impl ActiveDump {
    pub fn current_info(&self) -> ActiveDumpTargetInfo {
        tm_core::sync::lock(&self.current).clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RuntimeChildRule {
    policy: ChildPriorityPolicy,
    parent_priority: Option<PriorityClass>,
}

impl RuntimeChildRule {
    fn priority(self) -> Option<PriorityClass> {
        let priority = match self.policy {
            ChildPriorityPolicy::Inherit => self.parent_priority?,
            ChildPriorityPolicy::NoInherit => PriorityClass::Normal,
            ChildPriorityPolicy::Override(priority) => priority,
        };
        (priority != PriorityClass::Unknown).then_some(priority)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PriorityResolution {
    priority: Option<PriorityClass>,
    from_child_policy: bool,
}

fn resolve_automatic_priority(
    own_priority: Option<PriorityClass>,
    manually_overridden: bool,
    parent_rule: Option<RuntimeChildRule>,
) -> PriorityResolution {
    if manually_overridden {
        return PriorityResolution::default();
    }
    if let Some(priority) = own_priority {
        return PriorityResolution {
            priority: Some(priority),
            from_child_policy: false,
        };
    }
    let Some(parent_rule) = parent_rule else {
        return PriorityResolution::default();
    };
    let priority = parent_rule.priority();
    PriorityResolution {
        priority,
        from_child_policy: priority.is_some(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RuntimeChildCoreTypeRule {
    policy: ChildCoreTypePolicy,
    parent_core_type: Option<CoreTypePreference>,
}

impl RuntimeChildCoreTypeRule {
    fn core_type(self) -> Option<CoreTypePreference> {
        match self.policy {
            ChildCoreTypePolicy::Inherit => self.parent_core_type,
            ChildCoreTypePolicy::NoInherit => Some(CoreTypePreference::Both),
            ChildCoreTypePolicy::Override(preference) => Some(preference),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CoreTypeResolution {
    core_type: Option<CoreTypePreference>,
    from_child_policy: bool,
}

/// Core-type analog of [`resolve_automatic_priority`]: a manual choice beats
/// everything, the child's own saved core type beats the parent's policy,
/// and the parent's `child_core_type` policy applies only when neither
/// exists. Direct parent only — never transitive.
fn resolve_automatic_core_type(
    own_core_type: Option<CoreTypePreference>,
    manually_overridden: bool,
    parent_rule: Option<RuntimeChildCoreTypeRule>,
) -> CoreTypeResolution {
    if manually_overridden {
        return CoreTypeResolution::default();
    }
    if let Some(core_type) = own_core_type {
        return CoreTypeResolution {
            core_type: Some(core_type),
            from_child_policy: false,
        };
    }
    let Some(parent_rule) = parent_rule else {
        return CoreTypeResolution::default();
    };
    let core_type = parent_rule.core_type();
    CoreTypeResolution {
        core_type,
        from_child_policy: core_type.is_some(),
    }
}

struct ProcessRuleResult {
    identity: ProcessIdentity,
    error: Option<String>,
    /// The core-type preference the rule applied, when it had one, so the
    /// context-menu radios can reflect it without a re-query.
    core_type: Option<CoreTypePreference>,
}

struct AdvancedStateResult {
    core_service: tm_platform::actions::CoreServiceState,
    task_manager: tm_platform::actions::TaskManagerReplacementState,
}

pub struct TaskManApp {
    pub engine: EngineHandle,

    pub actions: Arc<dyn PlatformActions>,
    /// Elevation status of THIS process; fixed at process creation, so it is
    /// queried exactly once. Backends advertise whether the status is
    /// meaningful before Settings renders it.
    pub is_elevated: Option<bool>,
    pub shared: SharedState,
    /// Rolling tick history for all Performance-tab charts. MUST stay a
    /// contiguous, append-ordered buffer (plain `Vec`): the Performance tab
    /// slices it directly. The former `VecDeque` wrapped its ring buffer
    /// after `history_cap` pop/push cycles, so the newest points moved into
    /// the discarded back half of `as_slices()` and the graphs froze (only
    /// rendering one stale-to-fresh blip per full ring cycle).
    pub history: Vec<HistoryPoint>,
    /// Cap derived from the configured graph window at the fastest interval.
    /// Recomputed whenever `graph_seconds` changes (audit §10) — a wider
    /// window setting must never silently truncate the visible history.
    pub history_cap: usize,
    pub app_history_db: tm_core::AppHistoryDb,
    /// Bounded cache of recently seen process names and display labels keyed by PID,
    /// so parent process names can still be resolved after the parent has exited.
    pub process_history_cache: std::collections::HashMap<u32, (String, String)>,
    /// Measured startup cost per image, persisted across restarts. Filled by
    /// [`TaskManApp::startup_impact_tracker`] while the machine is still
    /// inside its startup window; the Startup tab joins it by image path.
    ///
    /// `None` until [`StartupTask::LoadStartupImpact`] has run, so the frame
    /// that makes the window visible never waits on that file. Nothing can
    /// observe the difference: the Startup tab's items come from an
    /// asynchronous fetch that has not started before then either.
    pub startup_impact: Option<tm_core::ImpactStore>,
    startup_impact_tracker: Option<tm_core::StartupImpactTracker>,
    pub tab: Tab,
    pub show_settings: bool,
    /// F1 shortcut help overlay. Never persisted: it is a transient lookup,
    /// not a state the app should restore into.
    pub show_help: bool,
    pub run_dialog_open: bool,
    pub run_dialog_text: String,
    pub run_elevated: bool,
    pub ticks_seen: u64,
    pub affinity_dialog: Option<crate::tabs::details::AffinityDialog>,
    pub startup_props: Option<tm_core::model::StartupItem>,
    /// Selection by stable item id (list indexes shift on refresh).
    pub selected_startup_id: Option<String>,
    /// Process-properties dialog bound to an exact process identity.
    pub proc_props: Option<crate::tabs::details::ProcessPropertiesDialog>,
    /// Cross-tab jump: services tab should select this service name.
    pub svc_jump: Arc<Mutex<Option<String>>>,

    /// Global top search ("Nach Namen, Herausgeber oder PID suchen").
    pub search: String,

    /// Caption appearance last pushed to DWM
    /// (`(caption rgb, dark, any Mica area configured)`).
    /// The native title bar is not repainted per frame — each DWM attribute
    /// recomposes the window frame — so it is only written when the theme
    /// actually changes.
    title_bar_applied: Option<([u8; 3], bool, bool)>,
    /// Whether Mica actually took effect on the last apply: DWM accepted the
    /// backdrop AND the presentation path carries per-pixel alpha
    /// (DirectComposition). Only then may the configured Mica areas paint
    /// transparent; otherwise transparent pixels would show as solid black.
    pub(crate) mica_active: bool,
    /// Last applied `(accent_color_mode, accent_custom_color, system_accent_generation)`
    /// so we only re-read the OS accent color when the setting or OS broadcast
    /// actually changes.
    accent_applied: Option<(tm_core::settings::AccentColorMode, [u8; 3], u64)>,
    /// Native Win32 strict-topmost state last applied to the root HWND.
    #[cfg(target_os = "windows")]
    native_topmost_applied: Option<bool>,
    /// Value of `always_on_top` when the window was created. The Start-menu
    /// band is chosen at creation and cannot be changed afterwards, so the
    /// settings dialog shows "takes effect at the next start" while the live
    /// value differs.
    pub startup_always_on_top: bool,

    // Tab states.
    pub processes_state: crate::tabs::processes::State,
    pub perf_selected_key: String,
    /// One-shot type-ahead scroll target for the Performance card column.
    pub perf_jump_to: Option<String>,
    pub perf_cache: crate::tabs::performance::Cache,
    pub details_state: crate::tabs::details::State,
    pub startup_sort: crate::widgets::tablekit::SortState,
    pub startup_view: crate::tabs::startup::ViewCache,
    pub services_sort: crate::widgets::tablekit::SortState,
    pub services_view: crate::tabs::services::ViewCache,
    pub users_sort: crate::widgets::tablekit::SortState,
    pub users_cache: crate::tabs::users::Cache,
    /// Display order of the Users page's numeric block, the same drag-and-drop
    /// the Processes page has. Held per table: the two pages show the same
    /// columns but the user arranges each for what they are looking at there.
    pub users_value_order: Vec<usize>,
    pub app_history_sort: crate::widgets::tablekit::SortState,
    pub app_history_cache: crate::tabs::app_history::Cache,
    /// Selected process by EXACT identity (audit §7): the toolbar's End Task
    /// and Efficiency commands validate start-time identity against the live
    /// snapshot before dispatching, so a recycled PID is never targeted.
    /// The process rows selected on Processes/Details. Shared by both tables
    /// so a selection survives switching between them.
    pub selection: crate::selection::Selection,
    /// "Select all" requested from an overflow menu. The menu runs before the
    /// row model for this frame exists, so the tab consumes the request once
    /// it knows what "all" currently means.
    pub select_all_requested: bool,
    pub selected_user: Option<u32>,
    /// Pending sign-out awaiting confirmation (session id + display name).
    /// Logoff is a high-blast-radius action and must never be one-click.
    pub pending_session_logoff: Option<(u32, String)>,
    /// Pending service Stop/Restart awaiting confirmation (service name +
    /// action). Start never parks here; see `services::control`.
    pub pending_service_control: Option<(String, tm_platform::actions::ServiceAction)>,
    /// Pending App History wipe awaiting confirmation.
    pub pending_app_history_clear: bool,
    /// Delete-key termination awaits confirmation here.
    pub pending_process_end: Option<PendingProcessEnd>,
    /// Details context-menu UAC virtualization change awaiting confirmation.
    pub pending_uac_virtualization: Option<PendingUacVirtualization>,
    /// Active crash dump creation awaiting completion or cancellation.
    pub active_dump: Option<ActiveDump>,
    /// Dump destination dialog still open on its picker thread.
    pub pending_dump_pick: Option<crate::tabs::details::PendingDumpPick>,
    // Services tab.
    pub services_selected_name: Option<String>,
    // Kernel drivers tab.
    pub drivers: crate::tabs::drivers::State,
    // Advanced autoruns view (inside the Startup tab).
    pub autoruns: crate::tabs::autoruns::State,

    /// Pending cross-tab navigation ("Go to details" with exact identity).
    pub pending_details_focus: Option<PendingDetailsFocus>,
    /// Pid to scroll into view on the details tab (consumed when reached).
    pub scroll_to_pid: Option<u32>,

    /// Engine starts after the first presented frame (lazy start).
    engine_started: bool,
    /// Work [`TaskManApp::new`] left for after the first painted frame, in
    /// the order it must run; see [`StartupTask`] and [`startup_step`].
    startup_work: VecDeque<StartupTask>,
    /// A pass eframe ran `ui` for, i.e. a frame that reached the screen.
    /// Latched, because the deferred startup work must never be released by
    /// anything but a frame that really painted.
    frame_painted: bool,
    /// `first_frame_painted` was already marked in the startup trace.
    first_frame_logged: bool,
    /// Last demand bitmask shipped to the engine (send only on change).
    last_demand_bits: u64,
    /// Whether the previous frame actually painted.
    ///
    /// eframe runs `logic` on every tick but only runs `ui` for a surface
    /// that is on screen, so this one flag covers the tray, a minimized
    /// window and an occluded one alike — without asking the window system
    /// anything or plumbing platform state down from the shell wrapper.
    painted_last_frame: bool,
    /// Last visibility shipped to the engine (act only on a change).
    surface_visible: bool,
    /// A surface appeared: `update_demand` asks for a fresh sample.
    surface_refresh_due: bool,
    /// Whether the frame just completed painted the Performance NETWORK
    /// card — the only surface that shows the Wi-Fi details (SSID, signal).
    /// Same `logic`-before-`ui` handshake as [`Self::painted_last_frame`],
    /// consumed by [`TaskManApp::update_demand`]: together with the user's
    /// opt-in it is the gate on `TelemetryDemand::WIFI_DETAILS`, and thus on
    /// the one location-gated API TaskMan touches. Nothing is collected for
    /// a page that is not open — least of all for a window in the tray.
    perf_net_card_painted: bool,

    /// Frame-rate diagnostics (TASKMAN_FPS_PROBE=1): forces continuous
    /// repaints, measures achieved fps against the display's refresh rate.
    pub fps_probe: bool,
    /// Scripted scrolling and page switching (`TASKMAN_SCROLL_PROBE`); see
    /// [`ScrollProbe`].
    scroll_probe: Option<ScrollProbe>,
    pub last_frame: Option<std::time::Instant>,
    pub fps_window_start: std::time::Instant,
    pub fps_frames: u32,
    pub fps_ema_ms: f64,
    pub display_hz: Option<f32>,
    /// App-history disk snapshots are intentionally less frequent than
    /// telemetry samples; shutdown still performs a synchronous flush.
    last_app_history_save: std::time::Instant,
    /// Exact process identities that already had their saved scheduling rule
    /// evaluated. Pruned every snapshot so the set stays bounded.
    process_rules_applied: HashSet<ProcessIdentity>,
    process_rules_inflight: HashSet<ProcessIdentity>,
    process_rule_failures: HashMap<ProcessIdentity, u8>,
    process_rule_results: Arc<Mutex<Vec<ProcessRuleResult>>>,
    process_rules_enabled: bool,
    /// Child policies of the parents in the current snapshot, keyed by the
    /// parent's exact identity rather than a reusable PID.
    runtime_child_priority: HashMap<ProcessIdentity, RuntimeChildRule>,
    /// Explicit priority choices always beat automatic rules for that process
    /// generation. The value also supplies an unsaved parent priority to
    /// `ChildPriorityPolicy::Inherit`.
    manual_priority_overrides: HashMap<ProcessIdentity, PriorityClass>,
    /// Identities already evaluated for a parent policy. This keeps a policy
    /// edit limited to future children instead of rewriting existing ones.
    child_priority_seen: HashSet<ProcessIdentity>,
    /// Parent-derived priorities in a failed dispatch that may be retried.
    child_policy_retries: HashSet<ProcessIdentity>,
    /// Child core-type policies of the parents in the current snapshot,
    /// keyed by the parent's exact identity rather than a reusable PID.
    runtime_child_core_type: HashMap<ProcessIdentity, RuntimeChildCoreTypeRule>,
    /// Explicit core-type choices always beat automatic rules for that
    /// process generation. The value also supplies an unsaved parent core
    /// type to `ChildCoreTypePolicy::Inherit`.
    manual_core_type_overrides: HashMap<ProcessIdentity, CoreTypePreference>,
    /// Identities already evaluated for a parent core-type policy, so a
    /// policy edit stays limited to future children.
    child_core_type_seen: HashSet<ProcessIdentity>,
    /// Parent-derived core types in a failed dispatch that may be retried.
    child_core_type_retries: HashSet<ProcessIdentity>,
    /// Last known core-type preference per exact process identity: what a
    /// menu click or a saved rule applied, or what an on-open query read
    /// back. Pruned every snapshot like the rule sets above.
    core_type_state: HashMap<ProcessIdentity, CoreTypePreference>,
    /// Identities whose current core type was already queried or is in
    /// flight, so the per-frame menu draw spawns at most one query per
    /// process generation.
    core_type_queried: HashSet<ProcessIdentity>,
    #[allow(clippy::type_complexity)]
    core_type_results: Arc<Mutex<Vec<(ProcessIdentity, Option<CoreTypePreference>)>>>,
    /// Machine-wide integration state is queried off the UI thread. A stuck
    /// service/SCM must never freeze the Settings window.
    pub core_service_state: Option<tm_platform::actions::CoreServiceState>,
    pub task_manager_replacement_state: Option<tm_platform::actions::TaskManagerReplacementState>,
    advanced_state_result: Arc<Mutex<Option<AdvancedStateResult>>>,
    advanced_state_inflight: bool,
    advanced_state_last_refresh: Option<std::time::Instant>,
    #[cfg(target_os = "windows")]
    pub core_service_change_inflight: Arc<AtomicBool>,
    taskbar_monitor: Arc<tm_platform::taskbar_monitor::TaskbarMonitorHandle>,
    taskbar_config_applied: Option<tm_platform::taskbar_monitor::Config>,
    last_taskbar_interval_active: bool,
    pending_hidden_trim_at: Option<std::time::Instant>,
    pending_idle_trim_at: Option<std::time::Instant>,
    /// Last viewport outer/inner rects observed in `ui`, used to refresh the
    /// taskbar monitor when our own window moves or resizes (since own-process
    /// windows skip `EVENT_OBJECT_LOCATIONCHANGE` hooks).
    last_viewport_rects: Option<(Option<egui::Rect>, Option<egui::Rect>)>,
    /// Input/frame diagnostics enabled via `TASKMAN_INPUT_STATS=1`.
    input_stats: InputStatsRecorder,
    /// Icon prefetch gates for the pages that rebuild their rows every frame;
    /// see [`IconPrefetch`].
    pub icons_prefetch: IconPrefetch,
    accesskit_logged: bool,
    file_io_worker: Option<FileIoTrackingWorker>,
}

/// How often the GUI renews its `WhileRunning` session lease on the core
/// service's per-file I/O tracer (well inside the broker's 60 s idle window).
const FILE_IO_LEASE_RENEW_INTERVAL: std::time::Duration = std::time::Duration::from_secs(25);

struct FileIoTrackingState {
    mode: tm_core::settings::FileIoTrackingMode,
    generation: u64,
    shutdown: bool,
}

/// Off-UI-thread coordinator for background per-file I/O tracking.
///
/// * Sends an immediate sync after startup and whenever the setting changes.
/// * In `WhileRunning`, renews the session lease every 25 s regardless of
///   whether the main window is visible or minimized to the tray.
/// * In `OnDemand` and `Always`, parks on its condvar with zero wakeups once
///   synced.
/// * On clean shutdown, releases the `WhileRunning` lease immediately so the
///   service tears down the kernel tracer without waiting 60 s.
struct FileIoTrackingWorker {
    state: Arc<(Mutex<FileIoTrackingState>, std::sync::Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FileIoTrackingWorker {
    fn spawn(
        actions: Arc<dyn PlatformActions>,
        initial_mode: tm_core::settings::FileIoTrackingMode,
    ) -> std::io::Result<Self> {
        let state = Arc::new((
            Mutex::new(FileIoTrackingState {
                mode: initial_mode,
                generation: 1,
                shutdown: false,
            }),
            std::sync::Condvar::new(),
        ));
        let shared = Arc::clone(&state);
        let handle = std::thread::Builder::new()
            .name("tm-file-io-lease".into())
            .spawn(move || {
                use tm_core::settings::FileIoTrackingMode;
                let mut synced_generation = 0u64;
                loop {
                    let mode = {
                        let mut guard = tm_core::sync::lock(&shared.0);
                        loop {
                            if guard.shutdown {
                                let release = guard.mode == FileIoTrackingMode::WhileRunning;
                                drop(guard);
                                if release {
                                    actions.release_file_io_tracking_lease();
                                }
                                return;
                            }
                            if guard.generation != synced_generation {
                                synced_generation = guard.generation;
                                break guard.mode;
                            }
                            if guard.mode == FileIoTrackingMode::WhileRunning {
                                let (next, wait) = shared
                                    .1
                                    .wait_timeout(guard, FILE_IO_LEASE_RENEW_INTERVAL)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                guard = next;
                                if wait.timed_out()
                                    && !guard.shutdown
                                    && guard.mode == FileIoTrackingMode::WhileRunning
                                {
                                    break guard.mode;
                                }
                            } else {
                                guard = shared
                                    .1
                                    .wait(guard)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                        }
                    };
                    actions.sync_file_io_tracking(mode);
                }
            })?;
        Ok(Self {
            state,
            handle: Some(handle),
        })
    }

    fn set_mode(&self, mode: tm_core::settings::FileIoTrackingMode) {
        let mut guard = tm_core::sync::lock(&self.state.0);
        guard.mode = mode;
        guard.generation = guard.generation.wrapping_add(1);
        self.state.1.notify_all();
    }

    fn shutdown(&mut self) {
        {
            let mut guard = tm_core::sync::lock(&self.state.0);
            guard.shutdown = true;
            self.state.1.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FileIoTrackingWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct InputStatsRecorder {
    enabled: bool,
    window_start: std::time::Instant,
    causes: HashMap<(&'static str, u32), u32>,
    /// Table model rebuilds (`(snapshot, sort, filter, view)` key changed),
    /// counted for the Processes and Details pages. The repaint path must NOT
    /// rebuild them: a scroll frame changes neither the data nor the ordering,
    /// so the per-second count has to sit at the sample cadence and never at
    /// the frame rate. Saturating, because it is only reset while the probe is
    /// enabled and must never wrap.
    model_rebuilds: u32,
    /// Rows whose icon the frame memo answered without touching the cache, and
    /// the icon cache lookups the row loops actually made. Processes and
    /// Details report them; App History, Startup and Users are the pages that
    /// still resolve one icon per row uncached, so they are not part of these
    /// two numbers. The remaining pages paint no row icon at all.
    icon_memo_hits: u64,
    icon_lookups: u64,
    /// How many prefetches the pages issued from their row model rebuild and had
    /// at least one key for, and how many keys they handed over in total. On a
    /// cold cache a row paints an EMPTY icon cell until its answer arrives, so a
    /// prefetch is what moves that work off the paint path; the pair says how
    /// much of it left. Counted before the cache's own dedup, so a rebuild whose
    /// keys are all cached still counts here and is dropped there. Saturating
    /// like the rebuild count: they are only reset while the probe is enabled.
    icon_prefetch_calls: u32,
    icon_prefetch_keys: u64,
    /// Clipped-text measurements spent only to answer "is this cell clipped?".
    /// Details is the only page that reports them: Connections, Hosted
    /// services, Modules, Services, Startup, Threads and Users still measure
    /// every text cell through `text_cell`, into a table-local counter nothing
    /// reads. App History measures nothing — it paints through `heat_cells` and
    /// a raw `painter.text`.
    text_measures: u64,
}

impl InputStatsRecorder {
    fn from_env() -> Self {
        let enabled = std::env::var("TASKMAN_INPUT_STATS")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0");
        Self {
            enabled,
            window_start: std::time::Instant::now(),
            causes: HashMap::new(),
            model_rebuilds: 0,
            icon_memo_hits: 0,
            icon_lookups: 0,
            icon_prefetch_calls: 0,
            icon_prefetch_keys: 0,
            text_measures: 0,
        }
    }
}

/// Scripted input for measuring the cost of scrolling and switching pages
/// without a pointer (`TASKMAN_SCROLL_PROBE=<seconds per page>`).
///
/// Every frame it moves the pointer to the middle of the window and scrolls by
/// [`ScrollProbe::SPEED`] points per second of elapsed time (so the distance does
/// not depend on the frame rate and a fast renderer does not just pin the list
/// at one end), reversing every [`ScrollProbe::REVERSE`], and it walks the
/// row-icon pages in turn. Together with continuous repaints this is the
/// worst case a wheel or a scrollbar drag produces, and it works in a headless
/// compositor where synthetic pointer input never reaches the client — the
/// per-thread CPU in `/proc/<pid>/task` then says what scrolling costs.
struct ScrollProbe {
    per_tab: std::time::Duration,
    started: std::time::Instant,
    last: std::time::Instant,
    page: usize,
}

impl ScrollProbe {
    const REVERSE: std::time::Duration = std::time::Duration::from_secs(1);
    /// A brisk wheel: about 40 rows a second.
    const SPEED: f32 = 1200.0;
    const PAGES: [Tab; 6] = [
        Tab::Processes,
        Tab::Details,
        Tab::Users,
        Tab::AppHistory,
        Tab::Startup,
        Tab::Services,
    ];

    fn from_env() -> Option<Self> {
        let secs: f32 = std::env::var("TASKMAN_SCROLL_PROBE").ok()?.parse().ok()?;
        (secs > 0.0).then(|| {
            tracing::info!(
                secs,
                "scroll probe active (scripted wheel and page switches)"
            );
            Self {
                per_tab: std::time::Duration::from_secs_f32(secs),
                started: std::time::Instant::now(),
                last: std::time::Instant::now(),
                page: usize::MAX,
            }
        })
    }

    /// Inject this frame's input; returns the page to show when it changes.
    fn drive(&mut self, raw_input: &mut egui::RawInput) -> Option<Tab> {
        let elapsed = self.started.elapsed();
        let page =
            (elapsed.as_secs_f32() / self.per_tab.as_secs_f32()) as usize % Self::PAGES.len();
        let switched = (page != self.page).then(|| {
            self.page = page;
            tracing::info!(page = ?Self::PAGES[page], "scroll probe: page switch");
            Self::PAGES[page]
        });
        let now = std::time::Instant::now();
        let step = Self::SPEED * now.duration_since(self.last).as_secs_f32().min(0.1);
        self.last = now;
        if let Some(rect) = raw_input.screen_rect {
            let down = (elapsed.as_millis() / Self::REVERSE.as_millis()).is_multiple_of(2);
            raw_input
                .events
                .push(egui::Event::PointerMoved(rect.center()));
            raw_input.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, if down { -step } else { step }),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            });
        }
        switched
    }
}

/// Most icon keys one prefetch call hands over.
///
/// Deliberately a fraction of the texture cache's own cap (`CACHE_CAP` in
/// `icon_cache`): warming more keys than the cache can hold would evict the
/// icons this rebuild just resolved, and a rebuild is not a claim about rows the
/// user is looking at. The cap cuts in row order, which is the *top* of the list,
/// not the scrolled window — the visible rows resolve on the paint path when they
/// are not in this set, and rows past the cap are never warmed at all.
const ICON_PREFETCH_LIMIT: usize = 512;

/// The icon cache keys a page's row model asks for: its distinct image paths,
/// in row order, capped at [`ICON_PREFETCH_LIMIT`].
///
/// The prefetch rides the model rebuild rather than the paint, so this runs
/// once per rebuild: it dedups with one set instead of asking the cache per
/// row, and skips rows without an image (they paint the platform's default
/// application icon and have no key of their own).
pub(crate) fn icon_prefetch_keys<'a>(
    paths: impl IntoIterator<Item = Option<&'a str>>,
) -> Vec<String> {
    let mut seen: HashSet<&'a str> = HashSet::new();
    let mut keys: Vec<String> = Vec::new();
    for path in paths.into_iter().flatten() {
        if !seen.insert(path) {
            continue;
        }
        keys.push(path.to_string());
        if keys.len() == ICON_PREFETCH_LIMIT {
            break;
        }
    }
    keys
}

/// The icon prefetch gates of the pages that rebuild their rows every frame.
///
/// The Processes and Details pages rebuild their row model behind a cache key,
/// so their prefetch rides that rebuild and needs no gate of its own. App
/// History, Startup and Users re-derive their rows from the live data on every
/// frame instead, so handing the cache their keys unconditionally would put the
/// work this prefetch exists to remove back on the frame path. Each of them
/// remembers the data it last warmed and prefetches only when that changed: a
/// new sample or a new search.
#[derive(Default)]
pub struct IconPrefetch {
    /// App History: the sample and the search its rows were last warmed for.
    app_history: Option<(u64, String)>,
    /// Startup: the fetched list (its fetch timestamp, the list's only
    /// identity) and the search its rows were last warmed for.
    startup: Option<(std::time::Instant, String)>,
    /// Users: the sample, the display-model generation (an expanded session adds
    /// rows) and the search its rows were last warmed for.
    users: Option<((u64, u64), String)>,
}

/// Does `slot` hold anything other than `(generation, search)`?
///
/// The page prefetches when it does, and the gate then remembers what it
/// warmed. `generation` is whatever identifies the page's data: a sample
/// timestamp for a page built from the live snapshot, the fetch timestamp for
/// one built from a fetched list, and a tuple of that plus the display-model
/// generation where an expansion changes the rows. Both comparisons are cheap
/// enough to run on every frame; the string copy happens only on the rebuild.
fn prefetch_due<G: PartialEq + Copy>(
    slot: &mut Option<(G, String)>,
    generation: G,
    search: &str,
) -> bool {
    if slot
        .as_ref()
        .is_some_and(|(warmed, query)| *warmed == generation && query.as_str() == search)
    {
        return false;
    }
    *slot = Some((generation, search.to_string()));
    true
}

impl IconPrefetch {
    /// Whether the App History page's rows changed since the cache was warmed
    /// for them.
    pub fn app_history_due(&mut self, sample_ms: u64, search: &str) -> bool {
        prefetch_due(&mut self.app_history, sample_ms, search)
    }

    /// Whether the Startup page's rows changed since the cache was warmed for
    /// them.
    pub fn startup_due(&mut self, fetched_at: std::time::Instant, search: &str) -> bool {
        prefetch_due(&mut self.startup, fetched_at, search)
    }

    /// Whether the Users page's rows changed since the cache was warmed for
    /// them.
    ///
    /// Expansion is part of the identity here, unlike a page built purely from
    /// the snapshot: a session's app rows only exist while it is expanded, so
    /// clicking it creates icon-bearing rows without a new sample or a new
    /// search — the gate would stay shut and those rows would stream in exactly
    /// as before. `model_generation` is the display-model counter the Processes
    /// state bumps on every structural change.
    pub fn users_due(&mut self, sample_ms: u64, model_generation: u64, search: &str) -> bool {
        prefetch_due(&mut self.users, (sample_ms, model_generation), search)
    }
}

impl TaskManApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mock: bool,
        settings: Settings,
        initial_tab: Option<String>,
    ) -> Self {
        // Publish the glyph-weight choice BEFORE the first visuals install,
        // so the very first frame already rasterizes at the chosen weight.
        crate::theme::set_text_smoothing(settings.text_smoothing);
        apply_theme(&cc.egui_ctx, settings.theme);
        if settings.ui_zoom != 1.0 {
            cc.egui_ctx.set_zoom_factor(settings.ui_zoom);
        }
        if settings.always_on_top {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
        }
        let startup_always_on_top = settings.always_on_top;

        // Active UI language: resolved from the persisted choice against the
        // OS-detected locale.
        i18n::set_lang(settings.language.resolve());

        let ctx = cc.egui_ctx.clone();

        let taskbar_monitor = Arc::new(
            tm_platform::taskbar_monitor::TaskbarMonitorHandle::new_with_visibility_notifier(
                Arc::new(|_action| {
                    #[cfg(target_os = "windows")]
                    match _action {
                        tm_platform::taskbar_monitor::Action::PrepareMain => {
                            crate::signal_prepare_window();
                        }
                        tm_platform::taskbar_monitor::Action::OpenMain => {
                            crate::signal_tray(crate::TRAY_ACTION_OPEN);
                        }
                        tm_platform::taskbar_monitor::Action::OpenSettings => {
                            crate::signal_tray(crate::TRAY_ACTION_SETTINGS);
                        }
                        tm_platform::taskbar_monitor::Action::Exit => {
                            crate::signal_tray(crate::TRAY_ACTION_EXIT);
                        }
                    }
                }),
                Arc::new({
                    let ctx = ctx.clone();
                    move || ctx.request_repaint()
                }),
            ),
        );

        // ---- engine: parked until the first frame completes ----------------
        // The notifier makes sampling event-driven: every publication wakes
        // the UI exactly once instead of the old double-poll per interval.
        let interval = settings.update_speed.interval();
        let tb_engine: Arc<std::sync::OnceLock<EngineHandle>> =
            Arc::new(std::sync::OnceLock::new());
        let notifier: tm_core::engine::NotifyFn = {
            let ctx = ctx.clone();
            let tb_engine = tb_engine.clone();
            let tb_handle = taskbar_monitor.clone();
            Arc::new(move || {
                if let Some(eng) = tb_engine.get()
                    && let Some(snap) = eng.latest()
                {
                    tb_handle.update_metrics_from_snapshot(&snap);
                }
                ctx.request_repaint();
            })
        };
        let factory: tm_core::engine::CollectorFactory = if mock {
            Box::new(|| Box::new(tm_core::mock::MockCollector::new()))
        } else {
            Box::new(tm_platform::create_collector)
        };
        let (engine, _join) = tm_core::engine::spawn_lazy(factory, interval, Some(notifier))
            .expect("failed to spawn sampling engine");
        let _ = tb_engine.set(engine.clone());
        if settings.update_speed == tm_core::settings::UpdateSpeed::Paused {
            engine.pause();
        }
        crate::StartupTrace::mark("engine_spawned_lazy");

        // ---- cheap platform surface only -----------------------------------
        // Never construct a collector just to get actions (§4.3).
        let actions = create_app_actions(mock);
        let is_elevated = actions.elevation_status();

        // Frame-rate diagnostics: TASKMAN_FPS_PROBE=1 forces a continuous
        // frame stream and overlays/logs the achieved rate vs display Hz.
        let input_stats = InputStatsRecorder::from_env();
        let fps_probe = std::env::var("TASKMAN_FPS_PROBE")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0");
        let display_hz = if fps_probe {
            tm_platform::display_refresh_hz()
        } else {
            None
        };
        if fps_probe {
            tracing::info!(?display_hz, "fps probe active (continuous repaints)");
            // Keep the window visible: an occluded window gets its presents
            // throttled by the compositor, which would corrupt the
            // measurement.
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
        }
        // Diagnostics: open a dialog right away (TASKMAN_DIALOG=settings|run|end_task|dump)
        // or select a Performance resource by key (TASKMAN_PERF=<key>) so UI
        // tests can capture them without input automation.
        let open_dialog = std::env::var("TASKMAN_DIALOG").unwrap_or_default();
        let (show_settings, run_dialog_open, pending_process_end, active_dump) =
            match open_dialog.as_str() {
                "settings" => (true, false, None, None),
                "run" => (false, true, None, None),
                "dump" => {
                    let tracker = Arc::new(tm_core::model::DumpProgressTracker::new());
                    tracker.set_bytes_written(184_000_000);
                    (
                        false,
                        false,
                        None,
                        Some(ActiveDump {
                            dump_type: tm_core::model::DumpType::Full,
                            is_live_kernel: false,
                            tracker,
                            started_at: std::time::Instant::now(),
                            current: Arc::new(Mutex::new(ActiveDumpTargetInfo {
                                index: 1,
                                total: 1,
                                pid: 14208,
                                process_name: "chrome.exe".into(),
                                path: std::path::PathBuf::from(
                                    r"C:\Users\User\Documents\chrome_14208.dmp",
                                ),
                                total_bytes_estimate: Some(420_000_000),
                            })),
                            outcome: Arc::new(Mutex::new(None)),
                        }),
                    )
                }
                "end_task" => (
                    false,
                    false,
                    Some(PendingProcessEnd {
                        force: false,
                        targets: vec![
                            (
                                ProcessIdentity {
                                    pid: 18412,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 13940,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 21860,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 22164,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 3552,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 7316,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 8800,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 9120,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 10452,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 11200,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                            (
                                ProcessIdentity {
                                    pid: 12500,
                                    start_epoch_s: None,
                                },
                                "Claude".into(),
                            ),
                        ],
                        tree: false,
                    }),
                    None,
                ),
                _ => (false, false, None, None),
            };
        // The persisted resource key survives restarts; `TASKMAN_PERF` stays a
        // diagnostic override for UI tests and captures. An unknown key (a
        // removed adapter, a stale config) falls back to the first card in
        // `performance::show`.
        let perf_selected_key = std::env::var("TASKMAN_PERF")
            .ok()
            .filter(|key| !key.trim().is_empty())
            .unwrap_or_else(|| settings.perf_selected_key.clone());

        // History capacity sized for the largest configured window at the
        // fastest interval (implement.md §14.3); recomputed on changes.
        let min_interval_s = history_min_interval_s();
        let history_cap = history_cap_for(settings.graph_seconds, min_interval_s);

        // App history loads on a worker; observations wait for it (ms-scale).
        // A mock session must not leave fabricated usage in the real store.
        let history_path = tm_core::settings::taskman_data_dir().join("app-history.json");
        let app_history_db = if mock {
            tm_core::AppHistoryDb::in_memory()
        } else {
            tm_core::AppHistoryDb::open_deferred(history_path)
        };
        // One JSON read that no first frame can show: its only consumer is the
        // Startup tab, whose items arrive from an asynchronous fetch that has
        // not even started yet. Deferred behind `StartupTask::LoadStartupImpact`
        // so it stays off the path to the window becoming visible.
        let startup_impact_path = if mock {
            // A mock session must not read (or later write) the real store.
            None
        } else {
            Some(tm_core::settings::taskman_data_dir().join("startup-impact.json"))
        };

        // Details tab column visibility/order live in the settings file;
        // apply them before the first frame so telemetry demand and the
        // first render already match the user's saved layout.
        let mut details_state = crate::tabs::details::State::default();
        details_state.apply_saved_prefs(
            settings.col_visible.get("details"),
            settings.col_order.get("details").map(Vec::as_slice),
        );
        // The Details tree is the Name column's third sort state, and that
        // state has no ascending flag to live in, so it rides in the general
        // section instead. It must be applied even when no `[sort]` entry
        // exists — a config migrated from the old `details_tree_view` switch
        // has exactly that shape, and dropping it would silently discard the
        // user's tree preference.
        let saved = settings.table_sort.get("details");
        details_state.apply_saved_sort(
            saved.map_or("name", |sort| sort.column.as_str()),
            saved.is_none_or(|sort| sort.ascending),
            settings.details_tree_hierarchical,
        );

        let mut processes_state = crate::tabs::processes::State::new();
        if let Some(order) = settings.col_order.get("processes") {
            processes_state.apply_saved_order(order);
        }
        // The id list is the page's own, in LOGICAL order: a hardcoded copy
        // here silently stopped persisting the sort of every column added
        // after it was written.
        if let Some(sort) = restored_sort(
            &settings,
            "processes",
            &crate::tabs::processes::column_ids(),
        ) {
            processes_state.sort_col = sort.column;
            processes_state.ascending = sort.ascending;
        }
        // After the sort: a restored sort on an optional column that is not
        // on falls back to Name.
        if let Some(visible) = settings.col_visible.get("processes") {
            processes_state.apply_saved_visibility(visible);
        }
        let startup_sort =
            restored_sort(&settings, "startup", &["name", "pub", "status", "impact"])
                .unwrap_or_else(|| crate::widgets::tablekit::SortState::new(0, true));
        let services_sort =
            restored_sort(&settings, "services", &crate::tabs::services::COLUMN_IDS)
                .unwrap_or_else(|| crate::widgets::tablekit::SortState::new(0, true));
        let drivers = crate::tabs::drivers::State::new(restored_sort(
            &settings,
            "drivers",
            &crate::tabs::drivers::COLUMN_IDS,
        ));
        // The id list is the page's own, in LOGICAL order — a hardcoded copy
        // silently stops persisting the sort of every column added after it.
        let users_sort = restored_sort(&settings, "users", &crate::tabs::users::column_ids())
            .unwrap_or_else(|| crate::widgets::tablekit::SortState::new(0, true));
        let mut users_value_order = crate::tabs::value_columns::default_order();
        if let Some(order) = settings.col_order.get("users") {
            crate::tabs::value_columns::apply_saved(&mut users_value_order, order);
        }
        let app_history_sort =
            restored_sort(&settings, "apphistory", &["name", "cpu", "net", "notif"])
                .unwrap_or_else(|| crate::widgets::tablekit::SortState::new(1, false));

        // Start page: CLI/diagnostic override wins, otherwise the setting.
        let tab = initial_tab
            .as_deref()
            .and_then(tab_from_cli)
            .or_else(|| Tab::from_key(&settings.default_start_page))
            .unwrap_or(Tab::Processes);

        let toasts: Arc<ToastQueue> = Arc::new(Mutex::new(Vec::new()));
        // A replacement registration that names a missing executable is not
        // a cosmetic inconsistency: Windows then fails to launch the
        // debugger command and Ctrl+Shift+Esc opens NOTHING, not even the
        // built-in Task Manager. Check once per start, off the startup path.
        #[cfg(target_os = "windows")]
        if !mock {
            check_task_manager_replacement(&actions, &toasts, &ctx);
        }
        let executor = ActionExecutor::start();
        if executor.is_none() {
            tracing::error!("action workers could not start; blocking controls are disabled");
        }

        let app = Self {
            engine,
            actions,
            is_elevated,
            shared: SharedState {
                settings_writer: SettingsWriter::start(),
                settings,
                services_cache: Arc::new(Mutex::new(None)),
                startup_cache: Arc::new(Mutex::new(None)),
                startup_error: Arc::default(),
                startup_derived: Arc::default(),
                sessions_cache: Arc::new(Mutex::new(None)),
                sessions_error: Arc::default(),
                icons: crate::icon_cache::IconCache::default(),
                toasts,
                executor,
                services_fetch: InFlight::default(),
                startup_fetch: InFlight::default(),
                sessions_fetch: InFlight::default(),
                service_control: InFlight::default(),
                dump_write: InFlight::default(),
            },
            history: Vec::with_capacity(history_cap + 8),
            history_cap,
            app_history_db,
            process_history_cache: Default::default(),
            startup_impact: None,
            startup_impact_tracker: None,
            tab,
            show_settings,
            show_help: false,
            run_dialog_open,
            run_dialog_text: String::new(),
            run_elevated: false,
            ticks_seen: 0,
            affinity_dialog: None,
            startup_props: None,
            selected_startup_id: None,
            proc_props: None,
            svc_jump: Arc::new(Mutex::new(None)),
            search: String::new(),
            processes_state,
            perf_selected_key,
            perf_jump_to: None,
            perf_cache: crate::tabs::performance::Cache::default(),
            details_state,
            startup_sort,
            startup_view: crate::tabs::startup::ViewCache::default(),
            services_sort,
            services_view: crate::tabs::services::ViewCache::default(),
            users_sort,
            users_cache: crate::tabs::users::Cache::default(),
            users_value_order,
            app_history_sort,
            app_history_cache: crate::tabs::app_history::Cache::default(),
            selection: crate::selection::Selection::default(),
            select_all_requested: false,
            title_bar_applied: None,
            mica_active: false,
            accent_applied: None,
            #[cfg(target_os = "windows")]
            native_topmost_applied: None,
            startup_always_on_top,
            selected_user: None,
            pending_session_logoff: None,
            pending_service_control: None,
            pending_app_history_clear: false,
            pending_process_end,
            pending_uac_virtualization: None,
            active_dump,
            pending_dump_pick: None,
            services_selected_name: None,
            drivers,
            autoruns: crate::tabs::autoruns::State::default(),
            pending_details_focus: None,
            scroll_to_pid: None,
            engine_started: false,
            startup_work: startup_tasks(startup_impact_path).into(),
            frame_painted: false,
            first_frame_logged: false,
            last_demand_bits: 0,
            // Assume visible until a frame proves otherwise: a normal launch
            // paints immediately, and a `--minimized-to-tray` launch settles
            // onto the hidden path one tick later.
            painted_last_frame: true,
            perf_net_card_painted: false,
            surface_visible: true,
            surface_refresh_due: false,
            fps_probe,
            scroll_probe: ScrollProbe::from_env(),
            last_frame: None,
            fps_window_start: std::time::Instant::now(),
            fps_frames: 0,
            fps_ema_ms: 0.0,
            display_hz,
            last_app_history_save: std::time::Instant::now(),
            process_rules_applied: HashSet::new(),
            process_rules_inflight: HashSet::new(),
            process_rule_failures: HashMap::new(),
            process_rule_results: Arc::new(Mutex::new(Vec::new())),
            process_rules_enabled: !mock,
            runtime_child_priority: HashMap::new(),
            manual_priority_overrides: HashMap::new(),
            child_priority_seen: HashSet::new(),
            child_policy_retries: HashSet::new(),
            runtime_child_core_type: HashMap::new(),
            manual_core_type_overrides: HashMap::new(),
            child_core_type_seen: HashSet::new(),
            child_core_type_retries: HashSet::new(),
            core_type_state: HashMap::new(),
            core_type_queried: HashSet::new(),
            core_type_results: Arc::new(Mutex::new(Vec::new())),
            core_service_state: None,
            task_manager_replacement_state: None,
            advanced_state_result: Arc::new(Mutex::new(None)),
            advanced_state_inflight: false,
            advanced_state_last_refresh: None,
            #[cfg(target_os = "windows")]
            core_service_change_inflight: Arc::new(AtomicBool::new(false)),
            taskbar_monitor,
            taskbar_config_applied: None,
            last_taskbar_interval_active: false,
            pending_hidden_trim_at: None,
            pending_idle_trim_at: Some(
                std::time::Instant::now() + std::time::Duration::from_secs(3),
            ),
            last_viewport_rects: None,
            input_stats,
            icons_prefetch: IconPrefetch::default(),
            accesskit_logged: false,
            file_io_worker: None,
        };
        // Icon workers wake the UI when an answer lands. Registering the
        // context spawns nothing: the workers still start on the first request.
        app.shared.icons.set_repaint_context(&cc.egui_ctx);
        // The creator is about to return: everything from here on is the first
        // pass plus whatever the renderer still needs before the window can be
        // shown.
        crate::StartupTrace::mark("app_constructed");
        app
    }

    pub fn poll_advanced_state(&mut self, ctx: &egui::Context) {
        if let Some(result) = tm_core::sync::lock(&self.advanced_state_result).take() {
            let was_running = matches!(
                self.core_service_state,
                Some(tm_platform::actions::CoreServiceState::Running { .. })
            );
            let now_running = matches!(
                result.core_service,
                tm_platform::actions::CoreServiceState::Running { .. }
            );
            self.core_service_state = Some(result.core_service);
            self.task_manager_replacement_state = Some(result.task_manager);
            self.advanced_state_inflight = false;
            self.advanced_state_last_refresh = Some(std::time::Instant::now());
            if !was_running && now_running {
                // Core service just came online (e.g. after Install/Repair):
                // push the user's per-file I/O tracking mode right away.
                self.sync_file_io_tracking_setting();
            }
        }

        let due = self
            .advanced_state_last_refresh
            .is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(3));
        if due && !self.advanced_state_inflight {
            let actions = self.actions.clone();
            let result = self.advanced_state_result.clone();
            let wake = ctx.clone();
            match std::thread::Builder::new()
                .name("tm-advanced-state".into())
                .spawn(move || {
                    let state = AdvancedStateResult {
                        core_service: actions.core_service_state(),
                        task_manager: actions.task_manager_replacement_state(),
                    };
                    *tm_core::sync::lock(&result) = Some(state);
                    wake.request_repaint();
                }) {
                Ok(_) => self.advanced_state_inflight = true,
                Err(error) => tracing::warn!(%error, "cannot start advanced-state query"),
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_secs(3));
    }

    /// Pull the newest snapshot into local history buffers (called once per
    /// actual repaint — the engine notifier guarantees freshness).
    fn poll_engine(&mut self, ctx: &egui::Context) -> Option<Arc<Snapshot>> {
        let latest = self.engine.latest()?;

        // Core-type queries the context menus spawned: record what they read
        // back, unless a click or rule already recorded a newer answer for
        // that identity (an in-flight query may predate it). Drained here on
        // every repaint, not just on snapshot ticks, so the radio checkmark
        // updates even while paused.
        let queried = std::mem::take(&mut *tm_core::sync::lock(&self.core_type_results));
        for (identity, preference) in queried {
            if let Some(preference) = preference {
                self.core_type_state.entry(identity).or_insert(preference);
            }
        }

        if latest.timestamp_ms != self.history.last().map_or(0, |h| h.t_ms) {
            let pt = HistoryPoint {
                t_ms: latest.timestamp_ms,
                cpu_available: latest.cpu.utilization_pct_available,
                cpu_total: latest.cpu.utilization_pct,
                cpu_kernel: latest.cpu.kernel_pct,
                per_core: latest.cpu.per_core_pct.clone(),
                per_core_kernel: latest.cpu.per_core_kernel_pct.clone(),
                mem_used_bytes: latest.memory.used_bytes,
                mem_total_bytes: latest.memory.total_bytes,
                commit_used_bytes: latest.memory.commit_used_bytes,
                commit_limit_bytes: latest.memory.commit_total_bytes,
                disks: latest
                    .disks
                    .iter()
                    // Preserve unavailable activity as a gap in the chart, and
                    // the rates' own measurement state with them.
                    .map(|d| {
                        let mount = d.mount.clone();
                        (
                            mount,
                            d.active_pct,
                            d.read_bps,
                            d.write_bps,
                            d.rates_measured,
                        )
                    })
                    .collect(),
                nets: latest
                    .networks
                    .iter()
                    .map(|n| (n.name.clone(), n.recv_bps, n.sent_bps))
                    .collect(),
                gpus: latest
                    .gpus
                    .iter()
                    .map(|g| GpuHistoryPoint {
                        id: g.id,
                        util_pct_available: g.util_pct_available,
                        util_pct: g.util_pct,
                        dedicated_mem_available: g.dedicated_mem_available,
                        shared_mem_available: g.shared_mem_available,
                        dedicated_used_bytes: g.dedicated_used_bytes,
                        shared_used_bytes: g.shared_used_bytes,
                    })
                    .collect(),
                gpu_engines: latest
                    .gpus
                    .iter()
                    .flat_map(|g| {
                        g.engines
                            .iter()
                            .map(move |e| (g.id, e.name.clone(), e.util_pct))
                    })
                    .collect(),
            };
            push_history_point(&mut self.history, self.history_cap, pt);
            self.prefetch_snapshot_icons(&latest);

            // Feed the persistent app-history database.
            let interval_s = self.engine.interval().as_secs_f64().max(0.05);
            self.app_history_db.observe(&latest, interval_s);

            for process in &latest.processes {
                if !process.synthetic {
                    let unchanged = self
                        .process_history_cache
                        .get(&process.pid)
                        .is_some_and(|(n, d)| *n == process.name && *d == process.display);
                    if !unchanged {
                        self.process_history_cache
                            .insert(process.pid, (process.name.clone(), process.display.clone()));
                    }
                }
            }
            if self.process_history_cache.len() > 4096 {
                self.process_history_cache.clear();
            }
            // Startup impact is measured between the first sample and the end
            // of the boot window. The tracker is created from the FIRST
            // snapshot's uptime: an app started long after boot never opens a
            // window and never fabricates a measurement.
            let tracker = self.startup_impact_tracker.get_or_insert_with(|| {
                tm_core::StartupImpactTracker::new(
                    latest.system.uptime_s,
                    latest.system.boot_epoch_s,
                )
            });
            if tracker.is_active() {
                tracker.observe(&latest);
                if !tracker.is_active() {
                    // Window closed: fold the measurements into the store and
                    // drop the per-tick state. The store is loaded before the
                    // engine can publish a first sample, so a measurement can
                    // never land in a queue that has no store behind it yet.
                    if let Some(store) = &mut self.startup_impact {
                        store.merge(tracker.totals());
                        if !store.is_empty() {
                            store.save();
                        }
                    }
                    tracing::info!(
                        images = tracker.totals().len(),
                        "startup window closed; startup impact measured"
                    );
                }
            }
            self.apply_saved_process_rules(&latest, ctx);
            // Rows that exited leave the selection with them, so the toolbar
            // never offers to end a process that is already gone and a
            // recycled pid can never inherit a selection.
            if !self.selection.is_empty() {
                let snapshot = latest.clone();
                self.selection.retain_live(|identity| {
                    snapshot.process(identity.pid).is_some_and(|process| {
                        !process.synthetic
                            && (process.creation_identity().is_none()
                                || process.creation_identity() == identity.start_epoch_s)
                    })
                });
            }

            self.ticks_seen += 1;
            Some(latest)
        } else {
            None
        }
    }

    fn apply_saved_process_rules(&mut self, snapshot: &Snapshot, ctx: &egui::Context) {
        if !self.process_rules_enabled {
            return;
        }

        let incomplete_parents = snapshot
            .processes
            .iter()
            .filter(|process| process.creation_identity().is_none() || process.exe_path.is_none())
            .map(|process| process.pid)
            .collect::<HashSet<_>>();
        let mut identities_by_pid = HashMap::new();
        let live = snapshot
            .processes
            .iter()
            .filter_map(|process| {
                process.creation_identity().map(|start_epoch_s| {
                    let identity = ProcessIdentity {
                        pid: process.pid,
                        start_epoch_s: Some(start_epoch_s),
                    };
                    identities_by_pid.insert(process.pid, identity.clone());
                    identity
                })
            })
            .collect::<HashSet<_>>();
        self.process_rules_applied
            .retain(|identity| live.contains(identity));
        self.process_rules_inflight
            .retain(|identity| live.contains(identity));
        self.process_rule_failures
            .retain(|identity, _| live.contains(identity));
        self.manual_priority_overrides
            .retain(|identity, _| live.contains(identity));
        self.child_priority_seen
            .retain(|identity| live.contains(identity));
        self.child_policy_retries
            .retain(|identity| live.contains(identity));
        self.manual_core_type_overrides
            .retain(|identity, _| live.contains(identity));
        self.child_core_type_seen
            .retain(|identity| live.contains(identity));
        self.child_core_type_retries
            .retain(|identity| live.contains(identity));
        self.core_type_state
            .retain(|identity, _| live.contains(identity));
        self.core_type_queried
            .retain(|identity| live.contains(identity));

        let completed = std::mem::take(&mut *tm_core::sync::lock(&self.process_rule_results));
        for result in completed {
            self.process_rules_inflight.remove(&result.identity);
            if let Some(error) = result.error {
                let failures = self
                    .process_rule_failures
                    .entry(result.identity.clone())
                    .or_default();
                *failures = failures.saturating_add(1);
                if *failures == 3 {
                    tracing::warn!(
                        pid = result.identity.pid,
                        %error,
                        "saved process scheduling rule failed after three attempts"
                    );
                    self.shared.toast_alert(i18n::trf(
                        K::SavedProcessRuleFailed,
                        &[&result.identity.pid.to_string(), &error],
                    ));
                }
            } else {
                self.process_rule_failures.remove(&result.identity);
                self.child_policy_retries.remove(&result.identity);
                self.child_core_type_retries.remove(&result.identity);
                if let Some(core_type) = result.core_type {
                    self.core_type_state
                        .insert(result.identity.clone(), core_type);
                }
                self.process_rules_applied.insert(result.identity);
            }
        }

        let mut active_child_rules = HashMap::new();
        let mut active_child_core_type_rules = HashMap::new();
        for parent in &snapshot.processes {
            if parent.pid == std::process::id() {
                continue;
            }
            let (Some(start_epoch_s), Some(path)) = (parent.creation_identity(), &parent.exe_path)
            else {
                continue;
            };
            let key = tm_core::settings::process_rule_key(path);
            let Some(rule) = self.shared.settings.process_rules.get(&key) else {
                continue;
            };
            let identity = ProcessIdentity {
                pid: parent.pid,
                start_epoch_s: Some(start_epoch_s),
            };
            if let Some(policy) = rule.child_priority {
                let parent_priority = self
                    .manual_priority_overrides
                    .get(&identity)
                    .copied()
                    .or(rule.priority);
                active_child_rules.insert(
                    identity.clone(),
                    RuntimeChildRule {
                        policy,
                        parent_priority,
                    },
                );
            }
            if let Some(policy) = rule.child_core_type {
                let parent_core_type = self
                    .manual_core_type_overrides
                    .get(&identity)
                    .copied()
                    .or(rule.core_type);
                active_child_core_type_rules.insert(
                    identity,
                    RuntimeChildCoreTypeRule {
                        policy,
                        parent_core_type,
                    },
                );
            }
        }
        self.runtime_child_priority = active_child_rules;
        self.runtime_child_core_type = active_child_core_type_rules;

        let mut pending = Vec::new();
        for process in &snapshot.processes {
            // A rule saved against taskman.exe would otherwise be replayed
            // against THIS copy on every launch. The platform layer refuses
            // it (it would throttle the thread that carries every keystroke
            // on the desktop), so without this the only effect is three
            // failed attempts and a toast, every single start.
            if process.pid == std::process::id() {
                continue;
            }
            let Some(start_epoch_s) = process.creation_identity() else {
                continue;
            };
            // Defer all rule application until the child's own exe_path is
            // known. Applying a parent's child_priority now would mark the
            // identity as applied and permanently skip the child's own saved
            // rules once exe_path arrives.
            if process.exe_path.is_none() {
                continue;
            }
            let identity = ProcessIdentity {
                pid: process.pid,
                start_epoch_s: Some(start_epoch_s),
            };
            if self.process_rules_applied.contains(&identity)
                || self.process_rules_inflight.contains(&identity)
                || self
                    .process_rule_failures
                    .get(&identity)
                    .copied()
                    .unwrap_or(0)
                    >= 3
            {
                continue;
            }
            let own_rule = process.exe_path.as_deref().and_then(|path| {
                let key = tm_core::settings::process_rule_key(path);
                self.shared.settings.process_rules.get(&key).cloned()
            });
            let first_seen = !self.child_priority_seen.contains(&identity);
            let retry_child_policy = self.child_policy_retries.contains(&identity);
            let parent_rule = if first_seen || retry_child_policy {
                process.ppid.and_then(|ppid| {
                    let parent_identity = identities_by_pid.get(&ppid)?;
                    // A recycled PPID must not match: the parent must have
                    // started no later than the child.
                    if !tm_core::model::parent_start_is_plausible(
                        parent_identity.start_epoch_s,
                        Some(start_epoch_s),
                    ) {
                        return None;
                    }
                    self.runtime_child_priority.get(parent_identity).copied()
                })
            } else {
                None
            };
            let first_seen_core_type = !self.child_core_type_seen.contains(&identity);
            let retry_child_core_type = self.child_core_type_retries.contains(&identity);
            let parent_core_type_rule = if first_seen_core_type || retry_child_core_type {
                process.ppid.and_then(|ppid| {
                    let parent_identity = identities_by_pid.get(&ppid)?;
                    // A recycled PPID must not match: the parent must have
                    // started no later than the child.
                    if !tm_core::model::parent_start_is_plausible(
                        parent_identity.start_epoch_s,
                        Some(start_epoch_s),
                    ) {
                        return None;
                    }
                    self.runtime_child_core_type.get(parent_identity).copied()
                })
            } else {
                None
            };
            // Missing parent metadata must not make a child permanently miss
            // a policy that was already saved for that parent image.
            let wait_for_parent = process
                .ppid
                .is_some_and(|ppid| incomplete_parents.contains(&ppid));
            let resolution = resolve_automatic_priority(
                own_rule.as_ref().and_then(|rule| rule.priority),
                self.manual_priority_overrides.contains_key(&identity),
                parent_rule,
            );
            let core_type_resolution = resolve_automatic_core_type(
                own_rule.as_ref().and_then(|rule| rule.core_type),
                self.manual_core_type_overrides.contains_key(&identity),
                parent_core_type_rule,
            );
            let effective_rule = ProcessRule {
                priority: resolution.priority,
                affinity_mask: own_rule.as_ref().and_then(|rule| rule.affinity_mask),
                child_priority: None,
                child_core_type: None,
                // A saved core type only means something on a hybrid CPU;
                // on a uniform machine applying it would fail every tick.
                core_type: if snapshot.cpu.is_hybrid {
                    core_type_resolution.core_type
                } else {
                    None
                },
            };
            if !wait_for_parent {
                self.child_priority_seen.insert(identity.clone());
                self.child_core_type_seen.insert(identity.clone());
            }
            if resolution.from_child_policy {
                self.child_policy_retries.insert(identity.clone());
            } else {
                self.child_policy_retries.remove(&identity);
            }
            if core_type_resolution.from_child_policy && snapshot.cpu.is_hybrid {
                self.child_core_type_retries.insert(identity.clone());
            } else {
                self.child_core_type_retries.remove(&identity);
            }
            if !effective_rule.is_empty() {
                pending.push((identity, effective_rule));
            }
        }

        for (identity, rule) in pending {
            self.process_rules_inflight.insert(identity.clone());
            let actions = self.actions.clone();
            let results = self.process_rule_results.clone();
            let dispatch_results = self.process_rule_results.clone();
            let completed_identity = identity.clone();
            let queued_identity = identity.clone();
            let job = move || {
                let outcome = (|| -> Result<(), tm_core::TmError> {
                    // A refused priority must not cost the rule its affinity,
                    // so it is reported at the end.
                    let priority = rule.priority.map_or(Ok(()), |priority| {
                        actions.set_priority_checked(identity.pid, identity.start_epoch_s, priority)
                    });
                    if let Some(saved_mask) = rule.affinity_mask {
                        let system_mask = actions.system_affinity_mask()?;
                        let mask = saved_mask & system_mask;
                        if mask == 0 {
                            return Err(tm_core::TmError::platform(
                                "saved process affinity",
                                "saved mask has no processors available on this system",
                            ));
                        }
                        actions.set_affinity_mask_checked(
                            identity.pid,
                            identity.start_epoch_s,
                            mask,
                        )?;
                    }
                    if let Some(preference) = rule.core_type {
                        actions.set_core_type_checked(
                            identity.pid,
                            identity.start_epoch_s,
                            preference,
                        )?;
                    }
                    priority
                })();
                tm_core::sync::lock(&results).push(ProcessRuleResult {
                    identity: completed_identity,
                    error: outcome.err().map(|error| error.to_string()),
                    core_type: rule.core_type,
                });
            };
            let wake_ctx = ctx.clone();
            match &self.shared.executor {
                Some(executor) => {
                    if !executor.run_quiet(move || wake_ctx.request_repaint(), job) {
                        self.process_rules_inflight.remove(&queued_identity);
                        tm_core::sync::lock(&dispatch_results).push(ProcessRuleResult {
                            identity: queued_identity,
                            error: Some(i18n::tr(K::ActionQueueFull).to_string()),
                            core_type: None,
                        });
                    }
                }
                None => {
                    drop(job);
                    self.process_rules_inflight.remove(&queued_identity);
                    tm_core::sync::lock(&dispatch_results).push(ProcessRuleResult {
                        identity: queued_identity,
                        error: Some(i18n::tr(K::ActionFailed).to_string()),
                        core_type: None,
                    });
                }
            }
        }
    }

    /// Record a direct user choice before its asynchronous action starts, so
    /// later automatic evaluations cannot overwrite that choice.
    pub(crate) fn record_manual_priority_overrides(
        &mut self,
        targets: &[ProcessIdentity],
        priority: PriorityClass,
    ) {
        for identity in targets {
            self.manual_priority_overrides
                .insert(identity.clone(), priority);
            self.child_policy_retries.remove(identity);
        }
    }

    /// Record a direct core-type choice optimistically, before its
    /// asynchronous action starts, so the menu radios reflect it on the very
    /// next frame. A failed action reports itself by toast, like priority.
    pub(crate) fn record_core_type_overrides(
        &mut self,
        targets: &[ProcessIdentity],
        preference: CoreTypePreference,
    ) {
        for identity in targets {
            self.core_type_state.insert(identity.clone(), preference);
            self.manual_core_type_overrides
                .insert(identity.clone(), preference);
            self.child_core_type_retries.remove(identity);
        }
    }

    /// The core-type preference the menu radios should tick for `identity`:
    /// the last recorded or queried answer. `None` while the on-open query
    /// is still in flight or when the process carries a custom restriction
    /// that matches no tier — no radio ticks rather than a guessed one.
    pub(crate) fn core_type_of(&self, identity: &ProcessIdentity) -> Option<CoreTypePreference> {
        self.core_type_state.get(identity).copied()
    }

    /// Spawn the one-shot query that reads a process's CURRENT core-type
    /// preference when its context menu opens. At most one query per process
    /// generation: the per-frame menu draw must not re-spawn it.
    pub(crate) fn query_core_type_once(&mut self, identity: &ProcessIdentity, ctx: &egui::Context) {
        if !self.core_type_queried.insert(identity.clone()) {
            return;
        }
        let actions = self.actions.clone();
        let results = self.core_type_results.clone();
        let query_identity = identity.clone();
        let job = move || {
            let preference = actions
                .get_core_type_checked(query_identity.pid, query_identity.start_epoch_s)
                .ok()
                .flatten();
            tm_core::sync::lock(&results).push((query_identity, preference));
        };
        let wake_ctx = ctx.clone();
        let queued =
            self.shared.executor.as_ref().is_some_and(|executor| {
                executor.run_quiet(move || wake_ctx.request_repaint(), job)
            });
        if !queued {
            // The queue was full (or there is no executor): allow a later
            // frame to retry instead of staying silent for the generation.
            self.core_type_queried.remove(identity);
        }
    }

    /// Called by the Performance tab while it paints the network card — the
    /// demand model's proof that the Wi-Fi details rows are on screen. Kept
    /// private behind this setter so only that surface can produce it.
    pub fn mark_perf_net_card_painted(&mut self) {
        self.perf_net_card_painted = true;
    }

    /// Derive telemetry demand from the visible surface and ship it when it
    /// changes (implement.md §6.3). Cheap: one atomic command on change.
    fn update_demand(&mut self) {
        // Wi-Fi connection details come from the one location-gated API
        // TaskMan touches. Demanded only when the user opted in AND the rows
        // are literally on screen (`perf_net_card_painted`, the frame just
        // completed). A hidden surface is covered further down: `demand_for`
        // returns `hidden()` first, which never contains WIFI_DETAILS.
        let net_card_painted = std::mem::replace(&mut self.perf_net_card_painted, false);
        let wifi_details = net_card_painted && self.shared.settings.wifi_details;
        let d = demand_for(
            self.tab,
            self.details_state.requires_network_telemetry(),
            self.details_state.requires_disk_telemetry(),
            self.details_state.requires_gpu_telemetry(),
            self.proc_props.is_some(),
            self.surface_visible,
            wifi_details,
        );
        let wants_more = d.bits() & !self.last_demand_bits != 0;
        if d.bits() != self.last_demand_bits {
            self.last_demand_bits = d.bits();
            self.engine.set_demand(d);
        }
        // Asked for last: a sample taken before the engine knows about the new demand
        // would leave every column that depends on it at "—" for another tick.
        // Avoid a sub-jiffy off-schedule sample when a hidden tick just landed:
        // `/proc/stat` jiffies tick at 100 Hz, so a < 250 ms window can see 0 jiffies on
        // an idle core and drop per-core data.
        let fresh = std::time::Duration::from_millis(250);
        let refresh_due = std::mem::take(&mut self.surface_refresh_due);
        if self.surface_visible && (refresh_due || wants_more) {
            self.engine.warm_up(fresh);
        } else if refresh_due {
            self.engine.request_refresh_if_stale(fresh);
        }
    }

    /// React to the surface appearing or disappearing.
    ///
    /// A task manager the user parked in the tray is still a background
    /// process, and a background process may not keep kernel ETW sessions,
    /// PDH wildcard queries and a one-second tick running against the whole
    /// machine when neither surface is visible. On the way
    /// out this releases every provider that costs the SYSTEM something
    /// ([`TelemetryDemand::hidden`]), stretches the tick and drops the
    /// sampling thread into Windows' background scheduling mode; on the way
    /// back in it restores all three and asks for one immediate sample so the
    /// restored window does not open on data up to [`HIDDEN_INTERVAL`] old.
    fn sync_surface_visibility(&mut self) {
        let now = std::time::Instant::now();
        if self.shared.icons.in_flight_count() > 0 {
            self.pending_idle_trim_at = Some(now + std::time::Duration::from_secs(2));
        } else if let Some(trim_at) = self.pending_idle_trim_at
            && now >= trim_at
        {
            // Directory listings still inside their window serve the next new
            // process; come back when the last of them has expired.
            self.pending_idle_trim_at =
                tm_platform::xdg_icons::prune_transient_caches().map(|left| now + left);
            tm_platform::trim_process_memory();
        }
        if let Some(trim_at) = self.pending_hidden_trim_at
            && now >= trim_at
        {
            self.pending_hidden_trim_at = None;
            tm_platform::trim_process_memory();
        }
        let visible = std::mem::replace(&mut self.painted_last_frame, false);
        let taskbar_active =
            self.shared.settings.taskbar_monitor_enabled && self.taskbar_monitor.is_visible();
        let Some(transition) = surface_visibility_transition(
            self.surface_visible,
            self.last_taskbar_interval_active,
            visible,
            taskbar_active,
            self.shared.settings.update_speed,
        ) else {
            return;
        };
        let prev_main = self.surface_visible;
        self.surface_visible = visible;
        self.last_taskbar_interval_active = taskbar_active;
        if let Some(bg) = transition.background {
            if !bg {
                // Boost the engine thread out-of-band before queueing the
                // command so an in-flight tick does not stay lowered.
                tm_platform::wake_sampler_priority();
            }
            self.engine.set_background(bg);
        }
        // A paused engine is the user's explicit choice and outranks this:
        // it must not start ticking again because the window went away.
        if let Some(interval) = transition.set_interval {
            self.engine.set_interval(interval);
        }
        // `update_demand`, which runs next, sends the refresh.
        self.surface_refresh_due |= transition.request_refresh;
        if visible != prev_main {
            tracing::debug!(visible, taskbar_active, "surface visibility changed");
            if !visible {
                // Release transient icon RGBA caches and return freed heap pages
                // to the OS immediately, then trim again once eframe's 15 s
                // hidden-residency grace drops GPU/SHM surfaces.
                tm_platform::xdg_icons::release_transient_caches();
                tm_platform::trim_process_memory();
                self.pending_hidden_trim_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(16));
            } else {
                self.pending_hidden_trim_at = None;
            }
        }
    }

    fn sync_taskbar_monitor(&mut self, ctx: &egui::Context) {
        let menu_dark = match self.shared.settings.theme {
            tm_core::settings::ThemeMode::Dark => true,
            tm_core::settings::ThemeMode::Light => false,
            tm_core::settings::ThemeMode::System => ctx.theme() == egui::Theme::Dark,
        };
        let open_label = i18n::tr(K::TrayOpen);
        let settings_label = i18n::tr(K::Settings);
        let exit_label = i18n::tr(K::TrayExit);
        if self.taskbar_config_applied.as_ref().is_some_and(|applied| {
            applied.matches_settings(
                &self.shared.settings,
                open_label,
                settings_label,
                exit_label,
                menu_dark,
            )
        }) {
            return;
        }
        let cfg = tm_platform::taskbar_monitor::Config::from_settings(
            &self.shared.settings,
            open_label.to_string(),
            settings_label.to_string(),
            exit_label.to_string(),
            menu_dark,
        );
        self.taskbar_config_applied = Some(cfg.clone());
        if let Some(snap) = self.latest_snapshot() {
            self.taskbar_monitor.set_config_with_snapshot(cfg, &snap);
        } else {
            self.taskbar_monitor.set_config(cfg);
        }
    }

    /// Push the current `Settings.file_io_tracking` mode to the background
    /// lease worker (and through it to the core service or elevated local
    /// tracer) without blocking the UI thread.
    pub fn sync_file_io_tracking_setting(&self) {
        if let Some(worker) = &self.file_io_worker {
            worker.set_mode(self.shared.settings.file_io_tracking);
        }
    }

    /// Start sampling and attach the log file, once.
    ///
    /// Runs from [`StartupTask::StartSampling`], i.e. after the first painted
    /// frame, never while that frame is still being prepared: the log
    /// appender is directory creation plus a file open plus a writer thread.
    fn ensure_engine_started(&mut self) {
        if !self.engine_started {
            self.engine_started = true;
            // Open the log file here, for the same reason the engine starts
            // here: creating the directory and the rolling appender is disk
            // I/O that must not sit on the path to the first frame. Until
            // this call the records live in the bounded ring in
            // `tm_core::logging`, and it replays them in order.
            tm_core::logging::attach_file_logging(tm_core::logging::LogConfig {
                console: false,
                level: None,
            });
            self.engine.start();
            tracing::info!("engine started");
            // Synchronize background per-file I/O tracking off the UI thread:
            // probes the service pipe/socket, renews the `WhileRunning` lease
            // while TaskMan stays alive (including in the tray), and releases
            // it immediately on clean exit.
            match FileIoTrackingWorker::spawn(
                self.actions.clone(),
                self.shared.settings.file_io_tracking,
            ) {
                Ok(worker) => self.file_io_worker = Some(worker),
                Err(error) => {
                    tracing::warn!(%error, "cannot start per-file I/O tracking worker");
                }
            }
        }
    }

    /// Run the deferred startup work once the first frame is on screen.
    ///
    /// `logic` runs before `ui` on every tick and also for a surface that
    /// never paints, so this pass — not `ui` — is where work that must not
    /// delay the reveal belongs. [`startup_step`] owns the decision; this only
    /// executes it.
    fn run_deferred_startup_work(&mut self, ctx: &egui::Context) {
        let mut ran_task = false;
        loop {
            let step = startup_step(
                self.startup_work.len(),
                self.frame_painted,
                self.surface_visible,
            );
            match step {
                StartupStep::RunNext => {
                    let Some(task) = self.startup_work.pop_front() else {
                        break;
                    };
                    ran_task = true;
                    match task {
                        StartupTask::LoadStartupImpact(path) => {
                            self.startup_impact = Some(match path {
                                Some(path) => tm_core::ImpactStore::open(path),
                                None => tm_core::ImpactStore::in_memory(),
                            });
                        }
                        StartupTask::StartSampling => self.ensure_engine_started(),
                    }
                }
                // The frame that will paint is already on its way; the pass
                // after it runs the work. Ask for it so an idle window cannot
                // wait for unrelated input to produce one.
                StartupStep::Wait => {
                    ctx.request_repaint();
                    break;
                }
                StartupStep::Done => break,
            }
        }
        // Once, on the pass that empties the queue: the mark that closes the
        // startup phases, after the window they were competing with.
        if ran_task && self.startup_work.is_empty() {
            crate::StartupTrace::mark("startup_work_done");
        }
    }

    /// Invalidate every tab-local cache and force one fresh sample (F5 /
    /// "Refresh now" must do real work in running AND paused mode).
    pub fn refresh_all(&mut self) {
        self.engine.request_refresh();
        *tm_core::sync::lock(&self.shared.services_cache) = None;
        *tm_core::sync::lock(&self.shared.startup_cache) = None;
        *tm_core::sync::lock(&self.shared.startup_error) = None;
        *tm_core::sync::lock(&self.shared.sessions_cache) = None;
        *tm_core::sync::lock(&self.shared.sessions_error) = None;
        // The Drivers tab runs its own SCM + SystemModuleInformation query
        // instead of reading one of the caches above, so it has to be asked
        // itself — otherwise F5 and "Refresh now (F5)" leave its list alone.
        self.drivers.request_refresh();
        self.autoruns.request_refresh();
        // Display caches rebuild on the next snapshot/tick generation.
        self.processes_state.invalidate();
        self.details_state.invalidate();
    }

    /// Switch the UI language. The service and driver lists hold translated
    /// startup types, so both are read again.
    pub fn apply_language(&mut self, ctx: &egui::Context, lang: i18n::Lang) {
        i18n::set_lang(lang);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            i18n::tr(K::WindowTitle).to_string(),
        ));
        *tm_core::sync::lock(&self.shared.services_cache) = None;
        self.drivers.request_refresh();
    }

    /// Queue a debounced autosave honoring the master switch.
    pub fn save_settings(&mut self) {
        if self.shared.settings.save_config {
            let snap = self.shared.settings.clone();
            self.shared.settings_writer.enqueue(&snap);
        }
    }

    /// Queue a save that ignores the autosave gate (reset, explicit close,
    /// toggling autosave itself).
    pub fn save_settings_forced(&mut self) {
        let snap = self.shared.settings.clone();
        self.shared.settings_writer.force(&snap);
    }

    /// Run a platform action on the executor with a localized result toast;
    /// completion wakes the UI. If worker creation failed, preserve UI
    /// responsiveness and report the action unavailable rather than running
    /// a potentially blocking platform call inline.
    pub fn run_action(
        &mut self,
        ctx: &egui::Context,
        success_msg: impl FnOnce() -> String + Send + 'static,
        job: impl FnOnce() -> Result<(), tm_core::TmError> + Send + 'static,
    ) -> bool {
        let toasts = self.shared.toasts.clone();
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        match &self.shared.executor {
            Some(executor) => executor.run(toasts, wake, success_msg, job),
            None => {
                drop(job);
                drop(success_msg);
                crate::app::toast_alert_from(&toasts, i18n::tr(K::ActionFailed));
                wake();
                false
            }
        }
    }

    /// Like [`TaskManApp::run_action`], but for the shell calls menus make
    /// (`ShellExecuteW` / `ShellExecuteExW`: open a URL, reveal a file in
    /// Explorer, open the Properties sheet).
    ///
    /// Handing the request to the shell usually takes microseconds, but a
    /// network path, a hung shell extension or a busy Explorer stalls it for
    /// seconds — and on the UI thread that freezes the whole window, not just
    /// the menu. Success has nothing to report, so it produces no toast.
    pub fn run_shell_action(
        &mut self,
        ctx: &egui::Context,
        job: impl FnOnce() -> Result<(), tm_core::TmError> + Send + 'static,
    ) -> bool {
        self.run_action(ctx, String::new, job)
    }

    /// Like [`TaskManApp::run_action`], but forces one out-of-band sample
    /// once the action has COMPLETED.
    ///
    /// Process attributes the sampler caches per PID (priority, efficiency
    /// mode, UAC virtualization) are what a context menu ticks, so a control
    /// action must be followed by a fresh sample or the menu keeps showing
    /// the old value. Refreshing beside the job instead of behind it is a
    /// race that samples the still-unchanged process — actions run on the
    /// executor's worker threads, not here.
    pub fn run_action_refreshing(
        &mut self,
        ctx: &egui::Context,
        success_msg: impl FnOnce() -> String + Send + 'static,
        job: impl FnOnce() -> Result<(), tm_core::TmError> + Send + 'static,
    ) -> bool {
        let engine = self.engine.clone();
        self.run_action(ctx, success_msg, move || {
            let result = job();
            if result.is_ok() {
                engine.request_refresh();
            }
            result
        })
    }

    /// Shared shutdown path for both eframe trait signatures (the optional
    /// Glow context changes the signature at compile time).
    pub(crate) fn shutdown(&mut self) {
        if let Some(mut worker) = self.file_io_worker.take() {
            worker.shutdown();
        }
        self.taskbar_monitor.shutdown();
        // Persist final settings (honors the autosave gate; the gate choice
        // itself was already force-persisted when toggled).
        self.save_settings();
        self.shared.settings_writer.flush();
        // Final synchronous flush so history is not lost at shutdown.
        self.app_history_db.save();
        // A session that ends inside the startup window still keeps what it
        // measured: the tracker's totals are folded in before the save. A
        // session that ends before `StartupTask::LoadStartupImpact` ran has no
        // store to fold them into, and nothing was measured for it either.
        if let Some(store) = &mut self.startup_impact {
            if let Some(tracker) = &self.startup_impact_tracker {
                let totals = tracker.totals().clone();
                store.merge(&totals);
            }
            store.save();
        }
        // ETW sessions are kernel objects, and the static trace owners do not
        // run destructors during process teardown. Release every session this
        // GUI owns before the process disappears.
        #[cfg(target_os = "windows")]
        tm_platform::win::stop_live_etw_sessions();
        // Last: flush and stop the log appender. Everything above this line
        // may still log, and the non-blocking writer drops records once the
        // guard is gone.
        tm_core::logging::shutdown();
    }
}

/// Which telemetry the visible surface needs (implement.md §6.3).
///
/// Free-standing and pure so the wiring is testable: a page that shows a
/// column whose provider it forgot to request renders "—" at best and a
/// measured-looking zero at worst, and neither is visible from the caller.
/// The `details_*` flags say whether the Details page's VISIBLE columns want
/// a source; they are ignored while another page is on screen. `proc_props_open`
/// says the Process Properties inspector is up: it paints per-process network,
/// GPU and disk rows over whatever page sits behind it, so those sources stay
/// wanted while it is open. Likewise `wifi_details` says the Performance
/// network card's SSID/signal rows are on screen AND the user opted into that
/// collection — the one demand bit backed by a Windows location-gated API, so
/// it is never assumed.
fn demand_for(
    tab: Tab,
    details_network: bool,
    details_disk: bool,
    details_gpu: bool,
    proc_props_open: bool,
    surface_visible: bool,
    wifi_details: bool,
) -> TelemetryDemand {
    // Nothing on screen reads a column, so the tab the window happens to be
    // parked on must not keep a kernel trace alive. This gate comes FIRST:
    // every branch below is about what a page shows.
    if !surface_visible {
        return TelemetryDemand::hidden();
    }
    let mut d = TelemetryDemand::core(); // core + adapter rates + tokens
    let details = |wanted: bool| tab == Tab::Details && wanted;
    // Per-process network is an ETW session on Windows. Processes and
    // App History always show it; Details requests it only for visible
    // network columns. Process Properties also exposes live send/receive
    // statistics, so keep the source active while that inspector is open.
    // Users rolls the same per-process columns up per session, so it
    // needs the same sources Processes does — without them its Network,
    // Disk active time and GPU cells can only say "unknown".
    if matches!(tab, Tab::Processes | Tab::AppHistory | Tab::Users)
        || details(details_network)
        || proc_props_open
    {
        d = d.union(TelemetryDemand::PROCESS_NET);
    }
    // The Processes and Users pages carry a GPU column, so they need the
    // PDH GPU group. That group also enumerates adapters, which is why a
    // page without a GPU column deliberately never touches it.
    if matches!(tab, Tab::Processes | Tab::Users) {
        d = d.union(TelemetryDemand::PROCESS_GPU);
    }
    // Per-process disk service time is a second ETW session. Processes and
    // Users show its column always; Details only when it is visible.
    if matches!(tab, Tab::Processes | Tab::Users) || details(details_disk) {
        d = d.union(TelemetryDemand::PROCESS_DISK);
        // ...and the PhysicalDisk counters with it. The header states the
        // MACHINE's disk active time and the column under it is a share OF
        // that number, so a page showing it has to keep those counters
        // running itself. Leaving that to the Performance page meant the
        // total decayed to a flat, measured-looking "0 %" one PDH keep-alive
        // after that page was last visited.
        d = d.union(TelemetryDemand::DISK_RATE);
    }
    // The Process Properties inspector paints the same rows the Processes page
    // does, over whatever page is behind it: GPU percentage and its engine
    // label, dedicated and shared GPU memory, and disk active time all sit on
    // its Statistics page. Asking only for the network statistics left every
    // one of them reading "—" for every process, because the counters behind
    // them had been left to cool.
    if proc_props_open {
        d = d
            .union(TelemetryDemand::PROCESS_GPU)
            .union(TelemetryDemand::PROCESS_GPU_MEMORY)
            .union(TelemetryDemand::PROCESS_DISK)
            .union(TelemetryDemand::DISK_RATE);
    }
    match tab {
        Tab::Performance => {
            d = d
                .union(TelemetryDemand::DISK_RATE)
                .union(TelemetryDemand::DISK_HEALTH)
                .union(TelemetryDemand::GPU_ADAPTER)
                .union(TelemetryDemand::CPU_SPEED);
            // SSID/signal strength — the one demand bit whose provider is
            // gated by Windows behind precise-location consent. Only the
            // opted-in network card asks for it, and only while it is on
            // screen: no opt-in, no bit, no location prompt.
            if wifi_details {
                d = d.union(TelemetryDemand::WIFI_DETAILS);
            }
        }
        Tab::Details if details_gpu => {
            d = d
                .union(TelemetryDemand::PROCESS_GPU)
                .union(TelemetryDemand::PROCESS_GPU_MEMORY)
                .union(TelemetryDemand::GPU_ADAPTER);
        }
        _ => {}
    }
    d
}

/// Repair a dangling Task Manager registration where that costs the user
/// nothing, and report it where it does not.
///
/// Runs on its own thread: it reads HKLM and may talk to the core service,
/// neither of which belongs on the path to the first frame.
#[cfg(target_os = "windows")]
fn check_task_manager_replacement(
    actions: &Arc<dyn PlatformActions>,
    toasts: &Arc<ToastQueue>,
    ctx: &egui::Context,
) {
    use tm_platform::actions::TaskManagerReplacementState;

    // An isolated config context is a test or a capture run, not the
    // installation whose hotkey registration this would be about.
    if std::env::var_os("TASKMAN_CONFIG_DIR").is_some() {
        return;
    }
    let actions = actions.clone();
    let toasts = toasts.clone();
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("tm-taskmgr-check".into())
        .spawn(move || {
            let TaskManagerReplacementState::Stale(value) =
                actions.task_manager_replacement_state()
            else {
                return;
            };
            if !tm_platform::win::replacement_target_missing(&value) {
                // Another copy of taskman owns the hotkey and is still
                // installed. Which copy answers is the user's choice, not a
                // fault to repair behind their back.
                return;
            }
            match actions.repair_task_manager_replacement() {
                Ok(true) => {
                    tracing::info!(previous = %value, "repaired the Task Manager registration")
                }
                Ok(false) => {
                    tracing::warn!(
                        registered = %value,
                        "the Task Manager registration names a missing executable"
                    );
                    toast_alert_from(&toasts, i18n::tr(K::TmStaleRepairToast));
                    ctx.request_repaint();
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot repair the Task Manager registration")
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "cannot check the Task Manager registration");
    }
}

/// Page-switch target for the global keyboard shortcuts, or `None` when the
/// frame's keys name no page. `ctrl_tab` cycles forward over [`Tab::ALL`],
/// `ctrl_shift_tab` cycles backward (both wrapping), and `ctrl_digit` — the
/// 1-based digit as typed, 1..=9 — jumps directly, clamped to the page count.
/// Pure so the shortcut contract is testable without a window.
pub(crate) fn page_switch_target(
    current: Tab,
    ctrl_tab: bool,
    ctrl_shift_tab: bool,
    ctrl_digit: Option<usize>,
) -> Option<Tab> {
    let all = &Tab::ALL;
    let len = all.len();
    let position = |tab: Tab| {
        all.iter()
            .position(|candidate| *candidate == tab)
            .unwrap_or(0)
    };
    if ctrl_tab {
        return Some(all[(position(current) + 1) % len]);
    }
    if ctrl_shift_tab {
        return Some(all[(position(current) + len - 1) % len]);
    }
    let digit = ctrl_digit?;
    Some(all[(digit - 1).min(len - 1)])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusRegion {
    Search,
    Sidebar,
    Commands,
    Content,
    /// The toasts, while any is on screen.
    Notifications,
}

fn region_target(ctx: &egui::Context, tab: Tab, region: FocusRegion) -> Option<egui::Id> {
    match region {
        FocusRegion::Search => (tab != Tab::Performance).then(|| egui::Id::unique("global-search")),
        FocusRegion::Sidebar => Some(egui::Id::unique(("tm-sidebar-tab", tab.key()))),
        FocusRegion::Commands => ctx.data(|data| {
            (data.get_temp::<&'static str>(egui::Id::unique("tm-toolbar-owner")) == Some(tab.key()))
                .then(|| {
                    data.get_temp::<Option<egui::Id>>(egui::Id::unique("tm-first-toolbar-button"))
                        .flatten()
                })
                .flatten()
        }),
        FocusRegion::Content => Some(crate::search::content_focus_id(tab.key())),
        FocusRegion::Notifications => crate::app_ui::toast_stops(ctx).first().copied(),
    }
}

fn current_region(ctx: &egui::Context, tab: Tab) -> Option<FocusRegion> {
    let focused = ctx.memory(|memory| memory.focused())?;
    if ctx.data(|data| {
        data.get_temp::<Vec<(egui::Id, f32)>>(egui::Id::unique("tm-toolbar-focus-items"))
            .is_some_and(|items| items.iter().any(|item| item.0 == focused))
    }) {
        return Some(FocusRegion::Commands);
    }
    if crate::app_ui::toast_stops(ctx).contains(&focused) {
        return Some(FocusRegion::Notifications);
    }
    [
        FocusRegion::Search,
        FocusRegion::Sidebar,
        FocusRegion::Commands,
        FocusRegion::Content,
    ]
    .into_iter()
    .find(|region| region_target(ctx, tab, *region) == Some(focused))
}

fn next_region(ctx: &egui::Context, tab: Tab, reverse: bool) -> egui::Id {
    let regions = [
        FocusRegion::Search,
        FocusRegion::Sidebar,
        FocusRegion::Commands,
        FocusRegion::Content,
        FocusRegion::Notifications,
    ];
    let current = current_region(ctx, tab)
        .and_then(|region| regions.iter().position(|candidate| *candidate == region))
        // Focus elsewhere starts at the search box, or backwards at the last
        // region.
        .unwrap_or(if reverse { 0 } else { regions.len() - 1 });
    for offset in 1..=regions.len() {
        let index = if reverse {
            (current + regions.len() - offset) % regions.len()
        } else {
            (current + offset) % regions.len()
        };
        if let Some(id) = region_target(ctx, tab, regions[index]) {
            return id;
        }
    }
    crate::search::content_focus_id(tab.key())
}

/// Run before any page builds its controls. Consuming the winning key here
/// prevents the same physical press from activating a row or button later in
/// the frame, including the frame on which a modal opens.
fn route_global_keyboard(app: &mut TaskManApp, ctx: &egui::Context) {
    let pressed = |key| ctx.input(|input| input.key_pressed(key));
    let modifiers = ctx.input(|input| input.modifiers);
    let consume = |key| {
        ctx.input_mut(|input| {
            input.consume_key(modifiers, key);
        });
    };
    if app.show_help && pressed(egui::Key::F1) {
        consume(egui::Key::F1);
        app.show_help = false;
        ctx.data_mut(|data| data.remove_temp::<bool>(egui::Id::unique("tm-help-focus-init")));
        if let Some(saved) = ctx.data_mut(|data| {
            data.remove_temp::<Option<egui::Id>>(egui::Id::unique("tm-help-return-focus"))
        }) {
            crate::app_ui::restore_focus(ctx, saved);
        }
        return;
    }
    if app.modal_open() || ctx.any_popup_open() {
        return;
    }
    let page_keys = [
        egui::Key::Num1,
        egui::Key::Num2,
        egui::Key::Num3,
        egui::Key::Num4,
        egui::Key::Num5,
        egui::Key::Num6,
        egui::Key::Num7,
        egui::Key::Num8,
        egui::Key::Num9,
    ];
    let digit = modifiers
        .ctrl
        .then(|| page_keys.iter().position(|key| pressed(*key)))
        .flatten()
        .map(|index| index + 1);
    let next = modifiers.ctrl && !modifiers.shift && pressed(egui::Key::Tab);
    let previous = modifiers.ctrl && modifiers.shift && pressed(egui::Key::Tab);
    if let Some(target) = page_switch_target(app.tab, next, previous, digit) {
        let old_region = current_region(ctx, app.tab).unwrap_or(FocusRegion::Content);
        let key = digit
            .map(|index| page_keys[index - 1])
            .unwrap_or(egui::Key::Tab);
        consume(key);
        app.tab = target;
        if old_region == FocusRegion::Commands {
            ctx.data_mut(|data| {
                data.insert_temp(egui::Id::unique("tm-pending-toolbar-focus"), target.key())
            });
        }
        let focus = if old_region == FocusRegion::Commands {
            crate::search::content_focus_id(target.key())
        } else {
            region_target(ctx, target, old_region)
                .unwrap_or_else(|| crate::search::content_focus_id(target.key()))
        };
        ctx.memory_mut(|memory| memory.request_focus(focus));
        return;
    }
    if pressed(egui::Key::F6) {
        consume(egui::Key::F6);
        let target = next_region(ctx, app.tab, modifiers.shift);
        ctx.memory_mut(|memory| memory.request_focus(target));
        return;
    }
    if pressed(egui::Key::F5) {
        consume(egui::Key::F5);
        app.refresh_all();
        return;
    }
    if modifiers.ctrl && pressed(egui::Key::N) {
        consume(egui::Key::N);
        if app.actions.capabilities().run_new_task {
            app.run_dialog_open = true;
        }
        return;
    }
    if modifiers.ctrl && pressed(egui::Key::Comma) {
        consume(egui::Key::Comma);
        app.show_settings = true;
        return;
    }
    if app.tab != Tab::Performance && (modifiers.ctrl || modifiers.alt) && pressed(egui::Key::F) {
        consume(egui::Key::F);
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::unique("global-search")));
        return;
    }
    if pressed(egui::Key::F1) {
        consume(egui::Key::F1);
        let return_focus = ctx.memory(|memory| memory.focused());
        ctx.data_mut(|data| {
            data.insert_temp(egui::Id::unique("tm-help-return-focus"), return_focus)
        });
        app.show_help = true;
        return;
    }
    if matches!(app.tab, Tab::Processes | Tab::Details)
        && crate::search::content_has_focus(ctx)
        && pressed(egui::Key::Delete)
    {
        consume(egui::Key::Delete);
        app.confirm_selected_process_end();
    }
}

/// Parse a `--tab=` value (accepts both English and German aliases).
fn tab_from_cli(name: &str) -> Option<Tab> {
    match name.to_ascii_lowercase().as_str() {
        "processes" | "prozesse" => Some(Tab::Processes),
        "performance" | "leistung" => Some(Tab::Performance),
        "apphistory" | "history" | "appverlauf" => Some(Tab::AppHistory),
        "startup" | "autostart" => Some(Tab::Startup),
        "users" | "benutzer" => Some(Tab::Users),
        "details" => Some(Tab::Details),
        "services" | "dienste" => Some(Tab::Services),
        "drivers" | "treiber" => Some(Tab::Drivers),
        _ => None,
    }
}

fn restored_sort(
    settings: &Settings,
    table: &str,
    column_ids: &[&str],
) -> Option<crate::widgets::tablekit::SortState> {
    let saved = settings.table_sort.get(table)?;
    let column = column_ids.iter().position(|id| *id == saved.column)?;
    Some(crate::widgets::tablekit::SortState::new(
        column,
        saved.ascending,
    ))
}

impl eframe::App for TaskManApp {
    /// The surface clear color. With Mica active the title bar strip must
    /// composite to alpha=0 so the DWM material shows through; the strip
    /// paints `Color32::TRANSPARENT`, which is a no-op in source-over, so
    /// the CLEAR itself has to carry alpha=0. Every other panel paints
    /// opaque and covers its area, so a fully transparent clear only ever
    /// shows in the title bar strip. Without Mica the clear must be fully
    /// opaque: a partial alpha on the premultiplied surface composites as
    /// semi-transparent against whatever is behind the window.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if self.mica_active {
            return [0.0, 0.0, 0.0, 0.0];
        }
        // Opaque dark gray: alpha must be 1.0 on the premultiplied surface.
        egui::Color32::from_rgba_unmultiplied(12, 12, 12, 255).to_normalized_gamma_f32()
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(probe) = self.scroll_probe.as_mut()
            && let Some(tab) = probe.drive(raw_input)
        {
            self.tab = tab;
        }
    }

    /// Data pass: runs before each `ui`, and while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Adopt asynchronously loaded app history as soon as it arrives.
        self.app_history_db.poll_load();
        // Collect the answer of an open dump destination dialog.
        crate::tabs::details::poll_dump_picker(self, ctx);

        // Single poll per repaint — publications wake us via the notifier,
        // so no periodic request_repaint_after is needed anymore.
        // Recompute the history capacity when the graph window setting
        // changes (audit §10): a wider window must never be truncated by a
        // deque sized at startup.
        let want_cap =
            history_cap_for(self.shared.settings.graph_seconds, history_min_interval_s());
        if want_cap != self.history_cap {
            self.history_cap = want_cap;
            if self.history.len() > want_cap {
                self.history.drain(..self.history.len() - want_cap);
            }
            tracing::debug!(cap = want_cap, "graph window changed; history resized");
        }
        let history_save_interval = if !self.surface_visible {
            std::time::Duration::from_secs(300)
        } else {
            std::time::Duration::from_secs(60)
        };
        if self.poll_engine(ctx).is_some()
            && self.last_app_history_save.elapsed() >= history_save_interval
        {
            self.app_history_db.save_async();
            self.last_app_history_save = std::time::Instant::now();
        }

        // Release/restore the expensive providers as the window comes and
        // goes. Before `update_demand`, which reads the result.
        self.sync_surface_visibility();
        // Ship telemetry-demand changes (tab switches etc.).
        self.update_demand();
        // Keep the taskbar monitor config/visibility synchronized even while
        // the main window starts or sits hidden in the tray.
        self.sync_taskbar_monitor(ctx);
        // The first pass that runs after a painted frame: the window it made
        // visible is on screen, so what `new` left behind can no longer delay
        // it. One-shot, which is why the flag guards it rather than a counter.
        if self.frame_painted && !self.first_frame_logged {
            self.first_frame_logged = true;
            crate::StartupTrace::mark("first_frame_painted");
        }
        // Release what `new` deferred: the impact store and the sampling
        // thread, on this pass or on the first one where the surface is known
        // to be hidden — a tray launch never paints a frame to wait for.
        self.run_deferred_startup_work(ctx);

        // Only animations need timed repaints; everything else is woken by
        // events (engine publication, worker completion, input).
        if !self.accesskit_logged && ctx.is_accesskit_enabled() {
            self.accesskit_logged = true;
            tracing::info!("accesskit tree generation activated");
        }
        if self.input_stats.enabled {
            self.update_input_stats(ctx);
        }
        if self.fps_probe || self.scroll_probe.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(1));
        } else if self.active_dump.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        } else if let Some(next) = tm_core::sync::lock(&self.shared.toasts)
            .iter()
            .map(|t| t.ttl().saturating_sub(t.born.elapsed()))
            .min()
        {
            // A toast expires on its own, so the frame that removes it has to
            // be asked for: nothing else guarantees a repaint while the app
            // sits idle. Inside the fade the cadence is the fade's, not the
            // remaining lifetime's.
            let fade_start = next.saturating_sub(TOAST_FADE);
            let wait = if fade_start.is_zero() {
                std::time::Duration::from_millis(33)
            } else {
                fade_start
            };
            ctx.request_repaint_after(wait);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Reaching `ui` at all is the proof that this surface is on screen;
        // eframe skips it entirely for a hidden, minimized or occluded one.
        self.painted_last_frame = true;
        // ...and it is what releases the deferred startup work: this frame is
        // painted and the window revealed before the next pass runs.
        self.frame_painted = true;
        if !self.surface_visible {
            // `logic` runs BEFORE `ui`, so this frame's proof arrives too late
            // for the pass that reads it: ask for one more frame rather than
            // leaving a restored window on the hidden cadence until the next
            // publication a whole `HIDDEN_INTERVAL` away.
            ui.ctx().request_repaint();
        }
        let ctx = ui.ctx().clone();
        if !ctx.input(|i| i.focused)
            && ctx.input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::Key { .. }
                            | egui::Event::Text(_)
                            | egui::Event::Paste(_)
                            | egui::Event::Ime(_)
                    )
                })
            })
        {
            ctx.input_mut(|i| i.focused = true);
        }
        self.sync_accent_color(&ctx);
        crate::theme::ensure_visuals(&ctx);
        crate::fonts::poll_async_apply(&ctx);

        let pal = crate::theme::palette_ctx(&ctx);
        #[cfg(target_os = "windows")]
        self.sync_native_topmost(_frame);
        self.sync_title_bar(&ctx, &pal, _frame);

        crate::search::set_active_content(&ctx, self.tab.key());
        // Before anything is drawn: a dialog's focus hand-back lands here, and
        // dialogs opening this frame record focus as it was before the page
        // was drawn disabled (see `app_ui::restore_focus` / `capture_focus`).
        crate::app_ui::begin_frame_focus(&ctx);
        // Pointer-tracking stable rect from the previous frame is stale now;
        // widgets that paint sub-widget pointer-dependent visuals re-set it
        // below if the pointer is over them this frame.
        egui_winit::clear_pointer_stable_rect(&ctx);
        ctx.data_mut(|data| {
            data.remove_temp::<&'static str>(egui::Id::unique("tm-content-present"))
        });
        let first_keyboard_frame = ctx.data(|data| {
            data.get_temp::<bool>(egui::Id::unique("tm-keyboard-initialized")) != Some(true)
        });
        if first_keyboard_frame {
            ctx.memory_mut(|memory| {
                memory.request_focus(crate::search::content_focus_id(self.tab.key()))
            });
            ctx.data_mut(|data| {
                data.insert_temp(egui::Id::unique("tm-keyboard-initialized"), true)
            });
        }

        crate::widgets::tablekit::track_keyboard_focus(&ctx);
        route_global_keyboard(self, &ctx);
        let last_tab = ctx.data(|d| d.get_temp::<Tab>(egui::Id::unique("tm-last-active-tab")));
        if last_tab != Some(self.tab) {
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("tm-last-active-tab"), self.tab));
            self.scroll_to_current_selection(&ctx);
        }
        crate::search::set_active_content(&ctx, self.tab.key());
        let modal_open = self.modal_open();
        if modal_open {
            crate::app_ui::block_page_behind_dialog(ui);
        }
        ctx.data_mut(|d| {
            let first = d
                .remove_temp::<Option<egui::Id>>(egui::Id::unique("tm-first-toolbar-button"))
                .flatten();
            // The sidebar is drawn before the header rebuilds its command list,
            // so its Tab from Settings goes by the previous frame's first one.
            d.insert_temp(egui::Id::unique("tm-last-first-toolbar-button"), first);
            d.remove_temp::<Vec<(egui::Id, f32)>>(egui::Id::unique("tm-toolbar-focus-items"));
        });

        // ------------------------------------------------ top-level panels
        crate::app_ui::top_search_panel(self, ui, &pal);
        crate::app_ui::sidebar(self, ui, &pal);

        // ------------------------------------------------ main content
        let tab_draws_header = self.latest_snapshot().is_some()
            || !matches!(
                self.tab,
                Tab::Processes | Tab::Performance | Tab::Users | Tab::Details
            );
        let central_fill = if self.mica_active
            && (self.shared.settings.mica_content
                || (self.shared.settings.mica_header && tab_draws_header))
        {
            egui::Color32::TRANSPARENT
        } else {
            pal.window_bg
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(central_fill))
            .show(ui, |ui| {
                match self.tab {
                    Tab::Processes => crate::tabs::processes::show(self, ui),
                    Tab::Performance => crate::tabs::performance::show(self, ui),
                    Tab::AppHistory => crate::tabs::app_history::show(self, ui),
                    Tab::Startup => crate::tabs::startup::show(self, ui),
                    Tab::Users => crate::tabs::users::show(self, ui),
                    Tab::Details => crate::tabs::details::show(self, ui),
                    Tab::Services => crate::tabs::services::show(self, ui),
                    Tab::Drivers => crate::tabs::drivers::show(self, ui),
                }
                // Keep the content target alive while the first sample loads
                // or a page has no rows yet.
                if ctx.data(|data| {
                    data.get_temp::<&'static str>(egui::Id::unique("tm-content-present"))
                        != Some(self.tab.key())
                }) {
                    let response = ui.interact(
                        ui.max_rect(),
                        crate::search::content_focus_id(self.tab.key()),
                        egui::Sense::focusable_noninteractive(),
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Pane, true, self.tab.label())
                    });
                }
            });

        if modal_open {
            crate::app_ui::dim_page_behind_dialog(ui, self.clear_color(ui.visuals()));
        }

        // ------------------------------------------------ dialogs & toasts
        if !modal_open && self.modal_open() {
            crate::app_ui::discard_opening_key_press(&ctx);
        }
        if self.show_settings {
            crate::app_ui::settings_dialog(self, &ctx, &pal);
            self.sync_taskbar_monitor(&ctx);
        }
        if self.run_dialog_open {
            crate::app_ui::run_task_dialog(self, &ctx, &pal);
        }
        if self.affinity_dialog.is_some() {
            crate::tabs::details::affinity_dialog(self, &ctx, &pal);
        }
        if self.pending_session_logoff.is_some() {
            crate::tabs::users::session_logoff_dialog(self, &ctx, &pal);
        }
        if self.pending_service_control.is_some() {
            crate::tabs::services::control_confirm_dialog(self, &ctx, &pal);
        }
        if self.autoruns.pending_disable.is_some() {
            crate::tabs::autoruns::disable_confirm_dialog(self, &ctx, &pal);
        }
        if self.autoruns.pending_delete.is_some() {
            crate::tabs::autoruns::delete_confirm_dialog(self, &ctx, &pal);
        }
        if self.pending_app_history_clear {
            crate::tabs::app_history::clear_history_dialog(self, &ctx, &pal);
        }
        if self.pending_process_end.is_some() {
            crate::app_ui::process_end_dialog(self, &ctx);
        }
        if self.pending_uac_virtualization.is_some() {
            crate::tabs::details::uac_virtualization_dialog(self, &ctx);
        }
        if self.startup_props.is_some() {
            crate::tabs::startup::properties_dialog(self, &ctx, &pal);
        }
        if self.proc_props.is_some() {
            crate::tabs::details::process_properties_dialog(self, &ctx);
        }
        if self.active_dump.is_some() {
            crate::tabs::details::dump_progress_dialog(self, &ctx, &pal);
        }
        crate::app_ui::draw_toasts(self, &ctx);

        // F1 help is a modal window with its own focus and close button.
        if self.show_help && crate::app_ui::help_overlay(&ctx, &pal) {
            self.show_help = false;
            ctx.data_mut(|data| data.remove_temp::<bool>(egui::Id::unique("tm-help-focus-init")));
            if let Some(saved) = ctx.data_mut(|data| {
                data.remove_temp::<Option<egui::Id>>(egui::Id::unique("tm-help-return-focus"))
            }) {
                crate::app_ui::restore_focus(&ctx, saved);
            }
        }
        crate::widgets::menu::restore_closed_menu_focus(&ctx, self.modal_open());

        // Frame-rate diagnostics overlay (TASKMAN_FPS_PROBE=1).
        if self.fps_probe {
            self.update_fps_probe(&ctx);
        }
        tm_platform::update_titlebar_overlays(crate::app_ui::titlebar_overlays(&ctx));

        if !self.modal_open()
            && !ctx.any_popup_open()
            && ctx.input(|input| input.key_pressed(egui::Key::Escape))
            && ctx.memory(|memory| memory.focused()).is_none()
        {
            ctx.memory_mut(|memory| {
                memory.request_focus(crate::search::content_focus_id(self.tab.key()))
            });
        }

        // Track window size for persistence (only while remembering), and notify
        // the taskbar monitor if our own window moved or resized.
        let (outer_rect, inner_rect, maximized, minimized, screen_rect) = ctx.input(|i| {
            (
                i.viewport().outer_rect,
                i.viewport().inner_rect,
                i.viewport().maximized.unwrap_or(false),
                i.viewport().minimized.unwrap_or(false),
                i.raw.screen_rect,
            )
        });
        let rects = (outer_rect, inner_rect);
        if self.last_viewport_rects.is_some_and(|prev| prev != rects) {
            self.taskbar_monitor.request_refresh();
        }
        self.last_viewport_rects = Some(rects);
        if let Some(sz) = resolved_window_size(
            self.shared.settings.remember_window,
            maximized,
            minimized,
            inner_rect,
            screen_rect,
        ) {
            self.shared.settings.window_size = sz;
        }
        // Sampling no longer starts here: this pass has not been painted yet,
        // so the log file and the sampling thread stay behind
        // `StartupTask::StartSampling` and run on the pass after this one.
    }

    #[cfg(feature = "glow")]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
    }

    #[cfg(not(feature = "glow"))]
    fn on_exit(&mut self) {
        self.shutdown();
    }
}

/// Resolve the window size to persist when `remember_window` is enabled.
///
/// Prefers `inner_rect`, and falls back to `screen_rect` for backends (such as
/// Wayland) where window position is unavailable so `inner_rect` is `None`.
fn resolved_window_size(
    remember_window: bool,
    maximized: bool,
    minimized: bool,
    inner_rect: Option<egui::Rect>,
    screen_rect: Option<egui::Rect>,
) -> Option<[f32; 2]> {
    if !remember_window || maximized || minimized {
        return None;
    }
    let sz = inner_rect.or(screen_rect)?.size();
    (sz.x.is_finite() && sz.y.is_finite() && sz.x > 0.0 && sz.y > 0.0).then_some([sz.x, sz.y])
}

/// Fastest sampling interval the engine can run at; used to size the
/// graph-history buffer conservatively (never more points than needed).
pub(crate) fn history_min_interval_s() -> f64 {
    tm_core::settings::UpdateSpeed::High
        .interval()
        .as_secs_f64()
}

/// Sampling interval while no surface is on screen.
///
/// Deliberately not "paused": App history and the Performance history keep
/// accumulating while the window sits in the tray. The charts anchor every
/// point on its own timestamp ([`crate::widgets::chart`]), so a sparser
/// series plots at its real position on the axis instead of being stretched
/// to fill the window — which is what makes stretching the tick safe here.
pub(crate) const HIDDEN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Work [`TaskManApp::new`] deliberately leaves behind.
///
/// Everything here is disk I/O or thread work that no first frame can show,
/// so none of it may run while that frame is still being prepared: the window
/// becomes visible only once the first frame has been painted, and anything on
/// this list would otherwise be paid for by the reveal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupTask {
    /// `ImpactStore::open` — one JSON read the Startup tab consumes, and that
    /// tab cannot show a number before its own items have arrived from an
    /// asynchronous fetch. `None` means a mock session that must not touch the
    /// real store.
    LoadStartupImpact(Option<std::path::PathBuf>),
    /// Attach the log file and release the parked sampling thread. Last, so
    /// the store above can never miss a measurement.
    StartSampling,
}

/// The order [`TaskManApp::new`] hands its deferred work over in.
pub(crate) fn startup_tasks(impact_path: Option<std::path::PathBuf>) -> Vec<StartupTask> {
    vec![
        StartupTask::LoadStartupImpact(impact_path),
        StartupTask::StartSampling,
    ]
}

/// What the deferred startup work should do in one data pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupStep {
    /// Run the next pending task now.
    RunNext,
    /// Nothing runs yet: the first frame is still on its way to the screen,
    /// and the caller must ask for the pass that follows it.
    Wait,
    /// Every task has run.
    Done,
}

/// Whether the deferred startup work may run in this data pass.
///
/// `painted` latches once eframe has run `ui`, which happens only for a
/// surface that is on screen; the pass after it is the first one whose work
/// cannot delay the reveal. A surface that is known hidden or minimized never
/// gets a `ui` at all, so the work also runs there — a `--minimized-to-tray`
/// launch must still load its store and start sampling.
pub(crate) fn startup_step(pending: usize, painted: bool, visible: bool) -> StartupStep {
    if pending == 0 {
        StartupStep::Done
    } else if painted || !visible {
        StartupStep::RunNext
    } else {
        StartupStep::Wait
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceVisibilityTransition {
    background: Option<bool>,
    set_interval: Option<std::time::Duration>,
    request_refresh: bool,
}

fn surface_visibility_transition(
    prev_main: bool,
    prev_taskbar: bool,
    main: bool,
    taskbar: bool,
    speed: tm_core::settings::UpdateSpeed,
) -> Option<SurfaceVisibilityTransition> {
    if main == prev_main && taskbar == prev_taskbar {
        return None;
    }
    let vis_changed = main != prev_main;
    let prev_interval = surface_sampling_interval(prev_main, prev_taskbar, speed);
    let next_interval = surface_sampling_interval(main, taskbar, speed);
    let was_any_visible = prev_main || prev_taskbar;
    let is_any_visible = main || taskbar;
    let any_vis_changed = is_any_visible != was_any_visible;
    let request_refresh = (vis_changed && main)
        || (!was_any_visible && is_any_visible && speed != tm_core::settings::UpdateSpeed::Paused);
    Some(SurfaceVisibilityTransition {
        // Keep the sampling thread at active priority whenever EITHER the main
        // window OR the taskbar monitor is visible. Dropping it into background
        // mode while the taskbar monitor is live starved taskbar refreshes
        // under heavy CPU/memory pressure.
        background: any_vis_changed.then_some(!is_any_visible),
        set_interval: next_interval.filter(|_| next_interval != prev_interval),
        request_refresh,
    })
}

fn surface_sampling_interval(
    main_visible: bool,
    taskbar_visible: bool,
    speed: tm_core::settings::UpdateSpeed,
) -> Option<std::time::Duration> {
    if speed == tm_core::settings::UpdateSpeed::Paused {
        None
    } else if main_visible || taskbar_visible {
        Some(speed.interval())
    } else {
        Some(HIDDEN_INTERVAL)
    }
}

/// Deque capacity for `seconds` of visible history sampled at the fastest
/// configured speed. Split out for unit testing (audit §10).
pub(crate) fn history_cap_for(seconds: u32, min_interval_s: f64) -> usize {
    ((seconds as f64 / min_interval_s).ceil() as usize).clamp(120, 1440)
}

/// Append one tick to the rolling history, honoring the cap. Split out so
/// the ring-wrap regression test exercises the REAL retention code path.
/// The history must stay a contiguous, append-ordered `Vec` — see the field
/// doc on [`TaskManApp::history`].
pub(crate) fn push_history_point(history: &mut Vec<HistoryPoint>, cap: usize, pt: HistoryPoint) {
    if history.len() >= cap {
        history.remove(0);
    }
    history.push(pt);
}

impl TaskManApp {
    pub fn latest_snapshot(&self) -> Option<Arc<Snapshot>> {
        self.engine.latest()
    }

    /// Is any confirmation or modal dialog open? While one is up it owns the
    /// keyboard: global shortcuts (Delete, page switching, F1) and the search
    /// panel's Escape-to-clear must all stand down. The shell parts of the UI
    /// (search panel) evaluate this before the dialogs of a frame run, so it
    /// deliberately reflects the dialogs of the PREVIOUS frame plus any opened
    /// earlier in this one — a single keystroke cannot both open a dialog and
    /// race past the gate in the same frame.
    pub fn modal_open(&self) -> bool {
        self.show_help
            || self.show_settings
            || self.run_dialog_open
            || self.affinity_dialog.is_some()
            || self.pending_session_logoff.is_some()
            || self.pending_service_control.is_some()
            || self.autoruns.pending_disable.is_some()
            || self.autoruns.pending_delete.is_some()
            || self.pending_app_history_clear
            || self.pending_process_end.is_some()
            || self.pending_uac_virtualization.is_some()
            || self.startup_props.is_some()
            || self.proc_props.is_some()
            || self.active_dump.is_some()
            || self.details_state.select_columns_open
    }

    /// Request vertical scroll to bring the current tab's active selection into view.
    pub fn scroll_to_current_selection(&mut self, ctx: &egui::Context) {
        match self.tab {
            Tab::Processes => {
                if let Some(primary) = self.selection.primary() {
                    self.processes_state.park_scroll_to_pid(primary.pid);
                }
            }
            Tab::Details => {
                if let Some(primary) = self.selection.primary() {
                    self.scroll_to_pid = Some(primary.pid);
                }
            }
            Tab::Services => {
                if let Some(name) = &self.services_selected_name {
                    crate::widgets::tablekit::request_row_scroll(
                        ctx,
                        "services",
                        crate::widgets::tablekit::stable_key(name),
                    );
                }
            }
            Tab::Startup if self.shared.settings.startup_advanced_view => {
                self.autoruns.scroll_to_selection(ctx);
            }
            Tab::Startup => {
                if let Some(id) = &self.selected_startup_id {
                    crate::widgets::tablekit::request_row_scroll(
                        ctx,
                        "startup",
                        crate::widgets::tablekit::stable_key(id),
                    );
                }
            }
            Tab::Users => {
                if let Some(id) = self.selected_user {
                    crate::widgets::tablekit::request_row_scroll(
                        ctx,
                        "users",
                        crate::widgets::tablekit::stable_key(id),
                    );
                }
            }
            Tab::AppHistory => {
                if let Some(name) = crate::tabs::app_history::selected_name(ctx) {
                    crate::widgets::tablekit::request_row_scroll(
                        ctx,
                        "apphistory",
                        crate::widgets::tablekit::stable_key(&name),
                    );
                }
            }
            Tab::Performance => {
                crate::widgets::tablekit::request_row_scroll(
                    ctx,
                    "performance",
                    crate::widgets::tablekit::stable_key(&self.perf_selected_key),
                );
            }
            Tab::Drivers => self.drivers.scroll_to_selection(ctx),
        }
    }

    /// Enter in the global search box commits the search: the current page's
    /// selection lands on the first match the VISIBLE table would show — the
    /// first row of the page's own display model (the same live filter and
    /// sort the type-ahead walk uses) — and the page's one-shot scroll target
    /// is parked so the committed row is always brought into view. A
    /// selection that is itself a match is kept (it IS the committed result)
    /// and still scrolled into view. Pages whose row models live behind their
    /// own modules (Users, App history) or that have no search box
    /// (Performance) keep their selection untouched — Enter still surrenders
    /// the field's focus, so navigation works there.
    pub fn commit_search_selection(&mut self, ctx: &egui::Context) {
        let q = crate::search::Query::new(&self.search);
        match self.tab {
            Tab::Performance => {}
            Tab::Processes | Tab::Details => {
                let Some(snapshot) = self.latest_snapshot() else {
                    return;
                };
                let selected_matches = self.selection.primary().is_some_and(|identity| {
                    snapshot.process(identity.pid).is_some_and(|p| {
                        p.creation_identity() == identity.start_epoch_s && q.matches_process(p)
                    })
                });
                let identity = if selected_matches {
                    self.selection.primary().cloned()
                } else {
                    match self.tab {
                        Tab::Details => {
                            let search = crate::tabs::details::effective_search(self);
                            crate::tabs::details::first_search_match_in_display_order(
                                &snapshot,
                                &search,
                                &self.details_state,
                            )
                        }
                        _ => crate::tabs::processes::first_search_match_in_display_order(
                            &snapshot,
                            &self.search,
                            &self.processes_state,
                        ),
                    }
                };
                let Some(identity) = &identity else {
                    return;
                };
                self.selection.select_single(identity.clone());
                // Park the page's one-shot scroll target: unlike arrows and
                // type-ahead, the commit used to leave a matching-but-offscreen
                // selection invisible.
                match self.tab {
                    Tab::Details => self.scroll_to_pid = Some(identity.pid),
                    _ => self.processes_state.park_scroll_to_pid(identity.pid),
                }
            }
            Tab::Services => {
                let guard = tm_core::sync::lock(&self.shared.services_cache);
                let Some(cache) = guard.as_ref() else {
                    return;
                };
                let selected_matches = self.services_selected_name.as_deref().is_some_and(|name| {
                    cache
                        .items
                        .iter()
                        .any(|s| s.name == name && crate::tabs::services::matches_search(&q, s))
                });
                let name = if selected_matches {
                    self.services_selected_name.clone()
                } else {
                    crate::tabs::services::first_search_match_in_display_order(
                        &cache.items,
                        &q,
                        self.services_sort,
                    )
                };
                let Some(name) = name else {
                    return;
                };
                crate::widgets::tablekit::request_row_scroll(
                    ctx,
                    "services",
                    crate::widgets::tablekit::stable_key(&name),
                );
                self.services_selected_name = Some(name);
            }
            Tab::Startup if self.shared.settings.startup_advanced_view => {
                self.autoruns.commit_search(ctx, &q, &self.shared.settings);
            }
            Tab::Startup => {
                let guard = tm_core::sync::lock(&self.shared.startup_cache);
                let Some((items, _)) = guard.as_ref() else {
                    return;
                };
                let selected_matches = self.selected_startup_id.as_deref().is_some_and(|id| {
                    items
                        .iter()
                        .any(|item| item.id == id && crate::tabs::startup::matches_search(&q, item))
                });
                let id = if selected_matches {
                    self.selected_startup_id.clone()
                } else {
                    let derived = tm_core::sync::lock(&self.shared.startup_derived).clone();
                    crate::tabs::startup::first_search_match_in_display_order(
                        items,
                        &q,
                        self.startup_sort,
                        &|item| derived.shown_impact(self, item),
                    )
                };
                let Some(id) = id else {
                    return;
                };
                crate::widgets::tablekit::request_row_scroll(
                    ctx,
                    "startup",
                    crate::widgets::tablekit::stable_key(&id),
                );
                self.selected_startup_id = Some(id);
            }
            Tab::Users => {
                let id = crate::tabs::users::first_search_match_session_id(self, &q);
                let Some(id) = id else {
                    return;
                };
                self.selected_user = Some(id);
                crate::widgets::tablekit::request_row_scroll(
                    ctx,
                    "users",
                    crate::widgets::tablekit::stable_key(id),
                );
            }
            Tab::AppHistory => {
                let name = crate::tabs::app_history::first_search_match_name(self, &q);
                let Some(name) = name else {
                    return;
                };
                crate::tabs::app_history::set_selected_name(ctx, Some(name.clone()));
                crate::widgets::tablekit::request_row_scroll(
                    ctx,
                    "apphistory",
                    crate::widgets::tablekit::stable_key(&name),
                );
            }
            Tab::Drivers => self.drivers.commit_search(ctx, &q),
        }
    }

    /// Whether a stored process identity still matches the live snapshot
    /// (start-time check; audit §7). `None` start times degrade gracefully:
    /// presence alone is then accepted.
    pub fn identity_is_live(&self, identity: &ProcessIdentity) -> bool {
        self.latest_snapshot()
            .as_ref()
            .and_then(|s| s.process(identity.pid))
            .is_some_and(|p| {
                !p.synthetic
                    && (p.creation_identity().is_none()
                        || p.creation_identity() == identity.start_epoch_s)
            })
    }

    /// The active UI language.
    pub fn lang(&self) -> i18n::Lang {
        i18n::lang()
    }

    /// Build a table with this tab's persisted column widths restored.
    pub fn make_table(&self, id: &'static str, cols: Vec<TmColumn>) -> TmTable {
        let saved = self.shared.settings.col_widths.get(id);
        TmTable::new(id, cols, saved)
    }

    /// Row height the user chose for the list page with this table id.
    pub fn row_height(&self, table: &str) -> f32 {
        crate::widgets::tablekit::row_height(self.shared.settings.row_density(table))
    }

    /// Persist resized column widths through the debounced settings writer.
    ///
    /// Every logical width change marks the snapshot dirty; coalescing in
    /// the writer (~250 ms) replaces the old mouse-up save, which depended
    /// on fragile previous-frame gesture state.
    pub fn persist_table(&mut self, table: &TmTable) {
        if table.changed_this_frame() {
            self.shared
                .settings
                .col_widths
                .insert(table.id.to_string(), table.stored_widths());
            self.save_settings();
        }
    }

    /// Persist a user-defined column order by stable identifiers. An order
    /// equal to the built-in one is REMOVED rather than written, so a default
    /// layout leaves no stale ids in the file for a future build to honour.
    pub fn persist_column_order(&mut self, table: &str, order: Vec<String>, default: &[String]) {
        if order == default {
            self.shared.settings.col_order.remove(table);
        } else {
            self.shared
                .settings
                .col_order
                .insert(table.to_string(), order);
        }
        self.save_settings();
    }

    /// Persist a table sort by stable identifiers (never by display index,
    /// because optional/reordered columns can change that index).
    pub fn persist_sort(&mut self, table: &str, column: &str, ascending: bool) {
        let next = tm_core::settings::SortPreference {
            column: column.to_string(),
            ascending,
        };
        if self.shared.settings.table_sort.get(table) == Some(&next) {
            return;
        }
        self.shared
            .settings
            .table_sort
            .insert(table.to_string(), next);
        self.save_settings();
    }

    /// Jump to the services tab and highlight the service hosted by `pid`.
    /// Windows-only callers today (service→PID lookup); kept compiled on all
    /// targets so the API surface stays identical.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn goto_services_for_pid(&mut self, pid: u32, ctx: &egui::Context) {
        self.tab = crate::app::Tab::Services;
        let actions = self.actions.clone();
        let jump = self.svc_jump.clone();
        let toasts = self.shared.toasts.clone();
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let job = move || match actions.list_services() {
            Ok(list) => {
                if let Some(svc) = list.iter().find(|s| s.pid == Some(pid)) {
                    *tm_core::sync::lock(&jump) = Some(svc.name.clone());
                } else {
                    crate::app::toast_from(
                        &toasts,
                        tm_core::i18n::trf(tm_core::i18n::K::NoServiceForPid, &[&pid.to_string()]),
                    );
                }
            }
            Err(e) => crate::app::toast_alert_from(
                &toasts,
                tm_core::i18n::trf(tm_core::i18n::K::ErrMsg, &[&e.to_string()]),
            ),
        };
        match &self.shared.executor {
            Some(executor) => {
                if !executor.run_quiet(wake, job) {
                    self.shared.toast_alert(i18n::tr(K::ActionQueueFull));
                }
            }
            None => {
                drop(job);
                self.shared.toast_alert(i18n::tr(K::ActionFailed));
            }
        }
    }

    /// End one exact process identity on the short-action executor.
    ///
    /// A forced end skips the platform's graceful phase. A backend without one
    /// reports that through `Capabilities::force_kill` and no caller offers the
    /// choice, so this never promises a platform something it cannot do.
    pub fn end_process_identity(
        &mut self,
        ctx: &egui::Context,
        identity: ProcessIdentity,
        tree: bool,
        force: bool,
        name: String,
    ) {
        if !self.identity_is_live(&identity) {
            self.shared.toast(i18n::tr(K::ProcessExited));
            return;
        }
        let pid = identity.pid;
        let start = identity.start_epoch_s;
        let actions = self.actions.clone();
        self.run_action(
            ctx,
            move || {
                if tree {
                    i18n::trf(K::TreeOfEndedToast, &[&name])
                } else {
                    i18n::trf(K::NameEndedToast, &[&name])
                }
            },
            move || {
                if force {
                    actions.terminate_process_forced(pid, start, tree)
                } else {
                    actions.kill_process(pid, start, tree)
                }
            },
        );
    }

    /// Resolve every selected row to a live identity plus its display name,
    /// dropping the ones that exited (and the synthetic CPU-attribution
    /// pseudo-rows, which own no process at all).
    pub fn live_selection_targets(&self) -> Vec<(ProcessIdentity, String)> {
        let Some(snapshot) = self.latest_snapshot() else {
            return Vec::new();
        };
        self.selection
            .all()
            .iter()
            .filter(|identity| self.identity_is_live(identity))
            .filter_map(|identity| {
                snapshot
                    .process(identity.pid)
                    .filter(|process| !process.synthetic)
                    .map(|process| (identity.clone(), process.shown_name().to_string()))
            })
            .collect()
    }

    /// Park the selected live processes behind the Delete-key confirmation.
    fn confirm_selected_process_end(&mut self) {
        let targets = if self.tab == Tab::Processes {
            crate::tabs::processes::termination_targets_for_selection(self)
        } else {
            self.live_selection_targets()
        };
        if targets.is_empty() {
            if !self.selection.is_empty() {
                self.selection.clear();
                self.shared.toast(i18n::tr(K::ProcessExited));
            }
            return;
        }
        self.pending_process_end = Some(PendingProcessEnd {
            targets,
            tree: false,
            force: false,
        });
    }

    /// End a whole confirmed batch.
    ///
    /// ONE job on the executor, not one per target. The executor is bounded at
    /// 64 queued jobs on purpose, so a 200-row selection would overflow it and
    /// answer with a toast storm; a single job also means a single summary
    /// toast and a single post-action refresh. Individual refusals are counted
    /// rather than aborting the batch — a protected process in the middle of a
    /// selection must not stop the rest.
    pub fn end_process_batch(
        &mut self,
        ctx: &egui::Context,
        mut targets: Vec<(ProcessIdentity, String)>,
        tree: bool,
        force: bool,
    ) {
        if targets.len() == 1 {
            let (identity, name) = targets.remove(0);
            self.end_process_identity(ctx, identity, tree, force, name);
            return;
        }
        if targets.is_empty() {
            return;
        }
        let total = targets.len();
        let actions = self.actions.clone();
        let ended = Arc::new(AtomicUsize::new(0));
        let counter = ended.clone();
        self.run_action_refreshing(
            ctx,
            move || {
                // Evaluated on the worker AFTER the job, so the count is final.
                let ok = ended.load(Ordering::Relaxed);
                if ok == total {
                    i18n::trf(K::ProcessesEndedToast, &[&total.to_string()])
                } else {
                    i18n::trf(
                        K::ProcessesEndedPartial,
                        &[&ok.to_string(), &total.to_string()],
                    )
                }
            },
            move || {
                crate::action_executor::apply_batch(targets, &counter, |(identity, _)| {
                    if force {
                        actions.terminate_process_forced(identity.pid, identity.start_epoch_s, tree)
                    } else {
                        actions.kill_process(identity.pid, identity.start_epoch_s, tree)
                    }
                })
            },
        );
    }

    /// Set efficiency mode on a whole selection, to ONE state.
    ///
    /// Toggling each row against its own current state would leave a mixed
    /// selection mixed the other way round, which is never what "turn this on
    /// for these" means. The state comes from `on`; callers derive it from the
    /// row the user acted on. Batched into one executor job for the same
    /// reasons as [`Self::end_process_batch`].
    pub fn set_efficiency_mode_batch(
        &mut self,
        ctx: &egui::Context,
        targets: Vec<ProcessIdentity>,
        on: bool,
    ) {
        let total = targets.len();
        if total == 0 {
            return;
        }
        let actions = self.actions.clone();
        let completed = Arc::new(AtomicUsize::new(0));
        let completed_for_msg = completed.clone();
        let completed_for_job = completed.clone();
        let msg = move || {
            let done = completed_for_msg.load(Ordering::Relaxed);
            let base = i18n::trf(K::EfficiencyChangedCount, &[&done.to_string()]);
            if done < total {
                format!("{base} ({done}/{total})")
            } else {
                base
            }
        };
        self.run_action_refreshing(ctx, msg, move || {
            crate::action_executor::apply_batch(targets, &completed_for_job, |identity| {
                actions.set_efficiency_mode_checked(identity.pid, identity.start_epoch_s, on)
            })
        });
    }

    /// Whether the primary selected row currently has efficiency mode on.
    /// A batch toggle flips away from this one answer.
    pub fn primary_efficiency_mode(&self) -> bool {
        self.selection
            .primary()
            .and_then(|identity| {
                self.latest_snapshot()
                    .as_ref()
                    .and_then(|snapshot| snapshot.process(identity.pid))
                    .and_then(|process| process.power_throttled)
            })
            .unwrap_or(false)
    }

    /// Suspend or resume a batch of selected processes.
    pub fn set_suspended_batch(
        &mut self,
        ctx: &egui::Context,
        targets: Vec<ProcessIdentity>,
        suspend: bool,
    ) {
        let total = targets.len();
        if total == 0 {
            return;
        }
        let actions = self.actions.clone();
        let msg = move || {
            if total == 1 {
                if suspend {
                    i18n::tr(K::ProcessSuspendedToast).to_string()
                } else {
                    i18n::tr(K::ProcessResumedToast).to_string()
                }
            } else if suspend {
                i18n::trf(K::ProcessesSuspendedToast, &[&total.to_string()])
            } else {
                i18n::trf(K::ProcessesResumedToast, &[&total.to_string()])
            }
        };
        // A refused or vanished target must not be toasted as suspended:
        // `apply_batch` turns any failure into the error toast (with the
        // completed count when only some targets failed).
        let completed = AtomicUsize::new(0);
        self.run_action_refreshing(ctx, msg, move || {
            crate::action_executor::apply_batch(targets, &completed, |identity| {
                actions.suspend_process_checked(identity.pid, identity.start_epoch_s, suspend)
            })
        });
    }

    /// Whether the primary selected row currently has suspended status.
    /// A batch toggle flips away from this one answer.
    pub fn primary_suspended(&self) -> bool {
        self.selection
            .primary()
            .and_then(|identity| {
                self.latest_snapshot()
                    .as_ref()
                    .and_then(|snapshot| snapshot.process(identity.pid))
                    .map(|process| process.status == tm_core::model::ProcStatus::Suspended)
            })
            .unwrap_or(false)
    }

    #[cfg(target_os = "windows")]
    fn sync_native_topmost(&mut self, frame: &eframe::Frame) {
        let enabled = self.shared.settings.always_on_top;
        if self.native_topmost_applied == Some(enabled) {
            return;
        }
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = frame.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        tm_platform::set_strict_topmost(win32.hwnd.get(), enabled);
        // The window exists now; stop advertising the band to child processes.
        tm_platform::clear_topmost_band();
        self.native_topmost_applied = Some(enabled);
    }

    /// Make Windows paint its caption in the app's own colors.
    ///
    /// The strip immediately below the caption is the search panel, which
    /// fills with `window_bg`; matching the caption to it is what turns two
    /// visibly different bands into one surface. Without this the caption
    /// also keeps light-mode glyphs over a dark UI, because the button
    /// highlights are drawn by DWM and only `IMMERSIVE_DARK_MODE` reaches
    /// them.
    ///
    /// With Mica active the caption colors are reset to DWM's default and
    /// the DWM frame covers the whole client area, so the material shows
    /// behind every panel painted transparent. Each configured Mica area paints transparent
    /// only when `self.mica_active` holds — DWM accepted the backdrop AND
    /// the surface carries per-pixel alpha.
    /// Keep the active accent palette synchronized with the user's setting and
    /// live Windows colorization broadcasts. Cheap to call every frame: only
    /// queries the registry when the setting or Windows broadcast generation
    /// changed.
    pub fn sync_accent_color(&mut self, ctx: &egui::Context) {
        let mode = self.shared.settings.accent_color_mode;
        let custom = self.shared.settings.accent_custom_color;
        let generation = tm_platform::system_accent_generation();
        let key = (mode, custom, generation);
        if self.accent_applied == Some(key) {
            return;
        }
        self.accent_applied = Some(key);
        let (base, light2) = match mode {
            tm_core::settings::AccentColorMode::System => {
                // Unit tests share the process-global theme state across
                // parallel harnesses and must not depend on the host machine's
                // personal Windows accent color.
                #[cfg(test)]
                {
                    (tm_core::settings::DEFAULT_ACCENT_COLOR, None)
                }
                #[cfg(not(test))]
                {
                    tm_platform::system_accent_color()
                        .map(|a| (a.base, a.light2))
                        .unwrap_or((tm_core::settings::DEFAULT_ACCENT_COLOR, None))
                }
            }
            tm_core::settings::AccentColorMode::Custom => (custom, None),
        };
        if crate::theme::set_accent_color(base, light2) {
            ctx.request_repaint();
        }
    }

    fn sync_title_bar(
        &mut self,
        ctx: &egui::Context,
        pal: &crate::theme::Palette,
        frame: &eframe::Frame,
    ) {
        let dark = matches!(ctx.theme(), egui::Theme::Dark);
        let caption = [pal.window_bg.r(), pal.window_bg.g(), pal.window_bg.b()];
        let settings = &self.shared.settings;
        // The DWM backdrop depends only on WHETHER any Mica area is
        // configured, not on which one — the per-area painting reads the
        // settings live every frame.
        let any_mica = settings.mica_titlebar
            || settings.mica_sidebar
            || settings.mica_header
            || settings.mica_content;
        if self.title_bar_applied != Some((caption, dark, any_mica)) {
            #[cfg(target_os = "windows")]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                let Ok(handle) = frame.window_handle() else {
                    return;
                };
                let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                    return;
                };
                let hwnd = win32.hwnd.get();
                tm_platform::install_integrated_titlebar(
                    hwnd,
                    // Caption buttons are non-client areas: their hover changes
                    // reach the window procedure, never egui, so the title bar
                    // wakes the UI itself instead of the highlight waiting for
                    // whatever repaints next.
                    std::sync::Arc::new({
                        let ctx = ctx.clone();
                        move || ctx.request_repaint()
                    }),
                );
                // Mica is only truly active when BOTH DWM accepted the backdrop
                // AND the presentation path can composite per-pixel alpha. The
                // BitBlt/DIB fallback cannot — transparent pixels would paint
                // solid black there. Gate the DWM backdrop request on the
                // surface capability so a BitBlt fallback never gets DWMSBT_MAINWINDOW.
                let transparent_surface = frame.info().transparent_surface;
                let backdrop_ok = tm_platform::apply_title_bar(
                    hwnd,
                    caption,
                    [pal.text.r(), pal.text.g(), pal.text.b()],
                    [pal.window_bg.r(), pal.window_bg.g(), pal.window_bg.b()],
                    dark,
                    any_mica && transparent_surface,
                );
                self.mica_active = backdrop_ok && transparent_surface;
            }
            // Non-Windows hosts have no DWM caption to repaint; the palette is
            // still tracked so a future backend can reuse this hook.
            #[cfg(not(target_os = "windows"))]
            {
                let _ = frame;
                self.mica_active = false;
            }
            self.title_bar_applied = Some((caption, dark, any_mica));
        }
    }

    /// End the selected processes (toolbar "Task beenden") — on the executor.
    /// Uses the stored exact identities; vanished or recycled PIDs are
    /// refused. A single row keeps Task Manager's one-click behavior; several
    /// rows go through the confirmation, because that is a different question.
    pub fn end_selected(&mut self, ctx: &egui::Context) {
        let visible_selection_count = self.selection.len();
        let mut targets = if self.tab == Tab::Processes {
            crate::tabs::processes::termination_targets_for_selection(self)
        } else {
            self.live_selection_targets()
        };
        if targets.is_empty() {
            self.selection.clear();
            self.shared.toast(i18n::tr(K::ProcessExited));
            return;
        }
        // One collapsed Processes row can represent several hidden processes.
        // It is still one visible task, so preserve the toolbar's existing
        // one-click behavior and execute its resolved members as one batch.
        if self.tab == Tab::Processes && visible_selection_count == 1 {
            self.end_process_batch(ctx, targets, false, false);
            return;
        }
        if targets.len() == 1 {
            let (identity, name) = targets.remove(0);
            // The Delete key is the one place that confirms a single end, and
            // it never forces: a keystroke may not cost a process its last
            // chance to save.
            self.end_process_identity(ctx, identity, false, false, name);
            return;
        }
        self.pending_process_end = Some(PendingProcessEnd {
            targets,
            tree: false,
            force: false,
        });
    }

    /// Frame-rate diagnostics (TASKMAN_FPS_PROBE=1): measures the interval
    /// between consecutive frames, keeps a short-window average and draws a
    /// compact overlay comparing the achieved rate with the display's
    /// refresh rate. Once per second the numbers are also logged.
    fn update_fps_probe(&mut self, ctx: &egui::Context) {
        const EMA: f64 = 0.15; // ~7-frame time constant at 144 Hz
        const OUTLIER_MS: f64 = 500.0; // window hidden / machine slept

        let now = std::time::Instant::now();
        if let Some(prev) = self.last_frame {
            let dt_ms = (now - prev).as_secs_f64() * 1000.0;
            if dt_ms < OUTLIER_MS {
                self.fps_frames += 1;
                self.fps_ema_ms = if self.fps_ema_ms <= 0.0 {
                    dt_ms
                } else {
                    self.fps_ema_ms + EMA * (dt_ms - self.fps_ema_ms)
                };
            }
        }
        self.last_frame = Some(now);

        let elapsed = now.duration_since(self.fps_window_start);
        if elapsed.as_secs_f64() >= 1.0 {
            let fps = self.fps_frames as f64 / elapsed.as_secs_f64();
            tracing::info!(
                fps,
                frame_ms = format_args!("{:.2}", self.fps_ema_ms),
                display_hz = self.display_hz.unwrap_or(0.0),
                "fps probe"
            );
            self.fps_frames = 0;
            self.fps_window_start = now;
        }

        // Overlay: top-right, unobtrusive, only in probe mode.
        let hz = self
            .display_hz
            .map_or_else(|| "?".to_string(), |h| format!("{h:.0}"));
        let line = if self.fps_ema_ms > 0.0 {
            format!(
                "{:.1} fps · {:.1} ms · {} Hz",
                1000.0 / self.fps_ema_ms.max(0.01),
                self.fps_ema_ms,
                hz
            )
        } else {
            format!("… fps · {hz} Hz")
        };
        egui::Area::new(egui::Id::unique("tm_fps_overlay"))
            .anchor(egui::Align2::RIGHT_TOP, [-8.0, 26.0])
            // Only to look at: it must not take clicks from the title bar.
            .order(egui::Order::Tooltip)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.monospace(line);
                });
            });
    }

    /// Count one flattened-model rebuild for the `TASKMAN_INPUT_STATS=1`
    /// summary (Processes and Details are the pages that call this). A page
    /// rebuilds its rows only when the data, the sort or the filter changed —
    /// never on a scroll frame.
    pub fn note_table_model_rebuild(&mut self) {
        self.input_stats.model_rebuilds = self.input_stats.model_rebuilds.saturating_add(1);
    }

    /// Count one painted table's icon work for the `TASKMAN_INPUT_STATS=1`
    /// summary: `memo_hits` rows reused an answer the frame memo already had,
    /// `lookups` rows had to ask the icon cache. The two add up to the rows
    /// painted, so the memo's effect is directly readable. Only Processes and
    /// Details report here — the pages that still resolve one icon per row do
    /// not, so this is their work, not the application's.
    pub fn note_icon_work(&mut self, memo_hits: u64, lookups: u64) {
        self.input_stats.icon_memo_hits += memo_hits;
        self.input_stats.icon_lookups += lookups;
    }

    /// Count one painted table's clipped-text measurements for the
    /// `TASKMAN_INPUT_STATS=1` summary: each one is a text layout spent on a
    /// hover answer.
    pub fn note_text_measures(&mut self, measures: u64) {
        self.input_stats.text_measures += measures;
    }

    /// Start resolving the icon of every executable in a new snapshot, and the
    /// platform's default icon, the moment the snapshot arrives.
    ///
    /// Every page that paints process rows keys its icons on the executable
    /// path, so this is the one place that sees a new process first: its icon
    /// is being looked up while its row is laid out, instead of after a page
    /// rebuild or a first paint finds it missing, and switching to another page
    /// finds every icon already resolved. The cache skips what it already holds,
    /// is resolving, or is backing off from, so a steady snapshot costs one set
    /// insert per process and one map lookup per distinct executable.
    fn prefetch_snapshot_icons(&self, snapshot: &Snapshot) {
        self.shared.icons.warm_default_icon(&self.actions);
        self.shared.icons.prefetch_paths(
            &self.actions,
            snapshot
                .processes
                .iter()
                .filter_map(|process| process.exe_path.as_deref()),
        );
    }

    /// Warm the icon cache for the rows a page just rebuilt.
    ///
    /// A row whose icon is still being resolved paints an EMPTY icon cell, so
    /// a list that only ever asks on the paint path grows its icons one
    /// answer per frame while the user watches. Handing the model's keys over
    /// here starts the extractions before those rows are first painted. Called
    /// from the rebuild, never from the paint path, and gated by
    /// [`IconPrefetch`] on the pages that rebuild every frame. A rebuild with no
    /// icon keys at all prefetched nothing, so it is not counted.
    pub fn prefetch_icons(&mut self, keys: Vec<String>) {
        if keys.is_empty() {
            return;
        }
        let prefetched = keys.len() as u64;
        self.input_stats.icon_prefetch_calls =
            self.input_stats.icon_prefetch_calls.saturating_add(1);
        self.input_stats.icon_prefetch_keys = self
            .input_stats
            .icon_prefetch_keys
            .saturating_add(prefetched);
        self.shared.icons.prefetch(&self.actions, keys);
    }

    pub fn prefetch_icon_paths<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a std::path::Path>,
    ) {
        let seen = self.shared.icons.prefetch_paths(&self.actions, paths);
        if seen > 0 {
            self.input_stats.icon_prefetch_calls =
                self.input_stats.icon_prefetch_calls.saturating_add(1);
            self.input_stats.icon_prefetch_keys = self
                .input_stats
                .icon_prefetch_keys
                .saturating_add(seen as u64);
        }
    }

    pub fn prefetch_icon_keys<'a>(&mut self, keys: impl IntoIterator<Item = &'a str>) {
        let seen = self.shared.icons.prefetch_keys(&self.actions, keys);
        if seen > 0 {
            self.input_stats.icon_prefetch_calls =
                self.input_stats.icon_prefetch_calls.saturating_add(1);
            self.input_stats.icon_prefetch_keys = self
                .input_stats
                .icon_prefetch_keys
                .saturating_add(seen as u64);
        }
    }

    /// Input/render diagnostics (`TASKMAN_INPUT_STATS=1`): logs `CursorMoved`
    /// and `MouseWheel` decisions, software-renderer pass/paint/present timings,
    /// tile-damage skip ratio, AccessKit activation, and top repaint causes
    /// once per second.
    fn update_input_stats(&mut self, ctx: &egui::Context) {
        for cause in ctx.repaint_causes() {
            *self
                .input_stats
                .causes
                .entry((cause.file, cause.line))
                .or_insert(0) += 1;
        }
        let elapsed = self.input_stats.window_start.elapsed();
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let secs = elapsed.as_secs_f64().max(0.001);
        let moves = egui_winit::pointer_move_stats_take();
        let wheels = egui_winit::wheel_repaint_stats_take();
        let sw = eframe::software_frame_stats_take();

        let mut top: Vec<((&'static str, u32), u32)> = self.input_stats.causes.drain().collect();
        top.sort_by_key(|a| std::cmp::Reverse(a.1));
        top.truncate(4);
        let causes_summary: Vec<String> = top
            .into_iter()
            .map(|((file, line), count)| {
                let short = file.rsplit(['/', '\\']).next().unwrap_or(file);
                format!("{short}:{line}({count})")
            })
            .collect();

        let frames = sw.frames.max(1) as f64;
        let to_ms = |ns: u64| ns as f64 / 1_000_000.0;
        let painted_frames = sw.frames.saturating_sub(sw.skipped_damage).max(1) as f64;
        // The icon cache's own counters ride this window: `ready`, `failed`,
        // `queued` and `in_flight` are what the cache holds right now, and
        // `prefetched` is its running total since the cache was created — not
        // this window's, unlike `icon_prefetch_calls`/`icon_prefetch_keys`, which
        // the summary resets. The two are not meant to match even over a window:
        // the pages count the keys they hand over, the cache counts the ones it
        // enqueued after dropping keys that were already cached or backing off. A
        // window with icon lookups but no prefetch call, and a `queued` that keeps
        // growing, is a page still resolving icons from the paint path.
        let icons = self.shared.icons.stats();
        tracing::info!(
            moves_s = format_args!("{:.0}", moves.total_moves as f64 / secs),
            dup = moves.skipped_dup_pos,
            same_target = moves.skipped_same_target,
            stable_veto = moves.vetoed_by_stable_rect,
            coalesced = moves.skipped_coalesced,
            repaint_now = moves.repaint_now,
            trailing = moves.trailing_armed,
            active = moves.pointer_active_now,
            wheel = wheels.wheel_events,
            wheel_coalesced = wheels.coalesced_events,
            wheel_immediate = wheels.immediate_repaints,
            wheel_trailing = wheels.trailing_repaints,
            fps = format_args!("{:.1}", sw.frames as f64 / secs),
            skipped_damage = sw.skipped_damage,
            dirty_tiles = format_args!("{}/{}", sw.dirty_tiles, sw.total_tiles),
            pass_avg_ms = format_args!("{:.2}", to_ms(sw.pass_ns_sum) / frames),
            pass_max_ms = format_args!("{:.2}", to_ms(sw.pass_ns_max)),
            paint_avg_ms = format_args!("{:.2}", to_ms(sw.paint_ns_sum) / frames),
            paint_max_ms = format_args!("{:.2}", to_ms(sw.paint_ns_max)),
            present_avg_ms = format_args!("{:.2}", to_ms(sw.present_ns_sum) / painted_frames),
            present_max_ms = format_args!("{:.2}", to_ms(sw.present_ns_max)),
            model_rebuilds = self.input_stats.model_rebuilds,
            icon_lookups = self.input_stats.icon_lookups,
            icon_memo_hits = self.input_stats.icon_memo_hits,
            icon_ready = icons.ready,
            icon_failed = icons.failed,
            icon_queued = icons.queued,
            icon_in_flight = icons.in_flight,
            icon_prefetched = icons.prefetched,
            icon_prefetch_calls = self.input_stats.icon_prefetch_calls,
            icon_prefetch_keys = self.input_stats.icon_prefetch_keys,
            text_measures = self.input_stats.text_measures,
            accesskit = ctx.is_accesskit_enabled(),
            causes = %causes_summary.join(","),
            "input stats"
        );
        self.input_stats.window_start = std::time::Instant::now();
        self.input_stats.model_rebuilds = 0;
        self.input_stats.icon_memo_hits = 0;
        self.input_stats.icon_lookups = 0;
        self.input_stats.icon_prefetch_calls = 0;
        self.input_stats.icon_prefetch_keys = 0;
        self.input_stats.text_measures = 0;
    }
}

pub(crate) fn create_app_actions(mock: bool) -> Arc<dyn PlatformActions> {
    if mock {
        Arc::from(tm_platform::create_mock_actions())
    } else {
        Arc::from(tm_platform::create_actions())
    }
}

#[cfg(test)]
#[path = "app_keyboard_tests.rs"]
mod keyboard_tests;

#[cfg(test)]
#[path = "damage_tests.rs"]
mod damage_tests;

#[cfg(test)]
#[path = "frame_cost.rs"]
mod frame_cost;

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit §10: history capacity derives from the configured graph window
    /// sampled at the fastest speed, clamped to sane bounds.
    /// The settings offer every page as start page, so the loader has to accept
    /// every one of them.
    #[test]
    fn every_page_survives_as_start_page() {
        for tab in Tab::ALL {
            let ini = format!("[general]\ndefault_start_page={}\n", tab.key());
            let settings = Settings::from_ini_text(&ini);
            assert_eq!(Tab::from_key(&settings.default_start_page), Some(tab));
        }
    }

    #[test]
    fn history_cap_matches_window_and_speed() {
        // 60 s at 0.5 s fastest interval = 120 points.
        assert_eq!(history_cap_for(60, 0.5), 120);
        // 120 s window doubles the requirement.
        assert_eq!(history_cap_for(120, 0.5), 240);
        // Clamp floor.
        assert_eq!(history_cap_for(10, 0.5), 120);
        // Clamp ceiling (600 s max setting -> 1200 < 1440 cap).
        assert_eq!(history_cap_for(600, 0.5), 1200);
        // Non-divisible windows round UP so the requested span always fits
        // (240 s / 1.5 s = exactly 160 here).
        assert_eq!(history_cap_for(241, 1.5), 161);
    }

    #[test]
    fn child_priority_policy_actively_resolves_the_requested_class() {
        let parent = |policy, parent_priority| {
            Some(RuntimeChildRule {
                policy,
                parent_priority,
            })
        };
        let inherit = parent(ChildPriorityPolicy::Inherit, Some(PriorityClass::High));
        let reset = parent(ChildPriorityPolicy::NoInherit, Some(PriorityClass::High));
        let override_low = parent(
            ChildPriorityPolicy::Override(PriorityClass::Low),
            Some(PriorityClass::High),
        );
        assert_eq!(
            resolve_automatic_priority(None, false, inherit),
            PriorityResolution {
                priority: Some(PriorityClass::High),
                from_child_policy: true,
            }
        );
        assert_eq!(
            resolve_automatic_priority(None, false, reset),
            PriorityResolution {
                priority: Some(PriorityClass::Normal),
                from_child_policy: true,
            }
        );
        assert_eq!(
            resolve_automatic_priority(None, false, override_low),
            PriorityResolution {
                priority: Some(PriorityClass::Low),
                from_child_policy: true,
            }
        );
    }

    #[test]
    fn targeted_child_priority_overrides_beat_the_parent_policy() {
        let parent = Some(RuntimeChildRule {
            policy: ChildPriorityPolicy::Override(PriorityClass::Low),
            parent_priority: Some(PriorityClass::High),
        });
        assert_eq!(
            resolve_automatic_priority(Some(PriorityClass::AboveNormal), false, parent),
            PriorityResolution {
                priority: Some(PriorityClass::AboveNormal),
                from_child_policy: false,
            }
        );
        assert_eq!(
            resolve_automatic_priority(Some(PriorityClass::AboveNormal), true, parent),
            PriorityResolution::default(),
            "a direct manual choice also suppresses a queued saved rule"
        );
    }

    #[test]
    fn child_policy_never_dispatches_an_unknown_priority() {
        for policy in [
            ChildPriorityPolicy::Inherit,
            ChildPriorityPolicy::Override(PriorityClass::Unknown),
        ] {
            assert_eq!(
                resolve_automatic_priority(
                    None,
                    false,
                    Some(RuntimeChildRule {
                        policy,
                        parent_priority: None,
                    }),
                ),
                PriorityResolution::default()
            );
        }
        assert_eq!(
            resolve_automatic_priority(
                None,
                false,
                Some(RuntimeChildRule {
                    policy: ChildPriorityPolicy::NoInherit,
                    parent_priority: None,
                }),
            ),
            PriorityResolution {
                priority: Some(PriorityClass::Normal),
                from_child_policy: true,
            },
            "reset to Normal is active even without a parent override"
        );
    }

    #[test]
    fn child_core_type_policy_actively_resolves_the_requested_preference() {
        let parent = |policy, parent_core_type| {
            Some(RuntimeChildCoreTypeRule {
                policy,
                parent_core_type,
            })
        };
        let inherit = parent(
            ChildCoreTypePolicy::Inherit,
            Some(CoreTypePreference::Performance),
        );
        let reset = parent(
            ChildCoreTypePolicy::NoInherit,
            Some(CoreTypePreference::Performance),
        );
        let override_e = parent(
            ChildCoreTypePolicy::Override(CoreTypePreference::Efficiency),
            Some(CoreTypePreference::Performance),
        );
        assert_eq!(
            resolve_automatic_core_type(None, false, inherit),
            CoreTypeResolution {
                core_type: Some(CoreTypePreference::Performance),
                from_child_policy: true,
            }
        );
        assert_eq!(
            resolve_automatic_core_type(None, false, reset),
            CoreTypeResolution {
                core_type: Some(CoreTypePreference::Both),
                from_child_policy: true,
            },
            "reset to Both is active even without a parent core type"
        );
        assert_eq!(
            resolve_automatic_core_type(None, false, override_e),
            CoreTypeResolution {
                core_type: Some(CoreTypePreference::Efficiency),
                from_child_policy: true,
            }
        );
    }

    #[test]
    fn targeted_child_core_type_overrides_beat_the_parent_policy() {
        let parent = Some(RuntimeChildCoreTypeRule {
            policy: ChildCoreTypePolicy::Override(CoreTypePreference::Efficiency),
            parent_core_type: Some(CoreTypePreference::Performance),
        });
        assert_eq!(
            resolve_automatic_core_type(Some(CoreTypePreference::Performance), false, parent),
            CoreTypeResolution {
                core_type: Some(CoreTypePreference::Performance),
                from_child_policy: false,
            },
            "the child's own saved core type beats the parent policy"
        );
        assert_eq!(
            resolve_automatic_core_type(Some(CoreTypePreference::Performance), true, parent),
            CoreTypeResolution::default(),
            "a direct manual choice also suppresses a queued saved rule"
        );
    }

    #[test]
    fn child_core_type_inherit_without_parent_type_dispatches_nothing() {
        assert_eq!(
            resolve_automatic_core_type(
                None,
                false,
                Some(RuntimeChildCoreTypeRule {
                    policy: ChildCoreTypePolicy::Inherit,
                    parent_core_type: None,
                }),
            ),
            CoreTypeResolution::default()
        );
    }

    /// The prefetch hands the cache a page's DISTINCT image paths in row
    /// order: a repeated image is one key, a row without an image is skipped
    /// (it paints the platform default), and the cap stops at what the cache
    /// can actually keep.
    #[test]
    fn icon_prefetch_keys_dedups_skips_and_caps() {
        assert!(icon_prefetch_keys(Vec::<Option<&str>>::new()).is_empty());
        assert!(icon_prefetch_keys([None, None]).is_empty());
        let keys = icon_prefetch_keys([Some("/apps/a"), None, Some("/apps/b"), Some("/apps/a")]);
        assert_eq!(keys.len(), 2, "{keys:?}");
        assert_eq!(keys[0], "/apps/a");
        assert_eq!(keys[1], "/apps/b");

        // One list longer than the cap: the tail of the model is not handed
        // over, and the rows the paint order shows first are the ones kept.
        let mut paths: Vec<String> = Vec::new();
        for i in 0..ICON_PREFETCH_LIMIT + 8 {
            paths.push(format!("/apps/app{i}"));
        }
        let mut refs: Vec<Option<&str>> = Vec::with_capacity(paths.len());
        for path in &paths {
            refs.push(Some(path.as_str()));
        }
        let keys = icon_prefetch_keys(refs);
        assert_eq!(keys.len(), ICON_PREFETCH_LIMIT);
        assert_eq!(keys.first().map(String::as_str), Some("/apps/app0"));
        let last = format!("/apps/app{}", ICON_PREFETCH_LIMIT - 1);
        assert_eq!(keys.last().map(String::as_str), Some(last.as_str()));
    }

    /// The pages that rebuild their rows every frame prefetch on a new sample
    /// or a new search and on nothing else — asking the cache for the same
    /// keys on every frame is exactly the hot-path work the prefetch removes.
    #[test]
    fn the_frame_built_pages_prefetch_only_when_their_rows_changed() {
        let mut gates = IconPrefetch::default();
        assert!(gates.users_due(10, 0, ""), "the first frame prefetches");
        assert!(!gates.users_due(10, 0, ""));
        assert!(gates.users_due(11, 0, ""), "a new sample rebuilds the rows");
        assert!(!gates.users_due(11, 0, ""));
        assert!(
            gates.users_due(11, 1, ""),
            "expanding a session adds rows without a new sample"
        );
        assert!(!gates.users_due(11, 1, ""));
        assert!(
            gates.users_due(11, 1, "chr"),
            "a new search rebuilds them too"
        );
        assert!(!gates.users_due(11, 1, "chr"));

        // Startup is keyed on the fetched list, whose identity is its timestamp:
        // the same list must not re-ask even though the page rebuilds every frame.
        let fetched_at = std::time::Instant::now();
        assert!(gates.startup_due(fetched_at, ""));
        assert!(!gates.startup_due(fetched_at, ""));
        assert!(gates.startup_due(fetched_at, "chr"));

        // Each page keeps its own gate: another page's prefetch must not spend
        // this one's.
        assert!(gates.app_history_due(11, "chr"));
        assert!(!gates.users_due(11, 1, "chr"));
        assert!(!gates.startup_due(fetched_at, "chr"));
        assert!(!gates.app_history_due(11, "chr"));
    }

    /// Regression: the Processes and Users pages state the machine's disk
    /// active time in the header and show each process's share of it, but
    /// only the Performance page asked for `DISK_RATE`. Half a minute (the
    /// PDH keep-alive) after leaving that page the counters shut down, every
    /// disk reported an unmeasured 0 % and both disk headers read a flat
    /// "0 %" over rows that clearly showed disk work.
    #[test]
    fn pages_showing_disk_active_time_ask_for_the_disk_counters() {
        for tab in [Tab::Processes, Tab::Users] {
            let d = demand_for(tab, false, false, false, false, true, false);
            assert!(
                d.wants(TelemetryDemand::PROCESS_DISK),
                "{tab:?} must request the per-process disk trace"
            );
            assert!(
                d.wants(TelemetryDemand::DISK_RATE),
                "{tab:?} shows a share OF the machine total, so it must \
                 request the disk counters that measure it"
            );
        }
        // Details only when its disk column is actually visible.
        assert!(
            !demand_for(Tab::Details, false, false, false, false, true, false)
                .wants(TelemetryDemand::DISK_RATE)
        );
        assert!(
            demand_for(Tab::Details, false, true, false, false, true, false)
                .wants(TelemetryDemand::DISK_RATE)
        );
        // A page with no disk column still must not wake the counters.
        assert!(
            !demand_for(Tab::Services, false, false, false, false, true, false)
                .wants(TelemetryDemand::DISK_RATE)
        );
    }

    /// Regression: the Process Properties inspector renders live per-process
    /// GPU % and engine label, dedicated and shared GPU memory, and disk active
    /// time with the disk rates behind it — yet its demand unioned only
    /// `PROCESS_NET`. Opened over a page other than Processes or Users, every
    /// one of those rows read "—" for every process: the counters behind them
    /// were never running.
    #[test]
    fn an_open_properties_dialog_demands_the_rows_it_shows() {
        let bits = [
            ("PROCESS_GPU", TelemetryDemand::PROCESS_GPU),
            ("PROCESS_GPU_MEMORY", TelemetryDemand::PROCESS_GPU_MEMORY),
            ("PROCESS_DISK", TelemetryDemand::PROCESS_DISK),
            ("DISK_RATE", TelemetryDemand::DISK_RATE),
        ];
        // Pages whose own demand covers none of these bits: the inspector is
        // the only thing that may ask for them, and only while it is open.
        for tab in [Tab::Services, Tab::Startup] {
            let closed = demand_for(tab, false, false, false, false, true, false);
            let open = demand_for(tab, false, false, false, true, true, false);
            for (name, bit) in bits {
                assert!(!closed.wants(bit), "{tab:?} alone must not demand {name}");
                assert!(
                    open.wants(bit),
                    "{tab:?} with the inspector must demand {name}"
                );
            }
        }
        // Closing to the tray still releases every one of them.
        assert_eq!(
            demand_for(Tab::Processes, true, true, true, true, false, false),
            TelemetryDemand::hidden()
        );
    }

    /// A window in the tray, minimized or fully occluded must not keep a
    /// single machine-wide provider warm, whatever page it was parked on.
    /// The Processes page is the default start page AND the one that wants
    /// both ETW sessions, so "started with Windows, closed to tray" used to
    /// mean the kernel traced every disk request, every network datagram and
    /// every thread start on the box for as long as the user was logged in.
    #[test]
    fn a_hidden_surface_releases_every_machine_wide_provider() {
        for tab in [
            Tab::Processes,
            Tab::Performance,
            Tab::AppHistory,
            Tab::Users,
            Tab::Details,
            Tab::Startup,
            Tab::Services,
        ] {
            // `wifi_details` even TRUE: an opted-in network card must lose
            // the location-gated demand with everything else when the
            // window goes to the tray.
            let hidden = demand_for(tab, true, true, true, true, false, true);
            assert_eq!(
                hidden,
                TelemetryDemand::hidden(),
                "{tab:?} must fall back to the hidden demand when nothing is on screen"
            );
            for (name, bit) in [
                ("PROCESS_NET", TelemetryDemand::PROCESS_NET),
                ("PROCESS_DISK", TelemetryDemand::PROCESS_DISK),
                ("DISK_RATE", TelemetryDemand::DISK_RATE),
                ("DISK_HEALTH", TelemetryDemand::DISK_HEALTH),
                ("PROCESS_GPU", TelemetryDemand::PROCESS_GPU),
                ("GPU_ADAPTER", TelemetryDemand::GPU_ADAPTER),
                ("CPU_SPEED", TelemetryDemand::CPU_SPEED),
                ("WIFI_DETAILS", TelemetryDemand::WIFI_DETAILS),
            ] {
                assert!(
                    !hidden.wants(bit),
                    "hidden {tab:?} must not keep {name} warm"
                );
            }
        }
        // ...and the same page asks for everything again once it is shown.
        assert!(
            demand_for(Tab::Processes, false, false, false, false, true, false)
                .wants(TelemetryDemand::PROCESS_NET)
        );
    }

    /// Regression pin for the Windows location-permission spam. The SSID and
    /// signal rows read `WlanQueryInterface(current_connection)`, which
    /// Windows gates behind precise-location consent: an unconsented call
    /// triggers the one-time system location permission prompt, and every
    /// call surfaces the "location in use" tray activity. The sampler used
    /// to fire it every 5 s regardless of settings and pages. The chain that
    /// must hold: no explicit opt-in -> no `WIFI_DETAILS` demand -> no
    /// location-gated call ever; opted in -> demanded only while the network
    /// card is on screen; and a hidden window (tray) never, ever demands it.
    #[test]
    fn wifi_details_are_opt_in_screen_bound_and_tray_silent() {
        use Tab::*;
        // Not opted in (`wifi_details == false`): no page may reach the
        // location-gated provider, whatever else it shows.
        for tab in [
            Processes,
            Performance,
            AppHistory,
            Users,
            Details,
            Startup,
            Services,
        ] {
            assert!(
                !demand_for(tab, true, true, true, true, true, false)
                    .wants(TelemetryDemand::WIFI_DETAILS),
                "{tab:?} without the opt-in must not demand WIFI_DETAILS"
            );
        }
        // Opted in, rows on screen: the one combination that may — and only
        // on the Performance page that renders those rows.
        assert!(
            demand_for(Performance, false, false, false, false, true, true)
                .wants(TelemetryDemand::WIFI_DETAILS)
        );
        for tab in [Processes, AppHistory, Users, Details, Startup, Services] {
            assert!(
                !demand_for(tab, true, true, true, true, true, true)
                    .wants(TelemetryDemand::WIFI_DETAILS),
                "{tab:?} shows no Wi-Fi rows, so it must not demand them"
            );
        }
        // Opted in but hidden (tray/minimized/occluded): never — the hidden
        // branch returns before any page demand is considered.
        for tab in [
            Processes,
            Performance,
            AppHistory,
            Users,
            Details,
            Startup,
            Services,
        ] {
            assert_eq!(
                demand_for(tab, true, true, true, true, false, true),
                TelemetryDemand::hidden(),
                "{tab:?} hidden must release the location-gated provider"
            );
        }
    }

    /// The hidden tick has to stay slower than every speed the user can pick,
    /// or parking the window in the tray would make the app work HARDER.
    #[test]
    fn the_hidden_interval_is_slower_than_every_user_speed() {
        for speed in [
            tm_core::settings::UpdateSpeed::High,
            tm_core::settings::UpdateSpeed::Normal,
            tm_core::settings::UpdateSpeed::TwoSeconds,
            tm_core::settings::UpdateSpeed::Low,
        ] {
            assert!(
                HIDDEN_INTERVAL > speed.interval(),
                "{speed:?} must tick faster than a hidden window"
            );
        }
    }

    #[test]
    fn taskbar_sampling_slows_while_suppressed_and_respects_pause() {
        use tm_core::settings::UpdateSpeed;
        for speed in [
            UpdateSpeed::High,
            UpdateSpeed::Normal,
            UpdateSpeed::TwoSeconds,
            UpdateSpeed::Low,
        ] {
            // Fullscreen, auto-hide, unknown occupancy, and a packed bar all publish
            // false visibility even though the taskbar setting remains enabled.
            assert_eq!(
                surface_sampling_interval(false, false, speed),
                Some(HIDDEN_INTERVAL)
            );
            assert_eq!(
                surface_sampling_interval(false, true, speed),
                Some(speed.interval())
            );
            assert_eq!(
                surface_sampling_interval(true, false, speed),
                Some(speed.interval())
            );
            assert_eq!(
                surface_sampling_interval(true, true, speed),
                Some(speed.interval())
            );
        }
        for (main, taskbar) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(
                surface_sampling_interval(main, taskbar, UpdateSpeed::Paused),
                None
            );
        }

        // Taskbar toggling while the main window stays visible must neither
        // re-send `set_interval` nor force an off-schedule `request_refresh`.
        assert_eq!(
            surface_visibility_transition(true, false, true, true, UpdateSpeed::Normal),
            Some(SurfaceVisibilityTransition {
                background: None,
                set_interval: None,
                request_refresh: false,
            })
        );
        assert_eq!(
            surface_visibility_transition(true, true, true, false, UpdateSpeed::Normal),
            Some(SurfaceVisibilityTransition {
                background: None,
                set_interval: None,
                request_refresh: false,
            })
        );

        // Taskbar appearing when both surfaces were hidden wakes the sampler
        // from HIDDEN_INTERVAL, leaves background mode, and requests a fresh
        // sample (unless paused).
        assert_eq!(
            surface_visibility_transition(false, false, false, true, UpdateSpeed::Normal),
            Some(SurfaceVisibilityTransition {
                background: Some(false),
                set_interval: Some(UpdateSpeed::Normal.interval()),
                request_refresh: true,
            })
        );
        assert_eq!(
            surface_visibility_transition(false, false, false, true, UpdateSpeed::Paused),
            Some(SurfaceVisibilityTransition {
                background: Some(false),
                set_interval: None,
                request_refresh: false,
            })
        );

        // Hiding the main window while the taskbar monitor stays visible must
        // keep background mode OFF so taskbar metrics keep refreshing under load.
        assert_eq!(
            surface_visibility_transition(true, true, false, true, UpdateSpeed::Normal),
            Some(SurfaceVisibilityTransition {
                background: None,
                set_interval: None,
                request_refresh: false,
            })
        );

        // Hiding the last visible surface (taskbar) enters background mode and
        // stretches the interval to HIDDEN_INTERVAL.
        assert_eq!(
            surface_visibility_transition(false, true, false, false, UpdateSpeed::Normal),
            Some(SurfaceVisibilityTransition {
                background: Some(true),
                set_interval: Some(HIDDEN_INTERVAL),
                request_refresh: false,
            })
        );

        // Restoring main window while taskbar was active keeps the engine out
        // of background mode and refreshes without altering the active interval.
        assert_eq!(
            surface_visibility_transition(false, true, true, true, UpdateSpeed::Normal),
            Some(SurfaceVisibilityTransition {
                background: None,
                set_interval: None,
                request_refresh: true,
            })
        );
    }

    /// Regression ("graphs stop updating"): the history was a `VecDeque`
    /// whose ring buffer wraps after `history_cap` pop/push cycles. The
    /// Performance tab then read only `as_slices().0` — the OLD half of the
    /// ring — so charts froze on stale data for ~cap ticks per ring cycle,
    /// with a single stale-to-fresh blip in between. History is a contiguous
    /// `Vec` now; this pins that the newest point stays visible through
    /// arbitrarily many retention cycles via the real retention code path.
    #[test]
    fn history_retention_keeps_newest_point_visible() {
        let cap = history_cap_for(60, 0.5); // 120 — default window at fastest speed
        let mut history: Vec<HistoryPoint> = Vec::with_capacity(cap + 8);
        let ticks = cap as u64 * 3 + 8; // well past the former ring-wrap point
        for t in 0..ticks {
            push_history_point(
                &mut history,
                cap,
                HistoryPoint {
                    t_ms: t,
                    ..Default::default()
                },
            );
            let win = crate::tabs::performance::visible_slice(&history, 60);
            assert_eq!(
                win.last().map(|p| p.t_ms),
                Some(t),
                "newest point lost at tick {t}"
            );
        }
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab walk the pages in `Tab::ALL` order and wrap;
    /// Ctrl+1..9 jumps directly and clamps past the last page. No keys, no
    /// switch — the shortcut block must stay quiet on an ordinary frame.
    #[test]
    fn page_switch_cycles_wraps_and_clamps() {
        let all = Tab::ALL;
        let last = all[all.len() - 1];

        // Forward and backward cycling with wraparound.
        assert_eq!(page_switch_target(all[0], true, false, None), Some(all[1]));
        assert_eq!(page_switch_target(last, true, false, None), Some(all[0]));
        assert_eq!(
            page_switch_target(all[0], false, true, None),
            Some(last),
            "backward from the first page wraps to the last"
        );
        assert_eq!(page_switch_target(all[2], false, true, None), Some(all[1]));

        // Direct jumps, 1-based, clamped to the page count (7 pages here).
        assert_eq!(
            page_switch_target(all[3], false, false, Some(1)),
            Some(all[0])
        );
        assert_eq!(
            page_switch_target(all[0], false, false, Some(all.len())),
            Some(last)
        );
        assert_eq!(
            page_switch_target(all[0], false, false, Some(9)),
            Some(last),
            "Ctrl+9 on a 7-page app lands on the last page"
        );

        // No page-switch key: nothing happens.
        assert_eq!(page_switch_target(all[0], false, false, None), None);
    }

    #[test]
    fn f6_skips_unavailable_search_and_commands() {
        let ctx = egui::Context::default();
        ctx.memory_mut(|memory| {
            memory.request_focus(crate::search::content_focus_id("performance"))
        });
        assert_eq!(
            next_region(&ctx, Tab::Performance, false),
            egui::Id::unique(("tm-sidebar-tab", "performance"))
        );
        assert_eq!(
            next_region(&ctx, Tab::Performance, true),
            egui::Id::unique(("tm-sidebar-tab", "performance"))
        );
    }

    #[test]
    fn hovering_tooltip_while_pointer_moves_does_not_request_immediate_repaint() {
        let run_moving_hover =
            |only_when_still: bool| -> (std::time::Duration, Vec<egui::RepaintCause>) {
                let ctx = egui::Context::default();
                crate::theme::install_visuals(&ctx);
                for theme in [egui::Theme::Dark, egui::Theme::Light] {
                    ctx.style_mut_of(theme, |style| {
                        style.interaction.show_tooltips_only_when_still = only_when_still;
                    });
                }
                let mut last_delay = std::time::Duration::MAX;
                for step in 0..9 {
                    let is_settle = step >= 7;
                    let events = if is_settle {
                        Vec::new()
                    } else {
                        vec![egui::Event::PointerMoved(egui::pos2(
                            20.0 + step as f32 * 2.0,
                            20.0,
                        ))]
                    };
                    let time = match step {
                        7 => 0.256,
                        8 => 0.272,
                        _ => step as f64 * 0.04,
                    };
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            // Step past the button's 0.08 s hover animation, then
                            // run two post-move settle passes so `outstanding`
                            // drains after `wants_repaint_after`.
                            time: Some(time),
                            events,
                            ..Default::default()
                        },
                        |ui| {
                            let _ = ui
                                .add(egui::Button::new("Process"))
                                .on_hover_text("Tooltip text");
                        },
                    );
                    out.textures_delta.clear();
                    last_delay = out
                        .viewport_output
                        .get(&egui::ViewportId::ROOT)
                        .map_or(std::time::Duration::MAX, |vo| vo.repaint_delay);
                }
                (last_delay, ctx.repaint_causes())
            };

        // Regression check: with `show_tooltips_only_when_still = true`, tooltip.rs
        // requests an immediate (zero-delay) repaint on every pass while moving.
        let (old_delay, old_causes) = run_moving_hover(true);
        assert_eq!(old_delay, std::time::Duration::ZERO);
        assert!(
            old_causes.iter().any(|c| c.file.ends_with("tooltip.rs")),
            "expected tooltip.rs immediate repaint when show_tooltips_only_when_still=true, got {old_causes:?}"
        );

        // With `theme::install_visuals` (`show_tooltips_only_when_still = false`),
        // tooltip.rs schedules a delayed repaint after tooltip_delay instead of
        // spinning at zero delay.
        let ctx = egui::Context::default();
        crate::theme::install_visuals(&ctx);
        assert!(
            !ctx.style_of(egui::Theme::Dark)
                .interaction
                .show_tooltips_only_when_still
        );
        assert!(
            !ctx.style_of(egui::Theme::Light)
                .interaction
                .show_tooltips_only_when_still
        );
        let (new_delay, new_causes) = run_moving_hover(false);
        assert!(
            new_delay > std::time::Duration::from_millis(100),
            "moving over a tooltipped widget must schedule a delayed repaint, not spin (delay={new_delay:?}, causes={new_causes:?})"
        );
    }

    #[test]
    fn mock_mode_selects_inert_actions_backend() {
        let actions = super::create_app_actions(true);
        assert_eq!(actions.backend_name(), "mock");
        assert!(!actions.capabilities().end_process);
        assert!(!actions.capabilities().services_control);
        assert!(!actions.capabilities().set_priority);
        assert!(!actions.is_elevated());
        assert!(matches!(
            actions.kill_process(1000, None, false),
            Err(tm_core::TmError::Unsupported(_))
        ));
    }

    /// The window becomes visible only once the first frame has been painted,
    /// so nothing deferred may run before that: on the first pass `ui` has not
    /// run yet, and the pass after it is the one that is already on screen.
    #[test]
    fn deferred_startup_work_waits_for_the_first_painted_frame() {
        let pending = 2;
        // First pass: nothing painted yet, surface assumed visible.
        assert_eq!(startup_step(pending, false, true), StartupStep::Wait);
        // The pass after the painted frame releases the work.
        assert_eq!(startup_step(pending, true, true), StartupStep::RunNext);
        // An empty queue is finished whatever the surface says.
        assert_eq!(startup_step(0, false, true), StartupStep::Done);
        assert_eq!(startup_step(0, true, false), StartupStep::Done);
    }

    /// A `--minimized-to-tray` launch never runs `ui`, so a gate that only
    /// accepted a painted frame would never load the store or start sampling:
    /// the engine, the app-history store and the log file would all stay dark
    /// for the whole session.
    #[test]
    fn a_hidden_surface_runs_the_deferred_work_without_a_frame() {
        assert_eq!(startup_step(2, false, false), StartupStep::RunNext);
    }

    /// The order is not cosmetic: the store is what the sampling thread's
    /// measurements are folded into, so loading it after `StartSampling` could
    /// drop the first sample's impact numbers.
    #[test]
    fn the_impact_store_loads_before_sampling_starts() {
        let path = std::path::PathBuf::from("startup-impact.json");
        let load = StartupTask::LoadStartupImpact(Some(path.clone()));
        assert_eq!(
            startup_tasks(Some(path)),
            vec![load, StartupTask::StartSampling]
        );
        // A mock session keeps the store in memory and touches no file.
        let mock = StartupTask::LoadStartupImpact(None);
        assert_eq!(startup_tasks(None), vec![mock, StartupTask::StartSampling]);
    }

    #[test]
    fn resolved_window_size_falls_back_to_screen_rect_when_inner_rect_absent() {
        let inner = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(1280.0, 800.0));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1440.0, 900.0));
        assert_eq!(
            super::resolved_window_size(true, false, false, Some(inner), Some(screen)),
            Some([1280.0, 800.0])
        );
        // Wayland: inner_rect is None because window position is unsupported.
        assert_eq!(
            super::resolved_window_size(true, false, false, None, Some(screen)),
            Some([1440.0, 900.0])
        );
        // Maximized, minimized, or disabled remember_window never overwrite saved size.
        assert_eq!(
            super::resolved_window_size(true, true, false, None, Some(screen)),
            None
        );
        assert_eq!(
            super::resolved_window_size(true, false, true, None, Some(screen)),
            None
        );
        assert_eq!(
            super::resolved_window_size(false, false, false, None, Some(screen)),
            None
        );
    }

    #[test]
    fn file_io_tracking_worker_syncs_mode_changes_and_releases_lease_only_when_while_running() {
        use tm_core::settings::FileIoTrackingMode;

        struct RecordingActions {
            synced: Mutex<Vec<FileIoTrackingMode>>,
            releases: std::sync::atomic::AtomicUsize,
            notify: std::sync::Condvar,
        }

        impl PlatformActions for RecordingActions {
            fn sync_file_io_tracking(&self, mode: FileIoTrackingMode) {
                tm_core::sync::lock(&self.synced).push(mode);
                self.notify.notify_all();
            }
            fn release_file_io_tracking_lease(&self) {
                self.releases
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            fn backend_name(&self) -> &'static str {
                "recording"
            }
        }

        let wait_synced_len = |rec: &RecordingActions, expected: usize| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let mut guard = tm_core::sync::lock(&rec.synced);
            while guard.len() < expected {
                let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                    panic!(
                        "timed out waiting for {expected} sync calls, got {:?}",
                        *guard
                    );
                };
                let (next, _) = rec
                    .notify
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next;
            }
        };

        // Shutdown in WhileRunning must release the lease immediately.
        let rec = Arc::new(RecordingActions {
            synced: Mutex::new(Vec::new()),
            releases: std::sync::atomic::AtomicUsize::new(0),
            notify: std::sync::Condvar::new(),
        });
        let mut worker =
            super::FileIoTrackingWorker::spawn(rec.clone(), FileIoTrackingMode::WhileRunning)
                .expect("spawn worker");
        wait_synced_len(&rec, 1);
        worker.set_mode(FileIoTrackingMode::Always);
        wait_synced_len(&rec, 2);
        worker.set_mode(FileIoTrackingMode::WhileRunning);
        wait_synced_len(&rec, 3);
        worker.shutdown();
        assert_eq!(
            *tm_core::sync::lock(&rec.synced),
            vec![
                FileIoTrackingMode::WhileRunning,
                FileIoTrackingMode::Always,
                FileIoTrackingMode::WhileRunning,
            ]
        );
        assert_eq!(
            rec.releases.load(std::sync::atomic::Ordering::Acquire),
            1,
            "clean exit in WhileRunning must release the session lease"
        );

        // Shutdown in Always must NOT release the lease.
        let rec_always = Arc::new(RecordingActions {
            synced: Mutex::new(Vec::new()),
            releases: std::sync::atomic::AtomicUsize::new(0),
            notify: std::sync::Condvar::new(),
        });
        let mut worker_always =
            super::FileIoTrackingWorker::spawn(rec_always.clone(), FileIoTrackingMode::Always)
                .expect("spawn worker");
        wait_synced_len(&rec_always, 1);
        worker_always.shutdown();
        assert_eq!(
            rec_always
                .releases
                .load(std::sync::atomic::Ordering::Acquire),
            0,
            "clean exit in Always must not release or stop boot-time tracking"
        );
    }
}
