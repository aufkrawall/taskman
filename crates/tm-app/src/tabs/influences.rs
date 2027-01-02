//! Process Properties → Influences: what acts on a process from outside.
//!
//! Windows only: the data sources (module provenance, IFEO, Authenticode
//! signatures, handle tables) are Windows concepts. While the page is shown, a
//! background pass reads what lies outside the process (registry, windows) at
//! the app's update speed (frozen while paused; F5 refreshes on demand). Opening
//! the process for its memory, modules or threads can look like a cheat to
//! anti-cheat software, so that part runs once per click and never by itself.
//! `influence_report` turns the facts into findings, and this file draws them.

use eframe::egui;
#[cfg(target_os = "windows")]
use std::collections::HashSet;
#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};
use tm_core::i18n::{self, K};
#[cfg(target_os = "windows")]
use tm_core::model::{InfluenceParentInfo, InjectedModuleInfo, MemoryScan, ModuleProvenance};
#[cfg(target_os = "windows")]
use tm_platform::actions::{CoreServiceState, PlatformActions, ProcessModule, ProcessThread};
#[cfg(target_os = "windows")]
use tm_platform::win::authenticode::{
    SignatureStatus, verify_file_signature, warm_signature_cache,
};
#[cfg(target_os = "windows")]
use tm_platform::win::influence_probes::{InfluenceAnswer, InfluenceProbe};
#[cfg(target_os = "windows")]
use tm_platform::win::{influence_probes as probes, process_influences as checks};

use crate::app::{ProcessIdentity, TaskManApp};
#[cfg(target_os = "windows")]
use crate::tabs::influence_report::{
    self, Action, CHECKS, Check, EXAMINING, Facts, Finding, GROUPS, Report, Row, Severity,
    ThreadStarts, VulkanFacts,
};
#[cfg(target_os = "windows")]
use crate::tabs::inspector::{self, Poll};
use crate::theme;

/// Fastest refresh; slower update speeds slow it down, Paused stops it.
#[cfg(target_os = "windows")]
const REFRESH_FLOOR: Duration = Duration::from_secs(5);

/// Evidence lines a finding shows at first; the copied report has all of them.
#[cfg(target_os = "windows")]
const MAX_ROWS: usize = 12;

/// How many lines "and x more" adds. A finding can have thousands, and every
/// visible page draws all of its lines.
#[cfg(target_os = "windows")]
const MORE_ROWS: usize = 200;

/// Where the user asked to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Jump {
    /// The module with this base address, on the Modules page.
    #[cfg(target_os = "windows")]
    Module(u64),
    /// The properties of another process.
    #[cfg(target_os = "windows")]
    Process(ProcessIdentity),
}

#[cfg(target_os = "windows")]
#[derive(Debug)]
struct Page {
    /// Name and path, the first lines of the copied report.
    process: String,
    facts: Facts,
    /// The core service helped out, so elevation would add nothing.
    service: bool,
    report: Report,
}

/// The examination of the process, which only the user starts.
#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Examination {
    #[default]
    Idle,
    Requested,
    Running,
}

#[derive(Default)]
pub struct State {
    #[cfg(target_os = "windows")]
    examination: Examination,
    #[cfg(target_os = "windows")]
    poll: Poll<Page>,
    #[cfg(target_os = "windows")]
    page: Option<Result<Page, String>>,
    /// Why the newest refresh failed while older data is still shown.
    #[cfg(target_os = "windows")]
    stale: Option<String>,
}

impl State {
    /// F5: query again now, whatever the update speed. It does not examine the
    /// process; that takes the button.
    pub fn request_refresh(&mut self) {
        #[cfg(target_os = "windows")]
        self.poll.request();
    }
}

#[cfg(not(target_os = "windows"))]
pub fn tick(_: &mut State, _: &TaskManApp, _: &egui::Context, _: &ProcessIdentity) {}

#[cfg(target_os = "windows")]
pub fn tick(state: &mut State, app: &TaskManApp, ctx: &egui::Context, identity: &ProcessIdentity) {
    // Asked first: a pass that ends after this line leaves its result for the
    // next frame, and no pass starts from facts that are about to be replaced.
    let idle = !state.poll.busy();
    if let Some(result) = state.poll.take() {
        inspector::merge(&mut state.page, &mut state.stale, result);
        if state.examination == Examination::Running {
            state.examination = Examination::Idle;
        }
    }
    let every = inspector::page_interval(app.shared.settings.update_speed, REFRESH_FLOOR);
    if idle && state.poll.due(Instant::now(), every) {
        let examine = state.examination == Examination::Requested;
        if examine {
            state.examination = Examination::Running;
        }
        let previous = match &state.page {
            Some(Ok(page)) => page.facts.clone(),
            _ => Facts::none(),
        };
        let actions = app.actions.clone();
        let identity = identity.clone();
        let process = app.latest_snapshot().and_then(|snapshot| {
            crate::tabs::details::process_properties_target(&snapshot, &identity)
                .map(|process| (process.name.clone(), process.exe_path.clone()))
        });
        state.poll.start(ctx, "tm-influences", move || {
            let (name, path) = process.unwrap_or_default();
            let facts = collect(&*actions, &identity, &name, path, previous, examine);
            Ok(Page {
                process: format!("{name} (PID {})\n{}", identity.pid, facts.exe_path),
                report: influence_report::build(&facts),
                facts,
                service: matches!(
                    actions.core_service_state(),
                    CoreServiceState::Running { .. }
                ),
            })
        });
    }
    if let Some(every) = every {
        ctx.request_repaint_after(every);
    }
}

#[cfg(target_os = "windows")]
fn text<T>(result: Result<T, tm_core::TmError>) -> Check<T> {
    result.map_err(|error| error.to_string())
}

/// Ask for one check that may need the service, and unpack its answer.
#[cfg(target_os = "windows")]
macro_rules! probe {
    ($actions:expr, $identity:expr, $kind:ident) => {
        match $actions.process_influence(
            $identity.pid,
            $identity.start_epoch_s,
            InfluenceProbe::$kind,
        ) {
            Ok(InfluenceAnswer::$kind(answer)) => Ok(answer),
            Ok(_) => Err("unexpected answer".to_string()),
            Err(error) => Err(error.to_string()),
        }
    };
}

/// Refresh `previous`; with `examine`, open the process as well.
#[cfg(target_os = "windows")]
fn collect(
    actions: &dyn PlatformActions,
    identity: &ProcessIdentity,
    name: &str,
    exe_path: Option<PathBuf>,
    previous: Facts,
    examine: bool,
) -> Facts {
    let exe_path = exe_path.filter(|path| path.is_absolute()).map_or_else(
        || previous.exe_path.clone(),
        |path| path.to_string_lossy().into_owned(),
    );
    let facts = look_around(actions, identity, name, exe_path, previous);
    if !examine {
        return facts;
    }
    let path_known = !facts.exe_path.is_empty();
    let facts = examine_process(actions, identity, facts);
    if path_known || facts.exe_path.is_empty() {
        return facts;
    }
    // The module list named the executable: now its registry entries are found.
    look_around(actions, identity, name, facts.exe_path.clone(), facts)
}

/// The checks that need nothing from inside the process.
#[cfg(target_os = "windows")]
fn look_around(
    actions: &dyn PlatformActions,
    identity: &ProcessIdentity,
    name: &str,
    exe_path: String,
    previous: Facts,
) -> Facts {
    let (pid, start) = (identity.pid, identity.start_epoch_s);
    let known_path = (!exe_path.is_empty()).then_some(exe_path.as_str());
    Facts {
        parent: actions
            .process_security_info_checked(pid, start)
            .ok()
            .and_then(|security| security.parent)
            .map(|parent| InfluenceParentInfo {
                pid: parent.pid,
                name: parent.name.unwrap_or_default(),
                path: parent.path,
            }),
        overlays: text(checks::scan_overlay_windows(pid)),
        ifeo: text(checks::read_ifeo_entry(name, known_path)),
        appinit: text(checks::read_appinit_config(
            checks::is_wow64(pid).unwrap_or(false),
        )),
        appcert: text(checks::read_appcert_dlls()),
        silent_exit: text(checks::read_silent_process_exit(name)),
        compat: known_path
            .ok_or_else(|| i18n::tr(K::InfluencesPathUnknown).to_string())
            .and_then(|path| text(checks::read_appcompat_layers(path))),
        exe_path,
        ..previous
    }
}

/// The checks that open the process for its memory, modules and threads.
#[cfg(target_os = "windows")]
fn examine_process(
    actions: &dyn PlatformActions,
    identity: &ProcessIdentity,
    facts: Facts,
) -> Facts {
    let (pid, start) = (identity.pid, identity.start_epoch_s);
    let wow64 = checks::is_wow64(pid).unwrap_or(false);
    let threads = text(actions.list_process_threads(pid, start)).map(|list| list.threads);
    let modules = text(actions.list_process_modules(pid, start));
    // The loader lists the executable first.
    let exe_text = match modules.as_ref().ok().and_then(|modules| modules.first()) {
        Some(first) if facts.exe_path.is_empty() && Path::new(&first.path).is_absolute() => {
            first.path.clone()
        }
        _ => facts.exe_path.clone(),
    };
    let exe_path = PathBuf::from(&exe_text);
    let known_path = || {
        if exe_text.is_empty() {
            Err(i18n::tr(K::InfluencesPathUnknown).to_string())
        } else {
            Ok(())
        }
    };
    let (ifeo, appinit) = (&facts.ifeo, &facts.appinit);

    let (memory, thread_starts, modules) =
        scan_memory(actions, identity, modules, threads.as_ref());
    let with_modules = |modules: &Check<Vec<ProcessModule>>| match modules {
        Ok(modules) => Ok(modules.clone()),
        Err(error) => Err(i18n::trf(K::InfluencesModulesUnavailable, &[error])),
    };
    let listed = with_modules(&modules);

    let mut own_modules = HashSet::new();
    let foreign = known_path().and(listed.clone()).map(|modules| {
        let active = appinit
            .as_ref()
            .ok()
            .filter(|config| !config.disabled_by_secure_boot)
            .map(|config| config.dlls.as_slice())
            .unwrap_or_default();
        let verifier = ifeo
            .as_ref()
            .ok()
            .and_then(|entry| entry.as_ref()?.verifier_dlls.as_deref())
            .map(checks::split_verifier_dlls)
            .unwrap_or_default();
        let paths: Vec<&str> = modules.iter().map(|module| module.path.as_str()).collect();
        warm_signature_cache(&paths);
        let mut foreign = Vec::new();
        for module in modules {
            let signature = verify_file_signature(&module.path);
            let provenance = checks::classify_module(
                &exe_path,
                Path::new(&module.path),
                signature,
                origin_threads(&module, threads.as_deref().ok()),
                active,
                &verifier,
            );
            match provenance {
                ModuleProvenance::InjectedOrExternal { reasons } => {
                    foreign.push(InjectedModuleInfo {
                        name: module.name,
                        path: module.path,
                        base_address: module.base_address,
                        size_bytes: module.size_bytes,
                        reasons,
                        signed: matches!(
                            signature,
                            SignatureStatus::Microsoft | SignatureStatus::Signed
                        ),
                    });
                }
                _ => {
                    own_modules.insert(module.path.to_lowercase());
                }
            }
        }
        foreign
    });

    Facts {
        examined: true,
        jit: modules
            .as_ref()
            .ok()
            .and_then(|modules| probes::jit_runtime(modules, &exe_path)),
        own_modules,
        modules: foreign,
        memory,
        threads: thread_starts,
        debugger: probe!(actions, identity, Debugger),
        breakpoints: probe!(actions, identity, Breakpoints),
        patches: probe!(actions, identity, CodePatches),
        handles: probe!(actions, identity, Handles),
        vulkan: listed.and_then(|modules| vulkan_layers(wow64, &modules)),
        environment: probe!(actions, identity, Environment),
        exe_path: exe_text,
        ..facts
    }
}

/// The checks that compare addresses with the module list, and the list they
/// used. A DLL can load or unload between the two reads and then look like
/// hidden code, so a suspicious answer is asked for once more with a fresh list.
#[cfg(target_os = "windows")]
fn scan_memory(
    actions: &dyn PlatformActions,
    identity: &ProcessIdentity,
    modules: Check<Vec<ProcessModule>>,
    threads: Result<&Vec<ProcessThread>, &String>,
) -> (
    Check<MemoryScan>,
    Check<ThreadStarts>,
    Check<Vec<ProcessModule>>,
) {
    let (pid, start) = (identity.pid, identity.start_epoch_s);
    let scan = |modules: &Check<Vec<ProcessModule>>| {
        let memory = probe!(actions, identity, Memory).map(|mut scan: MemoryScan| {
            // Windows maps its own files without loading them, for resources.
            scan.unlisted_images.retain(|image| {
                image
                    .path
                    .as_deref()
                    .is_none_or(|path| verify_file_signature(path) != SignatureStatus::Microsoft)
            });
            scan
        });
        let starts = match modules {
            Ok(modules) => thread_starts(threads, modules),
            Err(error) => Err(i18n::trf(K::InfluencesModulesUnavailable, &[error])),
        };
        (memory, starts)
    };
    let (memory, starts) = scan(&modules);
    let suspicious = memory.as_ref().is_ok_and(|scan| {
        !scan.unlisted_images.is_empty()
            || scan
                .regions
                .iter()
                .any(|region| region.has_pe_header || region.inside_module.is_some())
    }) || starts
        .as_ref()
        .is_ok_and(|starts| !starts.outside.is_empty());
    if !suspicious {
        return (memory, starts, modules);
    }
    let fresh = text(actions.list_process_modules(pid, start));
    if fresh.is_err() {
        return (memory, starts, modules);
    }
    let (memory, starts) = scan(&fresh);
    (memory, starts, fresh)
}

#[cfg(target_os = "windows")]
fn thread_starts(
    threads: Result<&Vec<ProcessThread>, &String>,
    modules: &[ProcessModule],
) -> Check<ThreadStarts> {
    let threads = threads.map_err(Clone::clone)?;
    Ok(ThreadStarts {
        outside: checks::find_invalid_thread_starts(threads, modules),
        unknown: threads
            .iter()
            .filter(|thread| thread.start_address.is_none())
            .count(),
    })
}

/// Threads that start in `module`. Zero is only known when every start address
/// is.
#[cfg(target_os = "windows")]
fn origin_threads(module: &ProcessModule, threads: Option<&[ProcessThread]>) -> usize {
    let Some(threads) = threads else {
        return checks::ORIGIN_THREADS_UNKNOWN;
    };
    let count = threads
        .iter()
        .filter_map(|thread| thread.start_address)
        .filter(|start| {
            *start >= module.base_address && start - module.base_address < module.size_bytes
        })
        .count();
    if count == 0 && threads.iter().any(|thread| thread.start_address.is_none()) {
        checks::ORIGIN_THREADS_UNKNOWN
    } else {
        count
    }
}

/// The registered layers that this process has loaded. Without the Vulkan
/// loader there are none, whatever is registered.
#[cfg(target_os = "windows")]
fn vulkan_layers(wow64: bool, modules: &[ProcessModule]) -> Check<VulkanFacts> {
    let has = |name: &str| {
        modules
            .iter()
            .any(|module| module.name.eq_ignore_ascii_case(name))
    };
    if !has("vulkan-1.dll") {
        return Ok(VulkanFacts::default());
    }
    let (layers, unreadable) = text(probes::vulkan_implicit_layers(wow64))?;
    Ok(VulkanFacts {
        loaded: layers
            .into_iter()
            .filter(|layer| {
                Path::new(&layer.library)
                    .file_name()
                    .is_some_and(|file| has(&file.to_string_lossy()))
            })
            .collect(),
        unreadable,
    })
}

// ------------------------------------------------------------------- drawing

#[cfg(not(target_os = "windows"))]
pub fn show(
    _: &mut TaskManApp,
    ui: &mut egui::Ui,
    _: &mut State,
    _: &theme::Palette,
) -> Option<Jump> {
    ui.label(i18n::tr(K::ModulesReadOnly));
    None
}

/// Returns where the user asked to go.
#[cfg(target_os = "windows")]
pub fn show(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    state: &mut State,
    pal: &theme::Palette,
) -> Option<Jump> {
    let page = match &state.page {
        None => {
            if pending(ui, state.examination, pal) {
                request_examination(ui, &mut state.examination, &mut state.poll);
            }
            return None;
        }
        Some(Err(error)) => {
            ui.colored_label(pal.heat_high, error);
            return None;
        }
        Some(Ok(page)) => page,
    };
    if let Some(error) = state.stale.as_deref() {
        ui.label(egui::RichText::new(error).small().color(pal.heat_high));
    }
    let report = &page.report;
    let mut action = None;

    verdict(app, ui, page, pal);
    ui.add_space(8.0);
    if examine_card(ui, page.facts.examined, state.examination, pal) {
        request_examination(ui, &mut state.examination, &mut state.poll);
    }
    for (severity, heading) in GROUPS {
        let findings: Vec<&Finding> = report
            .findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .collect();
        if findings.is_empty() {
            continue;
        }
        let title = format!("{} ({})", i18n::tr(heading), findings.len());
        ui.add_space(8.0);
        let mut body = |ui: &mut egui::Ui| {
            for finding in &findings {
                show_finding(ui, finding, pal, &mut action);
            }
        };
        if severity == Severity::Info {
            group(ui, "info", &title, pal.text, body);
        } else {
            ui.label(egui::RichText::new(title).strong());
            body(ui);
        }
    }
    if !report.limited.is_empty() {
        ui.add_space(8.0);
        let title = format!(
            "{} ({})",
            i18n::tr(K::InfluencesGroupLimited),
            report.limited.len()
        );
        group(ui, "limited", &title, pal.warn_orange, |ui| {
            if app.is_elevated == Some(false) && !page.service {
                ui.label(egui::RichText::new(i18n::tr(K::InfluencesAdminHint)).color(pal.text_dim));
            }
            for (check, why) in &report.limited {
                value(ui, check, why, pal);
            }
        });
    }
    if !report.clean.is_empty() {
        ui.add_space(8.0);
        let title = format!(
            "{} ({})",
            i18n::tr(K::InfluencesGroupClean),
            report.clean.len()
        );
        group(ui, "clean", &title, pal.text, |ui| {
            for check in &report.clean {
                ui.label(*check);
            }
        });
    }
    if !report.waiting.is_empty() {
        ui.add_space(8.0);
        let title = format!(
            "{} ({})",
            i18n::tr(K::InfluencesGroupWaiting),
            report.waiting.len()
        );
        group(ui, "waiting", &title, pal.text, |ui| {
            for check in &report.waiting {
                ui.label(*check);
            }
        });
    }
    if let Some(parent) = &page.facts.parent {
        ui.add_space(10.0);
        ui.separator();
        let mut row = Row {
            label: i18n::tr(K::InfluencesStartedBy).to_string(),
            value: format!("{} (PID {})", parent.name, parent.pid),
            actions: vec![Action::ShowProcess {
                pid: parent.pid,
                name: parent.name.clone(),
            }],
        };
        if let Some(path) = &parent.path {
            row.actions.push(Action::OpenLocation(path.clone()));
        }
        show_row(ui, &row, pal, &mut action);
    }

    match action? {
        Action::ShowModule(base) => Some(Jump::Module(base)),
        Action::ShowProcess { pid, name } => {
            let identity = running(app, pid, &name);
            if identity.is_none() {
                app.shared.toast(i18n::tr(K::ProcessExited));
            }
            identity.map(Jump::Process)
        }
        Action::OpenLocation(path) => {
            let actions = app.actions.clone();
            app.run_shell_action(ui.ctx(), move || actions.open_file_location(&path));
            None
        }
    }
}

/// The process `pid`, if it still is the program that was found.
#[cfg(target_os = "windows")]
fn running(app: &TaskManApp, pid: u32, name: &str) -> Option<ProcessIdentity> {
    let snapshot = app.latest_snapshot()?;
    let process = snapshot.process(pid)?;
    (!process.synthetic && (name.is_empty() || process.name.eq_ignore_ascii_case(name))).then(
        || ProcessIdentity {
            pid,
            start_epoch_s: process.creation_identity(),
        },
    )
}

#[cfg(target_os = "windows")]
fn severity_color(severity: Severity, pal: &theme::Palette) -> egui::Color32 {
    match severity {
        Severity::High => pal.heat_high,
        Severity::Review => pal.warn_orange,
        Severity::Info => pal.accent,
    }
}

/// The answer to "is something wrong?", before any detail.
#[cfg(target_os = "windows")]
fn verdict(app: &TaskManApp, ui: &mut egui::Ui, page: &Page, pal: &theme::Palette) {
    let report = &page.report;
    let color = match report.worst() {
        Some(severity @ (Severity::High | Severity::Review)) => severity_color(severity, pal),
        _ if !report.limited.is_empty() || !report.waiting.is_empty() => pal.text_dim,
        _ => pal.ok_green,
    };
    card(ui, color, pal, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(report.verdict()).font(theme::font_semibold_in(ui, 15.0)),
                );
                ui.label(
                    egui::RichText::new(i18n::trf(
                        K::InfluencesVerdictCounts,
                        &[
                            &report.clean.len().to_string(),
                            &report.limited.len().to_string(),
                        ],
                    ))
                    .small()
                    .color(pal.text_dim),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(i18n::tr(K::InfluencesCopyReport)).clicked() {
                    ui.ctx().copy_text(report.to_text(&page.process));
                    app.shared.toast(i18n::tr(K::Copied));
                }
            });
        });
    });
}

#[cfg(target_os = "windows")]
fn request_examination(ui: &egui::Ui, examination: &mut Examination, poll: &mut Poll<Page>) {
    *examination = Examination::Requested;
    poll.request();
    ui.ctx().request_repaint();
}

/// What examining the process means, and the button for it. Returns whether the
/// user asked for it. The button stays enabled and in its place while the
/// examination runs, so that it keeps the keyboard focus.
#[cfg(target_os = "windows")]
fn examine_card(
    ui: &mut egui::Ui,
    examined: bool,
    examination: Examination,
    pal: &theme::Palette,
) -> bool {
    let running = examination != Examination::Idle;
    let (title, text, button) = if examined {
        (
            K::InfluencesExamineDone,
            K::InfluencesExamineDoneText,
            K::InfluencesExamineAgain,
        )
    } else {
        (
            K::InfluencesExamineTitle,
            K::InfluencesExamineText,
            K::InfluencesExamineButton,
        )
    };
    let title = if running {
        K::InfluencesCollecting
    } else {
        title
    };
    let edge = if examined { pal.stroke } else { pal.accent };
    let mut clicked = false;
    card(ui, edge, pal, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(i18n::tr(title)).strong()).wrap());
        ui.add(egui::Label::new(egui::RichText::new(i18n::tr(text)).color(pal.text_dim)).wrap());
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            clicked = ui.button(i18n::tr(button)).clicked() && !running;
            if running {
                ui.spinner();
            }
        });
    });
    clicked
}

/// The page before its first answers: the same cards and the running checks by
/// name, so that it opens at its full size instead of as a single line. Returns
/// whether the user asked for the examination.
#[cfg(target_os = "windows")]
fn pending(ui: &mut egui::Ui, examination: Examination, pal: &theme::Palette) -> bool {
    card(ui, pal.text_dim, pal, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(i18n::tr(K::InfluencesCollecting))
                        .font(theme::font_semibold_in(ui, 15.0)),
                );
                ui.spinner();
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled(false, egui::Button::new(i18n::tr(K::InfluencesCopyReport)));
            });
        });
    });
    ui.add_space(8.0);
    let clicked = examine_card(ui, false, examination, pal);
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(format!(
            "{} ({})",
            i18n::tr(K::InfluencesGroupPending),
            CHECKS.len() - EXAMINING.len()
        ))
        .strong(),
    );
    for check in CHECKS {
        if EXAMINING.contains(&check) {
            continue;
        }
        ui.add_space(4.0);
        card(ui, pal.stroke, pal, |ui| {
            ui.label(egui::RichText::new(i18n::tr(check)).color(pal.text_dim));
        });
    }
    clicked
}

/// A surface with a coloured edge on the left.
#[cfg(target_os = "windows")]
fn card(
    ui: &mut egui::Ui,
    color: egui::Color32,
    pal: &theme::Palette,
    content: impl FnOnce(&mut egui::Ui),
) {
    let shown = egui::Frame::new()
        .fill(pal.card_bg)
        .corner_radius(4.0)
        .inner_margin(egui::Margin {
            left: 14,
            right: 10,
            top: 8,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            content(ui);
        });
    let mut edge = shown.response.rect;
    edge.set_width(4.0);
    ui.painter().rect_filled(edge, 2.0, color);
}

#[cfg(target_os = "windows")]
fn group(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    color: egui::Color32,
    content: impl FnOnce(&mut egui::Ui),
) {
    egui::CollapsingHeader::new(egui::RichText::new(title).strong().color(color))
        .id_salt(("influences", id))
        .default_open(false)
        .show(ui, content);
}

#[cfg(target_os = "windows")]
fn show_finding(
    ui: &mut egui::Ui,
    finding: &Finding,
    pal: &theme::Palette,
    action: &mut Option<Action>,
) {
    ui.add_space(4.0);
    ui.push_id(&finding.key, |ui| {
        card(ui, severity_color(finding.severity, pal), pal, |ui| {
            let title =
                ui.add(egui::Label::new(egui::RichText::new(&finding.title).strong()).wrap());
            ui.add(egui::Label::new(egui::RichText::new(finding.text).color(pal.text_dim)).wrap());
            ui.add_space(2.0);
            let id = ui.scope_id().with("shown-rows");
            let shown = ui.data(|data| data.get_temp(id)).unwrap_or(Shown {
                rows: MAX_ROWS,
                refocus: false,
            });
            for (index, row) in finding.rows.iter().take(shown.rows).enumerate() {
                ui.push_id(index, |ui| show_row(ui, row, pal, action));
            }
            if finding.rows.len() > MAX_ROWS
                && let Some(shown) = more_or_less(ui, finding.rows.len(), shown, &title)
            {
                ui.data_mut(|data| data.insert_temp(id, shown));
            }
        });
    });
}

/// egui's small button is exactly as high as its text, so that a "p" touches
/// the edge. This one leaves room above and below.
#[cfg(target_os = "windows")]
fn small_button(ui: &mut egui::Ui, text: impl Into<String>) -> egui::Response {
    let height = ui.text_style_height(&egui::TextStyle::Button) + 6.0;
    ui.add(
        egui::Button::new(text.into())
            .small()
            .min_size(egui::vec2(0.0, height)),
    )
}

/// How much of a long finding is open.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
struct Shown {
    rows: usize,
    /// The next frame gives the focus to the first button. Ids depend on the
    /// widgets before them, so a button loses it when lines come or go.
    refocus: bool,
}

/// The buttons under a shortened list. Returns what to show from now on.
#[cfg(target_os = "windows")]
fn more_or_less(
    ui: &mut egui::Ui,
    total: usize,
    shown: Shown,
    title: &egui::Response,
) -> Option<Shown> {
    let hidden = total.saturating_sub(shown.rows);
    ui.horizontal(|ui| {
        let more = (hidden > 0)
            .then(|| small_button(ui, i18n::trf(K::InfluencesMore, &[&hidden.to_string()])));
        let less = (shown.rows > MAX_ROWS).then(|| small_button(ui, i18n::tr(K::InfluencesLess)));
        if shown.refocus
            && let Some(first) = more.as_ref().or(less.as_ref())
        {
            first.request_focus();
        }
        if let Some(more) = more.filter(egui::Response::clicked) {
            return Some(Shown {
                rows: shown.rows + MORE_ROWS,
                refocus: more.has_focus(),
            });
        }
        if let Some(less) = less.filter(egui::Response::clicked) {
            // The lines above go away; stay with the finding.
            title.scroll_to_me(None);
            return Some(Shown {
                rows: MAX_ROWS,
                refocus: less.has_focus(),
            });
        }
        shown.refocus.then_some(Shown {
            refocus: false,
            ..shown
        })
    })
    .inner
}

/// A value the keyboard cursor of the page can reach and copy.
#[cfg(target_os = "windows")]
fn value(ui: &mut egui::Ui, label: &str, text: &str, pal: &theme::Palette) {
    ui.horizontal_wrapped(|ui| {
        if !label.is_empty() {
            ui.label(egui::RichText::new(format!("{label}:")).color(pal.text_dim));
        }
        let response = ui.add(egui::Label::new(text).wrap());
        crate::tabs::details::keyboard_value(ui, &response, label, text);
    });
}

#[cfg(target_os = "windows")]
fn show_row(ui: &mut egui::Ui, row: &Row, pal: &theme::Palette, action: &mut Option<Action>) {
    value(ui, &row.label, &row.value, pal);
    if row.actions.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        for choice in &row.actions {
            let label = i18n::tr(match choice {
                Action::ShowModule(_) => K::InfluencesActionModule,
                Action::ShowProcess { .. } => K::InfluencesActionProcess,
                Action::OpenLocation(_) => K::OpenFileLocation,
            });
            if small_button(ui, label).clicked() {
                *action = Some(choice.clone());
            }
        }
    });
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    fn module(base: u64) -> ProcessModule {
        ProcessModule {
            name: "a.dll".into(),
            path: r"C:\a.dll".into(),
            base_address: base,
            size_bytes: 0x100,
        }
    }

    /// The whole pass over a real process: every check must come to an answer.
    #[test]
    fn a_pass_over_this_process_answers_every_check() {
        let actions = tm_platform::win::create_actions();
        let identity = ProcessIdentity {
            pid: std::process::id(),
            start_epoch_s: None,
        };
        let facts = collect(&actions, &identity, "test.exe", None, Facts::none(), true);
        assert!(!facts.exe_path.is_empty(), "taken from the module list");
        let report = influence_report::build(&facts);
        for (check, result) in [
            ("modules", facts.modules.err()),
            ("memory", facts.memory.err()),
            ("debugger", facts.debugger.err()),
            ("patches", facts.patches.err()),
            ("environment", facts.environment.err()),
        ] {
            assert_eq!(result, None, "{check}");
        }
        assert!(
            report
                .findings
                .iter()
                .all(|finding| finding.severity != Severity::High),
            "{:#?}",
            report.findings
        );
    }

    /// The automatic pass must not open the process: anti-cheat software takes
    /// that for a cheat. It keeps what an earlier examination found.
    #[test]
    fn only_a_click_opens_the_process() {
        struct HandsOff;
        impl PlatformActions for HandsOff {
            fn list_process_threads(
                &self,
                _: u32,
                _: Option<i64>,
            ) -> Result<tm_platform::actions::ProcessThreads, tm_core::TmError> {
                panic!("opened the threads");
            }
            fn list_process_modules(
                &self,
                _: u32,
                _: Option<i64>,
            ) -> Result<Vec<ProcessModule>, tm_core::TmError> {
                panic!("read the module list");
            }
            fn process_influence(
                &self,
                _: u32,
                _: Option<i64>,
                probe: InfluenceProbe,
            ) -> Result<InfluenceAnswer, tm_core::TmError> {
                panic!("ran {probe:?}");
            }
        }
        let identity = ProcessIdentity {
            pid: std::process::id(),
            start_epoch_s: None,
        };
        let facts = collect(&HandsOff, &identity, "a.exe", None, Facts::none(), false);
        let report = influence_report::build(&facts);
        assert_eq!(report.waiting, EXAMINING.map(i18n::tr));

        let examined = Facts {
            examined: true,
            memory: Ok(MemoryScan {
                truncated: true,
                ..Default::default()
            }),
            ..facts
        };
        let facts = collect(&HandsOff, &identity, "a.exe", None, examined, false);
        assert!(facts.examined && facts.memory.is_ok_and(|scan| scan.truncated));
    }

    /// One press of the button is one examination, and the focus stays on it.
    #[test]
    fn the_examination_starts_from_the_keyboard() {
        use egui::Key::{Enter, Tab};
        let ctx = egui::Context::default();
        let frame = |key: Option<egui::Key>, examined, examination| {
            let input = egui::RawInput {
                events: key
                    .map(|key| egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    })
                    .into_iter()
                    .collect(),
                ..Default::default()
            };
            let mut clicked = false;
            let output = ctx.run_ui(input, |ui| {
                clicked = examine_card(ui, examined, examination, &theme::DARK);
            });
            output.drop_without_applying_deltas();
            clicked
        };
        assert!(!frame(None, false, Examination::Idle));
        assert!(!frame(Some(Tab), false, Examination::Idle));
        assert!(frame(Some(Enter), false, Examination::Idle));
        assert!(!frame(Some(Enter), false, Examination::Running));
        assert!(!frame(None, true, Examination::Idle));
        assert!(frame(Some(Enter), true, Examination::Idle));
    }

    #[test]
    fn a_refused_module_list_refuses_what_depends_on_it() {
        let actions = tm_platform::win::create_actions();
        let identity = ProcessIdentity {
            pid: std::process::id(),
            start_epoch_s: None,
        };
        let refused = Err("denied".to_string());
        let (_, starts, _) = scan_memory(&actions, &identity, refused, Ok(&Vec::new()));
        assert!(starts.is_err_and(|error| error.contains("denied")));
    }

    #[test]
    fn no_own_threads_needs_every_start_address() {
        assert_eq!(
            origin_threads(&module(0x1000), None),
            checks::ORIGIN_THREADS_UNKNOWN
        );
        assert_eq!(origin_threads(&module(0x1000), Some(&[])), 0);
    }

    /// Draw one finding and hand the page these keys, one per frame.
    fn press(keys: &[egui::Key]) -> Option<Action> {
        let ctx = egui::Context::default();
        let finding = Finding {
            key: "module-1000".into(),
            severity: Severity::Review,
            title: "Foreign module".into(),
            text: "What it means",
            rows: vec![Row {
                label: "Path".into(),
                value: r"C:\a.dll".into(),
                actions: vec![
                    Action::ShowModule(0x1000),
                    Action::OpenLocation(r"C:\a.dll".into()),
                ],
            }],
        };
        let mut action = None;
        let idle = egui::RawInput::default();
        let inputs = keys.iter().map(|key| egui::RawInput {
            events: vec![egui::Event::Key {
                key: *key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        });
        for input in std::iter::once(idle).chain(inputs) {
            let output = ctx.run_ui(input, |ui| {
                crate::tabs::details::begin_values(ui.ctx(), egui::Id::unique("influences-test"));
                show_finding(ui, &finding, &theme::DARK, &mut action);
            });
            assert!(!output.shapes.is_empty());
            output.drop_without_applying_deltas();
        }
        action
    }

    /// The evidence is the first Tab stop (Ctrl+C copies it), its buttons
    /// follow.
    #[test]
    fn findings_work_from_the_keyboard() {
        use egui::Key::{Enter, Tab};
        assert_eq!(press(&[Tab, Tab, Enter]), Some(Action::ShowModule(0x1000)));
        assert_eq!(
            press(&[Tab, Tab, Tab, Enter]),
            Some(Action::OpenLocation(r"C:\a.dll".into()))
        );
        assert_eq!(press(&[Tab, Enter]), None);
    }

    /// Regression: descenders touched the lower edge of the small buttons.
    #[test]
    fn small_buttons_leave_room_around_their_text() {
        let output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
            let text = ui.text_style_height(&egui::TextStyle::Button);
            let button = small_button(ui, "Open path").rect.height();
            assert!(button >= text + 6.0, "{button} for a text of {text}");
        });
        output.drop_without_applying_deltas();
    }

    /// "And x more" opens the rest, and closes it again, without the mouse.
    #[test]
    fn a_long_finding_opens_and_closes_from_the_keyboard() {
        use egui::Key::{Enter, Tab};
        let ctx = egui::Context::default();
        let finding = |rows: usize| Finding {
            key: "threads".into(),
            severity: Severity::Review,
            title: "Threads".into(),
            text: "What it means",
            rows: (0..rows)
                .map(|row| Row {
                    label: String::new(),
                    value: format!("row-{row}."),
                    actions: Vec::new(),
                })
                .collect(),
        };
        let frame = |key: Option<egui::Key>, rows: usize| {
            let input = egui::RawInput {
                events: key
                    .map(|key| egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    })
                    .into_iter()
                    .collect(),
                ..Default::default()
            };
            let finding = finding(rows);
            let mut height = 0.0;
            let output = ctx.run_ui(input, |ui| {
                crate::tabs::details::begin_values(ui.ctx(), egui::Id::unique("influences-more"));
                show_finding(ui, &finding, &theme::DARK, &mut None);
                height = ui.min_rect().height();
            });
            output.drop_without_applying_deltas();
            height
        };
        for rows in [MAX_ROWS + 5, MAX_ROWS + MORE_ROWS + 5] {
            let short = frame(None, rows);
            // All lines are one Tab stop; the button follows.
            frame(Some(Tab), rows);
            frame(Some(Tab), rows);
            let mut last = short;
            for _ in 0..(rows - MAX_ROWS).div_ceil(MORE_ROWS) {
                frame(Some(Enter), rows);
                let height = frame(None, rows);
                assert!(height > last, "{rows} lines: nothing opened");
                last = height;
            }
            // The button that opened the last lines now closes them.
            frame(Some(Enter), rows);
            assert_eq!(frame(None, rows), short, "{rows} lines");
            frame(Some(Enter), rows);
            assert!(frame(None, rows) > short, "the focus stayed on the button");
            ctx.memory_mut(|memory| *memory = egui::Memory::default());
        }
    }
}
