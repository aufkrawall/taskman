//! Processes tab: Apps / Background processes / Windows process groups,
//! expandable application groups with O(n) subtree
//! aggregates, blue heat-mapped resource columns and the aggregate header.
//! Rows are flattened into a display model and rendered through the fixed-
//! height virtualizer, so row count does not affect frame cost.
//!
//! Correctness notes from the 2026 audit:
//! * App rows are presentation groups, not raw parent-process trees. Shell
//!   launchers such as Explorer do not absorb programs the user launched;
//!   each visible app family is promoted to its own top-level row. Shell-
//!   session brokers (sihost, RuntimeBroker, dllhost, ...) broker Start-menu
//!   /COM launches and are launch boundaries too, as are browsers.
//! * A visible window folds into an ancestor only with positive ownership
//!   evidence: the same image, or a helper-like executable owned by the same
//!   publisher. Missing publisher metadata never merges different visible
//!   executables. Common application/game launchers may still own their UI
//!   helpers, but launched programs become independent app rows. Absorbed
//!   helpers stay in their app's tree whatever their CPU load: an expanded
//!   app row shows its whole nested subtree, so a busy build tool is visible
//!   in place, and its load already counts into the app's aggregate.
//! * Expandable application/family rows are presentation-only aggregate rows:
//!   they sum CPU, memory, disk and network for the represented members. Once
//!   expanded, every concrete process — including the former root/head — is a
//!   child row with only its own resource values.
//! * Group header counts never depend on expansion state (P0.4). Apps counts
//!   top-level app groups like native Task Manager; Background/Windows count
//!   their unflattened process members.
//! * Grouped labels like `Brave Browser (43)` report the WHOLE display
//!   subtree process count, computed in one O(n) pass, not direct children
//!   (P0.5).
//! * Heat intensities are normalized per COLUMN over the whole display
//!   model before virtualization (audit P0.2) — `heat_cells` only paints.

use eframe::egui;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use tm_core::i18n::{self, K};
use tm_core::model::DumpType;
use tm_core::model::{
    DiskGroupLoad, GpuGroupLoad, ProcCategory, ProcStatus, ProcessEntry, Snapshot,
    is_plausible_parent,
};

use crate::app::TaskManApp;
use crate::icons::Icon;
use crate::search;
use crate::tabs::value_columns::{
    self, CPU as CPU_VALUE, DISK_ACT as DISK_ACT_VALUE, FIXED_COLS, GPU as GPU_VALUE,
    MEM as MEM_VALUE, NET as NET_VALUE, VALUE_COLS,
};
use crate::theme;
use crate::widgets::menu;
use crate::widgets::tablekit::{self, Aggregates, HeatCell, TmColumn};

/// Stable ids of every column in LOGICAL order, for sort persistence: Name,
/// Status, the value columns, then the optional [`InfoColumn`]s.
pub fn column_ids() -> Vec<&'static str> {
    let mut ids = value_columns::column_ids(["name", "status"]);
    ids.extend(INFO_COLUMNS.iter().map(|col| col.id()));
    ids
}

/// The table's columns in display order: Name, Status, the optional columns
/// the user turned on, then the numeric block in the user's drag order.
fn columns(value_order: &[usize], info: &[InfoColumn]) -> Vec<TmColumn> {
    let mut leading = vec![
        TmColumn::text("name", i18n::tr(K::ColName), 340.0),
        TmColumn::text("status", i18n::tr(K::ColStatus), 190.0),
    ];
    leading.extend(
        info.iter()
            .map(|col| TmColumn::text(col.id(), col.label(), col.width())),
    );
    value_columns::columns(leading, value_order)
}

/// Optional descriptive columns, offered from the header's context menu in
/// native Task Manager's order. They sit between Status and the numeric block
/// (the heat band stays one contiguous span) and are hidden by default.
///
/// Their LOGICAL index is [`INFO_LOGICAL_BASE`] + catalogue position, i.e.
/// after every value column, so showing or hiding one never renumbers the
/// logical index of an active or persisted value sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InfoColumn {
    Type,
    Publisher,
    Pid,
    ProcessName,
    CommandLine,
}

const INFO_COLUMNS: [InfoColumn; 5] = [
    InfoColumn::Type,
    InfoColumn::Publisher,
    InfoColumn::Pid,
    InfoColumn::ProcessName,
    InfoColumn::CommandLine,
];

/// Logical index of the first [`InfoColumn`].
const INFO_LOGICAL_BASE: usize = FIXED_COLS + VALUE_COLS;

impl InfoColumn {
    fn index(self) -> usize {
        INFO_COLUMNS
            .iter()
            .position(|col| *col == self)
            .unwrap_or(0)
    }

    fn id(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Publisher => "publisher",
            Self::Pid => "pid",
            Self::ProcessName => "image",
            Self::CommandLine => "cmdline",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Type => i18n::tr(K::ColType),
            Self::Publisher => i18n::tr(K::ColPublisher),
            Self::Pid => i18n::tr(K::ColPid),
            Self::ProcessName => i18n::tr(K::ColProcessName),
            Self::CommandLine => i18n::tr(K::PropCommandLine),
        }
    }

    fn width(self) -> f32 {
        match self {
            Self::Type => 150.0,
            Self::Publisher => 180.0,
            Self::Pid => 80.0,
            Self::ProcessName => 170.0,
            Self::CommandLine => 320.0,
        }
    }

    fn logical(self) -> usize {
        INFO_LOGICAL_BASE + self.index()
    }

    fn from_logical(logical: usize) -> Option<Self> {
        logical
            .checked_sub(INFO_LOGICAL_BASE)
            .and_then(|index| INFO_COLUMNS.get(index).copied())
    }

    /// The cell text of `row`. A group row answers only what its members
    /// share by construction (type, publisher); a process-specific value on a
    /// group would name one member as if it were the group.
    fn text(self, row: &RowData) -> std::borrow::Cow<'_, str> {
        use std::borrow::Cow;
        let own = !row.aggregate && !row.synthetic;
        match self {
            Self::Type => Cow::Borrowed(category_label(row.category)),
            Self::Publisher => Cow::Borrowed(row.publisher.as_deref().unwrap_or("")),
            Self::Pid if own => Cow::Owned(row.pid.to_string()),
            Self::ProcessName if own => Cow::Borrowed(row.image.as_str()),
            Self::CommandLine if own => Cow::Borrowed(row.command_line.as_deref().unwrap_or("")),
            Self::Pid | Self::ProcessName | Self::CommandLine => Cow::Borrowed(""),
        }
    }
}

/// The Type column's wording for a category: the singular of the section it
/// is listed in.
fn category_label(category: ProcCategory) -> &'static str {
    match category {
        ProcCategory::App => i18n::tr(K::TypeApp),
        ProcCategory::Background => i18n::tr(K::TypeBackground),
        ProcCategory::System if cfg!(target_os = "windows") => i18n::tr(K::TypeWindows),
        ProcCategory::System => i18n::tr(K::TypeSystem),
        ProcCategory::Unknown => i18n::tr(K::GroupUnknown),
    }
}

impl RowData {
    /// Where the row's icon comes from: a packaged application's logo in the
    /// variant drawn for the page's background, else the executable.
    pub fn icon_key(&self, dark: bool) -> Option<&str> {
        match &self.logo {
            Some(logo) if dark => Some(&logo.dark),
            Some(logo) => Some(&logo.light),
            None => self.icon_path.as_deref(),
        }
    }
}

/// Flattened display row — group headers and process rows share one fixed
/// height so `show_rows` can virtualize the whole list.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum DisplayRow {
    /// Group index (0=Apps 1=Background 2=System 3=Unknown) + the group count,
    /// computed before flattening so expansion state cannot change it.
    GroupHeader(u8, usize),
    Process(RowData),
}

/// Inline storage for a row's termination targets: ordinary process rows carry
/// exactly one identity with zero heap allocation, while aggregate group rows
/// carry all represented members.
#[derive(Debug, Clone)]
enum TerminationTargets {
    Single(crate::app::ProcessIdentity),
    Many(Vec<crate::app::ProcessIdentity>),
}

impl TerminationTargets {
    fn from_vec(mut v: Vec<crate::app::ProcessIdentity>) -> Self {
        if v.len() == 1 {
            Self::Single(v.swap_remove(0))
        } else {
            Self::Many(v)
        }
    }

    fn to_vec(&self) -> Vec<crate::app::ProcessIdentity> {
        match self {
            Self::Single(id) => vec![id.clone()],
            Self::Many(v) => v.clone(),
        }
    }
}

impl std::ops::Deref for TerminationTargets {
    type Target = [crate::app::ProcessIdentity];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Single(id) => std::slice::from_ref(id),
            Self::Many(v) => v.as_slice(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RowData {
    pub pid: u32,
    pub start_epoch_s: Option<i64>,
    pub depth: usize,
    pub name: String,
    /// The executable, for its shell icon and the file actions.
    pub icon_path: Option<String>,
    /// The packaged application's logo, painted instead of the executable's
    /// icon on the row named after the app (see [`RowData::icon_key`]).
    pub logo: Option<tm_core::model::PackageLogo>,
    /// The section the row is listed in, for the Type column.
    pub category: ProcCategory,
    /// File publisher (company) of the row's process, for the Publisher column.
    pub publisher: Option<String>,
    /// Image name of the row's process, for the Process name column.
    pub image: String,
    pub children: bool,
    /// Presentation-only application/family summary. It deliberately reuses
    /// the representative process identity as its stable expansion key, but
    /// is not itself an OS process. When expanded, the concrete representative
    /// appears below it as an ordinary row with its own values.
    pub aggregate: bool,
    /// Exact process identities represented by this visible row for End task.
    /// An aggregate group contains every represented member; ordinary process
    /// rows contain only themselves. Other process actions keep
    /// using the normal selection model and are deliberately unaffected.
    termination_targets: TerminationTargets,
    /// cpu %, mem bytes, disk bps, net bps, disk-activity %, gpu %
    /// (aggregated over the display subtree).
    pub values: [f64; VALUE_COLS],
    /// Per-column heat intensity normalized against the WHOLE display model
    /// before virtualization (audit P0.2): exactly 1.0 marks the column's
    /// top consumer.
    pub heat: [f32; VALUE_COLS],
    /// The numeric cell text by LOGICAL value index, formatted with the model
    /// (see `normalize_heat`, which finalizes both). Repaints re-use it: a
    /// scroll frame shows the same rows with the same values, and formatting
    /// them per frame re-created every visible string of the list.
    ///
    /// The text is DERIVED: `value_text` formats `values[li]` through the
    /// availability flag of that column, so this array can never disagree with
    /// what the row's own flags report.
    ///
    /// Careful with the name: the constructors below also bind a local called
    /// `cells`, which is the `CellValues` (numbers + `known`) they build this
    /// row from. This field is the formatted TEXT.
    pub cells: [Cow<'static, str>; VALUE_COLS],
    /// False when this row's CPU share was not measured in the window; the
    /// cell then reads "—". A zero would claim an idle process.
    ///
    /// A GROUP row is a lower bound when only some of its members reported a
    /// share: unmeasured members contribute nothing — the rule the network,
    /// disk and GPU columns already follow — so the cell shows what was
    /// measured, not the group's true total.
    pub cpu_available: bool,
    pub net_available: bool,
    /// False while the per-process disk trace is not running. Rendered "—";
    /// a zero here would claim the process touched no disk.
    pub disk_available: bool,
    /// False while the per-process GPU counters are not being collected.
    pub gpu_available: bool,
    /// True when the Memory number is resident memory (RSS) rather than the
    /// private working set — the Linux fallback, and only where EVERY process
    /// behind the row fell back, so a mixed sum stays silent instead of
    /// claiming one measurement it does not have (see
    /// [`value_columns::mem_is_rss`]).
    pub mem_rss: bool,
    pub status: ProcStatus,
    /// True when the OS reports this process as power throttled
    /// (Efficiency mode) — rendered straight from the snapshot, never from
    /// client-side bookkeeping (audit §8).
    pub power_throttled: bool,
    /// Pseudo-row ("System interrupts", "Terminated processes"): no OS
    /// process behind it — destructive actions are withheld.
    pub synthetic: bool,
    /// Search context: the row did not match the query and is shown only
    /// because a match sits below it (its app or group), so a match never
    /// appears without saying which application it belongs to. Drawn dimmed.
    pub context: bool,
    /// The visible windows behind this row (every member's, for a group), as
    /// (pid, window): what "Switch to" offers.
    pub windows: Vec<(u32, tm_core::model::WindowEntry)>,
    /// Command line for a concrete process, when available.
    pub command_line: Option<String>,
    /// Localized row-level explanation for a "—" in the CPU column, if any;
    /// pseudo-rows put their aggregate description here instead. The
    /// name/command-line tooltip outranks it while the pointer is over the
    /// name, so a row can still say what the process runs; the CPU cell always
    /// explains its own dash, and the rest of the row explains it too.
    pub tooltip: Option<String>,
}

#[derive(Default)]
pub struct State {
    /// LOGICAL column being sorted by: 0 = Name, 1 = Status, `FIXED_COLS + i`
    /// = value column `i`. Deliberately not a display index, so dragging a
    /// column somewhere else never silently re-sorts the table.
    pub sort_col: usize,
    pub ascending: bool,
    /// Expanded parent pids.
    pub expanded: HashSet<u32>,
    /// Expanded user rows (Benutzer tab reuses the same state).
    pub expanded_users: HashSet<u32>,
    /// Collapsed group headers [Apps, Background, System, Unknown].
    pub group_collapsed: [bool; 4],
    /// Process selected by keyboard type-navigation and waiting to be scrolled
    /// into the virtualized visible range.
    scroll_to_pid: Option<u32>,
    cache: Option<Cache>,
    view_generation: u64,
    /// Logical value-column index per display slot; the user's drag order.
    value_order: Vec<usize>,
    /// The optional columns turned on, in catalogue order.
    info_cols: Vec<InfoColumn>,
    /// Where the selection sat among the selectable rows last frame, so a
    /// selection emptied by its process exiting lands on the neighbour.
    last_selected_pos: Option<usize>,
}

impl State {
    /// Park the one-shot vertical scroll target for `pid` (resolved to a row
    /// index per frame by the table call). Also the route the global search
    /// commit uses from `app.rs`, which cannot reach the private field.
    pub(crate) fn park_scroll_to_pid(&mut self, pid: u32) {
        self.scroll_to_pid = Some(pid);
    }

    /// TM default: sorted by name ascending, columns in declaration order.
    pub fn new() -> Self {
        Self {
            ascending: true,
            value_order: value_columns::default_order(),
            ..Default::default()
        }
    }

    /// Display slot of the first value column: after Name, Status and the
    /// optional columns that are on.
    fn value_lead(&self) -> usize {
        FIXED_COLS + self.info_cols.len()
    }

    /// Display slot -> logical column.
    fn logical_col(&self, display: usize) -> usize {
        let info = self.info_cols.len();
        match display.checked_sub(FIXED_COLS) {
            Some(slot) if slot < info => self.info_cols[slot].logical(),
            Some(_) => value_columns::logical_col(&self.value_order, display - info),
            None => display,
        }
    }

    /// Logical column -> display slot. A hidden optional column has none and
    /// answers Name's; hiding the sorted column resets the sort first, so the
    /// sort caret never lands there.
    fn display_col(&self, logical: usize) -> usize {
        if let Some(col) = InfoColumn::from_logical(logical) {
            return self
                .info_cols
                .iter()
                .position(|candidate| *candidate == col)
                .map_or(0, |slot| FIXED_COLS + slot);
        }
        match logical.checked_sub(FIXED_COLS) {
            Some(_) => {
                value_columns::display_col(&self.value_order, logical) + self.info_cols.len()
            }
            None => logical,
        }
    }

    /// Move the value column at display slot `from` so it lands at slot `to`.
    /// Returns false when the gesture would change nothing.
    fn move_column(&mut self, from: usize, to: usize) -> bool {
        let info = self.info_cols.len();
        let (Some(from), Some(to)) = (from.checked_sub(info), to.checked_sub(info)) else {
            return false;
        };
        if from < FIXED_COLS || to < FIXED_COLS {
            return false;
        }
        value_columns::move_column(&mut self.value_order, from, to)
    }

    fn info_visible(&self, col: InfoColumn) -> bool {
        self.info_cols.contains(&col)
    }

    /// Turn an optional column on or off. Hiding the sorted column falls
    /// back to the default Name sort, like Details.
    pub fn set_info_visible(&mut self, col: InfoColumn, on: bool) {
        if on == self.info_visible(col) {
            return;
        }
        if on {
            self.info_cols.push(col);
            self.info_cols.sort_by_key(|candidate| candidate.index());
        } else {
            self.info_cols.retain(|candidate| *candidate != col);
            if self.sort_col == col.logical() {
                self.sort_col = 0;
                self.ascending = true;
            }
        }
        self.invalidate();
    }

    /// The optional columns that are on, as `id -> true` (absent = off, the
    /// default), for `Settings::col_visible`.
    pub fn saved_visibility(&self) -> std::collections::BTreeMap<String, bool> {
        self.info_cols
            .iter()
            .map(|col| (col.id().to_string(), true))
            .collect()
    }

    /// Adopt persisted optional columns; unknown ids are ignored. A restored
    /// sort on a column that is not on falls back to Name.
    pub fn apply_saved_visibility(&mut self, visible: &std::collections::BTreeMap<String, bool>) {
        self.info_cols = INFO_COLUMNS
            .iter()
            .copied()
            .filter(|col| visible.get(col.id()).copied().unwrap_or(false))
            .collect();
        if let Some(col) = InfoColumn::from_logical(self.sort_col)
            && !self.info_visible(col)
        {
            self.sort_col = 0;
            self.ascending = true;
        }
        self.invalidate();
    }

    /// Display order as stable ids, for persistence.
    fn saved_order(&self) -> Vec<String> {
        value_columns::saved_ids(&self.value_order)
    }

    /// Adopt a persisted order, ignoring unknown ids and appending any column
    /// the saved file predates. A settings file from an older build must
    /// never make a column disappear.
    pub fn apply_saved_order(&mut self, ids: &[String]) {
        value_columns::apply_saved(&mut self.value_order, ids);
    }

    /// Any change that affects the flattened display model bumps this
    /// generation so caches rebuild immediately instead of lagging one tick
    /// (expand/collapse, group toggles).
    pub fn invalidate(&mut self) {
        self.view_generation += 1;
    }

    /// The current display-model generation, for pages outside this module that
    /// must notice a structural change (`tabs::users` warms icons per rebuild).
    pub fn view_generation(&self) -> u64 {
        self.view_generation
    }

    pub fn toggle_expanded(&mut self, pid: u32) {
        if !self.expanded.remove(&pid) {
            self.expanded.insert(pid);
        }
        self.invalidate();
    }

    pub fn toggle_group(&mut self, gi: usize) {
        if gi < self.group_collapsed.len() {
            self.group_collapsed[gi] = !self.group_collapsed[gi];
            self.invalidate();
        }
    }
}

struct Cache {
    key: (u64, u64, String, usize, bool),
    rows: Vec<DisplayRow>,
    /// Display indices of the SELECTABLE rows, in display order.
    ///
    /// Selection movement, its Shift range and the scroll request all need
    /// exactly this sequence, so it is built with the model instead of being
    /// re-filtered on every repaint.
    ///
    /// INVARIANT: it is only correct for the expansion state that built it, and
    /// `key` reaches that state INDIRECTLY — through `view_generation`, not
    /// through the `expanded`/`group_collapsed` sets themselves. Every mutation
    /// of those sets must bump that generation: `State::toggle_expanded` and
    /// `State::toggle_group` do it themselves, and the Expand all / Collapse
    /// all menu items call `State::invalidate` right after editing the set. A
    /// future writer who inserts into `expanded` directly, without invalidating,
    /// leaves this index describing a model that no longer exists.
    selectable: Vec<usize>,
}

/// Issue an Efficiency-mode toggle driven by the SNAPSHOT's OS-reported
/// state, then force one fresh sample so the UI re-renders truth (audit §8):
/// no client-side bookkeeping can claim a state Windows does not confirm.
pub(crate) fn toggle_efficiency_mode(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    target: &crate::app::ProcessIdentity,
) {
    // Same identity discipline as End Task (audit §7): never act on a
    // recycled PID.
    if !app.identity_is_live(target) {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    let snap = app.latest_snapshot();
    let Some(p) = snap.as_ref().and_then(|s| s.process(target.pid)) else {
        return;
    };
    let on = !p.power_throttled.unwrap_or(false);
    let actions = app.actions.clone();
    let pid = target.pid;
    let start = target.start_epoch_s;
    // Even when sampling is paused, produce exactly one fresh sample so the
    // leaf/state re-render from returned OS state immediately — but only
    // AFTER the action landed. Refreshing beside the dispatch (as this did)
    // sampled the process before the worker thread had touched it.
    app.run_action_refreshing(
        ctx,
        || i18n::tr(K::EfficiencyChanged).to_string(),
        move || actions.set_efficiency_mode_checked(pid, start, on),
    );
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let Some(snap) = app.latest_snapshot() else {
        ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
        return;
    };

    let caps = app.actions.capabilities();
    crate::app_ui::tab_header(
        app,
        ui,
        &pal,
        |app, ui| {
            let ctx = ui.ctx().clone();
            let suspended = app.primary_suspended();
            let (suspend_icon, suspend_label) = if suspended {
                (Icon::Play, i18n::tr(K::ResumeProc))
            } else {
                (Icon::Pause, i18n::tr(K::SuspendProc))
            };
            if crate::app_ui::header_cmd_button(
                ui,
                &pal,
                suspend_icon,
                suspend_label,
                caps.suspend_resume && !app.selection.is_empty(),
            ) {
                let targets = app
                    .live_selection_targets()
                    .into_iter()
                    .map(|(identity, _)| identity)
                    .collect();
                app.set_suspended_batch(&ctx, targets, !suspended);
            }
            if crate::app_ui::header_cmd_button(
                ui,
                &pal,
                Icon::Leaf,
                i18n::tr(K::EfficiencyMode),
                caps.efficiency_mode && !app.selection.is_empty(),
            ) {
                let targets = app.live_selection_targets();
                match targets.as_slice() {
                    [(identity, _)] => toggle_efficiency_mode(app, &ctx, &identity.clone()),
                    _ => {
                        let on = !app.primary_efficiency_mode();
                        let targets = targets.into_iter().map(|(identity, _)| identity).collect();
                        app.set_efficiency_mode_batch(&ctx, targets, on);
                    }
                }
            }
            if crate::app_ui::header_cmd_button(
                ui,
                &pal,
                Icon::Close,
                i18n::tr(K::EndTask),
                caps.end_process && !app.selection.is_empty(),
            ) {
                app.end_selected(&ctx);
            }
        },
        |app, ui| {
            if menu::item(ui, i18n::tr(K::ExpandAll)).clicked() {
                if let Some(snap) = app.latest_snapshot() {
                    for p in &snap.processes {
                        app.processes_state.expanded.insert(p.pid);
                    }
                }
                app.processes_state.invalidate();
                ui.close();
            }
            if menu::item(ui, i18n::tr(K::CollapseAll)).clicked() {
                app.processes_state.expanded.clear();
                app.processes_state.invalidate();
                ui.close();
            }
            // The group headers are not selectable rows, so this is the
            // keyboard's way to their chevrons.
            menu::submenu(ui, i18n::tr(K::ExpandedGroups), |ui| {
                let unclassified = app.latest_snapshot().is_some_and(|snap| {
                    snap.processes
                        .iter()
                        .any(|p| p.category == ProcCategory::Unknown)
                });
                for gi in 0..if unclassified { 4 } else { 3 } {
                    let shown = !app.processes_state.group_collapsed[gi as usize];
                    if menu::check(ui, group_label(gi), shown).clicked() {
                        app.processes_state.toggle_group(gi as usize);
                    }
                }
            });
            menu::separator(ui);
            if menu::item(ui, i18n::tr(K::SelectAll)).clicked() {
                app.select_all_requested = true;
                ui.close();
            }
            crate::app_ui::row_spacing_menu(app, ui, "processes");
        },
    );

    let value_order = app.processes_state.value_order.clone();
    let info_cols = app.processes_state.info_cols.clone();
    let value_lead = app.processes_state.value_lead();
    let row_h = app.row_height("processes");
    // Only the numeric block is draggable: `heat_cells` paints the blue band
    // as one contiguous span, and the Name cell owns the tree chevron.
    let mut table = app
        .make_table("processes", columns(&value_order, &info_cols))
        .with_row_height(row_h)
        .reorderable(value_lead..value_lead + VALUE_COLS)
        .with_heat_from(value_lead);

    // Rebuild the flattened model only when snapshot/search/sort/view-state
    // changes — expansion is part of the key (§11.1).
    let key = (
        snap.timestamp_ms,
        app.processes_state.view_generation,
        app.search.clone(),
        app.processes_state.sort_col,
        app.processes_state.ascending,
    );
    let mut cache = app.processes_state.cache.take();
    let cache_stale = cache.as_ref().is_none_or(|c| c.key != key);
    if cache_stale {
        let expanded = app.processes_state.expanded.clone();
        let groups = app.processes_state.group_collapsed;
        let built = build_display_rows(&snap, &key.2, key.3, key.4, &expanded, &groups);
        // Warm every icon the new rows will ask for, once, before they are
        // first painted: a row whose icon is still being resolved paints an
        // empty cell, and the paint path may only ask for the rows it shows.
        let dark = ui.visuals().dark_mode;
        app.prefetch_icon_keys(built.iter().filter_map(|row| match row {
            DisplayRow::Process(process) => process.icon_key(dark),
            DisplayRow::GroupHeader(..) => None,
        }));
        let selectable = selectable_indices(&built, &expanded);
        cache = Some(Cache {
            key: key.clone(),
            rows: built,
            selectable,
        });
        app.note_table_model_rebuild();
    }
    let Some(model) = cache.as_ref() else { return };
    let rows = &model.rows;
    let selectable = &model.selectable;

    // Task-Manager-style type navigation: typed letters accumulate into a
    // word, so "svc" lands on svchost.exe instead of jumping to whatever
    // starts with "c". One letter (or the same letter repeated) still cycles
    // and wraps in the exact flattened/sorted order shown on screen.
    // While a dialog is up it owns the keyboard: the page's nav, type-ahead,
    // row keys and menu key all stand down (`TaskManApp::modal_open`).
    let dialog_open = app.modal_open();
    if let Some(typed) = search::list_type_ahead(ui.ctx(), "processes", dialog_open) {
        let selected = app.selection.primary().map(|p| p.pid);
        let candidates = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Process(row)
                    if row_is_selectable(row, &app.processes_state.expanded) =>
                {
                    Some((row.pid, row.name.as_str()))
                }
                DisplayRow::GroupHeader(..) => None,
                DisplayRow::Process(_) => None,
            })
            .collect::<Vec<_>>();
        if let Some(pid) = search::type_ahead_match(candidates, selected, &typed)
            && let Some(row) = rows.iter().find_map(|row| match row {
                DisplayRow::Process(row)
                    if row.pid == pid && row_is_selectable(row, &app.processes_state.expanded) =>
                {
                    Some(row)
                }
                _ => None,
            })
        {
            select_row(app, row);
        }
    }

    handle_keyboard_navigation(app, ui.ctx(), rows, selectable, dialog_open);

    let agg = Aggregates::from_snapshot(&snap);
    let logical_aggs = agg.strings();
    // Header totals are produced in logical order and shown in display order.
    let aggs: Vec<String> = value_columns::in_display_order(&value_order, &logical_aggs);
    prepare_auto_fit_widths(ui, &mut table, rows, &aggs, &value_order, &info_cols);

    let avail = tablekit::table_avail(ui);
    // Where the header row lands, captured before the table consumes the
    // space: a right-click there opens the column menu (see `header_menu`).
    let header_rect = egui::Rect::from_min_size(
        ui.cursor().min,
        // The header carries the totals row, so it is the tall variant.
        egui::vec2(avail.min(table.total_width()), tablekit::HEADER_H),
    );
    // Consume any pending scroll request as a flat display-row index so the
    // table can bring it into view vertically even when it lies outside the
    // currently rendered virtualization window.
    let focus_row =
        app.processes_state.scroll_to_pid.take().and_then(|pid| {
            resolve_focus_row(pid, rows, selectable, &app.processes_state.expanded)
        });

    // Keep the viewport pinned to the rows the user is looking at when the
    // model is rebuilt: the list re-sorts every sample and processes spawn or
    // exit anywhere, including above the viewport. The selected row wins
    // while it is visible; when the selection is an expanded family head the
    // visible highlighted row is its concrete child, not the aggregate row,
    // so resolve the key through the selectable row. Only a rebuilt model
    // consumes it (`scrolled_rows` reads `prefer_key` on its anchor branch),
    // so a plain scroll frame never pays for the scan.
    let selected_key = if cache_stale {
        app.selection.primary().and_then(|id| {
            rows.iter().find_map(|row| match row {
                DisplayRow::Process(row)
                    if row.pid == id.pid
                        && row.start_epoch_s == id.start_epoch_s
                        && row_is_selectable(row, &app.processes_state.expanded) =>
                {
                    Some(process_row_key(row))
                }
                _ => None,
            })
        })
    } else {
        None
    };
    let key_of = |i: usize| rows.get(i).map_or(u64::MAX, display_row_key);
    let anchor = tablekit::ScrollAnchor {
        model_changed: cache_stale,
        prefer_key: selected_key,
        key_of: &key_of,
    };

    let clicked = tablekit::scrolled_rows(
        "processes",
        ui,
        &pal,
        &mut table,
        avail,
        Some((
            app.processes_state
                .display_col(app.processes_state.sort_col),
            app.processes_state.ascending,
        )),
        Some(&aggs),
        rows.len(),
        (!app.search.is_empty()).then_some(i18n::tr(K::NoMatches)),
        focus_row,
        Some(anchor),
        |ui, table, _avail, content_w, range| {
            // One heat-cell buffer for the whole visible window: the cells only
            // BORROW the model's text, so it is refilled per row instead of
            // being allocated per row.
            let mut cells = Vec::with_capacity(VALUE_COLS);
            for i in range {
                match rows.get(i) {
                    Some(DisplayRow::GroupHeader(gi, total)) => {
                        group_header(app, ui, &pal, *gi, *total, content_w, table.row_h);
                    }
                    Some(DisplayRow::Process(row)) => {
                        row_ui(app, ui, &pal, table, row, rows, i, &mut cells);
                    }
                    None => {}
                }
            }
        },
    );
    let (icon_memo_hits, icon_lookups) = table.icon_memo_counts();
    app.note_icon_work(icon_memo_hits, icon_lookups);
    if let Some(col) = clicked {
        let logical = app.processes_state.logical_col(col);
        if app.processes_state.sort_col == logical {
            app.processes_state.ascending = !app.processes_state.ascending;
        } else {
            app.processes_state.sort_col = logical;
            // Numeric columns default descending, name ascending.
            app.processes_state.ascending = col == 0 || !table.cols[col].numeric;
        }
        app.persist_sort(
            "processes",
            table.cols[col].id,
            app.processes_state.ascending,
        );
    }
    if let Some((from, to)) = table.take_reorder()
        && app.processes_state.move_column(from, to)
    {
        // Widths are stored per column id, so they follow their column; only
        // the order itself has to be written out.
        let order = app.processes_state.saved_order();
        app.persist_column_order("processes", order, &default_value_order_ids());
        app.processes_state.invalidate();
    }
    header_menu(app, ui, header_rect, dialog_open);
    app.persist_table(&table);
    app.processes_state.cache = cache;
}

/// Native Task Manager's header menu: right-click a column header (or press
/// the Menu key / Shift+F10 on a focused header) to choose which optional
/// columns are shown. Name and Status are always on.
fn header_menu(app: &mut TaskManApp, ui: &egui::Ui, header_rect: egui::Rect, dialog_open: bool) {
    let ctx = ui.ctx().clone();
    let pointer_open = ctx.input(|i| {
        i.pointer.button_clicked(egui::PointerButton::Secondary)
            && i.pointer
                .interact_pos()
                .is_some_and(|pos| header_rect.contains(pos))
    });
    let keyboard_open = !dialog_open
        && !ctx.any_popup_open()
        && ctx.input(|i| {
            i.key_pressed(egui::Key::Menu) || (i.key_pressed(egui::Key::F10) && i.modifiers.shift)
        })
        && tablekit::header_has_focus(&ctx, "processes");
    let open_at = if pointer_open && !dialog_open {
        ctx.input(|i| i.pointer.interact_pos())
    } else if keyboard_open {
        Some(header_rect.left_bottom())
    } else {
        None
    };
    let mut changed = false;
    menu::area_menu(
        &ctx,
        egui::Id::unique("processes-header-menu"),
        ui.layer_id(),
        open_at,
        keyboard_open,
        |ui| {
            let _ = menu::check_enabled(ui, i18n::tr(K::ColName), true, false);
            for col in INFO_COLUMNS {
                if col == InfoColumn::Publisher {
                    // Native order: Type, Status, Publisher, …
                    let _ = menu::check_enabled(ui, i18n::tr(K::ColStatus), true, false);
                }
                let mut on = app.processes_state.info_visible(col);
                if menu::toggle(ui, col.label(), &mut on).clicked() {
                    app.processes_state.set_info_visible(col, on);
                    changed = true;
                    ui.close();
                }
            }
        },
    );
    if changed {
        persist_info_columns(app);
    }
}

fn persist_info_columns(app: &mut TaskManApp) {
    let visible = app.processes_state.saved_visibility();
    if visible.is_empty() {
        app.shared.settings.col_visible.remove("processes");
    } else {
        app.shared
            .settings
            .col_visible
            .insert("processes".to_string(), visible);
    }
    let sort_col = app.processes_state.sort_col;
    let ascending = app.processes_state.ascending;
    if let Some(id) = column_ids().get(sort_col) {
        app.persist_sort("processes", id, ascending);
    }
    app.save_settings();
}

/// Arrow/Home/End/Page navigation for the virtualized process model, plus
/// tree-aware Left/Right behavior. Selection is always an exact identity;
/// synthetic accounting rows are deliberately skipped.
fn handle_keyboard_navigation(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    rows: &[DisplayRow],
    selectable: &[usize],
    dialog_open: bool,
) {
    if search::content_has_focus(ctx) && app.selection.is_empty() && !selectable.is_empty() {
        // Re-select at the position the vanished selection occupied (End
        // task, or the process exiting on its own) instead of jumping the
        // view to the top of the list.
        let at = selection_fallback_index(app.processes_state.last_selected_pos, selectable.len());
        if let Some(row) = selectable_row(rows, selectable, at) {
            select_row(app, row);
        }
    }
    let selected_pid = app.selection.primary().map(|p| p.pid);
    let selected_pos = selected_pid.and_then(|pid| {
        (0..selectable.len())
            .position(|i| selectable_row(rows, selectable, i).is_some_and(|r| r.pid == pid))
    });
    app.processes_state.last_selected_pos = selected_pos;
    // The display order is only materialized for the two gestures that need
    // it, never per frame.
    let order = || -> Vec<crate::app::ProcessIdentity> {
        (0..selectable.len())
            .filter_map(|i| selectable_row(rows, selectable, i))
            .map(identity_of)
            .collect()
    };
    let select_all = std::mem::take(&mut app.select_all_requested)
        || (!ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)));
    if select_all {
        app.selection.select_all(&order());
    }
    // Page movement spans the rows the table actually shows — not the whole
    // window content height, which counts the header and toolbar and used to
    // overshoot by half a page.
    let row_h = app.row_height("processes");
    let page_rows = tablekit::page_rows(ctx, "processes", row_h)
        .unwrap_or_else(|| (ctx.content_rect().height() / row_h).floor().max(1.0) as usize);
    // While a header cell or resize handle owns the arrows, egui's spatial
    // navigation moves between header widgets; the selection must not also
    // move (see `tablekit::header_has_focus`).
    if let Some(nav) =
        search::list_nav(ctx, dialog_open).filter(|_| !tablekit::header_has_focus(ctx, "processes"))
        && let Some(next) = search::moved_index(selectable.len(), selected_pos, nav, page_rows)
        && let Some(row) = selectable_row(rows, selectable, next)
    {
        if ctx.input(|i| i.modifiers.shift) {
            app.selection.select_range(identity_of(row), &order());
            app.processes_state.scroll_to_pid = Some(row.pid);
        } else {
            select_row(app, row);
        }
    }

    // Enter/Space belong to the row layer only while nothing else can claim
    // them (a focused widget would activate itself on the same keypress).
    if search::row_action_gate(ctx, dialog_open) {
        let (space, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::Enter),
            )
        });
        let primary = app.selection.primary().cloned().and_then(|primary| {
            (0..selectable.len())
                .filter_map(|i| selectable_row(rows, selectable, i))
                .find(|row| row.pid == primary.pid)
        });
        if let Some(row) = primary {
            if space {
                // The focused row of a multi-select list toggles in and out.
                app.selection.toggle(identity_of(row), &order());
            } else if enter {
                // Same as double-click: the row (a group head carries every
                // member) lands selected on the Details page.
                app.pending_details_focus =
                    Some(crate::app::PendingDetailsFocus(details_focus_targets(row)));
                app.tab = crate::app::Tab::Details;
            }
        }
    }

    if !search::nav_gate(ctx, dialog_open) || tablekit::header_has_focus(ctx, "processes") {
        return;
    }
    let (left, right) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowLeft),
            i.key_pressed(egui::Key::ArrowRight),
        )
    });
    let Some(pid) = app.selection.primary().map(|p| p.pid) else {
        return;
    };
    let Some(slot) = (0..selectable.len())
        .position(|i| selectable_row(rows, selectable, i).is_some_and(|r| r.pid == pid))
    else {
        return;
    };
    let display_idx = selectable[slot];
    let Some(DisplayRow::Process(current)) = rows.get(display_idx) else {
        return;
    };

    if right && current.children {
        if !app.processes_state.expanded.contains(&pid) {
            app.processes_state.toggle_expanded(pid);
        } else if let Some(DisplayRow::Process(child)) = rows.get(display_idx + 1)
            && child.depth > current.depth
            && !child.synthetic
        {
            select_row(app, child);
        }
    } else if left {
        if current.children && app.processes_state.expanded.contains(&pid) {
            app.processes_state.toggle_expanded(pid);
        } else if current.depth > 0 {
            // Move selection up to the nearest parent row.
            // If the parent is an aggregate group head at depth 0,
            // collapsing it must transfer selection to that parent so the selection
            // does not stay trapped on a hidden child.
            let parent_row = rows[..display_idx].iter().rev().find_map(|row| match row {
                DisplayRow::Process(parent)
                    if !parent.synthetic && parent.depth < current.depth =>
                {
                    Some(parent)
                }
                _ => None,
            });
            if let Some(parent) = parent_row {
                if parent.aggregate {
                    app.processes_state.toggle_expanded(parent.pid);
                    app.selection.select_single(identity_of(parent));
                    app.processes_state.scroll_to_pid = Some(parent.pid);
                } else {
                    select_row(app, parent);
                }
            }
        }
    }
}

/// Name for the Processes list: the friendly description with the exact image
/// name behind it — `Microsoft Edge (msedge.exe)`.
///
/// Processes is the app list, so the description leads; the image name is
/// what a person types into a search, a script or a ticket, so it is there
/// too. A process with no version metadata has no description to lead with,
/// and `explorer.exe (explorer.exe)` helps nobody, so the bracket is dropped
/// when it would only repeat the name.
///
/// Process COUNTS use square brackets (`Microsoft Edge (msedge.exe) [24]`)
/// precisely so the two cannot be confused.
///
/// A packaged application's entry process leads with the application's name,
/// as native Task Manager does: `Notepad++ (dllhost.exe)` says whose code the
/// COM surrogate runs, which its own description ("COM Surrogate") never can.
fn process_display_name(p: &ProcessEntry) -> String {
    if let Some(host) = service_host_label(p) {
        return format!("{}: {host}", i18n::tr(K::ServiceHost));
    }
    let shown = leading_name(p);
    if shown.eq_ignore_ascii_case(&p.name) {
        p.name.clone()
    } else {
        format!("{shown} ({})", p.name)
    }
}

/// The name a row leads with, and sorts by: the packaged application's name
/// when the process is its entry, else the process's own description.
fn leading_name(p: &ProcessEntry) -> &str {
    p.package_app_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| p.shown_name())
}

/// "Windows Update" / "Windows Update (+2)" for a service-host row.
///
/// Only `svchost.exe` gets the "Service Host:" prefix: other service hosts
/// (WMI, task host, COM+) keep their own description, exactly like native
/// Task Manager. The full list is available in the properties dialog and as
/// the row tooltip, so a host with several services is not truncated away.
fn service_host_label(p: &ProcessEntry) -> Option<String> {
    if !p.name.eq_ignore_ascii_case("svchost.exe") {
        return None;
    }
    let full = p.service_name.as_deref()?.trim();
    if full.is_empty() {
        return None;
    }
    let mut parts = full
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty());
    let first = parts.next()?;
    let extra = parts.count();
    Some(if extra > 0 {
        format!("{first} (+{extra})")
    } else {
        first.to_string()
    })
}

/// Label for an expandable family row. A service-host family uses the
/// generic "Service Host" form so the collapsed Windows section never claims
/// to be one specific service.
fn family_label(head: &ProcessEntry, members: &[&ProcessEntry]) -> String {
    if members
        .iter()
        .all(|member| member.name.eq_ignore_ascii_case("svchost.exe"))
    {
        i18n::tr(K::ServiceHost).to_string()
    } else {
        process_display_name(head)
    }
}

/// Hover text for an expandable family: the full service list, one per line.
fn family_tooltip(members: &[&ProcessEntry]) -> Option<String> {
    let names = members
        .iter()
        .filter_map(|member| member.service_name.as_deref())
        .collect::<Vec<_>>();
    (!names.is_empty()).then(|| names.join("\n"))
}

fn process_identity(process: &ProcessEntry) -> crate::app::ProcessIdentity {
    crate::app::ProcessIdentity {
        pid: process.pid,
        start_epoch_s: process.creation_identity(),
    }
}

/// Processes to land on in Details for this visible row: a concrete process
/// is itself; a group row carries every member so the whole group arrives
/// selected there (double-click and "Go to details" share this semantics).
fn details_focus_targets(row: &RowData) -> Vec<crate::app::ProcessIdentity> {
    if row.aggregate {
        row.termination_targets.to_vec()
    } else {
        vec![crate::app::ProcessIdentity {
            pid: row.pid,
            start_epoch_s: row.start_epoch_s,
        }]
    }
}

fn identity_of(row: &RowData) -> crate::app::ProcessIdentity {
    crate::app::ProcessIdentity {
        pid: row.pid,
        start_epoch_s: row.start_epoch_s,
    }
}

fn row_is_selectable(row: &RowData, expanded: &HashSet<u32>) -> bool {
    // A group row in a search is context for the matches below it, which are
    // always listed: selecting it would act on members the search filtered
    // away.
    !row.synthetic && (!row.aggregate || !(row.context || expanded.contains(&row.pid)))
}

/// Display indices of every selectable row, in display order — the sequence
/// arrow movement, Shift ranges and the scroll request all walk.
fn selectable_indices(rows: &[DisplayRow], expanded: &HashSet<u32>) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| match row {
            DisplayRow::Process(row) if row_is_selectable(row, expanded) => Some(index),
            _ => None,
        })
        .collect()
}

/// Resolve a one-shot scroll request to a display-row index.
///
/// The cached index is authoritative EXCEPT when this frame's navigation changed
/// the expansion state after the model was built: arrow-collapsing an aggregate
/// parent selects that parent, and collapsing is exactly what makes it a
/// selectable row again (`row_is_selectable`). The request is one-shot (the
/// caller already `take`s it), so a miss falls back to a scan against the LIVE
/// expansion state rather than dropping the scroll for that frame.
fn resolve_focus_row(
    pid: u32,
    rows: &[DisplayRow],
    selectable: &[usize],
    expanded: &HashSet<u32>,
) -> Option<usize> {
    selectable
        .iter()
        .copied()
        .find(|&index| matches!(rows.get(index), Some(DisplayRow::Process(p)) if p.pid == pid))
        .or_else(|| {
            rows.iter().position(|row| match row {
                DisplayRow::Process(p) if p.pid == pid => row_is_selectable(p, expanded),
                _ => false,
            })
        })
}

/// A selectable row's data, addressed by its SELECTABLE position.
///
/// The model build records which display rows are selectable, so nothing on
/// the repaint path has to re-filter the list: the selection layer runs every
/// frame, a rebuild only when the data or the ordering changed.
fn selectable_row<'a>(
    rows: &'a [DisplayRow],
    selectable: &[usize],
    index: usize,
) -> Option<&'a RowData> {
    selectable
        .get(index)
        .and_then(|&display| rows.get(display))
        .and_then(|row| match row {
            DisplayRow::Process(row) => Some(row),
            DisplayRow::GroupHeader(..) => None,
        })
}

fn resolve_termination_targets(
    app: &TaskManApp,
    identities: impl IntoIterator<Item = crate::app::ProcessIdentity>,
) -> Vec<(crate::app::ProcessIdentity, String)> {
    let Some(snapshot) = app.latest_snapshot() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for identity in identities {
        if !seen.insert(identity.clone()) || !app.identity_is_live(&identity) {
            continue;
        }
        let Some(process) = snapshot.process(identity.pid).filter(|p| !p.synthetic) else {
            continue;
        };
        targets.push((identity, process.shown_name().to_string()));
    }
    targets
}

/// Resolve the current Processes-page selection according to what each visible
/// row represents. A single collapsed `App [N]` row expands to all N exact
/// identities for End task; expanded group heads and child rows stay singular.
/// Rebuild the display model at action time so an expand/collapse click in the
/// preceding frame can never leave destructive semantics one cache generation
/// behind the UI.
pub(crate) fn termination_targets_for_selection(
    app: &TaskManApp,
) -> Vec<(crate::app::ProcessIdentity, String)> {
    let Some(snapshot) = app.latest_snapshot() else {
        return Vec::new();
    };
    let rows = build_display_rows(
        &snapshot,
        &app.search,
        app.processes_state.sort_col,
        app.processes_state.ascending,
        &app.processes_state.expanded,
        &app.processes_state.group_collapsed,
    );
    let selected: HashSet<crate::app::ProcessIdentity> =
        app.selection.all().iter().cloned().collect();
    let mut matched = HashSet::new();
    let mut represented = Vec::new();
    for display_row in rows {
        let DisplayRow::Process(row) = display_row else {
            continue;
        };
        if row.aggregate && app.processes_state.expanded.contains(&row.pid) {
            continue;
        }
        let identity = identity_of(&row);
        if selected.contains(&identity) {
            matched.insert(identity);
            represented.extend(row.termination_targets.iter().cloned());
        }
    }
    // A selected child can become hidden when its ancestor is collapsed. Do
    // not silently turn that pre-existing selection into the ancestor's whole
    // group; preserve the exact selected process as a fallback.
    represented.extend(
        selected
            .into_iter()
            .filter(|identity| !matched.contains(identity)),
    );
    resolve_termination_targets(app, represented)
}

/// The process the global search commits to: the FIRST selectable row of the
/// table's current display model — the same filtered, flattened, sorted order
/// the type-ahead walk uses — so Enter lands on exactly the row type-ahead's
/// first match would be, whatever the live sort. The display model is rebuilt
/// here (`build_display_rows` already applies the search query), which is what
/// keeps this helper the single source of truth alongside the table. Pure over
/// snapshot + state so it is testable without a window.
pub(crate) fn first_search_match_in_display_order(
    snap: &Snapshot,
    raw_search: &str,
    state: &State,
) -> Option<crate::app::ProcessIdentity> {
    let rows = build_display_rows(
        snap,
        raw_search,
        state.sort_col,
        state.ascending,
        &state.expanded,
        &state.group_collapsed,
    );
    rows.iter().find_map(|row| match row {
        // The first MATCH, not the application row placing it.
        DisplayRow::Process(row) if !row.context && row_is_selectable(row, &state.expanded) => {
            Some(identity_of(row))
        }
        _ => None,
    })
}

/// Every selectable row as an identity, in display order — the order a
/// Shift-click range is taken in. Group headers and the synthetic
/// CPU-attribution rows are not selectable and so are not in it.
fn selectable_identities(rows: &[DisplayRow]) -> Vec<crate::app::ProcessIdentity> {
    let mut seen = HashSet::new();
    rows.iter()
        .filter_map(|row| match row {
            DisplayRow::Process(row) if !row.synthetic => {
                let identity = identity_of(row);
                seen.insert(identity.clone()).then_some(identity)
            }
            _ => None,
        })
        .collect()
}

/// Row to select when the table has focus but nothing is selected: the
/// position the previous selection held (its successor slid into it), clamped
/// to the list, or the top when there was none.
pub(crate) fn selection_fallback_index(last: Option<usize>, len: usize) -> usize {
    last.unwrap_or(0).min(len.saturating_sub(1))
}

fn select_row(app: &mut TaskManApp, row: &RowData) {
    app.selection.select_single(identity_of(row));
    app.processes_state.scroll_to_pid = Some(row.pid);
}

/// Intrinsic widths come from the complete flattened display model, never
/// the virtualized visible range. This makes separator double-click stable
/// regardless of scroll position and accounts for tree indentation/icons.
fn prepare_auto_fit_widths(
    ui: &egui::Ui,
    table: &mut tablekit::TmTable,
    rows: &[DisplayRow],
    aggs: &[String],
    value_order: &[usize],
    info_cols: &[InfoColumn],
) {
    if !tablekit::auto_fit_wanted(ui) {
        return;
    }
    let header =
        |i: usize| tablekit::text_width(ui, table.cols[i].label, tablekit::FONT_HDR_LABEL) + 28.0;
    let mut widths = (0..table.cols.len()).map(header).collect::<Vec<_>>();

    for row in rows {
        let DisplayRow::Process(row) = row else {
            continue;
        };
        widths[0] = widths[0].max(
            tablekit::text_width(ui, &row.name, tablekit::FONT_ROW)
                + 66.0
                + row.depth as f32 * 22.0,
        );
        // The Status cell renders glyphs plus at most the "not responding"
        // text, so auto-fit measures exactly that, not the tooltip wording.
        let glyphs = u8::from(row.status == ProcStatus::Suspended) + u8::from(row.power_throttled);
        let mut status_w = 20.0 + f32::from(glyphs) * STATUS_GLYPH_W;
        if row.status == ProcStatus::NotResponding {
            status_w += tablekit::text_width(ui, i18n::tr(K::StNotResponding), tablekit::FONT_ROW);
        }
        widths[1] = widths[1].max(status_w);
        for (i, col) in info_cols.iter().enumerate() {
            let text = col.text(row);
            widths[FIXED_COLS + i] = widths[FIXED_COLS + i]
                .max(tablekit::text_width(ui, &text, tablekit::FONT_ROW) + 22.0);
        }
        let lead = FIXED_COLS + info_cols.len();
        for (i, &li) in value_order.iter().enumerate() {
            let text = value_text(row, li);
            widths[lead + i] = widths[lead + i]
                .max(tablekit::text_width(ui, text.as_ref(), tablekit::FONT_ROW) + 22.0);
        }
    }
    for (col, agg) in table.numeric_indices().zip(aggs.iter()).collect::<Vec<_>>() {
        widths[col] = widths[col].max(tablekit::text_width(ui, agg, tablekit::FONT_AGG) + 36.0);
    }
    table.apply_auto_fit(widths);
}

fn group_label(gi: u8) -> &'static str {
    match gi {
        0 => i18n::tr(K::GroupApps),
        1 => i18n::tr(K::GroupBackground),
        3 => i18n::tr(K::GroupUnknown),
        // The third group is Windows' OS infrastructure; calling it "Windows
        // processes" on Linux reads wrong, so use the neutral name there.
        _ if cfg!(target_os = "windows") => i18n::tr(K::GroupWindows),
        _ => i18n::tr(K::GroupSystem),
    }
}

/// Collapsible group header ("Apps [5]") at standard row height so the list
/// stays virtualizable. The count is in square brackets like every other
/// process count on this page, because round ones now mean an image name.
fn group_header(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    gi: u8,
    total: usize,
    width: f32,
    row_h: f32,
) {
    let label = group_label(gi);
    // Exactly the table's content width — matching the rows keeps the
    // horizontal scroll extents (and thus header/body alignment) identical.
    // Non-focusable like every row (see `TmTable::row`): the keyboard collapses
    // a group from the page's overflow menu.
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, row_h), egui::Sense::CLICK);
    // TM group headers sit directly on the window background — no fill band
    // (the old subtle tint read as a misplaced stripe).
    let cx = rect.left() + 14.0;
    let caret_rect =
        egui::Rect::from_center_size(egui::Pos2::new(cx, rect.center().y), egui::vec2(16.0, 16.0));
    crate::icons::draw_at(
        ui,
        caret_rect,
        if app
            .processes_state
            .group_collapsed
            .get(gi as usize)
            .copied()
            .unwrap_or(false)
        {
            Icon::ChevronRight
        } else {
            Icon::ChevronDown
        },
        pal.text_dim,
    );
    let font_size = if row_h <= tablekit::ROW_H_DENSE {
        14.5
    } else {
        20.0
    };
    ui.painter().text(
        egui::Pos2::new(rect.left() + 28.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        format!("{label} [{total}]"),
        egui::FontId::proportional(font_size),
        pal.text,
    );
    if resp.clicked() {
        app.processes_state.toggle_group(gi as usize);
    }
}

/// One visible process row. `cells` is the caller's heat-cell buffer: it lives
/// for the whole visible window and is refilled here, because the cell text is
/// borrowed from the row model rather than formatted on the spot.
#[allow(clippy::too_many_arguments)]
fn row_ui<'a>(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    table: &tablekit::TmTable,
    row: &'a RowData,
    all_rows: &[DisplayRow],
    index: usize,
    cells: &mut Vec<HeatCell<'a>>,
) {
    let expanded = app.processes_state.expanded.contains(&row.pid);
    let selectable = row_is_selectable(row, &app.processes_state.expanded);
    let selected = selectable && app.selection.contains_pid(row.pid);
    let (rect, resp) = table.row(
        ui,
        pal,
        selected,
        (row.pid, row.start_epoch_s, row.aggregate),
    );
    table.describe_row(ui, &resp, &row.name, index);

    // Chevron + icon + name.
    let seed = egui::Id::unique(("proc-chev", row.pid, row.start_epoch_s.unwrap_or(0)));
    let toggled = row.children && table.chevron(ui, rect, expanded, true, pal, seed);
    if toggled {
        app.processes_state.toggle_expanded(row.pid);
    }

    // One lookup per distinct image per frame, not per row: see `row_icon`.
    let tex = table.row_icon(
        ui.ctx(),
        &app.shared.icons,
        &app.actions,
        row.icon_key(ui.visuals().dark_mode),
    );
    table.icon_cell(
        ui,
        rect.translate(egui::vec2(row.depth as f32 * 22.0, 0.0)),
        tex.as_ref(),
    );
    let name_rect = table.col_rect(0, rect);
    let name_x = name_rect.left() + 56.0 + row.depth as f32 * 22.0;
    // The name is painted clipped; when the column is too narrow the full name
    // becomes a fallback row tooltip (lowest precedence below). Both answers
    // are consumed only under the pointer, so the text layout behind them is
    // paid for only then: measuring every visible row's name laid out a whole
    // viewport of text on every repaint, scroll frames included.
    let name_room = name_rect.right() - name_x;
    let hovering_name = ui.input(|input| {
        input
            .pointer
            .hover_pos()
            .is_some_and(|pos| name_rect.contains(pos))
    });
    let name_truncated = hovering_name && name_clipped(ui, &row.name, name_room);
    ui.painter_at(name_rect).text(
        egui::Pos2::new(name_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &row.name,
        egui::FontId::proportional(tablekit::FONT_ROW),
        // A search's context row is there to place the match below it.
        if row.context { pal.text_dim } else { pal.text },
    );

    // Status column, sourced from the SNAPSHOT (audit §8). Native Task
    // Manager draws glyphs here — an orange pause for suspended, a green leaf
    // for efficiency mode — and puts the words in a tooltip; only
    // "not responding" stays spelled out.
    let (status_tip, status_stable) = status_cell(ui, pal, table, rect, row);
    if resp.hovered() {
        if let Some(stable) = status_stable {
            egui_winit::set_pointer_stable_rect(ui.ctx(), stable);
        } else {
            table.set_hovered_cell_stable_rect(ui.ctx(), rect);
        }
    }

    // Heat cells: intensities were normalized per column across the whole
    // display model during cache build (audit P0.2); here we only paint.
    // Cells follow the user's column order; `values`/`heat` never do. The text
    // is part of the same built model (`RowData::cells`), so a repaint borrows
    // it instead of formatting every visible cell again — and the buffer is the
    // caller's, so nothing is allocated per row.
    // Optional columns: plain text, clipped to the cell; the full value of a
    // clipped one (a long command line) is the cell's tooltip.
    let mut info_tip: Option<String> = None;
    for (slot, col) in app.processes_state.info_cols.iter().enumerate() {
        let text = col.text(row);
        if text.is_empty() {
            continue;
        }
        let column = FIXED_COLS + slot;
        let clipped = table.text_cell(ui, rect, column, &text, pal, row.context);
        if clipped
            && info_tip.is_none()
            && ui
                .ctx()
                .pointer_latest_pos()
                .is_some_and(|pointer| table.col_rect(column, rect).contains(pointer))
        {
            info_tip = Some(text.into_owned());
        }
    }
    cells.clear();
    for &li in &app.processes_state.value_order {
        cells.push(HeatCell::new(row.heat[li], row.cells[li].as_ref()));
    }
    table.heat_cells(
        ui,
        pal,
        rect,
        app.processes_state.value_lead(),
        cells.as_slice(),
    );
    let unknown = [
        (CPU_VALUE, row.cpu_available),
        (NET_VALUE, row.net_available),
        (DISK_ACT_VALUE, row.disk_available),
        (GPU_VALUE, row.gpu_available),
    ];
    // Each candidate answers only for its own cell rect, so the CPU tip cannot
    // mask the Net/Disk/GPU ones.
    let unknown_tip = unknown.iter().find_map(|&(li, available)| {
        (!available)
            .then(|| unknown_cell_tip(ui, table, rect, app.processes_state.display_col(2 + li), li))
            .flatten()
    });
    // The Memory cell is never unknown, but on Linux it holds one of two
    // measurements; where the row's number is the RSS fallback the cell says
    // so, and a measured private working set keeps the plain header wording.
    let mem_tip = if row.mem_rss {
        cell_tip(
            ui,
            table,
            rect,
            app.processes_state.display_col(2 + MEM_VALUE),
            i18n::tr(K::TipMemoryRssFallback),
        )
    } else {
        None
    };
    // Lowest precedence: only when hovering the name column does the truncated
    // name or command line explain the process under the pointer.
    let name_tip = hovering_name
        .then(|| {
            let base = match (&row.command_line, name_truncated) {
                (Some(cmd), true) if cmd != &row.name => Some(format!("{}\n{cmd}", row.name)),
                (Some(cmd), _) => Some(cmd.clone()),
                (None, true) => Some(row.name.clone()),
                (None, false) => None,
            };
            // The windows say what an App row is showing right now.
            let titles: Vec<String> = row
                .windows
                .iter()
                .filter(|(_, window)| !window.title.trim().is_empty())
                .map(|(_, window)| format!("▸ {}", window_menu_label(window)))
                .collect();
            match (base, titles.is_empty()) {
                (base, true) => base,
                (Some(base), false) => Some(format!("{base}\n\n{}", titles.join("\n"))),
                (None, false) => Some(titles.join("\n")),
            }
        })
        .flatten();

    if resp.clicked() {
        if row.synthetic {
            // A pseudo-row owns no process; selecting it would arm the
            // toolbar for a target that cannot be acted on.
            app.selection.clear();
        } else if row.aggregate && expanded {
            // Once open, the aggregate is a pure virtual parent. Clicking its
            // body selects every concrete process it represents; expansion
            // and collapse remain exclusive to the chevron.
            let represented: HashSet<_> = row.termination_targets.iter().cloned().collect();
            let order = selectable_identities(all_rows)
                .into_iter()
                .filter(|identity| represented.contains(identity))
                .collect::<Vec<_>>();
            app.selection.select_all(&order);
        } else if selectable {
            let kind =
                crate::selection::ClickKind::from_modifiers(&ui.input(|input| input.modifiers));
            // Materialized here rather than once per frame: a Shift range is
            // the only thing that needs it, and this runs on a click.
            app.selection
                .click(kind, identity_of(row), &selectable_identities(all_rows));
        }
    }
    // A right-click inside an existing multi-selection keeps it, so the menu
    // can act on the whole set; outside it the selection follows the row.
    if resp.secondary_clicked() && selectable && !app.selection.contains_pid(row.pid) {
        app.selection.select_single(identity_of(row));
    }
    // Native gesture: double-click opens the row on the Details page. A group
    // row carries every member, so the whole group lands selected there; the
    // first click of the gesture merely selected, which is harmless.
    if resp.double_clicked() && !row.synthetic {
        app.pending_details_focus =
            Some(crate::app::PendingDetailsFocus(details_focus_targets(row)));
        app.tab = crate::app::Tab::Details;
    }
    // on_hover_text/context_menu consume the response (builder style). A
    // status glyph under the cursor explains itself first, then the "—" of the
    // column under the pointer. Over the name the command line wins, because a
    // row-level reason (an unmeasured CPU share, a pseudo-row's description)
    // must not push out what the process actually runs; it still applies
    // everywhere else in the row. The chain is borrowed: a repaint must not
    // clone the row's tooltip for a pointer that is somewhere else.
    let tip = status_tip
        .or(unknown_tip)
        .or(mem_tip)
        .or(info_tip.as_deref())
        .or(name_tip.as_deref())
        .or(row.tooltip.as_deref());
    let resp = match tip {
        Some(tip) => tablekit::hover_text_at_fixed_pointer(resp, tip),
        None => resp,
    };
    // Pseudo-rows carry no killable process — no action menu at all.
    if !row.synthetic {
        // The Menu key (or Shift+F10) opens the menu of the current
        // selection, anchored to its row — the keyboard counterpart of a
        // right click. Skipped while a popup is already open (re-arming
        // underneath it would only fight the open menu) and while any dialog
        // is up (a menu opening over a dialog would strand there once the
        // dialog contract consumes Escape).
        let keyboard_open = !app.modal_open()
            && !egui::Popup::is_any_open(ui.ctx())
            && !ui.ctx().any_popup_open()
            && (crate::search::content_has_focus(ui.ctx())
                || ui.ctx().memory(|m| m.focused().is_none()))
            && menu::keyboard_menu_requested(ui.ctx())
            && selectable
            && app.selection.primary().is_some_and(|primary| {
                primary.pid == row.pid && primary.start_epoch_s == row.start_epoch_s
            });
        menu::context_menu_kb(&resp, keyboard_open, |ui| context_menu(app, ui, row));
    }
}

/// Explain the "—" under the cursor instead of leaving the user to wonder:
/// these columns come from telemetry sources that can be absent, and each
/// says why in its own words. `display` is where that column currently sits
/// — the numeric block is draggable, so the logical index is not a cell rect.
fn unknown_cell_tip(
    ui: &egui::Ui,
    table: &tablekit::TmTable,
    rect: egui::Rect,
    display: usize,
    logical: usize,
) -> Option<&'static str> {
    cell_tip(
        ui,
        table,
        rect,
        display,
        value_columns::unavailable_tip(logical)?,
    )
}

fn cell_tip(
    ui: &egui::Ui,
    table: &tablekit::TmTable,
    rect: egui::Rect,
    column: usize,
    text: &'static str,
) -> Option<&'static str> {
    let cell = table.col_rect(column, rect);
    let pointer = ui.ctx().pointer_latest_pos()?;
    cell.contains(pointer).then_some(text)
}

/// Width the status glyph strip needs; also the auto-fit contribution when
/// a row has no "not responding" text.
const STATUS_GLYPH_W: f32 = 22.0;

/// Whether `name` is wider than the `room` left for it once the cell's own
/// padding is accounted for.
///
/// Separated from the row because it costs a text layout: the one consumer is
/// the row tooltip, so it is only ever asked for the row under the pointer.
fn name_clipped(ui: &egui::Ui, name: &str, room: f32) -> bool {
    tablekit::text_width(ui, name, tablekit::FONT_ROW) + 10.0 > room
}

/// Paint the Status cell: glyphs first, then any remaining text after them,
/// and report what the glyph under the cursor means.
///
/// The word behind each glyph stays discoverable through the ROW's tooltip
/// rather than a widget of its own: an extra hover target stacked on the row
/// would steal the row's own hover state and make the highlight flicker off
/// whenever the cursor crossed an icon.
fn status_cell(
    ui: &egui::Ui,
    pal: &theme::Palette,
    table: &tablekit::TmTable,
    rect: egui::Rect,
    row: &RowData,
) -> (Option<&'static str>, Option<egui::Rect>) {
    let cell = table.col_rect(1, rect);
    let pointer = ui.ctx().pointer_latest_pos();
    let mut x = cell.left() + 10.0;
    let mut hovered = None;
    let mut glyph_rects = [egui::Rect::NOTHING; 2];
    let mut glyph_count = 0usize;
    let mut glyph = |icon: Icon, color: egui::Color32, tip: &'static str| {
        let r = egui::Rect::from_center_size(
            egui::Pos2::new(x + 8.0, rect.center().y),
            egui::vec2(16.0, 16.0),
        );
        if cell.contains(r.right_center()) {
            crate::icons::draw_at(ui, r, icon, color);
            let hit = r.expand(3.0);
            if glyph_count < glyph_rects.len() {
                glyph_rects[glyph_count] = hit;
                glyph_count += 1;
            }
            if pointer.is_some_and(|p| hit.contains(p)) {
                hovered = Some(tip);
            }
        }
        x += STATUS_GLYPH_W;
    };
    if row.status == ProcStatus::Suspended {
        glyph(Icon::Pause, pal.warn_orange, i18n::tr(K::StSuspended));
    }
    if row.power_throttled {
        glyph(Icon::Leaf, pal.ok_green, i18n::tr(K::StEfficiencyMode));
    }
    if row.status == ProcStatus::NotResponding {
        let text_rect = egui::Rect::from_min_max(egui::Pos2::new(x, cell.top()), cell.max);
        ui.painter_at(text_rect).text(
            egui::Pos2::new(x, rect.center().y),
            egui::Align2::LEFT_CENTER,
            i18n::tr(K::StNotResponding),
            egui::FontId::proportional(tablekit::FONT_ROW),
            pal.text,
        );
    }
    let stable = pointer.filter(|p| cell.contains(*p)).map(|p| {
        tablekit::rect_excluding_subrects_containing(cell, &glyph_rects[..glyph_count], p)
    });
    (hovered, stable)
}

fn context_menu(app: &mut TaskManApp, ui: &mut egui::Ui, row: &RowData) {
    let ctx = ui.ctx().clone();
    ui.set_min_width(220.0);
    // Native order: "Switch to" leads an App's menu. One window is one
    // command; several get a submenu named by their titles, which is how a
    // user tells two Explorer or editor windows apart.
    if app.actions.capabilities().switch_to_window && !row.windows.is_empty() {
        let mut chosen = None;
        if let [(pid, window)] = row.windows.as_slice() {
            if menu::item(ui, i18n::tr(K::SwitchTo)).clicked() {
                chosen = Some((*pid, window.handle));
            }
        } else {
            menu::submenu(ui, i18n::tr(K::SwitchTo), |ui| {
                for (pid, window) in &row.windows {
                    if menu::item(ui, &window_menu_label(window)).clicked() {
                        chosen = Some((*pid, window.handle));
                    }
                }
            });
        }
        if let Some((pid, handle)) = chosen {
            let actions = app.actions.clone();
            app.run_action(&ctx, String::new, move || {
                actions.switch_to_window(pid, handle)
            });
            ui.close();
        }
        menu::separator(ui);
    }
    if row.children {
        let expanded = app.processes_state.expanded.contains(&row.pid);
        let label = if expanded {
            i18n::tr(K::Collapse)
        } else {
            i18n::tr(K::Expand)
        };
        if menu::item(ui, label).clicked() {
            app.processes_state.toggle_expanded(row.pid);
            ui.close();
        }
        menu::separator(ui);
    }
    // With several rows selected the menu was opened on one of them, so the
    // repeatable commands apply to the whole selection — the point of having
    // selected them. The label says how many, so it is never a surprise.
    let batch = app.selection.len() > 1 && app.selection.contains_pid(row.pid);
    let selected_count = app.selection.len();
    let can_end_tree = app.actions.capabilities().end_process_tree;
    let batch_label = move |base: &str| {
        if batch {
            format!("{base} ({selected_count})")
        } else {
            base.to_string()
        }
    };
    if menu::item(ui, &batch_label(i18n::tr(K::EndTask))).clicked() {
        if batch {
            app.end_selected(&ctx);
        } else {
            end_process_checked(app, &ctx, row, false, false);
        }
        ui.close();
    }
    if can_end_tree && menu::item(ui, &batch_label(i18n::tr(K::EndTree))).clicked() {
        if batch {
            let targets = app.live_selection_targets();
            app.pending_process_end = Some(crate::app::PendingProcessEnd {
                targets,
                tree: true,
                force: false,
            });
        } else {
            end_process_checked(app, &ctx, row, true, false);
        }
        ui.close();
    }
    // Offered only where a graceful phase exists to skip (Linux): on a backend
    // whose termination is already forceful, a second entry would do exactly
    // what "End task" does.
    if app.actions.capabilities().force_kill
        && menu::item(ui, &batch_label(i18n::tr(K::ForceKill))).clicked()
    {
        if batch {
            app.pending_process_end = Some(crate::app::PendingProcessEnd {
                targets: app.live_selection_targets(),
                tree: false,
                force: true,
            });
        } else {
            end_process_checked(app, &ctx, row, false, true);
        }
        ui.close();
    }
    // Restarting the shell is a singleton operation on the clicked row, never
    // a batch command, so it is offered whenever that row is a live
    // explorer.exe — same entry the top bar shows for this selection.
    #[cfg(target_os = "windows")]
    if let Some(target) =
        crate::app_ui::explorer_restart_identity(app, identity_of(row), row.synthetic)
        && menu::item(ui, i18n::tr(K::RestartService)).clicked()
    {
        crate::app_ui::restart_explorer(app, &ctx, target);
        ui.close();
    }
    menu::separator(ui);
    if app.actions.capabilities().efficiency_mode
        && menu::check(
            ui,
            &batch_label(i18n::tr(K::EfficiencyMode)),
            row.power_throttled,
        )
        .clicked()
    {
        if batch {
            let on = !row.power_throttled;
            let targets = app
                .live_selection_targets()
                .into_iter()
                .map(|(identity, _)| identity)
                .collect();
            app.set_efficiency_mode_batch(&ctx, targets, on);
        } else if row.aggregate {
            // A collapsed group ticks when ANY member is throttled, so the
            // click must move every member to the opposite of that tick.
            // Toggling only the head from its own state turned efficiency
            // mode ON for a browser whose tick the user was clearing.
            app.set_efficiency_mode_batch(
                &ctx,
                row.termination_targets.to_vec(),
                !row.power_throttled,
            );
        } else {
            toggle_efficiency_mode(app, &ctx, &identity_of(row));
        }
        ui.close();
    }
    let suspended = row.status == ProcStatus::Suspended;
    let suspend_label = if suspended {
        i18n::tr(K::ResumeProc)
    } else {
        i18n::tr(K::SuspendProc)
    };
    if menu::item(ui, &batch_label(suspend_label)).clicked() {
        let target_suspended = !suspended;
        if batch {
            let targets = app
                .live_selection_targets()
                .into_iter()
                .map(|(identity, _)| identity)
                .collect();
            app.set_suspended_batch(&ctx, targets, target_suspended);
        } else {
            // Same rule as efficiency mode: a group labelled "Resume" because
            // one member is suspended must resume that member, not just the
            // head.
            app.set_suspended_batch(&ctx, details_focus_targets(row), target_suspended);
        }
        ui.close();
    }
    scheduling_menu_items(app, ui, &ctx, row, batch, &batch_label);
    if menu::item(ui, i18n::tr(K::GoToDetails)).clicked() {
        app.pending_details_focus =
            Some(crate::app::PendingDetailsFocus(details_focus_targets(row)));
        app.tab = crate::app::Tab::Details;
        ui.close();
    }
    if app.actions.capabilities().services_list
        && menu::item(ui, i18n::tr(K::GoToServices)).clicked()
    {
        app.goto_services_for_pid(row.pid, &ctx);
        ui.close();
    }
    menu::separator(ui);
    if menu::item(ui, i18n::tr(K::CopyName)).clicked() {
        ui.ctx().copy_text(row.name.clone());
        app.shared.toast(i18n::tr(K::Copied));
        ui.close();
    }
    if menu::item(ui, i18n::tr(K::OpenFileLocation)).clicked() {
        match row.icon_path.as_deref() {
            Some(path) => {
                let actions = app.actions.clone();
                let path = path.to_string();
                app.run_action(&ctx, String::new, move || actions.open_file_location(&path));
            }
            None => app.shared.toast(i18n::tr(K::NoFileForProcess)),
        }
        ui.close();
    }
    #[cfg(target_os = "windows")]
    let is_system_kernel = !batch && !row.aggregate && row.pid == 4;
    #[cfg(not(target_os = "windows"))]
    let is_system_kernel = false;
    #[cfg(target_os = "windows")]
    if is_system_kernel
        && menu::item(ui, i18n::tr(K::CreateLiveKernelDump))
            .on_hover_text(i18n::tr(K::CreateLiveKernelDumpTip))
            .clicked()
    {
        let process = app
            .latest_snapshot()
            .as_ref()
            .and_then(|snapshot| snapshot.process(row.pid))
            .cloned();
        if let Some(process) = process {
            crate::tabs::details::create_live_kernel_dump(app, &ctx, process);
        } else {
            app.shared.toast(i18n::tr(K::ProcessExited));
        }
        ui.close();
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if !is_system_kernel {
        menu::submenu(ui, &batch_label(i18n::tr(K::CreateDumpFile)), |ui| {
            for (dump_type, key, tip_key) in [
                (DumpType::Minimal, K::DumpMinimal, K::DumpMinimalTip),
                (DumpType::Limited, K::DumpLimited, K::DumpLimitedTip),
                (DumpType::Normal, K::DumpNormal, K::DumpNormalTip),
                (DumpType::Full, K::DumpFull, K::DumpFullTip),
            ] {
                if menu::item(ui, i18n::tr(key))
                    .on_hover_text(i18n::tr(tip_key))
                    .clicked()
                {
                    if batch {
                        let targets: Vec<ProcessEntry> = app
                            .latest_snapshot()
                            .map(|snap| {
                                app.selection
                                    .all()
                                    .iter()
                                    .filter_map(|id| snap.process(id.pid).cloned())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if targets.is_empty() {
                            app.shared.toast(i18n::tr(K::ProcessExited));
                        } else {
                            crate::tabs::details::create_dumps(app, &ctx, targets, dump_type);
                        }
                    } else if row.aggregate {
                        let targets: Vec<ProcessEntry> = app
                            .latest_snapshot()
                            .map(|snap| {
                                row.termination_targets
                                    .iter()
                                    .filter_map(|id| snap.process(id.pid).cloned())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if targets.is_empty() {
                            app.shared.toast(i18n::tr(K::ProcessExited));
                        } else {
                            crate::tabs::details::create_dumps(app, &ctx, targets, dump_type);
                        }
                    } else {
                        let process = app
                            .latest_snapshot()
                            .as_ref()
                            .and_then(|snapshot| snapshot.process(row.pid))
                            .cloned();
                        if let Some(process) = process {
                            crate::tabs::details::create_dumps(app, &ctx, vec![process], dump_type);
                        } else {
                            app.shared.toast(i18n::tr(K::ProcessExited));
                        }
                    }
                    ui.close();
                }
            }
        });
    }
    if menu::item(ui, i18n::tr(K::OnlineSearch)).clicked() {
        let url = search::online_search_url(&row.name);
        let actions = app.actions.clone();
        app.run_shell_action(ui.ctx(), move || actions.open_url(&url));
        ui.close();
    }
    menu::separator(ui);
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let file_properties =
            menu::item_enabled(ui, i18n::tr(K::FileProperties), row.icon_path.is_some())
                .on_disabled_hover_text(i18n::tr(K::NoFileForProcess));
        if file_properties.clicked() {
            if let Some(path) = row.icon_path.as_deref() {
                let actions = app.actions.clone();
                let path = path.to_owned();
                app.run_shell_action(ui.ctx(), move || actions.open_properties(&path));
            }
            ui.close();
        }
    }
    if menu::item(ui, i18n::tr(K::ProcessProperties)).clicked() {
        crate::tabs::details::open_process_properties(
            app,
            crate::app::ProcessIdentity {
                pid: row.pid,
                start_epoch_s: row.start_epoch_s,
            },
        );
        ui.close();
    }
}

/// Priority and affinity for what the row stands for: the whole selection in
/// a batch, every member of a collapsed group, or the one process. A group
/// row ticks a priority only when all its members share it, and offers the
/// saved per-program rule only when all of them are the same program.
fn scheduling_menu_items(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    row: &RowData,
    batch: bool,
    batch_label: &dyn Fn(&str) -> String,
) {
    let scope = |app: &TaskManApp| -> Vec<crate::app::ProcessIdentity> {
        let targets = if batch {
            termination_targets_for_selection(app)
        } else {
            resolve_termination_targets(app, details_focus_targets(row))
        };
        targets.into_iter().map(|(identity, _)| identity).collect()
    };
    let members: Vec<tm_core::model::ProcessEntry> = {
        let identities = scope(app);
        app.latest_snapshot()
            .map(|snapshot| {
                identities
                    .iter()
                    .filter_map(|identity| snapshot.process(identity.pid).cloned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let current = members
        .first()
        .map(|first| first.priority)
        .filter(|priority| members.iter().all(|member| member.priority == *priority));
    let save_rule = if batch {
        None
    } else {
        let keys: HashSet<Option<String>> = members
            .iter()
            .map(crate::tabs::details::scheduling_rule_key)
            .collect();
        match keys.len() {
            // One program (or one process without a path: offered, but
            // disabled with the reason).
            1 => keys.into_iter().next(),
            // Different programs: a rule for one of them is not what the
            // row stands for.
            _ => None,
        }
    };
    crate::tabs::details::priority_submenu(
        app,
        ui,
        ctx,
        &batch_label(i18n::tr(K::Priority)),
        current,
        save_rule.clone(),
        &scope,
    );
    if app.actions.capabilities().set_affinity
        && menu::item(ui, &batch_label(i18n::tr(K::SetAffinity))).clicked()
    {
        let targets = scope(app);
        crate::tabs::details::open_affinity_dialog(
            app,
            ctx,
            identity_of(row),
            targets,
            save_rule.clone().flatten(),
        );
        ui.close();
    }
    // Core-type restriction exists only on a hybrid CPU; on a uniform one
    // there is nothing to choose between, so the entry stays hidden.
    if app.actions.capabilities().set_core_type
        && app
            .latest_snapshot()
            .is_some_and(|snapshot| snapshot.cpu.is_hybrid)
    {
        let targets = scope(app);
        let current = if targets.len() == 1 {
            // Read the process's CURRENT setting once per generation; the
            // answer lands in core_type_state on a later frame.
            app.query_core_type_once(&targets[0], ctx);
            app.core_type_of(&targets[0])
        } else {
            // Group or batch rows: tick only a preference every target is
            // already known to share; no per-target queries.
            crate::tabs::details::shared_core_type(app, &targets)
        };
        crate::tabs::details::core_type_submenu(
            app,
            ui,
            ctx,
            &batch_label(i18n::tr(K::ProcessorCores)),
            current,
            save_rule.clone(),
            &scope,
        );
    }
}

fn end_process_checked(
    app: &mut TaskManApp,
    ctx: &egui::Context,
    row: &RowData,
    tree: bool,
    force: bool,
) {
    if tree {
        // "End process tree" remains an OS/PPID-tree operation rooted at the
        // concrete row. The presentation group's hidden membership is only the
        // semantic of Processes-page "End task".
        app.end_process_identity(ctx, identity_of(row), true, false, row.name.clone());
        return;
    }
    let targets = resolve_termination_targets(app, row.termination_targets.to_vec());
    if targets.is_empty() {
        app.shared.toast(i18n::tr(K::ProcessExited));
        return;
    }
    // One collapsed row is still one visible task, so keep the existing
    // one-click context-menu behavior while batching its hidden members into
    // one executor job and one post-action refresh.
    app.end_process_batch(ctx, targets, false, force);
}

/// Task Manager's Processes page is not a literal PPID tree. In particular,
/// Explorer is a launcher boundary: programs started from the shell become
/// independent app groups even though their real parent PID is explorer.exe.
/// We derive a presentation-only category/root model and leave Snapshot/PPID
/// data untouched so Details and process actions continue to see OS truth.
struct DisplayGroups {
    category: HashMap<u32, ProcCategory>,
    app_roots: HashSet<u32>,
    app_group_parent: HashMap<u32, u32>,
}

struct NativeAppGroups {
    roots: HashSet<u32>,
    root_by_pid: HashMap<u32, u32>,
    parent_by_pid: HashMap<u32, u32>,
}

/// Represent one positive platform app family as one display group even when
/// its members are not connected through PPIDs. Linux supplies this identity
/// from a validated systemd app scope/service or a conservative desktop-launch
/// hint. Distinct groups sharing `app.slice` retain distinct roots.
fn native_app_groups(
    all: &[&ProcessEntry],
    category: &HashMap<u32, ProcCategory>,
) -> NativeAppGroups {
    let mut grouped: HashMap<&str, Vec<&ProcessEntry>> = HashMap::new();
    for process in all.iter().copied() {
        if category.get(&process.pid) != Some(&ProcCategory::App) {
            continue;
        }
        if let Some(group) = process
            .app_group
            .as_deref()
            .filter(|group| !group.is_empty())
        {
            grouped.entry(group).or_default().push(process);
        }
    }

    let mut groups = NativeAppGroups {
        roots: HashSet::new(),
        root_by_pid: HashMap::new(),
        parent_by_pid: HashMap::new(),
    };
    for mut members in grouped.into_values() {
        members.sort_by_key(|process| {
            (
                if process.has_window { 0 } else { 1 },
                if process.app_root { 0 } else { 1 },
                process.creation_identity().unwrap_or(i64::MAX),
                process.pid,
            )
        });
        let Some(root) = members.first().copied() else {
            continue;
        };
        groups.roots.insert(root.pid);
        for member in members {
            groups.root_by_pid.insert(member.pid, root.pid);
            if member.pid != root.pid {
                groups.parent_by_pid.insert(member.pid, root.pid);
            }
        }
    }
    groups
}

/// Share of total machine capacity at which a different-image helper stops
/// folding into a Background "Name (N)" family row. High enough to never list
/// idle helpers, low enough that any single-core-heavy workload (builds,
/// compilers, CLI tools) surfaces on every realistic core count.
const BUSY_HELPER_CPU_PCT: f32 = 1.0;

/// Stable identity for scroll anchoring: process rows key on pid + creation
/// time + aggregate flag, group headers on their section index. Unlike the
/// row index this does not move when rows are inserted above the viewport.
///
/// The aggregate flag matters: an expanded family renders its virtual
/// aggregate head AND the concrete representative directly below it, and both
/// carry the same pid/start. Without the flag their anchor keys collide and
/// the table can pin the wrong one, shifting the content by a row.
fn process_row_key(row: &RowData) -> u64 {
    tablekit::stable_key((row.pid, row.start_epoch_s, row.aggregate))
}

fn display_row_key(row: &DisplayRow) -> u64 {
    match row {
        DisplayRow::GroupHeader(gi, _) => tablekit::stable_key(("process-group", *gi)),
        DisplayRow::Process(row) => process_row_key(row),
    }
}

fn build_display_rows(
    snap: &Snapshot,
    raw_search: &str,
    sort_col: usize,
    ascending: bool,
    expanded: &HashSet<u32>,
    group_collapsed: &[bool],
) -> Vec<DisplayRow> {
    let q = search::Query::new(raw_search);
    // The sampler hands us sysinfo's hash-map order, which is not stable
    // between ticks. Sort once by creation time so every later HashMap walk,
    // stable-sort tie and family-head choice is deterministic — otherwise
    // rows with equal values swapped places on every sample and the list
    // visibly churned under the cursor.
    let mut all: Vec<&ProcessEntry> = snap.processes.iter().collect();
    all.sort_by_key(|p| (p.start_epoch_s, p.pid));
    if q.is_empty() {
        return build_grouped_rows(&all, sort_col, ascending, expanded, group_collapsed);
    }

    // Search keeps the page's structure: every match appears in its section
    // and under the application or group it belongs to, the way the unsearched
    // page shows it, so "Microsoft Edge WebView2" says whether it is WhatsApp's
    // or Search's. Matches show their OWN values; the dimmed context rows above
    // them keep the totals they always show. Every group is open and every
    // section shown, because a collapsed one would hide the very match.
    let matched: HashSet<u32> = all
        .iter()
        .filter(|p| q.matches_process(p))
        .map(|p| p.pid)
        .collect();
    if matched.is_empty() {
        return Vec::new();
    }
    let open_all: HashSet<u32> = all.iter().map(|p| p.pid).collect();
    let rows = build_grouped_rows(&all, sort_col, ascending, &open_all, &[false; 4]);
    let mut out = search_context_rows(rows, &matched);
    normalize_heat(&mut out);
    out
}

/// Keep the rows that match plus the ancestors that place them, in order.
///
/// `rows` is the fully expanded model: a pre-order walk where `depth` is the
/// nesting under the section's top-level rows. A virtual group row is never
/// itself a match: the concrete process below it is. Section headers survive
/// only above a kept row and count the section's kept top-level rows.
fn search_context_rows(rows: Vec<DisplayRow>, matched: &HashSet<u32>) -> Vec<DisplayRow> {
    let mut out: Vec<DisplayRow> = Vec::new();
    // Ancestors of the current row: (depth, row, already emitted).
    let mut ancestors: Vec<(usize, RowData, bool)> = Vec::new();
    let mut header: Option<(u8, bool)> = None;
    let mut header_index: Option<usize> = None;
    let finish_header = |out: &mut Vec<DisplayRow>, index: Option<usize>| {
        if let Some(index) = index {
            let shown = out[index + 1..]
                .iter()
                .take_while(|row| !matches!(row, DisplayRow::GroupHeader(..)))
                .filter(|row| matches!(row, DisplayRow::Process(d) if d.depth == 0))
                .count();
            if let DisplayRow::GroupHeader(_, total) = &mut out[index] {
                *total = shown;
            }
        }
    };
    for row in rows {
        let mut data = match row {
            DisplayRow::GroupHeader(gi, _) => {
                finish_header(&mut out, header_index.take());
                ancestors.clear();
                header = Some((gi, false));
                continue;
            }
            DisplayRow::Process(data) => data,
        };
        while ancestors
            .last()
            .is_some_and(|(depth, _, _)| *depth >= data.depth)
        {
            ancestors.pop();
        }
        // Expansion does not apply inside a search: everything is open.
        data.children = false;
        let is_match = !data.aggregate && matched.contains(&data.pid);
        if !is_match {
            data.context = true;
            ancestors.push((data.depth, data, false));
            continue;
        }
        if let Some((gi, emitted)) = header.as_mut()
            && !*emitted
        {
            *emitted = true;
            header_index = Some(out.len());
            out.push(DisplayRow::GroupHeader(*gi, 0));
        }
        for (_, ancestor, emitted) in ancestors.iter_mut() {
            if !*emitted {
                *emitted = true;
                out.push(DisplayRow::Process(ancestor.clone()));
            }
        }
        let depth = data.depth;
        out.push(DisplayRow::Process(data.clone()));
        ancestors.push((depth, data, true));
    }
    finish_header(&mut out, header_index);
    out
}

/// The unsearched page: sections, app trees and flat groups as `expanded` and
/// `group_collapsed` leave them.
fn build_grouped_rows(
    all: &[&ProcessEntry],
    sort_col: usize,
    ascending: bool,
    expanded: &HashSet<u32>,
    group_collapsed: &[bool],
) -> Vec<DisplayRow> {
    let grouping = derive_display_groups(all);
    let children_all = display_children_map(
        all,
        &grouping.category,
        &grouping.app_roots,
        &grouping.app_group_parent,
    );
    let subtree = subtree_rollups(all, &children_all);
    let mut out = Vec::new();

    let all_by_pid: HashMap<u32, &ProcessEntry> = all.iter().copied().map(|p| (p.pid, p)).collect();
    for gi in 0..4u8 {
        let cat = match gi {
            0 => ProcCategory::App,
            1 => ProcCategory::Background,
            2 => ProcCategory::System,
            _ => ProcCategory::Unknown,
        };
        let members: Vec<&ProcessEntry> = all
            .iter()
            .copied()
            .filter(|p| grouping.category.get(&p.pid).copied().unwrap_or(p.category) == cat)
            .collect();
        if cat == ProcCategory::Unknown && members.is_empty() {
            continue;
        }
        // `display_children_map` already cuts cross-category edges, so every
        // member's children in `children_all` belong to `cat`; reusing it avoids
        // rebuilding the topology four extra times per tick.
        let roots = tree_roots(&members, &children_all);
        let layout =
            (cat != ProcCategory::App).then(|| flat_layout(&members, &children_all, &all_by_pid));
        // Native Task Manager counts the rows a section shows, in every
        // section: Brave (28) contributes one to Apps, and WhatsApp (8) one to
        // Background processes (side-by-side capture, 2026-12-03: 72 rows,
        // well over a hundred processes).
        let total = match &layout {
            Some(layout) => layout.top_level_rows(members.len()),
            None => roots.len(),
        };
        // TM parity: the three group sections exist only in the Name/Status
        // sorted views. Any resource sort (CPU/memory/disk/network) flattens
        // the list into ONE globally sorted sequence, so the top consumer is
        // always the first row no matter which category it belongs to. App
        // families and same-image groups stay collapsible inside that flat
        // list.
        if !is_value_sort(sort_col) {
            out.push(DisplayRow::GroupHeader(gi, total));
            if group_collapsed.get(gi as usize).copied().unwrap_or(false) {
                continue;
            }
        }
        if cat == ProcCategory::App {
            emit_tree(
                &mut out,
                &roots,
                &children_all,
                &subtree,
                sort_col,
                ascending,
                expanded,
            );
        } else {
            // Task Manager parity: Background/Windows groups are flat lists
            // in which connected same-image families collapse into one
            // expandable "Name (N)" row ("Dropbox (7)"). Mixed-image trees
            // stay fully flat so a busy build tool under a console shell is
            // never hidden inside an unexpanded parent.
            if let Some(layout) = &layout {
                emit_flat_with_family_groups(
                    &mut out, &members, layout, sort_col, ascending, expanded,
                );
            }
        }
    }
    if is_value_sort(sort_col) {
        sort_blocks_globally(&mut out, sort_col, ascending);
    }
    normalize_heat(&mut out);
    out
}

/// Resource-sorted view: reorder the per-section emission into ONE global
/// order. The emitters above produce self-contained blocks (a depth-0 head
/// row plus its expanded, nested children); sorting whole blocks keeps
/// expanded families attached to their head while the heads compete
/// globally by the chosen resource column — exactly native Task Manager's
/// behavior. Group headers are dropped here (they only exist for Name
/// sorts).
fn sort_blocks_globally(rows: &mut Vec<DisplayRow>, sort_col: usize, ascending: bool) {
    debug_assert!(
        (FIXED_COLS..FIXED_COLS + VALUE_COLS).contains(&sort_col),
        "resource column expected"
    );
    let mut blocks: Vec<Vec<DisplayRow>> = Vec::new();
    for r in rows.drain(..) {
        let DisplayRow::Process(d) = r else { continue };
        if d.depth == 0 {
            blocks.push(vec![DisplayRow::Process(d)]);
        } else {
            // Expanded children were emitted directly after their head;
            // they keep riding along with it.
            if let Some(last) = blocks.last_mut() {
                last.push(DisplayRow::Process(d));
            }
        }
    }
    let vi = (sort_col - FIXED_COLS).min(VALUE_COLS - 1);
    // `None` is a row that measured nothing: it ranks below a measured zero
    // instead of tying with it, the same rule `sort_entries` applies.
    let sort_key = |d: &RowData| value_known(d, vi).then_some(d.values[vi]);
    blocks.sort_by(|a, b| {
        let (Some(DisplayRow::Process(x)), Some(DisplayRow::Process(y))) = (a.first(), b.first())
        else {
            return std::cmp::Ordering::Equal;
        };
        let o = sort_key(x)
            .partial_cmp(&sort_key(y))
            .unwrap_or(std::cmp::Ordering::Equal);
        let o = if ascending { o } else { o.reverse() };
        // Equal values must not inherit an arbitrary emission order: without
        // this the blocks reshuffled whenever the snapshot order changed.
        o.then_with(|| x.pid.cmp(&y.pid))
    });
    rows.extend(blocks.into_iter().flatten());
}

/// All processes of the connected same-image family rooted at `p`, or None
/// when any descendant runs a different executable image.
/// Different-image family membership needs semantic evidence in addition to a
/// publisher match. This keeps an idle program from disappearing merely because
/// its vendor also made the parent application.
fn looks_like_helper_process(name: &str) -> bool {
    const MARKERS: &[&str] = &[
        "helper", "renderer", "crash", "webview", "webcore", "utility", "worker", "broker",
        "updater", "update", "service", "agent", "overlay", "daemon",
    ];
    let lower = name.to_ascii_lowercase();
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// Whether `kid` belongs to `root`'s application rather than merely being
/// something it launched.
///
/// The same image joins unconditionally. A different image only joins when it
/// looks like an implementation helper, shares a non-empty publisher, is
/// windowless and idle, and neither side is a system/launch boundary.
fn joins_family(root: &ProcessEntry, kid: &ProcessEntry) -> bool {
    if kid.name.eq_ignore_ascii_case(&root.name) {
        return true;
    }
    // The OS's own membership answer: a packaged process hands its package
    // identity to the children it starts, so SearchHost's WebView2 renderers
    // and WhatsApp's are part of that application whatever their image or
    // publisher. Native Task Manager groups them the same way.
    if same_package(root, kid) {
        return true;
    }
    let same_publisher = match (root.company.as_deref(), kid.company.as_deref()) {
        (Some(a), Some(b)) => !a.is_empty() && a.eq_ignore_ascii_case(b),
        _ => false,
    };
    same_publisher
        && looks_like_helper_process(&kid.name)
        && !kid.has_window
        // An unmeasured child counts as idle, so it can only join and
        // spends its first window folded into the family.
        && kid.cpu_pct.is_none_or(|pct| pct < BUSY_HELPER_CPU_PCT)
        && !is_system_boundary(&root.name)
        && !is_system_boundary(&kid.name)
        && !is_launch_boundary(&root.name)
}

/// Both processes run under the same (known) package identity.
fn same_package(a: &ProcessEntry, b: &ProcessEntry) -> bool {
    a.package_full_name
        .as_deref()
        .is_some_and(|package| b.package_full_name.as_deref() == Some(package))
}

/// The connected family `p` heads: itself plus every descendant that
/// [`joins_family`] accepts.
///
/// A descendant that does not join is left where it is AND is not descended
/// into, so its own subtree stays with it. Previously one foreign descendant
/// rejected the whole family, which is why a browser with a single
/// `crashpad_handler` beside twenty renderers rendered as twenty-one flat
/// rows instead of one group.
fn application_family<'a>(
    p: &'a ProcessEntry,
    children: &HashMap<u32, Vec<&'a ProcessEntry>>,
) -> Vec<&'a ProcessEntry> {
    let mut out = vec![p];
    let mut seen: HashSet<u32> = HashSet::new();
    seen.insert(p.pid);
    let mut stack = vec![p];
    while let Some(cur) = stack.pop() {
        for kid in children.get(&cur.pid).into_iter().flatten() {
            if !seen.insert(kid.pid) || !joins_family(p, kid) {
                continue;
            }
            out.push(*kid);
            stack.push(kid);
        }
    }
    out
}

/// The built-in value-column order, as ids. A layout matching this is not
/// written to the settings file at all.
fn default_value_order_ids() -> Vec<String> {
    value_columns::default_ids()
}

/// One row's numeric cells: the numbers the table paints, plus which of them
/// the row actually measured.
///
/// One type for both jobs on purpose: the cell text, the heat band, the
/// availability flags and the sort key all have to agree, and they drifted
/// apart while the numbers and the availability were computed in two places.
#[derive(Clone, Copy, Default)]
struct CellValues {
    /// What the cells paint. A cell `known` denies is 0.0 here, and the
    /// availability flag keeps it hidden and un-heated.
    display: [f64; VALUE_COLS],
    known: [bool; VALUE_COLS],
}

impl CellValues {
    /// Sort key for one LOGICAL column: `None` where the row measured
    /// nothing, which orders strictly below a measured zero instead of tying
    /// with it — the rule the Users tab rollups use for the same columns.
    fn key(&self, li: usize) -> Option<f64> {
        self.known[li].then_some(self.display[li])
    }
}

/// Which columns the given processes measured. CPU, network, disk active time
/// and GPU can be genuinely absent; Memory and the disk byte rates come
/// straight off every process.
fn known_columns(members: &[&ProcessEntry]) -> [bool; VALUE_COLS] {
    [
        members.iter().any(|member| member.cpu_pct.is_some()),
        true,
        true,
        members
            .iter()
            .any(|member| member.net_recv_bps.is_some() || member.net_sent_bps.is_some()),
        members
            .iter()
            .any(|member| member.disk_active_pct.is_some()),
        members.iter().any(|member| member.gpu_util_pct.is_some()),
    ]
}

/// The process's own values (no subtree aggregation).
fn own_cells(p: &ProcessEntry) -> CellValues {
    CellValues {
        display: [
            f64::from(p.cpu_pct.unwrap_or(0.0)),
            p.mem_bytes as f64,
            p.disk_read_bps + p.disk_write_bps,
            p.net_recv_bps.unwrap_or(0.0) + p.net_sent_bps.unwrap_or(0.0),
            // Shares of one measured total, so summing them over a display
            // subtree is exactly as meaningful as summing the rates above.
            f64::from(p.disk_active_pct.unwrap_or(0.0)),
            f64::from(p.gpu_util_pct.unwrap_or(0.0)),
        ],
        known: known_columns(&[p]),
    }
}

/// Sum of the members' OWN values — except Disk active time and GPU, which
/// are the busiest disk / engine across the members like the machine totals,
/// not the sum of each member's busiest one (see [`DiskGroupLoad`] and
/// [`GpuGroupLoad`]).
///
/// Not the subtree aggregate: a family may now leave foreign descendants
/// outside itself, and those are rendered as their own rows. Counting them in
/// the group row too would show the same load twice. A member that measured
/// nothing contributes nothing, so a group value is a lower bound; the
/// availability flag says whether anything was measured at all.
fn family_cells(members: &[&ProcessEntry]) -> CellValues {
    let mut display = [0.0f64; VALUE_COLS];
    let mut disk = DiskGroupLoad::default();
    let mut gpu = GpuGroupLoad::default();
    for member in members {
        for (slot, value) in display.iter_mut().zip(own_cells(member).display) {
            *slot += value;
        }
        disk.add(member);
        gpu.add(member);
    }
    display[DISK_ACT_VALUE] = f64::from(disk.active_pct().unwrap_or(0.0));
    display[GPU_VALUE] = f64::from(gpu.util_pct().unwrap_or(0.0));
    CellValues {
        display,
        known: known_columns(members),
    }
}

/// Repeat runs of one program started by one parent — eight `node.exe` under
/// a task runner, a dozen helpers under one host, or Windows service hosts
/// under `services.exe`.
///
/// The family rule above cannot see these: they are siblings, so the only
/// process connecting them is a parent of a different image. Repeated
/// `svchost.exe` instances are the deliberate system-process exception: the
/// collapsed Windows section stays compact while one chevron still exposes
/// every concrete host for inspection/actions.
/// Siblings of one image under one parent fold into one row — but only within
/// one package identity: the COM surrogates hosting Notepad++'s and Dropbox's
/// context-menu handlers are different applications that merely share
/// `dllhost.exe`, and folding them into "COM Surrogate [4]" hid both.
fn sibling_run_key(
    p: &ProcessEntry,
    by_pid: &HashMap<u32, &ProcessEntry>,
) -> Option<(u32, String, Option<String>)> {
    let groupable_service_host = p.name.eq_ignore_ascii_case("svchost.exe");
    if (is_system_boundary(&p.name) && !groupable_service_host) || p.has_window {
        return None;
    }
    p.ppid
        .filter(|ppid| {
            *ppid != p.pid
                && by_pid
                    .get(ppid)
                    .is_none_or(|parent| tm_core::model::is_plausible_parent(parent, p))
        })
        .map(|ppid| (ppid, p.name.to_lowercase(), p.package_full_name.clone()))
}

/// Flat Background/Windows rendering with application grouping: every process
/// gets its own row (own values, no nesting), except processes that belong to
/// one application — they render as one expandable "Name (N)" row carrying the
/// group's aggregate.
///
/// Two things group: a connected family under one root ([`application_family`])
/// and a repeat run of one image under one parent ([`sibling_run_key`]).
/// Which processes of a flat section head a group, and which are folded into
/// one. Shared by the emitter and the section header's row count.
struct FlatLayout<'a> {
    family_heads: HashMap<u32, Vec<&'a ProcessEntry>>,
    swallowed: HashSet<u32>,
}

impl FlatLayout<'_> {
    /// Top-level rows the section shows: what native Task Manager counts.
    fn top_level_rows(&self, members: usize) -> usize {
        members.saturating_sub(self.swallowed.len())
    }
}

fn flat_layout<'a>(
    members: &[&'a ProcessEntry],
    children: &HashMap<u32, Vec<&'a ProcessEntry>>,
    all_by_pid: &HashMap<u32, &ProcessEntry>,
) -> FlatLayout<'a> {
    let mut family_heads: HashMap<u32, Vec<&ProcessEntry>> = HashMap::new();
    let mut swallowed: HashSet<u32> = HashSet::new();
    for p in members {
        if swallowed.contains(&p.pid) {
            continue;
        }
        let fam = application_family(p, children);
        if fam.len() > 1 {
            for member in fam.iter().skip(1) {
                swallowed.insert(member.pid);
            }
            family_heads.insert(p.pid, fam);
        }
    }

    let mut runs: HashMap<(u32, String, Option<String>), Vec<&ProcessEntry>> = HashMap::new();
    for p in members {
        if swallowed.contains(&p.pid) || family_heads.contains_key(&p.pid) {
            continue;
        }
        if let Some(key) = sibling_run_key(p, all_by_pid) {
            runs.entry(key).or_default().push(p);
        }
    }
    for (_, mut run) in runs {
        if run.len() < 2 {
            continue;
        }
        run.sort_by_key(|p| p.pid);
        let head = run[0].pid;
        for member in run.iter().skip(1) {
            swallowed.insert(member.pid);
        }
        family_heads.insert(head, run);
    }
    FlatLayout {
        family_heads,
        swallowed,
    }
}

fn emit_flat_with_family_groups<'a>(
    out: &mut Vec<DisplayRow>,
    members: &[&'a ProcessEntry],
    layout: &FlatLayout<'a>,
    sort_col: usize,
    ascending: bool,
    expanded: &HashSet<u32>,
) {
    let FlatLayout {
        family_heads,
        swallowed,
    } = layout;
    let mut repr: HashMap<u32, CellValues> = HashMap::with_capacity(members.len());
    for p in members {
        if let Some(fam) = family_heads.get(&p.pid) {
            repr.insert(p.pid, family_cells(fam));
        } else if !swallowed.contains(&p.pid) {
            repr.insert(p.pid, own_cells(p));
        }
    }
    let mut display: Vec<&ProcessEntry> = members
        .iter()
        .copied()
        .filter(|p| !swallowed.contains(&p.pid))
        .collect();
    sort_entries(&mut display, sort_col, ascending, &repr);

    for p in display {
        if let Some(fam) = family_heads.get(&p.pid) {
            // Never `CellValues::default()` here: its `known` is all false,
            // but `value_known` answers true for Memory and Disk I/O, so a
            // default row would paint a measured-looking 0 B / 0 B/s.
            let cells = repr.get(&p.pid).copied().unwrap_or_else(|| own_cells(p));
            out.push(DisplayRow::Process(RowData {
                pid: p.pid,
                start_epoch_s: p.creation_identity(),
                depth: 0,
                name: format!("{} [{}]", family_label(p, fam), fam.len()),
                icon_path: crate::icon_cache::row_icon_key(p.exe_path.as_deref()),
                logo: p.package_logo.clone(),
                category: p.category,
                publisher: p.company.clone(),
                image: p.name.clone(),
                children: true,
                aggregate: true,
                termination_targets: TerminationTargets::from_vec(
                    fam.iter()
                        .filter(|member| !member.synthetic)
                        .map(|member| process_identity(member))
                        .collect(),
                ),
                values: cells.display,
                heat: [0.0; VALUE_COLS],
                cells: std::array::from_fn(|_| Cow::Borrowed("")),
                cpu_available: cells.known[CPU_VALUE],
                net_available: cells.known[NET_VALUE],
                disk_available: cells.known[DISK_ACT_VALUE],
                gpu_available: cells.known[GPU_VALUE],
                // Only a group whose every member fell back shows a sum that
                // is entirely RSS.
                mem_rss: fam.iter().all(|member| value_columns::mem_is_rss(member)),
                status: if fam
                    .iter()
                    .any(|member| member.status == ProcStatus::NotResponding)
                {
                    ProcStatus::NotResponding
                } else if fam
                    .iter()
                    .any(|member| member.status == ProcStatus::Suspended)
                {
                    ProcStatus::Suspended
                } else {
                    p.status
                },
                power_throttled: fam
                    .iter()
                    .any(|member| member.power_throttled == Some(true)),
                synthetic: false,
                context: false,
                windows: row_windows(fam),
                command_line: None,
                tooltip: family_tooltip(fam),
            }));
            if expanded.contains(&p.pid) {
                // The virtual row owns the aggregate; every real member,
                // including the representative/root, is rendered below it
                // with its own metrics. Keep the representative first, then
                // sort the remaining members by the active column.
                out.push(make_own_row(p, 1));
                let mut rest = fam
                    .iter()
                    .copied()
                    .filter(|member| member.pid != p.pid)
                    .collect::<Vec<_>>();
                let own = rest
                    .iter()
                    .map(|member| (member.pid, own_cells(member)))
                    .collect::<HashMap<_, _>>();
                sort_entries(&mut rest, sort_col, ascending, &own);
                for member in rest {
                    out.push(make_own_row(member, 1));
                }
            }
        } else {
            out.push(make_own_row(p, 0));
        }
    }
}

fn derive_display_groups(all: &[&ProcessEntry]) -> DisplayGroups {
    let by_pid: HashMap<u32, &ProcessEntry> = all.iter().map(|p| (p.pid, *p)).collect();

    // Non-Windows/mock backends may not provide window ownership. Preserve
    // their collector classification rather than demoting every App simply
    // because the Windows-specific signal is absent.
    if !all.iter().any(|p| p.has_window) {
        let category: HashMap<u32, ProcCategory> =
            all.iter().map(|p| (p.pid, p.category)).collect();
        let native_groups = native_app_groups(all, &category);
        let mut app_roots = native_groups.roots;
        app_roots.extend(
            all.iter()
                .copied()
                .filter(|p| p.category == ProcCategory::App && p.app_root)
                .map(|p| p.pid),
        );
        if app_roots.is_empty() {
            for p in all
                .iter()
                .copied()
                .filter(|p| p.category == ProcCategory::App)
            {
                let parent_is_app = p
                    .ppid
                    .filter(|ppid| *ppid != p.pid)
                    .and_then(|ppid| by_pid.get(&ppid).copied())
                    .is_some_and(|parent| {
                        parent.category == ProcCategory::App && is_plausible_parent(parent, p)
                    });
                if !parent_is_app {
                    app_roots.insert(p.pid);
                }
            }
        }
        return DisplayGroups {
            category,
            app_roots,
            app_group_parent: native_groups.parent_by_pid,
        };
    }

    // The collector's System category remains authoritative. Unix core-image
    // names are still tree boundaries below, but a name must never re-promote
    // an App/Background fact produced by the platform classifier.
    let mut category: HashMap<u32, ProcCategory> = all
        .iter()
        .map(|p| {
            if p.desktop_role.is_some() {
                // Linux's collector already applied window ownership,
                // cgroup role, graphical gate and generation checks. In
                // particular, a Background `systemd`/`dbus` user process or
                // an Unknown app.slice process must not be re-promoted by a
                // userspace infrastructure name in the UI.
                return (p.pid, p.category);
            }
            let native_app = p
                .app_group
                .as_deref()
                .is_some_and(|group| !group.is_empty());
            (
                p.pid,
                if p.category == ProcCategory::System {
                    ProcCategory::System
                } else if p.has_window || native_app {
                    ProcCategory::App
                } else if p.category == ProcCategory::Unknown {
                    ProcCategory::Unknown
                } else {
                    ProcCategory::Background
                },
            )
        })
        .collect();
    let native_groups = native_app_groups(all, &category);

    let mut raw_children: HashMap<u32, Vec<&ProcessEntry>> = HashMap::new();
    for p in all {
        if let Some(ppid) = p.ppid
            && ppid != p.pid
            && by_pid.contains_key(&ppid)
            && by_pid
                .get(&ppid)
                .is_some_and(|parent| is_plausible_parent(parent, p))
        {
            raw_children.entry(ppid).or_default().push(*p);
        }
    }

    let mut app_roots = native_groups.roots.clone();
    for p in all.iter().copied().filter(|p| p.has_window) {
        if category.get(&p.pid) == Some(&ProcCategory::System) {
            continue;
        }
        let mut cur = p;
        let mut seen = HashSet::new();
        seen.insert(cur.pid);
        while let Some(ppid) = cur.ppid {
            if ppid == cur.pid || !seen.insert(ppid) {
                break;
            }
            let Some(parent) = by_pid.get(&ppid).copied() else {
                break;
            };
            if !is_plausible_parent(parent, cur) {
                break;
            }
            if category.get(&parent.pid) == Some(&ProcCategory::System)
                || is_launch_boundary(&parent.name)
            {
                break;
            }
            // A visible window only folds into an ancestor's family when
            // they are plausibly the same application (same executable or
            // same publisher). Start-menu/COM launches are brokered by
            // windowless shell-session processes (sihost, RuntimeBroker,
            // dllhost, ...); without this check those brokers adopt the
            // launched app and hide it inside an anonymous family.
            if !plausibly_same_application(parent, cur) {
                break;
            }
            cur = parent;
        }
        let root = if p.app_group.is_some() {
            native_groups
                .root_by_pid
                .get(&p.pid)
                .copied()
                .unwrap_or(cur.pid)
        } else {
            cur.pid
        };
        app_roots.insert(root);
    }

    // App roots own their helper descendants, except for shell roots that are
    // launch surfaces rather than application families. Never cross another
    // independently discovered app root or a system-process boundary.
    let mut stack: Vec<u32> = app_roots.iter().copied().collect();
    let mut seen_app = HashSet::new();
    while let Some(pid) = stack.pop() {
        if !seen_app.insert(pid) || category.get(&pid) == Some(&ProcCategory::System) {
            continue;
        }
        category.insert(pid, ProcCategory::App);
        let Some(proc) = by_pid.get(&pid).copied() else {
            continue;
        };
        if is_non_owning_shell(&proc.name) {
            continue;
        }
        if let Some(kids) = raw_children.get(&pid) {
            for child in kids {
                if app_roots.contains(&child.pid)
                    || category.get(&child.pid) == Some(&ProcCategory::System)
                    || child
                        .app_group
                        .as_deref()
                        .is_some_and(|group| !group.is_empty())
                    || (child.desktop_role.is_none()
                        && child.category == ProcCategory::Background
                        && is_system_boundary(&child.name))
                    || matches!(
                        child.desktop_role,
                        Some(
                            tm_core::classify::DesktopRoleEvidence::Background
                                | tm_core::classify::DesktopRoleEvidence::Unknown
                        )
                    )
                {
                    continue;
                }
                stack.push(child.pid);
            }
        }
    }

    DisplayGroups {
        category,
        app_roots,
        app_group_parent: native_groups.parent_by_pid,
    }
}

/// Launch surfaces that commonly own helper/UI executables while also starting
/// independent programs. The suffix catches vendor launchers without teaching
/// the grouping code every product name; the explicit list covers clients whose
/// image does not say "launcher".
fn is_application_launcher(name: &str) -> bool {
    const CLIENT_LAUNCHERS: &[&str] = &[
        "steam.exe",
        "battle.net.exe",
        "eadesktop.exe",
        "origin.exe",
        "upc.exe",
        "ubisoftconnect.exe",
        "galaxyclient.exe",
        "goggalaxy.exe",
        "riotclientservices.exe",
        "riotclientux.exe",
        "playnite.desktopapp.exe",
        "playnite.fullscreenapp.exe",
        "amazon games.exe",
        "itch.exe",
        "heroic.exe",
        "curseforge.exe",
    ];
    let lower = name.to_ascii_lowercase();
    lower.ends_with("launcher.exe")
        || CLIENT_LAUNCHERS
            .iter()
            .any(|launcher| name.eq_ignore_ascii_case(launcher))
}

fn launcher_owns_visible_helper(launcher: &str, kid: &str) -> bool {
    if looks_like_helper_process(kid) {
        return true;
    }
    let kid = kid.to_ascii_lowercase();
    let launcher = launcher.to_ascii_lowercase();
    (launcher.starts_with("riotclient") && kid.starts_with("riotclient"))
        || ((launcher == "eadesktop.exe" || launcher == "origin.exe")
            && kid == "ealocalhostsvc.exe")
        || ((launcher == "ubisoftconnect.exe" || launcher == "upc.exe")
            && kid == "ubisoftwebcore.exe")
}

/// A visible process only folds into an ancestor when ownership evidence is
/// positive. Same-image processes are one application. Different images need
/// either a launcher-owned helper identity or a helper-like name plus the same
/// non-empty publisher. Missing metadata is not evidence and therefore keeps
/// the visible executable as its own app row.
fn plausibly_same_application(a: &ProcessEntry, b: &ProcessEntry) -> bool {
    if a.name.eq_ignore_ascii_case(&b.name) {
        return true;
    }
    if is_application_launcher(&a.name) {
        return launcher_owns_visible_helper(&a.name, &b.name);
    }
    if !looks_like_helper_process(&b.name) {
        return false;
    }
    match (a.company.as_deref(), b.company.as_deref()) {
        (Some(x), Some(y)) => !x.is_empty() && x.eq_ignore_ascii_case(y),
        _ => false,
    }
}

/// Parent processes that launch independent foreground applications rather
/// than semantically owning them. Explorer is the important case; console
/// shells cover GUI programs launched from Terminal/cmd/PowerShell. Browsers
/// are launch surfaces for downloaded/opened executables. The shell-session
/// brokers cover Start-menu/COM activation, which reports the launching
/// broker (not explorer) as the parent process.
fn is_launch_boundary(name: &str) -> bool {
    const LAUNCHERS: &[&str] = &[
        "explorer.exe",
        "cmd.exe",
        "powershell.exe",
        "pwsh.exe",
        "wsl.exe",
        "wt.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "StartMenuExperienceHost.exe",
        "ShellExperienceHost.exe",
        "sihost.exe",
        "RuntimeBroker.exe",
        "dllhost.exe",
        "applicationframehost.exe",
        "backgroundtaskhost.exe",
        "textinputhost.exe",
        "smartscreen.exe",
        "msedge.exe",
        "chrome.exe",
        "brave.exe",
        "chromium.exe",
        "firefox.exe",
        "opera.exe",
        "vivaldi.exe",
    ];
    LAUNCHERS.iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// Explorer's desktop/taskbar process can own a visible window itself, but
/// its arbitrary launched children must never be folded into that row.
fn is_non_owning_shell(name: &str) -> bool {
    name.eq_ignore_ascii_case("explorer.exe") || name.eq_ignore_ascii_case("explorer")
}

fn is_system_boundary(name: &str) -> bool {
    // One shared definition of "core OS image" across the platform
    // classifier, the sampler's tree boundaries and this page.
    tm_core::classify::is_core_os_image(name)
}

/// The text of one numeric cell, by LOGICAL value index.
///
/// One place, so the header auto-fit measures exactly the string the row
/// paints — they drifted apart once already, and now that the two iterate a
/// user-defined order they would drift silently.
fn value_text(row: &RowData, li: usize) -> Cow<'static, str> {
    value_columns::value_text(li, row.values[li], value_known(row, li))
}

/// A cell whose value is unknown must not colour the heat band, and must not
/// pull the column's maximum either.
fn value_known(d: &RowData, i: usize) -> bool {
    match i {
        CPU_VALUE => d.cpu_available,
        NET_VALUE => d.net_available,
        DISK_ACT_VALUE => d.disk_available,
        GPU_VALUE => d.gpu_available,
        _ => true,
    }
}

fn normalize_heat(rows: &mut [DisplayRow]) {
    let mut max = [0.0f64; VALUE_COLS];
    for r in rows.iter() {
        let DisplayRow::Process(d) = r else { continue };
        for (i, v) in d.values.iter().enumerate() {
            if value_known(d, i) {
                max[i] = max[i].max(*v);
            }
        }
    }
    for r in rows.iter_mut() {
        let DisplayRow::Process(d) = r else { continue };
        d.heat = std::array::from_fn(|i| {
            if value_known(d, i) {
                tablekit::norm(d.values[i], max[i])
            } else {
                0.0
            }
        });
        // Same reason as `heat`: this is the model's final form, so the cell
        // text is formatted here once instead of on every repaint. `values`
        // and the availability flags never change after this point.
        let cells = std::array::from_fn(|i| value_text(d, i));
        d.cells = cells;
    }
}

/// A window's menu entry: its title, or a placeholder for an untitled one.
fn window_menu_label(window: &tm_core::model::WindowEntry) -> String {
    let title = window.title.trim();
    if title.is_empty() {
        i18n::tr(K::UntitledWindow).to_string()
    } else {
        // A menu entry is one line; a title can be a whole document path.
        let mut label: String = title.chars().take(80).collect();
        if title.chars().count() > 80 {
            label.push('…');
        }
        label
    }
}

/// The windows behind a row, in member order, for "Switch to".
fn row_windows(members: &[&ProcessEntry]) -> Vec<(u32, tm_core::model::WindowEntry)> {
    members
        .iter()
        .flat_map(|member| {
            member
                .windows
                .iter()
                .map(|window| (member.pid, window.clone()))
        })
        .collect()
}

fn make_own_row(p: &ProcessEntry, depth: usize) -> DisplayRow {
    let cells = own_cells(p);
    DisplayRow::Process(RowData {
        pid: p.pid,
        start_epoch_s: p.creation_identity(),
        depth,
        name: process_display_name(p),
        icon_path: crate::icon_cache::row_icon_key(p.exe_path.as_deref()),
        logo: p.package_logo.clone(),
        category: p.category,
        publisher: p.company.clone(),
        image: p.name.clone(),
        children: false,
        aggregate: false,
        termination_targets: TerminationTargets::Single(process_identity(p)),
        values: cells.display,
        heat: [0.0; VALUE_COLS],
        cells: std::array::from_fn(|_| Cow::Borrowed("")),
        cpu_available: cells.known[CPU_VALUE],
        net_available: cells.known[NET_VALUE],
        disk_available: cells.known[DISK_ACT_VALUE],
        gpu_available: cells.known[GPU_VALUE],
        mem_rss: value_columns::mem_is_rss(p),
        status: p.status,
        power_throttled: p.power_throttled == Some(true),
        synthetic: p.synthetic,
        context: false,
        windows: row_windows(&[p]),
        command_line: process_command_line(p),
        tooltip: synthetic_tooltip(p).or_else(|| cpu_tooltip(cells.known[CPU_VALUE])),
    })
}

fn process_command_line(p: &ProcessEntry) -> Option<String> {
    if p.synthetic {
        return None;
    }
    p.command_line
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            p.exe_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
        })
        .or_else(|| Some(p.name.clone()))
}

/// Localized hover text for the CPU pseudo-rows explaining WHICH programs
/// account for the unattributable load.
fn synthetic_tooltip(p: &ProcessEntry) -> Option<String> {
    if !p.synthetic {
        return None;
    }
    p.description
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| i18n::trf(K::TerminatedTooltip, &[d]))
}

/// Row-level form of the CPU cell tip: a real process whose share was not
/// measured explains the dash wherever the pointer sits in its row, not only
/// over the CPU cell. Pseudo-rows keep their own aggregate description.
fn cpu_tooltip(available: bool) -> Option<String> {
    (!available).then(|| i18n::tr(K::CpuPerProcessUnavailable).to_string())
}

/// Build the parent→child topology used only by the Processes presentation.
/// Cross-category edges are cut, and every independently discovered App root
/// is detached from its real PPID so Explorer-launched programs stay peers.
fn display_children_map<'a>(
    list: &[&'a ProcessEntry],
    category: &HashMap<u32, ProcCategory>,
    app_roots: &HashSet<u32>,
    app_group_parent: &HashMap<u32, u32>,
) -> HashMap<u32, Vec<&'a ProcessEntry>> {
    let by_pid: HashMap<u32, &ProcessEntry> = list.iter().map(|p| (p.pid, *p)).collect();
    let mut m: HashMap<u32, Vec<&ProcessEntry>> = HashMap::new();
    for p in list {
        let child_cat = category.get(&p.pid).copied().unwrap_or(p.category);
        if child_cat == ProcCategory::App && app_roots.contains(&p.pid) {
            continue;
        }
        if child_cat == ProcCategory::App
            && let Some(&root_pid) = app_group_parent.get(&p.pid)
            && let Some(root) = by_pid.get(&root_pid).copied()
            && category.get(&root.pid).copied() == Some(ProcCategory::App)
        {
            // A validated app scope/hint is stronger than an otherwise
            // disconnected PPID: every member remains in the same app family.
            m.entry(root.pid).or_default().push(*p);
            continue;
        }
        if let Some(ppid) = p.ppid
            && let Some(parent) = by_pid.get(&ppid)
            && ppid != p.pid
            && tm_core::model::is_plausible_parent(parent, p)
            && category.get(&ppid).copied() == Some(child_cat)
        {
            m.entry(ppid).or_default().push(*p);
        }
    }
    m
}

/// Roots for every connected display component. The second pass also keeps
/// malformed/cyclic PPID graphs visible instead of silently dropping them.
fn tree_roots<'a>(
    members: &[&'a ProcessEntry],
    children: &HashMap<u32, Vec<&'a ProcessEntry>>,
) -> Vec<&'a ProcessEntry> {
    let linked: HashSet<u32> = children
        .values()
        .flat_map(|kids| kids.iter().map(|p| p.pid))
        .collect();
    let mut roots: Vec<&ProcessEntry> = members
        .iter()
        .copied()
        .filter(|p| !linked.contains(&p.pid))
        .collect();

    let mut covered = HashSet::new();
    let mut stack: Vec<u32> = roots.iter().map(|p| p.pid).collect();
    while let Some(pid) = stack.pop() {
        if !covered.insert(pid) {
            continue;
        }
        if let Some(kids) = children.get(&pid) {
            stack.extend(kids.iter().map(|p| p.pid));
        }
    }
    for p in members {
        if covered.contains(&p.pid) {
            continue;
        }
        roots.push(*p);
        stack.push(p.pid);
        while let Some(pid) = stack.pop() {
            if !covered.insert(pid) {
                continue;
            }
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids.iter().map(|kid| kid.pid));
            }
        }
    }
    roots
}

fn emit_tree<'a>(
    out: &mut Vec<DisplayRow>,
    roots: &[&'a ProcessEntry],
    children: &HashMap<u32, Vec<&'a ProcessEntry>>,
    subtree: &Subtree,
    sort_col: usize,
    ascending: bool,
    expanded: &HashSet<u32>,
) {
    // Sort by the values the rows SHOW. A sum over the whole display subtree
    // also counted descendants of other categories, which are rows of their
    // own, and a sum of GPU values is not what a group row shows.
    let mut groups: HashMap<u32, Vec<&ProcessEntry>> = HashMap::with_capacity(roots.len());
    let mut shown: HashMap<u32, CellValues> = HashMap::with_capacity(roots.len());
    for root in roots {
        let members = tree_group_members(root, children);
        let cells = if members.len() <= 1 {
            own_cells(root)
        } else {
            family_cells(&members)
        };
        shown.insert(root.pid, cells);
        groups.insert(root.pid, members);
    }
    let mut sorted_roots: Vec<&ProcessEntry> = roots.to_vec();
    sort_entries(&mut sorted_roots, sort_col, ascending, &shown);

    for root in sorted_roots {
        let Some(members) = groups.remove(&root.pid) else {
            continue;
        };
        if members.len() <= 1 {
            out.push(make_own_row(root, 0));
            continue;
        }
        let cells = shown[&root.pid];
        out.push(DisplayRow::Process(RowData {
            pid: root.pid,
            // Selection identity must be the same token `identity_is_live`
            // compares: on Linux `start_epoch_s` is wall-clock seconds while
            // `creation_identity()` prefers the boot-relative start ticks.
            start_epoch_s: root.creation_identity(),
            depth: 0,
            name: format!("{} [{}]", process_display_name(root), members.len()),
            icon_path: crate::icon_cache::row_icon_key(root.exe_path.as_deref()),
            logo: root.package_logo.clone(),
            category: root.category,
            publisher: root.company.clone(),
            image: root.name.clone(),
            children: true,
            aggregate: true,
            termination_targets: TerminationTargets::from_vec(
                members
                    .iter()
                    .filter(|member| !member.synthetic)
                    .map(|member| process_identity(member))
                    .collect(),
            ),
            values: cells.display,
            heat: [0.0; VALUE_COLS],
            cells: std::array::from_fn(|_| Cow::Borrowed("")),
            cpu_available: cells.known[CPU_VALUE],
            net_available: cells.known[NET_VALUE],
            disk_available: cells.known[DISK_ACT_VALUE],
            gpu_available: cells.known[GPU_VALUE],
            // A rollup is only RSS when no member contributed a private
            // working set.
            mem_rss: members
                .iter()
                .all(|member| value_columns::mem_is_rss(member)),
            status: subtree.status(root.pid),
            power_throttled: subtree.efficiency(root.pid),
            synthetic: false,
            context: false,
            windows: row_windows(&members),
            command_line: None,
            tooltip: cpu_tooltip(cells.known[CPU_VALUE]),
        }));

        if expanded.contains(&root.pid) {
            emit_expanded_tree_members(out, root, children, &members, sort_col, ascending);
        }
    }
}

fn tree_group_members<'a>(
    root: &'a ProcessEntry,
    children: &HashMap<u32, Vec<&'a ProcessEntry>>,
) -> Vec<&'a ProcessEntry> {
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(process) = stack.pop() {
        if !seen.insert(process.pid) {
            continue;
        }
        members.push(process);
        if let Some(kids) = children.get(&process.pid) {
            stack.extend(kids.iter().copied());
        }
    }
    members
}

fn emit_expanded_tree_members<'a>(
    out: &mut Vec<DisplayRow>,
    root: &'a ProcessEntry,
    children: &HashMap<u32, Vec<&'a ProcessEntry>>,
    members: &[&'a ProcessEntry],
    sort_col: usize,
    ascending: bool,
) {
    let own = members
        .iter()
        .map(|process| (process.pid, own_cells(process)))
        .collect::<HashMap<_, _>>();
    let member_pids = members
        .iter()
        .map(|process| process.pid)
        .collect::<HashSet<_>>();
    let mut seen = HashSet::new();
    let mut stack = vec![(root, 1usize)];
    while let Some((process, depth)) = stack.pop() {
        if !seen.insert(process.pid) {
            continue;
        }
        out.push(make_own_row(process, depth));
        let mut kids = children
            .get(&process.pid)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|child| member_pids.contains(&child.pid))
            .collect::<Vec<_>>();
        sort_entries(&mut kids, sort_col, ascending, &own);
        for child in kids.into_iter().rev() {
            stack.push((child, depth + 1));
        }
    }
}

/// Per-pid subtree rollups shared by every Processes row builder.
struct Subtree {
    /// True when the process OR any of its display descendants runs in
    /// efficiency mode. A collapsed `Brave Browser (24)` row summarizes its
    /// children's resources, so it must summarize their power state too —
    /// that is where native Task Manager shows the leaf.
    efficiency: HashMap<u32, bool>,
    /// Rolled-up status: NotResponding if any descendant hung, else Suspended
    /// if any descendant is suspended, else the process's own status.
    status: HashMap<u32, ProcStatus>,
}

impl Subtree {
    fn efficiency(&self, pid: u32) -> bool {
        self.efficiency.get(&pid).copied().unwrap_or(false)
    }

    fn status(&self, pid: u32) -> ProcStatus {
        self.status
            .get(&pid)
            .copied()
            .unwrap_or(ProcStatus::Running)
    }
}

fn subtree_rollups<'a>(
    all: &[&'a ProcessEntry],
    children: &HashMap<u32, Vec<&'a ProcessEntry>>,
) -> Subtree {
    let mut eco: HashMap<u32, bool> = HashMap::with_capacity(all.len());
    let mut statuses: HashMap<u32, ProcStatus> = HashMap::with_capacity(all.len());
    let by_pid: HashMap<u32, &'a ProcessEntry> = all.iter().map(|p| (p.pid, *p)).collect();

    enum Frame<'b> {
        Enter(u32),
        Combine(u32, Vec<&'b ProcessEntry>, bool, ProcStatus),
    }
    let mut done: HashSet<u32> = HashSet::with_capacity(all.len());
    let mut in_progress: HashSet<u32> = HashSet::with_capacity(all.len());

    for root in all {
        if done.contains(&root.pid) {
            continue;
        }
        let mut stack: Vec<Frame> = vec![Frame::Enter(root.pid)];
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Combine(pid, kids, mut throttled, mut status) => {
                    for k in &kids {
                        if done.contains(&k.pid) {
                            throttled |= eco.get(&k.pid).copied().unwrap_or(false);
                            if let Some(&child_status) = statuses.get(&k.pid) {
                                if child_status == ProcStatus::NotResponding {
                                    status = ProcStatus::NotResponding;
                                } else if child_status == ProcStatus::Suspended
                                    && status != ProcStatus::NotResponding
                                {
                                    status = ProcStatus::Suspended;
                                }
                            }
                        }
                    }
                    eco.insert(pid, throttled);
                    statuses.insert(pid, status);
                    done.insert(pid);
                    in_progress.remove(&pid);
                }
                Frame::Enter(pid) => {
                    if done.contains(&pid) || in_progress.contains(&pid) {
                        continue;
                    }
                    let Some(p) = by_pid.get(&pid) else { continue };
                    in_progress.insert(pid);
                    let kids: Vec<&'a ProcessEntry> = children
                        .get(&pid)
                        .map(|v| v.as_slice())
                        .unwrap_or(&[])
                        .to_vec();
                    let pending: Vec<&ProcessEntry> = kids
                        .iter()
                        .copied()
                        .filter(|k| {
                            !done.contains(&k.pid)
                                && !in_progress.contains(&k.pid)
                                && by_pid.contains_key(&k.pid)
                        })
                        .collect();
                    if kids.is_empty() {
                        eco.insert(pid, p.power_throttled == Some(true));
                        statuses.insert(pid, p.status);
                        done.insert(pid);
                        in_progress.remove(&pid);
                    } else {
                        stack.push(Frame::Combine(
                            pid,
                            kids,
                            p.power_throttled == Some(true),
                            p.status,
                        ));
                        for k in pending {
                            stack.push(Frame::Enter(k.pid));
                        }
                    }
                }
            }
        }
    }
    for p in all {
        eco.entry(p.pid)
            .or_insert_with(|| p.power_throttled == Some(true));
        statuses.entry(p.pid).or_insert(p.status);
    }
    Subtree {
        efficiency: eco,
        status: statuses,
    }
}

fn sort_entries(v: &mut [&ProcessEntry], col: usize, asc: bool, cells: &HashMap<u32, CellValues>) {
    // `None` where the row measured nothing, so an unmeasured cell ranks
    // strictly below a measured zero instead of tying with it — the same rule
    // the Users tab rollups apply to these columns.
    let sv = |p: &ProcessEntry, i: usize| cells.get(&p.pid).and_then(|c| c.key(i));
    // `col` is a LOGICAL column, so this arm covers every value column that
    // exists rather than a hand-written list. The hand-written one stopped at
    // 5, which meant Disk active time and GPU quietly sorted by NAME.
    let value = col
        .checked_sub(FIXED_COLS)
        .filter(|index| *index < VALUE_COLS);
    let info = InfoColumn::from_logical(col);
    v.sort_by(|a, b| {
        let o = match (value, info, col) {
            (Some(index), _, _) => sv(a, index)
                .partial_cmp(&sv(b, index))
                .unwrap_or(std::cmp::Ordering::Equal),
            (None, Some(info), _) => cmp_info(info, a, b),
            (None, None, 1) => process_status_rank(a).cmp(&process_status_rank(b)),
            _ => cmp_ignore_case(leading_name(a), leading_name(b)),
        };
        let o = if asc { o } else { o.reverse() };
        // Deterministic tie-break: stable sorting alone preserves the input
        // order, and that input (a hash-map walk) changes between samples.
        o.then_with(|| a.pid.cmp(&b.pid))
    });
}

/// Order of two processes by an optional column, then by name so equal keys
/// (one publisher, one type) read alphabetically.
fn cmp_info(col: InfoColumn, a: &ProcessEntry, b: &ProcessEntry) -> std::cmp::Ordering {
    let by_text = |x: Option<&str>, y: Option<&str>| match (x, y) {
        // An unknown value sorts after every known one, ascending.
        (Some(x), Some(y)) => cmp_ignore_case(x, y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    };
    let key = match col {
        InfoColumn::Type => category_rank(a.category).cmp(&category_rank(b.category)),
        InfoColumn::Publisher => by_text(a.company.as_deref(), b.company.as_deref()),
        InfoColumn::Pid => a.pid.cmp(&b.pid),
        InfoColumn::ProcessName => cmp_ignore_case(&a.name, &b.name),
        InfoColumn::CommandLine => by_text(
            process_command_line(a).as_deref(),
            process_command_line(b).as_deref(),
        ),
    };
    key.then_with(|| cmp_ignore_case(leading_name(a), leading_name(b)))
}

/// Section order, for the Type column: Apps, Background, Windows, Unknown.
fn category_rank(category: ProcCategory) -> u8 {
    match category {
        ProcCategory::App => 0,
        ProcCategory::Background => 1,
        ProcCategory::System => 2,
        ProcCategory::Unknown => 3,
    }
}

/// Whether `sort_col` is a value column: those flatten the sections into one
/// globally sorted list; Name, Status and the optional columns keep them.
fn is_value_sort(sort_col: usize) -> bool {
    (FIXED_COLS..FIXED_COLS + VALUE_COLS).contains(&sort_col)
}

fn process_status_rank(process: &ProcessEntry) -> (u8, bool) {
    let status = match process.status {
        ProcStatus::Running => 0,
        ProcStatus::Suspended => 1,
        ProcStatus::NotResponding => 2,
    };
    (status, process.power_throttled == Some(true))
}

fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = a.chars().flat_map(char::to_lowercase);
    let mut bi = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ai.next(), bi.next()) {
            (Some(x), Some(y)) => match x.cmp(&y) {
                std::cmp::Ordering::Equal => continue,
                other => return other,
            },
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
        }
    }
}

/// The global search commit must land on the FIRST row of the CURRENT
/// display model — the same order the type-ahead walk uses — not on a
/// display-name mirror that ignores the user's live sort.
#[test]
fn search_commit_picks_the_first_display_order_match() {
    let mut rows = Vec::new();
    for (pid, name) in [
        (30u32, "alpha.exe"),
        (10, "aaa-svc.exe"),
        (20, "zzz-svc.exe"),
    ] {
        let mut p = ProcessEntry::new(pid, name);
        p.start_epoch_s = Some(1000 + i64::from(pid));
        p.synthetic = false;
        rows.push(p);
    }
    let synthetic = {
        let mut p = ProcessEntry::new(5, "zzz-svc.exe");
        p.synthetic = true;
        p
    };
    rows.push(synthetic);
    let snap = tm_core::model::Snapshot {
        processes: rows,
        ..Default::default()
    };

    // Name ascending: aaa-svc.exe heads the table.
    let state = State::new();
    let hit = first_search_match_in_display_order(&snap, "svc", &state);
    assert_eq!(hit.map(|p| p.pid), Some(10));

    // Same query, live sort flipped: zzz-svc.exe now heads the table, and
    // the commit must follow the table, not a name-order mirror of it.
    let state = State {
        sort_col: 0,
        ascending: false,
        ..State::new()
    };
    let hit = first_search_match_in_display_order(&snap, "svc", &state);
    assert_eq!(
        hit.map(|p| p.pid),
        Some(20),
        "descending name: the zzz row leads the table"
    );
    // The synthetic pseudo-row is never a target in either direction.
    assert_ne!(
        first_search_match_in_display_order(&snap, "svc", &State::new()).map(|p| p.pid),
        Some(5)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End task on a row deep in the list used to snap the selection (and
    /// the view) to the first row; the neighbour now takes its place.
    #[test]
    fn a_vanished_selection_falls_back_to_its_position() {
        assert_eq!(selection_fallback_index(Some(41), 120), 41);
        // The last row exited: its predecessor is the new last row.
        assert_eq!(selection_fallback_index(Some(120), 120), 119);
        assert_eq!(selection_fallback_index(None, 120), 0);
        assert_eq!(selection_fallback_index(Some(3), 0), 0);
    }
    use crate::tabs::value_columns::VALUE_COLUMNS;
    use tm_core::format;

    fn proc(pid: u32, ppid: Option<u32>, name: &str, cat: ProcCategory) -> ProcessEntry {
        let mut p = ProcessEntry::new(pid, name);
        p.ppid = ppid;
        p.category = cat;
        p.has_window = cat == ProcCategory::App && ppid.is_none();
        p.cpu_pct = Some(1.0 * pid as f32);
        p.mem_bytes = 1000 * pid as u64;
        p
    }

    fn members_under(rows: &[DisplayRow], nth_header: usize) -> Option<usize> {
        let start = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| matches!(r, DisplayRow::GroupHeader(..)).then_some(i))
            .nth(nth_header)?;
        Some(
            rows[start + 1..]
                .iter()
                .take_while(|r| !matches!(r, DisplayRow::GroupHeader(..)))
                .filter(|r| matches!(r, DisplayRow::Process(_)))
                .count(),
        )
    }

    fn snap_of(ps: Vec<ProcessEntry>) -> Snapshot {
        Snapshot {
            timestamp_ms: 1,
            processes: ps,
            ..Default::default()
        }
    }

    /// Every selectable position must address the row the old per-frame filter
    /// would have handed the same position. `rows` is whatever the model built,
    /// so this also covers the two orderings a display index can go wrong in:
    /// a filtered (flat, search-ordered) model and a resource-sorted one, where
    /// group headers are dropped and whole blocks re-sort.
    fn assert_selectable_index_is_exact(rows: &[DisplayRow], expanded: &HashSet<u32>) {
        let selectable = selectable_indices(rows, expanded);
        let expected: Vec<&RowData> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Process(row) if row_is_selectable(row, expanded) => Some(row),
                _ => None,
            })
            .collect();
        assert_eq!(
            selectable.len(),
            expected.len(),
            "the index must hold every selectable row exactly once"
        );
        for (position, row) in expected.iter().enumerate() {
            let addressed = selectable_row(rows, &selectable, position).expect("in range");
            // `aggregate` is part of the identity: an expanded family renders
            // its virtual head AND the concrete member with the same
            // pid + start epoch (see `process_row_key`), so without it a
            // head-for-member mix-up would compare equal.
            assert_eq!(
                (addressed.pid, addressed.start_epoch_s, addressed.aggregate),
                (row.pid, row.start_epoch_s, row.aggregate),
                "selectable position {position} addresses the wrong row"
            );
        }
        assert!(
            selectable_row(rows, &selectable, selectable.len()).is_none(),
            "past the end there is no row"
        );
    }

    /// The cached index must be EXACTLY what filtering the model produced:
    /// navigation, Shift ranges and the scroll request all address rows
    /// through it, so a dropped or reordered entry moves the selection onto
    /// the wrong process.
    #[test]
    fn the_cached_selectable_index_matches_filtering_the_model() {
        let snap = snap_of(vec![
            proc(1, None, "explorer.exe", ProcCategory::App),
            proc(2, Some(1), "svchost.exe", ProcCategory::App),
            proc(3, None, "svchost.exe", ProcCategory::System),
            pseudo(4, "Terminated Processes", ProcCategory::Background),
            proc(5, None, "updatehelper.exe", ProcCategory::Background),
            proc(6, None, "svcbroker.exe", ProcCategory::Background),
            // One image, one parent: collapses into an expandable family row.
            proc(7, None, "brave.exe", ProcCategory::Background),
            proc(8, Some(7), "brave.exe", ProcCategory::Background),
        ]);
        let expanded = HashSet::new();
        // The plain name-sorted model...
        let rows = build_display_rows(&snap, "", 0, true, &expanded, &[false; 4]);
        assert!(
            selectable_indices(&rows, &expanded).len() > 1,
            "the fixture must produce several selectable rows"
        );
        assert_selectable_index_is_exact(&rows, &expanded);

        // ...a SEARCH model, which is flat and drops the group headers...
        let searched = build_display_rows(&snap, "svc", 0, true, &expanded, &[false; 4]);
        assert!(
            !searched.is_empty(),
            "the search must match the fixture rows"
        );
        assert_selectable_index_is_exact(&searched, &expanded);

        // ...a resource-sorted model, where `sort_blocks_globally` re-orders
        // whole blocks and the headers are gone...
        let by_cpu = build_display_rows(&snap, "", FIXED_COLS, false, &expanded, &[false; 4]);
        assert_selectable_index_is_exact(&by_cpu, &expanded);

        // ...and one with a family OPEN, which is the only shape that renders an
        // aggregate head and its concrete member side by side — the pid/start
        // collision `aggregate` disambiguates.
        let family_open = HashSet::from([7]);
        let opened = build_display_rows(&snap, "", 0, true, &family_open, &[false; 4]);
        assert_selectable_index_is_exact(&opened, &family_open);
    }

    /// Arrow-collapsing an aggregate parent selects that parent in the SAME
    /// frame whose model was built while it was expanded, so the cached index
    /// does not hold it yet. The request is one-shot, so a miss must fall back
    /// to the live expansion state — otherwise the row just selected is never
    /// scrolled into view (regression: the scroll request was silently dropped).
    #[test]
    fn a_scroll_request_for_a_row_the_cached_index_misses_still_resolves() {
        let head = proc(10, None, "brave.exe", ProcCategory::Background);
        let mut aggregate = make_own_row(&head, 0);
        let DisplayRow::Process(row) = &mut aggregate else {
            unreachable!("make_own_row builds a process row")
        };
        row.aggregate = true;
        let rows = vec![
            DisplayRow::GroupHeader(1, 2),
            aggregate,
            make_own_row(
                &proc(11, Some(10), "brave.exe", ProcCategory::Background),
                0,
            ),
        ];

        // The model was built with the family open: the head is a virtual
        // parent, so the index holds only its member.
        let open = HashSet::from([10]);
        let selectable = selectable_indices(&rows, &open);
        assert_eq!(selectable, vec![2]);
        assert_eq!(
            resolve_focus_row(10, &rows, &selectable, &open),
            None,
            "while it is open, the head is genuinely not a selectable row"
        );
        // The collapse gesture mutated `expanded` after the model was built.
        assert_eq!(
            resolve_focus_row(10, &rows, &selectable, &HashSet::new()),
            Some(1),
            "the freshly collapsed head must still be scrolled to"
        );
        // Everything the index does hold resolves from it.
        assert_eq!(resolve_focus_row(11, &rows, &selectable, &open), Some(2));
        assert_eq!(resolve_focus_row(99, &rows, &selectable, &open), None);
    }

    /// The index depends on the expansion state, which is why it lives inside
    /// the model cache: an expanded family head is a virtual parent, not a
    /// selectable row, and its members take over.
    #[test]
    fn the_selectable_index_follows_the_expansion_state() {
        let head = proc(10, None, "brave.exe", ProcCategory::Background);
        let mut aggregate = make_own_row(&head, 0);
        let DisplayRow::Process(row) = &mut aggregate else {
            unreachable!("make_own_row builds a process row")
        };
        row.aggregate = true;
        let rows = vec![
            DisplayRow::GroupHeader(1, 2),
            aggregate,
            make_own_row(
                &proc(11, Some(10), "brave.exe", ProcCategory::Background),
                0,
            ),
            make_own_row(&pseudo(12, "Terminated", ProcCategory::Background), 0),
        ];

        assert_eq!(
            selectable_indices(&rows, &HashSet::new()),
            vec![1, 2],
            "a collapsed family head stands in for its members; the synthetic \
             accounting row is never selectable"
        );
        assert_eq!(
            selectable_indices(&rows, &HashSet::from([10])),
            vec![2],
            "an expanded family head is a virtual parent, not a selectable row"
        );
    }

    /// The cell text is built with the model now, so it must be EXACTLY what
    /// the paint used to format per frame — and a source that never measured
    /// must still read as unavailable, never as a fabricated zero.
    #[test]
    fn cached_cell_text_matches_the_model_and_never_invents_a_zero() {
        let mut measured = proc(21, None, "measured.exe", ProcCategory::Background);
        measured.net_recv_bps = Some(1_750.0);
        measured.disk_active_pct = Some(93.0);
        measured.gpu_util_pct = Some(64.0);
        let mut unmeasured = proc(22, None, "unmeasured.exe", ProcCategory::Background);
        unmeasured.cpu_pct = None;
        unmeasured.net_recv_bps = None;
        unmeasured.net_sent_bps = None;
        unmeasured.disk_active_pct = None;
        unmeasured.gpu_util_pct = None;
        let snap = snap_of(vec![measured, unmeasured]);
        let empty = HashSet::new();
        let rows = build_display_rows(&snap, "", 0, true, &empty, &[false; 4]);

        for row in rows.iter().filter_map(|r| match r {
            DisplayRow::Process(row) => Some(row),
            DisplayRow::GroupHeader(..) => None,
        }) {
            for li in 0..VALUE_COLS {
                assert_eq!(
                    row.cells[li],
                    value_columns::value_text(li, row.values[li], value_known(row, li)),
                    "cached text of column {li} for pid {}",
                    row.pid
                );
            }
        }
        let unmeasured = rows
            .iter()
            .find_map(|r| match r {
                DisplayRow::Process(row) if row.pid == 22 => Some(row),
                _ => None,
            })
            .expect("the unmeasured process has a row");
        // The CPU column joined this rule on main; the cached text must obey
        // it for the same reason the painted text did.
        assert_eq!(unmeasured.cells[CPU_VALUE], "\u{2014}");
        assert_eq!(unmeasured.cells[NET_VALUE], "\u{2014}");
        assert_eq!(unmeasured.cells[DISK_ACT_VALUE], "\u{2014}");
        assert_eq!(unmeasured.cells[GPU_VALUE], "\u{2014}");
    }

    #[test]
    fn process_groups_system_separate_from_background() {
        let snap = snap_of(vec![
            proc(1, None, "explorer.exe", ProcCategory::App),
            proc(2, None, "updatehelper.exe", ProcCategory::Background),
            proc(3, None, "svchost.exe", ProcCategory::System),
        ]);
        let empty_expanded = HashSet::new();
        let groups = [false; 3];
        let rows = build_display_rows(&snap, "", 0, true, &empty_expanded, &groups);
        let headers: Vec<(u8, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::GroupHeader(g, n) => Some((*g, *n)),
                _ => None,
            })
            .collect();
        assert_eq!(headers, vec![(0, 1), (1, 1), (2, 1)]);
        assert_eq!(
            (
                members_under(&rows, 0),
                members_under(&rows, 1),
                members_under(&rows, 2)
            ),
            (Some(1), Some(1), Some(1))
        );
    }

    #[test]
    fn unknown_window_ownership_has_its_own_group() {
        let snap = snap_of(vec![
            proc(1, None, "app", ProcCategory::App),
            proc(2, None, "unknown", ProcCategory::Unknown),
            proc(3, None, "system", ProcCategory::System),
        ]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 4]);
        let headers: Vec<(u8, usize)> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::GroupHeader(group, count) => Some((*group, *count)),
                DisplayRow::Process(_) => None,
            })
            .collect();
        assert_eq!(headers, vec![(0, 1), (1, 0), (2, 1), (3, 1)]);
    }

    #[test]
    fn status_column_sorts_status_instead_of_name() {
        let mut running = proc(1, None, "z-running.exe", ProcCategory::Background);
        let mut suspended = proc(2, None, "a-suspended.exe", ProcCategory::Background);
        let mut hung = proc(3, None, "b-hung.exe", ProcCategory::Background);
        running.status = ProcStatus::Running;
        suspended.status = ProcStatus::Suspended;
        hung.status = ProcStatus::NotResponding;
        let mut rows = vec![&hung, &suspended, &running];
        sort_entries(&mut rows, 1, true, &HashMap::new());
        assert_eq!(
            rows.iter().map(|process| process.pid).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn group_totals_are_independent_of_expansion_state() {
        let mut snap_procs = vec![
            proc(1, None, "app", ProcCategory::App),
            proc(2, Some(1), "child", ProcCategory::App),
            proc(3, Some(2), "grandchild", ProcCategory::App),
            proc(4, None, "bg", ProcCategory::Background),
        ];
        for p in &mut snap_procs {
            p.cpu_pct = Some(0.0);
        }
        let snap = snap_of(snap_procs);
        let groups = [false; 3];
        let mut expanded = HashSet::new();
        expanded.insert(1u32);
        expanded.insert(2u32);
        let collapsed_rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &groups);
        let expanded_rows = build_display_rows(&snap, "", 0, true, &expanded, &groups);
        let header_total = |rows: &[DisplayRow]| -> usize {
            rows.iter()
                .find_map(|r| match r {
                    DisplayRow::GroupHeader(g, n) if *g == 0 => Some(*n),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(header_total(&collapsed_rows), 1);
        assert_eq!(header_total(&expanded_rows), header_total(&collapsed_rows));
        let groups_closed = [true, false, false];
        let closed = build_display_rows(&snap, "", 0, true, &HashSet::new(), &groups_closed);
        assert_eq!(header_total(&closed), 1);
    }

    #[test]
    fn collapsed_group_end_targets_cover_hidden_members_only_while_collapsed() {
        let mut processes = vec![
            proc(1, None, "browser.exe", ProcCategory::App),
            proc(2, Some(1), "browser.exe", ProcCategory::App),
            proc(3, Some(2), "browser.exe", ProcCategory::App),
        ];
        for process in &mut processes {
            process.cpu_pct = Some(0.0);
            process.start_epoch_s = Some(1000 + i64::from(process.pid));
        }
        let snap = snap_of(processes);

        let collapsed = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let root = collapsed
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 1 => Some(row),
                _ => None,
            })
            .expect("collapsed root");
        let mut collapsed_targets = root
            .termination_targets
            .iter()
            .map(|identity| identity.pid)
            .collect::<Vec<_>>();
        collapsed_targets.sort_unstable();
        assert_eq!(collapsed_targets, [1, 2, 3]);

        let expanded = HashSet::from([1u32]);
        let rows = build_display_rows(&snap, "", 0, true, &expanded, &[false; 3]);
        let aggregate = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 1 && row.aggregate => Some(row),
                _ => None,
            })
            .expect("expanded aggregate");
        assert_eq!(
            aggregate
                .termination_targets
                .iter()
                .map(|identity| identity.pid)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
        let root = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 1 && !row.aggregate => Some(row),
                _ => None,
            })
            .expect("expanded concrete root");
        assert_eq!(
            root.termination_targets
                .iter()
                .map(|identity| identity.pid)
                .collect::<Vec<_>>(),
            [1]
        );
        let child = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 2 && !row.aggregate => Some(row),
                _ => None,
            })
            .expect("expanded child");
        assert_eq!(
            child
                .termination_targets
                .iter()
                .map(|identity| identity.pid)
                .collect::<Vec<_>>(),
            [2]
        );
    }

    #[test]
    fn explorer_launched_programs_are_independent_app_groups() {
        let explorer = proc(1, None, "explorer.exe", ProcCategory::App);
        // Browser main owns a window; its windowless helper stays folded.
        // brave.exe is a launch boundary: a same-image secondary window
        // (like a PWA) starts its own group, and DIFFERENT-image programs
        // launched by the browser are never absorbed at all.
        let mut brave = proc(2, Some(1), "brave.exe", ProcCategory::App);
        brave.has_window = true;
        let mut brave_window = proc(3, Some(2), "brave.exe", ProcCategory::App);
        brave_window.has_window = true;
        let brave_helper = proc(4, Some(2), "brave.exe", ProcCategory::App);
        let mut code = proc(5, Some(1), "Code.exe", ProcCategory::App);
        code.has_window = true;
        // Simulate the old collector result: every Explorer descendant was
        // labeled App even though this tray helper has no foreground window.
        let tray = proc(6, Some(1), "trayhelper.exe", ProcCategory::App);

        let rows = build_display_rows(
            &snap_of(vec![
                explorer,
                brave,
                brave_window,
                brave_helper,
                code,
                tray,
            ]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );

        let app_total = rows
            .iter()
            .find_map(|r| match r {
                DisplayRow::GroupHeader(0, n) => Some(*n),
                _ => None,
            })
            .unwrap();
        assert_eq!(app_total, 4);

        let app_rows: Vec<&RowData> = rows
            .iter()
            .skip_while(|r| !matches!(r, DisplayRow::GroupHeader(0, _)))
            .skip(1)
            .take_while(|r| !matches!(r, DisplayRow::GroupHeader(..)))
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d),
                _ => None,
            })
            .collect();
        assert_eq!(app_rows.len(), 4);
        assert!(app_rows.iter().all(|r| r.depth == 0));

        let explorer_row = app_rows.iter().find(|r| r.pid == 1).unwrap();
        assert_eq!(explorer_row.name, "explorer.exe");
        assert_eq!(explorer_row.values[0], 1.0);

        // Browser main + helper are one family; the secondary same-image
        // window is its own group (Task Manager shows PWAs separately).
        let brave_row = app_rows.iter().find(|r| r.pid == 2).unwrap();
        assert_eq!(brave_row.name, "brave.exe [2]");
        assert_eq!(brave_row.values[0], 6.0);
        let pwa_row = app_rows.iter().find(|r| r.pid == 3).unwrap();
        assert_eq!(pwa_row.name, "brave.exe");
        assert_eq!(pwa_row.values[0], 3.0);

        let bg_pids: Vec<u32> = rows
            .iter()
            .skip_while(|r| !matches!(r, DisplayRow::GroupHeader(1, _)))
            .skip(1)
            .take_while(|r| !matches!(r, DisplayRow::GroupHeader(..)))
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d.pid),
                _ => None,
            })
            .collect();
        assert_eq!(bg_pids, vec![6]);
    }

    #[test]
    fn mixed_xwayland_window_and_native_app_role_stay_apps_and_share_scope_family() {
        let mut terminal = proc(10, None, "org.gnome.Terminal", ProcCategory::App);
        terminal.has_window = true;
        terminal.app_root = true;
        terminal.app_group = Some("systemd:/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-org.gnome.Terminal-10.scope".into());

        let mut terminal_server = proc(11, Some(99), "gnome-terminal-server", ProcCategory::App);
        terminal_server.has_window = false;
        terminal_server.app_group = terminal.app_group.clone();

        let mut shell = proc(12, Some(1), "bash", ProcCategory::App);
        shell.has_window = false;
        shell.app_group = terminal.app_group.clone();

        let mut konsole = proc(20, None, "org.kde.konsole", ProcCategory::App);
        konsole.has_window = false;
        konsole.app_group = Some(
            "systemd:/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole-20.scope"
                .into(),
        );

        let snap = snap_of(vec![terminal, terminal_server, shell, konsole]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        assert_eq!(
            rows.iter().find_map(|row| match row {
                DisplayRow::GroupHeader(0, count) => Some(*count),
                _ => None,
            }),
            Some(2),
            "the two app scopes remain two Apps"
        );

        let terminal_group = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 10 && row.aggregate => Some(row),
                _ => None,
            })
            .expect("native app scope family");
        let mut family = terminal_group
            .termination_targets
            .iter()
            .map(|identity| identity.pid)
            .collect::<Vec<_>>();
        family.sort_unstable();
        assert_eq!(family, [10, 11, 12]);

        let background_pids: Vec<u32> = rows
            .iter()
            .skip_while(|row| !matches!(row, DisplayRow::GroupHeader(1, _)))
            .skip(1)
            .take_while(|row| !matches!(row, DisplayRow::GroupHeader(..)))
            .filter_map(|row| match row {
                DisplayRow::Process(row) => Some(row.pid),
                _ => None,
            })
            .collect();
        assert!(
            background_pids.is_empty(),
            "positive native app roles must not be demoted: {background_pids:?}"
        );
        assert!(rows.iter().any(|row| matches!(
            row,
            DisplayRow::Process(row) if row.pid == 20
        )));
    }

    #[test]
    fn xwayland_app_descent_preserves_authoritative_linux_background_and_unknown_children() {
        let mut app = proc(10, None, "org.example.Editor", ProcCategory::App);
        app.has_window = true;
        app.app_group = Some("systemd:/user:app".into());
        let mut background = proc(11, Some(10), "org.example.worker", ProcCategory::Background);
        background.desktop_role = Some(tm_core::classify::DesktopRoleEvidence::Background);
        let mut unknown = proc(12, Some(10), "org.example.helper", ProcCategory::Unknown);
        unknown.desktop_role = Some(tm_core::classify::DesktopRoleEvidence::Unknown);
        let mut native_member = proc(13, Some(10), "org.example.renderer", ProcCategory::App);
        native_member.app_group = app.app_group.clone();
        native_member.desktop_role = Some(tm_core::classify::DesktopRoleEvidence::App);

        let processes = [&app, &background, &unknown, &native_member];
        let grouping = derive_display_groups(&processes);

        assert_eq!(grouping.category.get(&10), Some(&ProcCategory::App));
        assert_eq!(
            grouping.category.get(&11),
            Some(&ProcCategory::Background),
            "authoritative background.slice evidence must survive App descent"
        );
        assert_eq!(
            grouping.category.get(&12),
            Some(&ProcCategory::Unknown),
            "authoritative Unknown evidence must survive App descent"
        );
        assert_eq!(
            grouping.category.get(&13),
            Some(&ProcCategory::App),
            "native app-family members are not fabricated descendants"
        );
        assert!(grouping.app_roots.contains(&10));
    }

    #[test]
    fn linux_authoritative_background_is_not_repromoted_by_unix_name() {
        let mut app = proc(10, None, "org.example.Editor", ProcCategory::App);
        app.has_window = true;
        let mut user_systemd = proc(11, None, "systemd", ProcCategory::Background);
        user_systemd.desktop_role = Some(tm_core::classify::DesktopRoleEvidence::Background);
        let mut user_dbus = proc(12, None, "dbus-daemon", ProcCategory::Background);
        user_dbus.desktop_role = Some(tm_core::classify::DesktopRoleEvidence::Background);

        let processes = [&app, &user_systemd, &user_dbus];
        let grouping = derive_display_groups(&processes);

        assert_eq!(grouping.category.get(&11), Some(&ProcCategory::Background));
        assert_eq!(grouping.category.get(&12), Some(&ProcCategory::Background));
    }

    #[test]
    fn parented_legacy_core_names_are_not_repromoted_into_an_app() {
        let mut app = proc(10, None, "org.example.Editor", ProcCategory::App);
        app.has_window = true;
        let legacy_dbus = proc(11, Some(10), "dbus-daemon", ProcCategory::Background);
        let legacy_systemd = proc(12, Some(10), "systemd", ProcCategory::Background);

        let processes = [&app, &legacy_dbus, &legacy_systemd];
        let grouping = derive_display_groups(&processes);

        for (pid, name) in [(11, "dbus-daemon"), (12, "systemd")] {
            assert_eq!(
                grouping.category.get(&pid),
                Some(&ProcCategory::Background),
                "tree boundary name {name} must not overwrite the legacy collector category"
            );
        }
    }

    #[test]
    fn shell_launched_gui_is_not_folded_into_terminal_group() {
        let terminal = proc(10, None, "WindowsTerminal.exe", ProcCategory::App);
        let mut shell = proc(11, Some(10), "powershell.exe", ProcCategory::App);
        // Real shells idle below the promotion threshold; keep the fixture
        // faithful to that so the shell stays folded into the terminal group.
        shell.cpu_pct = Some(0.0);
        let mut notepad = proc(12, Some(11), "notepad.exe", ProcCategory::App);
        notepad.has_window = true;
        let rows = build_display_rows(
            &snap_of(vec![terminal, shell, notepad]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let app_total = rows
            .iter()
            .find_map(|r| match r {
                DisplayRow::GroupHeader(0, n) => Some(*n),
                _ => None,
            })
            .unwrap();
        assert_eq!(app_total, 2);
        let app_rows: Vec<&RowData> = rows
            .iter()
            .skip_while(|r| !matches!(r, DisplayRow::GroupHeader(0, _)))
            .skip(1)
            .take_while(|r| !matches!(r, DisplayRow::GroupHeader(..)))
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d),
                _ => None,
            })
            .collect();
        assert_eq!(app_rows.len(), 2);
        assert!(app_rows.iter().all(|r| r.depth == 0));
        assert_eq!(
            app_rows.iter().find(|r| r.pid == 10).unwrap().name,
            "WindowsTerminal.exe [2]"
        );
        assert_eq!(
            app_rows.iter().find(|r| r.pid == 12).unwrap().name,
            "notepad.exe"
        );
    }

    #[test]
    fn process_tree_supports_three_plus_levels() {
        let mut snap_procs = vec![
            proc(1, None, "root", ProcCategory::App),
            proc(2, Some(1), "child", ProcCategory::App),
            proc(3, Some(2), "grandchild", ProcCategory::App),
            proc(4, Some(3), "great", ProcCategory::App),
        ];
        for p in &mut snap_procs {
            p.cpu_pct = Some(0.0);
        }
        let snap = snap_of(snap_procs);
        let mut expanded = HashSet::new();
        expanded.extend([1u32, 2u32, 3u32]);
        let groups = [false; 3];
        let rows = build_display_rows(&snap, "", 0, true, &expanded, &groups);
        let depths: Vec<usize> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d.depth),
                _ => None,
            })
            .collect();
        assert_eq!(depths, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn process_tree_cycle_terminates_and_remains_visible() {
        let snap = snap_of(vec![
            proc(1, Some(2), "a", ProcCategory::Background),
            proc(2, Some(1), "b", ProcCategory::Background),
        ]);
        let mut expanded = HashSet::new();
        expanded.insert(1u32);
        expanded.insert(2u32);
        let groups = [false; 3];
        let rows = build_display_rows(&snap, "", 0, true, &expanded, &groups);
        let procs: Vec<u32> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d.pid),
                _ => None,
            })
            .collect();
        assert_eq!(procs.len(), 2);
        assert_eq!(
            procs.len(),
            procs.iter().collect::<std::collections::HashSet<_>>().len()
        );
    }

    #[test]
    fn grouped_label_counts_entire_subtree() {
        let mut snap_procs = vec![
            proc(1, None, "Brave", ProcCategory::App),
            proc(2, Some(1), "Child", ProcCategory::App),
            proc(3, Some(2), "GC", ProcCategory::App),
            proc(4, Some(3), "GGC", ProcCategory::App),
        ];
        for p in &mut snap_procs {
            p.cpu_pct = Some(0.0);
        }
        let snap = snap_of(snap_procs);
        let groups = [false; 3];
        let collapsed = build_display_rows(&snap, "", 0, true, &HashSet::new(), &groups);
        let apps = rows_in_group(&collapsed, 0);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Brave [4]");
        assert!(apps[0].aggregate);

        let expanded = HashSet::from([1u32]);
        let open = build_display_rows(&snap, "", 0, true, &expanded, &groups);
        let apps = rows_in_group(&open, 0);
        assert_eq!(apps.len(), 5, "virtual group plus all four real processes");
        assert_eq!(apps[0].name, "Brave [4]");
        assert!(apps[0].aggregate);
        assert_eq!(
            (apps[1].pid, apps[1].depth, apps[1].aggregate),
            (1, 1, false)
        );
        assert_eq!((apps[2].pid, apps[2].depth), (2, 2));
        assert_eq!((apps[3].pid, apps[3].depth), (3, 3));
        assert_eq!((apps[4].pid, apps[4].depth), (4, 4));
    }

    #[test]
    fn app_group_aggregate_is_separate_from_the_real_root_values() {
        let mut root = proc(1, None, "app.exe", ProcCategory::App);
        root.has_window = true;
        root.cpu_pct = Some(1.0);
        root.mem_bytes = 100;
        let mut child = proc(2, Some(1), "app.exe", ProcCategory::App);
        child.cpu_pct = Some(2.0);
        child.mem_bytes = 200;
        // Snapshot order is arbitrary: a child may precede its parent.
        let snap = snap_of(vec![child, root]);

        let collapsed = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let apps = rows_in_group(&collapsed, 0);
        assert_eq!(apps.len(), 1);
        assert!(apps[0].aggregate);
        assert_eq!(apps[0].values[0], 3.0);
        assert_eq!(apps[0].values[1], 300.0);

        let open = build_display_rows(&snap, "", 0, true, &HashSet::from([1]), &[false; 3]);
        let apps = rows_in_group(&open, 0);
        assert_eq!(apps.len(), 3);
        assert!(apps[0].aggregate);
        assert_eq!(apps[0].values[0], 3.0);
        assert_eq!(
            (apps[1].pid, apps[1].values[0], apps[1].values[1]),
            (1, 1.0, 100.0)
        );
        assert_eq!(
            (apps[2].pid, apps[2].values[0], apps[2].values[1]),
            (2, 2.0, 200.0)
        );
    }

    /// A family row's GPU is its busiest engine across every member down the
    /// tree, like the machine total, and a GPU sort orders rows by exactly
    /// the values they show. Summing put a family whose members kept two
    /// different engines busy above the machine total, and the sort used a
    /// separate sum over the whole display subtree.
    /// A family's Disk active time is its busiest disk across the members,
    /// like the header: two members each keeping their own disk 60 % busy
    /// read 120 % summed.
    #[test]
    fn family_disk_active_is_the_busiest_disk() {
        use tm_core::model::DiskActiveShare;
        let on = |pid, ppid, disk, active_pct| {
            let mut p = proc(pid, ppid, "backup.exe", ProcCategory::App);
            p.disk_active_pct = Some(active_pct);
            p.disk_active_by_disk = vec![DiskActiveShare { disk, active_pct }];
            p
        };
        let snap = snap_of(vec![
            on(1, None, 0, 60.0),
            on(2, Some(1), 1, 60.0),
            on(3, Some(1), 0, 10.0),
        ]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let apps = rows_in_group(&rows, 0);
        assert_eq!(apps.len(), 1);
        assert!(apps[0].aggregate);
        assert_eq!(apps[0].values[DISK_ACT_VALUE], 70.0);
    }

    #[test]
    fn family_gpu_is_the_busiest_engine_and_sorts_as_shown() {
        use tm_core::model::GpuEngineShare;
        let share = |engine, util_pct| GpuEngineShare {
            adapter: 0,
            engine,
            util_pct,
        };
        let mut game = proc(1, None, "game.exe", ProcCategory::App);
        game.gpu_util_pct = Some(80.0);
        game.gpu_engines = vec![share(0, 80.0)];
        let mut helper = proc(2, Some(1), "game.exe", ProcCategory::App);
        helper.gpu_util_pct = Some(50.0);
        helper.gpu_engines = vec![share(1, 50.0)];
        let mut grandchild = proc(3, Some(2), "game.exe", ProcCategory::App);
        grandchild.gpu_util_pct = Some(5.0);
        grandchild.gpu_engines = vec![share(0, 5.0)];
        let mut player = proc(4, None, "player.exe", ProcCategory::App);
        player.gpu_util_pct = Some(90.0);
        player.gpu_engines = vec![share(2, 90.0)];
        let snap = snap_of(vec![game, helper, grandchild, player]);

        let rows = build_display_rows(
            &snap,
            "",
            FIXED_COLS + GPU_VALUE,
            false,
            &HashSet::new(),
            &[false; 3],
        );
        let shown: Vec<(u32, f64, f64)> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Process(row) => Some((row.pid, row.values[GPU_VALUE], row.values[0])),
                _ => None,
            })
            .collect();
        // CPU still sums: 1 + 2 + 3 %.
        assert_eq!(shown, vec![(4, 90.0, 4.0), (1, 85.0, 6.0)]);
    }

    /// A collapsed family row stands for its members, so one efficiency-mode
    /// descendant must light the leaf on the head row — that is where native
    /// Task Manager shows it for a browser.
    #[test]
    fn efficiency_mode_rolls_up_to_the_group_row() {
        let mut root = proc(1, None, "brave.exe", ProcCategory::App);
        root.has_window = true;
        let mut renderer = proc(2, Some(1), "brave.exe", ProcCategory::App);
        renderer.power_throttled = Some(true);
        let quiet = proc(3, Some(1), "brave.exe", ProcCategory::App);
        let snap = snap_of(vec![root, renderer, quiet]);
        let all: Vec<&ProcessEntry> = snap.processes.iter().collect();
        let grouping = derive_display_groups(&all);
        let children = display_children_map(
            &all,
            &grouping.category,
            &grouping.app_roots,
            &grouping.app_group_parent,
        );
        let st = subtree_rollups(&all, &children);
        assert!(st.efficiency(1), "head inherits its renderer's leaf");
        assert!(st.efficiency(2));
        assert!(!st.efficiency(3), "an untouched sibling stays plain");

        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let head = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 1 => Some(row),
                _ => None,
            })
            .expect("head row");
        assert!(head.power_throttled, "collapsed app row shows the leaf");
    }

    #[test]
    fn suspended_status_rolls_up_to_the_group_row() {
        let mut root = proc(1, None, "brave.exe", ProcCategory::App);
        root.has_window = true;
        let mut renderer = proc(2, Some(1), "brave.exe", ProcCategory::App);
        renderer.status = ProcStatus::Suspended;
        let quiet = proc(3, Some(1), "brave.exe", ProcCategory::App);
        let snap = snap_of(vec![root, renderer, quiet]);
        let all: Vec<&ProcessEntry> = snap.processes.iter().collect();
        let grouping = derive_display_groups(&all);
        let children = display_children_map(
            &all,
            &grouping.category,
            &grouping.app_roots,
            &grouping.app_group_parent,
        );
        let st = subtree_rollups(&all, &children);
        assert_eq!(
            st.status(1),
            ProcStatus::Suspended,
            "head inherits its renderer's suspended status"
        );
        assert_eq!(st.status(2), ProcStatus::Suspended);
        assert_eq!(
            st.status(3),
            ProcStatus::Running,
            "an untouched sibling stays running"
        );

        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let head = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 1 => Some(row),
                _ => None,
            })
            .expect("head row");
        assert_eq!(
            head.status,
            ProcStatus::Suspended,
            "collapsed app row shows suspended status"
        );
    }

    #[test]
    fn suspended_status_rolls_up_to_background_family() {
        let mut p1 = proc(10, Some(1), "worker.exe", ProcCategory::Background);
        p1.status = ProcStatus::Running;
        let mut p2 = proc(11, Some(1), "worker.exe", ProcCategory::Background);
        p2.status = ProcStatus::Suspended;
        let snap = snap_of(vec![p1, p2]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let head = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 10 => Some(row),
                _ => None,
            })
            .expect("family head row");
        assert_eq!(
            head.status,
            ProcStatus::Suspended,
            "collapsed family head shows suspended status"
        );
    }

    #[test]
    fn recycled_parent_pid_does_not_group_older_process_into_collapsed_termination_targets() {
        // Recycled PID 10 started AFTER older worker processes (PIDs 20, 21) whose
        // recorded PPID happened to be 10. Neither tree parenting nor family
        // sibling grouping may attach the older workers to that younger process.
        let base_ticks = 1_700_000_000i64 * tm_core::model::HIGH_RES_TICKS_PER_SECOND;
        let mut younger_recycled_parent = proc(10, None, "unrelated.exe", ProcCategory::Background);
        younger_recycled_parent.start_epoch_s = Some(base_ticks + 500_000);

        let mut worker_a = proc(20, Some(10), "worker.exe", ProcCategory::Background);
        worker_a.start_epoch_s = Some(base_ticks + 100_000);
        let mut worker_b = proc(21, Some(10), "worker.exe", ProcCategory::Background);
        worker_b.start_epoch_s = Some(base_ticks + 100_000);

        let all = [&younger_recycled_parent, &worker_a, &worker_b];
        let grouping = derive_display_groups(&all);
        let children = display_children_map(
            &all,
            &grouping.category,
            &grouping.app_roots,
            &grouping.app_group_parent,
        );
        assert!(
            !children.contains_key(&10),
            "display_children_map must reject a younger recycled parent PID"
        );

        let snap = snap_of(vec![younger_recycled_parent.clone(), worker_a, worker_b]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let worker_rows: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Process(r) if r.pid == 20 || r.pid == 21 => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(
            worker_rows.len(),
            2,
            "both workers stay ungrouped singletons"
        );
        for row in worker_rows {
            assert_eq!(
                row.termination_targets.len(),
                1,
                "recycled parent PID must not collapse multiple workers into shared termination_targets"
            );
            assert_eq!(row.termination_targets[0].pid, row.pid);
        }

        // Control: when PID 10 started BEFORE worker_c in the same category,
        // tree parenting works as expected.
        let mut older_real_parent = younger_recycled_parent;
        older_real_parent.start_epoch_s = Some(base_ticks + 50_000);
        let mut worker_c = proc(22, Some(10), "worker.exe", ProcCategory::Background);
        worker_c.start_epoch_s = Some(base_ticks + 100_000);
        let control_all = [&older_real_parent, &worker_c];
        let control_grouping = derive_display_groups(&control_all);
        let control_children = display_children_map(
            &control_all,
            &control_grouping.category,
            &control_grouping.app_roots,
            &control_grouping.app_group_parent,
        );
        assert_eq!(
            control_children.get(&10).map(Vec::len),
            Some(1),
            "older parent in same category must still group its child"
        );
    }

    #[test]
    fn heat_normalizes_per_column_across_the_whole_model() {
        let mut heavy = proc(10, None, "heavy.exe", ProcCategory::Background);
        heavy.cpu_pct = Some(90.0);
        heavy.mem_bytes = 800_000_000;
        let mut light = proc(11, None, "light.exe", ProcCategory::Background);
        light.cpu_pct = Some(9.0);
        light.mem_bytes = 400_000_000;
        let mut zero = proc(12, None, "zero.exe", ProcCategory::Background);
        zero.cpu_pct = Some(0.0);
        zero.mem_bytes = 100;

        let groups = [false; 3];
        let empty = HashSet::new();
        let rows = build_display_rows(
            &snap_of(vec![heavy, light, zero]),
            "",
            0,
            true,
            &empty,
            &groups,
        );
        let heat: Vec<[f32; VALUE_COLS]> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d.heat),
                _ => None,
            })
            .collect();
        assert_eq!(
            heat.iter().filter(|h| h[0] >= 1.0 - f32::EPSILON).count(),
            1
        );
        assert_eq!(
            heat.iter().filter(|h| h[1] >= 1.0 - f32::EPSILON).count(),
            1
        );
        assert!(heat[0][0] > heat[1][0]);
        assert!(heat[1][0] > heat[2][0] || heat[2][0] == 0.0);
    }

    /// The counterpart to `missing_network_renders_unavailable_not_zero`:
    /// once the ETW trace supplies rates they must reach the Network column
    /// as a real value, and a family row must sum its members.
    #[test]
    fn measured_network_reaches_the_column_and_aggregates() {
        let mut root = proc(1, None, "svc.exe", ProcCategory::Background);
        root.net_recv_bps = Some(1_000.0);
        root.net_sent_bps = Some(250.0);
        let mut child = proc(2, Some(1), "svc.exe", ProcCategory::Background);
        child.net_recv_bps = Some(500.0);
        child.net_sent_bps = Some(0.0);
        let snap = snap_of(vec![root, child]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let head = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 1 => Some(row.clone()),
                _ => None,
            })
            .expect("family head row");
        assert!(head.net_available, "a measured rate is not 'unavailable'");
        // 1000 + 250 (own) + 500 + 0 (child) bytes/s over the family.
        assert!((head.values[3] - 1_750.0).abs() < f64::EPSILON);
        // ...and the column renders a byte rate, not the unavailable dash.
        let rendered = format::format_process_net_rate(head.values[3]);
        assert!(
            rendered.ends_with("KB/s") && rendered != "0 KB/s",
            "{rendered}"
        );
        // A zero rate is a MEASUREMENT, so it still counts as available.
        let mut quiet = proc(3, None, "quiet.exe", ProcCategory::Background);
        quiet.net_recv_bps = Some(0.0);
        quiet.net_sent_bps = Some(0.0);
        let rows = build_display_rows(
            &snap_of(vec![quiet]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let row = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) => Some(row.clone()),
                _ => None,
            })
            .unwrap();
        assert!(row.net_available, "measured zero must not read as unknown");
    }

    #[test]
    fn missing_network_renders_unavailable_not_zero() {
        let mut p = proc(9, None, "no-net", ProcCategory::Background);
        p.net_recv_bps = None;
        p.net_sent_bps = None;
        let snap = snap_of(vec![p]);
        let empty = HashSet::new();
        let groups = [false; 3];
        let rows = build_display_rows(&snap, "", 0, true, &empty, &groups);
        let d = rows
            .iter()
            .find_map(|r| match r {
                DisplayRow::Process(d) => Some(d.clone()),
                _ => None,
            })
            .unwrap();
        assert!(!d.net_available);
        assert_eq!(d.heat[3], 0.0);
        assert_eq!(
            if d.net_available {
                format::format_process_net_rate(d.values[NET_VALUE])
            } else {
                "—".to_string()
            },
            "—"
        );
    }

    /// A CPU share nobody measured must read "—" in the CPU column, never
    /// "0 %": Linux reports no share for the first window and for a process it
    /// has seen only once, and a fabricated zero claims an idle process.
    #[test]
    fn missing_cpu_share_renders_unavailable_not_zero() {
        let mut unmeasured = proc(9, None, "new.exe", ProcCategory::Background);
        unmeasured.cpu_pct = None;
        let d = single_row(snap_of(vec![unmeasured]));
        assert!(!d.cpu_available);
        assert_eq!(d.heat[CPU_VALUE], 0.0);
        assert_eq!(value_text(&d, CPU_VALUE), "—");

        // A measured zero IS a measurement and still prints as one.
        let mut idle = proc(10, None, "idle.exe", ProcCategory::Background);
        idle.cpu_pct = Some(0.0);
        let d = single_row(snap_of(vec![idle]));
        assert!(d.cpu_available, "a measured idle process is not unknown");
        assert_eq!(value_text(&d, CPU_VALUE), format::format_pct_cell(0.0));
    }

    /// The Memory cell holds one of two measurements on Linux: the private
    /// working set, or — where the backend could not read it — the process'
    /// resident memory. The row has to know which, or the cell's note would
    /// contradict its own number.
    #[test]
    fn the_memory_cell_knows_when_it_shows_the_rss_fallback() {
        let mut measured = proc(9, None, "reader", ProcCategory::Background);
        measured.mem_bytes = 4_096;
        measured.private_working_set_bytes = Some(4_096);
        measured.working_set_bytes = Some(4_096);
        let d = single_row(snap_of(vec![measured]));
        assert!(!d.mem_rss, "a measured private working set is not RSS");

        // The backend could not read smaps_rollup and published RSS instead.
        let mut fallback = proc(10, None, "denied", ProcCategory::Background);
        fallback.mem_bytes = 8_192;
        fallback.working_set_bytes = Some(8_192);
        let d = single_row(snap_of(vec![fallback]));
        let on_linux = cfg!(target_os = "linux");
        assert_eq!(d.mem_rss, on_linux, "the fallback is Linux's");
    }

    /// A group row is as measurable as the members that reported: one measured
    /// member makes the (lower-bound) sum a real value, and a group nobody
    /// measured stays unknown instead of totalling a fake zero.
    #[test]
    fn a_group_cpu_share_is_known_only_if_a_member_reported_one() {
        let mut root = proc(1, None, "worker.exe", ProcCategory::Background);
        root.cpu_pct = None;
        let mut child = proc(2, Some(1), "worker.exe", ProcCategory::Background);
        child.cpu_pct = Some(4.0);
        let rows = build_display_rows(
            &snap_of(vec![root, child]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let head = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) if row.pid == 1 => Some(row.clone()),
                _ => None,
            })
            .expect("family head row");
        assert!(head.cpu_available);
        assert_eq!(head.values[CPU_VALUE], 4.0);

        let mut lonely = proc(3, None, "quiet.exe", ProcCategory::Background);
        lonely.cpu_pct = None;
        let d = single_row(snap_of(vec![lonely]));
        assert!(!d.cpu_available);
        assert_eq!(value_text(&d, CPU_VALUE), "—");
    }

    /// The first row `build_display_rows` emits for a one-process snapshot.
    fn single_row(snap: Snapshot) -> RowData {
        build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3])
            .into_iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) => Some(row),
                _ => None,
            })
            .expect("a process row")
    }

    /// The whole point of the Disk active time column: it must come from the
    /// measured share, NOT from the I/O byte counters next to it. A process
    /// reading a cached file all day tops the Disk column while causing no
    /// disk activity at all.
    #[test]
    fn disk_activity_is_independent_of_the_io_byte_counters() {
        let mut cached = proc(11, None, "cache-reader", ProcCategory::Background);
        cached.disk_read_bps = 500.0 * 1024.0 * 1024.0;
        cached.disk_active_pct = Some(0.0);
        let mut pager = proc(12, None, "page-thrasher", ProcCategory::Background);
        pager.disk_read_bps = 0.0;
        pager.disk_write_bps = 0.0;
        pager.disk_active_pct = Some(93.0);

        let rows = build_display_rows(
            &snap_of(vec![cached, pager]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let by_pid: HashMap<u32, RowData> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Process(row) => Some((row.pid, row.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(by_pid[&11].values[DISK_ACT_VALUE], 0.0);
        assert_eq!(by_pid[&12].values[DISK_ACT_VALUE], 93.0);
        // ...and the heat band marks the process that is really busy.
        assert!(by_pid[&12].heat[DISK_ACT_VALUE] > by_pid[&11].heat[DISK_ACT_VALUE]);
        assert!(
            by_pid[&11].heat[2] > by_pid[&12].heat[2],
            "Disk column unchanged"
        );
    }

    /// Without the ETW session the column is unknown, and unknown must render
    /// as "—" with no heat — never as a zero that reads like a measurement.
    #[test]
    fn missing_disk_activity_renders_unavailable_not_zero() {
        let mut p = proc(9, None, "no-disk-trace", ProcCategory::Background);
        p.disk_active_pct = None;
        let mut q = proc(10, None, "busy", ProcCategory::Background);
        q.disk_active_pct = None;
        q.disk_read_bps = 1.0;
        let rows = build_display_rows(
            &snap_of(vec![p, q]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        for row in &rows {
            let DisplayRow::Process(d) = row else {
                continue;
            };
            assert!(!d.disk_available);
            assert_eq!(d.heat[DISK_ACT_VALUE], 0.0);
        }
        // A measured zero is a different answer and stays available.
        let mut measured = proc(11, None, "idle", ProcCategory::Background);
        measured.disk_active_pct = Some(0.0);
        let rows = build_display_rows(
            &snap_of(vec![measured]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let d = rows
            .iter()
            .find_map(|row| match row {
                DisplayRow::Process(row) => Some(row.clone()),
                _ => None,
            })
            .unwrap();
        assert!(d.disk_available, "measured zero must not read as unknown");
    }

    /// Every numeric column needs a header total, or the newest column shows a
    /// blank where "6 %" / "43 %" sit next to it. `Aggregates::strings` is
    /// positional, so a column added without extending it is silently empty.
    #[test]
    fn every_numeric_column_has_a_header_total() {
        let default_order: Vec<usize> = (0..VALUE_COLS).collect();
        // Every optional column on: none of them may join the numeric block,
        // whose header totals are positional.
        let numeric = columns(&default_order, &INFO_COLUMNS)
            .iter()
            .filter(|c| c.numeric)
            .count();
        assert_eq!(numeric, VALUE_COLS, "value columns and table columns drift");
        let snap = snap_of(vec![proc(1, None, "a", ProcCategory::Background)]);
        let aggs = Aggregates::from_snapshot(&snap).strings();
        assert!(
            aggs.len() >= numeric,
            "{numeric} numeric columns but only {} header totals",
            aggs.len()
        );
        for (i, agg) in aggs.iter().take(numeric).enumerate() {
            assert!(!agg.is_empty(), "column {i} has no header total");
        }
    }

    /// The GPU column is unknown until the PDH group is collecting. Unknown
    /// renders "—" with no heat; a zero would claim the process used no GPU.
    #[test]
    fn missing_gpu_renders_unavailable_not_zero() {
        let mut unknown = proc(9, None, "no-gpu-counters", ProcCategory::Background);
        unknown.gpu_util_pct = None;
        let mut busy = proc(10, None, "renderer", ProcCategory::Background);
        busy.gpu_util_pct = Some(64.0);
        let rows = build_display_rows(
            &snap_of(vec![unknown, busy]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let by_pid: HashMap<u32, RowData> = rows
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Process(row) => Some((row.pid, row.clone())),
                _ => None,
            })
            .collect();
        assert!(!by_pid[&9].gpu_available);
        assert_eq!(by_pid[&9].heat[GPU_VALUE], 0.0);
        assert!(by_pid[&10].gpu_available);
        assert_eq!(by_pid[&10].values[GPU_VALUE], 64.0);
        assert!(by_pid[&10].heat[GPU_VALUE] > 0.0);
    }

    /// Sort cells for a row that measured everything, with `value` in one
    /// column and zeros elsewhere.
    fn every_column_measured(li: usize, value: f64) -> CellValues {
        let mut cells = CellValues {
            display: [0.0; VALUE_COLS],
            known: [true; VALUE_COLS],
        };
        cells.display[li] = value;
        cells
    }

    /// A dash is not a zero: an unmeasured cell ranks strictly below a
    /// measured 0.0, and equal cells keep the deterministic pid order — the
    /// rule the Users tab rollups already apply to these columns.
    ///
    /// Each half pairs a dash with a measured zero whose pid orders the other
    /// way, and seeds the rows in the order the assertion has to reverse. A
    /// comparator that merely tied (falling through to the pid tie-break)
    /// therefore cannot pass either half.
    #[test]
    fn unmeasured_cells_sort_below_a_measured_zero() {
        let mut idle = ProcessEntry::new(4, "idle.exe");
        idle.cpu_pct = Some(0.0);
        let mut fresh = ProcessEntry::new(1, "fresh.exe");
        fresh.cpu_pct = None;
        assert_eq!(own_cells(&idle).key(CPU_VALUE), Some(0.0));
        assert_eq!(own_cells(&fresh).key(CPU_VALUE), None);

        // Highest first: the measured 0.0 % outranks the dash even though the
        // dash owns the lower pid here.
        let cells = HashMap::from([(idle.pid, own_cells(&idle)), (fresh.pid, own_cells(&fresh))]);
        let mut rows = vec![&fresh, &idle];
        sort_entries(&mut rows, FIXED_COLS + CPU_VALUE, false, &cells);
        assert_eq!(
            rows.iter().map(|p| p.pid).collect::<Vec<_>>(),
            vec![idle.pid, fresh.pid]
        );

        // Lowest first puts the dash FIRST: the rank is what is pinned, not a
        // screen position. This time the dash owns the higher pid.
        let mut dashed_high = ProcessEntry::new(9, "dashed-high.exe");
        dashed_high.cpu_pct = None;
        let mut idle_low = ProcessEntry::new(4, "idle-low.exe");
        idle_low.cpu_pct = Some(0.0);
        let cells = HashMap::from([
            (dashed_high.pid, own_cells(&dashed_high)),
            (idle_low.pid, own_cells(&idle_low)),
        ]);
        let mut rows = vec![&idle_low, &dashed_high];
        sort_entries(&mut rows, FIXED_COLS + CPU_VALUE, true, &cells);
        assert_eq!(
            rows.iter().map(|p| p.pid).collect::<Vec<_>>(),
            vec![dashed_high.pid, idle_low.pid]
        );

        // Two measured zeros are ordered by pid whatever the emission order
        // was, so a hash-map walk cannot reshuffle them between samples.
        let mut later = ProcessEntry::new(9, "later.exe");
        later.cpu_pct = Some(0.0);
        let mut earlier = ProcessEntry::new(3, "earlier.exe");
        earlier.cpu_pct = Some(0.0);
        let cells = HashMap::from([
            (later.pid, own_cells(&later)),
            (earlier.pid, own_cells(&earlier)),
        ]);
        let mut rows = vec![&later, &earlier];
        sort_entries(&mut rows, FIXED_COLS + CPU_VALUE, false, &cells);
        assert_eq!(
            rows.iter().map(|p| p.pid).collect::<Vec<_>>(),
            vec![earlier.pid, later.pid]
        );
    }

    /// Every value column must sort by ITS value. The old hand-written match
    /// stopped at column 5, so Disk active time and GPU fell through to the
    /// name comparison and the click looked like it did nothing.
    #[test]
    fn every_value_column_sorts_by_its_own_value() {
        for (li, column) in VALUE_COLUMNS.iter().enumerate() {
            let mut low = ProcessEntry::new(1, "zzz-low.exe");
            let mut high = ProcessEntry::new(2, "aaa-high.exe");
            // Names are deliberately reversed: a column that falls back to
            // the name comparison produces the opposite order.
            let cells = HashMap::from([
                (low.pid, every_column_measured(li, 1.0)),
                (high.pid, every_column_measured(li, 9.0)),
            ]);
            low.cpu_pct = Some(0.0);
            high.cpu_pct = Some(0.0);
            let mut rows = vec![&low, &high];
            sort_entries(&mut rows, FIXED_COLS + li, false, &cells);
            assert_eq!(
                rows[0].pid, high.pid,
                "column {li} ({}) did not sort by its own value",
                column.id
            );
        }
    }

    #[test]
    fn optional_columns_sit_before_the_values_without_renumbering_them() {
        let mut state = State::new();
        state.sort_col = FIXED_COLS + CPU_VALUE;
        state.ascending = false;
        state.set_info_visible(InfoColumn::CommandLine, true);
        state.set_info_visible(InfoColumn::Pid, true);
        // Catalogue order, whatever order they were turned on in.
        assert_eq!(state.info_cols, [InfoColumn::Pid, InfoColumn::CommandLine]);
        let cols = columns(&state.value_order, &state.info_cols);
        let ids: Vec<&str> = cols.iter().map(|col| col.id).collect();
        assert_eq!(
            ids[..5],
            ["name", "status", "pid", "cmdline", "cpu"],
            "{ids:?}"
        );
        // The value sort keeps meaning CPU and now shows two slots further.
        assert_eq!(state.sort_col, FIXED_COLS + CPU_VALUE);
        assert_eq!(state.display_col(state.sort_col), FIXED_COLS + 2);
        for (display, col) in cols.iter().enumerate() {
            let logical = state.logical_col(display);
            assert_eq!(state.display_col(logical), display, "slot {display}");
            assert_eq!(column_ids()[logical], col.id, "slot {display}");
        }
        // A value drag is translated past the optional columns, and a drop
        // onto them is refused.
        assert!(state.move_column(FIXED_COLS + 2 + GPU_VALUE, FIXED_COLS + 2));
        assert_eq!(state.value_order[0], GPU_VALUE);
        assert!(!state.move_column(FIXED_COLS + 2, FIXED_COLS));
        // Hiding the sorted optional column falls back to Name.
        state.sort_col = InfoColumn::Pid.logical();
        state.set_info_visible(InfoColumn::Pid, false);
        assert_eq!((state.sort_col, state.ascending), (0, true));
        // Visibility round-trips through the settings shape.
        let saved = state.saved_visibility();
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["cmdline"]);
        let mut restored = State::new();
        restored.sort_col = InfoColumn::Type.logical();
        restored.apply_saved_visibility(&saved);
        assert_eq!(restored.info_cols, [InfoColumn::CommandLine]);
        assert_eq!(restored.sort_col, 0, "a sort on a hidden column is dropped");
    }

    #[test]
    fn optional_column_cells_and_sort_keep_the_sections() {
        let parent = proc(1, None, "svchost.exe", ProcCategory::System);
        let mut b = proc(30, Some(1), "beta.exe", ProcCategory::Background);
        b.company = Some("Zeta Corp".into());
        b.command_line = Some("beta.exe --serve".into());
        let mut a = proc(40, Some(1), "alpha.exe", ProcCategory::Background);
        a.company = Some("Acme".into());
        let mut helper_1 = proc(41, Some(40), "alpha.exe", ProcCategory::Background);
        helper_1.company = Some("Acme".into());
        let snap = snap_of(vec![parent, b, a, helper_1]);
        let sort = InfoColumn::Publisher.logical();
        let rows = build_display_rows(&snap, "", sort, true, &HashSet::new(), &[false; 4]);
        assert!(
            rows.iter()
                .any(|row| matches!(row, DisplayRow::GroupHeader(1, _))),
            "a text sort keeps the sections: {rows:?}"
        );
        let shown = process_rows(&rows);
        let background: Vec<u32> = shown
            .iter()
            .filter(|row| row.category == ProcCategory::Background && row.depth == 0)
            .map(|row| row.pid)
            .collect();
        assert_eq!(background, [40, 30], "Acme before Zeta Corp");
        let group = shown.iter().find(|row| row.pid == 40).unwrap();
        assert!(group.aggregate, "alpha.exe and its helper are one row");
        // A group row names no single process.
        assert_eq!(InfoColumn::Pid.text(group), "");
        assert_eq!(InfoColumn::CommandLine.text(group), "");
        assert_eq!(InfoColumn::Publisher.text(group), "Acme");
        assert_eq!(
            InfoColumn::Type.text(group),
            category_label(ProcCategory::Background)
        );
        let own = shown.iter().find(|row| row.pid == 30).unwrap();
        assert_eq!(InfoColumn::Pid.text(own), "30");
        assert_eq!(InfoColumn::ProcessName.text(own), "beta.exe");
        assert_eq!(InfoColumn::CommandLine.text(own), "beta.exe --serve");
    }

    /// Dragging a column must not change what the table is sorted by, and the
    /// cells must follow the new order while `values`/`heat` stay logical.
    #[test]
    fn reordering_columns_moves_cells_but_not_the_sort() {
        let mut state = State::new();
        state.sort_col = FIXED_COLS + 2; // Disk
        let disk_display = state.display_col(state.sort_col);
        assert_eq!(disk_display, FIXED_COLS + 2);

        // Drag GPU (last) to sit directly before Disk.
        let gpu_display = state.display_col(FIXED_COLS + GPU_VALUE);
        assert!(state.move_column(gpu_display, FIXED_COLS + 2));
        assert_eq!(
            state.value_order,
            vec![0, 1, GPU_VALUE, 2, NET_VALUE, DISK_ACT_VALUE]
        );

        // The sort still means Disk, now one slot further right.
        assert_eq!(state.sort_col, FIXED_COLS + 2, "sort must stay logical");
        assert_eq!(state.display_col(state.sort_col), FIXED_COLS + 3);
        // ...and a click on that slot resolves back to Disk.
        assert_eq!(state.logical_col(FIXED_COLS + 3), FIXED_COLS + 2);

        // Column labels follow the drag.
        let cols = columns(&state.value_order, &[]);
        assert_eq!(cols[FIXED_COLS + 2].id, "gpu");
        assert_eq!(cols[FIXED_COLS + 3].id, "disk");

        // Cells are emitted in display order out of logical values.
        let mut gpu_hog = proc(7, None, "renderer", ProcCategory::Background);
        gpu_hog.gpu_util_pct = Some(64.0);
        let rows = build_display_rows(
            &snap_of(vec![gpu_hog]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let row = rows
            .iter()
            .find_map(|r| match r {
                DisplayRow::Process(d) => Some(d.clone()),
                _ => None,
            })
            .unwrap();
        let texts: Vec<String> = state
            .value_order
            .iter()
            .map(|&li| value_text(&row, li).into_owned())
            .collect();
        assert_eq!(texts[2], format::format_pct_cell(64.0), "GPU moved left");
    }

    /// A saved order is restored; ids the build no longer knows are dropped,
    /// and columns the saved file predates are appended rather than lost.
    #[test]
    fn a_saved_order_survives_added_and_removed_columns() {
        let mut state = State::new();
        state.apply_saved_order(&[
            "gpu".into(),
            "nonexistent".into(),
            "cpu".into(),
            "gpu".into(),
        ]);
        assert_eq!(state.value_order[0], GPU_VALUE);
        assert_eq!(state.value_order[1], 0);
        assert_eq!(
            state.value_order.len(),
            VALUE_COLS,
            "every column must still be present"
        );
        let mut seen = state.value_order.clone();
        seen.sort_unstable();
        assert_eq!(seen, (0..VALUE_COLS).collect::<Vec<_>>());

        // A round trip through the persisted form is stable.
        let saved = state.saved_order();
        let mut restored = State::new();
        restored.apply_saved_order(&saved);
        assert_eq!(restored.value_order, state.value_order);
    }

    /// Only the numeric block moves: the heat band is one contiguous span and
    /// the Name cell owns the chevron.
    #[test]
    fn the_pinned_columns_cannot_be_dragged_away() {
        let mut state = State::new();
        assert!(!state.move_column(0, FIXED_COLS + 1), "Name is pinned");
        assert!(!state.move_column(1, FIXED_COLS + 2), "Status is pinned");
        assert!(!state.move_column(FIXED_COLS, 0), "no value before Name");
        assert_eq!(state.value_order, (0..VALUE_COLS).collect::<Vec<_>>());
    }

    #[test]
    fn search_matches_pid_and_publisher() {
        let mut p = ProcessEntry::new(4242, "codestrings.exe");
        p.company = Some("ExampleCorp GmbH".into());
        let snap = snap_of(vec![p]);

        for q in ["4242", "examplecorp", "codestrings"] {
            let rows = build_display_rows(&snap, q, 0, true, &HashSet::new(), &[false; 3]);
            let n = rows
                .iter()
                .filter(|r| matches!(r, DisplayRow::Process(_)))
                .count();
            assert_eq!(n, 1, "query '{q}' must find the process");
        }
        let rows = build_display_rows(
            &snap_of(snap.processes.clone()),
            "zzz-not-there",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        assert!(rows.is_empty());
    }

    fn rows_in_group(rows: &[DisplayRow], gi: u8) -> Vec<&RowData> {
        rows.iter()
            .skip_while(|r| !matches!(r, DisplayRow::GroupHeader(g, _) if *g == gi))
            .skip(1)
            .take_while(|r| !matches!(r, DisplayRow::GroupHeader(..)))
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn background_same_image_family_collapses_into_expandable_group() {
        // Task Manager shows e.g. "Dropbox [7]": a connected family whose
        // members all share the image collapses into one expandable row with
        // the family aggregate.
        let mut main = proc(1, Some(99), "Dropbox.exe", ProcCategory::Background);
        main.cpu_pct = Some(1.0);
        let mut sub1 = proc(2, Some(1), "Dropbox.exe", ProcCategory::Background);
        sub1.cpu_pct = Some(2.0);
        let sub2 = proc(3, Some(1), "Dropbox.exe", ProcCategory::Background);
        let sub3 = proc(4, Some(2), "Dropbox.exe", ProcCategory::Background);
        let groups = [false; 3];
        let collapsed = build_display_rows(
            &snap_of(vec![main.clone(), sub1.clone(), sub2.clone(), sub3.clone()]),
            "",
            0,
            true,
            &HashSet::new(),
            &groups,
        );
        let bg = rows_in_group(&collapsed, 1);
        assert_eq!(bg.len(), 1, "family renders as one row");
        assert_eq!(bg[0].name, "Dropbox.exe [4]");
        assert_eq!(bg[0].values[0], 10.0, "family aggregate (1+2+3+4)");
        assert!(bg[0].children, "group row is expandable");

        let mut expanded = HashSet::new();
        expanded.insert(1u32);
        let open = build_display_rows(
            &snap_of(vec![main, sub1.clone(), sub2.clone(), sub3.clone()]),
            "",
            0,
            true,
            &expanded,
            &groups,
        );
        let bg_open = rows_in_group(&open, 1);
        assert_eq!(
            bg_open.len(),
            5,
            "virtual group row plus all four real members"
        );
        assert_eq!(bg_open[0].name, "Dropbox.exe [4]");
        assert!(bg_open[0].aggregate);
        assert_eq!(
            bg_open[1].pid, 1,
            "the concrete former head is the first child"
        );
        assert!(bg_open[1..].iter().all(|r| r.depth == 1 && !r.aggregate));
        assert!(bg_open[1..].iter().all(|r| !r.children));
    }

    /// One foreign helper used to reject the WHOLE family: a browser with
    /// twenty renderers and a single crash handler rendered as twenty-one
    /// flat rows. The renderers group; the crash handler stays its own row
    /// and is not counted twice.
    #[test]
    fn a_foreign_descendant_no_longer_breaks_up_the_family() {
        let mut main = proc(1, Some(99), "brave.exe", ProcCategory::Background);
        main.cpu_pct = Some(1.0);
        let mut renderer = proc(2, Some(1), "brave.exe", ProcCategory::Background);
        renderer.cpu_pct = Some(2.0);
        let mut renderer2 = proc(3, Some(1), "brave.exe", ProcCategory::Background);
        renderer2.cpu_pct = Some(3.0);
        let mut crash = proc(4, Some(1), "crashpad_handler.exe", ProcCategory::Background);
        crash.cpu_pct = Some(4.0);

        let rows = build_display_rows(
            &snap_of(vec![main, renderer, renderer2, crash]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 2, "one family row plus the foreign helper");
        assert_eq!(bg[0].name, "brave.exe [3]");
        assert_eq!(
            bg[0].values[0], 6.0,
            "1 + 2 + 3, the crash handler excluded"
        );
        assert_eq!(bg[1].name, "crashpad_handler.exe");
        assert!(!bg[1].children);
    }

    /// Siblings are connected only through a parent of a different image, so
    /// the family walk cannot see them — but eight `node.exe` started by one
    /// task runner are still eight copies of one program.
    #[test]
    fn repeat_runs_of_one_image_under_one_parent_group() {
        let mut runner = proc(1, Some(99), "taskrunner.exe", ProcCategory::Background);
        runner.cpu_pct = Some(0.5);
        let mut kids: Vec<ProcessEntry> = (2..=4)
            .map(|pid| {
                let mut k = proc(pid, Some(1), "node.exe", ProcCategory::Background);
                k.cpu_pct = Some(1.0);
                k
            })
            .collect();
        let mut all = vec![runner];
        all.append(&mut kids);

        let rows = build_display_rows(&snap_of(all), "", 0, true, &HashSet::new(), &[false; 3]);
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 2, "the runner plus one grouped run");
        let run = bg
            .iter()
            .find(|r| r.name.starts_with("node.exe"))
            .expect("run row");
        assert_eq!(run.name, "node.exe [3]");
        assert_eq!(run.pid, 2, "the lowest pid heads the run, so it is stable");
        assert!(run.children);
        assert_eq!(run.values[0], 3.0);
    }

    /// The same image under DIFFERENT parents is not a run: those are
    /// unrelated invocations and Task Manager keeps them apart.
    #[test]
    fn identical_images_under_different_parents_do_not_group() {
        let a = proc(1, Some(90), "helper.exe", ProcCategory::Background);
        let b = proc(2, Some(91), "helper.exe", ProcCategory::Background);
        let rows = build_display_rows(
            &snap_of(vec![a, b]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 2);
        assert!(bg.iter().all(|r| !r.children));
    }

    #[test]
    fn windows_service_hosts_fold_into_one_expandable_sibling_run() {
        let services = proc(1, Some(90), "services.exe", ProcCategory::System);
        let hosts: Vec<ProcessEntry> = (2..=5)
            .map(|pid| {
                let mut host = proc(pid, Some(1), "svchost.exe", ProcCategory::System);
                host.cpu_pct = Some(0.1);
                host.company = Some("Microsoft Corporation".into());
                host.service_name = Some(format!("Service {pid}"));
                host
            })
            .collect();
        let mut all = vec![services];
        all.extend(hosts);
        all[0].company = Some("Microsoft Corporation".into());
        let snap = snap_of(all);

        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 3]);
        let sys = rows_in_group(&rows, 2);
        assert_eq!(
            sys.len(),
            2,
            "services.exe plus one service-host group: {sys:?}"
        );
        let hosts = sys
            .iter()
            .find(|row| row.pid == 2)
            .expect("lowest-pid svchost heads the sibling run");
        assert_eq!(hosts.name, format!("{} [4]", i18n::tr(K::ServiceHost)));
        assert!(hosts.children);
        assert!((hosts.values[0] - 0.4).abs() < 1e-5);

        let expanded = HashSet::from([2u32]);
        let rows = build_display_rows(&snap, "", 0, true, &expanded, &[false; 3]);
        let sys = rows_in_group(&rows, 2);
        assert_eq!(sys.len(), 6, "services.exe + virtual group + every host");
        assert_eq!(sys.iter().filter(|row| row.depth == 1).count(), 4);
        // Expanded hosts stay distinguishable by hosted service, which is
        // the whole point of keeping them collapsed instead of spamming the
        // Background list with native-style per-service rows.
        assert!(
            sys.iter()
                .any(|row| row.name == format!("{}: Service 3", i18n::tr(K::ServiceHost))),
            "expanded host must name its service: {sys:?}"
        );
    }

    #[test]
    fn same_publisher_independent_program_does_not_fold_as_a_helper() {
        let mut parent = proc(1, Some(99), "vendor.exe", ProcCategory::Background);
        parent.cpu_pct = Some(0.1);
        parent.company = Some("Example Vendor".into());
        let mut child = proc(2, Some(1), "game.exe", ProcCategory::Background);
        child.cpu_pct = Some(0.1);
        child.company = Some("Example Vendor".into());

        let rows = build_display_rows(
            &snap_of(vec![parent, child]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(
            bg.len(),
            2,
            "publisher alone is not ownership evidence: {bg:?}"
        );
        assert!(bg.iter().all(|row| !row.children));
    }

    #[test]
    fn game_launcher_does_not_absorb_a_same_publisher_game() {
        let mut launcher = proc(1, None, "EpicGamesLauncher.exe", ProcCategory::App);
        launcher.has_window = true;
        launcher.company = Some("Epic Games, Inc.".into());
        let mut game = proc(
            2,
            Some(1),
            "FortniteClient-Win64-Shipping.exe",
            ProcCategory::App,
        );
        game.has_window = true;
        game.company = Some("Epic Games, Inc.".into());

        let rows = build_display_rows(
            &snap_of(vec![launcher, game]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let apps = rows_in_group(&rows, 0);
        assert_eq!(
            apps.iter()
                .map(|row| (row.pid, row.depth))
                .collect::<Vec<_>>(),
            vec![(1, 0), (2, 0)],
            "the launched game must be a peer app row: {apps:?}"
        );
        assert!(apps.iter().all(|row| !row.name.contains("[2]")));
    }

    #[test]
    fn missing_publisher_never_merges_different_visible_executables() {
        let parent = proc(1, Some(99), "wrapper.exe", ProcCategory::Background);
        let mut app = proc(2, Some(1), "real-app.exe", ProcCategory::App);
        app.has_window = true;

        let rows = build_display_rows(
            &snap_of(vec![parent, app]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let apps = rows_in_group(&rows, 0);
        assert_eq!(apps.iter().map(|row| row.pid).collect::<Vec<_>>(), vec![2]);
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.iter().map(|row| row.pid).collect::<Vec<_>>(), vec![1]);
    }

    /// A helper of the same publisher running under a different image
    /// (`steamwebhelper` under Steam) folds in — but only while it is idle
    /// and windowless, so nothing a user can see or feel disappears.
    #[test]
    fn an_idle_same_publisher_helper_joins_the_family_but_a_busy_one_does_not() {
        let publisher = || Some("Valve Corporation".to_string());
        let mut steam = proc(1, Some(99), "steam.exe", ProcCategory::Background);
        steam.cpu_pct = Some(0.2);
        steam.company = publisher();
        let mut idle = proc(2, Some(1), "steamwebhelper.exe", ProcCategory::Background);
        idle.cpu_pct = Some(0.1);
        idle.company = publisher();

        let rows = build_display_rows(
            &snap_of(vec![steam.clone(), idle.clone()]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 1, "idle helper folds in");
        assert_eq!(bg[0].name, "steam.exe [2]");

        let mut busy = idle;
        busy.cpu_pct = Some(20.0);
        let rows = build_display_rows(
            &snap_of(vec![steam, busy]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 2, "a busy helper stays its own row: {bg:?}");
    }

    /// A different publisher is not evidence of anything. `cargo.exe` under
    /// `cmd.exe` must never fold in even when it is idle.
    #[test]
    fn a_different_publisher_never_folds_in() {
        let mut shell = proc(1, Some(99), "cmd.exe", ProcCategory::Background);
        shell.cpu_pct = Some(0.1);
        shell.company = Some("Microsoft Corporation".into());
        let mut tool = proc(2, Some(1), "cargo.exe", ProcCategory::Background);
        tool.cpu_pct = Some(0.1);
        tool.company = Some("The Rust Project".into());

        let rows = build_display_rows(
            &snap_of(vec![shell, tool]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 2);
        assert!(bg.iter().all(|r| !r.children));
    }

    /// Processes is the app list, so the friendly description leads — but the
    /// image name is what a person types into a search or a ticket, so it is
    /// there too. Counts use SQUARE brackets so the two cannot be confused.
    #[test]
    fn a_process_row_names_the_description_and_the_image() {
        let mut edge = ProcessEntry::new(1, "msedge.exe");
        edge.display = "Microsoft Edge".into();
        assert_eq!(process_display_name(&edge), "Microsoft Edge (msedge.exe)");

        // No version metadata: nothing to lead with, and repeating the name
        // in brackets helps nobody.
        let bare = ProcessEntry::new(2, "mystery.exe");
        assert_eq!(process_display_name(&bare), "mystery.exe");

        // A description that only differs in case is still a repeat.
        let mut cased = ProcessEntry::new(3, "Explorer.exe");
        cased.display = "explorer.exe".into();
        assert_eq!(process_display_name(&cased), "Explorer.exe");
    }

    /// The two bracket styles carry different meanings and must not collide:
    /// round is the image name, square is how many processes the row stands
    /// for.
    #[test]
    fn a_group_row_keeps_the_image_name_and_the_count_apart() {
        let mut main = proc(1, Some(99), "Dropbox.exe", ProcCategory::Background);
        main.display = "Dropbox".into();
        main.cpu_pct = Some(0.1);
        let mut kid = proc(2, Some(1), "Dropbox.exe", ProcCategory::Background);
        kid.display = "Dropbox".into();
        kid.cpu_pct = Some(0.1);

        let rows = build_display_rows(
            &snap_of(vec![main, kid]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 1);
        assert_eq!(bg[0].name, "Dropbox (Dropbox.exe) [2]");
    }

    #[test]
    fn background_same_name_separate_families_stay_separate_rows() {
        // Task Manager does NOT merge unrelated same-name processes
        // (EpicWebHelper appears twice ungrouped): only connected families
        // collapse.
        let a = proc(1, None, "helper.exe", ProcCategory::Background);
        let b = proc(2, None, "helper.exe", ProcCategory::Background);
        let groups = [false; 3];
        let rows = build_display_rows(&snap_of(vec![a, b]), "", 0, true, &HashSet::new(), &groups);
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 2);
        assert!(bg.iter().all(|r| !r.children));
        assert!(bg.iter().all(|r| !r.name.contains('[')), "no count suffix");
    }

    #[test]
    fn background_group_renders_flat_so_busy_children_stay_visible() {
        // A console-shell chain classified Background (e.g. cmd from the
        // shell): the busy build tool must be its own row without needing to
        // expand anything — this was the "100% CPU not identifiable" bug.
        let mut shell = proc(1, Some(99), "cmd.exe", ProcCategory::Background);
        shell.cpu_pct = Some(0.0);
        let mut build = proc(2, Some(1), "cargo.exe", ProcCategory::Background);
        build.cpu_pct = Some(6.0);
        let mut leaf = proc(3, Some(2), "rustc.exe", ProcCategory::Background);
        leaf.cpu_pct = Some(0.0);
        let groups = [false; 3];
        let rows = build_display_rows(
            &snap_of(vec![shell, build, leaf]),
            "",
            0,
            true,
            &HashSet::new(),
            &groups,
        );
        let bg = rows_in_group(&rows, 1);
        // Name-sorted (default); every process is a flat top-level row.
        assert_eq!(
            bg.iter().map(|r| (r.pid, r.depth)).collect::<Vec<_>>(),
            vec![(2, 0), (1, 0), (3, 0)]
        );
        let cargo = bg.iter().find(|r| r.pid == 2).unwrap();
        assert_eq!(cargo.values[0], 6.0, "row shows the process's own CPU");
        assert!(!cargo.children, "no expand handle needed to see it");
    }

    #[test]
    fn browser_or_shell_launched_windowed_app_is_its_own_app_row() {
        // A windowed program whose parent chain runs through shell/session
        // brokers (Start menu, COM activation, browser download) must become
        // its own app row — not be absorbed into the broker's family.
        let mut broker = proc(1, None, "shellbroker.exe", ProcCategory::Background);
        broker.company = Some("Microsoft Corporation".into());
        let mut app = proc(2, Some(1), "HitmanPro_x64.exe", ProcCategory::App);
        app.has_window = true;
        app.company = Some("Sophos Limited".into());
        let groups = [false; 3];
        let rows = build_display_rows(
            &snap_of(vec![broker, app]),
            "",
            0,
            true,
            &HashSet::new(),
            &groups,
        );
        let apps = rows_in_group(&rows, 0);
        assert_eq!(
            apps.iter().map(|r| (r.pid, r.depth)).collect::<Vec<_>>(),
            vec![(2, 0)],
            "the launched app is its own top-level app row"
        );
        // The broker stays Background (windowless, no window of its own).
        let bg = rows_in_group(&rows, 1);
        assert!(bg.iter().any(|r| r.pid == 1));
        assert!(!bg.iter().any(|r| r.pid == 2), "app must not be Background");
    }

    #[test]
    fn shell_broker_parent_is_a_launch_boundary_even_without_publisher_data() {
        // Same scenario, but version metadata is unavailable: the well-known
        // broker names must still act as launch boundaries.
        let broker = proc(1, None, "runtimebroker.exe", ProcCategory::Background);
        let mut app = proc(2, Some(1), "app.exe", ProcCategory::App);
        app.has_window = true;
        let groups = [false; 3];
        let rows = build_display_rows(
            &snap_of(vec![broker, app]),
            "",
            0,
            true,
            &HashSet::new(),
            &groups,
        );
        let apps = rows_in_group(&rows, 0);
        assert_eq!(apps.iter().map(|r| r.pid).collect::<Vec<_>>(), vec![2]);
    }

    #[test]
    fn windowed_busy_family_member_is_never_demoted_to_background() {
        // steamwebhelper owns the Steam window and burns CPU; it is part of
        // the Steam family (same publisher) and must stay in Apps — busy or
        // not, a GUI process is never a Background row.
        let mut steam = proc(1, None, "steam.exe", ProcCategory::App);
        steam.has_window = false;
        steam.company = Some("Valve Corporation".into());
        let mut helper = proc(2, Some(1), "steamwebhelper.exe", ProcCategory::App);
        helper.has_window = true;
        helper.company = Some("Valve Corporation".into());
        helper.cpu_pct = Some(40.0);
        let groups = [false; 3];
        let rows = build_display_rows(
            &snap_of(vec![steam, helper]),
            "",
            0,
            true,
            &HashSet::new(),
            &groups,
        );
        let bg = rows_in_group(&rows, 1);
        assert!(bg.is_empty(), "busy windowed family member stays Apps");
        let apps = rows_in_group(&rows, 0);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "steam.exe [2]");
        assert_eq!(apps[0].values[0], 41.0, "family aggregate keeps helper");
    }

    #[test]
    fn busy_external_helper_stays_in_its_app_tree() {
        // A build tool started from an editor's terminal belongs to the
        // editor's tree like any other helper: the expanded app row shows it
        // in place, and its load counts into the app's aggregate.
        let mut code = proc(1, None, "Code.exe", ProcCategory::App);
        code.has_window = true;
        let mut build = proc(2, Some(1), "cargo.exe", ProcCategory::App);
        build.cpu_pct = Some(8.0);
        let mut watcher = proc(3, Some(1), "watcher.exe", ProcCategory::App);
        watcher.cpu_pct = Some(0.0);
        let groups = [false; 3];
        let rows = build_display_rows(
            &snap_of(vec![code, build, watcher]),
            "",
            0,
            true,
            &HashSet::new(),
            &groups,
        );

        assert!(rows_in_group(&rows, 1).is_empty(), "nothing leaves the app");
        let apps = rows_in_group(&rows, 0);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].pid, 1);
        assert_eq!(apps[0].name, "Code.exe [3]");
        assert_eq!(apps[0].values[0], 9.0, "aggregate includes the busy tool");
    }

    #[test]
    fn busy_same_image_helper_stays_in_family() {
        let mut brave = proc(1, None, "brave.exe", ProcCategory::App);
        brave.has_window = true;
        let mut renderer = proc(2, Some(1), "brave.exe", ProcCategory::App);
        renderer.cpu_pct = Some(40.0);
        let groups = [false; 3];
        let mut expanded = HashSet::new();
        expanded.insert(1u32);
        let rows = build_display_rows(
            &snap_of(vec![brave, renderer]),
            "",
            0,
            true,
            &expanded,
            &groups,
        );
        let bg = rows_in_group(&rows, 1);
        assert!(bg.is_empty(), "same-image helpers stay in the app");
        let apps = rows_in_group(&rows, 0);
        assert_eq!(apps.len(), 3, "virtual family row plus both real processes");
        assert_eq!(apps[0].values[0], 41.0, "family aggregate keeps child");
    }

    #[test]
    fn busy_grandchild_stays_nested_under_its_idle_parent() {
        // Regression: an idle cargo.exe stayed in the editor's tree while its
        // busy rustc.exe children were lifted out into Background, splitting
        // one build across two sections and making rows jump between them
        // whenever a compiler crossed the CPU threshold. The Processes tree
        // must keep the same parent links as the Details tree here.
        let mut code = proc(1, None, "Code.exe", ProcCategory::App);
        code.has_window = true;
        let mut cargo = proc(2, Some(1), "cargo.exe", ProcCategory::App);
        cargo.cpu_pct = Some(0.0);
        let mut rustc = proc(3, Some(2), "rustc.exe", ProcCategory::App);
        rustc.cpu_pct = Some(60.0);
        let groups = [false; 3];
        let mut expanded = HashSet::new();
        expanded.insert(1u32);
        let rows = build_display_rows(
            &snap_of(vec![code, cargo, rustc]),
            "",
            0,
            true,
            &expanded,
            &groups,
        );
        assert!(rows_in_group(&rows, 1).is_empty(), "rustc stays an App row");
        let apps = rows_in_group(&rows, 0);
        assert_eq!(
            apps.iter().map(|r| (r.pid, r.depth)).collect::<Vec<_>>(),
            vec![(1, 0), (1, 1), (2, 2), (3, 3)],
            "aggregate row, then the literal Code > cargo > rustc chain"
        );
        assert_eq!(apps[0].name, "Code.exe [3]");
        assert_eq!(apps[0].values[0], 61.0, "aggregate includes rustc");
    }

    fn pseudo(pid: u32, name: &str, cat: ProcCategory) -> ProcessEntry {
        let mut p = proc(pid, None, name, cat);
        p.synthetic = true;
        p
    }

    #[test]
    fn cpu_sort_flattens_groups_and_puts_top_consumer_first() {
        let mut term = pseudo(
            u32::MAX - 1,
            "Terminated Processes",
            ProcCategory::Background,
        );
        term.display = "Terminated processes (3)".into();
        term.cpu_pct = Some(45.0);
        term.description = Some("rustc.exe \u{d7}2, cargo.exe \u{d7}1".into());
        let mut irq = pseudo(u32::MAX, "System Interrupts", ProcCategory::System);
        irq.cpu_pct = Some(3.0);
        let mut app = proc(2, None, "app.exe", ProcCategory::App);
        app.cpu_pct = Some(5.0);
        app.has_window = true;

        // Sorted by CPU descending (column 2): native TM flattens the group
        // sections and sorts ALL categories together — the terminated-
        // processes row (45 %) must be the very first row.
        let rows = build_display_rows(
            &snap_of(vec![app.clone(), term.clone(), irq.clone()]),
            "",
            2,
            false,
            &HashSet::new(),
            &[false; 3],
        );
        let flat: Vec<&RowData> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d),
                DisplayRow::GroupHeader(..) => None,
            })
            .collect();
        assert!(
            rows.iter()
                .all(|r| !matches!(r, DisplayRow::GroupHeader(..))),
            "resource sorts have no group sections"
        );
        assert_eq!(
            flat.iter().map(|d| d.pid).collect::<Vec<_>>(),
            vec![u32::MAX - 1, 2, u32::MAX],
            "global order by CPU desc across all categories"
        );
        assert!(flat[0].synthetic);
        assert_eq!(flat[0].values[0], 45.0);
        assert!(!flat[1].synthetic);

        // Name sort (column 0) keeps the TM group sections.
        let rows = build_display_rows(
            &snap_of(vec![app, term, irq]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let headers: Vec<u8> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::GroupHeader(g, _) => Some(*g),
                _ => None,
            })
            .collect();
        assert_eq!(headers, vec![0, 1, 2]);
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 1);
        assert!(bg[0].synthetic);
        let win = rows_in_group(&rows, 2);
        assert_eq!(win.len(), 1);
        assert_eq!(win[0].values[0], 3.0);
    }

    #[test]
    fn expanded_family_stays_attached_when_blocks_resort() {
        // A same-image app family with a busy child: in the CPU-sorted
        // flat view the family head competes with its subtree aggregate;
        // expanding it
        // must keep the child directly below the head even though the head
        // alone would sort far lower.
        let mut head = proc(1, None, "fam.exe", ProcCategory::App);
        head.has_window = true;
        head.cpu_pct = Some(0.0);
        let mut worker = proc(2, Some(1), "fam.exe", ProcCategory::App);
        worker.cpu_pct = Some(30.0);
        let mut other = proc(3, None, "other.exe", ProcCategory::App);
        other.has_window = true;
        other.cpu_pct = Some(10.0);
        let mut expanded = HashSet::new();
        expanded.insert(1u32);
        let rows = build_display_rows(
            &snap_of(vec![head, worker, other]),
            "",
            2,
            false,
            &expanded,
            &[false; 3],
        );
        let pids: Vec<u32> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::Process(d) => Some(d.pid),
                _ => None,
            })
            .collect();
        // fam.exe family aggregates to 30 % → first block. The virtual
        // aggregate is followed by BOTH real family members; other.exe
        // (10 %) follows. Headers are gone in this view.
        assert_eq!(pids, vec![1, 1, 2, 3]);
        let DisplayRow::Process(head_row) = &rows[0] else {
            panic!("first row must be a process row");
        };
        assert!(
            head_row.children && head_row.aggregate,
            "first row is the virtual family aggregate"
        );
        let DisplayRow::Process(real_root) = &rows[1] else {
            panic!("second row must be the real root");
        };
        assert!(!real_root.aggregate);
        assert_eq!(real_root.values[0], 0.0, "real root keeps only its own CPU");
    }

    #[test]
    fn concrete_rows_keep_available_command_lines_for_hover() {
        let mut p = proc(9, None, "svchost.exe", ProcCategory::Background);
        let command = r"C:\WINDOWS\system32\svchost.exe -k LocalServiceNetworkRestricted -p";
        p.command_line = Some(command.into());
        let DisplayRow::Process(row) = make_own_row(&p, 0) else {
            panic!("process row")
        };
        assert_eq!(row.command_line.as_deref(), Some(command));
        p.synthetic = true;
        assert!(process_command_line(&p).is_none());
        p.synthetic = false;
        p.command_line = Some(" ".into());
        assert_eq!(process_command_line(&p).as_deref(), Some("svchost.exe"));
        p.exe_path = Some(std::path::PathBuf::from(r"C:\WINDOWS\system32\svchost.exe"));
        assert_eq!(
            process_command_line(&p).as_deref(),
            Some(r"C:\WINDOWS\system32\svchost.exe")
        );
    }

    #[test]
    fn terminated_pseudo_row_carries_localized_tooltip() {
        let mut term = pseudo(
            u32::MAX - 1,
            "Terminated Processes",
            ProcCategory::Background,
        );
        term.description = Some("rustc.exe \u{d7}2".into());
        term.cpu_pct = Some(9.0);
        // Name sort → grouped sections (rows_in_group needs headers).
        let rows = build_display_rows(
            &snap_of(vec![term]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        let bg = rows_in_group(&rows, 1);
        assert_eq!(bg.len(), 1);
        let tip = bg[0].tooltip.as_deref().expect("tooltip set");
        assert!(
            tip.contains("rustc.exe \u{d7}2"),
            "tooltip names the image: {tip}"
        );

        // Real processes never get the pseudo-row tooltip.
        let mut real = proc(9, None, "bg.exe", ProcCategory::Background);
        real.description = Some("whatever".into());
        let rows = build_display_rows(
            &snap_of(vec![real]),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 3],
        );
        assert!(rows_in_group(&rows, 1)[0].tooltip.is_none());
    }

    /// Regression: sysinfo hands us a hash-map order that changes between
    /// samples. Equal-valued rows (and same-named ones) used to inherit that
    /// order through the stable sorts, so they swapped places every tick.
    #[test]
    fn equal_value_rows_keep_a_stable_order_across_snapshot_permutations() {
        let make = || {
            let mut a = proc(2, Some(100), "worker.exe", ProcCategory::Background);
            let mut b = proc(3, Some(101), "worker.exe", ProcCategory::Background);
            for process in [&mut a, &mut b] {
                process.cpu_pct = Some(0.0);
                process.mem_bytes = 0;
                process.start_epoch_s = Some(1000);
            }
            (a, b)
        };
        let pids = |rows: &[DisplayRow]| {
            rows.iter()
                .filter_map(|row| match row {
                    DisplayRow::Process(row) => Some(row.pid),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        for (sort_col, ascending) in [(0usize, true), (2usize, false), (3usize, false)] {
            let (a, b) = make();
            let forward = build_display_rows(
                &snap_of(vec![a, b]),
                "",
                sort_col,
                ascending,
                &HashSet::new(),
                &[false; 3],
            );
            let (a, b) = make();
            let reversed = build_display_rows(
                &snap_of(vec![b, a]),
                "",
                sort_col,
                ascending,
                &HashSet::new(),
                &[false; 3],
            );
            assert_eq!(
                pids(&forward),
                pids(&reversed),
                "sort column {sort_col} must not depend on snapshot order"
            );
            assert_eq!(
                pids(&forward),
                vec![2, 3],
                "ties break by pid (column {sort_col})"
            );
        }
    }

    /// An expanded family renders its virtual aggregate head and the concrete
    /// representative as two rows with the same pid/start. Their anchor keys
    /// must differ, or scroll anchoring can pin the wrong one and shift the
    /// list by a row.
    #[test]
    fn expanded_family_aggregate_and_concrete_rows_have_distinct_anchor_keys() {
        let mut root = proc(7, None, "app.exe", ProcCategory::App);
        root.start_epoch_s = Some(1000);
        let mut child = proc(8, Some(7), "app.exe", ProcCategory::App);
        child.start_epoch_s = Some(1001);
        let snap = snap_of(vec![root, child]);
        let expanded = HashSet::from([7u32]);
        let rows = build_display_rows(&snap, "", 0, true, &expanded, &[false; 3]);

        let mut keys = Vec::new();
        for row in &rows {
            if let DisplayRow::Process(row) = row
                && row.pid == 7
            {
                keys.push((row.aggregate, process_row_key(row)));
            }
        }
        assert_eq!(keys.len(), 2, "aggregate head + concrete representative");
        assert!(keys[0].0 && !keys[1].0, "aggregate row comes first");
        assert_ne!(keys[0].1, keys[1].1, "anchor keys must be unique");
    }

    #[test]
    fn aggregate_row_selectability_and_parent_resolution_on_collapse() {
        let mut root = proc(7, None, "app.exe", ProcCategory::App);
        root.start_epoch_s = Some(1000);
        let mut child = proc(8, Some(7), "app.exe", ProcCategory::App);
        child.start_epoch_s = Some(1001);
        let snap = snap_of(vec![root, child]);

        // When expanded, the aggregate row is rendered at depth 0, and the child at depth 1.
        let mut expanded = HashSet::from([7u32]);
        let rows_expanded = build_display_rows(&snap, "", 0, true, &expanded, &[false; 3]);

        // Find child row in expanded view.
        let child_idx = rows_expanded
            .iter()
            .position(|r| matches!(r, DisplayRow::Process(p) if p.pid == 8))
            .expect("child row present");
        let DisplayRow::Process(child_row) = &rows_expanded[child_idx] else {
            panic!("expected process row");
        };
        assert_eq!(child_row.depth, 2);

        // Resolving parent from child row finds the parent at lower depth:
        let parent = rows_expanded[..child_idx]
            .iter()
            .rev()
            .find_map(|row| match row {
                DisplayRow::Process(parent)
                    if !parent.synthetic && parent.depth < child_row.depth =>
                {
                    Some(parent)
                }
                _ => None,
            });
        assert!(parent.is_some(), "parent must be found");
        let parent = parent.unwrap();
        assert_eq!(parent.pid, 7);

        // When collapsed, the aggregate row is selectable.
        expanded.remove(&7);
        let rows_collapsed = build_display_rows(&snap, "", 0, true, &expanded, &[false; 3]);
        let agg_row = rows_collapsed
            .iter()
            .find_map(|r| match r {
                DisplayRow::Process(p) if p.pid == 7 => Some(p),
                _ => None,
            })
            .expect("aggregate row present in collapsed view");
        assert!(
            row_is_selectable(agg_row, &expanded),
            "collapsed aggregate must be selectable"
        );
    }

    fn packaged(mut p: ProcessEntry, package: &str) -> ProcessEntry {
        p.package_full_name = Some(package.into());
        p
    }

    fn process_rows(rows: &[DisplayRow]) -> Vec<&RowData> {
        rows.iter()
            .filter_map(|row| match row {
                DisplayRow::Process(row) => Some(row),
                _ => None,
            })
            .collect()
    }

    const WHATSAPP: &str = "5319275A.WhatsAppDesktop_2.2647.101.0_x64__cv1g1gvanyjgm";

    /// WhatsApp and the WebView2 renderers it starts, plus an unpackaged
    /// WebView2 host elsewhere: the side-by-side native capture's shape.
    fn whatsapp_snapshot() -> Snapshot {
        let mut root = packaged(
            proc(10, None, "WhatsApp.Root.exe", ProcCategory::Background),
            WHATSAPP,
        );
        root.package_app_name = Some("WhatsApp".into());
        let mut webview = packaged(
            proc(11, Some(10), "msedgewebview2.exe", ProcCategory::Background),
            WHATSAPP,
        );
        webview.display = "Microsoft Edge WebView2".into();
        // Busy and from another publisher: the package alone ties it to the app.
        webview.company = Some("Microsoft Corporation".into());
        webview.cpu_pct = Some(50.0);
        let renderer = packaged(
            proc(12, Some(11), "msedgewebview2.exe", ProcCategory::Background),
            WHATSAPP,
        );
        let mut unpackaged = proc(20, Some(1), "msedgewebview2.exe", ProcCategory::Background);
        unpackaged.display = "Microsoft Edge WebView2".into();
        snap_of(vec![root, webview, renderer, unpackaged])
    }

    #[test]
    fn a_packaged_app_folds_the_helpers_that_inherit_its_package() {
        let rows = build_display_rows(
            &whatsapp_snapshot(),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 4],
        );
        let rows = process_rows(&rows);
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert!(
            names.contains(&"WhatsApp (WhatsApp.Root.exe) [3]"),
            "the app row carries its package name and every member: {names:?}"
        );
        assert!(
            names.contains(&"Microsoft Edge WebView2 (msedgewebview2.exe)"),
            "an unpackaged WebView2 host stays its own row: {names:?}"
        );
        assert_eq!(rows.len(), 2, "{names:?}");
    }

    #[test]
    fn section_headers_count_rows_not_processes() {
        // Native Task Manager's "Background processes (72)" counted rows while
        // well over a hundred processes stood behind them.
        let rows = build_display_rows(
            &whatsapp_snapshot(),
            "",
            0,
            true,
            &HashSet::new(),
            &[false; 4],
        );
        assert!(
            rows.iter()
                .any(|row| matches!(row, DisplayRow::GroupHeader(1, 2))),
            "four processes in two rows count two: {rows:?}"
        );
    }

    #[test]
    fn com_surrogates_of_different_packages_are_not_one_row() {
        let parent = proc(1, None, "svchost.exe", ProcCategory::System);
        let mut notepad = packaged(
            proc(30, Some(1), "dllhost.exe", ProcCategory::Background),
            "NotepadPlusPlus_1.0.0.0_neutral__2247w0b46hfww",
        );
        notepad.display = "COM Surrogate".into();
        notepad.package_app_name = Some("Notepad++".into());
        let mut dropbox = packaged(
            proc(31, Some(1), "dllhost.exe", ProcCategory::Background),
            "DropboxInc.Dropbox_281.4.5455.0_x64__wkt425jdc3sga",
        );
        dropbox.display = "COM Surrogate".into();
        dropbox.package_app_name = Some("Dropbox".into());
        let mut plain_a = proc(32, Some(1), "dllhost.exe", ProcCategory::Background);
        plain_a.display = "COM Surrogate".into();
        let mut plain_b = proc(33, Some(1), "dllhost.exe", ProcCategory::Background);
        plain_b.display = "COM Surrogate".into();
        let snap = snap_of(vec![parent, notepad, dropbox, plain_a, plain_b]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 4]);
        let names: Vec<String> = process_rows(&rows)
            .iter()
            .filter(|row| row.name.contains("dllhost"))
            .map(|row| row.name.clone())
            .collect();
        assert_eq!(
            names,
            [
                "COM Surrogate (dllhost.exe) [2]",
                "Dropbox (dllhost.exe)",
                "Notepad++ (dllhost.exe)",
            ],
        );
    }

    #[test]
    fn a_row_named_after_its_app_shows_the_apps_logo_for_the_theme() {
        let parent = proc(1, None, "svchost.exe", ProcCategory::System);
        let mut notepad = packaged(
            proc(30, Some(1), "dllhost.exe", ProcCategory::Background),
            "NotepadPlusPlus_1.0.0.0_neutral__2247w0b46hfww",
        );
        notepad.exe_path = Some(r"C:\Windows\System32\dllhost.exe".into());
        notepad.package_app_name = Some("Notepad++".into());
        notepad.package_logo = Some(tm_core::model::PackageLogo {
            dark: r"C:\pkg\Logo.targetsize-32_altform-unplated.png".into(),
            light: r"C:\pkg\Logo.targetsize-32_altform-lightunplated.png".into(),
        });
        let mut plain = proc(31, Some(1), "dllhost.exe", ProcCategory::Background);
        plain.exe_path = Some(r"C:\Windows\System32\dllhost.exe".into());
        let snap = snap_of(vec![parent, notepad, plain]);
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 4]);
        let rows = process_rows(&rows);
        let row = |pid| rows.iter().find(|row| row.pid == pid).unwrap();
        assert_eq!(
            row(30).icon_key(true),
            Some(r"C:\pkg\Logo.targetsize-32_altform-unplated.png")
        );
        assert_eq!(
            row(30).icon_key(false),
            Some(r"C:\pkg\Logo.targetsize-32_altform-lightunplated.png")
        );
        // The file actions still mean the executable.
        assert_eq!(
            row(30).icon_path.as_deref(),
            Some(r"C:\Windows\System32\dllhost.exe")
        );
        assert_eq!(
            row(31).icon_key(true),
            Some(r"C:\Windows\System32\dllhost.exe")
        );
    }

    #[test]
    fn a_search_match_is_shown_under_the_app_it_belongs_to() {
        let snap = whatsapp_snapshot();
        let rows = build_display_rows(&snap, "webview", 0, true, &HashSet::new(), &[false; 4]);
        assert!(
            matches!(rows.first(), Some(DisplayRow::GroupHeader(1, 2))),
            "the section stays, counting its two shown rows: {rows:?}"
        );
        let rows = process_rows(&rows);
        let shape: Vec<(usize, bool, u32, bool)> = rows
            .iter()
            .map(|row| (row.depth, row.aggregate, row.pid, row.context))
            .collect();
        // WhatsApp's group is context (dimmed) above its two matching
        // renderers; its own process did not match and is left out. The
        // unpackaged host matches at the top level.
        assert!(shape.contains(&(0, true, 10, true)), "{shape:?}");
        assert!(shape.contains(&(1, false, 11, false)), "{shape:?}");
        assert!(shape.contains(&(1, false, 12, false)), "{shape:?}");
        assert!(shape.contains(&(0, false, 20, false)), "{shape:?}");
        assert!(!shape.iter().any(|row| row.2 == 10 && !row.1), "{shape:?}");
        assert!(
            rows.iter().all(|row| !row.children),
            "nothing collapses inside a search"
        );
        // Matches show their own values, not their group's.
        let renderer = rows.iter().find(|row| row.pid == 11).unwrap();
        assert_eq!(renderer.values[CPU_VALUE], 50.0);
    }

    #[test]
    fn a_search_group_row_is_context_and_the_commit_lands_on_a_match() {
        let snap = whatsapp_snapshot();
        let state = State::new();
        let rows = build_display_rows(&snap, "webview", 0, true, &state.expanded, &[false; 4]);
        let head = process_rows(&rows)
            .into_iter()
            .find(|row| row.aggregate)
            .expect("the WhatsApp group places its matches");
        assert!(!row_is_selectable(head, &state.expanded));
        let first = first_search_match_in_display_order(&snap, "webview", &state).expect("a match");
        assert_ne!(
            first.pid, 10,
            "the app row placing the match is not a match"
        );
    }

    #[test]
    fn a_search_without_matches_is_empty() {
        let rows = build_display_rows(
            &whatsapp_snapshot(),
            "zzz-not-there",
            0,
            true,
            &HashSet::new(),
            &[false; 4],
        );
        assert!(rows.is_empty());
    }

    #[test]
    fn switch_to_offers_every_member_window_of_a_group() {
        let mut snap = whatsapp_snapshot();
        for p in &mut snap.processes {
            if p.pid == 10 {
                p.windows.push(tm_core::model::WindowEntry {
                    handle: 0x1234,
                    title: "WhatsApp".into(),
                });
            }
        }
        let rows = build_display_rows(&snap, "", 0, true, &HashSet::new(), &[false; 4]);
        let app = process_rows(&rows)
            .into_iter()
            .find(|row| row.aggregate)
            .unwrap();
        assert_eq!(app.windows.len(), 1);
        assert_eq!(app.windows[0].0, 10);
        assert_eq!(window_menu_label(&app.windows[0].1), "WhatsApp");
    }

    #[test]
    fn window_menu_labels_are_one_bounded_line() {
        let untitled = tm_core::model::WindowEntry {
            handle: 1,
            title: "  ".into(),
        };
        assert_eq!(window_menu_label(&untitled), i18n::tr(K::UntitledWindow));
        let long = tm_core::model::WindowEntry {
            handle: 1,
            title: "x".repeat(200),
        };
        assert_eq!(window_menu_label(&long).chars().count(), 81);
    }
}
