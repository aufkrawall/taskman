//! Advanced autoruns view: every autostart extensibility point (Winlogon,
//! IFEO, AppInit DLLs, KnownDLLs, LSA, network providers, print monitors,
//! Explorer extensions, scheduled tasks, services, drivers, codecs, Winsock
//! LSPs) plus the basic Run-key/Startup-folder entries.
//!
//! Sysinternals-Autoruns-style layout: a scrollable category tab strip
//! (Everything + 14 categories with count badges) over a virtualized
//! `tablekit` table with shell icons, signature color coding, a collapsible
//! bottom detail panel and a status bar. Grouped mode shows collapsible
//! group bands (by category on Everything, by location on a single-category
//! tab); clicking a column header switches to flat sorted rows.
//!
//! Shown inside the Startup tab when `settings.startup_advanced_view` is on;
//! the basic view stays the default.

use eframe::egui;
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tm_core::i18n::{self, K};
use tm_core::model::{AutorunCategory, AutorunEntry};

use crate::app::TaskManApp;
use crate::icons::{self, Icon};
use crate::search::Query;
use crate::tabs::inspector::{self, Poll};
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, TmColumn, TmTable};

/// Refresh at most this often; the registry scan is read-only but not free.
const REFRESH_FLOOR: Duration = Duration::from_secs(30);

/// The table id for persisted column widths and row virtualization.
const TABLE_ID: &str = "autoruns";

/// The columns' ids in their logical order.
const COLUMN_IDS: [&str; 8] = [
    "enabled",
    "icon",
    "entry",
    "description",
    "publisher",
    "signature",
    "path",
    "location",
];

/// Column indices in `columns()` order.
const COL_ENABLED: usize = 0;
const COL_ICON: usize = 1;
const COL_ENTRY: usize = 2;
const COL_DESCRIPTION: usize = 3;
const COL_PUBLISHER: usize = 4;
const COL_SIGNATURE: usize = 5;
const COL_PATH: usize = 6;
const COL_LOCATION: usize = 7;

/// Category tabs in triage order (Sysinternals Autoruns order, not enum
/// order): the categories a user triages first come first.
const TAB_ORDER: [AutorunCategory; 14] = [
    AutorunCategory::Logon,
    AutorunCategory::Explorer,
    AutorunCategory::ScheduledTasks,
    AutorunCategory::Services,
    AutorunCategory::Drivers,
    AutorunCategory::Winlogon,
    AutorunCategory::IFEO,
    AutorunCategory::AppInitDLLs,
    AutorunCategory::KnownDLLs,
    AutorunCategory::Lsa,
    AutorunCategory::NetworkProviders,
    AutorunCategory::PrintMonitors,
    AutorunCategory::Codecs,
    AutorunCategory::Winsock,
];

/// Height of the category tab strip.
const STRIP_H: f32 = 26.0;
/// Height of the bottom detail panel when open.
const DETAIL_H: f32 = 118.0;
/// Height of the status bar.
const STATUS_H: f32 = 24.0;

/// Category filter for the tab strip: all categories or one specific one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CategoryFilter {
    #[default]
    All,
    One(AutorunCategory),
}

/// One row of the cached display model.
#[derive(Debug, Clone, PartialEq)]
enum DisplayRow {
    /// Full-width collapsible group band (height == row_h so virtualization
    /// stays exact).
    GroupHeader {
        key: String,
        label: String,
        count: usize,
        collapsed: bool,
    },
    /// Index into the scan's `Vec<AutorunEntry>`.
    Entry(usize),
}

/// The filter/sort inputs the display model is built from.
#[derive(Clone, Copy, PartialEq)]
struct ViewOptions {
    tab: CategoryFilter,
    hide_microsoft: bool,
    hide_windows: bool,
    unsigned_only: bool,
    hide_disabled: bool,
    /// None = grouped default order; Some = flat rows sorted by this column.
    sort: Option<tablekit::SortState>,
}

/// The display model plus the per-tab counts the strip badges show.
struct DisplayModel {
    rows: Vec<DisplayRow>,
    /// `[0]` = Everything, `[1 + i]` = `TAB_ORDER[i]`.
    counts: [usize; 15],
    total: usize,
    visible: usize,
}

/// The cache key of the display model: every input that changes the rows.
#[derive(PartialEq)]
struct ViewKey {
    generation: u64,
    tab: CategoryFilter,
    search: String,
    sort: Option<tablekit::SortState>,
    collapse_gen: u64,
    unsigned_only: bool,
    hide_disabled: bool,
    hide_microsoft: bool,
    hide_windows: bool,
    lang: i18n::Lang,
}

#[derive(Default)]
struct ViewCache {
    key: Option<ViewKey>,
    rows: Vec<DisplayRow>,
    counts: [usize; 15],
    total: usize,
    visible: usize,
}

pub struct State {
    poll: Poll<Vec<AutorunEntry>>,
    rows: Option<Result<Arc<Vec<AutorunEntry>>, String>>,
    stale: Option<String>,
    filter: CategoryFilter,
    selected: Option<String>,
    /// Collapsed group keys (`cat:<id>` / `loc:<location>`); all else expanded.
    collapsed: HashSet<String>,
    /// Bumped on every collapse toggle so the view cache key changes.
    collapse_gen: u64,
    sort: Option<tablekit::SortState>,
    unsigned_only: bool,
    hide_disabled: bool,
    details_open: bool,
    /// Bumped when a finished scan is merged, invalidating the view cache.
    generation: u64,
    view: ViewCache,
}

impl Default for State {
    fn default() -> Self {
        Self {
            poll: Poll::default(),
            rows: None,
            stale: None,
            filter: CategoryFilter::All,
            selected: None,
            collapsed: HashSet::new(),
            collapse_gen: 0,
            sort: None,
            unsigned_only: false,
            hide_disabled: false,
            details_open: true,
            generation: 0,
            view: ViewCache::default(),
        }
    }
}

impl State {
    pub fn request_refresh(&mut self) {
        self.poll.request();
    }

    fn toggle_collapsed(&mut self, key: &str) {
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.to_string());
        }
        self.collapse_gen = self.collapse_gen.wrapping_add(1);
    }
}

/// The i18n key for a category's display name.
fn category_label_key(category: AutorunCategory) -> K {
    match category {
        AutorunCategory::Logon => K::AutorunsCategoryLogon,
        AutorunCategory::Winlogon => K::AutorunsCategoryWinlogon,
        AutorunCategory::IFEO => K::AutorunsCategoryIFEO,
        AutorunCategory::AppInitDLLs => K::AutorunsCategoryAppInitDLLs,
        AutorunCategory::KnownDLLs => K::AutorunsCategoryKnownDLLs,
        AutorunCategory::Lsa => K::AutorunsCategoryLsa,
        AutorunCategory::NetworkProviders => K::AutorunsCategoryNetworkProviders,
        AutorunCategory::PrintMonitors => K::AutorunsCategoryPrintMonitors,
        AutorunCategory::Explorer => K::AutorunsCategoryExplorer,
        AutorunCategory::ScheduledTasks => K::AutorunsCategoryScheduledTasks,
        AutorunCategory::Services => K::AutorunsCategoryServices,
        AutorunCategory::Drivers => K::AutorunsCategoryDrivers,
        AutorunCategory::Codecs => K::AutorunsCategoryCodecs,
        AutorunCategory::Winsock => K::AutorunsCategoryWinsock,
    }
}

fn category_label(category: AutorunCategory) -> &'static str {
    i18n::tr(category_label_key(category))
}

/// The i18n key for a category's short tab-strip label.
fn short_label_key(category: AutorunCategory) -> K {
    match category {
        AutorunCategory::Logon => K::AutorunsTabLogon,
        AutorunCategory::Winlogon => K::AutorunsTabWinlogon,
        AutorunCategory::IFEO => K::AutorunsTabIFEO,
        AutorunCategory::AppInitDLLs => K::AutorunsTabAppInit,
        AutorunCategory::KnownDLLs => K::AutorunsTabKnownDLLs,
        AutorunCategory::Lsa => K::AutorunsTabLsa,
        AutorunCategory::NetworkProviders => K::AutorunsTabNetwork,
        AutorunCategory::PrintMonitors => K::AutorunsTabPrint,
        AutorunCategory::Explorer => K::AutorunsTabExplorer,
        AutorunCategory::ScheduledTasks => K::AutorunsTabTasks,
        AutorunCategory::Services => K::AutorunsTabServices,
        AutorunCategory::Drivers => K::AutorunsTabDrivers,
        AutorunCategory::Codecs => K::AutorunsTabCodecs,
        AutorunCategory::Winsock => K::AutorunsTabWinsock,
    }
}

fn short_label(category: AutorunCategory) -> &'static str {
    i18n::tr(short_label_key(category))
}

/// The signature status label, parsed back from the model's string form.
fn sig_label(signature: &str) -> &'static str {
    match signature {
        "Microsoft" => i18n::tr(K::SigMicrosoft),
        "Signed" => i18n::tr(K::SigSigned),
        "Unsigned" => i18n::tr(K::SigUnsigned),
        _ => i18n::tr(K::SigUnknown),
    }
}

fn sig_color(signature: &str, pal: &theme::Palette, dark: bool) -> egui::Color32 {
    match signature {
        "Microsoft" => pal.ok_green,
        "Signed" => {
            if dark {
                pal.accent
            } else {
                egui::Color32::from_rgb(0x00, 0x67, 0xc0)
            }
        }
        "Unsigned" => {
            if dark {
                egui::Color32::from_rgb(0xff, 0x6b, 0x6b)
            } else {
                egui::Color32::from_rgb(0xc4, 0x2b, 0x1c)
            }
        }
        _ => pal.text_dim,
    }
}

/// Whether an entry is hidden by the Microsoft/Windows filters.
fn is_hidden_by_filter(entry: &AutorunEntry, hide_microsoft: bool, hide_windows: bool) -> bool {
    if hide_microsoft && entry.signature == "Microsoft" {
        return true;
    }
    if hide_windows && let Some(path) = &entry.path {
        let lower = path.to_ascii_lowercase();
        // Both prefixes carry a trailing backslash so that sibling
        // directories such as C:\WindowsApps do not match C:\Windows.
        if let Ok(win_dir) = std::env::var("SystemRoot") {
            let prefix = format!("{}\\", win_dir.trim_end_matches('\\').to_ascii_lowercase());
            if lower.starts_with(&prefix) {
                return true;
            }
        }
        // Also match the conventional default when SystemRoot is unset.
        if lower.starts_with(r"c:\windows\") {
            return true;
        }
    }
    false
}

/// Whether an entry matches the category filter and the search query.
fn matches_filters(
    entry: &AutorunEntry,
    filter: CategoryFilter,
    q: &Query,
    hide_microsoft: bool,
    hide_windows: bool,
) -> bool {
    if let CategoryFilter::One(cat) = filter
        && entry.category != cat
    {
        return false;
    }
    if is_hidden_by_filter(entry, hide_microsoft, hide_windows) {
        return false;
    }
    if q.is_empty() {
        return true;
    }
    q.matches_any([
        entry.name.as_str(),
        entry.publisher.as_deref().unwrap_or(""),
        entry.path.as_deref().unwrap_or(""),
        entry.command.as_deref().unwrap_or(""),
        entry.location.as_str(),
        entry.description.as_deref().unwrap_or(""),
        sig_label(&entry.signature),
        category_label(entry.category),
    ])
}

/// Whether an entry is visible under the full filter set (category tab,
/// search, persisted hide checkboxes and the toolbar chips).
fn entry_visible(
    entry: &AutorunEntry,
    filter: CategoryFilter,
    q: &Query,
    hide_microsoft: bool,
    hide_windows: bool,
    unsigned_only: bool,
    hide_disabled: bool,
) -> bool {
    if unsigned_only && entry.signature != "Unsigned" {
        return false;
    }
    if hide_disabled && !entry.enabled {
        return false;
    }
    matches_filters(entry, filter, q, hide_microsoft, hide_windows)
}

/// Sort comparator for the flat (ungrouped) row order.
fn compare_entries(
    a: &AutorunEntry,
    b: &AutorunEntry,
    sort: tablekit::SortState,
) -> std::cmp::Ordering {
    let ord = match sort.column {
        COL_ENABLED => a.enabled.cmp(&b.enabled),
        COL_ENTRY => tablekit::cmp_ignore_case(&a.name, &b.name),
        COL_DESCRIPTION => tablekit::cmp_ignore_case(
            a.description.as_deref().unwrap_or(""),
            b.description.as_deref().unwrap_or(""),
        ),
        COL_PUBLISHER => tablekit::cmp_ignore_case(
            a.publisher.as_deref().unwrap_or(""),
            b.publisher.as_deref().unwrap_or(""),
        ),
        COL_SIGNATURE => a.signature.cmp(&b.signature),
        COL_PATH => tablekit::cmp_ignore_case(
            a.path.as_deref().or(a.command.as_deref()).unwrap_or(""),
            b.path.as_deref().or(b.command.as_deref()).unwrap_or(""),
        ),
        COL_LOCATION => tablekit::cmp_ignore_case(&a.location, &b.location),
        _ => std::cmp::Ordering::Equal,
    };
    tablekit::directed(ord, sort.ascending)
        .then_with(|| tablekit::cmp_ignore_case(&a.name, &b.name))
}

/// Build the display model: the rows the table shows plus the per-tab counts.
///
/// Pure function of its inputs so the grouping/sort/filter behavior is
/// unit-testable without a UI.
fn build_display_model(
    entries: &[AutorunEntry],
    q: &Query,
    opts: &ViewOptions,
    collapsed: &HashSet<String>,
) -> DisplayModel {
    // Per-tab counts under the non-category filters (search, chips, persisted
    // checkboxes): the badges stay meaningful whatever tab is active.
    let mut counts = [0usize; 15];
    for e in entries {
        if !entry_visible(
            e,
            CategoryFilter::All,
            q,
            opts.hide_microsoft,
            opts.hide_windows,
            opts.unsigned_only,
            opts.hide_disabled,
        ) {
            continue;
        }
        counts[0] += 1;
        if let Some(pos) = TAB_ORDER.iter().position(|c| *c == e.category) {
            counts[1 + pos] += 1;
        }
    }

    let visible_idx: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            entry_visible(
                e,
                opts.tab,
                q,
                opts.hide_microsoft,
                opts.hide_windows,
                opts.unsigned_only,
                opts.hide_disabled,
            )
        })
        .map(|(i, _)| i)
        .collect();
    let visible = visible_idx.len();

    let mut rows: Vec<DisplayRow> = Vec::new();
    match opts.sort {
        Some(sort) => {
            let mut idx = visible_idx;
            idx.sort_by(|&a, &b| compare_entries(&entries[a], &entries[b], sort));
            rows.extend(idx.into_iter().map(DisplayRow::Entry));
        }
        None => match opts.tab {
            CategoryFilter::All => {
                for cat in TAB_ORDER {
                    let members: Vec<usize> = visible_idx
                        .iter()
                        .copied()
                        .filter(|&i| entries[i].category == cat)
                        .collect();
                    if members.is_empty() {
                        continue;
                    }
                    let key = format!("cat:{}", cat.as_str());
                    let is_collapsed = collapsed.contains(&key);
                    rows.push(DisplayRow::GroupHeader {
                        key: key.clone(),
                        label: category_label(cat).to_string(),
                        count: members.len(),
                        collapsed: is_collapsed,
                    });
                    if !is_collapsed {
                        rows.extend(members.into_iter().map(DisplayRow::Entry));
                    }
                }
            }
            CategoryFilter::One(_) => {
                // Group by location in first-appearance order, matching
                // Sysinternals Autoruns' registry-key bands.
                let mut index: std::collections::HashMap<&str, usize> =
                    std::collections::HashMap::new();
                let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
                for &i in &visible_idx {
                    let loc = entries[i].location.as_str();
                    let gi = *index.entry(loc).or_insert_with(|| {
                        groups.push((loc, Vec::new()));
                        groups.len() - 1
                    });
                    groups[gi].1.push(i);
                }
                for (loc, idx) in groups {
                    let key = format!("loc:{loc}");
                    let is_collapsed = collapsed.contains(&key);
                    rows.push(DisplayRow::GroupHeader {
                        key: key.clone(),
                        label: loc.to_string(),
                        count: idx.len(),
                        collapsed: is_collapsed,
                    });
                    if !is_collapsed {
                        rows.extend(idx.into_iter().map(DisplayRow::Entry));
                    }
                }
            }
        },
    }
    DisplayModel {
        rows,
        counts,
        total: entries.len(),
        visible,
    }
}

/// Single-line form of a description: line breaks collapse to " · "
/// separators (the service/driver scans emit multi-line text).
fn sanitized(text: &str) -> Cow<'_, str> {
    if !text.contains(&['\r', '\n'][..]) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut sep = false;
    for ch in text.chars() {
        if ch == '\r' || ch == '\n' {
            sep = true;
            continue;
        }
        if sep {
            if !out.is_empty() {
                out.push_str(" · ");
            }
            sep = false;
        }
        out.push(ch);
    }
    Cow::Owned(out)
}

/// One CSV cell: quoted when it contains a separator, quote or line break.
fn csv_cell(text: &str) -> String {
    if text.contains(&[',', '"', '\n', '\r'][..]) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// The visible rows as CSV (fixed English header: this is a data export, not
/// UI text). Group headers are not entries and are skipped.
fn export_csv(entries: &[AutorunEntry], rows: &[DisplayRow]) -> String {
    let mut out = String::from(
        "Enabled,Name,Description,Publisher,Signature,Path,Command,Location,Category\n",
    );
    for row in rows {
        let DisplayRow::Entry(i) = row else {
            continue;
        };
        let e = &entries[*i];
        let cells = [
            if e.enabled { "1" } else { "0" },
            e.name.as_str(),
            e.description.as_deref().unwrap_or(""),
            e.publisher.as_deref().unwrap_or(""),
            e.signature.as_str(),
            e.path.as_deref().unwrap_or(""),
            e.command.as_deref().unwrap_or(""),
            e.location.as_str(),
            category_label(e.category),
        ];
        let line: Vec<String> = cells.iter().map(|c| csv_cell(c)).collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

fn columns() -> Vec<TmColumn> {
    vec![
        TmColumn::text(COLUMN_IDS[0], "", 40.0),
        TmColumn::text(COLUMN_IDS[1], "", 40.0),
        TmColumn::text(COLUMN_IDS[2], i18n::tr(K::AutorunsColEntry), 250.0),
        TmColumn::text(COLUMN_IDS[3], i18n::tr(K::ColDescription), 210.0),
        TmColumn::text(COLUMN_IDS[4], i18n::tr(K::ColPublisher), 170.0),
        TmColumn::text(COLUMN_IDS[5], i18n::tr(K::ColSignature), 95.0),
        TmColumn::text(COLUMN_IDS[6], i18n::tr(K::AutorunsColImagePath), 320.0),
        TmColumn::text(COLUMN_IDS[7], i18n::tr(K::AutorunsColLocation), 240.0),
    ]
}

/// Paint the entry-name cell: clipped single-line text, optionally indented
/// (grouped mode) and struck through (disabled entries). Returns whether the
/// text was clipped, for the hover tooltip.
fn name_cell(
    table: &TmTable,
    ui: &egui::Ui,
    row: egui::Rect,
    text: &str,
    color: egui::Color32,
    strike: bool,
    indent: f32,
) -> bool {
    let cell = table.col_rect(COL_ENTRY, row);
    table.describe_cell(ui, COL_ENTRY, text);
    let painter = ui.painter_at(cell);
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(tablekit::FONT_ROW),
        color,
    );
    let text_w = galley.size().x;
    let x = cell.left() + 10.0 + indent;
    let pos = egui::Align2::LEFT_CENTER
        .anchor_size(egui::pos2(x, cell.center().y), galley.size())
        .min;
    painter.galley(pos, galley, color);
    if strike {
        let x1 = (x + text_w).min(cell.right() - 4.0);
        if x1 > x {
            painter.line_segment(
                [
                    egui::pos2(x, cell.center().y),
                    egui::pos2(x1, cell.center().y),
                ],
                egui::Stroke::new(1.0, color),
            );
        }
    }
    text_w + 10.0 + indent > cell.width()
}

/// One label/value row of the bottom detail panel.
fn detail_row(ui: &mut egui::Ui, pal: &theme::Palette, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(egui::RichText::new(label).color(pal.text_dim));
        ui.add(egui::Label::new(value).wrap());
    });
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let ctx = ui.ctx().clone();

    // Pick up a finished scan.
    if let Some(res) = app.autoruns.poll.take() {
        inspector::merge(
            &mut app.autoruns.rows,
            &mut app.autoruns.stale,
            res.map(Arc::new),
        );
        app.autoruns.generation = app.autoruns.generation.wrapping_add(1);
    }

    // Start a new scan when due.
    let now = Instant::now();
    let every = inspector::page_interval(app.shared.settings.update_speed, REFRESH_FLOOR);
    if app.autoruns.poll.due(now, every) {
        let actions = app.actions.clone();
        app.autoruns.poll.start(&ctx, "tm-autoruns", move || {
            actions.list_autoruns().map_err(|e| e.to_string())
        });
    }

    // The entries behind an Arc: cloning the handle is cheap, so the row
    // closures below borrow the entries without holding a borrow of `app`
    // across painting (selection, menus and shell actions need it).
    let entries: Arc<Vec<AutorunEntry>> = match &app.autoruns.rows {
        None => {
            ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
            return;
        }
        Some(Err(err)) => {
            let msg = i18n::trf(K::AutorunsUnavailable, &[err]);
            ui.centered_and_justified(|ui| ui.colored_label(pal.heat_high, msg));
            return;
        }
        Some(Ok(entries)) => entries.clone(),
    };

    let q = Query::new(&app.search);
    let opts = ViewOptions {
        tab: app.autoruns.filter,
        hide_microsoft: app.shared.settings.autoruns_hide_microsoft,
        hide_windows: app.shared.settings.autoruns_hide_windows,
        unsigned_only: app.autoruns.unsigned_only,
        hide_disabled: app.autoruns.hide_disabled,
        sort: app.autoruns.sort,
    };
    let key = ViewKey {
        generation: app.autoruns.generation,
        tab: opts.tab,
        search: app.search.clone(),
        sort: opts.sort,
        collapse_gen: app.autoruns.collapse_gen,
        unsigned_only: opts.unsigned_only,
        hide_disabled: opts.hide_disabled,
        hide_microsoft: opts.hide_microsoft,
        hide_windows: opts.hide_windows,
        lang: i18n::lang(),
    };

    // Rebuild the display model only when an input changed, and warm the
    // icons of the rows the rebuild produced (never per frame).
    let mut prefetch: Vec<String> = Vec::new();
    if app.autoruns.view.key.as_ref() != Some(&key) {
        let model = build_display_model(&entries, &q, &opts, &app.autoruns.collapsed);
        prefetch = crate::app::icon_prefetch_keys(model.rows.iter().map(|r| match r {
            DisplayRow::Entry(i) => entries[*i].path.as_deref(),
            DisplayRow::GroupHeader { .. } => None,
        }));
        app.autoruns.view.rows = model.rows;
        app.autoruns.view.counts = model.counts;
        app.autoruns.view.total = model.total;
        app.autoruns.view.visible = model.visible;
        app.autoruns.view.key = Some(key);
    }
    if !prefetch.is_empty() {
        app.prefetch_icons(prefetch);
    }

    let counts = app.autoruns.view.counts;
    let active_tab = app.autoruns.filter;
    let mut tabs: Vec<(CategoryFilter, &'static str, &'static str, usize)> = Vec::with_capacity(15);
    tabs.push((
        CategoryFilter::All,
        i18n::tr(K::AutorunsTabEverything),
        i18n::tr(K::AutorunsAllCategories),
        counts[0],
    ));
    for (i, cat) in TAB_ORDER.iter().enumerate() {
        tabs.push((
            CategoryFilter::One(*cat),
            short_label(*cat),
            category_label(*cat),
            counts[1 + i],
        ));
    }

    // ---- category tab strip ----
    let strip_x = egui::Id::unique("autoruns-strip-x");
    let strip_rect = egui::Id::unique("autoruns-strip-rect");
    let strip_target = egui::Id::unique("autoruns-strip-target");
    let prev_x = ctx.data(|d| d.get_temp::<f32>(strip_x)).unwrap_or(0.0);
    let prev_rect = ctx.data(|d| d.get_temp::<egui::Rect>(strip_rect));
    let pending_x = ctx.data(|d| d.get_temp::<f32>(strip_target));
    let strip_hovered = prev_rect.is_some_and(|r| ui.rect_contains_pointer(r));
    let wheel = ui.input(|i| i.smooth_scroll_delta.y);
    // Vertical wheel deltas over the strip scroll it horizontally.
    let want_x = if strip_hovered && wheel != 0.0 {
        (prev_x - wheel).max(0.0)
    } else {
        pending_x.unwrap_or(prev_x)
    };

    ui.horizontal(|ui| {
        ui.add_space(4.0);
        let button_w = 22.0;
        let strip_w = (ui.available_width() - 3.0 * button_w - 12.0).max(80.0);
        let out = egui::ScrollArea::horizontal()
            .id_salt("autoruns-cat-tabs")
            .max_width(strip_w)
            .horizontal_scroll_offset(want_x)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (filter, short, full, count) in &tabs {
                        let label = format!("{short} ({count})");
                        let w = tablekit::text_width(ui, &label, 13.0) + 22.0;
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(w, STRIP_H), egui::Sense::click());
                        let is_active = active_tab == *filter;
                        if resp.hovered() {
                            ui.painter()
                                .rect_filled(rect, 3.0, pal.accent.gamma_multiply(0.10));
                        }
                        // Zero-count tabs render dimmed but stay clickable.
                        let color = if is_active || *count > 0 {
                            pal.text
                        } else {
                            pal.text_dim
                        };
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            &label,
                            egui::FontId::proportional(13.0),
                            color,
                        );
                        if is_active {
                            // Win11 pivot indicator: 2 px accent bar below.
                            let bar = egui::Rect::from_min_size(
                                egui::pos2(rect.left() + 6.0, rect.bottom() - 2.0),
                                egui::vec2((rect.width() - 12.0).max(0.0), 2.0),
                            );
                            ui.painter().rect_filled(bar, 1.0, pal.accent);
                        }
                        let resp = resp.on_hover_text(*full);
                        if resp.clicked() {
                            app.autoruns.filter = *filter;
                        }
                    }
                });
            });
        let overflowing = out.content_size.x > out.inner_rect.width() + 1.0;
        ctx.data_mut(|d| {
            d.insert_temp(strip_x, out.state.clamped_offset().x);
            d.insert_temp(strip_rect, out.inner_rect);
            d.remove::<f32>(strip_target);
        });
        if (strip_hovered && wheel != 0.0) || pending_x.is_some() {
            ctx.request_repaint();
        }
        // Stepper buttons, enabled only while the strip overflows.
        let step = 160.0;
        if ui
            .add_enabled(
                overflowing,
                egui::Button::new("<").min_size(egui::vec2(button_w, STRIP_H)),
            )
            .clicked()
        {
            ctx.data_mut(|d| {
                d.insert_temp(strip_target, (out.state.clamped_offset().x - step).max(0.0));
            });
            ctx.request_repaint();
        }
        if ui
            .add_enabled(
                overflowing,
                egui::Button::new(">").min_size(egui::vec2(button_w, STRIP_H)),
            )
            .clicked()
        {
            ctx.data_mut(|d| {
                d.insert_temp(strip_target, out.state.clamped_offset().x + step);
            });
            ctx.request_repaint();
        }
        // Overflow picker: every tab with its count, tick on the active one.
        let resp = menu::menu_button(
            ui,
            egui::Button::new("▾").min_size(egui::vec2(button_w, STRIP_H)),
            |ui| {
                ui.set_min_width(220.0);
                for (filter, short, _full, count) in &tabs {
                    let label = format!("{short} ({count})");
                    if menu::check(ui, &label, active_tab == *filter).clicked() {
                        app.autoruns.filter = *filter;
                        ui.close();
                    }
                }
            },
        );
        resp.on_hover_text(i18n::tr(K::AutorunsAllCategories));
    });

    // ---- toolbar ----
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        if ui.small_button(i18n::tr(K::AutorunsRefresh)).clicked() {
            app.autoruns.request_refresh();
        }
        if ui.small_button(i18n::tr(K::AutorunsExport)).clicked() {
            // No save-dialog action exists on the platform layer; the export
            // copies the visible rows as CSV to the clipboard instead.
            let csv = export_csv(&entries, &app.autoruns.view.rows);
            let n = app
                .autoruns
                .view
                .rows
                .iter()
                .filter(|r| matches!(r, DisplayRow::Entry(_)))
                .count();
            ui.ctx().copy_text(csv);
            app.shared
                .toast(i18n::trf(K::AutorunsExported, &[&n.to_string()]));
        }
        ui.separator();
        let unsigned = app.autoruns.unsigned_only;
        if ui
            .selectable_label(unsigned, i18n::tr(K::AutorunsUnsignedOnly))
            .clicked()
        {
            app.autoruns.unsigned_only = !unsigned;
        }
        let hide_dis = app.autoruns.hide_disabled;
        if ui
            .selectable_label(hide_dis, i18n::tr(K::AutorunsHideDisabled))
            .clicked()
        {
            app.autoruns.hide_disabled = !hide_dis;
        }
        let grouped = app.autoruns.sort.is_none();
        if ui
            .selectable_label(grouped, i18n::tr(K::AutorunsGrouped))
            .clicked()
        {
            app.autoruns.sort = None;
        }
        ui.separator();
        let mut hide_ms = app.shared.settings.autoruns_hide_microsoft;
        if ui
            .checkbox(&mut hide_ms, i18n::tr(K::AutorunsHideMicrosoft))
            .changed()
        {
            app.shared.settings.autoruns_hide_microsoft = hide_ms;
            app.save_settings();
        }
        let mut hide_win = app.shared.settings.autoruns_hide_windows;
        if ui
            .checkbox(&mut hide_win, i18n::tr(K::AutorunsHideWindows))
            .changed()
        {
            app.shared.settings.autoruns_hide_windows = hide_win;
            app.save_settings();
        }
    });
    ui.add_space(2.0);
    ui.separator();
    ui.add_space(2.0);

    // ---- table, detail panel, status bar ----
    let detail_h = if app.autoruns.details_open {
        DETAIL_H
    } else {
        0.0
    };
    let table_h = (ui.available_height() - STATUS_H - detail_h).max(120.0);
    // The row density setting is shared with the basic Startup view: the
    // row-spacing menu in the tab header targets "startup".
    let row_h = app.row_height("startup");
    let size = egui::vec2(ui.available_width(), table_h);
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(size);
        let mut table = app.make_table(TABLE_ID, columns()).with_row_height(row_h);
        if tablekit::auto_fit_wanted(ui) {
            let mut fit: Vec<f32> = table
                .cols
                .iter()
                .map(|c| tablekit::text_width(ui, c.label, tablekit::FONT_HDR_LABEL) + 28.0)
                .collect();
            // The checkbox and icon columns stay narrow.
            fit[COL_ENABLED] = 40.0;
            fit[COL_ICON] = 40.0;
            for row in &app.autoruns.view.rows {
                let DisplayRow::Entry(i) = row else {
                    continue;
                };
                let e = &entries[*i];
                let desc = e
                    .description
                    .as_deref()
                    .map(sanitized)
                    .unwrap_or(Cow::Borrowed("—"));
                let path_text = e.path.as_deref().or(e.command.as_deref()).unwrap_or("—");
                let values = [
                    e.name.as_str(),
                    desc.as_ref(),
                    e.publisher.as_deref().unwrap_or("—"),
                    sig_label(&e.signature),
                    path_text,
                    e.location.as_str(),
                ];
                for (k, v) in values.iter().enumerate() {
                    fit[COL_ENTRY + k] = fit[COL_ENTRY + k]
                        .max(tablekit::text_width(ui, v, tablekit::FONT_ROW) + 22.0);
                }
            }
            // The entry column also carries the checkbox, icon and indent.
            fit[COL_ENTRY] += 46.0;
            table.apply_auto_fit(fit);
        }

        let avail = tablekit::table_avail(ui);
        let sort_arg = app.autoruns.sort.map(|s| (s.column, s.ascending));
        let view_rows = &app.autoruns.view.rows;
        let row_count = view_rows.len();
        let filters_active = app.autoruns.unsigned_only
            || app.autoruns.hide_disabled
            || app.shared.settings.autoruns_hide_microsoft
            || app.shared.settings.autoruns_hide_windows
            || app.autoruns.filter != CategoryFilter::All;
        let empty_msg =
            (row_count == 0 && (!q.is_empty() || filters_active)).then_some(i18n::tr(K::NoMatches));

        let mut toggle_group: Option<String> = None;
        let mut open_loc: Option<String> = None;
        let mut open_props: Option<String> = None;
        let mut open_url: Option<String> = None;

        let clicked = tablekit::scrolled_rows(
            TABLE_ID,
            ui,
            &pal,
            &mut table,
            avail,
            sort_arg,
            None,
            row_count,
            empty_msg,
            None,
            None,
            |ui, table, _avail, _content_w, range| {
                let dark = ui.visuals().dark_mode;
                for ri in range {
                    match &view_rows[ri] {
                        DisplayRow::GroupHeader {
                            key,
                            label,
                            count,
                            collapsed,
                        } => {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(table.total_width(), table.row_h),
                                egui::Sense::click(),
                            );
                            ui.painter().rect_filled(rect, 0.0, pal.card_bg);
                            if resp.hovered() {
                                ui.painter().rect_filled(
                                    rect,
                                    0.0,
                                    pal.accent.gamma_multiply(0.08),
                                );
                            }
                            let chev = if *collapsed {
                                Icon::ChevronRight
                            } else {
                                Icon::ChevronDown
                            };
                            icons::draw_at(
                                ui,
                                egui::Rect::from_center_size(
                                    egui::pos2(rect.left() + 16.0, rect.center().y),
                                    egui::vec2(16.0, 16.0),
                                ),
                                chev,
                                pal.text_dim,
                            );
                            ui.painter().text(
                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                format!("{label} ({count})"),
                                egui::FontId::proportional(tablekit::FONT_ROW),
                                pal.text,
                            );
                            table.describe_row(ui, &resp, label, ri);
                            if resp.clicked() {
                                toggle_group = Some(key.clone());
                            }
                        }
                        DisplayRow::Entry(i) => {
                            let e = &entries[*i];
                            let selected = app.autoruns.selected.as_deref() == Some(e.id.as_str());
                            let (rect, resp) = table.row(ui, &pal, selected, &e.id);
                            table.describe_row(ui, &resp, &e.name, ri);

                            // Signature color coding: red tint + left danger
                            // bar for unsigned, orange tint for third-party
                            // signed. The selection fill wins over the tint.
                            if !selected {
                                match e.signature.as_str() {
                                    "Unsigned" => {
                                        ui.painter().rect_filled(
                                            rect,
                                            0.0,
                                            egui::Color32::from_rgba_unmultiplied(190, 50, 50, 38),
                                        );
                                        let bar = egui::Rect::from_min_size(
                                            rect.left_top(),
                                            egui::vec2(3.0, rect.height()),
                                        );
                                        ui.painter().rect_filled(
                                            bar,
                                            0.0,
                                            sig_color("Unsigned", &pal, dark),
                                        );
                                    }
                                    "Signed" => {
                                        ui.painter().rect_filled(
                                            rect,
                                            0.0,
                                            egui::Color32::from_rgba_unmultiplied(230, 162, 60, 24),
                                        );
                                    }
                                    _ => {}
                                }
                            }

                            // Enabled checkbox (display only: no platform
                            // action toggles arbitrary autoruns entries).
                            let cb_cell = table.col_rect(COL_ENABLED, rect);
                            let side = 14.0_f32.min(table.row_h - 6.0);
                            let box_rect = egui::Rect::from_center_size(
                                egui::pos2(cb_cell.center().x, rect.center().y),
                                egui::vec2(side, side),
                            );
                            let box_color = if e.enabled { pal.accent } else { pal.text_dim };
                            ui.painter().rect_stroke(
                                box_rect,
                                2.0,
                                egui::Stroke::new(1.0, box_color),
                                egui::StrokeKind::Inside,
                            );
                            if e.enabled {
                                icons::draw_at(ui, box_rect.shrink(2.5), Icon::Check, box_color);
                            }

                            // Shell icon via the frame-memoized cache lookup.
                            let icon_cell = table.col_rect(COL_ICON, rect);
                            let tex = table.row_icon(
                                ui.ctx(),
                                &app.shared.icons,
                                &app.actions,
                                e.path.as_deref(),
                            );
                            if let Some(tex) = tex {
                                let side = table.icon_side();
                                let r = egui::Rect::from_center_size(
                                    egui::pos2(icon_cell.center().x, rect.center().y),
                                    egui::vec2(side, side),
                                );
                                ui.painter_at(icon_cell).image(
                                    tex.id(),
                                    r,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }

                            // Entry name: indented under group headers,
                            // struck through when disabled.
                            let indent = if app.autoruns.sort.is_none() {
                                12.0
                            } else {
                                0.0
                            };
                            let name_color = if e.enabled { pal.text } else { pal.text_dim };
                            let name_trunc =
                                name_cell(table, ui, rect, &e.name, name_color, !e.enabled, indent);

                            let desc = e
                                .description
                                .as_deref()
                                .map(sanitized)
                                .unwrap_or(Cow::Borrowed("—"));
                            let desc_trunc = table.text_cell(
                                ui,
                                rect,
                                COL_DESCRIPTION,
                                desc.as_ref(),
                                &pal,
                                e.description.is_none(),
                            );
                            let pub_trunc = table.text_cell(
                                ui,
                                rect,
                                COL_PUBLISHER,
                                e.publisher.as_deref().unwrap_or("—"),
                                &pal,
                                e.publisher.is_none(),
                            );

                            let sig_cell = table.col_rect(COL_SIGNATURE, rect);
                            table.describe_cell(ui, COL_SIGNATURE, sig_label(&e.signature));
                            ui.painter_at(sig_cell).text(
                                egui::pos2(sig_cell.left() + 10.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                sig_label(&e.signature),
                                egui::FontId::proportional(tablekit::FONT_ROW),
                                sig_color(&e.signature, &pal, dark),
                            );

                            let (path_text, path_dim) = match (&e.path, &e.command) {
                                (Some(p), _) => (p.as_str(), false),
                                (None, Some(c)) => (c.as_str(), true),
                                (None, None) => ("—", true),
                            };
                            let path_trunc =
                                table.text_cell(ui, rect, COL_PATH, path_text, &pal, path_dim);
                            let loc_trunc =
                                table.text_cell(ui, rect, COL_LOCATION, &e.location, &pal, true);

                            // Tooltips only on cells whose text is clipped.
                            let pointer = ui.ctx().pointer_latest_pos();
                            let over = |col: usize| {
                                pointer.is_some_and(|p| table.col_rect(col, rect).contains(p))
                            };
                            let tip: Option<&str> = if name_trunc && over(COL_ENTRY) {
                                Some(e.name.as_str())
                            } else if desc_trunc && over(COL_DESCRIPTION) {
                                Some(desc.as_ref())
                            } else if pub_trunc && over(COL_PUBLISHER) {
                                e.publisher.as_deref()
                            } else if path_trunc && over(COL_PATH) {
                                Some(path_text)
                            } else if loc_trunc && over(COL_LOCATION) {
                                Some(e.location.as_str())
                            } else {
                                None
                            };
                            let resp = match tip {
                                Some(t) => resp.on_hover_text(t),
                                None => resp,
                            };

                            if resp.clicked() || resp.secondary_clicked() {
                                app.autoruns.selected = Some(e.id.clone());
                            }

                            let path = e.path.clone();
                            let name = e.name.clone();
                            let copy_line = format!(
                                "{}\t{}\t{}\t{}\t{}",
                                e.name,
                                e.publisher.as_deref().unwrap_or(""),
                                sig_label(&e.signature),
                                path_text,
                                e.location
                            );
                            menu::context_menu_kb(&resp, false, |ui| {
                                ui.set_min_width(180.0);
                                if menu::item_enabled(
                                    ui,
                                    i18n::tr(K::OpenFileLocation),
                                    path.is_some(),
                                )
                                .clicked()
                                    && let Some(p) = &path
                                {
                                    open_loc = Some(p.clone());
                                    ui.close();
                                }
                                if menu::item_enabled(ui, i18n::tr(K::Properties), path.is_some())
                                    .clicked()
                                    && let Some(p) = &path
                                {
                                    open_props = Some(p.clone());
                                    ui.close();
                                }
                                if menu::item(ui, i18n::tr(K::OnlineSearch)).clicked() {
                                    open_url = Some(crate::search::online_search_url(&name));
                                    ui.close();
                                }
                                if menu::item(ui, i18n::tr(K::Copy)).clicked() {
                                    ui.ctx().copy_text(copy_line.clone());
                                    ui.close();
                                }
                                if path.is_some() && menu::item(ui, i18n::tr(K::CopyPath)).clicked()
                                {
                                    ui.ctx().copy_text(path.clone().unwrap_or_default());
                                    ui.close();
                                }
                            });
                        }
                    }
                }
            },
        );

        if let Some(col) = clicked {
            // The icon column carries no sortable value.
            if col != COL_ICON {
                app.autoruns.sort = Some(match app.autoruns.sort {
                    Some(s) => {
                        let mut s = s;
                        s.clicked(col, false);
                        s
                    }
                    None => tablekit::SortState::new(col, true),
                });
            }
        }
        if let Some(key) = toggle_group {
            app.autoruns.toggle_collapsed(&key);
        }
        app.persist_table(&table);

        if let Some(p) = open_loc {
            let actions = app.actions.clone();
            app.run_shell_action(ui.ctx(), move || actions.open_file_location(&p));
        }
        if let Some(p) = open_props {
            let actions = app.actions.clone();
            app.run_shell_action(ui.ctx(), move || actions.open_properties(&p));
        }
        if let Some(u) = open_url {
            let actions = app.actions.clone();
            app.run_shell_action(ui.ctx(), move || actions.open_url(&u));
        }
    });

    // ---- bottom detail panel ----
    if app.autoruns.details_open {
        let size = egui::vec2(ui.available_width(), DETAIL_H);
        ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_size(size);
            let bg = ui.min_rect();
            ui.painter().rect_filled(bg, 0.0, pal.card_bg);
            ui.painter().line_segment(
                [bg.left_top(), bg.right_top()],
                egui::Stroke::new(1.0, pal.stroke),
            );
            ui.add_space(4.0);
            let selected = app
                .autoruns
                .selected
                .as_deref()
                .and_then(|id| entries.iter().find(|e| e.id == id));
            match selected {
                None => {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(i18n::tr(K::AutorunsNoSelection))
                                .color(pal.text_dim),
                        );
                    });
                }
                Some(e) => {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(&e.name).strong());
                        ui.label(
                            egui::RichText::new(format!("· {}", category_label(e.category)))
                                .color(pal.text_dim),
                        );
                        ui.colored_label(
                            sig_color(&e.signature, &pal, ui.visuals().dark_mode),
                            sig_label(&e.signature),
                        );
                        ui.label(
                            egui::RichText::new(if e.enabled {
                                i18n::tr(K::EnabledWord)
                            } else {
                                i18n::tr(K::DisabledWord)
                            })
                            .color(pal.text_dim),
                        );
                    });
                    egui::ScrollArea::vertical()
                        .max_height(DETAIL_H - 32.0)
                        .show(ui, |ui| {
                            detail_row(
                                ui,
                                &pal,
                                i18n::tr(K::AutorunsPropPath),
                                e.path.as_deref().unwrap_or("—"),
                            );
                            detail_row(
                                ui,
                                &pal,
                                i18n::tr(K::PropCommand),
                                e.command.as_deref().unwrap_or("—"),
                            );
                            detail_row(ui, &pal, i18n::tr(K::PropLocation), &e.location);
                            detail_row(
                                ui,
                                &pal,
                                i18n::tr(K::AutorunsPropDescription),
                                e.description.as_deref().unwrap_or("—"),
                            );
                        });
                }
            }
        });
    }

    // ---- status bar ----
    let total = app.autoruns.view.total;
    let visible = app.autoruns.view.visible;
    let size = egui::vec2(ui.available_width(), STATUS_H);
    ui.allocate_ui_with_layout(
        size,
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(size);
            let bg = ui.min_rect();
            ui.painter().line_segment(
                [bg.left_top(), bg.right_top()],
                egui::Stroke::new(1.0, pal.stroke),
            );
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(i18n::trf(
                    K::AutorunsStatusCounts,
                    &[&total.to_string(), &visible.to_string()],
                ))
                .size(11.5)
                .color(pal.text_dim),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(8.0);
                let open = app.autoruns.details_open;
                let label = format!(
                    "{} {}",
                    i18n::tr(K::AutorunsDetails),
                    if open { "▼" } else { "▲" }
                );
                if ui.small_button(label).clicked() {
                    app.autoruns.details_open = !open;
                }
                if app.autoruns.poll.busy() {
                    ui.add_space(6.0);
                    ui.add(egui::Spinner::new());
                }
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        category: AutorunCategory,
        name: &str,
        signature: &str,
        path: Option<&str>,
    ) -> AutorunEntry {
        AutorunEntry {
            id: format!("{}:{}", category.as_str(), name),
            category,
            name: name.to_string(),
            path: path.map(str::to_string),
            command: None,
            publisher: None,
            signature: signature.to_string(),
            enabled: true,
            location: "test".to_string(),
            description: None,
        }
    }

    fn opts(tab: CategoryFilter) -> ViewOptions {
        ViewOptions {
            tab,
            hide_microsoft: false,
            hide_windows: false,
            unsigned_only: false,
            hide_disabled: false,
            sort: None,
        }
    }

    #[test]
    fn hide_microsoft_filter_drops_microsoft_signed_entries() {
        let ms = entry(AutorunCategory::Logon, "ms", "Microsoft", None);
        let third_party = entry(AutorunCategory::Logon, "app", "Signed", None);
        assert!(is_hidden_by_filter(&ms, true, false));
        assert!(!is_hidden_by_filter(&ms, false, false));
        assert!(!is_hidden_by_filter(&third_party, true, false));
    }

    #[test]
    fn hide_windows_filter_drops_entries_under_the_windows_dir() {
        let win = entry(
            AutorunCategory::KnownDLLs,
            "kernel32",
            "Microsoft",
            Some(r"C:\Windows\System32\kernel32.dll"),
        );
        let vendor = entry(
            AutorunCategory::KnownDLLs,
            "vendor",
            "Signed",
            Some(r"C:\Vendor\vendor.dll"),
        );
        assert!(is_hidden_by_filter(&win, false, true));
        assert!(!is_hidden_by_filter(&win, false, false));
        assert!(!is_hidden_by_filter(&vendor, false, true));
        // No path means the Windows filter cannot apply.
        let no_path = entry(AutorunCategory::IFEO, "app.exe", "Unknown", None);
        assert!(!is_hidden_by_filter(&no_path, false, true));
    }

    #[test]
    fn hide_windows_filter_ignores_sibling_directories_of_the_windows_dir() {
        // C:\WindowsApps must not match the C:\Windows prefix; the same
        // holds for a sibling of whatever SystemRoot the machine uses.
        // Both assertions fail without the trailing backslash on the
        // SystemRoot prefix.
        let store_app = entry(
            AutorunCategory::Logon,
            "storeapp",
            "Signed",
            Some(r"C:\WindowsApps\Vendor.App\app.dll"),
        );
        assert!(!is_hidden_by_filter(&store_app, false, true));
        if let Ok(win_dir) = std::env::var("SystemRoot") {
            let sibling = format!("{}Apps\\app.dll", win_dir.trim_end_matches('\\'));
            let sibling_entry = entry(
                AutorunCategory::Logon,
                "sibling",
                "Signed",
                Some(sibling.as_str()),
            );
            assert!(!is_hidden_by_filter(&sibling_entry, false, true));
        }
    }

    #[test]
    fn category_filter_narrows_to_one_category() {
        let logon = entry(AutorunCategory::Logon, "run", "Signed", None);
        let ifeo = entry(AutorunCategory::IFEO, "app.exe", "Unknown", None);
        let q = Query::new("");
        assert!(matches_filters(
            &logon,
            CategoryFilter::All,
            &q,
            false,
            false
        ));
        assert!(matches_filters(
            &logon,
            CategoryFilter::One(AutorunCategory::Logon),
            &q,
            false,
            false
        ));
        assert!(!matches_filters(
            &logon,
            CategoryFilter::One(AutorunCategory::IFEO),
            &q,
            false,
            false
        ));
        assert!(matches_filters(
            &ifeo,
            CategoryFilter::One(AutorunCategory::IFEO),
            &q,
            false,
            false
        ));
    }

    #[test]
    fn search_matches_name_publisher_path_and_location() {
        let mut e = entry(
            AutorunCategory::Explorer,
            "My BHO",
            "Signed",
            Some(r"C:\Vendor\bho.dll"),
        );
        e.publisher = Some("Vendor Inc".to_string());
        e.location = r"HKLM\...\Browser Helper Objects".to_string();
        assert!(matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("bho"),
            false,
            false
        ));
        assert!(matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("vendor"),
            false,
            false
        ));
        assert!(matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("helper"),
            false,
            false
        ));
        assert!(!matches_filters(
            &e,
            CategoryFilter::All,
            &Query::new("zzz"),
            false,
            false
        ));
    }

    #[test]
    fn every_category_has_a_label_key() {
        // Exhaustive match: adding a category without a label fails to compile.
        for cat in AutorunCategory::ALL {
            let _ = category_label_key(cat);
        }
    }

    #[test]
    fn every_category_has_a_short_label_key() {
        // Exhaustive match: adding a category without a tab label fails to compile.
        for cat in AutorunCategory::ALL {
            let _ = short_label_key(cat);
        }
    }

    #[test]
    fn tab_order_covers_every_category_exactly_once() {
        assert_eq!(TAB_ORDER.len(), AutorunCategory::ALL.len());
        for cat in AutorunCategory::ALL {
            assert_eq!(
                TAB_ORDER.iter().filter(|c| **c == cat).count(),
                1,
                "category {cat:?} missing or duplicated in TAB_ORDER"
            );
        }
    }

    #[test]
    fn the_column_ids_are_the_columns_in_order() {
        let ids: Vec<&str> = columns().iter().map(|column| column.id).collect();
        assert_eq!(ids, COLUMN_IDS);
    }

    #[test]
    fn grouped_everything_model_groups_by_category_in_tab_order() {
        let entries = vec![
            entry(AutorunCategory::Services, "svc", "Signed", None),
            entry(AutorunCategory::Logon, "run", "Signed", None),
            entry(AutorunCategory::Drivers, "drv", "Signed", None),
        ];
        let model = build_display_model(
            &entries,
            &Query::new(""),
            &opts(CategoryFilter::All),
            &HashSet::new(),
        );
        let headers: Vec<&str> = model
            .rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::GroupHeader { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        // TAB_ORDER puts Logon before Services before Drivers.
        assert_eq!(
            headers,
            vec![
                category_label(AutorunCategory::Logon),
                category_label(AutorunCategory::Services),
                category_label(AutorunCategory::Drivers),
            ]
        );
        // Each header is followed by its entry row.
        assert_eq!(model.rows.len(), 6);
        assert!(matches!(model.rows[1], DisplayRow::Entry(_)));
        assert_eq!(model.visible, 3);
        assert_eq!(model.total, 3);
    }

    #[test]
    fn collapsed_group_keeps_its_header_without_entries() {
        let entries = vec![entry(AutorunCategory::Logon, "run", "Signed", None)];
        let mut collapsed = HashSet::new();
        collapsed.insert(format!("cat:{}", AutorunCategory::Logon.as_str()));
        let model = build_display_model(
            &entries,
            &Query::new(""),
            &opts(CategoryFilter::All),
            &collapsed,
        );
        assert_eq!(model.rows.len(), 1);
        assert!(matches!(
            &model.rows[0],
            DisplayRow::GroupHeader {
                collapsed: true,
                ..
            }
        ));
    }

    #[test]
    fn single_category_tab_groups_by_location() {
        let mut a = entry(AutorunCategory::Logon, "a", "Signed", None);
        a.location = r"HKCU\...\Run".to_string();
        let mut b = entry(AutorunCategory::Logon, "b", "Signed", None);
        b.location = r"HKLM\...\Run".to_string();
        let mut c = entry(AutorunCategory::Logon, "c", "Signed", None);
        c.location = r"HKCU\...\Run".to_string();
        let entries = vec![a, b, c];
        let model = build_display_model(
            &entries,
            &Query::new(""),
            &opts(CategoryFilter::One(AutorunCategory::Logon)),
            &HashSet::new(),
        );
        let headers: Vec<(&str, usize)> = model
            .rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::GroupHeader { label, count, .. } => Some((label.as_str(), *count)),
                _ => None,
            })
            .collect();
        // First-appearance order, members counted per location.
        assert_eq!(headers, vec![(r"HKCU\...\Run", 2), (r"HKLM\...\Run", 1)]);
        assert_eq!(model.rows.len(), 5);
    }

    #[test]
    fn flat_sort_model_has_no_headers_and_orders_rows() {
        let entries = vec![
            entry(AutorunCategory::Logon, "beta", "Signed", None),
            entry(AutorunCategory::Logon, "Alpha", "Signed", None),
        ];
        let mut o = opts(CategoryFilter::All);
        o.sort = Some(tablekit::SortState::new(2, true));
        let model = build_display_model(&entries, &Query::new(""), &o, &HashSet::new());
        assert_eq!(model.rows.len(), 2);
        assert!(model.rows.iter().all(|r| matches!(r, DisplayRow::Entry(_))));
        let DisplayRow::Entry(first) = model.rows[0] else {
            panic!("expected an entry row");
        };
        assert_eq!(entries[first].name, "Alpha");

        // Descending reverses the order.
        o.sort = Some(tablekit::SortState::new(2, false));
        let model = build_display_model(&entries, &Query::new(""), &o, &HashSet::new());
        let DisplayRow::Entry(first) = model.rows[0] else {
            panic!("expected an entry row");
        };
        assert_eq!(entries[first].name, "beta");
    }

    #[test]
    fn unsigned_only_and_hide_disabled_chips_filter_entries() {
        let mut unsigned = entry(AutorunCategory::Logon, "u", "Unsigned", None);
        unsigned.enabled = false;
        let signed = entry(AutorunCategory::Logon, "s", "Signed", None);
        let q = Query::new("");
        assert!(entry_visible(
            &unsigned,
            CategoryFilter::All,
            &q,
            false,
            false,
            true,
            false
        ));
        assert!(!entry_visible(
            &unsigned,
            CategoryFilter::All,
            &q,
            false,
            false,
            true,
            true
        ));
        assert!(!entry_visible(
            &signed,
            CategoryFilter::All,
            &q,
            false,
            false,
            true,
            false
        ));
        assert!(entry_visible(
            &signed,
            CategoryFilter::All,
            &q,
            false,
            false,
            false,
            false
        ));
    }

    #[test]
    fn tab_counts_reflect_the_non_category_filters() {
        let entries = vec![
            entry(AutorunCategory::Logon, "a", "Signed", None),
            entry(AutorunCategory::Logon, "b", "Unsigned", None),
            entry(AutorunCategory::Services, "c", "Signed", None),
        ];
        let mut o = opts(CategoryFilter::All);
        o.unsigned_only = true;
        let model = build_display_model(&entries, &Query::new(""), &o, &HashSet::new());
        assert_eq!(model.counts[0], 1);
        let logon_pos = TAB_ORDER
            .iter()
            .position(|c| *c == AutorunCategory::Logon)
            .unwrap();
        assert_eq!(model.counts[1 + logon_pos], 1);
        let svc_pos = TAB_ORDER
            .iter()
            .position(|c| *c == AutorunCategory::Services)
            .unwrap();
        assert_eq!(model.counts[1 + svc_pos], 0);
        assert_eq!(model.total, 3);
        assert_eq!(model.visible, 1);
    }

    #[test]
    fn sanitized_collapses_line_breaks_to_middots() {
        assert_eq!(sanitized("a\nb\r\nc").as_ref(), "a · b · c");
        assert_eq!(sanitized("single line").as_ref(), "single line");
        assert_eq!(sanitized("\nleading").as_ref(), "leading");
        assert_eq!(sanitized("trailing\n").as_ref(), "trailing");
    }

    #[test]
    fn export_csv_escapes_quotes_commas_and_newlines() {
        let mut e = entry(
            AutorunCategory::Logon,
            "App, Inc",
            "Signed",
            Some(r"C:\a\b.exe"),
        );
        e.publisher = Some("Say \"hi\"".to_string());
        e.description = Some("line1\nline2".to_string());
        let entries = vec![e];
        let csv = export_csv(&entries, &[DisplayRow::Entry(0)]);
        assert!(csv.contains("\"App, Inc\""));
        assert!(csv.contains("\"Say \"\"hi\"\"\""));
        assert!(csv.contains("\"line1\nline2\""));
    }

    #[test]
    fn export_csv_skips_group_headers() {
        let entries = vec![entry(AutorunCategory::Logon, "app", "Signed", None)];
        let rows = vec![
            DisplayRow::GroupHeader {
                key: "k".to_string(),
                label: "L".to_string(),
                count: 1,
                collapsed: false,
            },
            DisplayRow::Entry(0),
        ];
        // Header line + exactly one entry line.
        assert_eq!(export_csv(&entries, &rows).lines().count(), 2);
    }
}
