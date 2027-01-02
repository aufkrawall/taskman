//! Process Properties → Influences: external factors affecting a process.
//!
//! Windows only: the data sources (AppInit_DLLs, IFEO, Authenticode
//! signatures, mitigation policies) are Windows concepts. The page collects
//! everything in one background poll while it is shown, at the app's update
//! speed (frozen while paused; F5 refreshes on demand).

use eframe::egui;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};
use tm_core::i18n::{self, K};
#[cfg(target_os = "windows")]
use tm_core::model::{
    AppCompatLayerInfo, DebuggerInfo, InfluenceReason, ModuleProvenance, OverlayWindowInfo,
    SilentProcessExitInfo, ThreadStartIssue, UnbackedRegionInfo,
};
use tm_core::model::{IfeoEntry, InfluenceParentInfo, InjectedModuleInfo};

use crate::app::{ProcessIdentity, TaskManApp};
use crate::tabs::inspector::{self, Poll};
use crate::theme;

/// Fastest refresh; slower update speeds slow it down, Paused stops it.
/// Registry reads and signature verification are cached, so the floor can be
/// close to the Modules page's.
#[cfg(target_os = "windows")]
const REFRESH_FLOOR: Duration = Duration::from_secs(4);

/// Everything the Influences page shows, collected in one background pass.
#[derive(Debug, Clone, Default)]
pub struct InfluencesData {
    pub injected_modules: Vec<InjectedModuleInfo>,
    /// Why the module list could not be enumerated (access denied, protected
    /// process). `None` means the enumeration succeeded — an empty
    /// `injected_modules` then genuinely means "no external modules".
    pub modules_error: Option<String>,
    pub ifeo_entry: Option<IfeoEntry>,
    pub appinit_dlls: Vec<String>,
    pub parent_info: Option<InfluenceParentInfo>,
    /// Why the security query failed. `None` means it succeeded.
    pub security_error: Option<String>,
    pub mitigation_policies: Vec<String>,
    // ---- Anti-cheat detections (Phase 2) ----
    /// Debugger attachment evidence. `None` when the query was not attempted
    /// (non-Windows); `Some` with `error` set when access was denied.
    #[cfg(target_os = "windows")]
    pub debugger_info: Option<DebuggerInfo>,
    /// Overlay windows drawn on top of the target's windows.
    #[cfg(target_os = "windows")]
    pub overlay_windows: Vec<OverlayWindowInfo>,
    /// Threads whose start address lies outside every loaded module.
    #[cfg(target_os = "windows")]
    pub thread_start_issues: Vec<ThreadStartIssue>,
    /// Whether thread start addresses were available at all. `false` means
    /// the kernel withheld them (or the thread list failed) — the empty
    /// `thread_start_issues` then must not read as "all clean".
    #[cfg(target_os = "windows")]
    pub thread_starts_available: bool,
    /// Executable memory regions not backed by any loaded module.
    #[cfg(target_os = "windows")]
    pub unbacked_regions: Vec<UnbackedRegionInfo>,
    /// Why the memory scan failed. `None` means it ran to completion.
    #[cfg(target_os = "windows")]
    pub unbacked_error: Option<String>,
    /// AppCertDlls registry entries (load into every process).
    #[cfg(target_os = "windows")]
    pub appcert_dlls: Vec<String>,
    /// SilentProcessExit entry for this executable.
    #[cfg(target_os = "windows")]
    pub silent_process_exit: Option<SilentProcessExitInfo>,
    /// AppCompatFlags Layers shim flags for this executable.
    #[cfg(target_os = "windows")]
    pub appcompat_layers: Vec<AppCompatLayerInfo>,
}

#[derive(Default)]
pub struct State {
    poll: Poll<InfluencesData>,
    data: Option<Result<InfluencesData, String>>,
    /// Why the newest refresh failed while older data is still shown.
    stale: Option<String>,
}

impl State {
    /// F5: query again now, whatever the update speed.
    pub fn request_refresh(&mut self) {
        self.poll.request();
    }
}

pub fn tick(state: &mut State, app: &TaskManApp, ctx: &egui::Context, identity: &ProcessIdentity) {
    if let Some(result) = state.poll.take() {
        inspector::merge(&mut state.data, &mut state.stale, result);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, ctx, identity);
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let every = inspector::page_interval(app.shared.settings.update_speed, REFRESH_FLOOR);
        if state.poll.due(Instant::now(), every) {
            start(state, app, ctx, identity);
        }
        if let Some(every) = every {
            ctx.request_repaint_after(every);
        }
    }
}

#[cfg(target_os = "windows")]
fn start(state: &mut State, app: &TaskManApp, ctx: &egui::Context, identity: &ProcessIdentity) {
    let actions = app.actions.clone();
    let identity = identity.clone();
    let snapshot = app.latest_snapshot();
    let process = snapshot.as_deref().and_then(|snapshot| {
        crate::tabs::details::process_properties_target(snapshot, &identity).cloned()
    });
    state.poll.start(ctx, "tm-influences", move || {
        collect_influences(&*actions, &identity, process.as_ref())
    });
}

#[cfg(target_os = "windows")]
fn collect_influences(
    actions: &dyn tm_platform::actions::PlatformActions,
    identity: &ProcessIdentity,
    process: Option<&tm_core::model::ProcessEntry>,
) -> Result<InfluencesData, String> {
    use std::path::Path;

    // AppInit DLLs and IFEO entry come from the registry.
    let mut data = InfluencesData {
        appinit_dlls: tm_platform::win::process_influences::read_appinit_dlls(),
        appcert_dlls: tm_platform::win::process_influences::read_appcert_dlls(),
        ..Default::default()
    };
    if let Some(process) = process {
        data.ifeo_entry = tm_platform::win::process_influences::read_ifeo_entry(&process.name);
        data.silent_process_exit =
            tm_platform::win::process_influences::read_silent_process_exit(&process.name);
        if let Some(exe_path) = process.exe_path.as_deref().and_then(|p| p.to_str()) {
            data.appcompat_layers =
                tm_platform::win::process_influences::read_appcompat_layers(exe_path);
        }
    }

    // Split the IFEO VerifierDlls value into individual DLL paths so
    // classify_module can tag matching loaded modules.
    let ifeo_verifier_dlls: Vec<String> = data
        .ifeo_entry
        .as_ref()
        .and_then(|entry| entry.verifier_dlls.as_deref())
        .map(tm_platform::win::process_influences::split_verifier_dlls)
        .unwrap_or_default();

    // Fetch threads once: origin-thread counts (NoOriginThreads), debugger
    // hardware-breakpoint check, and thread start-address validation all use
    // the same snapshot. Without thread evidence the NoOriginThreads reason
    // is skipped (ORIGIN_THREADS_UNKNOWN) rather than falsely raised.
    let threads = actions
        .list_process_threads(identity.pid, identity.start_epoch_s)
        .ok();
    let thread_starts: Option<(Vec<u64>, bool)> = threads.as_ref().map(|threads| {
        let unknown = threads.threads.iter().any(|t| t.start_address.is_none());
        let starts: Vec<u64> = threads
            .threads
            .iter()
            .filter_map(|t| t.start_address)
            .collect();
        (starts, unknown)
    });

    // Fetch modules once: classification, thread start-address validation,
    // and the unbacked-memory scan all use the same list. Errors are
    // captured, not swallowed: a protected process must render as
    // "unavailable", never as "no external modules detected".
    let modules = match actions.list_process_modules(identity.pid, identity.start_epoch_s) {
        Ok(modules) => Some(modules),
        Err(error) => {
            data.modules_error = Some(format!("{error}"));
            None
        }
    };

    if let Some(modules) = &modules {
        let proc_path = process
            .and_then(|p| p.exe_path.as_deref())
            .unwrap_or_else(|| Path::new(""));

        let appinit = &data.appinit_dlls;
        for module in modules {
            let signature = tm_platform::win::authenticode::verify_file_signature(&module.path);
            let origin_count = match &thread_starts {
                Some((starts, unknown_starts)) => {
                    let count = starts
                        .iter()
                        .filter(|&&addr| {
                            addr >= module.base_address
                                && addr - module.base_address < module.size_bytes
                        })
                        .count();
                    if count == 0 && *unknown_starts {
                        tm_platform::win::process_influences::ORIGIN_THREADS_UNKNOWN
                    } else {
                        count
                    }
                }
                None => tm_platform::win::process_influences::ORIGIN_THREADS_UNKNOWN,
            };
            let provenance = tm_platform::win::process_influences::classify_module(
                proc_path,
                Path::new(&module.path),
                signature,
                origin_count,
                appinit,
                &ifeo_verifier_dlls,
            );
            if let ModuleProvenance::InjectedOrExternal {
                reasons,
                source_process,
            } = provenance
            {
                data.injected_modules.push(InjectedModuleInfo {
                    name: module.name.clone(),
                    path: module.path.clone(),
                    base_address: module.base_address,
                    size_bytes: module.size_bytes,
                    reasons,
                    source_process,
                });
            }
        }

        // Thread start-address validation: threads starting outside every
        // loaded module are a manual-map / shellcode signal.
        if let Some(threads) = &threads {
            data.thread_starts_available =
                threads.threads.iter().any(|t| t.start_address.is_some());
            data.thread_start_issues =
                tm_platform::win::process_influences::find_invalid_thread_starts(
                    &threads.threads,
                    modules,
                );
        }

        // Unbacked executable memory scan: MEM_PRIVATE / MEM_MAPPED regions
        // with PAGE_EXECUTE* protection not backed by any loaded module.
        match tm_platform::win::process_influences::scan_unbacked_memory(
            identity.pid,
            identity.start_epoch_s,
            modules,
        ) {
            Ok(regions) => data.unbacked_regions = regions,
            Err(error) => data.unbacked_error = Some(format!("{error}")),
        }
    }

    // ---- Anti-cheat detections that do not need the module list ----

    // Debugger detection across all available signals.
    data.debugger_info = Some(tm_platform::win::process_influences::detect_debugger(
        identity.pid,
        identity.start_epoch_s,
        threads.as_ref().map(|t| t.threads.as_slice()),
    ));

    // Overlay window scanner: topmost+layered/transparent windows overlapping
    // the target's windows. Session-wide EnumWindows; no handle needed.
    data.overlay_windows = tm_platform::win::process_influences::scan_overlay_windows(identity.pid);

    // Parent process info and mitigation policies from the security query.
    match actions.process_security_info_checked(identity.pid, identity.start_epoch_s) {
        Ok(security) => {
            if let Some(parent) = security.parent {
                data.parent_info = Some(InfluenceParentInfo {
                    pid: parent.pid,
                    name: parent.name.unwrap_or_default(),
                    path: parent.path,
                    priority_class: None,
                    has_child_priority_policy: false,
                });
            }
            // Flatten the mitigation policies into display strings. None means
            // Windows did not expose that policy for this process.
            let policies = [
                ("DEP", security.dep.map(|v| format!("{v:#x}"))),
                ("ASLR", security.aslr.map(|v| format!("{v:#x}"))),
                (
                    "DynamicCode",
                    security.dynamic_code.map(|v| format!("{v:#x}")),
                ),
                (
                    "CFG",
                    security.control_flow_guard.map(|v| format!("{v:#x}")),
                ),
                ("Signature", security.signature.map(|v| format!("{v:#x}"))),
                ("ImageLoad", security.image_load.map(|v| format!("{v:#x}"))),
                (
                    "ChildProcess",
                    security.child_process.map(|v| format!("{v:#x}")),
                ),
                (
                    "ShadowStack",
                    security.user_shadow_stack.map(|v| format!("{v:#x}")),
                ),
                ("SEHOP", security.sehop.map(|v| format!("{v:#x}"))),
                (
                    "PayloadRestriction",
                    security.payload_restriction.map(|v| format!("{v:#x}")),
                ),
            ];
            for (name, value) in policies {
                if let Some(value) = value {
                    data.mitigation_policies.push(format!("{name}: {value}"));
                }
            }
        }
        Err(error) => {
            data.security_error = Some(format!("{error}"));
        }
    }

    Ok(data)
}

/// Short i18n label for one influence reason.
#[cfg(target_os = "windows")]
fn reason_label(reason: &InfluenceReason) -> &'static str {
    match reason {
        InfluenceReason::AppInitDLL => i18n::tr(K::ReasonAppInitDLL),
        InfluenceReason::IFEOVerifierDll => i18n::tr(K::ReasonIFEOVerifierDll),
        InfluenceReason::ExternalDirectory => i18n::tr(K::ReasonExternalDirectory),
        InfluenceReason::Unsigned => i18n::tr(K::ReasonUnsigned),
        InfluenceReason::NoOriginThreads => i18n::tr(K::ReasonNoOriginThreads),
        InfluenceReason::KnownSuspiciousPath => i18n::tr(K::ReasonKnownSuspiciousPath),
        InfluenceReason::ProxyDllSideload => i18n::tr(K::ReasonProxyDllSideload),
        InfluenceReason::NonMicrosoftSystemDll => i18n::tr(K::ReasonNonMicrosoftSystemDll),
    }
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui, state: &mut State, pal: &theme::Palette) {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, state, pal);
        ui.label(i18n::tr(K::ModulesReadOnly));
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = app;
        show_windows(ui, state, pal);
    }
}

#[cfg(target_os = "windows")]
fn show_windows(ui: &mut egui::Ui, state: &mut State, pal: &theme::Palette) {
    // The layout stays stable across loading, error, and loaded states: every
    // section header is always rendered, with a placeholder in the body while
    // data is unavailable. This prevents the tab from collapsing to a single
    // spinner line during the first poll.
    let data: Option<&InfluencesData> = match &state.data {
        None => None,
        Some(Err(error)) => {
            ui.colored_label(pal.heat_high, error);
            ui.add_space(4.0);
            None
        }
        Some(Ok(data)) => Some(data),
    };
    if let Some(error) = state.stale.as_deref() {
        ui.label(egui::RichText::new(error).small().color(pal.heat_high));
    }

    /// Render a spinner + label placeholder for a section whose data is still
    /// being gathered.
    fn loading_placeholder(ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(egui::RichText::new(i18n::tr(K::GatheringData)).small());
        });
    }

    // ---- Section 1: Externally loaded / injected modules ----
    ui.label(
        egui::RichText::new(i18n::tr(K::InfluencesInjectedModules))
            .strong()
            .color(pal.injected_text),
    );
    ui.add_space(2.0);
    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            if let Some(error) = &data.modules_error {
                ui.label(
                    egui::RichText::new(i18n::trf(K::InfluencesModulesUnavailable, &[error]))
                        .small()
                        .color(pal.heat_high),
                );
            } else if data.injected_modules.is_empty() {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoInjected))
                        .small()
                        .color(pal.text_dim),
                );
            } else {
                for module in &data.injected_modules {
                    ui.horizontal(|ui| {
                        // Purple accent bar matching the Modules page.
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(3.0, ui.text_style_height(&egui::TextStyle::Body)),
                            egui::Sense::hover(),
                        );
                        ui.painter_at(rect)
                            .rect_filled(rect, 1.5, pal.injected_text);
                        ui.label(&module.name);
                        let reasons: Vec<&str> = module.reasons.iter().map(reason_label).collect();
                        ui.label(
                            egui::RichText::new(reasons.join(" + "))
                                .small()
                                .color(pal.injected_text),
                        );
                    });
                    ui.label(
                        egui::RichText::new(&module.path)
                            .small()
                            .color(pal.text_dim),
                    );
                    ui.add_space(2.0);
                }
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 2: Registry & OS hooks ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesRegistryHooks)).strong());
    ui.add_space(2.0);

    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            // IFEO entry.
            if let Some(ifeo) = &data.ifeo_entry {
                ui.label(egui::RichText::new("IFEO:").small().strong());
                if let Some(debugger) = &ifeo.debugger {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(i18n::tr(K::InfluencesIfEoDebugger)).small());
                        ui.label(
                            egui::RichText::new(debugger)
                                .small()
                                .color(pal.injected_text),
                        );
                    });
                }
                if let Some(flag) = ifeo.global_flag {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(i18n::tr(K::InfluencesIfEoGlobalFlag)).small(),
                        );
                        ui.label(egui::RichText::new(format!("{flag:#x}")).small());
                    });
                }
                if let Some(dlls) = &ifeo.verifier_dlls {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(i18n::tr(K::InfluencesIfEoVerifierDlls)).small(),
                        );
                        ui.label(egui::RichText::new(dlls).small().color(pal.injected_text));
                    });
                }
                if let Some(options) = &ifeo.mitigation_options {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(i18n::tr(K::InfluencesIfEoMitigation)).small(),
                        );
                        ui.label(egui::RichText::new(options).small());
                    });
                }
            } else {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoIfEo))
                        .small()
                        .color(pal.text_dim),
                );
            }
            ui.add_space(4.0);

            // AppInit DLLs.
            if data.appinit_dlls.is_empty() {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoAppInit))
                        .small()
                        .color(pal.text_dim),
                );
            } else {
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesAppInitDlls)).small());
                for dll in &data.appinit_dlls {
                    ui.label(
                        egui::RichText::new(format!("  • {dll}"))
                            .small()
                            .color(pal.injected_text),
                    );
                }
            }
            ui.add_space(4.0);

            // AppCertDlls: DLLs that load into every process.
            if data.appcert_dlls.is_empty() {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoAppCertDlls))
                        .small()
                        .color(pal.text_dim),
                );
            } else {
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesAppCertDlls)).small());
                for dll in &data.appcert_dlls {
                    ui.label(
                        egui::RichText::new(format!("  • {dll}"))
                            .small()
                            .color(pal.injected_text),
                    );
                }
            }
            ui.add_space(4.0);

            // SilentProcessExit entry for this executable.
            if let Some(spe) = &data.silent_process_exit {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesSilentProcessExit))
                        .small()
                        .strong(),
                );
                if let Some(mode) = spe.reporting_mode {
                    ui.label(
                        egui::RichText::new(i18n::trf(
                            K::InfluencesSilentProcessExitReportingMode,
                            &[&format!("{mode:#x}")],
                        ))
                        .small(),
                    );
                }
                if let Some(monitor) = &spe.monitor_process {
                    ui.label(
                        egui::RichText::new(i18n::trf(
                            K::InfluencesSilentProcessExitMonitor,
                            &[monitor],
                        ))
                        .small()
                        .color(pal.injected_text),
                    );
                }
                if let Some(folder) = &spe.local_dump_folder {
                    ui.label(
                        egui::RichText::new(i18n::trf(
                            K::InfluencesSilentProcessExitDumpFolder,
                            &[folder],
                        ))
                        .small(),
                    );
                }
                if let Some(dump_type) = spe.dump_type {
                    ui.label(
                        egui::RichText::new(i18n::trf(
                            K::InfluencesSilentProcessExitDumpType,
                            &[&format!("{dump_type:#x}")],
                        ))
                        .small(),
                    );
                }
            } else {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoSilentProcessExit))
                        .small()
                        .color(pal.text_dim),
                );
            }
            ui.add_space(4.0);

            // AppCompatFlags Layers shim flags.
            if data.appcompat_layers.is_empty() {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoAppCompatLayers))
                        .small()
                        .color(pal.text_dim),
                );
            } else {
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesAppCompatLayers)).small());
                for layer in &data.appcompat_layers {
                    let hive = if layer.per_user {
                        i18n::tr(K::InfluencesAppCompatHiveUser)
                    } else {
                        i18n::tr(K::InfluencesAppCompatHiveMachine)
                    };
                    ui.label(
                        egui::RichText::new(format!("  • {} ({hive})", layer.flags))
                            .small()
                            .color(pal.injected_text),
                    );
                }
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 3: Parent process ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesParentProcess)).strong());
    ui.add_space(2.0);
    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            if let Some(parent) = &data.parent_info {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{} (PID {})", parent.name, parent.pid))
                            .small(),
                    );
                    if let Some(path) = &parent.path {
                        ui.label(egui::RichText::new(path).small().color(pal.text_dim));
                    }
                });
            } else if let Some(error) = &data.security_error {
                ui.label(
                    egui::RichText::new(i18n::trf(K::InfluencesSecurityUnavailable, &[error]))
                        .small()
                        .color(pal.heat_high),
                );
            } else {
                ui.label(egui::RichText::new("—").small().color(pal.text_dim));
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 4: Environment & mitigations ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesEnvironment)).strong());
    ui.add_space(2.0);
    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            if let Some(error) = &data.security_error {
                ui.label(
                    egui::RichText::new(i18n::trf(K::InfluencesSecurityUnavailable, &[error]))
                        .small()
                        .color(pal.heat_high),
                );
            } else if data.mitigation_policies.is_empty() {
                ui.label(egui::RichText::new("—").small().color(pal.text_dim));
            } else {
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesMitigationPolicies)).small());
                for policy in &data.mitigation_policies {
                    ui.label(egui::RichText::new(format!("  • {policy}")).small());
                }
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 5: Debugger ----
    ui.label(
        egui::RichText::new(i18n::tr(K::InfluencesDebugger))
            .strong()
            .color(pal.injected_text),
    );
    ui.add_space(2.0);
    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            match &data.debugger_info {
                None => {
                    ui.label(egui::RichText::new("—").small().color(pal.text_dim));
                }
                Some(info) => {
                    if let Some(error) = &info.error {
                        ui.label(
                            egui::RichText::new(i18n::trf(
                                K::InfluencesDebuggerUnavailable,
                                &[error],
                            ))
                            .small()
                            .color(pal.heat_high),
                        );
                    } else if info.any_detected() {
                        // List each signal that fired.
                        let mut signals: Vec<String> = Vec::new();
                        if info.check_remote_present == Some(true) {
                            signals
                                .push(i18n::tr(K::InfluencesDebuggerSignalCheckRemote).to_string());
                        }
                        if info.debug_port == Some(true) {
                            signals
                                .push(i18n::tr(K::InfluencesDebuggerSignalDebugPort).to_string());
                        }
                        if info.debug_object == Some(true) {
                            signals
                                .push(i18n::tr(K::InfluencesDebuggerSignalDebugObject).to_string());
                        }
                        if info.debug_flags == Some(0) {
                            signals
                                .push(i18n::tr(K::InfluencesDebuggerSignalDebugFlags).to_string());
                        }
                        if info.peb_being_debugged == Some(true) {
                            signals.push(i18n::tr(K::InfluencesDebuggerSignalPeb).to_string());
                        }
                        if info.peb_nt_global_flag.is_some_and(|f| f & 0x70 != 0) {
                            signals.push(format!(
                                "{} ({:#x})",
                                i18n::tr(K::InfluencesDebuggerSignalNtGlobalFlag),
                                info.peb_nt_global_flag.unwrap_or(0)
                            ));
                        }
                        ui.label(
                            egui::RichText::new(i18n::trf(
                                K::InfluencesDebuggerAttached,
                                &[&signals.join(", ")],
                            ))
                            .small()
                            .color(pal.heat_high),
                        );
                        if !info.hardware_breakpoint_threads.is_empty() {
                            let tids: Vec<String> = info
                                .hardware_breakpoint_threads
                                .iter()
                                .map(|tid| tid.to_string())
                                .collect();
                            ui.label(
                                egui::RichText::new(i18n::trf(
                                    K::InfluencesDebuggerHwBreakpoints,
                                    &[&tids.join(", ")],
                                ))
                                .small()
                                .color(pal.heat_high),
                            );
                        }
                    } else {
                        ui.label(
                            egui::RichText::new(i18n::tr(K::InfluencesDebuggerNotAttached))
                                .small()
                                .color(pal.text_dim),
                        );
                    }
                }
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 6: Overlay Windows ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesOverlayWindows)).strong());
    ui.add_space(2.0);
    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            if data.overlay_windows.is_empty() {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoOverlayWindows))
                        .small()
                        .color(pal.text_dim),
                );
            } else {
                for overlay in &data.overlay_windows {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(3.0, ui.text_style_height(&egui::TextStyle::Body)),
                            egui::Sense::hover(),
                        );
                        ui.painter_at(rect)
                            .rect_filled(rect, 1.5, pal.injected_text);
                        let title = if overlay.title.is_empty() {
                            "(no title)".to_string()
                        } else {
                            overlay.title.clone()
                        };
                        ui.label(egui::RichText::new(title).small());
                        ui.label(
                            egui::RichText::new(i18n::trf(
                                K::InfluencesOverlayOwner,
                                &[&overlay.owner_name, &overlay.owner_pid.to_string()],
                            ))
                            .small()
                            .color(pal.injected_text),
                        );
                    });
                    ui.add_space(2.0);
                }
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 7: Thread Start Validation ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesThreadStartValidation)).strong());
    ui.add_space(2.0);
    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            if !data.thread_starts_available {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesThreadStartsUnavailable))
                        .small()
                        .color(pal.heat_high),
                );
            } else if data.thread_start_issues.is_empty() {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoInvalidThreadStarts))
                        .small()
                        .color(pal.text_dim),
                );
            } else {
                for issue in &data.thread_start_issues {
                    ui.label(
                        egui::RichText::new(i18n::trf(
                            K::InfluencesThreadStartIssue,
                            &[
                                &issue.tid.to_string(),
                                &format!("{:#x}", issue.start_address),
                            ],
                        ))
                        .small()
                        .color(pal.heat_high),
                    );
                }
            }
        }
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 8: Unbacked Memory ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesUnbackedMemory)).strong());
    ui.add_space(2.0);
    match data {
        None => loading_placeholder(ui),
        Some(data) => {
            if let Some(error) = &data.unbacked_error {
                ui.label(
                    egui::RichText::new(i18n::trf(
                        K::InfluencesUnbackedMemoryUnavailable,
                        &[error],
                    ))
                    .small()
                    .color(pal.heat_high),
                );
            } else if data.unbacked_regions.is_empty() {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesNoUnbackedMemory))
                        .small()
                        .color(pal.text_dim),
                );
            } else {
                for region in &data.unbacked_regions {
                    let kind = if region.is_mapped {
                        i18n::tr(K::InfluencesUnbackedMapped)
                    } else {
                        i18n::tr(K::InfluencesUnbackedPrivate)
                    };
                    let pe = if region.has_pe_header {
                        i18n::tr(K::InfluencesUnbackedPeHeader)
                    } else {
                        ""
                    };
                    let end = region.base_address.saturating_add(region.size_bytes);
                    ui.label(
                        egui::RichText::new(i18n::trf(
                            K::InfluencesUnbackedRegion,
                            &[
                                &format!("{:#x}", region.base_address),
                                &format!("{:#x}", end),
                                &region.size_bytes.to_string(),
                                kind,
                                pe,
                            ],
                        ))
                        .small()
                        .color(pal.heat_high),
                    );
                }
            }
        }
    }
}
