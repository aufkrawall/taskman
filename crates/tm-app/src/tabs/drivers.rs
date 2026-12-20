//! Kernel Drivers Monitor tab (SCM `SERVICE_DRIVER` + `SystemModuleInformation`):
//! lists ALL registered drivers (running and stopped) plus loaded core kernel
//! modules, with status, startup type, Authenticode verification, resizable
//! persistent columns, and Start/Stop/Restart/Explorer/Properties actions.

use eframe::egui;
use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};
use tm_core::i18n::{self, K};
use tm_core::model::ServiceStatus;
use tm_platform::actions::{DriverSignatureStatus, KernelDriver, ServiceAction};

use crate::app::TaskManApp;
use crate::icons::Icon;
use crate::tabs::inspector::{self, Poll};
use crate::tabs::services::{service_status_rank, status_label};
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, TmColumn};

const TABLE_ID: &str = "kernel_drivers";
const REFRESH_FLOOR: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Running,
    Stopped,
    Microsoft,
    Signed,
    Unsigned,
}

pub struct State {
    poll: Poll<Vec<KernelDriver>>,
    rows: Option<Result<Vec<KernelDriver>, String>>,
    stale: Option<String>,
    filter: Filter,
    sort: tablekit::SortState,
    selected: Option<String>,
    /// Raised by a worker thread when a driver Start/Stop/Restart has FINISHED
    /// (`control_service` blocks until the target state is reached). A refresh
    /// requested beside the job instead of behind it samples the old state.
    action_done: Arc<AtomicBool>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            poll: Poll::default(),
            rows: None,
            stale: None,
            filter: Filter::All,
            sort: tablekit::SortState::new(0, true),
            selected: None,
            action_done: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl State {
    pub fn request_refresh(&mut self) {
        self.poll.request();
    }

    /// The flag a worker raises once a driver control action has completed
    /// (successfully or not — either way the list may have changed). It is
    /// folded into a refresh request by [`State::absorb_completed_actions`].
    pub fn action_done_signal(&self) -> Arc<AtomicBool> {
        self.action_done.clone()
    }

    /// Turn a completed control action into one refresh request. The flag
    /// survives until the tab is next shown, so an action that finishes while
    /// another page is open still refreshes the list on return.
    fn absorb_completed_actions(&mut self) {
        if self.action_done.swap(false, AtomicOrdering::AcqRel) {
            self.poll.request();
        }
    }

    /// Display name of a driver's service, for dialogs that only know the
    /// service name.
    pub fn display_name_of(&self, service_name: &str) -> Option<String> {
        let Some(Ok(list)) = &self.rows else {
            return None;
        };
        list.iter()
            .find(|d| !d.service_name.is_empty() && d.service_name == service_name)
            .map(|d| d.name.clone())
    }
}

/// Start `service` on the executor and ask the Drivers tab to refresh once the
/// start has completed.
fn start_driver(app: &mut TaskManApp, ctx: &egui::Context, service: String) {
    let actions = app.actions.clone();
    let done = app.drivers.action_done_signal();
    app.run_shell_action(ctx, move || {
        let result = actions.control_service(&service, ServiceAction::Start);
        done.store(true, AtomicOrdering::Release);
        result
    });
}

fn driver_key(d: &KernelDriver) -> String {
    if !d.service_name.is_empty() {
        format!("svc:{}", d.service_name)
    } else {
        format!("mod:{}:{}", d.name, d.path)
    }
}

fn columns() -> Vec<TmColumn> {
    vec![
        TmColumn::text("name", i18n::tr(K::ColName), 220.0),
        TmColumn::text("status", i18n::tr(K::ColStatus), 95.0),
        TmColumn::text("startup", i18n::tr(K::ColStartupType), 90.0),
        TmColumn::text("description", i18n::tr(K::ColDescription), 220.0),
        TmColumn::text("publisher", i18n::tr(K::ColPublisher), 165.0),
        TmColumn::text("signature", i18n::tr(K::ColSignature), 95.0),
        TmColumn::text("base", i18n::tr(K::ColBaseAddress), 135.0),
        TmColumn::text("path", i18n::tr(K::ColDriverPath), 300.0),
    ]
}

fn sig_label(sig: DriverSignatureStatus) -> &'static str {
    match sig {
        DriverSignatureStatus::Microsoft => i18n::tr(K::SigMicrosoft),
        DriverSignatureStatus::Signed => i18n::tr(K::SigSigned),
        DriverSignatureStatus::Unsigned => i18n::tr(K::SigUnsigned),
        DriverSignatureStatus::Unknown => i18n::tr(K::SigUnknown),
    }
}

fn sig_color(sig: DriverSignatureStatus, pal: &theme::Palette) -> egui::Color32 {
    match sig {
        DriverSignatureStatus::Microsoft => egui::Color32::from_rgb(90, 210, 120),
        DriverSignatureStatus::Signed => egui::Color32::from_rgb(100, 180, 255),
        DriverSignatureStatus::Unsigned => pal.heat_high,
        DriverSignatureStatus::Unknown => pal.text_dim,
    }
}

fn status_color(status: ServiceStatus, pal: &theme::Palette) -> egui::Color32 {
    match status {
        ServiceStatus::Running => egui::Color32::from_rgb(90, 210, 120),
        ServiceStatus::Stopped => pal.text_dim,
        _ => egui::Color32::from_rgb(235, 185, 70),
    }
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let ctx = ui.ctx().clone();

    if !app.actions.supports_kernel_drivers() {
        ui.centered_and_justified(|ui| {
            ui.label(i18n::tr(K::ModuleThreadsUnavailable));
        });
        return;
    }

    if let Some(res) = app.drivers.poll.take() {
        inspector::merge(&mut app.drivers.rows, &mut app.drivers.stale, res);
    }
    app.drivers.absorb_completed_actions();

    let now = Instant::now();
    let every = inspector::page_interval(app.shared.settings.update_speed, REFRESH_FLOOR);
    if app.drivers.poll.due(now, every) {
        let actions = app.actions.clone();
        app.drivers.poll.start(&ctx, "tm-kernel-drivers", move || {
            actions.list_kernel_drivers().map_err(|e| e.to_string())
        });
    }

    let selected_driver = app.drivers.selected.as_ref().and_then(|sel_key| {
        app.drivers
            .rows
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|list| list.iter().find(|d| driver_key(d) == *sel_key).cloned())
    });
    let can_control_svc = app.actions.capabilities().services_control;

    crate::app_ui::tab_header(
        app,
        ui,
        &pal,
        |app, ui| {
            if let Some(drv) = &selected_driver {
                let is_scm = !drv.service_name.is_empty();
                let is_running = drv.status == ServiceStatus::Running;
                let is_stopped = drv.status == ServiceStatus::Stopped;
                if is_scm && can_control_svc {
                    if crate::app_ui::header_cmd_button(
                        ui,
                        &pal,
                        Icon::Play,
                        i18n::tr(K::StartService),
                        is_stopped,
                    ) {
                        start_driver(app, ui.ctx(), drv.service_name.clone());
                    }
                    if crate::app_ui::header_cmd_button_why(
                        ui,
                        &pal,
                        Icon::StopSquare,
                        i18n::tr(K::StopService),
                        is_running && drv.can_stop,
                        (!drv.can_stop)
                            .then_some("This driver does not accept SERVICE_CONTROL_STOP requests"),
                    ) {
                        app.pending_service_control =
                            Some((drv.service_name.clone(), ServiceAction::Stop));
                    }
                    crate::app_ui::vsep(ui, &pal);
                }
                if crate::app_ui::header_cmd_button(
                    ui,
                    &pal,
                    Icon::OpenExternal,
                    i18n::tr(K::OpenFileLocation),
                    !drv.path.is_empty(),
                ) {
                    let actions = app.actions.clone();
                    let path = drv.path.clone();
                    app.run_shell_action(ui.ctx(), move || actions.open_file_location(&path));
                }
                if crate::app_ui::header_cmd_button(
                    ui,
                    &pal,
                    Icon::Properties,
                    i18n::tr(K::Properties),
                    !drv.path.is_empty(),
                ) {
                    let actions = app.actions.clone();
                    let path = drv.path.clone();
                    app.run_shell_action(ui.ctx(), move || actions.open_properties(&path));
                }
            }
        },
        |app, ui| {
            if menu::item(ui, i18n::tr(K::RefreshNow)).clicked() {
                app.drivers.request_refresh();
                ui.close();
            }
        },
    );

    let Some(res) = &app.drivers.rows else {
        ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
        return;
    };
    let list = match res {
        Ok(list) => list,
        Err(err) => {
            ui.centered_and_justified(|ui| ui.colored_label(pal.heat_high, err));
            return;
        }
    };

    let total_count = list.len();
    let running_count = list
        .iter()
        .filter(|d| d.status == ServiceStatus::Running)
        .count();
    let stopped_count = list
        .iter()
        .filter(|d| d.status == ServiceStatus::Stopped)
        .count();
    let ms_count = list
        .iter()
        .filter(|d| d.signature == DriverSignatureStatus::Microsoft)
        .count();
    let signed_count = list
        .iter()
        .filter(|d| d.signature == DriverSignatureStatus::Signed)
        .count();
    let unsigned_count = list
        .iter()
        .filter(|d| d.signature == DriverSignatureStatus::Unsigned)
        .count();

    ui.horizontal_wrapped(|ui| {
        ui.add_space(10.0);
        for (f, label) in [
            (
                Filter::All,
                format!("{} ({total_count})", i18n::tr(K::FilterAll)),
            ),
            (Filter::Running, format!("Running ({running_count})")),
            (Filter::Stopped, format!("Stopped ({stopped_count})")),
            (
                Filter::Microsoft,
                format!("{} ({ms_count})", i18n::tr(K::FilterMicrosoft)),
            ),
            (
                Filter::Signed,
                format!("{} ({signed_count})", i18n::tr(K::FilterSigned)),
            ),
            (
                Filter::Unsigned,
                format!("{} ({unsigned_count})", i18n::tr(K::FilterUnsigned)),
            ),
        ] {
            if ui
                .selectable_label(app.drivers.filter == f, label)
                .clicked()
            {
                app.drivers.filter = f;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(10.0);
            ui.label(
                egui::RichText::new(i18n::trf(
                    K::DriversSummary,
                    &[
                        &total_count.to_string(),
                        &ms_count.to_string(),
                        &signed_count.to_string(),
                        &unsigned_count.to_string(),
                    ],
                ))
                .size(11.5)
                .color(pal.text_dim),
            );
        });
    });
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(i18n::tr(K::DriversAntiCheatHint))
                .size(11.0)
                .color(pal.text_dim),
        );
    });
    ui.add_space(4.0);

    let lang = i18n::lang();
    let q = crate::search::Query::new(&app.search);
    let mut rows: Vec<&KernelDriver> = list
        .iter()
        .filter(|d| {
            let filter_ok = match app.drivers.filter {
                Filter::All => true,
                Filter::Running => d.status == ServiceStatus::Running,
                Filter::Stopped => d.status == ServiceStatus::Stopped,
                Filter::Microsoft => d.signature == DriverSignatureStatus::Microsoft,
                Filter::Signed => d.signature == DriverSignatureStatus::Signed,
                Filter::Unsigned => d.signature == DriverSignatureStatus::Unsigned,
            };
            if !filter_ok {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            q.matches_any([
                d.name.as_str(),
                d.service_name.as_str(),
                status_label(lang, d.status),
                // Also match the English label so keyword search works in both
                // languages regardless of the active UI language.
                status_label(i18n::Lang::En, d.status),
                d.startup_type.as_str(),
                d.description.as_str(),
                d.publisher.as_str(),
                d.path.as_str(),
                sig_label(d.signature),
            ])
        })
        .collect();

    let sort = app.drivers.sort;
    rows.sort_by(|a, b| {
        let ord = match sort.column {
            0 => a
                .name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase()),
            1 => service_status_rank(a.status).cmp(&service_status_rank(b.status)),
            2 => a.startup_type.cmp(&b.startup_type),
            3 => a
                .description
                .to_ascii_lowercase()
                .cmp(&b.description.to_ascii_lowercase()),
            4 => a
                .publisher
                .to_ascii_lowercase()
                .cmp(&b.publisher.to_ascii_lowercase()),
            5 => a.signature.cmp(&b.signature),
            6 => a.base_address.cmp(&b.base_address),
            7 => a
                .path
                .to_ascii_lowercase()
                .cmp(&b.path.to_ascii_lowercase()),
            _ => Ordering::Equal,
        };
        let ord = if sort.ascending { ord } else { ord.reverse() };
        ord.then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });

    // Use `app.make_table` + `app.persist_table` so column resizing, reordering,
    // double-click auto-fit and persisted widths work identically to Services.
    let mut table = app
        .make_table(TABLE_ID, columns())
        .with_row_height(tablekit::ROW_H_DENSE);
    if tablekit::auto_fit_wanted(ui) {
        let mut fit: Vec<f32> = table
            .cols
            .iter()
            .map(|c| tablekit::text_width(ui, c.label, tablekit::FONT_HDR_LABEL) + 28.0)
            .collect();
        for d in &rows {
            let base_str = if d.base_address == 0 {
                "—".to_string()
            } else {
                format!("0x{:016X}", d.base_address)
            };
            let values = [
                d.name.as_str(),
                status_label(lang, d.status),
                d.startup_type.as_str(),
                d.description.as_str(),
                d.publisher.as_str(),
                sig_label(d.signature),
                base_str.as_str(),
                d.path.as_str(),
            ];
            for (i, v) in values.iter().enumerate() {
                fit[i] = fit[i].max(tablekit::text_width(ui, v, tablekit::FONT_ROW) + 22.0);
            }
        }
        table.apply_auto_fit(fit);
    }

    let avail = tablekit::table_avail(ui);

    let mut open_loc: Option<String> = None;
    let mut open_props: Option<String> = None;
    let mut svc_action: Option<(String, ServiceAction)> = None;

    let clicked = tablekit::scrolled_rows(
        TABLE_ID,
        ui,
        &pal,
        &mut table,
        avail,
        Some((sort.column, sort.ascending)),
        None,
        rows.len(),
        (!q.is_empty()).then_some(i18n::tr(K::NoMatches)),
        None,
        None,
        |ui, table, _avail, _content_w, range| {
            for ri in range {
                let d = rows[ri];
                let row_key = driver_key(d);
                let selected = app.drivers.selected.as_deref() == Some(row_key.as_str());
                let (rect, resp) = table.row(ui, &pal, selected, &row_key);

                if d.signature == DriverSignatureStatus::Unsigned && !selected {
                    ui.painter().rect_filled(
                        rect,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(190, 50, 50, 38),
                    );
                }

                let name_trunc = table.text_cell(ui, rect, 0, &d.name, &pal, d.is_core);
                let status_cell = table.col_rect(1, rect);
                ui.painter_at(status_cell).text(
                    egui::pos2(status_cell.left() + 8.0, status_cell.center().y),
                    egui::Align2::LEFT_CENTER,
                    status_label(lang, d.status),
                    egui::FontId::proportional(tablekit::FONT_ROW),
                    status_color(d.status, &pal),
                );
                table.text_cell(ui, rect, 2, &d.startup_type, &pal, false);
                let desc_trunc = table.text_cell(
                    ui,
                    rect,
                    3,
                    if d.description.is_empty() {
                        "—"
                    } else {
                        &d.description
                    },
                    &pal,
                    d.description.is_empty(),
                );
                let pub_trunc = table.text_cell(
                    ui,
                    rect,
                    4,
                    if d.publisher.is_empty() {
                        "—"
                    } else {
                        &d.publisher
                    },
                    &pal,
                    d.publisher.is_empty(),
                );
                let sig_cell = table.col_rect(5, rect);
                ui.painter_at(sig_cell).text(
                    egui::pos2(sig_cell.left() + 8.0, sig_cell.center().y),
                    egui::Align2::LEFT_CENTER,
                    sig_label(d.signature),
                    egui::FontId::proportional(tablekit::FONT_ROW),
                    sig_color(d.signature, &pal),
                );
                let base_str = if d.base_address == 0 {
                    "—".to_string()
                } else {
                    format!("0x{:016X}", d.base_address)
                };
                table.text_cell(ui, rect, 6, &base_str, &pal, true);
                let path_trunc = table.text_cell(ui, rect, 7, &d.path, &pal, true);

                let pointer = ui.ctx().pointer_latest_pos();
                let over =
                    |col: usize| pointer.is_some_and(|p| table.col_rect(col, rect).contains(p));
                let tip = if name_trunc && over(0) {
                    Some(d.name.as_str())
                } else if desc_trunc && over(3) {
                    Some(d.description.as_str())
                } else if pub_trunc && over(4) {
                    Some(d.publisher.as_str())
                } else if d.base_address == 0 && over(6) {
                    Some(
                        "Hidden by Windows KASLR without administrator privileges (or driver not currently loaded)",
                    )
                } else if path_trunc && over(7) {
                    Some(d.path.as_str())
                } else {
                    None
                };
                let resp = match tip {
                    Some(t) => resp.on_hover_text(t),
                    None => resp,
                };

                if resp.clicked() || resp.secondary_clicked() {
                    app.drivers.selected = Some(row_key);
                }

                let path = d.path.clone();
                let svc_name = d.service_name.clone();
                let is_running = d.status == ServiceStatus::Running;
                let is_stopped = d.status == ServiceStatus::Stopped;
                let can_stop = d.can_stop;
                let copy_line = format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    d.name,
                    status_label(lang, d.status),
                    d.startup_type,
                    d.description,
                    d.publisher,
                    sig_label(d.signature),
                    base_str,
                    d.path
                );

                menu::context_menu(&resp, |ui| {
                    if !svc_name.is_empty() && can_control_svc {
                        if is_stopped && menu::item(ui, i18n::tr(K::StartService)).clicked() {
                            svc_action = Some((svc_name.clone(), ServiceAction::Start));
                            ui.close();
                        }
                        if is_running
                            && can_stop
                            && menu::item(ui, i18n::tr(K::StopService)).clicked()
                        {
                            svc_action = Some((svc_name.clone(), ServiceAction::Stop));
                            ui.close();
                        }
                        if is_running
                            && can_stop
                            && menu::item(ui, i18n::tr(K::RestartService)).clicked()
                        {
                            svc_action = Some((svc_name.clone(), ServiceAction::Restart));
                            ui.close();
                        }
                        menu::separator(ui);
                    }
                    if !path.is_empty() {
                        if menu::item(ui, i18n::tr(K::OpenFileLocation)).clicked() {
                            open_loc = Some(path.clone());
                            ui.close();
                        }
                        if menu::item(ui, i18n::tr(K::Properties)).clicked() {
                            open_props = Some(path.clone());
                            ui.close();
                        }
                        menu::separator(ui);
                    }
                    if menu::item(ui, i18n::tr(K::Copy)).clicked() {
                        ui.ctx().copy_text(copy_line.clone());
                        ui.close();
                    }
                    if !path.is_empty() && menu::item(ui, i18n::tr(K::ColDriverPath)).clicked() {
                        ui.ctx().copy_text(path.clone());
                        ui.close();
                    }
                });
            }
        },
    );

    if let Some(col) = clicked {
        if app.drivers.sort.column == col {
            app.drivers.sort.ascending = !app.drivers.sort.ascending;
        } else {
            app.drivers.sort = tablekit::SortState::new(col, true);
        }
    }
    app.persist_table(&table);

    if let Some((svc, action)) = svc_action {
        match action {
            ServiceAction::Stop | ServiceAction::Restart => {
                app.pending_service_control = Some((svc, action));
            }
            ServiceAction::Start => start_driver(app, &ctx, svc),
        }
    }
    if let Some(p) = open_loc {
        let actions = app.actions.clone();
        app.run_shell_action(&ctx, move || actions.open_file_location(&p));
    }
    if let Some(p) = open_props {
        let actions = app.actions.clone();
        app.run_shell_action(&ctx, move || actions.open_properties(&p));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drv(status: ServiceStatus) -> KernelDriver {
        KernelDriver {
            name: String::new(),
            service_name: String::new(),
            status,
            startup_type: String::new(),
            can_stop: false,
            base_address: 0,
            path: String::new(),
            description: String::new(),
            publisher: String::new(),
            signature: DriverSignatureStatus::Unknown,
            is_core: false,
        }
    }

    /// Run one (empty) driver query to completion so the poll counts as
    /// started and no longer reports itself due.
    fn settle(state: &mut State) {
        let ctx = egui::Context::default();
        state.poll.start(&ctx, "tm-test-drivers", || Ok(Vec::new()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.poll.busy() {
            assert!(Instant::now() < deadline, "driver query never finished");
            std::thread::yield_now();
        }
        assert!(state.poll.take().is_some());
    }

    #[test]
    fn a_finished_control_action_requests_exactly_one_refresh() {
        let mut state = State::default();
        settle(&mut state);
        let now = Instant::now();
        assert!(!state.poll.due(now, None), "nothing pending after a query");

        // Nothing has completed yet: absorbing must not invent a request. A
        // refresh requested beside the job (not behind it) would sample the
        // state from before the action — that is what this signal replaces.
        state.absorb_completed_actions();
        assert!(!state.poll.due(now, None));

        state
            .action_done_signal()
            .store(true, AtomicOrdering::Release);
        state.absorb_completed_actions();
        assert!(
            state.poll.due(now, None),
            "a completed action refreshes even while updates are paused"
        );

        // The request is answered by one query; the flag is not sticky.
        settle(&mut state);
        state.absorb_completed_actions();
        assert!(!state.poll.due(Instant::now(), None));
    }

    #[test]
    fn display_name_of_resolves_only_service_backed_drivers() {
        let mut state = State::default();
        assert_eq!(state.display_name_of("acpi"), None, "no list yet");
        let mut svc = drv(ServiceStatus::Running);
        svc.name = "Microsoft ACPI Driver".into();
        svc.service_name = "ACPI".into();
        let mut module = drv(ServiceStatus::Running);
        module.name = "ntoskrnl.exe".into();
        state.rows = Some(Ok(vec![svc, module]));
        assert_eq!(
            state.display_name_of("ACPI").as_deref(),
            Some("Microsoft ACPI Driver")
        );
        assert_eq!(state.display_name_of(""), None, "modules have no service");
        assert_eq!(state.display_name_of("missing"), None);
    }

    #[test]
    fn status_sort_uses_lifecycle_rank() {
        // Pinned order, shared with the Services tab via service_status_rank:
        // Running < StartPending < ContinuePending < PausePending < Paused
        // < StopPending < Stopped < Unknown. (This intentionally replaces the
        // previous alphabetical-by-English-label order.)
        let mut rows = [
            drv(ServiceStatus::Unknown),
            drv(ServiceStatus::Stopped),
            drv(ServiceStatus::Running),
            drv(ServiceStatus::Paused),
        ];
        rows.sort_by_key(|d| service_status_rank(d.status));
        let order: Vec<ServiceStatus> = rows.iter().map(|d| d.status).collect();
        assert_eq!(
            order,
            vec![
                ServiceStatus::Running,
                ServiceStatus::Paused,
                ServiceStatus::Stopped,
                ServiceStatus::Unknown,
            ]
        );
    }
}
