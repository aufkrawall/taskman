//! Process Properties → Modules: the on-demand module list of one process.
//!
//! Enumeration and unloading never run on the UI thread. The list refreshes
//! itself while the Modules or Threads page is shown, at the app's update
//! speed (frozen while paused; F5 refreshes on demand). Unload is an
//! intentionally advanced action with a second confirmation; the platform
//! layer revalidates both process identity and the exact module base/path.
//!
//! Each module also shows activity for the threads that START in it (see
//! `tabs::threads`). A module's code mostly runs on other modules' threads,
//! so this is deliberately labelled origin-thread activity; a module that
//! starts no thread is reported as having no origin threads, not as idle.
//! This is normal for injected hook/overlay DLLs, which execute on existing
//! game or render threads.

use eframe::egui;
use std::cmp::Ordering;
#[cfg(target_os = "windows")]
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tm_core::format;
use tm_core::i18n::{self, K};
use tm_core::model::{InfluenceReason, ModuleProvenance};
use tm_platform::actions::{
    MODULE_UNLOAD_SINGLE_RELEASE_MARKER, PlatformActions, ProcessModule, ProcessModuleCodeWindow,
};
#[cfg(target_os = "windows")]
use tm_platform::win::authenticode::SignatureStatus;

use crate::app::{InFlight, ProcessIdentity, TaskManApp};
use crate::search;
use crate::tabs::inspector::{self, Pace};
use crate::tabs::threads::{Activity, ThreadEvidence, ThreadRow};
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, TmColumn};

const MAX_FORCE_UNLOAD_RELEASES: u32 = 64;
/// Fastest refresh; slower update speeds slow it down, Paused stops it.
const REFRESH_FLOOR: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
enum LoadState {
    Loading,
    Ready(Vec<ProcessModule>),
    Error(String),
}

#[derive(Debug, Clone)]
enum CodeSamplesState {
    Loading,
    Ready(ProcessModuleCodeWindow),
    Unavailable(Option<String>),
    /// The platform has no sampled-code surface at all (see
    /// `Capabilities::code_samples`), so this is a platform fact rather than
    /// a privilege or service the user could fix.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CodeSampleCell {
    samples: u64,
    approximate: bool,
    share_pct: Option<f32>,
}

impl CodeSamplesState {
    fn sample_stream_ready(&self) -> bool {
        matches!(
            self,
            Self::Ready(window)
                if window.events_seen > 0
                    && window.events_decoded > 0
                    && window.tracked_threads > 0
        )
    }

    fn cell(&self, module_base: u64) -> Option<CodeSampleCell> {
        let Self::Ready(window) = self else {
            return None;
        };
        if !self.sample_stream_ready() {
            return None;
        }
        let samples = window
            .modules
            .iter()
            .find(|entry| entry.base_address == module_base)
            .map_or(0, |entry| entry.samples);
        let approximate = window.events_lost != Some(0);
        // With unknown sampling completeness, zero is not evidence of a
        // measured idle window; a positive count remains a valid lower bound.
        if approximate && samples == 0 {
            return None;
        }
        let share_pct = if window.target_samples == 0 {
            Some(0.0)
        } else {
            Some((samples as f64 * 100.0 / window.target_samples as f64) as f32)
        };
        Some(CodeSampleCell {
            samples,
            approximate,
            share_pct,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Name,
    Base,
    Size,
    Threads,
    Activity,
    Samples,
    SampleShare,
    Path,
    Origin,
}

impl SortColumn {
    /// Display order of the columns.
    const ALL: [Self; 9] = [
        Self::Name,
        Self::Base,
        Self::Size,
        Self::Threads,
        Self::Activity,
        Self::Samples,
        Self::SampleShare,
        Self::Path,
        Self::Origin,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Base => "base",
            Self::Size => "size",
            Self::Threads => "threads",
            Self::Activity => "activity",
            Self::Samples => "code_samples",
            Self::SampleShare => "sample_share",
            Self::Path => "path",
            Self::Origin => "origin",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|column| column.id() == id)
    }
}

/// What the thread list proves about one module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModuleActivity {
    Unknown(UnknownReason),
    /// No thread starts here, and every start address is known.
    NoThreads,
    /// Its threads have not been watched long enough.
    Observing,
    /// At least one thread that started here is using a processor now.
    Running,
    /// At least one thread that started here ran recently.
    Recent,
    /// Every thread that started here is idle.
    Idle {
        idle: Duration,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnknownReason {
    Loading,
    Unavailable,
    StartsUnavailable,
    ActivityUnavailable,
}

impl ModuleActivity {
    fn rank(self) -> u8 {
        match self {
            Self::Running => 0,
            Self::Recent => 1,
            Self::Observing => 2,
            Self::Idle { .. } => 3,
            Self::NoThreads => 4,
            Self::Unknown(_) => 5,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Unknown(UnknownReason::Loading) => i18n::tr(K::ModuleThreadsLoading).to_string(),
            Self::Unknown(UnknownReason::Unavailable) => {
                i18n::tr(K::ModuleThreadsUnavailable).to_string()
            }
            Self::Unknown(UnknownReason::StartsUnavailable) => {
                i18n::tr(K::ModuleActivityUnknown).to_string()
            }
            Self::Unknown(UnknownReason::ActivityUnavailable) => {
                crate::tabs::threads::activity_label(Activity::Unknown)
            }
            Self::NoThreads => i18n::tr(K::ModuleNoOwnThreads).to_string(),
            Self::Observing => i18n::tr(K::ActivityObserving).to_string(),
            Self::Running => crate::tabs::threads::activity_label(Activity::Running),
            Self::Recent => crate::tabs::threads::activity_label(Activity::Recent),
            Self::Idle { idle } => crate::tabs::threads::activity_label(Activity::Idle { idle }),
        }
    }

    fn tip(self) -> String {
        match self {
            Self::Unknown(UnknownReason::Loading) => {
                i18n::tr(K::ModuleThreadsLoadingTip).to_string()
            }
            Self::Unknown(UnknownReason::Unavailable) => {
                i18n::tr(K::ModuleThreadsUnavailableTip).to_string()
            }
            Self::Unknown(UnknownReason::StartsUnavailable) => {
                i18n::tr(K::ModuleUnknownStartsTip).to_string()
            }
            Self::Unknown(UnknownReason::ActivityUnavailable) => {
                i18n::tr(K::ThreadActivityUnknownTip).to_string()
            }
            Self::NoThreads => i18n::tr(K::ModuleNoThreadsTip).to_string(),
            Self::Observing => i18n::tr(K::ModuleObservingTip).to_string(),
            Self::Idle { .. } => i18n::tr(K::ModuleIdleTip).to_string(),
            Self::Running | Self::Recent => i18n::tr(K::ModuleActivityTip).to_string(),
        }
    }
}

/// Threads started in `module` (a lower bound when some start address is
/// unknown, flagged by the bool) and what they prove about it.
fn module_activity(
    module: &ProcessModule,
    evidence: ThreadEvidence<'_>,
) -> (Option<(usize, bool)>, ModuleActivity) {
    let threads = match evidence {
        ThreadEvidence::Loading => {
            return (None, ModuleActivity::Unknown(UnknownReason::Loading));
        }
        ThreadEvidence::Unavailable { .. } => {
            return (None, ModuleActivity::Unknown(UnknownReason::Unavailable));
        }
        ThreadEvidence::Ready { rows, .. } => rows,
    };
    let unknown_starts = threads.iter().any(|row| row.thread.start_address.is_none());
    let started: Vec<&ThreadRow> = threads
        .iter()
        .filter(|row| {
            row.thread.start_address.is_some_and(|address| {
                address >= module.base_address && address - module.base_address < module.size_bytes
            })
        })
        .collect();
    if started.is_empty() {
        return if unknown_starts {
            (
                Some((0, true)),
                ModuleActivity::Unknown(UnknownReason::StartsUnavailable),
            )
        } else {
            (Some((0, false)), ModuleActivity::NoThreads)
        };
    }
    let count = Some((started.len(), unknown_starts));
    let activity = if started.iter().any(|row| row.activity == Activity::Running) {
        ModuleActivity::Running
    } else if started.iter().any(|row| row.activity == Activity::Recent) {
        ModuleActivity::Recent
    } else if started
        .iter()
        .any(|row| matches!(row.activity, Activity::Observing { .. }))
    {
        ModuleActivity::Observing
    } else {
        // A thread whose start is unknown might belong here and be running.
        if unknown_starts {
            ModuleActivity::Unknown(UnknownReason::StartsUnavailable)
        } else if started.iter().any(|row| row.activity == Activity::Unknown) {
            ModuleActivity::Unknown(UnknownReason::ActivityUnavailable)
        } else {
            let idle = started
                .iter()
                .filter_map(|row| match row.activity {
                    Activity::Idle { idle } => Some(idle),
                    _ => None,
                })
                .min()
                .unwrap_or(Duration::ZERO);
            ModuleActivity::Idle { idle }
        }
    };
    (count, activity)
}

pub struct State {
    identity: ProcessIdentity,
    process_name: String,
    filter: String,
    sort: SortColumn,
    ascending: bool,
    selected_base: Option<u64>,
    scroll_to_base: Option<u64>,
    load: Arc<Mutex<LoadState>>,
    code_samples: Arc<Mutex<CodeSamplesState>>,
    /// Why the newest background refresh failed while an older list is still
    /// shown. The list stays: a transient enumeration failure must not blank
    /// a page the user is reading.
    stale: Arc<Mutex<Option<String>>>,
    /// Bumped by every successful enumeration; the table anchors its scroll
    /// position when it changes.
    generation: Arc<AtomicU64>,
    sampled_at: Arc<Mutex<Option<Instant>>>,
    code_sampled_at: Arc<Mutex<Option<Instant>>>,
    drawn_generation: u64,
    fetch: InFlight,
    pace: Pace,
    unload: InFlight,
    pending_unload: Option<ProcessModule>,
    /// Confirmed while a refresh was running; starts when it finishes.
    queued_unload: Option<ProcessModule>,
    /// The target process's executable path, for module provenance
    /// classification. Empty when the snapshot has no path for the process.
    #[cfg(target_os = "windows")]
    proc_exe_path: String,
    /// AppInit_DLLs registry entries, cached once per dialog.
    #[cfg(target_os = "windows")]
    appinit_dlls: Vec<String>,
    /// Authenticode signature per module path (lowercased), verified by the
    /// background refresh thread when the module list completes. The UI
    /// thread only reads this cache — WinVerifyTrust and the per-call file
    /// stat must never run on it (see [`cache_module_signatures`]).
    #[cfg(target_os = "windows")]
    signatures: Arc<Mutex<HashMap<String, SignatureStatus>>>,
    /// Whether externally-injected modules are pinned to the top of the list.
    pin_external: bool,
}

impl State {
    /// The page of `identity`. Nothing is enumerated until a page that needs
    /// the list is first shown ([`ensure_loaded`]).
    pub fn for_process(app: &TaskManApp, identity: ProcessIdentity, process_name: String) -> Self {
        let saved_sort = app.shared.settings.table_sort.get("modules");
        let sort = saved_sort
            .and_then(|saved| SortColumn::from_id(&saved.column))
            .unwrap_or(SortColumn::Name);
        let ascending = saved_sort.is_none_or(|saved| saved.ascending);
        #[cfg(target_os = "windows")]
        let proc_exe_path = app
            .latest_snapshot()
            .and_then(|snapshot| {
                crate::tabs::details::process_properties_target(snapshot.as_ref(), &identity)
                    .and_then(|process| process.exe_path.clone())
            })
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        #[cfg(target_os = "windows")]
        let appinit_dlls = tm_platform::win::process_influences::read_appinit_dlls();
        Self::new(
            identity,
            process_name,
            sort,
            ascending,
            #[cfg(target_os = "windows")]
            proc_exe_path,
            #[cfg(target_os = "windows")]
            appinit_dlls,
        )
    }

    fn new(
        identity: ProcessIdentity,
        process_name: String,
        sort: SortColumn,
        ascending: bool,
        #[cfg(target_os = "windows")] proc_exe_path: String,
        #[cfg(target_os = "windows")] appinit_dlls: Vec<String>,
    ) -> Self {
        Self {
            identity,
            process_name,
            filter: String::new(),
            sort,
            ascending,
            selected_base: None,
            scroll_to_base: None,
            load: Arc::new(Mutex::new(LoadState::Loading)),
            code_samples: Arc::new(Mutex::new(CodeSamplesState::Loading)),
            stale: Arc::new(Mutex::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
            sampled_at: Arc::new(Mutex::new(None)),
            code_sampled_at: Arc::new(Mutex::new(None)),
            drawn_generation: 0,
            fetch: InFlight::default(),
            pace: Pace::default(),
            unload: InFlight::default(),
            pending_unload: None,
            queued_unload: None,
            #[cfg(target_os = "windows")]
            proc_exe_path,
            #[cfg(target_os = "windows")]
            appinit_dlls,
            #[cfg(target_os = "windows")]
            signatures: Arc::new(Mutex::new(HashMap::new())),
            pin_external: true,
        }
    }

    /// F5: enumerate again now, whatever the update speed.
    pub fn request_refresh(&mut self) {
        self.pace.request();
    }

    /// An unload is running or waiting for a refresh to finish.
    fn unloading(&self) -> bool {
        self.unload.busy() || self.queued_unload.is_some()
    }

    /// Select the module at `base` and bring it into view, for a page that
    /// links here.
    #[cfg(target_os = "windows")]
    pub fn reveal(&mut self, base: u64) {
        self.filter.clear();
        self.selected_base = Some(base);
        self.scroll_to_base = Some(base);
    }

    /// The loaded module list, for the Threads page's start addresses.
    pub fn modules(&self) -> Option<Vec<ProcessModule>> {
        match &*tm_core::sync::lock(&self.load) {
            LoadState::Ready(modules) => Some(modules.clone()),
            _ => None,
        }
    }

    /// The unload confirmation is up and owns the keyboard.
    pub fn confirming(&self) -> bool {
        self.pending_unload.is_some()
    }

    /// Start of the newest successful module enumeration.
    pub fn sampled_at(&self) -> Option<Instant> {
        *tm_core::sync::lock(&self.sampled_at)
    }

    fn code_samples(&self) -> CodeSamplesState {
        tm_core::sync::lock(&self.code_samples).clone()
    }

    /// A platform without a sampled-code surface records that once, so the
    /// page explains itself instead of resting on `Loading` or on a privilege
    /// failure no setting can fix.
    fn note_code_sample_support(&self, supported: bool) {
        if supported {
            return;
        }
        let mut samples = tm_core::sync::lock(&self.code_samples);
        if !matches!(*samples, CodeSamplesState::Unsupported) {
            *samples = CodeSamplesState::Unsupported;
        }
    }

    fn code_sampled_at(&self) -> Option<Instant> {
        *tm_core::sync::lock(&self.code_sampled_at)
    }
}

/// Keep the list current while a page that reads it is on screen.
pub fn tick(app: &TaskManApp, state: &mut State, profile_visible: bool, ctx: &egui::Context) {
    let capabilities = app.actions.capabilities();
    if !capabilities.process_modules {
        return;
    }
    // Sampling is a Windows ETW / Linux perf surface; both are declared by the
    // backend's capability. Asking a backend that has none would only turn the
    // platform into an error the user cannot act on.
    state.note_code_sample_support(capabilities.code_samples);
    let sample_code = profile_visible && capabilities.code_samples;
    if !state.fetch.busy()
        && let Some(module) = state.queued_unload.take()
    {
        begin_unload(app, state, module, ctx);
    }
    let every = inspector::page_interval(app.shared.settings.update_speed, REFRESH_FLOOR);
    // An unload refreshes the list itself between its releases.
    if !state.unloading() && state.pace.due(Instant::now(), every) {
        begin_fetch(state, app.actions.clone(), sample_code, ctx);
    }
    if let Some(every) = every {
        ctx.request_repaint_after(every);
    }
}

/// Fold one enumeration into the page. A failure replaces only a list that
/// is not there yet; over a shown list it is returned as the stale notice.
fn merge_fetch(load: &mut LoadState, result: Result<Vec<ProcessModule>, String>) -> Option<String> {
    match result {
        Ok(mut modules) => {
            modules.sort_by(|a, b| compare_modules(a, b, SortColumn::Name));
            *load = LoadState::Ready(modules);
            None
        }
        Err(error) if matches!(load, LoadState::Ready(_)) => Some(error),
        Err(error) => {
            *load = LoadState::Error(error);
            None
        }
    }
}

/// Verify every module's Authenticode signature and record the statuses in
/// the page's cache, keyed by lowercased path. Runs on the background
/// refresh thread BEFORE the list is published: `visible_modules` used to
/// call `verify_file_signature` for 150-300 DLLs on every frame — each call
/// stats the file even on a process-wide cache hit — and froze the GUI.
/// The fresh map is built WITHOUT holding the cache lock — verification
/// stats every file and would block the UI thread, which reads the cache on
/// each frame — then swapped in under the lock in one step. Replacing the
/// whole map also prunes entries for modules that left the list, so the
/// cache stays bounded.
#[cfg(target_os = "windows")]
fn cache_module_signatures(
    modules: &[ProcessModule],
    signatures: &Arc<Mutex<HashMap<String, SignatureStatus>>>,
) {
    let mut next = HashMap::new();
    for module in modules {
        let key = module.path.to_ascii_lowercase();
        next.entry(key)
            .or_insert_with(|| tm_platform::win::authenticode::verify_file_signature(&module.path));
    }
    *tm_core::sync::lock(signatures) = next;
}

fn begin_fetch(
    state: &mut State,
    actions: Arc<dyn PlatformActions>,
    sample_code: bool,
    ctx: &egui::Context,
) {
    // The load Arc is shared by both workers. Never let a refresh race an
    // unload's mandatory post-action refresh and overwrite newer state.
    if state.unloading() || !state.fetch.begin() {
        return;
    }
    state.pace.mark_started(Instant::now());
    let load = state.load.clone();
    let code_samples = state.code_samples.clone();
    let stale = state.stale.clone();
    let generation = state.generation.clone();
    let sampled_at = state.sampled_at.clone();
    let code_sampled_at = state.code_sampled_at.clone();
    let identity = state.identity.clone();
    let in_flight = state.fetch.clone();
    let wake = ctx.clone();
    #[cfg(target_os = "windows")]
    let signatures = state.signatures.clone();
    let spawned = std::thread::Builder::new()
        .name("tm-modules".into())
        .spawn(move || {
            let sampled = Instant::now();
            let result = actions
                .list_process_modules(identity.pid, identity.start_epoch_s)
                .map_err(|error| error.to_string());
            let ok = result.is_ok();
            // Verify the signatures here, on the background thread, before
            // the list is published: the UI thread only reads the cache.
            #[cfg(target_os = "windows")]
            if let Ok(modules) = &result {
                cache_module_signatures(modules, &signatures);
            }
            // The sample request performs its own identity-bound module read.
            // Do not issue a second broker query while the inventory is still
            // pending or unavailable (notably the first csrss rundown).
            let code_result = (sample_code && ok).then(|| {
                actions
                    .process_module_code_samples(identity.pid, identity.start_epoch_s)
                    .map_err(|error| error.to_string())
            });
            let notice = merge_fetch(&mut tm_core::sync::lock(&load), result);
            *tm_core::sync::lock(&stale) = notice;
            if ok {
                *tm_core::sync::lock(&sampled_at) = Some(sampled);
                generation.fetch_add(1, AtomicOrdering::Relaxed);
            }
            if let Some(code_result) = code_result {
                match code_result {
                    Ok(Some(window)) => {
                        *tm_core::sync::lock(&code_samples) = CodeSamplesState::Ready(window);
                        *tm_core::sync::lock(&code_sampled_at) = Some(Instant::now());
                    }
                    Ok(None) => {
                        *tm_core::sync::lock(&code_samples) = CodeSamplesState::Unavailable(None);
                        *tm_core::sync::lock(&code_sampled_at) = None;
                    }
                    Err(error) => {
                        *tm_core::sync::lock(&code_samples) =
                            CodeSamplesState::Unavailable(Some(error));
                        *tm_core::sync::lock(&code_sampled_at) = None;
                    }
                }
            }
            in_flight.end();
            wake.request_repaint();
        });
    if let Err(error) = spawned {
        state.fetch.end();
        let notice = merge_fetch(
            &mut tm_core::sync::lock(&state.load),
            Err(error.to_string()),
        );
        *tm_core::sync::lock(&state.stale) = notice;
        if sample_code {
            *tm_core::sync::lock(&state.code_samples) =
                CodeSamplesState::Unavailable(Some(error.to_string()));
            *tm_core::sync::lock(&state.code_sampled_at) = None;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum UnloadGate {
    Start,
    /// A background refresh is running; start right after it.
    Queue,
    Busy,
}

/// Inventory and mutation are serialized. A routine background refresh is
/// never a reason to refuse a confirmed unload — it only delays it.
fn unload_gate(fetch_busy: bool, unloading: bool) -> UnloadGate {
    if unloading {
        UnloadGate::Busy
    } else if fetch_busy {
        UnloadGate::Queue
    } else {
        UnloadGate::Start
    }
}

fn force_still_mapped_message(releases: u32, module_name: &str) -> String {
    match i18n::lang() {
        i18n::Lang::De => format!(
            "Force-Unload nach {releases} Entladeanforderungen gestoppt: {module_name} bleibt geladen. Das Modul ist möglicherweise angeheftet oder wird weiterhin referenziert."
        ),
        i18n::Lang::En => format!(
            "Force unload stopped after {releases} release requests: {module_name} remains loaded. The module may be pinned or still referenced."
        ),
    }
}

fn force_refresh_failed_message(releases: u32, error: &str) -> String {
    match i18n::lang() {
        i18n::Lang::De => format!(
            "Force-Unload nach {releases} Entladeanforderungen gestoppt, weil die Modulliste nicht zuverlässig aktualisiert werden konnte: {error}"
        ),
        i18n::Lang::En => format!(
            "Force unload stopped after {releases} release requests because the module list could not be refreshed reliably: {error}"
        ),
    }
}

fn begin_unload(app: &TaskManApp, state: &mut State, module: ProcessModule, ctx: &egui::Context) {
    if !app.identity_is_live(&state.identity) {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    // Serialize module inventory and mutation. Besides avoiding stale UI, this
    // prevents a refresh from racing the action-time base/path revalidation.
    match unload_gate(state.fetch.busy(), state.unloading()) {
        UnloadGate::Busy => {
            app.shared.toast_alert(i18n::tr(K::ModuleBusy));
            return;
        }
        UnloadGate::Queue => {
            state.queued_unload = Some(module);
            return;
        }
        UnloadGate::Start => {}
    }
    if !state.unload.begin() {
        app.shared.toast_alert(i18n::tr(K::ModuleBusy));
        return;
    }
    let actions = app.actions.clone();
    let identity = state.identity.clone();
    let load = state.load.clone();
    let in_flight = state.unload.clone();
    let toasts = app.shared.toasts.clone();
    let wake = ctx.clone();
    let module_name = module.name.clone();
    #[cfg(target_os = "windows")]
    let signatures = state.signatures.clone();
    let spawned = std::thread::Builder::new()
        .name("tm-module-unload".into())
        .spawn(move || {
            // Each platform/broker request is deliberately one FreeLibrary
            // call. The GUI makes the confirmed action forceful by issuing
            // another request only after the exact selected base/path has
            // been re-enumerated and proven to still be mapped. This keeps
            // the mixed-version safety marker and avoids the old blind loop.
            let request_path = format!("{}{}", module.path, MODULE_UNLOAD_SINGLE_RELEASE_MARKER);
            let mut releases = 0u32;
            let mut observed_still_mapped = None;
            let mut action_error: Option<String> = None;
            let mut refresh_error: Option<String> = None;

            for _ in 0..MAX_FORCE_UNLOAD_RELEASES {
                let outcome = match actions.unload_process_module(
                    identity.pid,
                    identity.start_epoch_s,
                    module.base_address,
                    &request_path,
                ) {
                    Ok(outcome) => {
                        releases += 1;
                        outcome
                    }
                    Err(error) => {
                        action_error = Some(error.to_string());
                        // Even a timeout can complete remotely after the wait
                        // expires, so always refresh once before reporting it.
                        match actions.list_process_modules(identity.pid, identity.start_epoch_s) {
                            Ok(modules) => {
                                let still_mapped = modules.iter().any(|candidate| {
                                    candidate.base_address == module.base_address
                                        && candidate.path.eq_ignore_ascii_case(&module.path)
                                });
                                #[cfg(target_os = "windows")]
                                cache_module_signatures(&modules, &signatures);
                                *tm_core::sync::lock(&load) = LoadState::Ready(modules);
                                observed_still_mapped = Some(still_mapped);
                            }
                            Err(error) => {
                                let detail = error.to_string();
                                *tm_core::sync::lock(&load) = LoadState::Error(detail.clone());
                                refresh_error = Some(detail);
                            }
                        }
                        break;
                    }
                };

                // Re-enumerate between EVERY release. This is the guard that
                // makes force mode materially safer than repeatedly calling
                // FreeLibrary against a stale HMODULE: the next request only
                // happens if the same sampled process still has the same
                // module at the same base/path.
                match actions.list_process_modules(identity.pid, identity.start_epoch_s) {
                    Ok(modules) => {
                        let still_mapped = modules.iter().any(|candidate| {
                            candidate.base_address == module.base_address
                                && candidate.path.eq_ignore_ascii_case(&module.path)
                        });
                        #[cfg(target_os = "windows")]
                        cache_module_signatures(&modules, &signatures);
                        *tm_core::sync::lock(&load) = LoadState::Ready(modules);
                        observed_still_mapped = Some(still_mapped);
                        if !still_mapped {
                            break;
                        }
                    }
                    Err(error) => {
                        let detail = error.to_string();
                        *tm_core::sync::lock(&load) = LoadState::Error(detail.clone());
                        refresh_error = Some(detail);
                        // The platform may already have verified the result of
                        // this one request. Preserve that observation for the
                        // toast, but never issue another release without a
                        // fresh inventory from the GUI side.
                        observed_still_mapped = outcome.still_mapped;
                        break;
                    }
                }
            }

            if observed_still_mapped == Some(false) {
                crate::app::toast_from(&toasts, i18n::trf(K::ModuleUnloadedMsg, &[&module_name]));
            } else {
                let message = if let Some(error) = action_error.as_deref() {
                    i18n::trf(K::ErrMsg, &[error])
                } else if let Some(error) = refresh_error.as_deref() {
                    force_refresh_failed_message(releases, error)
                } else if observed_still_mapped == Some(true) {
                    force_still_mapped_message(releases, &module_name)
                } else {
                    i18n::tr(K::ActionFailed).to_string()
                };
                crate::app::toast_alert_from(&toasts, message);
            }
            in_flight.end();
            wake.request_repaint();
        });
    if spawned.is_err() {
        state.unload.end();
        app.shared.toast_alert(i18n::tr(K::ActionFailed));
    }
}

fn compare_modules(a: &ProcessModule, b: &ProcessModule, sort: SortColumn) -> Ordering {
    let primary = match sort {
        SortColumn::Name => tablekit::cmp_ignore_case(&a.name, &b.name),
        SortColumn::Base => a.base_address.cmp(&b.base_address),
        SortColumn::Size => a.size_bytes.cmp(&b.size_bytes),
        SortColumn::Path => tablekit::cmp_ignore_case(&a.path, &b.path),
        // Evidence-derived columns are ordered by `compare_rows`.
        SortColumn::Threads
        | SortColumn::Activity
        | SortColumn::Samples
        | SortColumn::SampleShare
        | SortColumn::Origin => Ordering::Equal,
    };
    primary.then_with(|| a.base_address.cmp(&b.base_address))
}

struct Row {
    module: ProcessModule,
    threads: Option<(usize, bool)>,
    activity: ModuleActivity,
    code_samples: Option<CodeSampleCell>,
    /// Provenance classification; `None` on platforms without the classifier.
    provenance: Option<ModuleProvenance>,
}

/// Compute the provenance of one module. Windows only: the classifier needs
/// Authenticode signatures and the AppInit_DLLs registry value. The signature
/// is read from the cache the background refresh thread fills when the module
/// list completes ([`cache_module_signatures`]); a module still waiting for
/// its verification renders as unavailable, never with a fabricated status.
#[cfg(target_os = "windows")]
fn module_provenance(
    state: &State,
    module: &ProcessModule,
    origin_thread_count: usize,
) -> Option<ModuleProvenance> {
    // Without the program's folder every DLL of its own would look foreign.
    if state.proc_exe_path.is_empty() {
        return None;
    }
    let signature = tm_core::sync::lock(&state.signatures)
        .get(&module.path.to_ascii_lowercase())
        .copied()?;
    let proc_path = std::path::Path::new(&state.proc_exe_path);
    let module_path = std::path::Path::new(&module.path);
    Some(tm_platform::win::process_influences::classify_module(
        proc_path,
        module_path,
        signature,
        origin_thread_count,
        &state.appinit_dlls,
        // The Modules page does not read the target's IFEO entry; VerifierDll
        // tagging lives on the Influences page, which does.
        &[],
    ))
}

#[cfg(not(target_os = "windows"))]
fn module_provenance(
    _state: &State,
    _module: &ProcessModule,
    _origin_thread_count: usize,
) -> Option<ModuleProvenance> {
    None
}

fn compare_rows(a: &Row, b: &Row, sort: SortColumn) -> Ordering {
    match sort {
        SortColumn::Threads => a
            .threads
            .map(|(count, _)| count)
            .cmp(&b.threads.map(|(count, _)| count))
            .then_with(|| compare_modules(&a.module, &b.module, SortColumn::Name)),
        SortColumn::Activity => a
            .activity
            .rank()
            .cmp(&b.activity.rank())
            .then_with(|| compare_modules(&a.module, &b.module, SortColumn::Name)),
        SortColumn::Samples | SortColumn::SampleShare => a
            .code_samples
            .map(|cell| cell.samples)
            .cmp(&b.code_samples.map(|cell| cell.samples))
            .then_with(|| compare_modules(&a.module, &b.module, SortColumn::Name)),
        SortColumn::Origin => provenance_rank(&a.provenance)
            .cmp(&provenance_rank(&b.provenance))
            .then_with(|| compare_modules(&a.module, &b.module, SortColumn::Name)),
        _ => compare_modules(&a.module, &b.module, sort),
    }
}

/// Sort rank for provenance: external first, then app-owned, shared, system.
fn provenance_rank(provenance: &Option<ModuleProvenance>) -> u8 {
    match provenance {
        Some(ModuleProvenance::InjectedOrExternal { .. }) => 0,
        Some(ModuleProvenance::AppOwned) => 1,
        Some(ModuleProvenance::SharedRuntime) => 2,
        Some(ModuleProvenance::System) => 3,
        None => 4,
    }
}

/// The origin-thread count to classify a module with. A zero count is only
/// a real NoOriginThreads signal when every start address is known: with
/// incomplete evidence an unreadable start address might lie inside the
/// module, so `Some((0, true))` maps to ORIGIN_THREADS_UNKNOWN (usize::MAX)
/// and the reason is skipped rather than falsely raised. On non-Windows the
/// value is ignored (provenance is None).
fn origin_count_for_classification(threads: Option<(usize, bool)>) -> usize {
    match threads {
        Some((0, true)) | None => usize::MAX,
        Some((count, _)) => count,
    }
}

/// Pin externally-injected modules to the top regardless of sort order.
/// Stable: within the pinned and the unpinned group the sorted order is
/// preserved.
fn pin_external_first(rows: &mut [Row]) {
    rows.sort_by_key(|row| {
        !matches!(
            row.provenance,
            Some(ModuleProvenance::InjectedOrExternal { .. })
        )
    });
}

fn visible_modules(
    state: &State,
    modules: &[ProcessModule],
    threads: ThreadEvidence<'_>,
    code_samples: &CodeSamplesState,
) -> Vec<Row> {
    let needle = state.filter.trim().to_ascii_lowercase();
    let mut rows = modules
        .iter()
        .filter(|module| module_matches_filter(module, &needle))
        .map(|module| {
            let (threads, activity) = module_activity(module, threads);
            let origin_count = origin_count_for_classification(threads);
            let provenance = module_provenance(state, module, origin_count);
            Row {
                module: module.clone(),
                threads,
                activity,
                code_samples: code_samples.cell(module.base_address),
                provenance,
            }
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| tablekit::directed(compare_rows(a, b, state.sort), state.ascending));
    // Pin externally-injected modules to the top regardless of sort order.
    if state.pin_external {
        pin_external_first(&mut rows);
    }
    rows
}

fn module_matches_filter(module: &ProcessModule, needle: &str) -> bool {
    needle.is_empty()
        || module.name.to_ascii_lowercase().contains(needle)
        || module.path.to_ascii_lowercase().contains(needle)
}

/// Short label for a module's provenance, for the Origin column.
fn provenance_label(provenance: &Option<ModuleProvenance>) -> String {
    match provenance {
        Some(ModuleProvenance::InjectedOrExternal { reasons }) => {
            let parts: Vec<&str> = reasons.iter().map(reason_label).collect();
            if parts.is_empty() {
                i18n::tr(K::ProvenanceInjected).to_string()
            } else {
                parts.join(" + ")
            }
        }
        Some(ModuleProvenance::AppOwned) => i18n::tr(K::ProvenanceAppOwned).to_string(),
        Some(ModuleProvenance::System) => i18n::tr(K::ProvenanceSystem).to_string(),
        Some(ModuleProvenance::SharedRuntime) => i18n::tr(K::ProvenanceSharedRuntime).to_string(),
        None => "—".to_string(),
    }
}

/// Short i18n label for one influence reason.
pub(crate) fn reason_label(reason: &InfluenceReason) -> &'static str {
    match reason {
        InfluenceReason::AppInitDLL => i18n::tr(K::ReasonAppInitDLL),
        InfluenceReason::IFEOVerifierDll => i18n::tr(K::ReasonIFEOVerifierDll),
        InfluenceReason::ExternalDirectory => i18n::tr(K::ReasonExternalDirectory),
        InfluenceReason::Unsigned => i18n::tr(K::ReasonUnsigned),
        InfluenceReason::SignatureUnverified => i18n::tr(K::ReasonSignatureUnverified),
        InfluenceReason::NoOriginThreads => i18n::tr(K::ReasonNoOriginThreads),
        InfluenceReason::KnownSuspiciousPath => i18n::tr(K::ReasonKnownSuspiciousPath),
        InfluenceReason::ProxyDllSideload => i18n::tr(K::ReasonProxyDllSideload),
        InfluenceReason::NonMicrosoftSystemDll => i18n::tr(K::ReasonNonMicrosoftSystemDll),
    }
}

fn sample_age(app: &TaskManApp, sampled_at: Instant, floor: Duration) -> (String, bool) {
    let age = Instant::now().saturating_duration_since(sampled_at);
    let paused = app.shared.settings.update_speed == tm_core::settings::UpdateSpeed::Paused;
    let expected = inspector::page_interval(app.shared.settings.update_speed, floor)
        .map_or(crate::tabs::threads::DORMANT_AFTER, |interval| {
            interval.saturating_mul(2)
        });
    let text = if paused {
        i18n::trf(
            K::SamplePausedAge,
            &[&format::format_seconds(age.as_secs_f64())],
        )
    } else {
        i18n::trf(K::SampleAge, &[&format::format_seconds(age.as_secs_f64())])
    };
    (text, !paused && age > expected)
}

fn code_sample_status(state: &CodeSamplesState) -> (String, bool) {
    match state {
        CodeSamplesState::Loading => (i18n::tr(K::CodeSamplesLoading).to_string(), false),
        CodeSamplesState::Unsupported => (
            i18n::tr(K::CodeSamplesPlatformUnsupported).to_string(),
            false,
        ),
        CodeSamplesState::Unavailable(Some(error)) => {
            (i18n::trf(K::CodeSamplesUnavailable, &[error]), true)
        }
        CodeSamplesState::Unavailable(None) => (
            i18n::tr(K::CodeSamplesUnavailableNoDetail).to_string(),
            true,
        ),
        CodeSamplesState::Ready(window) if window.tracked_threads == 0 => {
            (i18n::tr(K::CodeSamplesNoThreads).to_string(), true)
        }
        CodeSamplesState::Ready(window) if window.events_seen == 0 => {
            (i18n::tr(K::CodeSamplesMeasuring).to_string(), false)
        }
        CodeSamplesState::Ready(window) if window.events_decoded == 0 => {
            (i18n::tr(K::CodeSamplesDecodeFailed).to_string(), true)
        }
        CodeSamplesState::Ready(window) => {
            let unattributed = window
                .target_samples
                .saturating_sub(window.attributed_samples);
            let seconds = format::num_fixed(window.window_ms as f64 / 1000.0, 1);
            let samples = format::format_thousands(window.target_samples);
            let unattributed = format::format_thousands(unattributed);
            let text = match window.events_lost {
                Some(0) => i18n::trf(K::CodeSamplesSummary, &[&samples, &seconds, &unattributed]),
                Some(lost) => i18n::trf(
                    K::CodeSamplesSummaryLost,
                    &[
                        &samples,
                        &seconds,
                        &unattributed,
                        &format::format_thousands(lost),
                    ],
                ),
                None => i18n::trf(
                    K::CodeSamplesSummaryLossUnknown,
                    &[&samples, &seconds, &unattributed],
                ),
            };
            (text, false)
        }
    }
}

/// The Modules page of Process Properties. `threads` is the Threads page's
/// newest evidence (the dialog keeps it current while this page is shown).
pub fn show(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    state: &mut State,
    threads: ThreadEvidence<'_>,
    pal: &theme::Palette,
) {
    let ctx = ui.ctx().clone();
    let mut request_unload = None;
    let can_unload = app.actions.capabilities().unload_module;
    let snapshot = tm_core::sync::lock(&state.load).clone();
    let code_samples = state.code_samples();
    let selected_module = match &snapshot {
        LoadState::Ready(modules) => {
            // Initial preselect, and a fallback when the selection died with
            // its module (it was just unloaded, or the target dropped it) —
            // otherwise the unload button dead-ends right after a success.
            let selection_alive = state
                .selected_base
                .is_some_and(|base| modules.iter().any(|m| m.base_address == base));
            if !selection_alive {
                state.selected_base = modules.first().map(|m| m.base_address);
            }
            state
                .selected_base
                .and_then(|base| modules.iter().find(|module| module.base_address == base))
                .filter(|module| {
                    module_matches_filter(module, &state.filter.trim().to_ascii_lowercase())
                })
                .cloned()
        }
        _ => None,
    };

    // Tab is never consumed here, so egui's focus system moves between the
    // filter field, the toolbar buttons and the table.
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.filter)
                .margin(crate::theme::FIELD_MARGIN)
                .hint_text(i18n::tr(K::SearchHint))
                .desired_width(300.0),
        );
        // Which module to unload is the user's call; every selected
        // module can be attempted. Only the capability (module
        // unload unavailable on this platform) and a running unload grey
        // the button out — the routine refresh does not.
        let unload = ui
            .add_enabled(
                can_unload && selected_module.is_some() && !state.unloading(),
                egui::Button::new(i18n::tr(K::UnloadModule)),
            )
            .on_disabled_hover_text(if !can_unload {
                i18n::tr(K::ModulesReadOnly)
            } else if selected_module.is_none() {
                i18n::tr(K::SelectModuleFirst)
            } else {
                i18n::tr(K::ModuleBusy)
            });
        if unload.clicked() {
            request_unload = selected_module.clone();
        }
        if state.unloading() {
            ui.spinner();
        }
        #[cfg(target_os = "windows")]
        ui.checkbox(&mut state.pin_external, i18n::tr(K::PinExternalModules));
    });
    ui.label(
        egui::RichText::new(if can_unload {
            i18n::tr(K::UnloadModuleWarning)
        } else {
            i18n::tr(K::ModulesReadOnly)
        })
        .small()
        .color(pal.text_dim),
    );
    ui.label(
        egui::RichText::new(i18n::tr(K::OriginThreadActivityHelp))
            .small()
            .color(pal.text_dim),
    );
    ui.label(
        egui::RichText::new(i18n::tr(K::CodeSampleActivityHelp))
            .small()
            .color(pal.text_dim),
    );
    match threads {
        ThreadEvidence::Loading => {
            ui.label(
                egui::RichText::new(i18n::tr(K::ModuleThreadsLoading))
                    .small()
                    .color(pal.text_dim),
            );
        }
        ThreadEvidence::Unavailable { error, sampled_at } => {
            ui.label(
                egui::RichText::new(i18n::trf(K::ThreadActivityUnavailable, &[error]))
                    .small()
                    .color(pal.heat_high),
            );
            if let Some(sampled_at) = sampled_at {
                let (text, stale) =
                    sample_age(app, sampled_at, crate::tabs::threads::REFRESH_FLOOR);
                let color = if stale { pal.heat_high } else { pal.text_dim };
                ui.label(
                    egui::RichText::new(format!("{}: {text}", i18n::tr(K::Threads)))
                        .small()
                        .color(color),
                );
            }
        }
        ThreadEvidence::Ready { .. } => {}
    }
    let (sample_text, sample_error) = code_sample_status(&code_samples);
    ui.label(
        egui::RichText::new(sample_text)
            .small()
            .color(if sample_error {
                pal.heat_high
            } else {
                pal.text_dim
            }),
    );
    ui.add_space(4.0);

    match &snapshot {
        LoadState::Loading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(i18n::tr(K::GatheringData));
            });
        }
        LoadState::Error(error) => {
            ui.colored_label(pal.heat_high, error);
        }
        LoadState::Ready(modules) => {
            if let Some(error) = tm_core::sync::lock(&state.stale).as_deref() {
                ui.label(egui::RichText::new(error).small().color(pal.heat_high));
            }
            ui.horizontal_wrapped(|ui| {
                if let Some(sampled_at) = state.sampled_at() {
                    let (text, stale) = sample_age(app, sampled_at, REFRESH_FLOOR);
                    let color = if stale { pal.heat_high } else { pal.text_dim };
                    ui.label(
                        egui::RichText::new(format!("{}: {text}", i18n::tr(K::Modules)))
                            .small()
                            .color(color),
                    );
                }
                if let ThreadEvidence::Ready { sampled_at, .. } = threads {
                    ui.separator();
                    let (text, stale) =
                        sample_age(app, sampled_at, crate::tabs::threads::REFRESH_FLOOR);
                    let color = if stale { pal.heat_high } else { pal.text_dim };
                    ui.label(
                        egui::RichText::new(format!("{}: {text}", i18n::tr(K::Threads)))
                            .small()
                            .color(color),
                    );
                }
                if let Some(sampled_at) = state.code_sampled_at() {
                    ui.separator();
                    let (text, stale) = sample_age(app, sampled_at, REFRESH_FLOOR);
                    let color = if stale { pal.heat_high } else { pal.text_dim };
                    ui.label(
                        egui::RichText::new(format!("{}: {text}", i18n::tr(K::ColCodeSamples)))
                            .small()
                            .color(color),
                    );
                }
            });
            let rows = visible_modules(state, modules, threads, &code_samples);
            // `app.modal_open()` runs while the properties dialog is taken,
            // so it stays false for the dialog itself — this list nav and
            // type-ahead are the page's own keyboard layer. The only thing
            // to stand down for is the unload confirmation, a separate
            // modal on top.
            let dialog_open = app.modal_open() || state.pending_unload.is_some();
            search::set_active_content(&ctx, "modules");
            let typed = search::list_type_ahead(&ctx, "modules", dialog_open);
            if let Some(typed) = typed
                && let Some(base) = search::type_ahead_match(
                    rows.iter()
                        .map(|row| (row.module.base_address, row.module.name.as_str()))
                        .collect::<Vec<_>>(),
                    state.selected_base,
                    &typed,
                )
            {
                state.selected_base = Some(base);
                state.scroll_to_base = Some(base);
            }
            if let Some(nav) = search::list_nav(&ctx, dialog_open) {
                let current = state
                    .selected_base
                    .and_then(|base| rows.iter().position(|row| row.module.base_address == base));
                let page_rows =
                    tablekit::page_rows(&ctx, "modules", tablekit::ROW_H_DENSE).unwrap_or(10);
                if let Some(index) = search::moved_index(rows.len(), current, nav, page_rows)
                    && let Some(row) = rows.get(index)
                {
                    state.selected_base = Some(row.module.base_address);
                    state.scroll_to_base = Some(row.module.base_address);
                }
            }

            let cols = vec![
                TmColumn::text("name", i18n::tr(K::ColName), 180.0),
                TmColumn::num("base", i18n::tr(K::ColBaseAddress), 150.0),
                TmColumn::num("size", i18n::tr(K::ColSize), 100.0),
                TmColumn::num("threads", i18n::tr(K::ColOriginThreadCount), 170.0),
                TmColumn::text("activity", i18n::tr(K::ColOriginThreadActivity), 190.0),
                TmColumn::num("code_samples", i18n::tr(K::ColCodeSamples), 110.0),
                TmColumn::num("sample_share", i18n::tr(K::ColSampleShare), 115.0),
                TmColumn::text("path", i18n::tr(K::ColPath), 360.0),
                TmColumn::text("origin", i18n::tr(K::ColOrigin), 200.0),
            ];
            let mut table = app
                .make_table("modules", cols)
                .with_row_height(tablekit::ROW_H_DENSE);
            let sorted = SortColumn::ALL
                .iter()
                .position(|column| *column == state.sort)
                .unwrap_or(0);
            let focus = state
                .scroll_to_base
                .take()
                .and_then(|base| rows.iter().position(|row| row.module.base_address == base));
            // DLLs load and unload between refreshes; keep the rows on
            // screen where they are, preferring the selected one.
            let generation = state.generation.load(AtomicOrdering::Relaxed);
            let model_changed = generation != state.drawn_generation;
            state.drawn_generation = generation;
            let key_of = |index: usize| {
                rows.get(index).map_or(u64::MAX, |row| {
                    tablekit::stable_key((row.module.base_address, row.module.path.as_str()))
                })
            };
            let prefer_key = state.selected_base.and_then(|base| {
                rows.iter()
                    .find(|row| row.module.base_address == base)
                    .map(|row| tablekit::stable_key((base, row.module.path.as_str())))
            });
            let anchor = tablekit::ScrollAnchor {
                model_changed,
                prefer_key,
                key_of: &key_of,
            };
            let avail = tablekit::table_avail(ui);
            let clicked = tablekit::scrolled_rows(
                "modules",
                ui,
                pal,
                &mut table,
                avail,
                Some((sorted, state.ascending)),
                None,
                rows.len(),
                (!state.filter.trim().is_empty()).then_some(i18n::tr(K::NoMatches)),
                focus,
                Some(anchor),
                |ui, table, _avail, _content_width, range| {
                    for index in range {
                        let Some(row) = rows.get(index) else {
                            continue;
                        };
                        let module = &row.module;
                        let origin_dim = matches!(row.activity, ModuleActivity::Idle { .. });
                        let selected = state.selected_base == Some(module.base_address);
                        let is_external = matches!(
                            row.provenance,
                            Some(ModuleProvenance::InjectedOrExternal { .. })
                        );
                        let (rect, response) = table.row(ui, pal, selected, module.base_address);
                        // Purple highlighting for externally-injected modules:
                        // a left accent bar plus a row tint. The tint is
                        // translucent and painted after the selection/hover
                        // fill so both stay visible — an opaque tint would
                        // hide the selection completely.
                        if is_external {
                            let painter = ui.painter_at(rect);
                            let tint = egui::Color32::from_rgba_unmultiplied(
                                pal.injected_bg.r(),
                                pal.injected_bg.g(),
                                pal.injected_bg.b(),
                                0x66,
                            );
                            painter.rect_filled(rect, 0.0, tint);
                            let pill_h = (rect.height() - 8.0).max(4.0);
                            let pill = egui::Rect::from_min_size(
                                egui::pos2(rect.left(), rect.center().y - pill_h * 0.5),
                                egui::vec2(3.0, pill_h),
                            );
                            painter.rect_filled(pill, 1.5, pal.injected_text);
                        }
                        if response.hovered() {
                            table.set_hovered_cell_stable_rect(ui.ctx(), rect);
                        }
                        table.describe_row(ui, &response, &module.name, index);
                        let name_truncated = table.text_cell(ui, rect, 0, &module.name, pal, false);
                        let base_cell = table.col_rect(1, rect);
                        ui.painter_at(base_cell).text(
                            egui::pos2(base_cell.right() - 10.0, base_cell.center().y),
                            egui::Align2::RIGHT_CENTER,
                            format!("0x{:016X}", module.base_address),
                            egui::FontId::monospace(tablekit::FONT_ROW),
                            pal.text,
                        );
                        let size = format::format_bytes_loc(module.size_bytes);
                        inspector::num_cell(ui, table, rect, 2, &size, pal, false);
                        let count = match row.threads {
                            Some((count, false)) => count.to_string(),
                            Some((count, true)) => format!("{count}+"),
                            None => "—".to_string(),
                        };
                        inspector::num_cell(ui, table, rect, 3, &count, pal, origin_dim);
                        let activity = row.activity.label();
                        table.text_cell(ui, rect, 4, &activity, pal, origin_dim);
                        let samples = row
                            .code_samples
                            .map(|cell| {
                                let count = format::format_thousands(cell.samples);
                                if cell.approximate {
                                    format!("≥{count}")
                                } else {
                                    count
                                }
                            })
                            .unwrap_or_else(|| "—".to_string());
                        inspector::num_cell(ui, table, rect, 5, &samples, pal, false);
                        let share = row
                            .code_samples
                            .and_then(|cell| {
                                cell.share_pct.map(|share| {
                                    let share = format::format_pct_cell(share);
                                    if cell.approximate {
                                        format!("≈{share}")
                                    } else {
                                        share
                                    }
                                })
                            })
                            .unwrap_or_else(|| "—".to_string());
                        inspector::num_cell(ui, table, rect, 6, &share, pal, false);
                        let path_truncated = table.text_cell(ui, rect, 7, &module.path, pal, false);
                        let origin_label = provenance_label(&row.provenance);
                        table.text_cell(ui, rect, 8, &origin_label, pal, false);
                        // A clipped cell cannot show its content; the full
                        // value becomes the row tooltip (before the context
                        // menu attaches). The thread-derived cells explain
                        // themselves.
                        let pointer = ui.ctx().pointer_latest_pos();
                        let over = |column: usize| {
                            pointer.is_some_and(|p| table.col_rect(column, rect).contains(p))
                        };
                        let response = if over(4) {
                            response.on_hover_text(row.activity.tip())
                        } else if over(3) && matches!(row.threads, Some((_, true))) {
                            response.on_hover_text(i18n::tr(K::ModuleThreadCountLowerBound))
                        } else if over(3) {
                            response.on_hover_text(row.activity.tip())
                        } else if over(5) {
                            match row.code_samples {
                                Some(cell) if cell.approximate => {
                                    response.on_hover_text(i18n::tr(K::CodeSamplesApproximateTip))
                                }
                                Some(cell) if cell.samples == 0 => {
                                    response.on_hover_text(i18n::tr(K::CodeSamplesZeroTip))
                                }
                                Some(_) => {
                                    response.on_hover_text(i18n::tr(K::CodeSamplesColumnTip))
                                }
                                None if code_samples.sample_stream_ready()
                                    && matches!(
                                        &code_samples,
                                        CodeSamplesState::Ready(window)
                                            if window.events_lost != Some(0)
                                    ) =>
                                {
                                    response.on_hover_text(i18n::tr(K::CodeSamplesApproximateTip))
                                }
                                None => response.on_hover_text(code_sample_status(&code_samples).0),
                            }
                        } else if over(6) {
                            if row.code_samples.is_some_and(|cell| cell.approximate) {
                                response.on_hover_text(i18n::tr(K::CodeSamplesApproximateTip))
                            } else {
                                response.on_hover_text(i18n::tr(K::SampleShareTip))
                            }
                        } else if over(8) {
                            response.on_hover_text(origin_label.as_str())
                        } else if path_truncated {
                            response.on_hover_text(module.path.as_str())
                        } else if name_truncated {
                            response.on_hover_text(module.name.as_str())
                        } else {
                            response
                        };
                        if response.clicked() || response.secondary_clicked() {
                            state.selected_base = Some(module.base_address);
                        }
                        // While the unload confirmation is up, a row
                        // menu opened by the Menu key would strand
                        // over it; right-click keeps working.
                        let keyboard_open = !dialog_open
                            && crate::search::content_has_focus(ui.ctx())
                            && menu::keyboard_menu_requested(ui.ctx())
                            && state.selected_base == Some(module.base_address);
                        menu::context_menu_kb(&response, keyboard_open, |ui| {
                            if menu::item(ui, i18n::tr(K::CopyPath)).clicked() {
                                ui.ctx().copy_text(module.path.clone());
                                app.shared.toast(i18n::tr(K::Copied));
                                ui.close();
                            }
                            if menu::item(ui, i18n::tr(K::OpenFileLocation)).clicked() {
                                let actions = app.actions.clone();
                                let path = module.path.clone();
                                app.run_shell_action(ui.ctx(), move || {
                                    actions.open_file_location(&path)
                                });
                                ui.close();
                            }
                            if menu::item(ui, i18n::tr(K::Properties)).clicked() {
                                let actions = app.actions.clone();
                                let path = module.path.clone();
                                app.run_shell_action(ui.ctx(), move || {
                                    actions.open_properties(&path)
                                });
                                ui.close();
                            }
                            menu::separator(ui);
                            let unload = menu::item_enabled(
                                ui,
                                i18n::tr(K::UnloadModule),
                                can_unload && !state.unloading(),
                            )
                            .on_disabled_hover_text(i18n::tr(K::ModuleBusy));
                            if unload.clicked() {
                                request_unload = Some(module.clone());
                                ui.close();
                            }
                        });
                    }
                },
            );
            if let Some(column) = clicked.and_then(|index| SortColumn::ALL.get(index).copied()) {
                if state.sort == column {
                    state.ascending = !state.ascending;
                } else {
                    state.sort = column;
                    state.ascending = !matches!(
                        column,
                        SortColumn::Base
                            | SortColumn::Size
                            | SortColumn::Threads
                            | SortColumn::Samples
                            | SortColumn::SampleShare
                    );
                }
                app.persist_sort("modules", state.sort.id(), state.ascending);
            }
            app.persist_table(&table);
        }
    }

    if let Some(module) = request_unload {
        state.pending_unload = Some(module);
    }
}

/// The second confirmation of an unload, drawn on top of the properties
/// dialog after it. Owns the keyboard while it is up (see
/// [`State::confirming`]).
pub fn unload_confirmation(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    state: &mut State,
    pal: &theme::Palette,
) {
    let mut confirmed = None;
    let confirm_restore_id = egui::Id::unique("unload-confirm-restore-focus");
    if let Some(module) = state.pending_unload.as_ref() {
        let confirm_focus_id = egui::Id::unique("unload-confirm-focus-primary");
        let mut confirm_open = true;
        // Unloading can crash the target: the SAFE action owns the default,
        // so Escape and an unfocused Enter both cancel. This two-button
        // destructive confirm stays a hard keyboard trap (Tab toggles its two
        // buttons via the app-side focus flag).
        let keys = crate::app_ui::consume_dialog_keys(ctx, true);
        // First frame of the confirmation: remember what held focus in the
        // page behind, so dismissing hands it back.
        if ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(confirm_restore_id))
            .is_none()
        {
            let captured = crate::app_ui::capture_focus(ctx);
            ctx.data_mut(|d| d.insert_temp(confirm_restore_id, captured));
        }
        let mut focused: bool = ctx.data(|d| d.get_temp(confirm_focus_id)).unwrap_or(false);
        focused = crate::app_ui::update_end_task_dialog_focus(
            focused,
            keys.tab,
            keys.shift_tab,
            keys.left,
            keys.right,
        );
        let key_decision = crate::app_ui::dialog_key_decision(keys, focused, true);
        egui::Window::new(i18n::tr(K::UnloadModule))
            .modal(true)
            .open(&mut confirm_open)
            .collapsible(false)
            .resizable(false)
            .fixed_size(crate::app_ui::CONFIRM_DIALOG_SIZE)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(i18n::trf(
                    K::UnloadModuleConfirm,
                    &[&module.name, &state.process_name],
                ));
                ui.add_space(6.0);
                ui.colored_label(pal.heat_high, i18n::tr(K::UnloadModuleWarning));
                ui.add_space(10.0);
                match crate::app_ui::dialog_button_row(
                    ui,
                    ctx,
                    pal,
                    i18n::tr(K::Cancel),
                    Some((i18n::tr(K::UnloadModule), true)),
                    &mut focused,
                ) {
                    crate::app_ui::DialogButtonClick::Safe => confirmed = Some(false),
                    crate::app_ui::DialogButtonClick::Primary => confirmed = Some(true),
                    crate::app_ui::DialogButtonClick::None => {}
                }
            });
        ctx.data_mut(|d| d.insert_temp(confirm_focus_id, focused));
        match key_decision {
            Some(crate::app_ui::DialogDecision::Safe) => confirmed = Some(false),
            Some(crate::app_ui::DialogDecision::Primary) => confirmed = Some(true),
            None => {}
        }
        if !confirm_open {
            confirmed = Some(false);
        }
    }
    if let Some(confirm) = confirmed {
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(confirm_restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(confirm_restore_id));
        let module = state.pending_unload.take();
        if confirm && let Some(module) = module {
            begin_unload(app, state, module, ctx);
        }
    }
}

/// The properties dialog closed: a confirmation parked without a decision
/// must not leave its restore temp behind, or the next confirmation would
/// restore a stale widget instead of capturing its own opener.
pub fn forget_confirmation(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.remove_temp::<Option<egui::Id>>(egui::Id::unique("unload-confirm-restore-focus"))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str, base: u64, size: u64) -> ProcessModule {
        ProcessModule {
            name: name.into(),
            path: format!("C:\\Test\\{name}"),
            base_address: base,
            size_bytes: size,
        }
    }

    /// Test State with platform-appropriate defaults for the provenance fields.
    fn test_state(pid: u32, start_epoch_s: Option<i64>, name: &str) -> State {
        State::new(
            ProcessIdentity { pid, start_epoch_s },
            name.into(),
            SortColumn::Name,
            true,
            #[cfg(target_os = "windows")]
            format!("C:\\Test\\{name}"),
            #[cfg(target_os = "windows")]
            Vec::new(),
        )
    }

    #[test]
    fn module_sort_uses_the_selected_field() {
        let a = module("z.dll", 1, 10);
        let b = module("a.dll", 2, 20);
        assert_eq!(compare_modules(&a, &b, SortColumn::Name), Ordering::Greater);
        assert_eq!(compare_modules(&a, &b, SortColumn::Base), Ordering::Less);
        assert_eq!(compare_modules(&a, &b, SortColumn::Size), Ordering::Less);
    }

    #[test]
    fn module_filter_matches_name_or_full_path() {
        let mut state = test_state(1, None, "target.exe");
        let modules = vec![module("alpha.dll", 1, 1), module("beta.dll", 2, 2)];
        state.filter = "alpha".into();
        assert_eq!(
            visible_modules(
                &state,
                &modules,
                ThreadEvidence::Ready {
                    rows: &[],
                    sampled_at: Instant::now(),
                },
                &CodeSamplesState::Loading,
            )
            .len(),
            1
        );
        state.filter = "test\\beta".into();
        assert_eq!(
            visible_modules(
                &state,
                &modules,
                ThreadEvidence::Loading,
                &CodeSamplesState::Loading,
            )[0]
            .module
            .name,
            "beta.dll"
        );
    }

    fn thread_row(tid: u32, start: Option<u64>, activity: Activity) -> ThreadRow {
        ThreadRow {
            thread: tm_platform::actions::ProcessThread {
                tid,
                name: None,
                start_address: start,
                priority: 8,
                base_priority: 8,
                nice: None,
                context_switches: Some(0),
                kernel_time_100ns: 0,
                user_time_100ns: 0,
                created_epoch_s: Some(1),
                state: tm_platform::actions::ThreadState::Waiting,
                wait_reason: Some(6),
                wait_channel: None,
                cycles: None,
            },
            cpu_pct: None,
            avg_cpu_pct: None,
            cycles_delta: None,
            activity,
        }
    }

    #[test]
    fn a_failed_refresh_keeps_the_shown_list() {
        let mut load = LoadState::Ready(vec![module("a.dll", 1, 1)]);
        assert_eq!(
            merge_fetch(&mut load, Err("busy".into())).as_deref(),
            Some("busy")
        );
        assert!(matches!(&load, LoadState::Ready(list) if list.len() == 1));
        assert_eq!(
            merge_fetch(
                &mut load,
                Ok(vec![module("b.dll", 2, 1), module("a.dll", 1, 1)])
            ),
            None
        );
        assert!(matches!(&load, LoadState::Ready(list) if list[0].name == "a.dll"));
        // Without a list to keep, the failure is the page's content.
        let mut load = LoadState::Loading;
        assert_eq!(merge_fetch(&mut load, Err("denied".into())), None);
        assert!(matches!(&load, LoadState::Error(error) if error == "denied"));
    }

    #[test]
    fn a_routine_refresh_delays_an_unload_instead_of_refusing_it() {
        assert_eq!(unload_gate(false, false), UnloadGate::Start);
        assert_eq!(unload_gate(true, false), UnloadGate::Queue);
        assert_eq!(unload_gate(false, true), UnloadGate::Busy);
        assert_eq!(unload_gate(true, true), UnloadGate::Busy);
    }

    const IDLE: Activity = Activity::Idle {
        idle: crate::tabs::threads::DORMANT_AFTER,
    };
    const OBSERVING: Activity = Activity::Observing {
        elapsed: Duration::ZERO,
        reason: crate::tabs::threads::ObservingReason::FirstObservation,
    };

    fn ready(rows: &[ThreadRow]) -> ThreadEvidence<'_> {
        ThreadEvidence::Ready {
            rows,
            sampled_at: Instant::now(),
        }
    }

    #[test]
    fn module_activity_reflects_only_threads_started_in_it() {
        let dll = module("worker.dll", 0x1000, 0x1000);
        let threads = [
            thread_row(1, Some(0x1100), IDLE),
            thread_row(2, Some(0x1200), IDLE),
            thread_row(3, Some(0x9000), Activity::Running),
        ];
        assert_eq!(
            module_activity(&dll, ready(&threads)),
            (
                Some((2, false)),
                ModuleActivity::Idle {
                    idle: crate::tabs::threads::DORMANT_AFTER
                }
            )
        );
        let threads = [
            thread_row(1, Some(0x1100), IDLE),
            thread_row(2, Some(0x1200), Activity::Running),
        ];
        assert_eq!(
            module_activity(&dll, ready(&threads)).1,
            ModuleActivity::Running
        );
        let threads = [
            thread_row(1, Some(0x1100), IDLE),
            thread_row(2, Some(0x1200), OBSERVING),
        ];
        assert_eq!(
            module_activity(&dll, ready(&threads)).1,
            ModuleActivity::Observing
        );
        let threads = [
            thread_row(1, Some(0x1100), IDLE),
            thread_row(2, Some(0x1200), Activity::Recent),
        ];
        assert_eq!(
            module_activity(&dll, ready(&threads)).1,
            ModuleActivity::Recent
        );
    }

    #[test]
    fn injected_hook_without_origin_threads_is_loaded_not_idle_or_active() {
        // RTSS and similar overlays hook existing render threads. The DLL is
        // loaded, but no thread was created with a start address inside it.
        let hooks = module("rtsshooks64.dll", 0x1000, 0x1000);
        let render_thread = [thread_row(1, Some(0x9000), Activity::Running)];
        assert_eq!(
            module_activity(&hooks, ready(&render_thread)),
            (Some((0, false)), ModuleActivity::NoThreads)
        );
    }

    fn code_window(
        events_seen: u64,
        events_lost: Option<u64>,
        tracked_threads: u32,
        target_samples: u64,
        entries: &[(u64, u64)],
    ) -> ProcessModuleCodeWindow {
        ProcessModuleCodeWindow {
            window_ms: 2_000,
            events_seen,
            events_decoded: events_seen,
            events_lost,
            target_samples,
            attributed_samples: entries.iter().map(|(_, samples)| samples).sum(),
            tracked_threads,
            modules: entries
                .iter()
                .map(
                    |(base_address, samples)| tm_platform::actions::ProcessModuleCodeSamples {
                        base_address: *base_address,
                        samples: *samples,
                    },
                )
                .collect(),
        }
    }

    #[test]
    fn injected_hook_code_samples_are_independent_of_thread_origin() {
        let hooks = module("rtsshooks64.dll", 0x1000, 0x1000);
        let threads = [thread_row(1, Some(0x9000), Activity::Running)];
        let samples = CodeSamplesState::Ready(code_window(
            9_000,
            Some(0),
            8,
            32,
            &[(hooks.base_address, 12)],
        ));
        let rows = visible_modules(
            &test_state(1, Some(2), "game.exe"),
            std::slice::from_ref(&hooks),
            ready(&threads),
            &samples,
        );
        assert_eq!(rows[0].threads, Some((0, false)));
        assert_eq!(
            rows[0].code_samples,
            Some(CodeSampleCell {
                samples: 12,
                approximate: false,
                share_pct: Some(37.5),
            })
        );
    }

    /// A platform without a sampled-code surface must say so once, as a
    /// platform fact — never as a privilege failure the user could fix.
    #[test]
    fn unsupported_platform_states_the_platform_and_is_not_an_error() {
        let (text, error) = code_sample_status(&CodeSamplesState::Unsupported);
        assert!(!error, "a platform limit is not an error state");
        assert!(
            text.contains("ETW") || text.contains("Windows"),
            "the reason must name the surface it needs: {text}"
        );
        // The empty cells reuse it, so the tooltip cannot drift from the line
        // above the table.
        assert_eq!(CodeSamplesState::Unsupported.cell(0x1000), None);
    }

    #[test]
    fn code_sample_unknown_is_not_rendered_as_a_measured_zero() {
        let base = 0x1000;
        // No sampled-profile records yet: the first window is still being
        // collected, so an absent row sample is unknown.
        assert_eq!(
            CodeSamplesState::Ready(code_window(0, Some(0), 8, 0, &[])).cell(base),
            None
        );
        // A usable stream with no ETW loss and a known target thread count is
        // a real measured zero.
        assert_eq!(
            CodeSamplesState::Ready(code_window(9_000, Some(0), 8, 0, &[])).cell(base),
            Some(CodeSampleCell {
                samples: 0,
                approximate: false,
                share_pct: Some(0.0),
            })
        );
        // With lost or unknown loss counts, zero is not evidence of idleness.
        assert_eq!(
            CodeSamplesState::Ready(code_window(9_000, Some(1), 8, 0, &[])).cell(base),
            None
        );
        assert_eq!(
            CodeSamplesState::Ready(code_window(9_000, None, 8, 0, &[])).cell(base),
            None
        );
        // A positive count remains useful as an explicit lower bound.
        assert_eq!(
            CodeSamplesState::Ready(code_window(9_000, Some(1), 8, 8, &[(base, 5)])).cell(base),
            Some(CodeSampleCell {
                samples: 5,
                approximate: true,
                share_pct: Some(62.5),
            })
        );
    }

    #[test]
    fn unusable_thread_evidence_has_distinct_reasons() {
        let dll = module("helper.dll", 0x1000, 0x1000);
        let elsewhere = [thread_row(1, Some(0x9000), IDLE)];
        assert_eq!(
            module_activity(&dll, ready(&elsewhere)),
            (Some((0, false)), ModuleActivity::NoThreads)
        );
        // An unreadable start address could belong to this module.
        let unknown = [thread_row(1, Some(0x1100), IDLE), thread_row(2, None, IDLE)];
        assert_eq!(
            module_activity(&dll, ready(&unknown)),
            (
                Some((1, true)),
                ModuleActivity::Unknown(UnknownReason::StartsUnavailable)
            )
        );
        let only_unknown = [thread_row(2, None, IDLE)];
        assert_eq!(
            module_activity(&dll, ready(&only_unknown)),
            (
                Some((0, true)),
                ModuleActivity::Unknown(UnknownReason::StartsUnavailable)
            )
        );
        let unknown_activity = [thread_row(2, Some(0x1100), Activity::Unknown)];
        assert_eq!(
            module_activity(&dll, ready(&unknown_activity)),
            (
                Some((1, false)),
                ModuleActivity::Unknown(UnknownReason::ActivityUnavailable)
            )
        );
        assert_eq!(
            module_activity(&dll, ThreadEvidence::Loading),
            (None, ModuleActivity::Unknown(UnknownReason::Loading))
        );
        assert_eq!(
            module_activity(
                &dll,
                ThreadEvidence::Unavailable {
                    error: "denied",
                    sampled_at: None,
                },
            ),
            (None, ModuleActivity::Unknown(UnknownReason::Unavailable))
        );
    }

    #[test]
    fn provenance_rank_orders_external_first() {
        assert_eq!(
            provenance_rank(&Some(ModuleProvenance::InjectedOrExternal {
                reasons: vec![],
            })),
            0
        );
        assert_eq!(provenance_rank(&Some(ModuleProvenance::AppOwned)), 1);
        assert_eq!(provenance_rank(&Some(ModuleProvenance::SharedRuntime)), 2);
        assert_eq!(provenance_rank(&Some(ModuleProvenance::System)), 3);
        assert_eq!(provenance_rank(&None), 4);
    }

    #[test]
    fn provenance_label_names_each_class() {
        // App-owned, system and shared-runtime have single-word labels.
        assert!(!provenance_label(&Some(ModuleProvenance::AppOwned)).is_empty());
        assert!(!provenance_label(&Some(ModuleProvenance::System)).is_empty());
        assert!(!provenance_label(&Some(ModuleProvenance::SharedRuntime)).is_empty());
        // No provenance (non-Windows) renders as the unavailable placeholder.
        assert_eq!(provenance_label(&None), "—");
        // External with reasons joins them; without reasons uses the fallback.
        let with_reasons = Some(ModuleProvenance::InjectedOrExternal {
            reasons: vec![
                InfluenceReason::ExternalDirectory,
                InfluenceReason::Unsigned,
            ],
        });
        let label = provenance_label(&with_reasons);
        assert!(label.contains('+'), "reasons are joined: {label}");
        let no_reasons = Some(ModuleProvenance::InjectedOrExternal { reasons: vec![] });
        assert!(!provenance_label(&no_reasons).is_empty());
    }

    #[test]
    fn pin_external_sorts_injected_modules_first() {
        let external = || Some(ModuleProvenance::InjectedOrExternal { reasons: vec![] });
        let row = |name: &str, base: u64, provenance: Option<ModuleProvenance>| Row {
            module: module(name, base, 1),
            threads: None,
            activity: ModuleActivity::NoThreads,
            code_samples: None,
            provenance,
        };
        let mut rows = vec![
            row("system.dll", 1, Some(ModuleProvenance::System)),
            row("injected.dll", 2, external()),
            row("app.dll", 3, Some(ModuleProvenance::AppOwned)),
            row("hook.dll", 4, external()),
            row("shared.dll", 5, Some(ModuleProvenance::SharedRuntime)),
            row("unknown.dll", 6, None),
        ];
        pin_external_first(&mut rows);
        // External modules come first; within each group the input order is
        // preserved (the sort is stable), and None provenance is not pinned.
        let names: Vec<&str> = rows.iter().map(|row| row.module.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "injected.dll",
                "hook.dll",
                "system.dll",
                "app.dll",
                "shared.dll",
                "unknown.dll",
            ]
        );
    }

    #[test]
    fn origin_count_zero_with_incomplete_evidence_is_unknown() {
        // Complete evidence: a real zero, so NoOriginThreads may fire.
        assert_eq!(origin_count_for_classification(Some((0, false))), 0);
        // Incomplete evidence: an unreadable start address might lie inside
        // the module — zero proves nothing and must not raise the reason.
        assert_eq!(origin_count_for_classification(Some((0, true))), usize::MAX);
        // No evidence at all: also unknown.
        assert_eq!(origin_count_for_classification(None), usize::MAX);
        // A positive lower bound stays a positive count either way.
        assert_eq!(origin_count_for_classification(Some((3, true))), 3);
        assert_eq!(origin_count_for_classification(Some((3, false))), 3);
    }

    #[test]
    fn visible_modules_without_cached_signatures_keeps_sort_order() {
        // With no signatures cached (the state every fresh page and every
        // test starts in), no row has provenance, so pinning changes nothing
        // on any platform: the name-sorted order is kept.
        let mut state = test_state(1, None, "target.exe");
        state.pin_external = true;
        let modules = vec![
            module("b.dll", 2, 2),
            module("a.dll", 1, 1),
            module("c.dll", 3, 3),
        ];
        let rows = visible_modules(
            &state,
            &modules,
            ThreadEvidence::Ready {
                rows: &[],
                sampled_at: Instant::now(),
            },
            &CodeSamplesState::Loading,
        );
        let names: Vec<&str> = rows.iter().map(|row| row.module.name.as_str()).collect();
        assert_eq!(names, ["a.dll", "b.dll", "c.dll"]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn pin_external_wiring_reorders_verified_rows() {
        let mut state = test_state(1, None, "target.exe");
        // Fill the signature cache exactly like the background refresh
        // thread would after listing these modules.
        {
            let mut cache = tm_core::sync::lock(&state.signatures);
            cache.insert(r"c:\test\app.dll".to_string(), SignatureStatus::Signed);
            cache.insert(r"d:\evil\hook.dll".to_string(), SignatureStatus::Unsigned);
        }
        let app_module = ProcessModule {
            name: "app.dll".into(),
            path: r"C:\Test\app.dll".into(),
            base_address: 1,
            size_bytes: 1,
        };
        let hook_module = ProcessModule {
            name: "hook.dll".into(),
            path: r"D:\Evil\hook.dll".into(),
            base_address: 2,
            size_bytes: 1,
        };
        let modules = vec![app_module, hook_module];
        let evidence = ThreadEvidence::Ready {
            rows: &[],
            sampled_at: Instant::now(),
        };
        // Name sort alone puts app.dll first.
        state.pin_external = false;
        let rows = visible_modules(&state, &modules, evidence, &CodeSamplesState::Loading);
        assert_eq!(rows[0].module.name, "app.dll");
        // With pinning, the external hook.dll comes first.
        state.pin_external = true;
        let rows = visible_modules(&state, &modules, evidence, &CodeSamplesState::Loading);
        assert_eq!(rows[0].module.name, "hook.dll");
        assert_eq!(rows[1].module.name, "app.dll");
        assert!(matches!(
            rows[0].provenance,
            Some(ModuleProvenance::InjectedOrExternal { .. })
        ));
        assert_eq!(rows[1].provenance, Some(ModuleProvenance::AppOwned));
    }
}
