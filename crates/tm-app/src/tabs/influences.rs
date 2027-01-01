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
use tm_core::model::{IfeoEntry, InfluenceParentInfo, InjectedModuleInfo};
#[cfg(target_os = "windows")]
use tm_core::model::{InfluenceReason, ModuleProvenance};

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
    pub ifeo_entry: Option<IfeoEntry>,
    pub appinit_dlls: Vec<String>,
    pub parent_info: Option<InfluenceParentInfo>,
    pub mitigation_policies: Vec<String>,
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
        ..Default::default()
    };
    if let Some(process) = process {
        data.ifeo_entry = tm_platform::win::process_influences::read_ifeo_entry(&process.name);
    }

    // Classify every loaded module; keep the external ones.
    if let Ok(modules) = actions.list_process_modules(identity.pid, identity.start_epoch_s) {
        let proc_path = process
            .and_then(|p| p.exe_path.as_deref())
            .unwrap_or_else(|| Path::new(""));
        // Origin thread counts need the Threads page's evidence, which this
        // page does not collect. Pass ORIGIN_THREADS_UNKNOWN so the
        // NoOriginThreads reason is skipped rather than falsely raised.
        let appinit = &data.appinit_dlls;
        for module in &modules {
            let signature = tm_platform::win::authenticode::verify_file_signature(&module.path);
            let provenance = tm_platform::win::process_influences::classify_module(
                proc_path,
                Path::new(&module.path),
                signature,
                tm_platform::win::process_influences::ORIGIN_THREADS_UNKNOWN,
                appinit,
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
    }

    // Parent process info and mitigation policies from the security query.
    if let Ok(security) =
        actions.process_security_info_checked(identity.pid, identity.start_epoch_s)
    {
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
        InfluenceReason::InjectedByProcess => i18n::tr(K::ReasonInjectedByProcess),
        InfluenceReason::KnownSuspiciousPath => i18n::tr(K::ReasonKnownSuspiciousPath),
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
    let data = match &state.data {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(i18n::tr(K::GatheringData));
            });
            return;
        }
        Some(Err(error)) => {
            ui.colored_label(pal.heat_high, error);
            return;
        }
        Some(Ok(data)) => data,
    };
    if let Some(error) = state.stale.as_deref() {
        ui.label(egui::RichText::new(error).small().color(pal.heat_high));
    }

    // ---- Section 1: Externally loaded / injected modules ----
    ui.label(
        egui::RichText::new(i18n::tr(K::InfluencesInjectedModules))
            .strong()
            .color(pal.injected_text),
    );
    ui.add_space(2.0);
    if data.injected_modules.is_empty() {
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
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 2: Registry & OS hooks ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesRegistryHooks)).strong());
    ui.add_space(2.0);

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
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesIfEoGlobalFlag)).small());
                ui.label(egui::RichText::new(format!("{flag:#x}")).small());
            });
        }
        if let Some(dlls) = &ifeo.verifier_dlls {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesIfEoVerifierDlls)).small());
                ui.label(egui::RichText::new(dlls).small().color(pal.injected_text));
            });
        }
        if let Some(options) = &ifeo.mitigation_options {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesIfEoMitigation)).small());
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
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 3: Parent process ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesParentProcess)).strong());
    ui.add_space(2.0);
    if let Some(parent) = &data.parent_info {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("{} (PID {})", parent.name, parent.pid)).small());
            if let Some(path) = &parent.path {
                ui.label(egui::RichText::new(path).small().color(pal.text_dim));
            }
        });
    } else {
        ui.label(egui::RichText::new("—").small().color(pal.text_dim));
    }
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);

    // ---- Section 4: Environment & mitigations ----
    ui.label(egui::RichText::new(i18n::tr(K::InfluencesEnvironment)).strong());
    ui.add_space(2.0);
    if data.mitigation_policies.is_empty() {
        ui.label(egui::RichText::new("—").small().color(pal.text_dim));
    } else {
        ui.label(egui::RichText::new(i18n::tr(K::InfluencesMitigationPolicies)).small());
        for policy in &data.mitigation_policies {
            ui.label(egui::RichText::new(format!("  • {policy}")).small());
        }
    }
}
