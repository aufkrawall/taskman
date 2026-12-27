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
use tm_platform::actions::{DriverSignatureStatus, KernelDriver, KernelDriverList, ServiceAction};

use crate::app::TaskManApp;
use crate::icons::Icon;
use crate::search::{self, Query};
use crate::tabs::inspector::{self, Poll};
use crate::tabs::services::{service_status_rank, status_label};
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, TmColumn};

/// Must equal `Tab::Drivers.key()`: the table takes keyboard focus under this
/// id, and Tab, F6 and list navigation look for it under the tab's key.
const TABLE_ID: &str = "drivers";
/// The columns' ids in their logical order; the saved sort refers to them.
pub(crate) const COLUMN_IDS: [&str; 8] = [
    "name",
    "status",
    "startup",
    "description",
    "publisher",
    "signature",
    "base",
    "path",
];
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

#[derive(Default)]
struct ViewCache {
    generation: u64,
    counts: [usize; 6],
    counts_gen: Option<u64>,
    key: Option<(u64, Filter, String, tablekit::SortState, i18n::Lang)>,
    indices: Vec<usize>,
}

pub struct State {
    poll: Poll<KernelDriverList>,
    rows: Option<Result<KernelDriverList, String>>,
    stale: Option<String>,
    filter: Filter,
    sort: tablekit::SortState,
    selected: Option<String>,
    /// Raised by a worker thread when a driver Start/Stop/Restart has FINISHED
    /// (`control_service` blocks until the target state is reached). A refresh
    /// requested beside the job instead of behind it samples the old state.
    action_done: Arc<AtomicBool>,
    view: ViewCache,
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
            view: ViewCache::default(),
        }
    }
}

impl State {
    /// `sort` is the saved sort order, if there is one.
    pub fn new(sort: Option<tablekit::SortState>) -> Self {
        let default = Self::default();
        Self {
            sort: sort.unwrap_or(default.sort),
            ..default
        }
    }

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

    /// Enter in the global search box: keep the selection when it is on screen,
    /// else take the first row the table shows, and scroll to it.
    pub fn commit_search(&mut self, ctx: &egui::Context, q: &Query) {
        let Some(Ok(list)) = &self.rows else {
            return;
        };
        let rows = display_rows(&list.drivers, self.filter, q, self.sort, i18n::lang());
        let kept = self
            .selected
            .clone()
            .filter(|key| rows.iter().any(|d| driver_key(d) == *key));
        let Some(key) = kept.or_else(|| rows.first().map(|d| driver_key(d))) else {
            return;
        };
        self.selected = Some(key);
        self.scroll_to_selection(ctx);
    }

    pub fn scroll_to_selection(&self, ctx: &egui::Context) {
        if let Some(key) = &self.selected {
            tablekit::request_row_scroll(ctx, TABLE_ID, tablekit::stable_key(key));
        }
    }

    /// Display name of a driver's service, for dialogs that only know the
    /// service name.
    pub fn display_name_of(&self, service_name: &str) -> Option<String> {
        let Some(Ok(list)) = &self.rows else {
            return None;
        };
        list.drivers
            .iter()
            .find(|d| !d.service_name.is_empty() && d.service_name == service_name)
            .map(|d| d.name.clone())
    }
}

/// Start `service` through the shared service-control path so it serializes
/// with other service actions, toasts completion/errors consistently, and
/// signals the Drivers tab to refresh once the start finishes.
fn start_driver(app: &mut TaskManApp, ctx: &egui::Context, service: String) {
    crate::tabs::services::dispatch_control(app, ctx, service, ServiceAction::Start);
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

fn sig_color(sig: DriverSignatureStatus, pal: &theme::Palette, dark: bool) -> egui::Color32 {
    match sig {
        DriverSignatureStatus::Microsoft => pal.ok_green,
        DriverSignatureStatus::Signed => {
            if dark {
                pal.accent
            } else {
                egui::Color32::from_rgb(0x00, 0x67, 0xc0)
            }
        }
        DriverSignatureStatus::Unsigned => {
            if dark {
                egui::Color32::from_rgb(0xff, 0x6b, 0x6b)
            } else {
                egui::Color32::from_rgb(0xc4, 0x2b, 0x1c)
            }
        }
        DriverSignatureStatus::Unknown => pal.text_dim,
    }
}

fn status_color(status: ServiceStatus, pal: &theme::Palette, dark: bool) -> egui::Color32 {
    match status {
        ServiceStatus::Running => pal.ok_green,
        ServiceStatus::Stopped => pal.text_dim,
        _ => {
            if dark {
                pal.warn_orange
            } else {
                egui::Color32::from_rgb(0x9a, 0x5b, 0x00)
            }
        }
    }
}

/// Indices into `list` for the rows the table shows, in display order.
fn display_row_indices(
    list: &[KernelDriver],
    filter: Filter,
    q: &Query,
    sort: tablekit::SortState,
    lang: i18n::Lang,
) -> Vec<usize> {
    let mut rows: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            let filter_ok = match filter {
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
        .map(|(i, _)| i)
        .collect();

    rows.sort_by(|&ia, &ib| {
        let a = &list[ia];
        let b = &list[ib];
        let ord = match sort.column {
            0 => tablekit::cmp_ignore_case(&a.name, &b.name),
            1 => service_status_rank(a.status).cmp(&service_status_rank(b.status)),
            2 => a.startup_type.cmp(&b.startup_type),
            3 => tablekit::cmp_ignore_case(&a.description, &b.description),
            4 => tablekit::cmp_ignore_case(&a.publisher, &b.publisher),
            5 => a.signature.cmp(&b.signature),
            6 => a.base_address.cmp(&b.base_address),
            7 => tablekit::cmp_ignore_case(&a.path, &b.path),
            _ => Ordering::Equal,
        };
        let ord = if sort.ascending { ord } else { ord.reverse() };
        ord.then_with(|| tablekit::cmp_ignore_case(&a.name, &b.name))
    });
    rows
}

/// The rows the table shows, in its order.
fn display_rows<'a>(
    list: &'a [KernelDriver],
    filter: Filter,
    q: &Query,
    sort: tablekit::SortState,
    lang: i18n::Lang,
) -> Vec<&'a KernelDriver> {
    display_row_indices(list, filter, q, sort, lang)
        .into_iter()
        .map(|i| &list[i])
        .collect()
}

/// The row the keyboard moves the selection to this frame, if any: type-ahead
/// over the Name column, or arrow/Home/End/Page movement, in display order.
fn keyboard_target(
    ctx: &egui::Context,
    rows: &[&KernelDriver],
    selected: Option<&str>,
    dialog_open: bool,
    row_h: f32,
) -> Option<String> {
    if let Some(typed) = search::list_type_ahead(ctx, TABLE_ID, dialog_open) {
        let candidates = rows
            .iter()
            .map(|d| (driver_key(d), d.name.as_str()))
            .collect::<Vec<_>>();
        if let Some(key) = search::type_ahead_match(candidates, selected.map(str::to_owned), &typed)
        {
            return Some(key);
        }
    }
    let nav = search::list_nav(ctx, dialog_open)
        .filter(|_| !tablekit::header_has_focus(ctx, TABLE_ID))?;
    let current = selected.and_then(|key| rows.iter().position(|d| driver_key(d) == key));
    let page_rows = tablekit::page_rows(ctx, TABLE_ID, row_h)
        .unwrap_or_else(|| (ctx.content_rect().height() / row_h).floor().max(1.0) as usize);
    search::moved_index(rows.len(), current, nav, page_rows).map(|i| driver_key(rows[i]))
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
        app.drivers.view.generation = app.drivers.view.generation.wrapping_add(1);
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
            .and_then(|list| {
                list.drivers
                    .iter()
                    .find(|d| driver_key(d) == *sel_key)
                    .cloned()
            })
    });
    let can_control_svc = app.actions.capabilities().services_control;
    let busy = app.shared.service_control_busy();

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
                        is_stopped && !busy,
                    ) {
                        start_driver(app, ui.ctx(), drv.service_name.clone());
                    }
                    if crate::app_ui::header_cmd_button_why(
                        ui,
                        &pal,
                        Icon::StopSquare,
                        i18n::tr(K::StopService),
                        is_running && drv.can_stop && !busy,
                        (is_running && !drv.can_stop).then_some(i18n::tr(K::DriverNotStoppable)),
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
            crate::app_ui::row_spacing_menu(app, ui, TABLE_ID);
        },
    );

    let Some(res) = &app.drivers.rows else {
        ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
        return;
    };
    let drivers = match res {
        Ok(drivers) => drivers,
        Err(err) => {
            ui.centered_and_justified(|ui| ui.colored_label(pal.heat_high, err));
            return;
        }
    };
    // Without a privileged module map the addresses are unknown, not "not
    // loaded" — the page says so instead of leaving the column looking broken.
    let bases_known = drivers.base_addresses_known;
    let list = &drivers.drivers;

    let generation = app.drivers.view.generation;
    let [
        total_count,
        running_count,
        stopped_count,
        ms_count,
        signed_count,
        unsigned_count,
    ] = if app.drivers.view.counts_gen == Some(generation) {
        app.drivers.view.counts
    } else {
        let mut counts = [list.len(), 0, 0, 0, 0, 0];
        for d in list {
            match d.status {
                ServiceStatus::Running => counts[1] += 1,
                ServiceStatus::Stopped => counts[2] += 1,
                _ => {}
            }
            match d.signature {
                DriverSignatureStatus::Microsoft => counts[3] += 1,
                DriverSignatureStatus::Signed => counts[4] += 1,
                DriverSignatureStatus::Unsigned => counts[5] += 1,
                DriverSignatureStatus::Unknown => {}
            }
        }
        counts
    };
    let bases_known_copy = bases_known;
    if app.drivers.view.counts_gen != Some(generation) {
        app.drivers.view.counts = [
            total_count,
            running_count,
            stopped_count,
            ms_count,
            signed_count,
            unsigned_count,
        ];
        app.drivers.view.counts_gen = Some(generation);
    }
    let bases_known = bases_known_copy;

    let mut chips = Vec::new();
    ui.horizontal_wrapped(|ui| {
        ui.add_space(10.0);
        for (f, label) in [
            (
                Filter::All,
                format!("{} ({total_count})", i18n::tr(K::FilterAll)),
            ),
            (
                Filter::Running,
                format!("{} ({running_count})", i18n::tr(K::StRunning)),
            ),
            (
                Filter::Stopped,
                format!("{} ({stopped_count})", i18n::tr(K::StStopped)),
            ),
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
            let chip = ui.selectable_label(app.drivers.filter == f, label);
            if chip.clicked() {
                app.drivers.filter = f;
            }
            chips.push(chip);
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
    if ui.is_enabled() {
        crate::app_ui::finish_page_controls(ui, app.tab, &chips);
    }
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(i18n::tr(K::DriversAntiCheatHint))
                .size(11.0)
                .color(pal.text_dim),
        );
    });
    if !bases_known {
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.label(
                egui::RichText::new(i18n::tr(K::DriversBaseAddressesUnavailable))
                    .size(11.0)
                    .color(pal.text_dim),
            );
        });
    }
    ui.add_space(4.0);

    let lang = i18n::lang();
    let q = crate::search::Query::new(&app.search);
    let sort = app.drivers.sort;
    let filter = app.drivers.filter;
    let cache_hit = app.drivers.view.key.as_ref().is_some_and(|k| {
        k.0 == generation && k.1 == filter && k.2 == app.search && k.3 == sort && k.4 == lang
    });
    if !cache_hit {
        let Some(Ok(drivers)) = &app.drivers.rows else {
            return;
        };
        let indices = display_row_indices(&drivers.drivers, filter, &q, sort, lang);
        app.drivers.view.indices = indices;
        app.drivers.view.key = Some((generation, filter, app.search.clone(), sort, lang));
    }
    let Some(Ok(drivers)) = &app.drivers.rows else {
        return;
    };
    let list = &drivers.drivers;
    let rows: Vec<&KernelDriver> = app.drivers.view.indices.iter().map(|&i| &list[i]).collect();

    let dialog_open = app.modal_open();
    let selected = app.drivers.selected.as_deref();
    let row_h = app.row_height(TABLE_ID);
    if let Some(key) = keyboard_target(&ctx, &rows, selected, dialog_open, row_h) {
        tablekit::request_row_scroll(&ctx, TABLE_ID, tablekit::stable_key(&key));
        app.drivers.selected = Some(key);
    }
    let focus_row = tablekit::take_row_scroll(&ctx, TABLE_ID).and_then(|wanted| {
        rows.iter()
            .position(|d| tablekit::stable_key(driver_key(d)) == wanted)
    });

    // Use `app.make_table` + `app.persist_table` so column resizing, reordering,
    // double-click auto-fit and persisted widths work identically to Services.
    let mut table = app.make_table(TABLE_ID, columns()).with_row_height(row_h);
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
        focus_row,
        None,
        |ui, table, _avail, _content_w, range| {
            let dark = ui.visuals().dark_mode;
            for ri in range {
                let d = rows[ri];
                let row_key = driver_key(d);
                let selected = app.drivers.selected.as_deref() == Some(row_key.as_str());
                let (rect, resp) = table.row(ui, &pal, selected, &row_key);
                table.describe_row(ui, &resp, &d.name, ri);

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
                    status_color(d.status, &pal, dark),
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
                    sig_color(d.signature, &pal, dark),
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
                    Some(if bases_known {
                        i18n::tr(K::DriversBaseNotMapped)
                    } else {
                        i18n::tr(K::DriversBaseUnavailable)
                    })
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

                // Enter, the Menu key and Shift+F10 open the row's command
                // list, as on the Services page: Restart and Copy exist only
                // there.
                let selected_row = app.drivers.selected.as_deref() == Some(driver_key(d).as_str());
                let enter_open = search::row_action_gate(ui.ctx(), dialog_open)
                    && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter));
                let keyboard_open = selected_row
                    && (enter_open
                        || (!ui.ctx().any_popup_open() && menu::keyboard_menu_requested(ui.ctx())))
                    && (search::content_has_focus(ui.ctx())
                        || ui.ctx().memory(|m| m.focused().is_none()))
                    && !dialog_open;
                menu::context_menu_kb(&resp, keyboard_open, |ui| {
                    if !svc_name.is_empty() && can_control_svc {
                        if is_stopped
                            && !busy
                            && menu::item(ui, i18n::tr(K::StartService)).clicked()
                        {
                            svc_action = Some((svc_name.clone(), ServiceAction::Start));
                            ui.close();
                        }
                        if is_running
                            && can_stop
                            && !busy
                            && menu::item(ui, i18n::tr(K::StopService)).clicked()
                        {
                            svc_action = Some((svc_name.clone(), ServiceAction::Stop));
                            ui.close();
                        }
                        if is_running
                            && can_stop
                            && !busy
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
                    if !path.is_empty() && menu::item(ui, i18n::tr(K::CopyPath)).clicked() {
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
        if let Some(id) = COLUMN_IDS.get(col) {
            app.persist_sort(TABLE_ID, id, app.drivers.sort.ascending);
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
        state
            .poll
            .start(&ctx, "tm-test-drivers", || Ok(KernelDriverList::default()));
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
        state.rows = Some(Ok(KernelDriverList {
            drivers: vec![svc, module],
            base_addresses_known: true,
        }));
        assert_eq!(
            state.display_name_of("ACPI").as_deref(),
            Some("Microsoft ACPI Driver")
        );
        assert_eq!(state.display_name_of(""), None, "modules have no service");
        assert_eq!(state.display_name_of("missing"), None);
    }

    fn named(name: &str) -> KernelDriver {
        let mut d = drv(ServiceStatus::Running);
        d.name = name.into();
        d.service_name = name.into();
        d
    }

    /// One frame's input with the drivers table holding keyboard focus.
    fn feed(ctx: &egui::Context, time: f64, event: egui::Event) {
        search::set_active_content(ctx, crate::app::Tab::Drivers.key());
        ctx.memory_mut(|m| m.request_focus(search::content_focus_id(TABLE_ID)));
        ctx.input_mut(|i| {
            i.time = time;
            i.events = vec![event];
        });
    }

    /// The saved sort names a column by its id.
    #[test]
    fn the_saved_sort_ids_are_the_columns_in_order() {
        let ids: Vec<&str> = columns().iter().map(|column| column.id).collect();
        assert_eq!(ids, COLUMN_IDS);
    }

    #[test]
    fn the_table_takes_focus_under_the_tab_key() {
        assert_eq!(TABLE_ID, crate::app::Tab::Drivers.key());
    }

    #[test]
    fn typing_selects_and_cycles_through_drivers_in_display_order() {
        let list = [named("acpi"), named("WireGuard"), named("wd"), named("usb")];
        let rows: Vec<&KernelDriver> = list.iter().collect();
        let ctx = egui::Context::default();
        let typed = |time: f64, c: &str, selected: Option<&str>| {
            feed(&ctx, time, egui::Event::Text(c.into()));
            keyboard_target(&ctx, &rows, selected, false, tablekit::ROW_H_DENSE)
        };

        assert_eq!(typed(0.0, "w", None).as_deref(), Some("svc:WireGuard"));
        assert_eq!(
            typed(5.0, "w", Some("svc:WireGuard")).as_deref(),
            Some("svc:wd")
        );
        assert_eq!(
            typed(10.0, "w", Some("svc:wd")).as_deref(),
            Some("svc:WireGuard"),
            "wraps"
        );
        // Typed quickly, the letters form one prefix.
        typed(20.0, "w", None);
        assert_eq!(
            typed(20.1, "d", Some("svc:WireGuard")).as_deref(),
            Some("svc:wd")
        );

        feed(&ctx, 30.0, egui::Event::Text("u".into()));
        assert_eq!(
            keyboard_target(&ctx, &rows, None, true, tablekit::ROW_H_DENSE),
            None,
            "a dialog owns the keyboard"
        );
    }

    #[test]
    fn arrow_keys_move_the_driver_selection() {
        let list = [named("acpi"), named("usb")];
        let rows: Vec<&KernelDriver> = list.iter().collect();
        let ctx = egui::Context::default();
        feed(
            &ctx,
            0.0,
            egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        );
        assert_eq!(
            keyboard_target(&ctx, &rows, Some("svc:acpi"), false, tablekit::ROW_H_DENSE).as_deref(),
            Some("svc:usb")
        );
    }

    #[test]
    fn committing_a_search_lands_on_a_visible_driver() {
        let ctx = egui::Context::default();
        let mut state = State {
            rows: Some(Ok(KernelDriverList {
                drivers: vec![named("usbhub"), named("acpi"), named("usbccgp")],
                base_addresses_known: true,
            })),
            selected: Some("svc:acpi".into()),
            ..State::default()
        };

        state.commit_search(&ctx, &Query::new("usb"));
        assert_eq!(state.selected.as_deref(), Some("svc:usbccgp"));
        assert_eq!(
            tablekit::take_row_scroll(&ctx, TABLE_ID),
            Some(tablekit::stable_key("svc:usbccgp".to_string()))
        );

        state.selected = Some("svc:usbhub".into());
        state.commit_search(&ctx, &Query::new("usb"));
        assert_eq!(
            state.selected.as_deref(),
            Some("svc:usbhub"),
            "a match stays"
        );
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

    #[test]
    fn signature_and_status_colors_stay_readable_in_both_themes() {
        fn luminance(c: egui::Color32) -> f64 {
            let lin = |u: u8| {
                let s = f64::from(u) / 255.0;
                if s <= 0.03928 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        }
        fn contrast(a: egui::Color32, b: egui::Color32) -> f64 {
            let (la, lb) = (luminance(a), luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }

        for (dark, pal) in [(true, theme::DARK), (false, theme::LIGHT)] {
            for sig in [
                DriverSignatureStatus::Microsoft,
                DriverSignatureStatus::Signed,
                DriverSignatureStatus::Unsigned,
                DriverSignatureStatus::Unknown,
            ] {
                let c = sig_color(sig, &pal, dark);
                assert!(
                    contrast(c, pal.panel_bg) >= 4.5,
                    "dark={dark} sig={sig:?} color={c:?} contrast={:.2}",
                    contrast(c, pal.panel_bg)
                );
            }
            for status in [
                ServiceStatus::Running,
                ServiceStatus::Stopped,
                ServiceStatus::StartPending,
            ] {
                let c = status_color(status, &pal, dark);
                assert!(
                    contrast(c, pal.panel_bg) >= 4.5,
                    "dark={dark} status={status:?} color={c:?} contrast={:.2}",
                    contrast(c, pal.panel_bg)
                );
            }
        }
    }
}
