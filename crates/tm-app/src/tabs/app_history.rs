//! App history tab: "App-Verlauf" — caption with since-date, clear-history
//! link, and the CPU-Zeit/Netzwerk/Benachrichtigungen heat table.

use eframe::egui;
use std::cmp::Ordering;
use tm_core::format;
use tm_core::i18n::{self, K};

use crate::app::TaskManApp;
use crate::search;
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, TmColumn};

fn columns() -> Vec<TmColumn> {
    vec![
        // Only metrics we actually measure. The old fake "Notifications"
        // column (hard-coded "0 MB") was removed until a real Windows data
        // source exists (implement.md §16.8).
        TmColumn::text("name", i18n::tr(K::ColName), 340.0),
        TmColumn::num("cpu", i18n::tr(K::ColCpuTime), 150.0),
        TmColumn::num("net", i18n::tr(K::ColNetwork), 140.0),
    ]
}

#[derive(Debug, Clone)]
struct Row {
    /// Unique `AppHistoryDb` entry key (distinguishes different executables
    /// that share the same display name).
    key: String,
    name: String,
    icon_path: Option<String>,
    cpu_seconds: f64,
    network_bytes: u64,
    network_available: bool,
}

fn compare_rows(a: &Row, b: &Row, sort: tablekit::SortState) -> Ordering {
    if sort.column == 2 && a.network_available != b.network_available {
        // Missing telemetry stays last in either direction.
        return b.network_available.cmp(&a.network_available);
    }
    let primary = match sort.column {
        0 => tablekit::cmp_ignore_case(&a.name, &b.name),
        1 => a
            .cpu_seconds
            .partial_cmp(&b.cpu_seconds)
            .unwrap_or(Ordering::Equal),
        _ => a.network_bytes.cmp(&b.network_bytes),
    };
    tablekit::directed(primary, sort.ascending)
        .then_with(|| tablekit::cmp_ignore_case(&a.name, &b.name))
        .then_with(|| a.key.cmp(&b.key))
}

/// Where a history row's icon comes from.
///
/// The database's stored executable path is authoritative, but only when it is
/// one: entries written by older builds can carry a blank path (or a bare
/// process name) for an app whose image was not known when it was first seen,
/// and such a value must not reach the shell — an empty name makes it answer
/// with the current directory's folder icon. Those rows fall back to the live
/// snapshot, and to the platform's default application icon after that.
fn resolve_row_icon_path(
    db_icons: &std::collections::BTreeMap<String, String>,
    key: &str,
    shown: &str,
    latest_snap: Option<&tm_core::model::Snapshot>,
) -> Option<String> {
    if let Some(path) = db_icons
        .get(key)
        .and_then(|p| crate::icon_cache::usable_icon_path(p))
    {
        return Some(path.to_string());
    }
    // On Linux a bare command name is a legitimate lookup key: `icon_or_default`
    // resolves it through the `.desktop` index (Startup rows rely on this).
    // On Windows/macOS a bare name is not an image path, and asking the shell
    // for one yields the current directory's folder icon.
    #[cfg(target_os = "linux")]
    {
        let key = key.trim();
        if !key.is_empty() {
            return Some(key.to_string());
        }
    }
    if std::path::Path::new(key).is_absolute() {
        return Some(key.to_string());
    }
    latest_snap.and_then(|snap| {
        snap.processes.iter().find_map(|p| {
            if p.name.eq_ignore_ascii_case(key) || p.shown_name() == shown {
                crate::icon_cache::row_icon_key(p.exe_path.as_deref())
            } else {
                None
            }
        })
    })
}

/// egui temp-data key of the keyboard selection: the row OWNER (the display
/// name, the same identity `TmTable::row` receives). The page has no other
/// selection state, and the entry is touched every frame the page is shown.
const SELECTION_KEY: &str = "tm-apphistory-selection";

pub(crate) fn selected_name(ctx: &egui::Context) -> Option<String> {
    ctx.data(|d| d.get_temp::<Option<String>>(egui::Id::unique(SELECTION_KEY)))
        .unwrap_or(None)
}

pub(crate) fn set_selected_name(ctx: &egui::Context, name: Option<String>) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(SELECTION_KEY), name));
}

fn first_search_match_in_rows(
    rows: &[Row],
    q: &crate::search::Query,
    sort: tablekit::SortState,
) -> Option<String> {
    let mut matches: Vec<&Row> = rows
        .iter()
        .filter(|row| q.matches_any([row.name.as_str()]))
        .collect();
    matches.sort_by(|a, b| compare_rows(a, b, sort));
    matches.first().map(|r| r.key.clone())
}

pub(crate) fn first_search_match_name(
    app: &TaskManApp,
    q: &crate::search::Query,
) -> Option<String> {
    let db_names = app.app_history_db.display_name_map();
    let rows: Vec<Row> = app
        .app_history_db
        .entries()
        .iter()
        .map(|(k, v)| {
            let shown = db_names.get(k).cloned().unwrap_or_else(|| k.clone());
            Row {
                key: k.clone(),
                name: shown,
                icon_path: None,
                cpu_seconds: v.cpu_seconds,
                network_bytes: v.network_bytes,
                network_available: v.network_available,
            }
        })
        .collect();
    first_search_match_in_rows(&rows, q, app.app_history_sort)
}

/// Cached App History display rows and column maxima so idle/hover/scroll
/// frames avoid cloning the history maps and re-sorting every repaint.
#[derive(Default)]
pub struct Cache {
    key: Option<(u64, u64, String, tablekit::SortState)>,
    rows: Vec<Row>,
    max_cpu: f64,
    max_net: f64,
}

/// Arrow/Home/End/Page selection movement over the displayed rows. The
/// selection is returned for the caller to store; `None` means "no keyboard
/// movement this frame" and leaves the current selection alone. `dialog_open`
/// (see `TaskManApp::modal_open`) stands the page layer down while a dialog
/// owns the keyboard.
fn keyboard_selection(
    ctx: &egui::Context,
    rows: &[Row],
    selected: Option<&str>,
    dialog_open: bool,
    row_h: f32,
) -> Option<String> {
    if !search::nav_gate(ctx, dialog_open) {
        return None;
    }
    let page_rows = tablekit::page_rows(ctx, "apphistory", row_h)
        .unwrap_or_else(|| (ctx.content_rect().height() / row_h).floor().max(1.0) as usize);
    let current = selected.and_then(|key| rows.iter().position(|r| r.key == key));
    if let Some(nav) = search::list_nav(ctx, dialog_open)
        .filter(|_| !tablekit::header_has_focus(ctx, "apphistory"))
        && let Some(next) = search::moved_index(rows.len(), current, nav, page_rows)
        && let Some(row) = rows.get(next)
    {
        // One-shot scroll parked under the row-owner identity, resolved to a
        // flat row index per frame by the table call below.
        tablekit::request_row_scroll(ctx, "apphistory", tablekit::stable_key(row.key.as_str()));
        return Some(row.key.clone());
    }
    None
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);

    crate::app_ui::tab_header(
        app,
        ui,
        &pal,
        |_app, _ui| {},
        |app, ui| {
            if menu::item(ui, i18n::tr(K::RefreshNow)).clicked() {
                app.refresh_all();
                ui.close();
            }
            crate::app_ui::row_spacing_menu(app, ui, "apphistory");
        },
    );

    let since = format::format_date(app.app_history_db.since_epoch_s());
    ui.horizontal(|ui| {
        ui.add_space(16.0);
        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} {since} {}",
                    i18n::tr(K::HistorySinceLine),
                    i18n::tr(K::HistoryForAccounts)
                ))
                .size(13.0),
            );
            ui.label(
                egui::RichText::new(i18n::tr(K::HistoryLocalNote))
                    .size(12.0)
                    .color(pal.text_dim),
            );
            let clear = ui.add(
                egui::Button::new(
                    egui::RichText::new(i18n::tr(K::ClearHistoryLink))
                        .size(13.0)
                        .color(pal.accent),
                )
                .frame(false),
            );
            if clear.clicked() {
                // Clearing wipes the whole database; park behind a confirm
                // like every other destructive command.
                app.pending_app_history_clear = true;
            }
            if ui.is_enabled() {
                crate::app_ui::finish_page_controls(ui, app.tab, &[clear]);
            }
        });
    });
    ui.add_space(6.0);

    let q = crate::search::Query::new(&app.search);
    let latest_snap = app.latest_snapshot();
    let sample_ms = latest_snap
        .as_ref()
        .map_or(0, |snapshot| snapshot.timestamp_ms);
    let db_rev = app.app_history_db.revision();
    let sort = app.app_history_sort;
    let mut cache = std::mem::take(&mut app.app_history_cache);
    let cache_hit = cache
        .key
        .as_ref()
        .is_some_and(|k| k.0 == db_rev && k.1 == sample_ms && k.2 == app.search && k.3 == sort);
    if !cache_hit {
        let db_names = app.app_history_db.display_name_map();
        let db_icons = app.app_history_db.icon_path_map();
        let mut rows: Vec<Row> = app
            .app_history_db
            .entries()
            .iter()
            .map(|(k, v)| {
                let shown = db_names.get(k).cloned().unwrap_or_else(|| k.clone());
                let icon_path = resolve_row_icon_path(&db_icons, k, &shown, latest_snap.as_deref());
                Row {
                    key: k.clone(),
                    name: shown,
                    icon_path,
                    cpu_seconds: v.cpu_seconds,
                    network_bytes: v.network_bytes,
                    network_available: v.network_available,
                }
            })
            .filter(|row| q.matches_any([row.name.as_str()]))
            .collect();
        rows.sort_by(|a, b| compare_rows(a, b, sort));
        let max_cpu = rows
            .iter()
            .map(|row| row.cpu_seconds)
            .fold(0.0f64, f64::max);
        let max_net = rows
            .iter()
            .filter(|row| row.network_available)
            .map(|row| row.network_bytes as f64)
            .fold(0.0f64, f64::max);
        cache.rows = rows;
        cache.max_cpu = max_cpu;
        cache.max_net = max_net;
        cache.key = Some((db_rev, sample_ms, app.search.clone(), sort));
    }
    let rows = &cache.rows;
    let max_cpu = cache.max_cpu;
    let max_net = cache.max_net;

    // Warm the icons of the rows this rebuild just produced.
    if app.icons_prefetch.app_history_due(sample_ms, &app.search) {
        let keys = crate::app::icon_prefetch_keys(rows.iter().map(|row| row.icon_path.as_deref()));
        app.prefetch_icons(keys);
    }

    let row_h = app.row_height("apphistory");
    let mut table = app
        .make_table("apphistory", columns())
        .with_row_height(row_h)
        .with_heat_from(1);
    if tablekit::auto_fit_wanted(ui) {
        let mut fit = [
            tablekit::text_width(ui, table.cols[0].label, tablekit::FONT_HDR_LABEL) + 28.0,
            tablekit::text_width(ui, table.cols[1].label, tablekit::FONT_HDR_LABEL) + 28.0,
            tablekit::text_width(ui, table.cols[2].label, tablekit::FONT_HDR_LABEL) + 28.0,
        ];
        for row in rows {
            fit[0] = fit[0].max(tablekit::text_width(ui, &row.name, tablekit::FONT_ROW) + 66.0);
            fit[1] = fit[1].max(
                tablekit::text_width(
                    ui,
                    &format::format_cpu_time(row.cpu_seconds),
                    tablekit::FONT_ROW,
                ) + 22.0,
            );
            let network = if row.network_available {
                format::format_bytes_loc(row.network_bytes)
            } else {
                "—".into()
            };
            fit[2] = fit[2].max(tablekit::text_width(ui, &network, tablekit::FONT_ROW) + 22.0);
        }
        table.apply_auto_fit(fit);
    }

    let avail = crate::widgets::tablekit::table_avail(ui);
    if search::content_has_focus(ui.ctx()) && selected_name(ui.ctx()).is_none() && !rows.is_empty()
    {
        set_selected_name(ui.ctx(), Some(rows[0].key.clone()));
        tablekit::request_row_scroll(
            ui.ctx(),
            "apphistory",
            tablekit::stable_key(rows[0].key.as_str()),
        );
    }
    if let Some(typed) = search::list_type_ahead(ui.ctx(), "apphistory", app.modal_open()) {
        let selected = selected_name(ui.ctx());
        let candidates = rows
            .iter()
            .map(|r| (r.key.clone(), r.name.as_str()))
            .collect::<Vec<_>>();
        if let Some(key) = search::type_ahead_match(candidates, selected, &typed) {
            tablekit::request_row_scroll(
                ui.ctx(),
                "apphistory",
                tablekit::stable_key(key.as_str()),
            );
            set_selected_name(ui.ctx(), Some(key));
        }
    }
    // Arrow/Home/End/Page movement of the visible selection, stored per
    // frame in the page's temp-data key.
    if let Some(key) = keyboard_selection(
        ui.ctx(),
        rows,
        selected_name(ui.ctx()).as_deref(),
        app.modal_open(),
        row_h,
    ) {
        set_selected_name(ui.ctx(), Some(key));
    }
    let focus_row = tablekit::take_row_scroll(ui.ctx(), "apphistory").and_then(|key| {
        rows.iter()
            .position(|r| tablekit::stable_key(r.key.as_str()) == key)
    });
    let clicked = crate::widgets::tablekit::scrolled_rows(
        "apphistory",
        ui,
        &pal,
        &mut table,
        avail,
        Some((app.app_history_sort.column, app.app_history_sort.ascending)),
        None,
        rows.len(),
        (!q.is_empty()).then_some(i18n::tr(K::NoMatches)),
        focus_row,
        None,
        |ui, table, _avail, _content_w, range| {
            for ri in range {
                let Some(row) = rows.get(ri) else {
                    continue;
                };
                // Read the selection HERE, not from a snapshot taken before
                // the table ran: the row closure itself stores a click, so
                // only a live read keeps every already-painted row of this
                // frame consistent with it.
                let is_selected = selected_name(ui.ctx()).as_deref() == Some(row.key.as_str());
                let (rect, resp) = table.row(ui, &pal, is_selected, row.key.as_str());
                table.describe_row(ui, &resp, &row.name, ri);
                if resp.clicked() {
                    set_selected_name(ui.ctx(), Some(row.key.clone()));
                    // The row painted its fill BEFORE this frame's click was
                    // known, so the clicked row would light up one frame late.
                    // Repaint it now and re-arm the overlay so the heat band
                    // (painted later in this same row pass) re-applies it.
                    table.repaint_row_selected(ui, &pal, rect);
                }
                let tex = app.shared.icons.icon_or_default(
                    ui.ctx(),
                    &app.actions,
                    row.icon_path.as_deref(),
                );
                table.icon_cell(ui, rect, tex.as_ref());
                let name_rect = table.col_rect(0, rect);
                ui.painter_at(name_rect).text(
                    egui::Pos2::new(name_rect.left() + 56.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    &row.name,
                    egui::FontId::proportional(tablekit::FONT_ROW),
                    pal.text,
                );
                let cells = [
                    tablekit::HeatCell::new(
                        tablekit::norm(row.cpu_seconds, max_cpu),
                        format::format_cpu_time(row.cpu_seconds),
                    ),
                    tablekit::HeatCell::new(
                        if row.network_available {
                            tablekit::norm(row.network_bytes as f64, max_net)
                        } else {
                            0.0
                        },
                        if row.network_available {
                            std::borrow::Cow::Owned(format::format_bytes_loc(row.network_bytes))
                        } else {
                            std::borrow::Cow::Borrowed("—")
                        },
                    ),
                ];
                table.heat_cells(ui, &pal, rect, 1, &cells);
                // A "—" the user can hover explains itself (same reasons the
                // Users tab gives); an unexplained dash reads as a bug.
                if !row.network_available
                    && let Some(tip) =
                        crate::tabs::value_columns::unavailable_tip(crate::tabs::value_columns::NET)
                {
                    let _ = resp.on_hover_text(tip);
                }
            }
        },
    );
    if let Some(column) = clicked {
        app.app_history_sort.clicked(column, column != 0);
        let ids = ["name", "cpu", "net", "notif"];
        app.persist_sort("apphistory", ids[column], app.app_history_sort.ascending);
    }
    app.persist_table(&table);
    app.app_history_cache = cache;
}

/// Confirmation for "Delete usage history" (`show` parks the click here
/// instead of wiping the database right away). The safe action owns the
/// keyboard default.
pub fn clear_history_dialog(app: &mut TaskManApp, ctx: &egui::Context, pal: &theme::Palette) {
    if !app.pending_app_history_clear {
        return;
    }
    let restore_id = egui::Id::unique("apphistory-clear-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        // Remember what held keyboard focus before the dialog took it, so
        // closing can hand it back.
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }
    let focus_id = egui::Id::unique("apphistory-clear-focus-primary");
    let mut open = true;
    let keys = crate::app_ui::consume_dialog_keys(ctx, true);
    let mut focused: bool = ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false);
    focused = crate::app_ui::update_end_task_dialog_focus(
        focused,
        keys.tab,
        keys.shift_tab,
        keys.left,
        keys.right,
    );
    let key_decision = crate::app_ui::dialog_key_decision(keys, focused, true);
    let mut clicked = crate::app_ui::DialogButtonClick::None;
    egui::Window::new(i18n::tr(K::ClearHistoryLink))
        .modal(true)
        .id(egui::Id::unique("app-history-clear-dialog"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(crate::app_ui::CONFIRM_DIALOG_SIZE)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(i18n::tr(K::ClearHistoryConfirm));
            ui.add_space(8.0);
            clicked = crate::app_ui::dialog_button_row(
                ui,
                ctx,
                pal,
                i18n::tr(K::Cancel),
                Some((i18n::tr(K::ClearHistoryLink), true)),
                &mut focused,
            );
        });
    ctx.data_mut(|d| d.insert_temp(focus_id, focused));
    let cancel = !open
        || matches!(key_decision, Some(crate::app_ui::DialogDecision::Safe))
        || matches!(clicked, crate::app_ui::DialogButtonClick::Safe);
    let confirm = matches!(key_decision, Some(crate::app_ui::DialogDecision::Primary))
        || matches!(clicked, crate::app_ui::DialogButtonClick::Primary);
    if cancel || confirm {
        // Whichever way it resolved, hand keyboard focus back to what held
        // it before the dialog took it.
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
        app.pending_app_history_clear = false;
    }
    if confirm {
        app.app_history_db.clear();
        app.shared.toast(i18n::tr(K::HistoryCleared));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Linux's contract differs on purpose: a bare command name IS a lookup
    /// key there (the `.desktop` index resolves it), so a blank stored path
    /// falls back to the key itself rather than to the live snapshot. A stored
    /// path still wins.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_blank_stored_icon_paths_fall_back_to_the_bare_key() {
        let mut icons = std::collections::BTreeMap::new();
        icons.insert("dolphin".to_string(), String::new());
        icons.insert("konsole".to_string(), "/usr/bin/konsole".to_string());
        assert_eq!(
            resolve_row_icon_path(&icons, "dolphin", "dolphin", None).as_deref(),
            Some("dolphin")
        );
        assert_eq!(
            resolve_row_icon_path(&icons, "konsole", "konsole", None).as_deref(),
            Some("/usr/bin/konsole")
        );
        assert_eq!(resolve_row_icon_path(&icons, "  ", "x", None), None);
    }

    /// A stored blank path is no icon source. It used to be handed to the
    /// shell, which answered with the current directory's folder icon; the row
    /// must instead use the live snapshot, and nothing at all when the app is
    /// not running. (Windows/macOS semantics: a bare name is not an image.)
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn blank_stored_icon_paths_fall_back_to_the_live_snapshot() {
        let mut icons = std::collections::BTreeMap::new();
        icons.insert("cmd.exe".to_string(), String::new());
        icons.insert("clang-cl.exe".to_string(), "clang-cl.exe".to_string());

        let mut running = tm_core::model::ProcessEntry::new(10, "cmd.exe");
        running.exe_path = Some(r"C:\Windows\System32\cmd.exe".into());
        let snap = tm_core::model::Snapshot {
            processes: vec![running],
            ..Default::default()
        };

        // Blank for a running app: the live process supplies the image.
        assert_eq!(
            resolve_row_icon_path(&icons, "cmd.exe", "cmd.exe", Some(&snap)).as_deref(),
            Some(r"C:\Windows\System32\cmd.exe")
        );
        // Bare name (not a path) for an app that is not running: nothing.
        assert_eq!(
            resolve_row_icon_path(&icons, "clang-cl.exe", "clang-cl.exe", None),
            None
        );
        // A stored path that is a path stays authoritative.
        icons.insert(
            r"c:\tools\app.exe".to_string(),
            r"C:\Tools\app.exe".to_string(),
        );
        assert_eq!(
            resolve_row_icon_path(&icons, r"c:\tools\app.exe", "app.exe", Some(&snap)).as_deref(),
            Some(r"C:\Tools\app.exe")
        );
        // An absolute-path key needs no stored entry.
        let absolute = std::env::temp_dir().join("app-history-icon-test.exe");
        let key = absolute.to_str().expect("UTF-8 test path");
        assert_eq!(
            resolve_row_icon_path(&icons, key, "test.exe", None).as_deref(),
            Some(key)
        );
    }

    #[test]
    fn unavailable_network_sorts_last_in_both_directions() {
        let available = Row {
            key: "available".into(),
            name: "available".into(),
            icon_path: None,
            cpu_seconds: 0.0,
            network_bytes: 0,
            network_available: true,
        };
        let missing = Row {
            key: "missing".into(),
            name: "missing".into(),
            icon_path: None,
            cpu_seconds: 0.0,
            network_bytes: 0,
            network_available: false,
        };
        for ascending in [true, false] {
            assert_eq!(
                compare_rows(&available, &missing, tablekit::SortState::new(2, ascending)),
                Ordering::Less
            );
        }
    }

    fn nav_rows() -> Vec<Row> {
        ["a", "b", "c"]
            .into_iter()
            .map(|name| Row {
                key: name.to_owned(),
                name: name.to_owned(),
                icon_path: None,
                cpu_seconds: 1.0,
                network_bytes: 0,
                network_available: false,
            })
            .collect()
    }

    /// One frame carrying a single pressed key.
    fn key_ctx(ctx: &egui::Context, key: egui::Key) {
        let event = egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        let mut out = ctx.run_ui(
            egui::RawInput {
                events: vec![event],
                ..Default::default()
            },
            |ui| {
                search::set_active_content(ui.ctx(), "apphistory");
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(search::content_focus_id("apphistory"))
                });
                ui.interact(
                    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 20.0)),
                    search::content_focus_id("apphistory"),
                    egui::Sense::focusable_noninteractive(),
                );
            },
        );
        out.textures_delta.clear();
    }

    /// One frame with no events (egui keeps the previous frame's input until
    /// a new frame begins).
    fn blank_ctx(ctx: &egui::Context) {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
    }

    /// The page's keyboard selection walks the displayed rows by the name
    /// owner key, starts at the first row without a selection, and parks a
    /// one-shot scroll request under the identity it moved to.
    #[test]
    fn keyboard_selection_walks_rows_and_parks_a_scroll_request() {
        let ctx = egui::Context::default();
        let rows = nav_rows();
        // No key: no movement, and the existing selection is left alone.
        assert_eq!(
            keyboard_selection(&ctx, &rows, None, false, tablekit::ROW_H),
            None
        );

        // From nothing, ArrowDown starts at the first row.
        key_ctx(&ctx, egui::Key::ArrowDown);
        assert_eq!(
            keyboard_selection(&ctx, &rows, None, false, tablekit::ROW_H).as_deref(),
            Some("a")
        );
        set_selected_name(&ctx, Some("a".to_owned()));

        // From "a", ArrowDown moves to "b" and parks the scroll under it.
        key_ctx(&ctx, egui::Key::ArrowDown);
        assert_eq!(
            keyboard_selection(&ctx, &rows, Some("a"), false, tablekit::ROW_H).as_deref(),
            Some("b")
        );
        assert_eq!(
            tablekit::take_row_scroll(&ctx, "apphistory"),
            Some(tablekit::stable_key("b")),
            "the scroll request must carry the row-owner identity"
        );
        // The request is one-shot: taking it consumes it.
        assert_eq!(tablekit::take_row_scroll(&ctx, "apphistory"), None);

        // The first row stays put on ArrowUp; End jumps to the last.
        blank_ctx(&ctx);
        assert_eq!(
            keyboard_selection(&ctx, &rows, Some("a"), false, tablekit::ROW_H).as_deref(),
            None,
            "no keypress this frame means no movement"
        );
        key_ctx(&ctx, egui::Key::End);
        assert_eq!(
            keyboard_selection(&ctx, &rows, Some("a"), false, tablekit::ROW_H).as_deref(),
            Some("c")
        );
        key_ctx(&ctx, egui::Key::ArrowUp);
        assert_eq!(
            keyboard_selection(&ctx, &rows, Some("c"), false, tablekit::ROW_H).as_deref(),
            Some("b")
        );
    }

    #[test]
    fn search_commit_follows_the_live_sort() {
        let rows = vec![
            Row {
                key: "Calculator.exe".into(),
                name: "Calculator.exe".into(),
                icon_path: None,
                cpu_seconds: 10.0,
                network_bytes: 100,
                network_available: true,
            },
            Row {
                key: "Browser.exe".into(),
                name: "Browser.exe".into(),
                icon_path: None,
                cpu_seconds: 20.0,
                network_bytes: 200,
                network_available: true,
            },
        ];

        let q = crate::search::Query::new(".exe");
        // Ascending by name: Browser comes before Calculator
        let sort_asc = tablekit::SortState::new(0, true);
        assert_eq!(
            first_search_match_in_rows(&rows, &q, sort_asc).as_deref(),
            Some("Browser.exe")
        );

        // Descending by name: Calculator comes first
        let sort_desc = tablekit::SortState::new(0, false);
        assert_eq!(
            first_search_match_in_rows(&rows, &q, sort_desc).as_deref(),
            Some("Calculator.exe")
        );
    }

    #[test]
    fn row_carries_icon_path() {
        let row = Row {
            key: r"C:\Tools\test.exe".into(),
            name: "Test App".into(),
            icon_path: Some(r"C:\Tools\test.exe".into()),
            cpu_seconds: 1.0,
            network_bytes: 50,
            network_available: true,
        };
        assert_eq!(row.icon_path.as_deref(), Some(r"C:\Tools\test.exe"));
    }

    #[test]
    fn duplicate_display_names_keep_distinct_keys() {
        let rows = vec![
            Row {
                key: r"c:\a\taskman.exe".into(),
                name: "taskman.exe".into(),
                icon_path: None,
                cpu_seconds: 2.0,
                network_bytes: 0,
                network_available: false,
            },
            Row {
                key: r"d:\b\taskman.exe".into(),
                name: "taskman.exe".into(),
                icon_path: None,
                cpu_seconds: 1.0,
                network_bytes: 0,
                network_available: false,
            },
        ];
        assert_ne!(rows[0].key, rows[1].key);
        let q = crate::search::Query::new("taskman");
        assert_eq!(
            first_search_match_in_rows(&rows, &q, tablekit::SortState::new(1, false)).as_deref(),
            Some(r"c:\a\taskman.exe")
        );
        assert_eq!(
            first_search_match_in_rows(&rows, &q, tablekit::SortState::new(1, true)).as_deref(),
            Some(r"d:\b\taskman.exe")
        );
    }
}
