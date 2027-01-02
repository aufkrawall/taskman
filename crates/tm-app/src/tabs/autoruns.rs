//! Advanced autoruns view: every autostart extensibility point (Winlogon,
//! IFEO, AppInit DLLs, KnownDLLs, LSA, network providers, print monitors,
//! Explorer extensions, scheduled tasks, services, drivers, codecs, Winsock
//! LSPs) plus the basic Run-key/Startup-folder entries.
//!
//! Layout: a category strip, a row of filters, a virtualized `tablekit` table
//! and a detail card for the selected entry. Grouped mode shows collapsible
//! headings (categories on Everything, locations on a single category);
//! clicking a column header switches to flat sorted rows.
//!
//! The entries appear as soon as they are read; signatures, descriptions and
//! publishers follow once the images are verified.
//!
//! Shown inside the Startup tab while `settings.startup_advanced_view` is on.

use eframe::egui;
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tm_core::i18n::{self, K};
use tm_core::model::{AutorunCategory, AutorunEntry, AutorunSwitch};

use crate::app::TaskManApp;
use crate::icons::{self, Icon};
use crate::search::{self, Query};
use crate::tabs::inspector::{self, Poll};
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, TmColumn, TmTable};

/// Refresh at most this often; the registry scan is read-only but not free.
const REFRESH_FLOOR: Duration = Duration::from_secs(30);

/// Must equal `Tab::Startup.key()`: the table takes keyboard focus under this
/// id, and the shell sends focus to the tab's key.
const TABLE_ID: &str = "startup";

/// Where the column widths are stored: the basic view has `TABLE_ID`.
const WIDTHS_ID: &str = "autoruns";

/// Column indices in `columns()` order.
const COL_ENTRY: usize = 0;
const COL_STATUS: usize = 1;
const COL_DESCRIPTION: usize = 2;
const COL_PUBLISHER: usize = 3;
const COL_SIGNATURE: usize = 4;
const COL_PATH: usize = 5;
const COL_LOCATION: usize = 6;

/// Category tabs in triage order (Sysinternals Autoruns order, not enum
/// order): the categories a user triages first come first.
const TAB_ORDER: [AutorunCategory; 17] = [
    AutorunCategory::Logon,
    AutorunCategory::Explorer,
    AutorunCategory::ScheduledTasks,
    AutorunCategory::Services,
    AutorunCategory::Drivers,
    AutorunCategory::Office,
    AutorunCategory::Winlogon,
    AutorunCategory::BootExecute,
    AutorunCategory::IFEO,
    AutorunCategory::AppInitDLLs,
    AutorunCategory::KnownDLLs,
    AutorunCategory::Lsa,
    AutorunCategory::NetworkProviders,
    AutorunCategory::PrintMonitors,
    AutorunCategory::Codecs,
    AutorunCategory::Winsock,
    AutorunCategory::Wmi,
];

/// Height of the category strip.
const STRIP_H: f32 = 32.0;
/// Height of a filter chip.
const CHIP_H: f32 = 26.0;
/// Height of the detail card, without the gaps around it.
const DETAIL_H: f32 = 132.0;
/// Left edge of the page's own controls, in line with the page title.
const INSET: f32 = 10.0;
/// Where a row's text starts, behind the chevron and icon columns. The same
/// place as on the basic view and the Processes page.
const TEXT_X: f32 = 56.0;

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
    /// Full-width collapsible heading (height == row_h so virtualization
    /// stays exact).
    GroupHeader {
        key: String,
        label: String,
        count: usize,
        collapsed: bool,
    },
    /// Index into the scan's `Vec<AutorunEntry>`.
    Entry(usize),
    /// Blank one-row gap separating categories on the "Everything" view.
    /// Non-interactive and skipped by selection and keyboard navigation.
    Spacer,
}

impl DisplayRow {
    fn is_selectable(&self) -> bool {
        !matches!(self, Self::Spacer)
    }

    /// What the page selects the row by.
    fn key<'a>(&'a self, entries: &'a [AutorunEntry]) -> &'a str {
        match self {
            Self::GroupHeader { key, .. } => key,
            Self::Entry(i) => &entries[*i].id,
            Self::Spacer => "",
        }
    }

    fn name<'a>(&'a self, entries: &'a [AutorunEntry]) -> &'a str {
        match self {
            Self::GroupHeader { label, .. } => label,
            Self::Entry(i) => &entries[*i].name,
            Self::Spacer => "",
        }
    }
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
    counts: [usize; TAB_ORDER.len() + 1],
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
    counts: [usize; TAB_ORDER.len() + 1],
    total: usize,
    visible: usize,
    /// Some images are still to be read.
    verifying: bool,
}

pub struct State {
    poll: Poll<Vec<AutorunEntry>>,
    rows: Option<Result<Arc<Vec<AutorunEntry>>, String>>,
    stale: Option<String>,
    filter: CategoryFilter,
    /// Bring the active category into view on the next frame.
    reveal_filter: bool,
    /// [`DisplayRow::key`] of the selected row.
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
    /// Set by a finished enable/disable write: the list is read again.
    changed: Arc<AtomicBool>,
    /// The entry whose disabling waits for a confirmation.
    pub pending_disable: Option<AutorunEntry>,
    /// The entry whose permanent deletion waits for a confirmation.
    pub pending_delete: Option<AutorunEntry>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            poll: Poll::default(),
            rows: None,
            stale: None,
            filter: CategoryFilter::All,
            reveal_filter: false,
            selected: None,
            collapsed: HashSet::new(),
            collapse_gen: 0,
            sort: None,
            unsigned_only: false,
            hide_disabled: false,
            details_open: true,
            generation: 0,
            view: ViewCache::default(),
            changed: Arc::default(),
            pending_disable: None,
            pending_delete: None,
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

    #[cfg(test)]
    pub(crate) fn selected_key(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    fn set_filter(&mut self, filter: CategoryFilter) {
        self.filter = filter;
        self.reveal_filter = true;
    }

    /// The selection moved without a click: scroll it into view.
    fn select(&mut self, ctx: &egui::Context, key: String) {
        tablekit::request_row_scroll(ctx, TABLE_ID, tablekit::stable_key(key.as_str()));
        self.selected = Some(key);
    }

    pub fn scroll_to_selection(&self, ctx: &egui::Context) {
        if let Some(key) = &self.selected {
            tablekit::request_row_scroll(ctx, TABLE_ID, tablekit::stable_key(key.as_str()));
        }
    }

    /// Enter in the global search: keep a selection that matches, otherwise
    /// take the first entry the table shows for `q`.
    pub fn commit_search(
        &mut self,
        ctx: &egui::Context,
        q: &Query,
        settings: &tm_core::settings::Settings,
    ) {
        let Some(Ok(entries)) = self.rows.clone() else {
            return;
        };
        let model = build_display_model(&entries, q, &self.options(settings), &self.collapsed);
        let mut shown = model.rows.iter().filter_map(|row| match row {
            DisplayRow::Entry(i) => Some(entries[*i].id.as_str()),
            DisplayRow::GroupHeader { .. } | DisplayRow::Spacer => None,
        });
        let first = shown.clone().next();
        let current = self.selected.as_deref();
        let key = shown.find(|id| Some(*id) == current).or(first);
        if let Some(key) = key.map(str::to_owned) {
            self.select(ctx, key);
        }
    }

    fn options(&self, settings: &tm_core::settings::Settings) -> ViewOptions {
        ViewOptions {
            tab: self.filter,
            hide_microsoft: settings.autoruns_hide_microsoft,
            hide_windows: settings.autoruns_hide_windows,
            unsigned_only: self.unsigned_only,
            hide_disabled: self.hide_disabled,
            sort: self.sort,
        }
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
        AutorunCategory::BootExecute => K::AutorunsCategoryBootExecute,
        AutorunCategory::Wmi => K::AutorunsCategoryWmi,
        AutorunCategory::Office => K::AutorunsCategoryOffice,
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
        AutorunCategory::BootExecute => K::AutorunsTabBootExecute,
        AutorunCategory::Wmi => K::AutorunsTabWmi,
        AutorunCategory::Office => K::AutorunsTabOffice,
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
        AutorunEntry::SIGNATURE_PENDING => i18n::tr(K::SigPending),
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
        COL_STATUS => a.enabled.cmp(&b.enabled),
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
    let mut counts = [0usize; TAB_ORDER.len() + 1];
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
                    if !rows.is_empty() {
                        rows.push(DisplayRow::Spacer);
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
        TmColumn::text("entry", i18n::tr(K::AutorunsColEntry), 300.0),
        TmColumn::text("status", i18n::tr(K::ColStatus), 95.0),
        TmColumn::text("description", i18n::tr(K::ColDescription), 230.0),
        TmColumn::text("publisher", i18n::tr(K::ColPublisher), 170.0),
        TmColumn::text("signature", i18n::tr(K::ColSignature), 110.0),
        TmColumn::text("path", i18n::tr(K::AutorunsColImagePath), 320.0),
        TmColumn::text("location", i18n::tr(K::AutorunsColLocation), 260.0),
    ]
}

fn status_label(enabled: bool) -> &'static str {
    i18n::tr(if enabled {
        K::EnabledWord
    } else {
        K::DisabledWord
    })
}

/// Why the entry cannot be switched to the other state, if it cannot.
fn switch_refusal(entry: &AutorunEntry) -> Option<K> {
    match entry.switch {
        AutorunSwitch::Free | AutorunSwitch::Risky => None,
        AutorunSwitch::Required => entry.enabled.then_some(K::AutorunsWhyRequired),
        AutorunSwitch::WindowsOwned => Some(K::AutorunsWhyWindowsOwned),
        AutorunSwitch::Unswitchable => Some(K::AutorunsWhyUnswitchable),
    }
}

/// Switch an entry to its other state, after a question where that can break
/// something.
fn toggle(app: &mut TaskManApp, ctx: &egui::Context, entry: &AutorunEntry) {
    if !app.actions.capabilities().startup_toggle || switch_refusal(entry).is_some() {
        return;
    }
    if entry.enabled && entry.switch == AutorunSwitch::Risky {
        app.autoruns.pending_disable = Some(entry.clone());
    } else {
        set_enabled(app, ctx, entry, !entry.enabled);
    }
}

/// Enable or disable an entry. The row follows at once; the list is read again
/// when the write is done, which also takes back a failed one.
fn set_enabled(app: &mut TaskManApp, ctx: &egui::Context, entry: &AutorunEntry, enabled: bool) {
    let id = entry.id.clone();
    let name = entry.name.clone();
    let actions = app.actions.clone();
    let changed = app.autoruns.changed.clone();
    let dispatched = app.run_action(
        ctx,
        move || format!("{name}: {}", status_label(enabled)),
        move || {
            let result = actions.set_autorun_enabled(&id, enabled);
            changed.store(true, Ordering::Release);
            result
        },
    );
    if dispatched
        && let Some(Ok(rows)) = &mut app.autoruns.rows
        && let Some(row) = Arc::make_mut(rows).iter_mut().find(|e| e.id == entry.id)
    {
        row.enabled = enabled;
        app.autoruns.generation = app.autoruns.generation.wrapping_add(1);
    }
}

/// The question before something is disabled that may be needed. The safe
/// answer has the keyboard.
pub fn disable_confirm_dialog(app: &mut TaskManApp, ctx: &egui::Context, pal: &theme::Palette) {
    let Some(entry) = app.autoruns.pending_disable.clone() else {
        return;
    };
    let restore_id = egui::Id::unique("autoruns-confirm-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }
    let focus_id = egui::Id::unique("autoruns-confirm-focus-primary");
    let keys = crate::app_ui::consume_dialog_keys(ctx, true);
    let mut focused = crate::app_ui::update_end_task_dialog_focus(
        ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false),
        keys.tab,
        keys.shift_tab,
        keys.left,
        keys.right,
    );
    let key_decision = crate::app_ui::dialog_key_decision(keys, focused, true);
    let mut clicked = crate::app_ui::DialogButtonClick::None;
    let mut open = true;
    egui::Window::new(i18n::tr(K::AutorunsRiskyTitle))
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(crate::app_ui::CONFIRM_DIALOG_SIZE)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(i18n::trf(K::AutorunsRiskyConfirm, &[&entry.name]));
            ui.add_space(8.0);
            clicked = crate::app_ui::dialog_button_row(
                ui,
                ctx,
                pal,
                i18n::tr(K::Cancel),
                Some((i18n::tr(K::DisableCmd), true)),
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
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
        app.autoruns.pending_disable = None;
    }
    if confirm && !cancel {
        set_enabled(app, ctx, &entry, false);
    }
}

/// Why the entry cannot be permanently deleted, if it cannot.
fn delete_refusal(entry: &AutorunEntry) -> Option<K> {
    match entry.switch {
        AutorunSwitch::Required => Some(K::AutorunsWhyRequired),
        AutorunSwitch::WindowsOwned => Some(K::AutorunsWhyWindowsOwned),
        AutorunSwitch::Unswitchable => Some(K::AutorunsWhyUnswitchable),
        AutorunSwitch::Free | AutorunSwitch::Risky => {
            if entry.id.starts_with("logon:package:") || entry.id.starts_with("winsock:") {
                Some(K::AutorunsWhyCannotDelete)
            } else {
                None
            }
        }
    }
}

/// Ask for confirmation before permanently deleting an autorun registration.
fn request_delete(app: &mut TaskManApp, entry: &AutorunEntry) {
    if !app.actions.capabilities().startup_toggle || delete_refusal(entry).is_some() {
        return;
    }
    app.autoruns.pending_delete = Some(entry.clone());
}

/// Permanently delete an entry. Removes it optimistically from the cached list
/// and re-scans once the write finishes (restoring the row on failure).
fn delete_entry(app: &mut TaskManApp, ctx: &egui::Context, entry: &AutorunEntry) {
    let id = entry.id.clone();
    let name = entry.name.clone();
    let actions = app.actions.clone();
    let changed = app.autoruns.changed.clone();
    let dispatched = app.run_action(
        ctx,
        move || format!("{name}: {}", i18n::tr(K::DeletedWord)),
        move || {
            let result = actions.delete_autorun(&id);
            changed.store(true, Ordering::Release);
            result
        },
    );
    if dispatched {
        if let Some(Ok(rows)) = &mut app.autoruns.rows {
            Arc::make_mut(rows).retain(|e| e.id != entry.id);
            app.autoruns.generation = app.autoruns.generation.wrapping_add(1);
        }
        if app.autoruns.selected.as_deref() == Some(entry.id.as_str()) {
            app.autoruns.selected = None;
        }
    }
}

/// Confirmation dialog before permanently deleting an autorun registration.
/// Cancel holds default keyboard focus.
pub fn delete_confirm_dialog(app: &mut TaskManApp, ctx: &egui::Context, pal: &theme::Palette) {
    let Some(entry) = app.autoruns.pending_delete.clone() else {
        return;
    };
    let restore_id = egui::Id::unique("autoruns-delete-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        let captured = crate::app_ui::capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }
    let focus_id = egui::Id::unique("autoruns-delete-focus-primary");
    let keys = crate::app_ui::consume_dialog_keys(ctx, true);
    let mut focused = crate::app_ui::update_end_task_dialog_focus(
        ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false),
        keys.tab,
        keys.shift_tab,
        keys.left,
        keys.right,
    );
    let key_decision = crate::app_ui::dialog_key_decision(keys, focused, true);
    let mut clicked = crate::app_ui::DialogButtonClick::None;
    let mut open = true;
    let body_key = if entry.switch == AutorunSwitch::Risky {
        K::AutorunsDeleteRiskyConfirm
    } else {
        K::AutorunsDeleteConfirm
    };
    egui::Window::new(i18n::tr(K::AutorunsDeleteTitle))
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(crate::app_ui::CONFIRM_DIALOG_SIZE)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(i18n::trf(body_key, &[&entry.name, &entry.location]));
            ui.add_space(8.0);
            clicked = crate::app_ui::dialog_button_row(
                ui,
                ctx,
                pal,
                i18n::tr(K::Cancel),
                Some((i18n::tr(K::DeleteCmd), true)),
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
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        crate::app_ui::restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
        app.autoruns.pending_delete = None;
    }
    if confirm && !cancel {
        delete_entry(app, ctx, &entry);
    }
}

/// Whether "Jump to entry…" has a registry key, folder/file, or Task
/// Scheduler destination for this entry.
fn can_jump_to_entry(entry: &AutorunEntry) -> bool {
    if entry.id.starts_with("wmi:") {
        return false;
    }
    if entry.id.starts_with("scheduled_task:")
        || entry.id.starts_with("profile:")
        || entry.id.starts_with("logon:")
    {
        return true;
    }
    let loc = entry.location.trim();
    loc.starts_with("HKLM\\")
        || loc.starts_with("HKCU\\")
        || loc.starts_with("HKCR\\")
        || loc.starts_with("HKU\\")
        || loc.starts_with("HKCC\\")
}

fn jump_to_entry(app: &mut TaskManApp, ctx: &egui::Context, entry: &AutorunEntry) {
    if !can_jump_to_entry(entry) {
        return;
    }
    let id = entry.id.clone();
    let location = entry.location.clone();
    let actions = app.actions.clone();
    app.run_shell_action(ctx, move || actions.jump_to_autorun_entry(&id, &location));
}

fn header(app: &mut TaskManApp, ui: &mut egui::Ui, pal: &theme::Palette) {
    let selected = app.autoruns.rows.as_ref().and_then(|rows| {
        let id = app.autoruns.selected.as_deref()?;
        rows.as_ref().ok()?.iter().find(|e| e.id == id).cloned()
    });
    let can_toggle = app.actions.capabilities().startup_toggle
        && selected
            .as_ref()
            .is_some_and(|e| switch_refusal(e).is_none());
    let why = selected.as_ref().and_then(switch_refusal).map(i18n::tr);
    let can_delete = app.actions.capabilities().startup_toggle
        && selected
            .as_ref()
            .is_some_and(|e| delete_refusal(e).is_none());
    let why_delete = selected.as_ref().and_then(delete_refusal).map(i18n::tr);
    let can_jump = selected.as_ref().is_some_and(can_jump_to_entry);
    let has_path = selected.as_ref().is_some_and(|e| e.path.is_some());
    crate::app_ui::tab_header(
        app,
        ui,
        pal,
        |app, ui| {
            if crate::app_ui::header_cmd_button(
                ui,
                pal,
                Icon::Startup,
                i18n::tr(K::AutorunsBasic),
                true,
            ) {
                app.shared.settings.startup_advanced_view = false;
                app.save_settings();
            }
            crate::app_ui::vsep(ui, pal);
            for (icon, label, enable) in [
                (Icon::Check, K::EnableCmd, true),
                (Icon::SlashCircle, K::DisableCmd, false),
            ] {
                let usable = can_toggle && selected.as_ref().is_some_and(|e| e.enabled != enable);
                if crate::app_ui::header_cmd_button_why(ui, pal, icon, i18n::tr(label), usable, why)
                    && let Some(entry) = &selected
                {
                    toggle(app, ui.ctx(), entry);
                }
            }
            if crate::app_ui::header_cmd_button_why(
                ui,
                pal,
                Icon::Trash,
                i18n::tr(K::DeleteCmd),
                can_delete,
                why_delete,
            ) && let Some(entry) = &selected
            {
                request_delete(app, entry);
            }
            if crate::app_ui::header_cmd_button(
                ui,
                pal,
                Icon::OpenExternal,
                i18n::tr(K::JumpToEntry),
                can_jump,
            ) && let Some(entry) = &selected
            {
                jump_to_entry(app, ui.ctx(), entry);
            }
            if crate::app_ui::header_cmd_button(
                ui,
                pal,
                Icon::OpenExternal,
                i18n::tr(K::OpenFileLocation),
                has_path,
            ) && let Some(path) = selected.as_ref().and_then(|e| e.path.clone())
            {
                let actions = app.actions.clone();
                app.run_shell_action(ui.ctx(), move || actions.open_file_location(&path));
            }
        },
        |app, ui| {
            if menu::item(ui, i18n::tr(K::RefreshNow)).clicked() {
                app.refresh_all();
                ui.close();
            }
            if menu::item(ui, i18n::tr(K::AutorunsExport)).clicked() {
                export_visible(app, ui.ctx());
                ui.close();
            }
            crate::app_ui::row_spacing_menu(app, ui, TABLE_ID);
        },
    );
}

/// Put the shown rows on the clipboard as CSV.
fn export_visible(app: &mut TaskManApp, ctx: &egui::Context) {
    let Some(Ok(entries)) = &app.autoruns.rows else {
        return;
    };
    let rows = &app.autoruns.view.rows;
    // A rebuilt list can be one frame ahead of the rows that index it.
    if app.autoruns.view.key.as_ref().map(|key| key.generation) != Some(app.autoruns.generation) {
        return;
    }
    let count = rows
        .iter()
        .filter(|row| matches!(row, DisplayRow::Entry(_)))
        .count();
    ctx.copy_text(export_csv(entries, rows));
    app.shared
        .toast(i18n::trf(K::AutorunsExported, &[&count.to_string()]));
}

fn category_tab_id(filter: CategoryFilter) -> egui::Id {
    let key = match filter {
        CategoryFilter::All => "all",
        CategoryFilter::One(category) => category.as_str(),
    };
    egui::Id::unique(("autoruns-category", key))
}

/// The category strip. One Tab stop: the active category, from which Left and
/// Right go to its neighbours. Returns the page's stops.
fn category_strip(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    counts: &[usize; TAB_ORDER.len() + 1],
) -> Vec<egui::Response> {
    let active = app.autoruns.filter;
    let reveal = std::mem::take(&mut app.autoruns.reveal_filter);
    let tabs: Vec<(CategoryFilter, &str, &str, usize)> = std::iter::once((
        CategoryFilter::All,
        i18n::tr(K::AutorunsTabEverything),
        i18n::tr(K::AutorunsAllCategories),
        counts[0],
    ))
    .chain(TAB_ORDER.iter().enumerate().map(|(i, cat)| {
        (
            CategoryFilter::One(*cat),
            short_label(*cat),
            category_label(*cat),
            counts[1 + i],
        )
    }))
    .collect();

    const FONT: f32 = 13.0;
    const COUNT_FONT: f32 = 11.0;
    const PAD: f32 = 10.0;
    const GAP: f32 = 6.0;
    let widths: Vec<f32> = tabs
        .iter()
        .map(|(_, label, _, count)| {
            tablekit::text_width(ui, label, FONT)
                + GAP
                + tablekit::text_width(ui, &count.to_string(), COUNT_FONT)
                + 2.0 * PAD
        })
        .collect();
    let more_w = 30.0;
    let room = ui.available_width() - 2.0 * INSET;
    let overflows = widths.iter().sum::<f32>() > room;

    let mut stops = Vec::new();
    let strip = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            // The first label lines up with the page title, not its padding.
            ui.add_space(INSET - PAD);
            let strip_w = if overflows { room - more_w } else { room } + PAD;
            ui.style_mut().always_scroll_the_only_direction = true;
            egui::ScrollArea::horizontal()
                .id_salt("autoruns-categories")
                .max_width(strip_w.max(80.0))
                .auto_shrink([!overflows, true])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for ((filter, label, full, count), width) in tabs.iter().zip(&widths) {
                            let is_active = *filter == active;
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(*width, STRIP_H),
                                egui::Sense::hover(),
                            );
                            let sense = if is_active {
                                egui::Sense::click()
                            } else {
                                egui::Sense::CLICK
                            };
                            let resp = ui.interact(rect, category_tab_id(*filter), sense);
                            resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    true,
                                    is_active,
                                    *label,
                                )
                            });
                            if resp.hovered() && !is_active {
                                ui.painter().rect_filled(
                                    rect.shrink2(egui::vec2(1.0, 3.0)),
                                    4.0,
                                    pal.card_bg_hover,
                                );
                            }
                            // An empty category stays reachable, it only steps back.
                            let color = if is_active {
                                pal.text
                            } else if *count > 0 {
                                pal.text.gamma_multiply(0.82)
                            } else {
                                pal.text_dim.gamma_multiply(0.6)
                            };
                            let text = ui.painter().text(
                                egui::pos2(rect.left() + PAD, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                *label,
                                egui::FontId::proportional(FONT),
                                color,
                            );
                            ui.painter().text(
                                egui::pos2(text.right() + GAP, rect.center().y + 0.5),
                                egui::Align2::LEFT_CENTER,
                                count.to_string(),
                                egui::FontId::proportional(COUNT_FONT),
                                if is_active {
                                    pal.accent
                                } else if *count > 0 {
                                    pal.text_dim
                                } else {
                                    color
                                },
                            );
                            if is_active {
                                let bar = egui::Rect::from_min_max(
                                    egui::pos2(rect.left() + PAD, rect.bottom() - 3.0),
                                    egui::pos2(rect.right() - PAD, rect.bottom()),
                                );
                                ui.painter().rect_filled(bar, 1.5, pal.accent);
                                if reveal {
                                    ui.scroll_to_rect(rect.expand2(egui::vec2(24.0, 0.0)), None);
                                }
                            }
                            let resp = if full == label {
                                resp
                            } else {
                                resp.on_hover_text(*full)
                            };
                            if resp.clicked() && !is_active {
                                app.autoruns.set_filter(*filter);
                            }
                            if is_active {
                                stops.push(resp);
                            }
                        }
                    });
                });
            if overflows {
                let more = menu::menu_button(
                    ui,
                    egui::Button::new("")
                        .frame(false)
                        .min_size(egui::vec2(more_w, STRIP_H)),
                    |ui| {
                        ui.set_min_width(220.0);
                        for (filter, label, _, count) in &tabs {
                            let label = format!("{label} ({count})");
                            if menu::check(ui, &label, *filter == active).clicked() {
                                app.autoruns.set_filter(*filter);
                                ui.close();
                            }
                        }
                    },
                );
                more.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::Role::Button,
                        true,
                        i18n::tr(K::AutorunsAllCategories),
                    )
                });
                if more.hovered() {
                    ui.painter().rect_filled(
                        more.rect.shrink2(egui::vec2(1.0, 3.0)),
                        4.0,
                        pal.card_bg_hover,
                    );
                }
                icons::draw_at(
                    ui,
                    egui::Rect::from_center_size(more.rect.center(), egui::vec2(16.0, 16.0)),
                    Icon::ChevronDown,
                    pal.text_dim,
                );
                stops.push(more.on_hover_text(i18n::tr(K::AutorunsAllCategories)));
            }
        })
        .response
        .rect;
    // The hairline the active bar sits on.
    ui.painter().hline(
        strip.left() + INSET..=ui.max_rect().right() - INSET,
        strip.bottom() - 0.5,
        egui::Stroke::new(1.0, pal.stroke),
    );

    if stops[0].has_focus() && !ui.ctx().any_popup_open() {
        let step = ui.input(|i| {
            if i.modifiers.any() {
                0
            } else {
                i32::from(i.key_pressed(egui::Key::ArrowRight))
                    - i32::from(i.key_pressed(egui::Key::ArrowLeft))
            }
        });
        let at = tabs.iter().position(|(filter, ..)| *filter == active);
        if step != 0
            && let Some(at) = at
            && let Some((next, ..)) = at
                .checked_add_signed(step as isize)
                .and_then(|next| tabs.get(next))
        {
            app.autoruns.set_filter(*next);
            ui.ctx()
                .memory_mut(|m| m.request_focus(category_tab_id(*next)));
        }
    }
    stops
}

/// A rounded on/off filter.
fn chip(
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    label: &str,
    on: bool,
    tip: Option<&str>,
) -> egui::Response {
    const FONT: f32 = 12.5;
    const PAD: f32 = 11.0;
    const MARK: f32 = 18.0;
    let text_w = tablekit::text_width(ui, label, FONT);
    let width = text_w + 2.0 * PAD + if on { MARK } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, CHIP_H), egui::Sense::hover());
    let resp = ui.interact(
        rect,
        egui::Id::unique(("autoruns-chip", label)),
        egui::Sense::click(),
    );
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, label));
    let (fill, stroke) = match (on, resp.hovered()) {
        (true, hovered) => (
            pal.accent.gamma_multiply(if hovered { 0.28 } else { 0.18 }),
            pal.accent.gamma_multiply(0.55),
        ),
        (false, true) => (pal.card_bg_hover, pal.stroke),
        (false, false) => (pal.card_bg, pal.stroke),
    };
    ui.painter().rect(
        rect,
        CHIP_H * 0.5,
        fill,
        egui::Stroke::new(1.0, stroke),
        egui::StrokeKind::Inside,
    );
    let mut x = rect.left() + PAD;
    if on {
        icons::draw_at(
            ui,
            egui::Rect::from_center_size(
                egui::pos2(x + 5.0, rect.center().y),
                egui::vec2(13.0, 13.0),
            ),
            Icon::Check,
            pal.accent,
        );
        x += MARK;
    }
    ui.painter().text(
        egui::pos2(x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(FONT),
        pal.text,
    );
    match tip {
        Some(tip) => resp.on_hover_text(tip),
        None => resp,
    }
}

/// The filter row: what is hidden, how the rows are arranged, and how many are
/// left. Returns the page's stops.
fn filter_row(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    total: usize,
    visible: usize,
    verifying: bool,
) -> Vec<egui::Response> {
    let mut stops = Vec::new();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        ui.add_space(INSET);
        let settings = &app.shared.settings;
        let hide_microsoft = settings.autoruns_hide_microsoft;
        let hide_windows = settings.autoruns_hide_windows;

        let resp = chip(
            ui,
            pal,
            i18n::tr(K::AutorunsHideMicrosoft),
            hide_microsoft,
            Some(i18n::tr(K::AutorunsHideMicrosoftTip)),
        );
        if resp.clicked() {
            app.shared.settings.autoruns_hide_microsoft = !hide_microsoft;
            app.save_settings();
        }
        stops.push(resp);

        let resp = chip(
            ui,
            pal,
            i18n::tr(K::AutorunsHideWindows),
            hide_windows,
            Some(i18n::tr(K::AutorunsHideWindowsTip)),
        );
        if resp.clicked() {
            app.shared.settings.autoruns_hide_windows = !hide_windows;
            app.save_settings();
        }
        stops.push(resp);

        let state = &mut app.autoruns;
        let resp = chip(
            ui,
            pal,
            i18n::tr(K::AutorunsHideDisabled),
            state.hide_disabled,
            None,
        );
        state.hide_disabled ^= resp.clicked();
        stops.push(resp);

        let resp = chip(
            ui,
            pal,
            i18n::tr(K::AutorunsUnsignedOnly),
            state.unsigned_only,
            None,
        );
        state.unsigned_only ^= resp.clicked();
        stops.push(resp);

        crate::app_ui::vsep(ui, pal);

        let grouped = state.sort.is_none();
        let resp = chip(ui, pal, i18n::tr(K::AutorunsGrouped), grouped, None);
        if resp.clicked() {
            state.sort = grouped.then(|| tablekit::SortState::new(COL_ENTRY, true));
        }
        stops.push(resp);

        let resp = chip(
            ui,
            pal,
            i18n::tr(K::AutorunsDetails),
            state.details_open,
            None,
        );
        state.details_open ^= resp.clicked();
        stops.push(resp);

        let counts = i18n::trf(
            K::AutorunsStatusCounts,
            &[&total.to_string(), &visible.to_string()],
        );
        let status = if verifying {
            i18n::tr(K::AutorunsVerifying)
        } else {
            counts.as_str()
        };
        const FONT: f32 = 12.0;
        let width = tablekit::text_width(ui, status, FONT) + if verifying { 22.0 } else { 0.0 };
        // Where the chips leave no room the category counts have to do.
        if ui.available_width() > width + INSET + 12.0 {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(INSET);
                ui.label(egui::RichText::new(status).size(FONT).color(pal.text_dim));
                if verifying {
                    ui.add(egui::Spinner::new().size(12.0).color(pal.accent));
                }
            });
        }
    });
    stops
}

/// Move a row index across `rows`, skipping non-selectable [`DisplayRow::Spacer`] gaps.
fn moved_selectable_row(
    rows: &[DisplayRow],
    current: Option<usize>,
    nav: search::ListNav,
    page_rows: usize,
) -> Option<usize> {
    let selectable: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| row.is_selectable().then_some(i))
        .collect();
    let cur_pos = current.and_then(|c| selectable.iter().position(|&i| i == c));
    let next_pos = search::moved_index(selectable.len(), cur_pos, nav, page_rows)?;
    Some(selectable[next_pos])
}

/// Move the selection, or fold a group, with the keyboard.
fn keyboard(
    state: &mut State,
    ctx: &egui::Context,
    rows: &[DisplayRow],
    entries: &[AutorunEntry],
    dialog_open: bool,
    row_h: f32,
) {
    let current = state.selected.as_deref().and_then(|key| {
        rows.iter()
            .position(|row| row.is_selectable() && row.key(entries) == key)
    });
    if let Some(typed) = search::list_type_ahead(ctx, TABLE_ID, dialog_open) {
        let candidates = rows
            .iter()
            .filter(|row| row.is_selectable())
            .map(|row| (row.key(entries), row.name(entries)))
            .collect::<Vec<_>>();
        let selected = current.map(|i| rows[i].key(entries));
        if let Some(key) = search::type_ahead_match(candidates, selected, &typed) {
            state.select(ctx, key.to_owned());
            return;
        }
    }
    if !search::nav_gate(ctx, dialog_open) || tablekit::header_has_focus(ctx, TABLE_ID) {
        return;
    }
    if let Some(nav) = search::list_nav(ctx, dialog_open) {
        let page_rows = tablekit::page_rows(ctx, TABLE_ID, row_h)
            .unwrap_or_else(|| (ctx.content_rect().height() / row_h).floor().max(1.0) as usize);
        if let Some(next) = moved_selectable_row(rows, current, nav, page_rows) {
            state.select(ctx, rows[next].key(entries).to_owned());
        }
        return;
    }
    let Some(current) = current else {
        // Focus without a selection shows nowhere: take the first entry.
        let first = rows
            .iter()
            .find(|row| matches!(row, DisplayRow::Entry(_)))
            .or_else(|| rows.iter().find(|row| row.is_selectable()));
        if let Some(row) = first {
            state.select(ctx, row.key(entries).to_owned());
        }
        return;
    };
    let (left, right, enter) = ctx.input(|i| {
        let plain = !i.modifiers.any();
        (
            plain && i.key_pressed(egui::Key::ArrowLeft),
            plain && i.key_pressed(egui::Key::ArrowRight),
            plain && i.key_pressed(egui::Key::Enter),
        )
    });
    match &rows[current] {
        DisplayRow::GroupHeader { key, collapsed, .. } => {
            if enter || (left && !collapsed) || (right && *collapsed) {
                state.toggle_collapsed(key);
            }
        }
        DisplayRow::Entry(_) if left => {
            let group = rows[..current]
                .iter()
                .rfind(|row| matches!(row, DisplayRow::GroupHeader { .. }));
            if let Some(group) = group {
                state.select(ctx, group.key(entries).to_owned());
            }
        }
        DisplayRow::Entry(_) | DisplayRow::Spacer => {}
    }
}

/// A heading on the window background, like the groups on the Processes page.
/// Returns whether it was clicked.
fn group_row(
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    table: &TmTable,
    row: &DisplayRow,
    index: usize,
    selected: bool,
) -> bool {
    let DisplayRow::GroupHeader {
        key,
        label,
        count,
        collapsed,
    } = row
    else {
        return false;
    };
    let (rect, resp) = table.row_without_guides(ui, pal, selected, key);
    table.describe_row(ui, &resp, label, index);
    icons::draw_at(
        ui,
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 14.0, rect.center().y),
            egui::vec2(16.0, 16.0),
        ),
        if *collapsed {
            Icon::ChevronRight
        } else {
            Icon::ChevronDown
        },
        pal.text_dim,
    );
    let font = theme::font_semibold_in(ui, tablekit::FONT_ROW + 0.5);
    let text = ui.painter().text(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        pal.text,
    );
    ui.painter().text(
        egui::pos2(text.right() + 7.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        count.to_string(),
        egui::FontId::proportional(tablekit::FONT_ROW),
        pal.text_dim,
    );
    resp.clicked()
}

/// What a click in an entry's context menu asks for.
enum RowAction {
    Toggle,
    Delete,
    JumpToEntry(String, String),
    OpenLocation(String),
    Properties(String),
    Search(String),
}

/// The checkbox of an entry, where a group has its chevron. Not a Tab stop of
/// its own: Space switches the selected entry. Returns whether it was clicked.
fn entry_checkbox(
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    table: &TmTable,
    rect: egui::Rect,
    e: &AutorunEntry,
    can_toggle: bool,
) -> bool {
    let refusal = switch_refusal(e);
    let usable = can_toggle && refusal.is_none();
    let center = egui::pos2(rect.left() + 17.0, rect.center().y);
    let cell = egui::Rect::from_center_size(center, egui::vec2(24.0, rect.height()))
        .intersect(table.col_rect(COL_ENTRY, rect));
    let sense = if usable {
        egui::Sense::CLICK
    } else {
        egui::Sense::hover()
    };
    let resp = ui.interact(cell, egui::Id::unique(("autoruns-check", &e.id)), sense);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, usable, e.enabled, &e.name)
    });
    crate::widgets::controls::paint_checkbox(
        &ui.painter_at(cell),
        egui::Rect::from_center_size(center, egui::vec2(16.0, 16.0)),
        e.enabled,
        usable,
        resp.hovered(),
        resp.is_pointer_button_down_on(),
        pal,
    );
    let clicked = usable && resp.clicked();
    if let Some(why) = refusal {
        resp.on_hover_text(i18n::tr(why));
    }
    clicked
}

/// One entry: icon, name and the text columns. Returns the row's response,
/// with a tooltip where a cell is clipped, and whether its checkbox was
/// clicked.
fn entry_row(
    app: &TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    table: &TmTable,
    e: &AutorunEntry,
    index: usize,
    selected: bool,
) -> (egui::Response, bool) {
    let dark = ui.visuals().dark_mode;
    let (rect, resp) = table.row(ui, pal, selected, &e.id);
    table.describe_row(ui, &resp, &e.name, index);

    // Only what deserves a look is colored; the selection wins over it.
    if e.signature == "Unsigned" && !selected {
        let color = sig_color("Unsigned", pal, dark);
        ui.painter()
            .rect_filled(rect, 0.0, color.gamma_multiply(0.07));
        ui.painter()
            .rect_filled(rect.with_max_x(rect.left() + 3.0), 0.0, color);
    }

    let tex = table.row_icon(ui.ctx(), &app.shared.icons, &app.actions, e.path.as_deref());
    table.icon_cell(ui, rect, tex.as_ref());
    let checked = entry_checkbox(
        ui,
        pal,
        table,
        rect,
        e,
        app.actions.capabilities().startup_toggle,
    );

    let dim = !e.enabled;
    let name_cell = table.col_rect(COL_ENTRY, rect);
    table.describe_cell(ui, COL_ENTRY, &e.name);
    let name = ui.painter_at(name_cell).text(
        egui::pos2(name_cell.left() + TEXT_X, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &e.name,
        egui::FontId::proportional(tablekit::FONT_ROW),
        if dim { pal.text_dim } else { pal.text },
    );
    let name_clipped = name.right() > name_cell.right();

    table.text_cell(ui, rect, COL_STATUS, status_label(e.enabled), pal, dim);
    let description = e
        .description
        .as_deref()
        .map_or(Cow::Borrowed("—"), sanitized);
    let description_clipped = table.text_cell(
        ui,
        rect,
        COL_DESCRIPTION,
        &description,
        pal,
        dim || e.description.is_none(),
    );
    let publisher = e.publisher.as_deref().unwrap_or("—");
    let publisher_clipped = table.text_cell(
        ui,
        rect,
        COL_PUBLISHER,
        publisher,
        pal,
        dim || e.publisher.is_none(),
    );

    let sig_cell = table.col_rect(COL_SIGNATURE, rect);
    table.describe_cell(ui, COL_SIGNATURE, sig_label(&e.signature));
    let painter = ui.painter_at(sig_cell);
    painter.circle_filled(
        egui::pos2(sig_cell.left() + 14.0, rect.center().y),
        3.5,
        sig_color(&e.signature, pal, dark),
    );
    painter.text(
        egui::pos2(sig_cell.left() + 24.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        sig_label(&e.signature),
        egui::FontId::proportional(tablekit::FONT_ROW),
        if e.signature == "Unsigned" {
            sig_color(&e.signature, pal, dark)
        } else if dim || !matches!(e.signature.as_str(), "Microsoft" | "Signed") {
            pal.text_dim
        } else {
            pal.text
        },
    );

    let path = e.path.as_deref().or(e.command.as_deref()).unwrap_or("—");
    let path_clipped = table.text_cell(ui, rect, COL_PATH, path, pal, true);
    let location_clipped = table.text_cell(ui, rect, COL_LOCATION, &e.location, pal, true);

    let pointer = ui.ctx().pointer_latest_pos();
    let tip = [
        (name_clipped, COL_ENTRY, e.name.as_str()),
        (description_clipped, COL_DESCRIPTION, &*description),
        (publisher_clipped, COL_PUBLISHER, publisher),
        (path_clipped, COL_PATH, path),
        (location_clipped, COL_LOCATION, e.location.as_str()),
    ]
    .into_iter()
    .find(|(clipped, column, _)| {
        *clipped && pointer.is_some_and(|p| table.col_rect(*column, rect).contains(p))
    });
    let resp = match tip {
        Some((_, _, text)) => resp.on_hover_text(text),
        None => resp,
    };
    (resp, checked)
}

fn entry_menu(ui: &mut egui::Ui, e: &AutorunEntry, can_toggle: bool) -> Option<RowAction> {
    let mut action = None;
    ui.set_min_width(180.0);
    let label = i18n::tr(if e.enabled {
        K::DisableCmd
    } else {
        K::EnableCmd
    });
    let refusal = switch_refusal(e);
    let item = menu::item_enabled(ui, label, can_toggle && refusal.is_none());
    if item.clicked() {
        action = Some(RowAction::Toggle);
    }
    if let Some(why) = refusal {
        item.on_hover_text(i18n::tr(why));
    }
    let del_refusal = delete_refusal(e);
    let del_item = menu::item_enabled(
        ui,
        i18n::tr(K::DeleteCmd),
        can_toggle && del_refusal.is_none(),
    );
    if del_item.clicked() {
        action = Some(RowAction::Delete);
    }
    if let Some(why) = del_refusal {
        del_item.on_hover_text(i18n::tr(why));
    }
    menu::separator(ui);
    let jump_resp = menu::item_enabled(ui, i18n::tr(K::JumpToEntry), can_jump_to_entry(e))
        .on_hover_text(i18n::tr(K::JumpToEntryTip));
    if jump_resp.clicked() {
        action = Some(RowAction::JumpToEntry(e.id.clone(), e.location.clone()));
    }
    let path = e.path.as_deref();
    if menu::item_enabled(ui, i18n::tr(K::OpenFileLocation), path.is_some()).clicked() {
        action = path.map(|p| RowAction::OpenLocation(p.to_owned()));
    }
    if menu::item_enabled(ui, i18n::tr(K::Properties), path.is_some()).clicked() {
        action = path.map(|p| RowAction::Properties(p.to_owned()));
    }
    if menu::item(ui, i18n::tr(K::OnlineSearch)).clicked() {
        action = Some(RowAction::Search(search::online_search_url(&e.name)));
    }
    if menu::item(ui, i18n::tr(K::Copy)).clicked() {
        let line = [
            e.name.as_str(),
            e.publisher.as_deref().unwrap_or(""),
            sig_label(&e.signature),
            e.path.as_deref().or(e.command.as_deref()).unwrap_or("—"),
            e.location.as_str(),
        ]
        .join("\t");
        ui.ctx().copy_text(line);
        ui.close();
    }
    if let Some(path) = path
        && menu::item(ui, i18n::tr(K::CopyPath)).clicked()
    {
        ui.ctx().copy_text(path.to_owned());
        ui.close();
    }
    if action.is_some() {
        ui.close();
    }
    action
}

fn auto_fit(ui: &egui::Ui, table: &mut TmTable, rows: &[DisplayRow], entries: &[AutorunEntry]) {
    let mut fit: Vec<f32> = table
        .cols
        .iter()
        .map(|c| tablekit::text_width(ui, c.label, tablekit::FONT_HDR_LABEL) + 28.0)
        .collect();
    for row in rows {
        let DisplayRow::Entry(i) = row else {
            continue;
        };
        let e = &entries[*i];
        let description = e
            .description
            .as_deref()
            .map_or(Cow::Borrowed("—"), sanitized);
        for (column, text, extra) in [
            (COL_ENTRY, e.name.as_str(), TEXT_X + 12.0),
            (COL_STATUS, status_label(e.enabled), 22.0),
            (COL_DESCRIPTION, &*description, 22.0),
            (COL_PUBLISHER, e.publisher.as_deref().unwrap_or("—"), 22.0),
            (COL_SIGNATURE, sig_label(&e.signature), 36.0),
            (
                COL_PATH,
                e.path.as_deref().or(e.command.as_deref()).unwrap_or("—"),
                22.0,
            ),
            (COL_LOCATION, e.location.as_str(), 22.0),
        ] {
            fit[column] =
                fit[column].max(tablekit::text_width(ui, text, tablekit::FONT_ROW) + extra);
        }
    }
    table.apply_auto_fit(fit);
}

/// A small tinted label; returns its left edge, as they are laid out from the
/// right.
fn badge(
    ui: &egui::Ui,
    pal: &theme::Palette,
    right_center: egui::Pos2,
    text: &str,
    color: egui::Color32,
) -> f32 {
    const FONT: f32 = 12.0;
    let width = tablekit::text_width(ui, text, FONT) + 28.0;
    let rect = egui::Rect::from_min_size(
        egui::pos2(right_center.x - width, right_center.y - 11.0),
        egui::vec2(width, 22.0),
    );
    ui.painter()
        .rect_filled(rect, 11.0, color.gamma_multiply(0.14));
    ui.painter()
        .circle_filled(egui::pos2(rect.left() + 11.0, rect.center().y), 3.0, color);
    ui.painter().text(
        egui::pos2(rect.left() + 19.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(FONT),
        pal.text,
    );
    rect.left()
}

/// The card with everything known about the selected entry.
fn detail_card(
    app: &TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    entry: Option<&AutorunEntry>,
) {
    let (outer, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), DETAIL_H + 16.0),
        egui::Sense::hover(),
    );
    let card = outer.shrink2(egui::vec2(INSET, 8.0));
    ui.painter().rect(
        card,
        8.0,
        pal.card_bg,
        egui::Stroke::new(1.0, pal.stroke),
        egui::StrokeKind::Inside,
    );
    let Some(e) = entry else {
        ui.painter().text(
            card.center(),
            egui::Align2::CENTER_CENTER,
            i18n::tr(K::AutorunsNoSelection),
            egui::FontId::proportional(13.0),
            pal.text_dim,
        );
        return;
    };
    let dark = ui.visuals().dark_mode;
    let inner = card.shrink2(egui::vec2(14.0, 10.0));
    let title_y = inner.top() + 13.0;

    let right = badge(
        ui,
        pal,
        egui::pos2(inner.right(), title_y),
        sig_label(&e.signature),
        sig_color(&e.signature, pal, dark),
    );
    let right = badge(
        ui,
        pal,
        egui::pos2(right - 6.0, title_y),
        status_label(e.enabled),
        if e.enabled {
            pal.ok_green
        } else {
            pal.text_dim
        },
    );

    let icon = app
        .shared
        .icons
        .icon_or_default(ui.ctx(), &app.actions, e.path.as_deref());
    if let Some(tex) = icon {
        ui.painter().image(
            tex.id(),
            egui::Rect::from_center_size(
                egui::pos2(inner.left() + 12.0, title_y),
                egui::vec2(24.0, 24.0),
            ),
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
    let title_rect = egui::Rect::from_min_max(
        egui::pos2(inner.left() + 34.0, inner.top()),
        egui::pos2((right - 12.0).max(inner.left() + 34.0), inner.top() + 26.0),
    );
    let font = theme::font_semibold_in(ui, 15.0);
    let painter = ui.painter_at(title_rect);
    let name = painter.text(
        title_rect.left_center(),
        egui::Align2::LEFT_CENTER,
        &e.name,
        font,
        pal.text,
    );
    painter.text(
        egui::pos2(name.right() + 10.0, title_y),
        egui::Align2::LEFT_CENTER,
        category_label(e.category),
        egui::FontId::proportional(12.5),
        pal.text_dim,
    );

    let labels = [
        K::AutorunsPropDescription,
        K::AutorunsPropPath,
        K::PropCommand,
        K::PropLocation,
    ]
    .map(i18n::tr);
    let label_w = labels
        .iter()
        .map(|label| tablekit::text_width(ui, label, 12.5))
        .fold(0.0, f32::max)
        + 14.0;
    let description = e
        .description
        .as_deref()
        .map_or(Cow::Borrowed("—"), sanitized);
    let values = [
        &*description,
        e.path.as_deref().unwrap_or("—"),
        e.command.as_deref().unwrap_or("—"),
        e.location.as_str(),
    ];
    const LINE_H: f32 = 20.0;
    for (i, (label, value)) in labels.into_iter().zip(values).enumerate() {
        let y = inner.top() + 32.0 + LINE_H * i as f32;
        ui.painter().text(
            egui::pos2(inner.left(), y + LINE_H * 0.5),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(12.5),
            pal.text_dim,
        );
        // Selectable; shows its full text on hover when it is cut off.
        let rect = egui::Rect::from_min_max(
            egui::pos2(inner.left() + label_w, y),
            egui::pos2(inner.right(), y + LINE_H),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.add(egui::Label::new(egui::RichText::new(value).size(12.5)).truncate());
            },
        );
    }
}

/// Collect a finished scan and start the next one when it is due.
fn poll(state: &mut State, ctx: &egui::Context, app_actions: &Actions, every: Option<Duration>) {
    if state.changed.swap(false, Ordering::AcqRel) {
        state.request_refresh();
    }
    if let Some(result) = state.poll.take() {
        inspector::merge(&mut state.rows, &mut state.stale, result.map(Arc::new));
        state.generation = state.generation.wrapping_add(1);
    }
    if state.poll.due(Instant::now(), every) {
        let actions = app_actions.clone();
        // A list that is on screen stays there until the next one is complete.
        let empty = !matches!(state.rows, Some(Ok(_)));
        state.poll.start_staged(ctx, "tm-autoruns", move |early| {
            actions
                .list_autoruns(&mut |entries| {
                    if empty {
                        early(entries);
                    }
                })
                .map_err(|e| e.to_string())
        });
    }
}

type Actions = Arc<dyn tm_platform::actions::PlatformActions>;

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let ctx = ui.ctx().clone();

    let every = inspector::page_interval(app.shared.settings.update_speed, REFRESH_FLOOR);
    let actions = app.actions.clone();
    poll(&mut app.autoruns, &ctx, &actions, every);
    header(app, ui, &pal);

    // The entries behind an Arc: cloning the handle is cheap, so the row
    // closures below borrow the entries without holding a borrow of `app`
    // across painting (selection, menus and shell actions need it).
    let entries: Arc<Vec<AutorunEntry>> = match &app.autoruns.rows {
        Some(Ok(entries)) => entries.clone(),
        other => {
            if ui.is_enabled() {
                crate::app_ui::finish_page_controls(ui, app.tab, &[]);
            }
            match other {
                Some(Err(err)) => {
                    let msg = i18n::trf(K::AutorunsUnavailable, &[err]);
                    ui.centered_and_justified(|ui| ui.colored_label(pal.heat_high, msg));
                }
                _ => {
                    ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
                }
            }
            return;
        }
    };

    let q = Query::new(&app.search);
    let opts = app.autoruns.options(&app.shared.settings);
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
    if app.autoruns.view.key.as_ref() != Some(&key) {
        let model = build_display_model(&entries, &q, &opts, &app.autoruns.collapsed);
        let prefetch = crate::app::icon_prefetch_keys(model.rows.iter().map(|r| match r {
            DisplayRow::Entry(i) => entries[*i].path.as_deref(),
            DisplayRow::GroupHeader { .. } | DisplayRow::Spacer => None,
        }));
        app.autoruns.view = ViewCache {
            key: Some(key),
            rows: model.rows,
            counts: model.counts,
            total: model.total,
            visible: model.visible,
            verifying: entries
                .iter()
                .any(|e| e.signature == AutorunEntry::SIGNATURE_PENDING),
        };
        app.prefetch_icons(prefetch);
    }
    // Out of `app` while the rows are drawn, which change it.
    let view = std::mem::take(&mut app.autoruns.view);

    let mut stops = category_strip(app, ui, &pal, &view.counts);
    ui.add_space(8.0);
    stops.extend(filter_row(
        app,
        ui,
        &pal,
        view.total,
        view.visible,
        view.verifying,
    ));
    ui.add_space(6.0);
    if ui.is_enabled() {
        crate::app_ui::finish_page_controls(ui, app.tab, &stops);
        // The category strip keeps Left and Right for itself.
        if stops[0].has_focus() {
            ctx.memory_mut(|m| {
                m.set_focus_lock_filter(
                    stops[0].id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        ..Default::default()
                    },
                );
            });
        }
    }

    let dialog_open = app.modal_open();
    let row_h = app.row_height(TABLE_ID);
    let rows = &view.rows;
    keyboard(&mut app.autoruns, &ctx, rows, &entries, dialog_open, row_h);
    let key_gate = search::row_action_gate(&ctx, dialog_open)
        && !tablekit::header_has_focus(&ctx, TABLE_ID)
        && !ctx.any_popup_open();
    let space = key_gate && ctx.input(|i| !i.modifiers.any() && i.key_pressed(egui::Key::Space));
    if space
        && let Some(id) = app.autoruns.selected.as_deref()
        && let Some(entry) = entries.iter().find(|e| e.id == id)
    {
        toggle(app, &ctx, entry);
    }
    let delete_key =
        key_gate && ctx.input(|i| !i.modifiers.any() && i.key_pressed(egui::Key::Delete));
    if delete_key
        && let Some(id) = app.autoruns.selected.as_deref()
        && let Some(entry) = entries.iter().find(|e| e.id == id)
    {
        request_delete(app, entry);
    }
    let jump_key = key_gate
        && ctx.input(|i| {
            i.modifiers.command
                && !i.modifiers.shift
                && !i.modifiers.alt
                && i.key_pressed(egui::Key::J)
        });
    if jump_key
        && let Some(id) = app.autoruns.selected.as_deref()
        && let Some(entry) = entries.iter().find(|e| e.id == id)
    {
        jump_to_entry(app, &ctx, entry);
    }
    let focus_row = tablekit::take_row_scroll(&ctx, TABLE_ID).and_then(|wanted| {
        rows.iter().position(|row| {
            row.is_selectable() && tablekit::stable_key(row.key(&entries)) == wanted
        })
    });

    let detail_h = if app.autoruns.details_open {
        DETAIL_H + 16.0
    } else {
        0.0
    };
    let size = egui::vec2(
        ui.available_width(),
        (ui.available_height() - detail_h - ui.spacing().item_spacing.y).max(120.0),
    );
    let mut action: Option<(usize, RowAction)> = None;
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(size);
        let mut table = TmTable::new(
            TABLE_ID,
            columns(),
            app.shared.settings.col_widths.get(WIDTHS_ID),
        )
        .with_row_height(row_h);
        if tablekit::auto_fit_wanted(ui) {
            auto_fit(ui, &mut table, rows, &entries);
        }
        let avail = tablekit::table_avail(ui);
        let sort = app.autoruns.sort.map(|s| (s.column, s.ascending));
        let can_toggle = app.actions.capabilities().startup_toggle;
        let clicked = tablekit::scrolled_rows(
            TABLE_ID,
            ui,
            &pal,
            &mut table,
            avail,
            sort,
            None,
            rows.len(),
            rows.is_empty().then_some(i18n::tr(K::NoMatches)),
            focus_row,
            None,
            |ui, table, _avail, _content_w, range| {
                for index in range {
                    let row = &rows[index];
                    if matches!(row, DisplayRow::Spacer) {
                        ui.allocate_exact_size(
                            egui::vec2(table.total_width(), row_h),
                            egui::Sense::hover(),
                        );
                        continue;
                    }
                    let key = row.key(&entries);
                    let selected = app.autoruns.selected.as_deref() == Some(key);
                    let DisplayRow::Entry(i) = row else {
                        if group_row(ui, &pal, table, row, index, selected) {
                            app.autoruns.toggle_collapsed(key);
                            app.autoruns.selected = Some(key.to_owned());
                        }
                        continue;
                    };
                    let e = &entries[*i];
                    let (resp, checked) = entry_row(app, ui, &pal, table, e, index, selected);
                    if checked {
                        app.autoruns.selected = Some(key.to_owned());
                        action = Some((*i, RowAction::Toggle));
                    }
                    if resp.clicked() || resp.secondary_clicked() {
                        app.autoruns.selected = Some(key.to_owned());
                    }
                    // Enter opens the same menu as the Menu key, like on the
                    // basic view.
                    let enter = search::row_action_gate(ui.ctx(), dialog_open)
                        && !tablekit::header_has_focus(ui.ctx(), TABLE_ID)
                        && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter));
                    let keyboard_open = selected
                        && !dialog_open
                        && (enter
                            || (!ui.ctx().any_popup_open()
                                && menu::keyboard_menu_requested(ui.ctx())))
                        && (search::content_has_focus(ui.ctx())
                            || ui.ctx().memory(|m| m.focused().is_none()));
                    menu::context_menu_kb(&resp, keyboard_open, |ui| {
                        if let Some(chosen) = entry_menu(ui, e, can_toggle) {
                            action = Some((*i, chosen));
                        }
                    });
                }
            },
        );
        if let Some(column) = clicked {
            app.autoruns.sort = Some(match app.autoruns.sort {
                Some(mut sort) => {
                    sort.clicked(column, false);
                    sort
                }
                None => tablekit::SortState::new(column, true),
            });
        }
        if table.changed_this_frame() {
            app.shared
                .settings
                .col_widths
                .insert(WIDTHS_ID.to_string(), table.stored_widths());
            app.save_settings();
        }
    });

    if app.autoruns.details_open {
        let selected = app
            .autoruns
            .selected
            .as_deref()
            .and_then(|id| entries.iter().find(|e| e.id == id));
        detail_card(app, ui, &pal, selected);
    }
    app.autoruns.view = view;

    if let Some((i, action)) = action {
        let actions = app.actions.clone();
        match action {
            RowAction::Toggle => toggle(app, &ctx, &entries[i]),
            RowAction::Delete => request_delete(app, &entries[i]),
            RowAction::JumpToEntry(id, location) => {
                app.run_shell_action(&ctx, move || actions.jump_to_autorun_entry(&id, &location));
            }
            RowAction::OpenLocation(path) => {
                app.run_shell_action(&ctx, move || actions.open_file_location(&path));
            }
            RowAction::Properties(path) => {
                app.run_shell_action(&ctx, move || actions.open_properties(&path));
            }
            RowAction::Search(url) => {
                app.run_shell_action(&ctx, move || actions.open_url(&url));
            }
        }
    }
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
            switch: AutorunSwitch::Free,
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
    fn the_table_answers_to_the_startup_tab() {
        assert_eq!(TABLE_ID, crate::app::Tab::Startup.key());
    }

    /// What Windows needs can be switched on, never off; where there is no
    /// switch, the page says why.
    #[test]
    fn a_checkbox_that_cannot_work_has_a_reason() {
        let mut e = entry(AutorunCategory::Services, "svc", "Signed", None);
        for (switch, on, off) in [
            (AutorunSwitch::Free, None, None),
            (AutorunSwitch::Risky, None, None),
            (AutorunSwitch::Required, Some(K::AutorunsWhyRequired), None),
            (
                AutorunSwitch::WindowsOwned,
                Some(K::AutorunsWhyWindowsOwned),
                Some(K::AutorunsWhyWindowsOwned),
            ),
            (
                AutorunSwitch::Unswitchable,
                Some(K::AutorunsWhyUnswitchable),
                Some(K::AutorunsWhyUnswitchable),
            ),
        ] {
            e.switch = switch;
            e.enabled = true;
            assert_eq!(switch_refusal(&e), on);
            e.enabled = false;
            assert_eq!(switch_refusal(&e), off);
        }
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
        // Each header is followed by its entry row, with a 1-row visual spacer
        // separating adjacent categories (no spacer before the first).
        assert_eq!(model.rows.len(), 8);
        assert!(matches!(model.rows[1], DisplayRow::Entry(_)));
        assert_eq!(model.rows[2], DisplayRow::Spacer);
        assert!(matches!(model.rows[3], DisplayRow::GroupHeader { .. }));
        assert_eq!(model.rows[5], DisplayRow::Spacer);
        assert_eq!(model.visible, 3);
        assert_eq!(model.total, 3);

        // Keyboard navigation glides straight across category spacers.
        assert_eq!(
            moved_selectable_row(&model.rows, Some(1), search::ListNav::Next, 10),
            Some(3)
        );
        assert_eq!(
            moved_selectable_row(&model.rows, Some(3), search::ListNav::Previous, 10),
            Some(1)
        );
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
        o.sort = Some(tablekit::SortState::new(COL_ENTRY, true));
        let model = build_display_model(&entries, &Query::new(""), &o, &HashSet::new());
        assert_eq!(model.rows.len(), 2);
        assert!(model.rows.iter().all(|r| matches!(r, DisplayRow::Entry(_))));
        let DisplayRow::Entry(first) = model.rows[0] else {
            panic!("expected an entry row");
        };
        assert_eq!(entries[first].name, "Alpha");

        // Descending reverses the order.
        o.sort = Some(tablekit::SortState::new(COL_ENTRY, false));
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
