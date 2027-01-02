//! Task-Manager-style table building blocks: bordered two-line headers with
//! aggregate values, full-row selection, blue heat-mapped value cells,
//! chevrons, sort carets — and user-resizable column widths.
//!
//! Width model (audit P0.1 parity): every column keeps its configured /
//! persisted width; unused viewport space stays blank client area on the
//! right, exactly like native Task Manager. A horizontal scroll bar appears
//! only when the summed real widths exceed the viewport.
//!
//! Correctness notes:
//! * Column resizing accumulates each frame's `drag_delta()` onto the LIVE
//!   width. In egui 0.36 `drag_delta()` is movement SINCE LAST FRAME
//!   (`pointer.delta()`); only `total_drag_delta()` is cumulative since the
//!   press. A frozen drag-start width plus one frame of delta reset the
//!   column to ~its starting width every frame, so boundaries never followed
//!   the cursor ("columns can't be resized").
//! * Double-clicking a separator applies a caller-supplied intrinsic width;
//!   callers compute it from their complete display model so virtualization
//!   never makes auto-fit depend on the current scroll position.
//! * Column geometry (`col_rect`) is precomputed once per frame into a
//!   layout vector, so cell lookup is O(1) instead of O(columns).
//! * [`scrolled_rows`] renders only the visible row window (fixed height),
//!   so tables scale to tens of thousands of rows.
//! * Widths persist by stable column id, not positional index.
//! * Header and body are two independently laid-out scroll areas sharing one
//!   horizontal offset. The body's scroll bars reserve layout space, so the
//!   header must reserve the SAME space (`prev_bar_use`) or the two end at
//!   different x and clamp the shared offset at different maxima.

use eframe::egui::emath::GuiRounding;
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke,
};
use tm_core::format;

use crate::icons;
use crate::theme::Palette;

/// Row height of [`tm_core::settings::RowDensity::Normal`], the airy Win11
/// spacing.
pub const ROW_H: f32 = 32.0;
/// Compact row height: the default of every list page, and what the lists in
/// dialogs always use. Native Task Manager's Details tab packs its rows with no
/// visible gap.
///
/// 20 px is the floor: [`FONT_ROW`] at 13 px needs a ~17 px line box, and
/// [`TmTable::icon_side`] derives the icon size from `row_h - 6`, so going
/// lower starts shrinking the icons rather than the gap.
pub const ROW_H_DENSE: f32 = 20.0;

/// Pixel row height for the user's chosen [`tm_core::settings::RowDensity`].
pub fn row_height(density: tm_core::settings::RowDensity) -> f32 {
    match density {
        tm_core::settings::RowDensity::Normal => ROW_H,
        tm_core::settings::RowDensity::Compact => ROW_H_DENSE,
    }
}
/// Header height for tables with aggregates (two-line).
pub const HEADER_H: f32 = 57.0;
/// Header height for single-line headers (Details/Services/Startup).
pub const HEADER_H1: f32 = 30.0;

/// Font sizes measured from Win11 TM: header aggregate values are notably
/// larger than row text, header labels slightly smaller.
pub const FONT_ROW: f32 = 13.0;
pub const FONT_HDR_LABEL: f32 = 12.0;
pub const FONT_AGG: f32 = 17.0;

/// Persistent sort state shared by the simpler table tabs. Text columns
/// start ascending; numeric columns start descending on first click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortState {
    pub column: usize,
    pub ascending: bool,
}

impl SortState {
    pub const fn new(column: usize, ascending: bool) -> Self {
        Self { column, ascending }
    }

    pub fn clicked(&mut self, column: usize, numeric: bool) {
        if self.column == column {
            self.ascending = !self.ascending;
        } else {
            self.column = column;
            self.ascending = !numeric;
        }
    }
}

/// Case-insensitive text order for sort comparators.
///
/// Iterator-based over `char::to_lowercase`, so it allocates NOTHING per
/// comparison — the tabs used to build two `String`s (`to_ascii_lowercase()`)
/// for every pair inside `sort_by`, i.e. O(n log n) allocations per sort.
/// Unicode-aware (matches Details' historical behavior); ASCII input sorts
/// exactly as before.
pub fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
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

/// Apply a sort direction to a primary comparison result.
pub fn directed(order: std::cmp::Ordering, ascending: bool) -> std::cmp::Ordering {
    if ascending { order } else { order.reverse() }
}

/// Hard limits for user-resized columns.
const MIN_COL_W: f32 = 40.0;
const MAX_COL_W: f32 = 1200.0;

/// Width step of one Left/Right press on a keyboard-focused resize handle.
const KB_RESIZE_STEP: f32 = 8.0;
/// The same with Shift held.
const KB_RESIZE_STEP_LARGE: f32 = 32.0;

/// Breathing room kept clear on the RIGHT of the table content, between the
/// last column and the vertical scroll bar's own (reserved) lane. It also
/// keeps the last resize handle grabbable: without any trailing content the
/// handle sits flush at the viewport edge once scrolled fully right, and
/// egui's hit-testing — clipped to the scroll area — leaves only a couple of
/// unreachable pixels of it.
const BODY_PAD_RIGHT: i8 = 6;
/// Same idea below the last row.
const BODY_PAD_BOTTOM: i8 = 4;

/// Stash key for the layout space the body's scroll bars took last frame.
/// The header is a SEPARATE scroll area with its own bars hidden, so it
/// would otherwise stay a bar-width wider than the body: the two share one
/// horizontal offset but would clamp it at different maxima, and the header
/// would run on into the vertical bar's lane.
fn bar_use_id(id: &'static str) -> egui::Id {
    egui::Id::unique(("tm-rowsbar", id))
}

/// Space the body's scroll bars reserved on the previous frame, as
/// `(vertical bar width, horizontal bar height)`. Zero on the first frame,
/// which is also when no bar can be shown yet.
fn prev_bar_use(ui: &egui::Ui, id: &'static str) -> egui::Vec2 {
    ui.ctx()
        .data(|d| d.get_temp::<egui::Vec2>(bar_use_id(id)))
        .unwrap_or(egui::Vec2::ZERO)
}

/// Record this frame's bar reservation for the next frame's header.
fn store_bar_use(ui: &egui::Ui, id: &'static str, outer: egui::Vec2, inner: egui::Rect) {
    let use_ = egui::vec2(
        (outer.x - inner.width()).max(0.0),
        (outer.y - inner.height()).max(0.0),
    );
    ui.ctx().data_mut(|d| d.insert_temp(bar_use_id(id), use_));
}

/// Available width for a full-width table. The margin keeps the last
/// column's right-aligned labels clear of the window border and of the
/// vertical scroll bar's reserved lane.
pub fn table_avail(ui: &egui::Ui) -> f32 {
    (ui.available_width() - 16.0).max(300.0)
}

/// Exact no-wrap text width in the same font atlas the table paints with.
/// Callers use this over their complete display model when preparing a
/// double-click auto-fit width; never approximate proportional text by chars.
pub fn text_width(ui: &egui::Ui, text: &str, font_size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            FontId::proportional(font_size),
            Color32::WHITE,
        )
        .size()
        .x
}

/// Render a table header + body with full scrolling support.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn scrolled_table(
    id: &'static str,
    ui: &mut egui::Ui,
    pal: &Palette,
    table: &mut TmTable,
    avail: f32,
    sort: Option<(usize, bool)>,
    aggregates: Option<&[String]>,
    rows: impl FnOnce(&mut egui::Ui, &TmTable, f32, f32),
) -> Option<usize> {
    let content_w = table.total_width();
    let hdr_id = egui::Id::unique(("tm-hdrscroll", id));
    let rows_prev_x = ui
        .ctx()
        .data(|d| d.get_temp::<f32>(egui::Id::unique(("tm-rowsx", id))))
        .unwrap_or(0.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    let bar_use = prev_bar_use(ui, id);
    let outer = ui.available_size_before_wrap();

    let hdr = egui::ScrollArea::horizontal()
        .id_salt(hdr_id)
        .auto_shrink(egui::Vec2b::new(false, true))
        .max_width((outer.x - bar_use.x).max(0.0))
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .content_margin(egui::Margin {
            right: BODY_PAD_RIGHT,
            ..Default::default()
        })
        .horizontal_scroll_offset(rows_prev_x)
        .show(ui, |ui| table.header(ui, pal, sort, aggregates));

    let body_outer = ui.available_size_before_wrap();
    let body = egui::ScrollArea::both()
        .id_salt(egui::Id::unique(("tm-rowscroll", id)))
        .auto_shrink(false)
        .content_margin(egui::Margin {
            left: 0,
            right: BODY_PAD_RIGHT,
            top: 0,
            bottom: BODY_PAD_BOTTOM,
        })
        .horizontal_scroll_offset(hdr.state.clamped_offset().x)
        .show(ui, |ui| rows(ui, table, avail, avail.max(content_w)));

    store_bar_use(ui, id, body_outer, body.inner_rect);
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::unique(("tm-rowsx", id)),
            body.state.clamped_offset().x,
        )
    });
    hdr.inner
}

/// Deterministic identity hash for one row, for [`ScrollAnchor`].
///
/// `DefaultHasher::new()` is the FIXED-seed hasher (unlike `RandomState`), so
/// the same value hashes identically for the whole session and across runs.
pub fn stable_key(value: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Scroll-anchoring input for [`scrolled_rows`].
///
/// The raw scroll offset is a pixel value, but the display model is rebuilt
/// on every sample: a process spawning or exiting above the viewport (or a
/// tree node being expanded) used to shift every visible row by that many row
/// heights, which read as the list jumping while the scroll bar stayed put.
/// With an anchor the table re-derives the offset from row identities, so the
/// content under the viewport stays where the user was looking.
///
/// Rows merely trading places (a live CPU-load sort reorders them every
/// sample) is NOT such a shift and must leave the viewport alone; see
/// [`AnchorState::restored_offset`].
#[derive(Clone, Copy)]
pub struct ScrollAnchor<'a> {
    /// True when the caller rebuilt the row model this frame.
    pub model_changed: bool,
    /// Identity of the primary selected row, if any. The shared shift never
    /// pushes it out of view: while that row is on screen, a process
    /// spawning between the viewport top and the selection moves the
    /// viewport instead of shoving the row the user is tracking off screen.
    pub prefer_key: Option<u64>,
    /// Stable identity of row `index` in the CURRENT model. Must be unique
    /// among the rows a user can see and must survive while the row exists.
    pub key_of: &'a dyn Fn(usize) -> u64,
}

/// Per-table memory for [`scrolled_rows`] anchoring: the identities of the
/// rows that were rendered last frame, plus the viewport-relative position of
/// the first one.
#[derive(Clone, Default)]
struct AnchorState {
    /// Model index of the first key in [`AnchorState::keys`].
    base_index: usize,
    /// Viewport-relative y of that row's top (normally `<= 0`, because the
    /// first stored row is usually partially scrolled off).
    base_rel: f32,
    /// Identities of the rendered rows, top to bottom.
    keys: Vec<u64>,
}

impl AnchorState {
    /// Offset that keeps the remembered rows where the user last saw them, or
    /// `None` when the model did not move in a way the viewport may follow.
    ///
    /// The displacement is read from ALL remembered rows, never from a single
    /// one: an insert or removal above the viewport moves every remembered
    /// row by the same amount, so that shift holds a clear majority and is
    /// followed exactly. A live sort key (CPU load) instead makes rows trade
    /// places, which scatters the displacements around zero; no majority
    /// forms and the viewport stays put. Following whichever row happened to
    /// sit on top would walk the list a few rows further down on every
    /// sample, so the head of the order could not be watched at all.
    ///
    /// `prefer` names the selected row: when the majority shift would push it
    /// out of view its own displacement wins instead. `viewport_h` bounds how
    /// far the viewport may move — a row that travelled more than a screenful
    /// was reordered, not shifted by an edit, and following it would teleport
    /// the view.
    fn restored_offset(
        &self,
        key_of: &dyn Fn(usize) -> u64,
        row_count: usize,
        row_h: f32,
        viewport_h: f32,
        prefer: Option<u64>,
    ) -> Option<f32> {
        if self.keys.is_empty() {
            return None;
        }
        let prev = self.base_index as f32 * row_h - self.base_rel;
        // Parked at the very top there is no content above the viewport that
        // could shift it: the user is watching rank 1, so a row arriving
        // above the old first row must be shown, not scrolled past.
        if prev <= 0.5 {
            return Some(0.0);
        }

        // One pass over the model resolves every remembered identity.
        let slots: std::collections::HashMap<u64, usize> = self
            .keys
            .iter()
            .enumerate()
            .map(|(k, key)| (*key, k))
            .collect();
        let mut now: Vec<Option<usize>> = vec![None; self.keys.len()];
        for i in 0..row_count {
            if let Some(&k) = slots.get(&key_of(i))
                && now[k].is_none()
            {
                now[k] = Some(i);
            }
        }
        let shift_of = |k: usize, index: usize| index as isize - (self.base_index + k) as isize;
        let mut shifts: Vec<isize> = now
            .iter()
            .enumerate()
            .filter_map(|(k, index)| index.map(|index| shift_of(k, index)))
            .collect();
        if shifts.is_empty() {
            return None;
        }

        // Majority displacement: the longest run of equal shifts, counted
        // only when it covers more than half of the surviving rows.
        shifts.sort_unstable();
        let (mut common, mut best) = (0isize, 0usize);
        let mut i = 0;
        while i < shifts.len() {
            let end = shifts.partition_point(|s| *s <= shifts[i]);
            if end - i > best {
                best = end - i;
                common = shifts[i];
            }
            i = end;
        }
        let mut shift = if best * 2 > shifts.len() { common } else { 0 };

        // The selection is the row the user is tracking; the shared shift
        // must never be what pushes it off screen.
        if let Some(key) = prefer
            && let Some(&k) = slots.get(&key)
            && let Some(index) = now[k]
        {
            let top = index as f32 * row_h;
            let offset = prev + shift as f32 * row_h;
            if top < offset || top + row_h > offset + viewport_h {
                shift = shift_of(k, index);
            }
        }

        if shift == 0 {
            return None;
        }
        if shift.unsigned_abs() > (viewport_h / row_h).ceil() as usize {
            return None;
        }
        Some(prev + shift as f32 * row_h)
    }
}

/// Virtualized variant of [`scrolled_table`] for uniform fixed-height rows.
///
/// `focus_row` consumes a one-shot scroll request (type-ahead or cross-tab
/// selection) by bringing that flat row index into view vertically. It must
/// bypass `Response::scroll_to_me` for two reasons: the row may lie outside
/// the currently rendered virtualization window (the response never exists,
/// so nothing would scroll), and `scroll_to_me` always targets both axes,
/// which yanked the horizontal offset toward the full-width row.
///
/// `anchor` is optional and only repositions the viewport on the frame the
/// caller rebuilt the model; user scrolling on other frames is untouched.
/// `focus_row` wins when both are present (the user explicitly navigated).
#[allow(clippy::too_many_arguments)]
pub fn scrolled_rows(
    id: &'static str,
    ui: &mut egui::Ui,
    pal: &Palette,
    table: &mut TmTable,
    avail: f32,
    sort: Option<(usize, bool)>,
    aggregates: Option<&[String]>,
    row_count: usize,
    empty_message: Option<&str>,
    focus_row: Option<usize>,
    anchor: Option<ScrollAnchor<'_>>,
    rows: impl FnOnce(&mut egui::Ui, &TmTable, f32, f32, std::ops::Range<usize>),
) -> Option<usize> {
    // The header is painted before the body response. Create its semantic
    // parent now so both headers and rows belong to the same table.
    ui.ctx()
        .accesskit_node_builder(crate::search::content_focus_id(id), |node| {
            node.set_role(egui::accesskit::Role::Table);
            node.set_label(id);
            node.set_row_count(row_count);
            node.set_column_count(table.cols.len());
        });
    let content_w = table.total_width();
    let hdr_id = egui::Id::unique(("tm-hdrscroll", id));
    let rows_prev_x = ui
        .ctx()
        .data(|d| d.get_temp::<f32>(egui::Id::unique(("tm-rowsx", id))))
        .unwrap_or(0.0);
    let rows_prev_y = ui
        .ctx()
        .data(|d| d.get_temp::<f32>(egui::Id::unique(("tm-rowsy", id))))
        .unwrap_or(0.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    let bar_use = prev_bar_use(ui, id);
    let outer = ui.available_size_before_wrap();

    let hdr = egui::ScrollArea::horizontal()
        .id_salt(hdr_id)
        .auto_shrink(egui::Vec2b::new(false, true))
        .max_width((outer.x - bar_use.x).max(0.0))
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .content_margin(egui::Margin {
            right: BODY_PAD_RIGHT,
            ..Default::default()
        })
        .horizontal_scroll_offset(rows_prev_x)
        .show(ui, |ui| table.header(ui, pal, sort, aggregates));

    // Vertical-only minimal-move scroll target, computed against the last
    // frame's offset. The builder offset is applied on this frame only
    // (callers hand us `Some` exactly once per request).
    let row_h = table.row_h;
    // The horizontal bar's reserved lane is not viewport: counting it would
    // scroll a bottom row that far short of actually being visible.
    let viewport_h = (ui.available_height() - bar_use.y).max(row_h);
    // What the page-level keyboard layer needs for PageUp/PageDown: the row
    // span this table actually shows (see [`page_rows`]).
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::unique(("tm-rowsvh", id)), viewport_h));
    let focus_offset = focus_row.map(|row| {
        let row_top = row as f32 * row_h;
        let row_bottom = row_top + row_h;
        let target = if row_top < rows_prev_y {
            row_top
        } else if row_bottom > rows_prev_y + viewport_h {
            row_bottom - viewport_h
        } else {
            rows_prev_y // already visible
        };
        let content_h = row_h * row_count as f32;
        target.clamp(0.0, (content_h - viewport_h).max(0.0))
    });

    // Scroll anchoring: on the frame the caller rebuilt the row model, keep
    // the first previously visible row that still exists at the same viewport
    // position, so insertions/removals above the viewport cannot shift the
    // content. Skipped while a focus request is pending: that gesture asked
    // for a specific row and must not be overruled.
    let anchor_id = egui::Id::unique(("tm-rowanchor", id));
    let vertical_offset = match (focus_offset, anchor) {
        (Some(focus), _) => Some(focus),
        (None, Some(anchor)) if anchor.model_changed => {
            let prev = ui
                .ctx()
                .data(|d| d.get_temp::<AnchorState>(anchor_id))
                .unwrap_or_default();
            prev.restored_offset(
                anchor.key_of,
                row_count,
                row_h,
                viewport_h,
                anchor.prefer_key,
            )
        }
        _ => None,
    };

    let body_rect = ui.available_rect_before_wrap();
    let body_outer = body_rect.size();
    let body_focus = ui.interact(
        body_rect,
        crate::search::content_focus_id(id),
        Sense::focusable_noninteractive(),
    );
    if body_focus.has_focus() {
        let on_page = on_page(ui);
        ui.ctx().memory_mut(|memory| {
            memory.set_focus_lock_filter(
                body_focus.id,
                egui::EventFilter {
                    tab: on_page,
                    vertical_arrows: true,
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let tab_pressed = on_page
            && ui.input(|input| {
                input.key_pressed(egui::Key::Tab) && !input.modifiers.ctrl && !input.modifiers.alt
            });
        let reverse = ui.input(|input| input.modifiers.shift);
        if tab_pressed {
            if reverse {
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(egui::Id::unique(("tm-header-focus", id)));
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
            } else {
                // Toasts sit after the content; the search box starts over.
                let next = crate::app_ui::toast_stops(ui.ctx())
                    .first()
                    .copied()
                    .unwrap_or_else(|| egui::Id::unique("global-search"));
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(next);
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|input| input.consume_key(Default::default(), egui::Key::Tab));
            }
        }
    }
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::unique("tm-content-present"), id);
    });
    body_focus.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Unknown, true, id));
    if table.accesskit_enabled(ui.ctx()) {
        ui.ctx().accesskit_node_builder(body_focus.id, |node| {
            node.set_role(egui::accesskit::Role::Table);
            node.set_label(id);
            node.set_row_count(row_count);
            node.set_column_count(table.cols.len());
        });
    }
    let body = {
        let area = egui::ScrollArea::both()
            .id_salt(egui::Id::unique(("tm-rowscroll", id)))
            .auto_shrink(false)
            .content_margin(egui::Margin {
                left: 0,
                right: BODY_PAD_RIGHT,
                top: 0,
                bottom: BODY_PAD_BOTTOM,
            })
            .horizontal_scroll_offset(hdr.state.clamped_offset().x);
        let area = match vertical_offset {
            Some(y) => area.vertical_scroll_offset(y),
            None => area,
        };
        // An EMPTY filtered list must not look like an empty system: the
        // caller says so (only while a search/filter is active) and the
        // message fills the body below the still-drawn header.
        if row_count == 0
            && let Some(message) = empty_message
        {
            area.show(ui, |ui| {
                ui.set_min_height((viewport_h - BODY_PAD_BOTTOM as f32).max(row_h * 3.0));
                ui.centered_and_justified(|ui| {
                    ui.label(egui::RichText::new(message).color(pal.text_dim));
                });
            })
        } else {
            area.show_rows(ui, row_h, row_count, |ui, range| {
                rows(ui, table, avail, avail.max(content_w), range)
            })
        }
    };

    // The selected row is where the keyboard is. With none on screen a list the
    // user tabbed to would show nothing, so the body carries the ring then.
    if body_focus.has_focus() && !table.selection_painted.get() && keyboard_focus_shown(ui.ctx()) {
        ui.painter().rect_stroke(
            body_rect,
            0.0,
            Stroke::new(1.5, pal.accent),
            egui::StrokeKind::Inside,
        );
    }

    store_bar_use(ui, id, body_outer, body.inner_rect);
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::unique(("tm-rowsx", id)),
            body.state.clamped_offset().x,
        )
    });
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::unique(("tm-rowsy", id)),
            body.state.clamped_offset().y,
        )
    });

    // Remember what was on screen for the next model rebuild. The stored list
    // covers the viewport plus one row, so a removed top row can fall back to
    // the next surviving one instead of giving up on anchoring.
    if let Some(anchor) = anchor {
        let viewport_h = (body_outer.y - bar_use.y).max(row_h);
        let offset_y = body.state.clamped_offset().y.max(0.0);
        let base_index = ((offset_y / row_h).floor() as usize).min(row_count.saturating_sub(1));
        let base_rel = base_index as f32 * row_h - offset_y;
        let count =
            ((viewport_h / row_h).ceil() as usize + 1).min(row_count.saturating_sub(base_index));
        let keys = (base_index..base_index + count)
            .map(|i| (anchor.key_of)(i))
            .collect();
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                anchor_id,
                AnchorState {
                    base_index,
                    base_rel,
                    keys,
                },
            );
        });
    } else {
        ui.ctx().data_mut(|d| d.remove::<AnchorState>(anchor_id));
    }
    hdr.inner
}

#[derive(Debug, Clone)]
pub struct TmColumn {
    pub id: &'static str,
    pub label: &'static str,
    pub width: f32,
    pub default_w: f32,
    pub numeric: bool,
    pub tooltip: Option<&'static str>,
}

impl TmColumn {
    pub const fn text(id: &'static str, label: &'static str, width: f32) -> Self {
        Self {
            id,
            label,
            width,
            default_w: width,
            numeric: false,
            tooltip: None,
        }
    }
    pub const fn num(id: &'static str, label: &'static str, width: f32) -> Self {
        Self {
            id,
            label,
            width,
            default_w: width,
            numeric: true,
            tooltip: None,
        }
    }
    pub const fn with_tooltip(mut self, tooltip: &'static str) -> Self {
        self.tooltip = Some(tooltip);
        self
    }
}

struct Layout {
    cols: Vec<(f32, f32)>,
}

/// Column guide width in points: one PHYSICAL pixel at any display scale.
///
/// The header and the body paint the two halves of the same column boundary,
/// so both ask for the width through this one function — two literals would
/// drift apart at the first scale where `1.0` is not one pixel, and the seam
/// between them is exactly where that shows.
fn guide_width(ppp: f32) -> f32 {
    if ppp > 0.0 { 1.0 / ppp } else { 1.0 }
}

/// x of one heat cell's separator: its left edge on a physical pixel CENTRE.
///
/// The heat band paints its own separators OVER the row's dividers (the opaque
/// heat fill would otherwise swallow them), so inside the numeric block these
/// are the lines the user sees. They follow the same rule as the guides in
/// [`TmTable::header`] and [`TmTable::row`] for the same reason: a stroke
/// centred on the fractional value a column sum actually has splits its
/// coverage across the two pixels it straddles, which reads as a 2 px smudge
/// and no longer lines up with the guide above it.
fn heat_separator_x(cell_left: f32, ppp: f32) -> f32 {
    cell_left.round_to_pixel_center(ppp)
}

/// One value cell: its heat intensity and the text it shows.
///
/// The text BORROWS by default because a table paints its visible cells on
/// every repaint, and formatting them there re-created every string on a
/// scroll frame. Callers that already own a formatted string (`format!`, a
/// `String` from their own model) keep passing it unchanged.
#[derive(Debug, Clone)]
pub struct HeatCell<'a> {
    pub intensity: f32,
    pub text: std::borrow::Cow<'a, str>,
}

impl<'a> HeatCell<'a> {
    pub fn new(intensity: f32, text: impl Into<std::borrow::Cow<'a, str>>) -> Self {
        Self {
            intensity,
            text: text.into(),
        }
    }
}

pub fn norm(value: f64, max: f64) -> f32 {
    if max <= 0.0 {
        0.0
    } else {
        ((value / max) as f32).clamp(0.0, 1.0)
    }
}

/// One frame's row-icon answers, keyed by the row's image path.
///
/// `None` is a legitimate key: rows without an image share the platform's
/// default application icon, which is its own cache lookup.
///
/// A small VECTOR, not a map, on purpose: a table shows tens of DISTINCT images
/// per frame however many rows it has, and the hit path must not allocate or
/// copy the path — building a map key would do both on every row of every
/// repaint, which is most of what this memo exists to avoid.
type IconMemo = Vec<(Option<String>, Option<egui::TextureHandle>)>;

/// Answer `key` from the linear `memo`, resolving it on the first ask.
///
/// Kept separate from [`TmTable::row_icon`] so the "exactly one resolution per
/// distinct key, and a hit allocates nothing" contract is testable without a
/// platform or a texture.
fn memoize<V: Clone>(
    memo: &std::cell::RefCell<Vec<(Option<String>, V)>>,
    key: Option<&str>,
    resolve: impl FnOnce() -> V,
) -> V {
    // The comparison is against the BORROWED key: no path copy on a hit.
    if let Some(value) = memo
        .borrow()
        .iter()
        .find(|(cached, _)| cached.as_deref() == key)
        .map(|(_, value)| value.clone())
    {
        return value;
    }
    let value = resolve();
    // Only a miss materializes the key, and only once per distinct image.
    memo.borrow_mut()
        .push((key.map(str::to_owned), value.clone()));
    value
}

pub struct TmTable {
    pub id: &'static str,
    pub cols: Vec<TmColumn>,
    /// Height of every body row; also the virtualization unit.
    pub row_h: f32,
    /// Fill the last [`TmTable::row`] painted for selection/hover, so cells
    /// that paint an OPAQUE background (the heat band) can restore it on top
    /// of themselves instead of swallowing the highlight.
    row_overlay: std::cell::Cell<Option<Color32>>,
    /// First column index painted as an opaque heat band via [`Self::heat_cells`].
    /// When set, [`Self::row`] skips drawing redundant vertical column dividers
    /// under those columns because [`Self::heat_cells`] paints its own band and
    /// separators directly over them.
    heat_from: Option<usize>,
    /// Cached `ctx.is_accesskit_enabled()` for this frame so per-row and
    /// per-cell AccessKit hooks skip work when no screen reader is active.
    accesskit_enabled: std::cell::Cell<Option<bool>>,
    /// Last painted row, used to attach painted cell values to its accessible node.
    current_row: std::cell::Cell<Option<egui::Id>>,
    /// Whether this frame painted a selected row: the body's focus indicator.
    selection_painted: std::cell::Cell<bool>,
    layout: std::cell::RefCell<Option<Layout>>,
    dirty: bool,
    /// Full-model intrinsic widths supplied by the tab before `header()`.
    /// `None` preserves the historical default-width fallback for tables
    /// that have not yet registered an intrinsic measurement.
    auto_widths: Vec<Option<f32>>,
    /// Display indices the user may drag to reorder. Empty disables the
    /// gesture, which is the default: most tables here have a fixed layout,
    /// and a column dragged out of the numeric block would tear the heat
    /// band, which `heat_cells` paints as one contiguous span.
    reorderable: std::ops::Range<usize>,
    /// Set when a drag is released on a new slot; the owning tab consumes it
    /// with [`TmTable::take_reorder`] and rewrites its own column order.
    pending_reorder: Option<(usize, usize)>,
    /// Icon answers this table's rows already resolved THIS frame, keyed by
    /// the row's image path (`None` = the platform's default application
    /// icon). A table is built per frame, so the memo never outlives the
    /// paint that filled it; see [`TmTable::row_icon`].
    icon_memo: std::cell::RefCell<IconMemo>,
    /// Icon answers this table's rows asked for THIS frame, and how many of
    /// them the memo above did not have to resolve. Reported once per second
    /// by `TASKMAN_INPUT_STATS=1`: the difference is the memo's effect on a
    /// real machine, where a process list repeats one image across many rows.
    icon_calls: std::cell::Cell<u64>,
    icon_lookups: std::cell::Cell<u64>,
    /// Clipped-text measurements [`TmTable::text_cell`] performed this frame.
    /// A dense list that measures every cell pays a text layout per visible
    /// cell on every repaint; the tally makes that visible in the
    /// `TASKMAN_INPUT_STATS=1` summary.
    text_measures: std::cell::Cell<u64>,
}

impl TmTable {
    pub fn new(
        id: &'static str,
        cols: Vec<TmColumn>,
        saved: Option<&std::collections::BTreeMap<String, f32>>,
    ) -> Self {
        let mut t = Self {
            reorderable: 0..0,
            pending_reorder: None,
            current_row: std::cell::Cell::new(None),
            selection_painted: std::cell::Cell::new(false),
            icon_memo: std::cell::RefCell::new(IconMemo::new()),
            icon_calls: std::cell::Cell::new(0),
            icon_lookups: std::cell::Cell::new(0),
            text_measures: std::cell::Cell::new(0),
            id,
            auto_widths: vec![None; cols.len()],
            cols,
            row_h: ROW_H,
            row_overlay: std::cell::Cell::new(None),
            heat_from: None,
            accesskit_enabled: std::cell::Cell::new(None),
            layout: std::cell::RefCell::new(None),
            dirty: false,
        };
        if let Some(saved) = saved {
            for c in t.cols.iter_mut() {
                if let Some(w) = saved.get(c.id)
                    && (MIN_COL_W..=MAX_COL_W).contains(w)
                {
                    c.width = *w;
                }
            }
        }
        t
    }

    /// Switch this table to a different row height (see [`ROW_H_DENSE`]).
    pub fn with_row_height(mut self, row_h: f32) -> Self {
        self.row_h = row_h;
        self
    }

    /// Mark columns `from..` as painted via [`Self::heat_cells`] so [`Self::row`]
    /// skips drawing column dividers underneath the opaque heat band.
    pub fn with_heat_from(mut self, from: usize) -> Self {
        self.heat_from = Some(from);
        self
    }

    #[inline]
    fn accesskit_enabled(&self, ctx: &egui::Context) -> bool {
        if let Some(enabled) = self.accesskit_enabled.get() {
            return enabled;
        }
        let enabled = ctx.is_accesskit_enabled();
        self.accesskit_enabled.set(Some(enabled));
        enabled
    }

    pub fn stored_widths(&self) -> std::collections::BTreeMap<String, f32> {
        self.cols
            .iter()
            .map(|c| (c.id.to_string(), c.width))
            .collect()
    }

    pub fn changed_this_frame(&self) -> bool {
        self.dirty
    }

    /// Size column `col` to its content, or to its default width while the tab
    /// registered no measurement.
    fn fit_column(&mut self, col: usize) {
        if let Some(column) = self.cols.get_mut(col) {
            column.width = self.auto_widths[col]
                .unwrap_or(column.default_w)
                .clamp(MIN_COL_W, MAX_COL_W);
            self.layout.borrow_mut().take();
            self.dirty = true;
        }
    }

    /// Register the exact intrinsic width that separator double-click should
    /// apply to column `i`. The caller should include header/cell padding and
    /// decorations (icons/tree indentation) in `width`.
    pub fn set_auto_fit_width(&mut self, i: usize, width: f32) {
        if let Some(slot) = self.auto_widths.get_mut(i) {
            *slot = Some(width.clamp(MIN_COL_W, MAX_COL_W));
        }
    }

    /// Push every measured intrinsic width (one per visible column, in
    /// display order) into the auto-fit slots. Only worth measuring when
    /// [`auto_fit_wanted`] says this frame can consume them. Shared so each tab does not
    /// re-implement the enumerate/ceil/set loop.
    pub fn apply_auto_fit(&mut self, widths: impl IntoIterator<Item = f32>) {
        for (i, width) in widths.into_iter().enumerate() {
            self.set_auto_fit_width(i, width.ceil());
        }
    }

    pub fn col_width(&self, i: usize) -> f32 {
        self.cols
            .get(i)
            .map_or(MIN_COL_W, |c| c.width.max(MIN_COL_W))
    }

    pub fn total_width(&self) -> f32 {
        self.cols.iter().map(|c| c.width.max(MIN_COL_W)).sum()
    }

    fn ensure_layout(&self) {
        let mut slot = self.layout.borrow_mut();
        if slot.is_some() {
            return;
        }
        let mut cols = Vec::with_capacity(self.cols.len());
        let mut x = 0.0f32;
        for c in &self.cols {
            let w = c.width.max(MIN_COL_W);
            cols.push((x, w));
            x += w;
        }
        *slot = Some(Layout { cols });
    }

    /// Display indices of the numeric columns, in order.
    ///
    /// The header's aggregate row is positional against exactly this
    /// sequence, so every caller that lays out aggregates must walk it rather
    /// than assume "the columns after the first two". `Aggregates::strings`
    /// is shared by tables with different column counts, and indexing by hand
    /// ran the Users page off the end of its own width array.
    pub fn numeric_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.cols
            .iter()
            .enumerate()
            .filter(|(_, col)| col.numeric)
            .map(|(i, _)| i)
    }

    /// Allow the user to drag the columns in `range` into a different order.
    pub fn reorderable(mut self, range: std::ops::Range<usize>) -> Self {
        self.reorderable = range;
        self
    }

    /// Take a completed reorder gesture: move the column at `.0` so it sits
    /// at display index `.1`.
    pub fn take_reorder(&mut self) -> Option<(usize, usize)> {
        self.pending_reorder.take()
    }

    pub fn col_rect(&self, i: usize, row: Rect) -> Rect {
        self.ensure_layout();
        let l = self.layout.borrow();
        let Some(l) = l.as_ref() else { return row };
        match l.cols.get(i) {
            Some(&(x, w)) => Rect::from_min_max(
                Pos2::new(row.left() + x, row.top()),
                Pos2::new(row.left() + x + w, row.bottom()),
            ),
            None => row,
        }
    }

    fn numeric_span(&self, row: Rect, from: usize) -> Rect {
        let left = self.col_rect(from, row).left();
        Rect::from_min_max(
            Pos2::new(left, row.top()),
            Pos2::new(row.right(), row.bottom()),
        )
    }

    fn boundary_x(&self, rect: Rect, i: usize) -> f32 {
        self.ensure_layout();
        let l = self.layout.borrow();
        let off = l
            .as_ref()
            .and_then(|l| l.cols.get(i))
            .map_or(0.0, |&(x, _)| x);
        rect.left() + off
    }

    /// Left edge of the header cell for column `i`, accumulated from the live
    /// column widths the way the header walks its cells.
    ///
    /// Deliberately computed from `col_width` instead of read out of the cached
    /// [`Self::boundary_x`] layout: the header guide and the body divider draw
    /// the same column boundary, and any future stretch/fit inside
    /// `ensure_layout` would move the body's edge away from the header's
    /// silently. Kept as its own function so a test can pin the two against
    /// each other without painting a frame.
    fn header_column_x(&self, rect: Rect, i: usize) -> f32 {
        let mut x = rect.left();
        for index in 0..i {
            x += self.col_width(index);
        }
        x
    }

    pub fn header(
        &mut self,
        ui: &mut egui::Ui,
        pal: &Palette,
        sort: Option<(usize, bool)>,
        aggregates: Option<&[String]>,
    ) -> Option<usize> {
        let h = if aggregates.is_some() {
            HEADER_H
        } else {
            HEADER_H1
        };
        self.layout.borrow_mut().take();
        let table_id = egui::Id::unique(("tmtable", self.id));
        let total_w = self.total_width();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(total_w, h), Sense::hover());
        let header_id = egui::Id::unique(("tm-header-focus", self.id));
        let ak = self.accesskit_enabled(ui.ctx());
        if ak {
            ui.ctx()
                .register_accesskit_parent(header_id, crate::search::content_focus_id(self.id));
        }
        let header_resp = ui.interact(rect, header_id, Sense::focusable_noninteractive());
        if ak {
            ui.ctx().register_accesskit_parent(
                header_resp.id,
                crate::search::content_focus_id(self.id),
            );
        }
        let painter = ui.painter_at(rect.expand(2.0));
        let mut clicked = None;
        self.dirty = false;
        let header_focused = header_resp.has_focus();
        let active_key = egui::Id::unique(("tm-header-active", self.id));
        let previous = ui
            .ctx()
            .data(|data| data.get_temp::<&'static str>(active_key));
        let mut active = previous
            .and_then(|key| self.cols.iter().position(|column| column.id == key))
            .unwrap_or(0);
        if header_focused {
            let on_page = on_page(ui);
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    header_resp.id,
                    egui::EventFilter {
                        tab: on_page,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let (left, right, down, enter, space, modifiers) = ui.input(|input| {
                (
                    input.key_pressed(egui::Key::ArrowLeft),
                    input.key_pressed(egui::Key::ArrowRight),
                    input.key_pressed(egui::Key::ArrowDown),
                    input.key_pressed(egui::Key::Enter),
                    input.key_pressed(egui::Key::Space),
                    input.modifiers,
                )
            });
            let tab_pressed = on_page
                && ui.input(|input| {
                    input.key_pressed(egui::Key::Tab)
                        && !input.modifiers.ctrl
                        && !input.modifiers.alt
                });
            let reverse = ui.input(|input| input.modifiers.shift);
            if tab_pressed && !reverse {
                ui.memory_mut(|memory| {
                    memory.request_focus(crate::search::content_focus_id(self.id));
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|input| input.consume_key(Default::default(), egui::Key::Tab));
            } else if tab_pressed && reverse {
                let last_toolbar = ui.ctx().data(|d| {
                    d.get_temp::<Vec<(egui::Id, f32)>>(egui::Id::unique("tm-toolbar-focus-items"))
                        .and_then(|items| {
                            let mut sorted = items;
                            sorted.sort_by(|l, r| l.1.total_cmp(&r.1));
                            sorted.last().map(|item| item.0)
                        })
                });
                let target =
                    last_toolbar.unwrap_or_else(|| egui::Id::unique("tm-sidebar-settings"));
                ui.memory_mut(|memory| {
                    memory.request_focus(target);
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
            } else if down && !modifiers.any() {
                ui.memory_mut(|memory| {
                    memory.request_focus(crate::search::content_focus_id(self.id));
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|input| input.consume_key(Default::default(), egui::Key::ArrowDown));
            } else if left || right {
                let step = if right { 1isize } else { -1 };
                if modifiers.ctrl {
                    let amount = if modifiers.shift {
                        KB_RESIZE_STEP_LARGE
                    } else {
                        KB_RESIZE_STEP
                    };
                    if let Some(column) = self.cols.get_mut(active) {
                        column.width =
                            (column.width + amount * step as f32).clamp(MIN_COL_W, MAX_COL_W);
                        self.layout.borrow_mut().take();
                        self.dirty = true;
                    }
                } else if modifiers.alt {
                    let to = active.saturating_add_signed(step);
                    if self.reorderable.contains(&active) && self.reorderable.contains(&to) {
                        self.pending_reorder = Some((active, to));
                    }
                } else if !modifiers.any() {
                    active = active
                        .saturating_add_signed(step)
                        .min(self.cols.len().saturating_sub(1));
                }
                ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                ui.input_mut(|input| {
                    input.consume_key(modifiers, egui::Key::ArrowLeft);
                    input.consume_key(modifiers, egui::Key::ArrowRight);
                });
            } else if enter && modifiers.command {
                self.fit_column(active);
                ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
            } else if enter || space {
                clicked = Some(active);
                ui.input_mut(|input| {
                    input.consume_key(Default::default(), egui::Key::Enter);
                    input.consume_key(Default::default(), egui::Key::Space);
                });
            }
        }
        if let Some(column) = self.cols.get(active) {
            ui.ctx()
                .data_mut(|data| data.insert_temp(active_key, column.id));
            header_resp
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Unknown, true, column.label));
            if ak {
                ui.ctx().accesskit_node_builder(header_resp.id, |node| {
                    node.set_role(egui::accesskit::Role::ColumnHeader);
                    node.set_label(column.label);
                    node.set_column_index(active);
                });
            }
        }
        let mut agg_idx = 0usize;

        let mut bounds: Vec<f32> = (0..self.cols.len())
            .map(|i| self.boundary_x(rect, i))
            .collect();
        bounds.push(rect.left() + total_w);

        // Column drag-reorder. The source is remembered in context memory
        // rather than on `self`, because the table is rebuilt from scratch
        // every frame while the pointer is still down.
        let drag_id = table_id.with("reorder-from");
        let dragging_col: Option<usize> = if self.reorderable.is_empty() {
            None
        } else {
            ui.ctx().data(|d| d.get_temp::<usize>(drag_id))
        };
        let drop_target = dragging_col.and_then(|from| {
            let pointer = ui.ctx().pointer_latest_pos()?;
            Some(self.drop_slot(rect, &bounds, pointer.x).unwrap_or(from))
        });

        // The header's guides follow the body dividers' rule: one physical
        // pixel wide, on a pixel centre. The header sits directly on the
        // body, so a guide that is a point wide and half a pixel off makes
        // the same boundary kink at the seam between them.
        let ppp = ui.ctx().pixels_per_point();
        let ppp = if ppp > 0.0 { ppp } else { 1.0 };

        for (i, col) in self.cols.iter().enumerate() {
            let w = self.col_width(i);
            let x = self.header_column_x(rect, i);
            let cell =
                Rect::from_min_max(Pos2::new(x, rect.top()), Pos2::new(x + w, rect.bottom()));

            let movable = self.reorderable.contains(&i);
            let sense = if movable {
                Sense::CLICK | Sense::DRAG
            } else {
                Sense::CLICK
            };
            let mut resp = ui.interact(cell, table_id.with(("hdr", col.id)), sense);
            if let Some(tip) = col.tooltip
                && dragging_col.is_none()
            {
                resp = resp.on_hover_text(tip);
            }
            if resp.hovered() {
                painter.rect_filled(cell, 0.0, Color32::from_white_alpha(6));
            }
            // The active column within the header's single roving Tab stop.
            if header_focused && active == i {
                painter.rect_stroke(
                    cell,
                    0.0,
                    Stroke::new(1.5, pal.accent),
                    egui::StrokeKind::Inside,
                );
            }
            if resp.clicked() {
                clicked = Some(i);
                active = i;
                ui.ctx()
                    .data_mut(|data| data.insert_temp(active_key, col.id));
                ui.memory_mut(|memory| memory.request_focus(header_resp.id));
            }
            if movable {
                if resp.drag_started() {
                    ui.ctx().data_mut(|d| d.insert_temp(drag_id, i));
                }
                if resp.dragged() || resp.drag_stopped() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                }
            }
            if dragging_col == Some(i) {
                // The column being carried, dimmed so the insertion marker
                // rather than the cursor reads as the answer.
                painter.rect_filled(cell, 0.0, pal.accent.gamma_multiply(0.18));
            }

            if i > 0 {
                let gx = x.round_to_pixel_center(ppp);
                painter.line_segment(
                    [
                        Pos2::new(gx, rect.top() + 4.0),
                        Pos2::new(gx, rect.bottom() - 4.0),
                    ],
                    Stroke::new(guide_width(ppp), pal.stroke),
                );
            }

            let two_line = aggregates.is_some() && col.numeric;
            let label_y = if two_line {
                cell.bottom() - 13.0
            } else {
                cell.center().y
            };
            let align = if col.numeric {
                Align2::RIGHT_CENTER
            } else {
                Align2::LEFT_CENTER
            };
            let tx = if col.numeric {
                cell.right() - 10.0
            } else {
                cell.left() + 10.0
            };
            if col.numeric {
                agg_idx += 1;
            }

            let sorted = sort.filter(|(si, _)| *si == i);
            if two_line
                && agg_idx > 0
                && let Some(agg) = aggregates.and_then(|a| a.get(agg_idx - 1))
            {
                let agg_x = if sorted.is_some() {
                    cell.right() - 28.0
                } else {
                    cell.right() - 10.0
                };
                painter.text(
                    Pos2::new(agg_x, cell.top() + 19.0),
                    Align2::RIGHT_CENTER,
                    agg,
                    FontId::proportional(FONT_AGG),
                    pal.text,
                );
            }

            let label_painter = ui.painter_at(cell);
            let label_galley = label_painter.layout_no_wrap(
                col.label.to_owned(),
                FontId::proportional(FONT_HDR_LABEL),
                pal.text_dim,
            );
            if let Some((_, asc)) = sorted {
                // Beside the label, except where it has the aggregate's line to
                // itself.
                let cx = if two_line {
                    cell.right() - 16.0
                } else if col.numeric {
                    tx - label_galley.size().x - 9.0
                } else {
                    tx + label_galley.size().x + 9.0
                };
                let cy = if two_line {
                    cell.top() + 19.0
                } else {
                    cell.top() + 10.0
                };
                caret(painter.clone(), Pos2::new(cx, cy), asc, pal.text_dim);
            }

            let label_pos = align
                .anchor_size(Pos2::new(tx, label_y), label_galley.size())
                .min;
            label_painter.galley(label_pos, label_galley, pal.text_dim);
        }

        for (i, &bx) in bounds.iter().enumerate().skip(1) {
            let handle = Rect::from_min_max(
                Pos2::new(bx - 6.0, rect.top()),
                Pos2::new(bx + 6.0, rect.bottom()),
            );
            let rresp = ui.interact(
                handle,
                table_id.with(("resize", self.cols[i - 1].id)),
                Sense::DRAG,
            );
            if rresp.hovered() || rresp.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
            if rresp.hovered() && !rresp.dragged() {
                painter.line_segment(
                    [
                        Pos2::new(bounds[i], rect.top() + 3.0),
                        Pos2::new(bounds[i], rect.bottom() - 3.0),
                    ],
                    Stroke::new(1.5, pal.accent.gamma_multiply(0.6)),
                );
            }

            if rresp.dragged() {
                let dx = rresp.drag_delta().x;
                if dx != 0.0 {
                    let current = self.col_width(i - 1);
                    self.cols[i - 1].width = (current + dx).clamp(MIN_COL_W, MAX_COL_W);
                    self.layout.borrow_mut().take();
                    self.dirty = true;
                }
            }

            // A drag-only response does not receive click flags, so inspect
            // the pointer's second press directly while it rests on the
            // separator. Full-model widths are supplied by each table tab.
            if rresp.hovered()
                && ui
                    .ctx()
                    .input(|i| i.pointer.button_double_clicked(PointerButton::Primary))
            {
                self.fit_column(i - 1);
            }
        }

        // Where the carried column would land. Drawn after the cells so the
        // marker is never painted over by the header it sits between.
        if let (Some(from), Some(to)) = (dragging_col, drop_target)
            && from != to
        {
            let edge = if to > from {
                bounds[to + 1]
            } else {
                bounds[to]
            };
            painter.line_segment(
                [
                    Pos2::new(edge, rect.top() + 2.0),
                    Pos2::new(edge, rect.bottom() - 2.0),
                ],
                Stroke::new(2.5, pal.accent),
            );
        }
        // The release can land anywhere, including outside the header, so the
        // gesture ends on the global pointer state rather than on a response.
        if dragging_col.is_some() && ui.ctx().input(|i| i.pointer.any_released()) {
            if let (Some(from), Some(to)) = (dragging_col, drop_target)
                && from != to
            {
                self.pending_reorder = Some((from, to));
            }
            ui.ctx().data_mut(|d| d.remove::<usize>(drag_id));
        }

        painter.line_segment(
            [
                Pos2::new(rect.left(), rect.bottom()),
                Pos2::new(rect.right(), rect.bottom()),
            ],
            Stroke::new(1.0, pal.stroke),
        );

        let focused_now = ui.memory(|memory| memory.has_focus(header_resp.id));
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique(("tm-hdrfocus", self.id)), focused_now));

        clicked
    }

    /// The column the keyboard is on while the header has the focus, for a page
    /// that scrolls the table sideways itself.
    pub fn focused_column(&self, ctx: &egui::Context) -> Option<usize> {
        let header = egui::Id::unique(("tm-header-focus", self.id));
        if !ctx.memory(|memory| memory.has_focus(header)) {
            return None;
        }
        let active = ctx.data(|data| {
            data.get_temp::<&'static str>(egui::Id::unique(("tm-header-active", self.id)))
        })?;
        self.cols.iter().position(|column| column.id == active)
    }

    /// Display slot the pointer is over, clamped into the reorderable range.
    ///
    /// Clamping rather than rejecting: dragging a column left past a pinned
    /// one should park it at the first movable slot, not cancel the gesture.
    fn drop_slot(&self, rect: Rect, bounds: &[f32], pointer_x: f32) -> Option<usize> {
        if self.reorderable.is_empty() {
            return None;
        }
        let first = self.reorderable.start;
        let last = self.reorderable.end - 1;
        if pointer_x < rect.left() {
            return Some(first);
        }
        let slot = (0..self.cols.len())
            .find(|i| bounds.get(i + 1).is_some_and(|edge| pointer_x < *edge))
            .unwrap_or(self.cols.len() - 1);
        Some(slot.clamp(first, last))
    }

    /// One body row. `key` must identify the row's OWNER (pid + start time,
    /// base address, session id, …), never the position in the list: the
    /// response id is what egui keys a row's open context-menu popup to, and
    /// a live list re-sorts underneath an open menu — an index-derived id
    /// would hand the menu to whatever next lands in the slot.
    ///
    /// Rows are children of the table's single keyboard stop. Selection is
    /// exposed through AccessKit, while the table body owns keyboard focus.
    pub fn row(
        &self,
        ui: &mut egui::Ui,
        pal: &Palette,
        selected: bool,
        key: impl std::hash::Hash + std::fmt::Debug,
    ) -> (Rect, egui::Response) {
        self.row_inner(ui, pal, selected, key, true)
    }

    /// Like [`Self::row`], without column divider lines — for group heading
    /// rows that span all columns (keeps transparent Mica backgrounds clean
    /// without overpainting an opaque patch over dividers).
    pub fn row_without_guides(
        &self,
        ui: &mut egui::Ui,
        pal: &Palette,
        selected: bool,
        key: impl std::hash::Hash + std::fmt::Debug,
    ) -> (Rect, egui::Response) {
        self.row_inner(ui, pal, selected, key, false)
    }

    fn row_inner(
        &self,
        ui: &mut egui::Ui,
        pal: &Palette,
        selected: bool,
        key: impl std::hash::Hash + std::fmt::Debug,
        draw_guides: bool,
    ) -> (Rect, egui::Response) {
        let total_w = self.total_width();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(total_w, self.row_h), Sense::hover());
        let resp = ui.interact(
            rect,
            egui::Id::unique(self.id).with(key),
            Sense::CLICK.union(Sense::hover()),
        );
        self.current_row.set(Some(resp.id));
        if selected {
            self.selection_painted.set(true);
        }
        if self.accesskit_enabled(ui.ctx()) {
            ui.ctx()
                .register_accesskit_parent(resp.id, crate::search::content_focus_id(self.id));
            ui.ctx().accesskit_node_builder(resp.id, |node| {
                node.set_role(egui::accesskit::Role::Row);
                node.set_selected(selected);
            });
            if selected {
                ui.ctx()
                    .accesskit_node_builder(crate::search::content_focus_id(self.id), |node| {
                        node.set_active_descendant(resp.id.accesskit_id());
                    });
            }
        }
        if resp.clicked() || resp.secondary_clicked() {
            ui.ctx().memory_mut(|memory| {
                memory.request_focus(crate::search::content_focus_id(self.id))
            });
        }
        let painter = ui.painter_at(rect.expand(2.0));
        let table_has_focus = ui.memory(|m| m.has_focus(crate::search::content_focus_id(self.id)));
        // Remember the fill so [`TmTable::heat_cells`] can restore it ON TOP
        // of its opaque blue band; without that the highlight stopped dead at
        // the first value column and only the name area lit up on hover.
        let overlay = if selected {
            if table_has_focus {
                Some(pal.accent.gamma_multiply(0.24))
            } else {
                Some(pal.accent.gamma_multiply(0.10))
            }
        } else if resp.hovered() {
            Some(row_hover_fill(pal))
        } else {
            None
        };
        self.row_overlay.set(overlay);
        if let Some(fill) = overlay {
            painter.rect_filled(rect, 0.0, fill);
        }
        if selected && table_has_focus {
            let pill_h = (rect.height() - 8.0).max(4.0);
            let pill = Rect::from_min_size(
                Pos2::new(rect.left(), rect.center().y - pill_h * 0.5),
                egui::vec2(3.0, pill_h),
            );
            painter.rect_filled(pill, 1.5, pal.accent);
        }
        // Carry the header's column boundaries through the body. Native
        // Task Manager keeps these guides very quiet, but without them wide
        // text tables are unnecessarily hard to scan horizontally. One
        // physical pixel wide, on a pixel CENTRE: the boundary is a sum of
        // fractional column widths, and a stroke centred on such a value
        // splits its coverage between the two pixels it straddles, so the
        // dividers read as 2 px smudges instead of crisp lines (the rule the
        // chart hairlines follow). The guard only keeps a degenerate scale
        // from producing a non-finite coordinate.
        if draw_guides {
            let ppp = ui.ctx().pixels_per_point();
            let ppp = if ppp > 0.0 { ppp } else { 1.0 };
            let guide_end = self
                .heat_from
                .unwrap_or(self.cols.len())
                .min(self.cols.len());
            for i in 1..guide_end {
                let x = self.boundary_x(rect, i).round_to_pixel_center(ppp);
                painter.line_segment(
                    [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                    Stroke::new(guide_width(ppp), pal.stroke.gamma_multiply(0.72)),
                );
            }
        }
        (rect, resp)
    }

    /// Narrow the pointer-move skip region to whichever column cell of
    /// `row_rect` currently contains the pointer.
    pub fn set_hovered_cell_stable_rect(&self, ctx: &egui::Context, row_rect: Rect) {
        let Some(pos) = ctx.pointer_latest_pos() else {
            return;
        };
        let mut hit = None;
        for col in 0..self.cols.len() {
            let cell = self.col_rect(col, row_rect);
            if cell.contains(pos) {
                hit = Some(cell);
                break;
            }
        }
        egui_winit::set_pointer_stable_rect(ctx, hit.unwrap_or(Rect::NOTHING));
    }

    /// Name and one-based position of a visible row. The row key is deliberately
    /// separate: it identifies ownership, while this label is what a reader says.
    pub fn describe_row(&self, ui: &egui::Ui, response: &egui::Response, name: &str, index: usize) {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Unknown, true, name));
        if !self.accesskit_enabled(ui.ctx()) {
            return;
        }
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Row);
            node.set_label(name);
            node.set_row_index(index);
        });
    }

    /// Expose a cell of the row painted last to a screen reader. The cell
    /// painters do this themselves; only a caller that draws its own needs it.
    pub fn describe_cell(&self, ui: &egui::Ui, column: usize, value: &str) {
        if !self.accesskit_enabled(ui.ctx()) {
            return;
        }
        let Some(id) = self.current_row.get() else {
            return;
        };
        let Some(spec) = self.cols.get(column) else {
            return;
        };
        let label = spec.label;
        let cell_id = id.with(("cell", spec.id));
        ui.ctx().register_accesskit_parent(cell_id, id);
        ui.ctx().accesskit_node_builder(cell_id, |node| {
            node.set_role(egui::accesskit::Role::Cell);
            node.set_label(label);
            node.set_value(value);
            node.set_column_index(column);
        });
        ui.ctx().accesskit_node_builder(id, |node| {
            let mut description = node.description().unwrap_or_default().to_owned();
            if !description.is_empty() {
                description.push_str(", ");
            }
            description.push_str(label);
            description.push_str(": ");
            description.push_str(value);
            node.set_description(description);
        });
    }

    /// Re-apply the SELECTED fill for the row that was just painted. A click's
    /// response arrives only AFTER [`Self::row`] chose the fill from the
    /// pre-click selection, so the freshly clicked row would otherwise light
    /// up one frame late. Paints the selection fill over the row again and
    /// re-arms the overlay so [`Self::heat_cells`] re-applies it over the
    /// numeric band it paints later in the same row pass.
    pub fn repaint_row_selected(&self, ui: &egui::Ui, pal: &Palette, rect: Rect) {
        let fill = pal.accent.gamma_multiply(0.22);
        ui.painter_at(rect.expand(2.0)).rect_filled(rect, 0.0, fill);
        self.row_overlay.set(Some(fill));
    }

    /// Paint a left-aligned text cell clipped to its column in a single
    /// layout pass. Returns whether the text was clipped by the cell — the
    /// caller can turn that into a full-value hover tooltip on the row
    /// response.
    pub fn text_cell(
        &self,
        ui: &egui::Ui,
        row: Rect,
        i: usize,
        text: &str,
        pal: &Palette,
        dim: bool,
    ) -> bool {
        let cell = self.col_rect(i, row);
        self.text_measures.set(self.text_measures.get() + 1);
        let color = if dim { pal.text_dim } else { pal.text };
        let text_w =
            self.paint_cell_with_font(ui, cell, i, text, FontId::proportional(FONT_ROW), color);
        text_w + 10.0 > cell.width()
    }

    /// Left-aligned monospace text cell (e.g. hex start addresses) clipped to
    /// its column in a single layout pass.
    pub fn mono_cell(
        &self,
        ui: &egui::Ui,
        row: Rect,
        i: usize,
        text: &str,
        pal: &Palette,
        dim: bool,
    ) -> bool {
        let cell = self.col_rect(i, row);
        self.text_measures.set(self.text_measures.get() + 1);
        let color = if dim { pal.text_dim } else { pal.text };
        let text_w =
            self.paint_cell_with_font(ui, cell, i, text, FontId::monospace(FONT_ROW), color);
        text_w + 10.0 > cell.width()
    }

    /// [`Self::text_cell`] for callers that only consume the clipped-text
    /// answer under the pointer. Both variants paint identically in one
    /// layout pass; this variant leaves the explicit measurement counter
    /// untouched.
    pub fn text_cell_unmeasured(
        &self,
        ui: &egui::Ui,
        row: Rect,
        i: usize,
        text: &str,
        pal: &Palette,
        dim: bool,
    ) {
        let color = if dim { pal.text_dim } else { pal.text };
        let _ = self.paint_cell_with_font(
            ui,
            self.col_rect(i, row),
            i,
            text,
            FontId::proportional(FONT_ROW),
            color,
        );
    }

    fn paint_cell_with_font(
        &self,
        ui: &egui::Ui,
        cell: Rect,
        i: usize,
        text: &str,
        font: FontId,
        color: Color32,
    ) -> f32 {
        self.describe_cell(ui, i, text);
        let painter = ui.painter_at(cell);
        let galley = painter.layout_no_wrap(text.to_owned(), font, color);
        let width = galley.size().x;
        let pos = Align2::LEFT_CENTER
            .anchor_size(
                Pos2::new(cell.left() + 10.0, cell.center().y),
                galley.size(),
            )
            .min;
        painter.galley(pos, galley, color);
        width
    }

    /// Paint the blue value band for the numeric columns starting at `from`.
    ///
    /// Every cell is filled, always: intensity only picks a point on the
    /// [`crate::theme::heat_blue`] gradient, whose floor is `heat_base`. An
    /// idle process therefore shows a pale blue cell instead of a hole in the
    /// band -- native Task Manager has no uncolored value cells either.
    pub fn heat_cells(
        &self,
        ui: &egui::Ui,
        pal: &Palette,
        row: Rect,
        from: usize,
        cells: &[HeatCell<'_>],
    ) {
        let painter = ui.painter_at(row.expand(2.0));
        let ppp = ui.ctx().pixels_per_point();
        let ppp = if ppp > 0.0 { ppp } else { 1.0 };
        let ak = self.accesskit_enabled(ui.ctx());
        // Emit all solid heat rects before the separator lines so the renderer
        // does not flush geometry batches between every adjacent cell.
        for (k, cell_data) in cells.iter().enumerate() {
            if ak {
                self.describe_cell(ui, from + k, &cell_data.text);
            }
            let cell = self.col_rect(from + k, row);
            painter.rect_filled(cell, 0.0, crate::theme::heat_blue(pal, cell_data.intensity));
        }
        let sep_stroke = Stroke::new(guide_width(ppp), pal.heat_sep);
        for k in 0..cells.len() {
            let cell = self.col_rect(from + k, row);
            let sep_x = heat_separator_x(cell.left(), ppp);
            painter.line_segment(
                [Pos2::new(sep_x, row.top()), Pos2::new(sep_x, row.bottom())],
                sep_stroke,
            );
        }
        // Re-apply the row's selection/hover fill over the band we just
        // painted, then the value texts on top of that.
        if let Some(fill) = self.row_overlay.get() {
            painter.rect_filled(self.numeric_span(row, from), 0.0, fill);
        }
        for (k, cell_data) in cells.iter().enumerate() {
            if cell_data.text.is_empty() {
                continue;
            }
            let cell = self.col_rect(from + k, row);
            let text: &str = cell_data.text.as_ref();
            ui.painter_at(cell).text(
                Pos2::new(cell.right() - 10.0, cell.center().y),
                Align2::RIGHT_CENTER,
                text,
                FontId::proportional(FONT_ROW),
                pal.text,
            );
        }
    }

    pub fn chevron(
        &self,
        ui: &egui::Ui,
        row: Rect,
        expanded: bool,
        enabled: bool,
        pal: &Palette,
        seed: egui::Id,
    ) -> bool {
        let c = Pos2::new(row.left() + 16.0, row.center().y);
        let hit = Rect::from_center_size(c, egui::vec2(24.0, self.row_h));
        // Non-focusable like its row: expansion lives on the tree's
        // Left/Right keys, not on a focus ring per row (see [`TmTable::row`]).
        let resp = ui.interact(hit, seed.with("chev"), Sense::CLICK);
        if enabled {
            let icon = if expanded {
                icons::Icon::ChevronDown
            } else {
                icons::Icon::ChevronRight
            };
            let mut r = hit;
            r.set_left(c.x - 9.0);
            r.set_right(c.x + 9.0);
            let inset = ((self.row_h - 16.0) * 0.5).max(0.0);
            icons::draw_at(ui, r.shrink2(egui::vec2(0.0, inset)), icon, pal.text_dim);
        }
        resp.clicked()
    }

    /// Resolve one row's icon, asking [`crate::icon_cache::IconCache`] at most
    /// once per distinct image per frame.
    ///
    /// The resolver is not free per call: it takes the context and two cache
    /// locks, and a row with no usable image runs a SECOND full lookup for the
    /// platform's default icon. A process list repeats one image across many
    /// rows — a browser's helpers, every `svchost.exe`, every kernel thread —
    /// so a per-row call re-answers the same question dozens of times per
    /// frame. The answer cannot change inside one frame either: extraction is
    /// asynchronous and only turns a pending image into a ready one BETWEEN
    /// frames. The table is built per frame, so this memo dies with it.
    pub fn row_icon(
        &self,
        ctx: &egui::Context,
        icons: &crate::icon_cache::IconCache,
        actions: &std::sync::Arc<dyn tm_platform::actions::PlatformActions>,
        path: Option<&str>,
    ) -> Option<egui::TextureHandle> {
        self.icon_calls.set(self.icon_calls.get() + 1);
        memoize(&self.icon_memo, path, || {
            self.icon_lookups.set(self.icon_lookups.get() + 1);
            icons.icon_or_default(ctx, actions, path)
        })
    }

    /// `(rows that reused an answer, icon cache lookups)` for this frame's
    /// table. Feeds the `TASKMAN_INPUT_STATS=1` summary.
    pub fn icon_memo_counts(&self) -> (u64, u64) {
        let lookups = self.icon_lookups.get();
        (self.icon_calls.get().saturating_sub(lookups), lookups)
    }

    /// Clipped-text measurements this frame's table performed; the same
    /// summary reports it. Callers that only consume the answer under the
    /// pointer use [`Self::text_cell_unmeasured`] and keep it near zero.
    pub fn text_measure_count(&self) -> u64 {
        self.text_measures.get()
    }

    /// Side of a row's icon. The gap around it stays when rows are compact.
    pub fn icon_side(&self) -> f32 {
        18.0f32.min(self.row_h - 6.0)
    }

    /// Paint a row's icon from `tex`.
    ///
    /// `tex` always comes from the platform's icon layer
    /// ([`crate::icon_cache::IconCache::icon_or_default`]) — the real
    /// application icon or the OS's default one. There is no drawn fallback
    /// here on purpose: an icon placeholder of our own would fight the OS icon
    /// theme, so an unavailable icon leaves the cell empty.
    pub fn icon_cell(&self, ui: &egui::Ui, row: Rect, tex: Option<&egui::TextureHandle>) {
        let side = self.icon_side();
        let r = Rect::from_center_size(
            Pos2::new(row.left() + 38.0, row.center().y),
            egui::vec2(side, side),
        );
        let Some(tex) = tex else {
            return;
        };
        ui.painter_at(row).image(
            tex.id(),
            r,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }
}

/// Whether the table belongs to a page rather than to a dialog. Only a page's
/// table routes Tab to the shell around it; in a dialog egui walks the dialog's
/// own controls, and every shell target is blocked anyway, so routing there
/// dropped the focus and skipped the dialog's footer.
fn on_page(ui: &egui::Ui) -> bool {
    ui.layer_id() == egui::LayerId::background()
}

const KEYBOARD_FOCUS_SHOWN: &str = "tm-keyboard-focus-shown";

/// Track whether focus is being moved with the keyboard: Tab or F6 turns it on,
/// a pointer press off. Call once per frame before anything consumes the keys.
pub fn track_keyboard_focus(ctx: &egui::Context) {
    let (keyboard, pointer) = ctx.input(|input| {
        (
            input.key_pressed(egui::Key::Tab) || input.key_pressed(egui::Key::F6),
            input.pointer.any_pressed(),
        )
    });
    if keyboard || pointer {
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique(KEYBOARD_FOCUS_SHOWN), keyboard));
    }
}

/// See [`track_keyboard_focus`].
pub fn keyboard_focus_shown(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<bool>(egui::Id::unique(KEYBOARD_FOCUS_SHOWN)))
        .unwrap_or(false)
}

/// Whether any keyboard-focusable header widget of table `id` (a header cell
/// or a column resize handle) held keyboard focus on the previous frame. The
/// tab-level arrow handlers suppress their own movement then: egui's spatial
/// focus navigation already moves between header widgets, and both firing
/// would double every keypress.
pub fn header_has_focus(ctx: &egui::Context, id: &'static str) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(("tm-hdrfocus", id))))
        .unwrap_or(false)
}

/// Park a one-shot vertical scroll request for table `id`, keyed by the row's
/// OWNER identity (hash whatever [`TmTable::row`] was given). The keyboard
/// layer cannot address virtualized rows by index — the model re-sorts under
/// the selection — so it stores the identity and the table resolves it to a
/// flat row index per frame.
pub fn request_row_scroll(ctx: &egui::Context, table: &'static str, key: u64) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(("tm-rowscrollreq", table)), key));
}

/// Take the pending one-shot scroll request stored by [`request_row_scroll`],
/// if any.
pub fn take_row_scroll(ctx: &egui::Context, table: &'static str) -> Option<u64> {
    let key = egui::Id::unique(("tm-rowscrollreq", table));
    let value = ctx.data(|d| d.get_temp::<u64>(key));
    if value.is_some() {
        ctx.data_mut(|d| d.remove::<u64>(key));
    }
    value
}

/// Height of table `id`'s body viewport on the previous frame, or `None`
/// before the table has ever been laid out. PageUp/PageDown row counts must
/// be derived from this — the rows the page actually shows — not from the
/// window content height, which adds the header, the toolbar and a page of
/// overshoot.
pub fn body_viewport_h(ctx: &egui::Context, id: &'static str) -> Option<f32> {
    ctx.data(|d| d.get_temp::<f32>(egui::Id::unique(("tm-rowsvh", id))))
        .filter(|h| *h > 0.0)
}

/// Visible-row span of table `id`'s body for PageUp/PageDown movement.
pub fn page_rows(ctx: &egui::Context, id: &'static str, row_h: f32) -> Option<usize> {
    body_viewport_h(ctx, id).map(|h| ((h / row_h).floor() as usize).max(1))
}

/// Hover tint for a table row. Light mode needs a dark wash: a white one
/// over an already light background is invisible.
pub fn row_hover_fill(pal: &Palette) -> Color32 {
    if pal.text.r() > 128 {
        Color32::from_white_alpha(14)
    } else {
        Color32::from_black_alpha(16)
    }
}

/// Whether this frame can use auto-fit widths.
///
/// They are read by the header alone: on the frame of a column-separator
/// double-click, or of Ctrl+Enter on a focused column. Measuring them means one
/// text layout per cell of the WHOLE model (300 processes x 11 Details
/// columns is ~3,300 per frame), so tabs skip the measurement on every
/// other frame — which is practically all of them.
pub fn auto_fit_wanted(ui: &egui::Ui) -> bool {
    ui.ctx().input(|i| {
        i.pointer.button_double_clicked(PointerButton::Primary)
            || (i.modifiers.command && i.key_pressed(egui::Key::Enter))
    })
}

pub fn caret(painter: egui::Painter, c: Pos2, ascending: bool, color: Color32) {
    let (a, b, t) = if ascending {
        (
            Pos2::new(c.x - 4.5, c.y + 2.5),
            Pos2::new(c.x + 4.5, c.y + 2.5),
            Pos2::new(c.x, c.y - 3.0),
        )
    } else {
        (
            Pos2::new(c.x - 4.5, c.y - 2.5),
            Pos2::new(c.x + 4.5, c.y - 2.5),
            Pos2::new(c.x, c.y + 3.0),
        )
    };
    painter.add(egui::Shape::convex_polygon(
        vec![a, b, t],
        color,
        Stroke::NONE,
    ));
}

pub struct Aggregates {
    pub cpu_pct: Option<f32>,
    /// Share of RAM in use, or `None` while the platform reports no memory
    /// total: the memory slot sits beside the CPU slot, so a fabricated zero
    /// here reads "0 %" next to its "\u{2014}".
    pub mem_pct: Option<f32>,
    /// Busiest disk's active time, or `None` while the platform's disk-time
    /// counters are not running. Both disk columns hang off this number, so
    /// a fabricated zero here reads as "nothing is touching a disk" on a page
    /// whose own rows say otherwise.
    pub disk_pct: Option<f32>,
    /// Busiest adapter in its busiest direction, or `None` while no adapter
    /// reports a link speed to measure against.
    pub net_pct: Option<f32>,
    /// Busiest adapter, or `None` while no row has GPU telemetry (no
    /// adapters, counters warming up or asleep): the header must not read
    /// "0 %" above a column of "—".
    pub gpu_pct: Option<f32>,
}

impl Aggregates {
    pub fn from_snapshot(snap: &tm_core::model::Snapshot) -> Self {
        let disk_pct = snap
            .disks
            .iter()
            .filter_map(|d| d.active_pct)
            .reduce(f32::max);
        // Like disk and GPU, the busiest device — not a sum. Summing adapters
        // counted the same bytes twice wherever a virtual adapter (Hyper-V's
        // vEthernet, a VPN TAP) carries a physical one's traffic. And links
        // are full duplex: receive and send each have the whole link speed,
        // so adding them read a link at 600 Mbit/s each way on 1 Gbit/s as
        // saturated.
        let net_pct = snap
            .networks
            .iter()
            .filter(|n| n.link_bps > 0 && n.kind != "Loopback")
            .map(|n| (n.recv_bps.max(n.sent_bps) * 8.0 / n.link_bps as f64 * 100.0) as f32)
            .reduce(f32::max)
            .map(|pct| pct.clamp(0.0, 100.0));
        Self {
            cpu_pct: snap
                .cpu
                .utilization_pct_available
                .then_some(snap.cpu.utilization_pct),
            mem_pct: snap.memory.used_pct(),
            disk_pct,
            net_pct,
            // The adapter's own number is already the busiest engine, so the
            // machine total is the busiest adapter — not a sum across them.
            gpu_pct: snap
                .processes
                .iter()
                .any(|p| p.gpu_util_pct.is_some())
                .then(|| {
                    snap.gpus
                        .iter()
                        .filter(|g| g.util_pct_available)
                        .map(|g| g.util_pct)
                        .reduce(f32::max)
                })
                .flatten(),
        }
    }

    /// Header values in numeric-column order.
    ///
    /// The header row states MACHINE totals, not column sums. Disk active
    /// time repeats the disk total deliberately: its rows are the same
    /// quantity — the percentage of wall time the busiest disk they used was
    /// busy for that process — so no row can exceed this header, and on a
    /// single busy disk the rows sum to it; the Disk I/O column next to it is
    /// a byte rate.
    ///
    /// A table with fewer numeric columns simply uses the leading entries.
    pub fn strings(&self) -> [String; 6] {
        let disk = self
            .disk_pct
            .map_or_else(|| "\u{2014}".to_string(), format::format_pct_hdr);
        [
            self.cpu_pct
                .map_or_else(|| "\u{2014}".to_string(), format::format_pct_hdr),
            self.mem_pct
                .map_or_else(|| "\u{2014}".to_string(), format::format_pct_hdr),
            disk.clone(),
            self.net_pct
                .map_or_else(|| "\u{2014}".to_string(), format::format_pct_hdr),
            disk,
            self.gpu_pct
                .map_or_else(|| "\u{2014}".to_string(), format::format_pct_hdr),
        ]
    }
}

/// Narrow `outer` to a sub-rectangle containing `pos` that either equals the
/// matching sub-rect in `subrects` (if `pos` is inside one) or stays strictly
/// disjoint from every sub-rect.
pub fn rect_excluding_subrects_containing(outer: Rect, subrects: &[Rect], pos: Pos2) -> Rect {
    for &sub in subrects {
        if sub.contains(pos) {
            return sub;
        }
    }
    let mut min_x = outer.left();
    let mut max_x = outer.right();
    let mut min_y = outer.top();
    let mut max_y = outer.bottom();
    for &sub in subrects {
        if pos.x < sub.left() {
            max_x = max_x.min(sub.left());
        } else if pos.x >= sub.right() {
            min_x = min_x.max(sub.right());
        } else if pos.y < sub.top() {
            max_y = max_y.min(sub.top());
        } else if pos.y >= sub.bottom() {
            min_y = min_y.max(sub.bottom());
        }
    }
    Rect::from_min_max(Pos2::new(min_x, min_y), Pos2::new(max_x, max_y))
}

/// Show a tooltip anchored at the pointer position where it first opened
/// instead of following subsequent pointer moves like `on_hover_text_at_pointer`.
///
/// Anchors are keyed on `(resp.id, text_hash)` and invalidated if the tooltip
/// stops being continuously open, so moving between cells of the same row
/// re-anchors cleanly at the new cell.
pub fn hover_text_at_fixed_pointer(
    resp: egui::Response,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    use std::hash::{Hash as _, Hasher as _};

    let widget_text: egui::WidgetText = text.into();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    widget_text.text().hash(&mut hasher);
    let tip_hash = hasher.finish();
    let anchor_key = resp.id.with("tm-fixed-tip-anchor");
    let pass_nr = resp.ctx.cumulative_pass_nr();

    let mut tooltip = egui::Tooltip::for_enabled(&resp);
    if tooltip.popup.is_open() {
        let pointer_pos = resp
            .ctx
            .pointer_hover_pos()
            .or_else(|| resp.ctx.pointer_latest_pos());
        let stored = resp
            .ctx
            .data(|d| d.get_temp::<(u64, Pos2, u64)>(anchor_key));
        let anchor_pos = match (stored, pointer_pos) {
            (Some((prev_hash, pos, prev_pass)), _)
                if prev_hash == tip_hash && prev_pass.saturating_add(1) >= pass_nr =>
            {
                Some(pos)
            }
            (_, Some(pos)) => Some(pos),
            (Some((_, pos, _)), None) => Some(pos),
            (None, None) => None,
        };
        if let Some(pos) = anchor_pos {
            resp.ctx
                .data_mut(|d| d.insert_temp(anchor_key, (tip_hash, pos, pass_nr)));
            tooltip.popup = tooltip.popup.at_position(pos);
            tooltip.show(|ui| {
                ui.set_max_width(ui.spacing().tooltip_width);
                ui.add(egui::Label::new(widget_text));
            });
        }
    } else {
        resp.ctx
            .data_mut(|d| d.remove_temp::<(u64, Pos2, u64)>(anchor_key));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessible_table_exposes_headers_rows_cells_and_active_selection() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut table = table();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 500.0));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    scrolled_rows(
                        "t",
                        ui,
                        &crate::theme::DARK,
                        &mut table,
                        800.0,
                        None,
                        None,
                        2,
                        None,
                        None,
                        None,
                        |ui, table, _, _, range| {
                            for index in range {
                                let selected = index == 1;
                                let (rect, response) =
                                    table.row(ui, &crate::theme::DARK, selected, index);
                                table.describe_row(
                                    ui,
                                    &response,
                                    if selected { "Beta" } else { "Alpha" },
                                    index,
                                );
                                table.text_cell(
                                    ui,
                                    rect,
                                    0,
                                    if selected { "Beta" } else { "Alpha" },
                                    &crate::theme::DARK,
                                    false,
                                );
                                table.text_cell(ui, rect, 1, "Running", &crate::theme::DARK, false);
                            }
                        },
                    );
                });
            },
        );
        out.textures_delta.clear();
        let tree = out
            .platform_output
            .accesskit_update
            .expect("accessibility tree");
        let get = |id: egui::Id| {
            tree.nodes
                .iter()
                .find(|(node_id, _)| *node_id == id.accesskit_id())
                .map(|(_, node)| node)
                .expect("accessible node")
        };
        let body = get(crate::search::content_focus_id("t"));
        let selected_id = egui::Id::unique("t").with(1usize);
        assert_eq!(body.role(), egui::accesskit::Role::Table);
        assert_eq!(body.active_descendant(), Some(selected_id.accesskit_id()));
        assert!(body.children().contains(&selected_id.accesskit_id()));
        assert!(
            body.children()
                .contains(&egui::Id::unique(("tm-header-focus", "t")).accesskit_id())
        );
        let selected = get(selected_id);
        assert_eq!(selected.role(), egui::accesskit::Role::Row);
        assert_eq!(selected.label(), Some("Beta"));
        assert_eq!(selected.is_selected(), Some(true));
        assert_eq!(selected.row_index(), Some(1));
        let cell = get(selected_id.with(("cell", "a")));
        assert_eq!(cell.role(), egui::accesskit::Role::Cell);
        assert_eq!(cell.label(), Some("A"));
        assert_eq!(cell.value(), Some("Running"));
        assert!(
            selected
                .children()
                .contains(&selected_id.with(("cell", "a")).accesskit_id())
        );
    }

    #[test]
    fn sort_state_uses_natural_first_direction_then_toggles() {
        let mut sort = SortState::new(0, true);
        sort.clicked(1, true);
        assert_eq!(sort, SortState::new(1, false));
        sort.clicked(1, true);
        assert_eq!(sort, SortState::new(1, true));
        sort.clicked(2, false);
        assert_eq!(sort, SortState::new(2, true));
    }

    fn table() -> TmTable {
        TmTable::new(
            "t",
            vec![
                TmColumn::text("name", "Name", 340.0),
                TmColumn::text("a", "A", 200.0),
                TmColumn::num("b", "B", 100.0),
            ],
            None,
        )
    }

    /// One row's icon must be resolved once per frame, however many rows show
    /// the same image — and a remembered answer must be reachable without
    /// allocating.
    ///
    /// Regression: the row loop called the icon cache for every visible row,
    /// and a process list repeats one image across many of them (a browser's
    /// helpers, every `svchost.exe`, every kernel thread). Each call takes the
    /// context and two cache locks and a path-less row runs a second, full
    /// lookup for the platform default icon — so the same answer was being
    /// recomputed dozens of times per repaint, i.e. on every scroll frame.
    #[test]
    fn memoized_lookup_resolves_each_distinct_key_exactly_once() {
        let memo: std::cell::RefCell<Vec<(Option<String>, usize)>> =
            std::cell::RefCell::new(Vec::new());
        let resolutions = std::cell::Cell::new(0usize);
        let resolve = || {
            resolutions.set(resolutions.get() + 1);
            resolutions.get()
        };

        for _ in 0..5 {
            // A borrowed key every time: the hit path must not need an owned
            // one, which is what makes it allocation-free.
            assert_eq!(memoize(&memo, Some("svchost.exe"), resolve), 1);
        }
        assert_eq!(
            memo.borrow().len(),
            1,
            "repeated hits must not grow the memo"
        );
        // A second distinct image, and the path-less rows, each resolve once.
        for _ in 0..3 {
            assert_eq!(memoize(&memo, Some("/usr/bin/firefox"), resolve), 2);
            assert_eq!(memoize(&memo, None, resolve), 3);
        }
        assert_eq!(resolutions.get(), 3, "one resolution per distinct image");
        assert_eq!(memo.borrow().len(), 3);
    }

    /// The memo must not fuse two different images into one answer — a wrong
    /// icon is a visible lie about which executable a row is.
    #[test]
    fn memoized_lookup_keeps_distinct_paths_apart() {
        let memo: std::cell::RefCell<Vec<(Option<String>, Option<u8>)>> =
            std::cell::RefCell::new(Vec::new());
        assert_eq!(memoize(&memo, None, || Some(7)), Some(7));
        assert_eq!(memoize(&memo, Some("a.exe"), || None), None);
        assert_eq!(memoize(&memo, Some("b.exe"), || Some(9)), Some(9));
        // A remembered "no icon for this image" is an answer too, never a miss.
        assert_eq!(memoize(&memo, Some("a.exe"), || Some(1)), None);
        assert_eq!(memo.borrow().len(), 3);
    }

    /// The unmeasured variant must paint EXACTLY what the measured one paints.
    ///
    /// It exists to skip the text layout that only answers "is this cell
    /// clipped?", so any difference in what lands on screen would be a bug —
    /// a table that opted out would show its cells shifted or missing. The
    /// string is WIDER than the column on purpose: the clipped case is the one
    /// the measurement was computed for, so that is the case equivalence has to
    /// hold for.
    #[test]
    fn unmeasured_text_cell_paints_the_same_text_as_the_measured_one() {
        // Several times the 340 pt Name column.
        let overflowing = "Row ".repeat(40);
        let painted = |measured: bool| {
            let ctx = egui::Context::default();
            let table = table();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 160.0))),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        let (rect, _) = table.row(ui, &crate::theme::DARK, false, "t");
                        if measured {
                            table.text_cell(ui, rect, 0, &overflowing, &crate::theme::DARK, false);
                        } else {
                            table.text_cell_unmeasured(
                                ui,
                                rect,
                                0,
                                &overflowing,
                                &crate::theme::DARK,
                                false,
                            );
                        }
                    });
                },
            );
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    // Clip rect AND galley: neither variant may ellipsize or
                    // clip differently just because one of them measured.
                    egui::Shape::Text(text) => Some((
                        clipped.clip_rect,
                        text.galley.job.text.clone(),
                        text.pos,
                        text.galley.size(),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let measured = painted(true);
        assert_eq!(
            measured,
            painted(false),
            "the two variants must paint alike"
        );
        assert!(
            !measured.is_empty(),
            "the cell must paint text, and both variants must match"
        );
        let (clip, text, _, galley) = &measured[0];
        assert_eq!(text, &overflowing, "the full string reaches the painter");
        assert!(
            galley.x > clip.width(),
            "the test string must overflow its cell ({galley:?} vs {clip:?})"
        );
    }

    /// Column dividers must sit on a physical pixel CENTRE at one pixel wide.
    ///
    /// Regression: the stroke WIDTH was already one physical pixel, but its x
    /// was the raw sum of the column widths. A 1 px stroke centred on an
    /// integer or otherwise gridless x splits its coverage between the two
    /// pixels it straddles, so every divider painted as a two-pixel smudge —
    /// the wider the table, the more visible the hatching.
    #[test]
    fn column_dividers_snap_to_a_physical_pixel_centre() {
        let ctx = egui::Context::default();
        let table = table();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 160.0))),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let _ = table.row(ui, &crate::theme::DARK, false, "t");
                });
            },
        );
        out.textures_delta.clear();
        let ppp = out.pixels_per_point;
        let dividers: Vec<f32> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::LineSegment { points, .. } if points[0].x == points[1].x => {
                    Some(points[0].x)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            dividers.len(),
            table.cols.len() - 1,
            "one divider between each pair of columns: {dividers:?}"
        );
        for x in dividers {
            let pixel = x * ppp;
            assert!(
                (pixel - pixel.round()).abs() > 0.4,
                "divider at {x} is not on a pixel centre (ppp {ppp}): it straddles two pixels"
            );
        }
    }

    /// The disk headers must never invent a zero.
    ///
    /// Regression: the Windows sampler fills `DiskInfo::active_pct` from the
    /// PhysicalDisk PDH group, and that group only runs while something asks
    /// for it. It used to collapse "not measured" into `0.0`, so both disk
    /// totals read a confident "0 %" over rows whose Disk active time column
    /// showed a process at 51 %.
    #[test]
    fn the_disk_totals_read_unavailable_until_a_disk_is_measured() {
        let unmeasured = tm_core::model::DiskInfo {
            active_pct: None,
            ..Default::default()
        };
        let mut snap = tm_core::model::Snapshot {
            disks: vec![unmeasured.clone()],
            ..Default::default()
        };
        let agg = Aggregates::from_snapshot(&snap);
        assert_eq!(agg.disk_pct, None);
        let hdr = agg.strings();
        // Disk I/O (2) and Disk active time (4) both hang off that number.
        assert_eq!(hdr[2], "\u{2014}", "an unmeasured disk must not read 0 %");
        assert_eq!(hdr[4], "\u{2014}", "an unmeasured disk must not read 0 %");

        // The busiest measured disk wins, and an unmeasured one beside it
        // neither drags the total down nor hides it.
        snap.disks = vec![
            unmeasured,
            tm_core::model::DiskInfo {
                active_pct: Some(43.0),
                ..Default::default()
            },
            tm_core::model::DiskInfo {
                active_pct: Some(7.0),
                ..Default::default()
            },
        ];
        let hdr = Aggregates::from_snapshot(&snap).strings();
        assert_eq!(hdr[2], format::format_pct_hdr(43.0));
        assert_eq!(hdr[4], hdr[2]);

        // A genuinely idle disk still says so.
        snap.disks = vec![tm_core::model::DiskInfo {
            active_pct: Some(0.0),
            ..Default::default()
        }];
        assert_eq!(
            Aggregates::from_snapshot(&snap).strings()[4],
            format::format_pct_hdr(0.0)
        );
    }

    #[test]
    fn the_cpu_total_distinguishes_a_measured_idle_from_no_sample() {
        let mut snap = tm_core::model::Snapshot::default();
        assert_eq!(Aggregates::from_snapshot(&snap).strings()[0], "\u{2014}");

        snap.cpu.utilization_pct_available = true;
        snap.cpu.utilization_pct = 0.0;
        assert_eq!(
            Aggregates::from_snapshot(&snap).strings()[0],
            format::format_pct_hdr(0.0)
        );
    }

    /// Regression: the memory slot printed "0 %" for an unreported total
    /// while the CPU slot beside it printed "\u{2014}" from the same header.
    /// `total_bytes == 0` is the platform's "unreported" signal, and a
    /// measured zero is still a number the header must state.
    #[test]
    fn the_memory_total_reads_unavailable_until_a_total_is_reported() {
        let unmeasured = tm_core::model::MemoryInfo::default();
        assert_eq!(unmeasured.used_pct(), None, "no total means no share");

        let mut snap = tm_core::model::Snapshot::default();
        assert_eq!(
            Aggregates::from_snapshot(&snap).strings()[1],
            "\u{2014}",
            "an unreported memory total must not read 0 %"
        );

        snap.memory.total_bytes = 16 * 1024 * 1024 * 1024;
        snap.memory.used_bytes = 8 * 1024 * 1024 * 1024;
        assert_eq!(
            Aggregates::from_snapshot(&snap).strings()[1],
            format::format_pct_hdr(50.0)
        );

        let idle = Aggregates::from_snapshot(&tm_core::model::Snapshot {
            memory: tm_core::model::MemoryInfo {
                total_bytes: 8 * 1024 * 1024 * 1024,
                used_bytes: 0,
                ..Default::default()
            },
            ..Default::default()
        })
        .strings();
        assert_eq!(idle[1], format::format_pct_hdr(0.0));
    }

    /// The network total is the busiest adapter in its busiest direction.
    /// It summed receive + send across every adapter: a full-duplex link at
    /// 60 % each way read 100 %, and a virtual adapter on top of a physical
    /// one counted the same traffic twice.
    #[test]
    fn the_network_total_is_the_busiest_adapter_in_its_busiest_direction() {
        let net = |name: &str, kind: &str, recv_bps: f64, sent_bps: f64, link_bps: u64| {
            tm_core::model::NetworkInfo {
                name: name.into(),
                kind: kind.into(),
                recv_bps,
                sent_bps,
                link_bps,
                ..Default::default()
            }
        };
        let gbit = 1_000_000_000;
        let mut snap = tm_core::model::Snapshot {
            networks: vec![
                // 600 Mbit/s each way on a 1 Gbit/s link: 60 %, not 120 %.
                net("Ethernet", "Ethernet", 75e6, 75e6, gbit),
                // The same traffic seen again through the virtual switch.
                net(
                    "vEthernet (Default Switch)",
                    "Ethernet",
                    75e6,
                    75e6,
                    10 * gbit,
                ),
                net("Wi-Fi", "Wi-Fi", 1e6, 0.0, gbit),
            ],
            ..Default::default()
        };
        assert_eq!(
            Aggregates::from_snapshot(&snap).strings()[3],
            format::format_pct_hdr(60.0)
        );

        // No adapter with a known link speed: unknown, not an idle 0 %.
        snap.networks = vec![
            net("Ethernet", "Ethernet", 1e6, 1e6, 0),
            net("Loopback", "Loopback", 9e9, 9e9, 0),
        ];
        assert_eq!(Aggregates::from_snapshot(&snap).strings()[3], "\u{2014}");
    }

    /// Same rule for the GPU header: without per-process GPU telemetry every
    /// row reads "—", and so must the total above them.
    #[test]
    fn the_gpu_total_reads_unavailable_without_gpu_telemetry() {
        let mut snap = tm_core::model::Snapshot {
            processes: vec![tm_core::model::ProcessEntry::new(42, "app.exe")],
            ..Default::default()
        };
        assert_eq!(Aggregates::from_snapshot(&snap).strings()[5], "\u{2014}");

        snap.gpus = vec![tm_core::model::GpuInfo {
            util_pct: 0.0,
            ..Default::default()
        }];
        assert_eq!(
            Aggregates::from_snapshot(&snap).strings()[5],
            "\u{2014}",
            "an adapter whose engines are not measured is not an idle one"
        );

        snap.processes[0].gpu_util_pct = Some(12.0);
        snap.gpus[0].util_pct = 37.0;
        snap.gpus[0].util_pct_available = true;
        assert_eq!(
            Aggregates::from_snapshot(&snap).strings()[5],
            format::format_pct_hdr(37.0)
        );
    }

    /// Aggregates are shared across tables with different column counts, so
    /// laying them out must never walk off the end. The Users table is the
    /// case that crashed: six machine totals, four numeric columns.
    #[test]
    fn aggregates_never_index_past_the_columns() {
        let users = TmTable::new(
            "u",
            vec![
                TmColumn::text("user", "User", 340.0),
                TmColumn::text("status", "Status", 190.0),
                TmColumn::num("cpu", "CPU", 110.0),
                TmColumn::num("mem", "Mem", 110.0),
                TmColumn::num("disk", "Disk", 110.0),
                TmColumn::num("net", "Net", 110.0),
            ],
            None,
        );
        let totals = ["1", "2", "3", "4", "5", "6"];
        let touched: Vec<usize> = users
            .numeric_indices()
            .zip(totals.iter())
            .map(|(i, _)| i)
            .collect();
        assert_eq!(touched, vec![2, 3, 4, 5]);
        assert!(
            touched.iter().all(|i| *i < users.cols.len()),
            "aggregate layout ran past the columns"
        );
        // ...and a table with more numeric columns than totals stops at the
        // totals instead of reading past them.
        assert_eq!(users.numeric_indices().zip(["1"].iter()).count(), 1);
    }

    /// A column dragged past a PINNED one parks at the first movable slot
    /// instead of cancelling the gesture — and never lands on the pinned
    /// column, which would tear the contiguous heat band `heat_cells` paints.
    #[test]
    fn a_drop_clamps_into_the_reorderable_range() {
        let t = TmTable::new(
            "t",
            vec![
                TmColumn::text("name", "Name", 100.0),
                TmColumn::text("status", "Status", 100.0),
                TmColumn::num("cpu", "CPU", 100.0),
                TmColumn::num("mem", "Mem", 100.0),
                TmColumn::num("gpu", "GPU", 100.0),
            ],
            None,
        )
        .reorderable(2..5);
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 40.0));
        let bounds: Vec<f32> = (0..=5).map(|i| i as f32 * 100.0).collect();

        // Over each movable column.
        assert_eq!(t.drop_slot(rect, &bounds, 250.0), Some(2));
        assert_eq!(t.drop_slot(rect, &bounds, 350.0), Some(3));
        assert_eq!(t.drop_slot(rect, &bounds, 450.0), Some(4));
        // Over Name or Status, and off the left edge entirely.
        assert_eq!(t.drop_slot(rect, &bounds, 50.0), Some(2));
        assert_eq!(t.drop_slot(rect, &bounds, 150.0), Some(2));
        assert_eq!(t.drop_slot(rect, &bounds, -80.0), Some(2));
        // Past the right edge.
        assert_eq!(t.drop_slot(rect, &bounds, 9_000.0), Some(4));

        // A table that never opted in has no gesture at all.
        let fixed = table();
        assert_eq!(fixed.drop_slot(rect, &bounds, 250.0), None);
    }

    #[test]
    fn columns_keep_configured_widths_at_any_viewport() {
        let t = table();
        assert_eq!(t.col_width(0), 340.0);
        assert_eq!(t.col_width(1), 200.0);
        assert_eq!(t.col_width(2), 100.0);
        assert_eq!(t.total_width(), 640.0);
        assert_eq!(t.total_width(), t.total_width());
    }

    /// The header walks its own accumulated x while the body asks the cached
    /// layout for `boundary_x`. Both paint the same column boundary, so they
    /// must agree: a stretch/fit added to `ensure_layout`, or a header that
    /// stopped accumulating its widths, would move one of them and reopen the
    /// seam the previous fix closed — a guide hanging beside the body divider
    /// underneath it.
    ///
    /// Compared with a tolerance, not `assert_eq!`: the header adds the
    /// offsets one by one from `rect.left()`, the body adds the sum to it, and
    /// the two round differently once the widths are fractional — an f32 ulp,
    /// far below anything visible, but enough to fail the equality on a
    /// fixture this one does not use.
    #[test]
    fn the_header_boundaries_match_the_body_layout() {
        let t = table();
        let rect = Rect::from_min_size(Pos2::new(37.0, 10.0), egui::vec2(t.total_width(), 32.0));
        for i in 0..t.cols.len() {
            let (header, body) = (t.header_column_x(rect, i), t.boundary_x(rect, i));
            assert!(
                (header - body).abs() < 0.01,
                "column {i}: header {header} and body {body} disagree"
            );
        }
        // The end of the last column is the table's own right edge on both
        // sides, which is what keeps the row dividers inside the header.
        let header = t.header_column_x(rect, t.cols.len());
        let body = rect.left() + t.total_width();
        assert!(
            (header - body).abs() < 0.01,
            "right edge: header {header} and body {body} disagree"
        );

        // One PHYSICAL pixel at every scale: the header guide and the body
        // divider may never be different widths, or the same boundary kinks at
        // the seam between them.
        for ppp in [1.0f32, 1.25, 1.5, 2.0] {
            assert!(
                (guide_width(ppp) * ppp - 1.0).abs() < 1e-6,
                "guide width at {ppp} is not one physical pixel"
            );
        }
        assert_eq!(guide_width(0.0), 1.0, "a degenerate scale stays finite");
    }

    /// The heat band's own separators follow that same guide rule.
    ///
    /// They are painted AFTER the row divider and over the opaque heat fill, so
    /// inside the numeric block they are the lines a reader actually sees. A
    /// point-wide stroke on the fractional boundary a sum of column widths
    /// really has splits its coverage between two pixels — the 2 px smudge —
    /// and stops lining up with the guide above it in the header.
    #[test]
    fn heat_separators_sit_on_a_physical_pixel_centre() {
        for ppp in [1.0f32, 1.25, 1.5, 2.0] {
            for left in [0.0f32, 37.3, 100.5, 512.75] {
                let x = heat_separator_x(left, ppp);
                let device = x * ppp - 0.5;
                assert!(
                    (device - device.round()).abs() < 1e-4,
                    "ppp {ppp}: separator at {x} is not centred on a physical pixel"
                );
                assert!(
                    (x - left).abs() <= 0.5 / ppp + 1e-6,
                    "ppp {ppp}: separator moved more than half a pixel from {left}"
                );
            }
        }
    }

    #[test]
    fn saved_widths_restore_by_id() {
        let t = table();
        let saved = std::collections::BTreeMap::from([
            ("a".to_string(), 250.0f32),
            ("name".to_string(), 599.0f32),
            ("b".to_string(), 3.0f32),
        ]);
        let restored = TmTable::new("t", t.cols.clone(), Some(&saved));
        assert_eq!(restored.col_width(0), 599.0);
        assert_eq!(restored.col_width(1), 250.0);
        assert_eq!(restored.col_width(2), 100.0);
    }

    /// Paint one body row (selection/hover fill + heat band) and return every
    /// solid rectangle the frame produced, in paint order.
    fn heat_row_frame(hover: bool) -> Vec<(Rect, Color32)> {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let table = table();
        let pal = crate::theme::DARK;
        let cells = [HeatCell::new(0.0, "0%"), HeatCell::new(1.0, "99%")];
        let pos = if hover {
            egui::Pos2::new(500.0, 10.0)
        } else {
            egui::Pos2::new(1500.0, 800.0)
        };
        // Two frames: egui derives hover from the PREVIOUS frame's widget
        // rects, so the first pass only registers the row.
        let mut out = None;
        for frame in 0..2 {
            let mut done = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(frame as f64 * 0.016),
                    events: vec![egui::Event::PointerMoved(pos)],
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(root, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let (rect, _) = table.row(ui, &pal, false, "snap");
                            table.heat_cells(ui, &pal, rect, 1, &cells);
                        });
                },
            );
            done.textures_delta.clear();
            out = Some(done);
        }
        let out = out.expect("frame");
        out.shapes
            .into_iter()
            .filter_map(|clipped| match clipped.shape {
                egui::Shape::Rect(r) => Some((r.rect, r.fill)),
                _ => None,
            })
            .collect()
    }

    /// Regression: the opaque heat band used to be painted AFTER the row
    /// highlight, so hovering a process lit up only the name area and left
    /// the blue value columns untouched.
    #[test]
    fn hover_highlight_reaches_the_blue_value_columns() {
        let table = table();
        let pal = crate::theme::DARK;
        let hover_fill = row_hover_fill(&pal);
        let rects = heat_row_frame(true);
        let numeric_left = table.col_width(0);
        let painted_over_band = rects
            .iter()
            .any(|(rect, fill)| *fill == hover_fill && rect.right() > numeric_left + 1.0);
        assert!(
            painted_over_band,
            "hover fill must be re-applied across the value columns: {rects:?}"
        );
        assert!(
            !heat_row_frame(false)
                .iter()
                .any(|(_, fill)| *fill == hover_fill),
            "an unhovered row must not paint the hover fill at all"
        );
    }

    /// Regression: cells whose value was zero were left unpainted, so idle
    /// processes showed holes in the blue band.
    #[test]
    fn every_value_cell_is_painted_even_at_zero() {
        let pal = crate::theme::DARK;
        let rects = heat_row_frame(false);
        for (label, intensity) in [("zero", 0.0f32), ("max", 1.0)] {
            let want = crate::theme::heat_blue(&pal, intensity);
            assert!(
                rects.iter().any(|(_, fill)| *fill == want),
                "{label}-intensity cell must be filled with {want:?}"
            );
        }
    }

    #[test]
    fn dense_tables_lay_out_rows_at_the_compact_height() {
        let dense = table().with_row_height(ROW_H_DENSE);
        assert_eq!(dense.row_h, ROW_H_DENSE);
        assert_eq!(table().row_h, ROW_H, "default stays the airy app-list row");
    }

    #[test]
    fn heat_normalization_marks_top_consumer() {
        assert_eq!(norm(30.0, 30.0), 1.0);
        assert!((norm(15.0, 30.0) - 0.5).abs() < 1e-6);
        assert_eq!(norm(7.0, 0.0), 0.0, "no maximum -> nothing highlighted");
        assert_eq!(norm(0.0, 42.0), 0.0);
    }

    fn ptr_moved(x: f32, y: f32) -> egui::Event {
        egui::Event::PointerMoved(egui::Pos2::new(x, y))
    }

    fn ptr_button(x: f32, y: f32, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::Pos2::new(x, y),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }

    fn header_frame(
        ctx: &egui::Context,
        table: &mut TmTable,
        screen: egui::Rect,
        t: f64,
        events: Vec<egui::Event>,
    ) -> f32 {
        let left = std::cell::Cell::new(0.0f32);
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(t),
            predicted_dt: 1.0 / 60.0,
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |root| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(root, |ui| {
                    left.set(ui.cursor().left());
                    table.header(ui, &crate::theme::DARK, None, None);
                });
        });
        out.textures_delta.clear();
        left.get()
    }

    #[test]
    fn the_sort_arrow_never_covers_the_label() {
        let ctx = egui::Context::default();
        for column in 0..table().cols.len() {
            let label = table().cols[column].label;
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                table().header(ui, &crate::theme::DARK, Some((column, false)), None);
            });
            let mut arrow = None;
            let mut text = None;
            for clipped in &output.shapes {
                match &clipped.shape {
                    egui::Shape::Path(path) => arrow = Some(Rect::from_points(&path.points)),
                    egui::Shape::Text(shape) if shape.galley.text() == label => {
                        text = Some(shape.visual_bounding_rect());
                    }
                    _ => {}
                }
            }
            output.drop_without_applying_deltas();
            let (arrow, text) = (arrow.expect("an arrow"), text.expect("a label"));
            assert!(!arrow.intersects(text), "{label}: {arrow:?} over {text:?}");
        }
    }

    #[test]
    fn dragging_name_boundary_tracks_cursor_across_frames() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        let l = header_frame(&ctx, &mut t, screen, 0.000, vec![]);
        let grab = egui::Pos2::new(l + 340.0, 20.0);
        header_frame(&ctx, &mut t, screen, 0.016, vec![ptr_moved(grab.x, grab.y)]);
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.032,
            vec![ptr_button(grab.x, grab.y, true)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.048,
            vec![ptr_moved(grab.x + 30.0, grab.y)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.064,
            vec![ptr_moved(grab.x + 60.0, grab.y)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.080,
            vec![ptr_button(grab.x + 60.0, grab.y, false)],
        );
        assert_eq!(t.col_width(0), 400.0);
        assert_eq!(t.col_width(1), 200.0, "neighbour column untouched");
    }

    #[test]
    fn dragging_other_boundary_resizes_that_column_only() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        let l = header_frame(&ctx, &mut t, screen, 0.000, vec![]);
        let grab = egui::Pos2::new(l + 540.0, 20.0);
        header_frame(&ctx, &mut t, screen, 0.016, vec![ptr_moved(grab.x, grab.y)]);
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.032,
            vec![ptr_button(grab.x, grab.y, true)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.048,
            vec![ptr_moved(grab.x - 50.0, grab.y)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.064,
            vec![ptr_moved(grab.x - 80.0, grab.y)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.080,
            vec![ptr_button(grab.x - 80.0, grab.y, false)],
        );
        assert_eq!(t.cols[1].width, 120.0);
        assert_eq!(t.cols[0].width, 340.0, "first column unaffected");
    }

    #[test]
    fn double_click_on_boundary_uses_auto_fit_width() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        t.cols[1].width = 300.0;
        t.set_auto_fit_width(1, 267.0);
        let l = header_frame(&ctx, &mut t, screen, 0.000, vec![]);
        let bx = l + 640.0;
        header_frame(&ctx, &mut t, screen, 0.016, vec![ptr_moved(bx, 20.0)]);
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.032,
            vec![ptr_button(bx, 20.0, true)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.048,
            vec![ptr_button(bx, 20.0, false)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.064,
            vec![ptr_button(bx, 20.0, true)],
        );
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.080,
            vec![ptr_button(bx, 20.0, false)],
        );
        assert_eq!(t.cols[1].width, 267.0);
    }

    /// Tabs measure their whole model for auto-fit only on the frame that can
    /// consume it — the one egui reports the double-click on (the second
    /// release), exactly as the header's separator check sees it.
    #[test]
    fn auto_fit_is_wanted_only_on_the_double_click_frame() {
        let ctx = egui::Context::default();
        let frame = |t: f64, events: Vec<egui::Event>| {
            let mut wanted = false;
            let raw = egui::RawInput {
                time: Some(t),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| wanted = auto_fit_wanted(ui));
            out.textures_delta.clear();
            wanted
        };
        assert!(!frame(0.000, vec![ptr_moved(10.0, 10.0)]));
        assert!(!frame(0.016, vec![ptr_button(10.0, 10.0, true)]));
        assert!(!frame(0.032, vec![ptr_button(10.0, 10.0, false)]));
        assert!(!frame(0.048, vec![ptr_button(10.0, 10.0, true)]));
        assert!(frame(0.064, vec![ptr_button(10.0, 10.0, false)]));
        assert!(!frame(0.500, vec![ptr_moved(12.0, 10.0)]));
    }

    /// Regression: when the table content is wider than the viewport, the
    /// last resize boundary sits flush at the right edge once fully scrolled
    /// right. The header's right content margin (same strip as the body)
    /// must keep that handle fully inside the scroll area's clip rect so it
    /// stays grabbable; without it the drag below lands a few pixels left of
    /// the sliver egui leaves clickable and the width never changes.
    #[test]
    fn last_boundary_is_grabbable_when_scrolled_fully_right() {
        let ctx = egui::Context::default();
        // 640 px of columns in a ~520 px viewport → horizontal scrolling is
        // active and can reach the far end.
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut t = table();

        let frame = |t: &mut TmTable, time: f64, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        let avail = table_avail(ui);
                        scrolled_rows(
                            "t-last",
                            ui,
                            &crate::theme::DARK,
                            t,
                            avail,
                            None,
                            None,
                            3,
                            None,
                            None,
                            None,
                            |ui, table, _a, _c, range| {
                                for i in range {
                                    table.row(ui, &crate::theme::DARK, false, i);
                                }
                            },
                        );
                    });
            });
            out.textures_delta.clear();
        };

        // Warm-up frame (egui's per-pass memory is created lazily, so the
        // offset below can only be injected between passes).
        frame(&mut t, 0.000, vec![]);
        // Force both scroll areas fully right via the stored body offset that
        // `scrolled_rows` feeds back into the header each frame; egui clamps
        // it to the content maximum.
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(("tm-rowsx", "t-last")), 10_000.0f32));
        frame(&mut t, 0.016, vec![]); // header applies the clamped offset

        // The last boundary (right edge of column "b") is now at
        // viewport_right - BODY_PAD_RIGHT; grab exactly there.
        let grab = egui::Pos2::new(520.0 - f32::from(BODY_PAD_RIGHT), 20.0);
        frame(&mut t, 0.032, vec![ptr_moved(grab.x, grab.y)]);
        frame(&mut t, 0.048, vec![ptr_button(grab.x, grab.y, true)]);
        frame(&mut t, 0.064, vec![ptr_moved(grab.x - 40.0, grab.y)]);
        frame(
            &mut t,
            0.080,
            vec![ptr_button(grab.x - 40.0, grab.y, false)],
        );
        assert_eq!(t.col_width(2), 60.0, "last column resized via its handle");
        assert_eq!(t.col_width(0), 340.0, "first column unaffected");
    }

    /// The scroll bars reserve layout space, so a table whose rows overflow
    /// vertically gets a narrower BODY. The header is a separate scroll area
    /// with its own bars hidden, so it must be narrowed by exactly the same
    /// amount — otherwise it runs on into the bar's lane and the two areas
    /// clamp their shared horizontal offset at different maxima.
    #[test]
    fn header_reserves_the_same_scroll_bar_lane_as_the_body() {
        let ctx = egui::Context::default();
        // The reserved lane is OUR style choice, not an egui default: without
        // installing it the test would silently measure egui's overlay bars.
        crate::theme::install_visuals(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 200.0));
        let mut t = table();
        let body_right = std::cell::Cell::new(0.0f32);

        let frame = |t: &mut TmTable, time: f64| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        let avail = table_avail(ui);
                        scrolled_rows(
                            "t-lane",
                            ui,
                            &crate::theme::DARK,
                            t,
                            avail,
                            None,
                            None,
                            // Far more rows than fit in 200 px → vertical bar.
                            400,
                            None,
                            None,
                            None,
                            |ui, table, _a, _c, range| {
                                body_right.set(ui.clip_rect().right());
                                for i in range {
                                    table.row(ui, &crate::theme::DARK, false, i);
                                }
                            },
                        );
                    });
            });
            out.textures_delta.clear();
        };

        // Two frames: the bar's reservation is only known after the body has
        // been laid out once.
        frame(&mut t, 0.000);
        frame(&mut t, 0.016);

        let lane = ctx
            .data(|d| d.get_temp::<egui::Vec2>(bar_use_id("t-lane")))
            .unwrap_or(egui::Vec2::ZERO);
        assert!(
            lane.x > 0.0,
            "an overflowing table must reserve a vertical scroll-bar lane"
        );
        assert!(
            body_right.get() <= screen.right() - lane.x + 0.51,
            "body content reaches into the scroll-bar lane: {} vs {}",
            body_right.get(),
            screen.right() - lane.x
        );
    }

    /// Regression (type-ahead scroll): a focus row outside the rendered
    /// virtualization window must be scrolled into view VERTICALLY, and the
    /// horizontal offset (independently scrollable table) must never move.
    #[test]
    fn focus_row_scrolls_vertically_only_even_for_unrendered_rows() {
        let ctx = egui::Context::default();
        // 640 px of columns in a ~520 px viewport → horizontal scrolling is
        // active, exactly the situation that used to produce the sideways
        // jump on type-ahead.
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let y_of = |offset: f32| {
            ctx.data(|d| {
                d.get_temp::<f32>(egui::Id::unique(("tm-rowsy", "t-focus")))
                    .unwrap_or(offset)
            })
        };
        let frame = |t: f64, focus: Option<usize>| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(t),
                predicted_dt: 1.0 / 60.0,
                ..Default::default()
            };
            let mut t8 = table();
            let mut out = ctx.run_ui(raw, |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        let avail = table_avail(ui);
                        scrolled_rows(
                            "t-focus",
                            ui,
                            &crate::theme::DARK,
                            &mut t8,
                            avail,
                            None,
                            None,
                            100,
                            None,
                            focus,
                            None,
                            |ui, table, _a, _c, range| {
                                let _ = ui;
                                for i in range {
                                    table.row(ui, &crate::theme::DARK, false, i);
                                }
                            },
                        );
                    });
            });
            out.textures_delta.clear();
        };

        // Baseline frame without a request: at the top.
        frame(0.000, None);
        assert_eq!(y_of(0.0), 0.0);

        // Focus a far row (50 * 32 px = 1600 px down, viewport ≈ 270 px):
        // it must become visible and the horizontal offset must stay put.
        frame(0.016, Some(50));
        let y = y_of(0.0);
        let row_top = 50.0 * ROW_H;
        let row_bottom = row_top + ROW_H;
        assert!(y > 0.0, "off-screen focus row did not scroll");
        assert!(
            y <= row_top && y + 270.0 >= row_bottom - 1.0,
            "row [{row_top}, {row_bottom}] not inside view after focus (offset {y})"
        );
        assert_eq!(
            ctx.data(|d| d
                .get_temp::<f32>(egui::Id::unique(("tm-rowsx", "t-focus")))
                .unwrap_or(0.0)),
            0.0,
            "horizontal offset must not move on a vertical focus request"
        );

        // A visible row is left where it is (no re-centering jitter).
        frame(0.032, Some(50));
        assert_eq!(y_of(0.0), y);
    }

    /// Scroll anchoring: a model rebuild must keep the first previously
    /// visible row at the same viewport position. Without it the raw pixel
    /// offset stayed put while a spawned/removed process shifted every row
    /// above the viewport by one row height.
    #[allow(clippy::too_many_arguments)]
    fn anchored_frame(
        ctx: &egui::Context,
        screen: egui::Rect,
        t: f64,
        table: &mut TmTable,
        row_count: usize,
        focus: Option<usize>,
        model_changed: bool,
        prefer: Option<u64>,
        key_of: &dyn Fn(usize) -> u64,
    ) {
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(t),
            predicted_dt: 1.0 / 60.0,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |root| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(root, |ui| {
                    let avail = table_avail(ui);
                    scrolled_rows(
                        "t-anchor",
                        ui,
                        &crate::theme::DARK,
                        table,
                        avail,
                        None,
                        None,
                        row_count,
                        None,
                        focus,
                        Some(ScrollAnchor {
                            model_changed,
                            prefer_key: prefer,
                            key_of,
                        }),
                        |ui, table, _a, _c, range| {
                            for i in range {
                                table.row(ui, &crate::theme::DARK, false, i);
                            }
                        },
                    );
                });
        });
        out.textures_delta.clear();
    }

    /// Model index of the first (partially) visible row at `offset`, which is
    /// the row the anchor state remembers first.
    fn base_index(offset: f32) -> usize {
        (offset / ROW_H).floor() as usize
    }

    fn anchored_offset(ctx: &egui::Context) -> f32 {
        ctx.data(|d| {
            d.get_temp::<f32>(egui::Id::unique(("tm-rowsy", "t-anchor")))
                .unwrap_or(0.0)
        })
    }

    /// Scroll to a mid-list row and return the resulting offset. Keys are
    /// `index + 1`, so the top row after focusing row 30 is key 22.
    fn anchor_baseline(ctx: &egui::Context, table: &mut TmTable) -> f32 {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let key = |i: usize| i as u64 + 1;
        anchored_frame(ctx, screen, 0.000, table, 100, Some(30), false, None, &key);
        anchored_offset(ctx)
    }

    #[test]
    fn insertion_above_the_viewport_keeps_the_same_row_pinned() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);
        assert!(base > 0.0, "focus must scroll the viewport");

        let shifted = |i: usize| if i == 0 { 999 } else { i as u64 };
        anchored_frame(
            &ctx, screen, 0.016, &mut table, 101, None, true, None, &shifted,
        );
        assert!(
            (anchored_offset(&ctx) - (base + ROW_H)).abs() < 0.51,
            "one inserted row above must move the offset down one row: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    #[test]
    fn removal_above_the_viewport_keeps_the_same_row_pinned() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);

        let shifted = |i: usize| i as u64 + 2;
        anchored_frame(
            &ctx, screen, 0.016, &mut table, 99, None, true, None, &shifted,
        );
        assert!(
            (anchored_offset(&ctx) - (base - ROW_H)).abs() < 0.51,
            "one removed row above must move the offset up one row: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    #[test]
    fn vanished_top_row_falls_back_to_the_next_visible_row() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);

        // The row at the viewport top (key 22) exits; the next row (key 23)
        // must keep its exact viewport position, so the offset shifts by one
        // row just as if the top row had been removed cleanly.
        let skipped = |i: usize| {
            if i + 1 >= 22 {
                i as u64 + 2
            } else {
                i as u64 + 1
            }
        };
        anchored_frame(
            &ctx, screen, 0.016, &mut table, 99, None, true, None, &skipped,
        );
        assert!(
            (anchored_offset(&ctx) - (base - ROW_H)).abs() < 0.51,
            "the next surviving row must stay put: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    #[test]
    fn insertion_between_top_and_selection_keeps_the_selection_in_view() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);

        // Row 30 (key 31) is selected and sits at the viewport bottom. A new
        // row lands between the viewport top (key 22) and the selection.
        // Anchoring to the top would leave the offset alone and push the
        // selection one row below the viewport; the selection must win.
        let inserted = |i: usize| {
            if i < 25 {
                i as u64 + 1
            } else if i == 25 {
                999
            } else {
                i as u64
            }
        };
        anchored_frame(
            &ctx,
            screen,
            0.016,
            &mut table,
            101,
            None,
            true,
            Some(31),
            &inserted,
        );
        assert!(
            (anchored_offset(&ctx) - (base + ROW_H)).abs() < 0.51,
            "the selected row must stay put: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    #[test]
    fn large_reorder_is_not_followed() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);

        // Rotate the model so the top row lands 40 slots away: a sort or
        // search reorder, not an insert. Following it would teleport the
        // viewport, so the offset must stay where the user left it.
        let rotated = |i: usize| ((i + 60) % 100) as u64 + 1;
        anchored_frame(
            &ctx, screen, 0.016, &mut table, 100, None, true, None, &rotated,
        );
        assert!(
            (anchored_offset(&ctx) - base).abs() < 0.51,
            "a reordered row must not drag the viewport: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    #[test]
    fn live_sort_churn_does_not_drag_the_viewport() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);

        // Sorting by CPU load re-ranks rows every sample: here the row at the
        // viewport top drops four places and the four rows under it each move
        // up one. Following that row (the old behaviour) scrolled the list
        // four rows further down per sample until the user lost the place
        // they were watching; the bulk of the content did not move, so the
        // viewport must not either.
        let top = base_index(base) as u64 + 1;
        let churned = move |i: usize| {
            let key = i as u64 + 1;
            match key {
                k if k == top => top + 4,
                k if k > top && k <= top + 4 => k - 1,
                k => k,
            }
        };
        anchored_frame(
            &ctx, screen, 0.016, &mut table, 100, None, true, None, &churned,
        );
        assert!(
            (anchored_offset(&ctx) - base).abs() < 0.51,
            "re-ranked rows must not scroll the list: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    #[test]
    fn selection_does_not_drag_the_viewport_while_it_is_visible() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);

        // The selected row (key 27) sits mid-viewport and slides three ranks
        // down, the three rows it passed moving up one each. It stays fully
        // visible, so it must not become the anchor: dragging the view after
        // it would scroll the list on every sample.
        let moved = |i: usize| match i {
            26..=28 => i as u64 + 2,
            29 => 27,
            _ => i as u64 + 1,
        };
        anchored_frame(
            &ctx,
            screen,
            0.016,
            &mut table,
            100,
            None,
            true,
            Some(27),
            &moved,
        );
        assert!(
            (anchored_offset(&ctx) - base).abs() < 0.51,
            "a still-visible selection must not scroll the list: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    #[test]
    fn a_viewport_at_the_top_stays_at_the_top() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let key = |i: usize| i as u64 + 1;
        anchored_frame(
            &ctx, screen, 0.000, &mut table, 100, None, false, None, &key,
        );
        assert_eq!(anchored_offset(&ctx), 0.0);

        // A new process takes the top rank and pushes every row down one.
        // Anchoring the old first row would scroll it out of view - but the
        // whole point of sitting at the top of a CPU-sorted list is seeing
        // whatever holds rank 1.
        let inserted = |i: usize| if i == 0 { 999 } else { i as u64 };
        anchored_frame(
            &ctx, screen, 0.016, &mut table, 101, None, true, None, &inserted,
        );
        assert_eq!(
            anchored_offset(&ctx),
            0.0,
            "a list parked at the top must stay there"
        );
    }

    #[test]
    fn fully_replaced_model_leaves_the_offset_alone() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 300.0));
        let mut table = table();
        let base = anchor_baseline(&ctx, &mut table);

        let all_new = |i: usize| 100_000 + i as u64;
        anchored_frame(
            &ctx, screen, 0.016, &mut table, 100, None, true, None, &all_new,
        );
        assert!(
            (anchored_offset(&ctx) - base).abs() < 0.51,
            "with no surviving row there is nothing to anchor to: {} -> {}",
            base,
            anchored_offset(&ctx)
        );
    }

    /// Regression (keyboard model): a `Sense::click()` row is ALSO focusable,
    /// and one focused row made every arrow key move invisible spatial focus
    /// instead of the visible selection — and killed the app's own
    /// model-index navigation with it. Rows must sense clicks WITHOUT taking
    /// keyboard focus, so Tab over a pure table body has nothing to land on.
    #[test]
    fn rows_sense_clicks_without_taking_keyboard_focus() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let sense = std::cell::Cell::new(None::<Sense>);
        let tab = egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        for (t, events) in [(0.000, vec![]), (0.016, vec![tab])] {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(t),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            };
            let table = table();
            let mut out = ctx.run_ui(raw, |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for i in 0..3 {
                            let (_, resp) = table.row(ui, &crate::theme::DARK, false, i);
                            if i == 0 {
                                sense.set(Some(resp.sense));
                            }
                        }
                    });
            });
            out.textures_delta.clear();
        }
        let sense = sense.get().expect("row response");
        assert!(sense.senses_click(), "rows still answer clicks");
        assert!(!sense.is_focusable(), "rows must not be Tab-focusable");
        assert!(
            ctx.memory(|m| m.focused()).is_none(),
            "Tab over a pure table body must not focus a row"
        );
    }

    /// A keyboard-focused header cell is reported via
    /// [`header_has_focus`] so the tab-level arrow handlers can stay out of
    /// egui's spatial header navigation.
    #[test]
    fn a_focused_header_cell_is_reported_to_the_tab_gate() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        header_frame(&ctx, &mut t, screen, 0.000, vec![]);
        assert!(!header_has_focus(&ctx, "t"));

        let cell_id = egui::Id::unique(("tm-header-focus", "t"));
        ctx.memory_mut(|m| m.request_focus(cell_id));
        header_frame(&ctx, &mut t, screen, 0.016, vec![]);
        assert!(header_has_focus(&ctx, "t"));
    }

    /// Left/Right on a keyboard-focused resize handle adjust the column width
    /// in live-accumulated steps (never a frozen drag-start width), Shift
    /// takes the large step, and the focus-lock filter keeps egui's spatial
    /// navigation from walking the focus away after the first press.
    #[test]
    fn focused_resize_handle_adjusts_width_with_arrow_keys() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        header_frame(&ctx, &mut t, screen, 0.000, vec![]);

        let handle_id = egui::Id::unique(("tm-header-focus", "t"));
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique(("tm-header-active", "t")), "a"));
        ctx.memory_mut(|m| m.request_focus(handle_id));
        // Focus lands; the frame after it also installs the focus-lock
        // filter, so from here on the arrows belong to the handle.
        header_frame(&ctx, &mut t, screen, 0.016, vec![]);
        let key = |k: egui::Key, shift: bool| {
            let modifiers = if shift {
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT
            } else {
                egui::Modifiers::CTRL
            };
            // egui reads modifiers only from the dedicated event, which the
            // winit backend delivers ahead of the key itself (and on release).
            vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::Key {
                    key: k,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
            ]
        };
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.032,
            key(egui::Key::ArrowRight, false),
        );
        assert_eq!(t.col_width(1), 208.0, "one small step right");
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.048,
            key(egui::Key::ArrowRight, true),
        );
        assert_eq!(t.col_width(1), 240.0, "Shift takes the large step");
        header_frame(
            &ctx,
            &mut t,
            screen,
            0.064,
            key(egui::Key::ArrowLeft, false),
        );
        assert_eq!(t.col_width(1), 232.0);
        assert_eq!(t.col_width(0), 340.0, "neighbour column untouched");
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(handle_id),
            "the focus-lock filter must keep focus on the handle"
        );
    }

    #[test]
    fn focused_header_cell_surrenders_focus_on_down_arrow_and_escape() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        header_frame(&ctx, &mut t, screen, 0.000, vec![]);

        let cell_id = egui::Id::unique(("tm-header-focus", "t"));

        ctx.memory_mut(|m| m.request_focus(cell_id));
        header_frame(&ctx, &mut t, screen, 0.016, vec![]);
        assert!(header_has_focus(&ctx, "t"));

        let down_event = egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        header_frame(&ctx, &mut t, screen, 0.032, vec![down_event]);
        assert!(
            !header_has_focus(&ctx, "t"),
            "Down Arrow must clear header focus so rows can take keyboard nav"
        );
        assert!(
            ctx.memory(|m| m.focused()) == Some(crate::search::content_focus_id("t")),
            "focus must move to the body"
        );

        // Test Escape as well
        ctx.memory_mut(|m| m.request_focus(cell_id));
        header_frame(&ctx, &mut t, screen, 0.048, vec![]);
        assert!(header_has_focus(&ctx, "t"));

        let esc_event = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        header_frame(&ctx, &mut t, screen, 0.064, vec![esc_event]);
        assert!(!header_has_focus(&ctx, "t"));
        assert!(ctx.memory(|m| m.focused()).is_none());
    }

    #[test]
    fn focused_resize_handle_surrenders_focus_on_down_arrow() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        header_frame(&ctx, &mut t, screen, 0.000, vec![]);

        let handle_id = egui::Id::unique(("tm-header-focus", "t"));
        ctx.memory_mut(|m| m.request_focus(handle_id));
        header_frame(&ctx, &mut t, screen, 0.016, vec![]);
        assert!(header_has_focus(&ctx, "t"));

        let down_event = egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        header_frame(&ctx, &mut t, screen, 0.032, vec![down_event]);
        assert!(!header_has_focus(&ctx, "t"));
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(crate::search::content_focus_id("t"))
        );
    }

    #[test]
    fn focused_table_body_does_not_paint_outer_focus_frame() {
        let ctx = egui::Context::default();
        let mut table = table();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 500.0));
        let body_id = crate::search::content_focus_id("t");
        ctx.memory_mut(|m| m.request_focus(body_id));

        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    scrolled_rows(
                        "t",
                        ui,
                        &crate::theme::DARK,
                        &mut table,
                        800.0,
                        None,
                        None,
                        2,
                        None,
                        None,
                        None,
                        |ui, table, _, _, range| {
                            for index in range {
                                let (rect, response) =
                                    table.row(ui, &crate::theme::DARK, index == 0, index);
                                table.describe_row(ui, &response, "Row", index);
                                table.text_cell(ui, rect, 0, "Row", &crate::theme::DARK, false);
                            }
                        },
                    );
                });
            },
        );
        out.textures_delta.clear();

        assert_eq!(ctx.memory(|m| m.focused()), Some(body_id));

        // The outer section must NOT paint a full-table bounding frame with pal.accent:
        // Selection is indicated solely on the row itself.
        for clipped in &out.shapes {
            if let egui::epaint::Shape::Rect(rect_shape) = &clipped.shape
                && rect_shape.stroke.color == crate::theme::DARK.accent
                && rect_shape.stroke.width >= 2.0
            {
                assert!(
                    rect_shape.rect.height() < 100.0,
                    "table body must not paint an outer focus frame around the entire section: {:?}",
                    rect_shape.rect
                );
            }
        }
    }

    #[test]
    fn active_and_inactive_row_selection_visuals() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 500.0));
        let body_id = crate::search::content_focus_id("t");
        let pal = crate::theme::DARK;

        // Frame 1: table body HAS focus.
        ctx.memory_mut(|m| m.request_focus(body_id));
        let t1 = table();
        let mut out_focused = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    t1.row(ui, &pal, true, 0);
                });
            },
        );
        out_focused.textures_delta.clear();

        // When focused, the left accent pill must be painted.
        let mut found_accent_pill = false;
        for clipped in &out_focused.shapes {
            if let egui::epaint::Shape::Rect(rect_shape) = &clipped.shape
                && rect_shape.fill == pal.accent
                && rect_shape.rect.width() <= 4.0
            {
                found_accent_pill = true;
            }
        }
        assert!(
            found_accent_pill,
            "focused row must paint active accent pill"
        );

        // Frame 2: table body DOES NOT have focus.
        ctx.memory_mut(|m| m.surrender_focus(body_id));
        let t2 = table();
        let mut out_unfocused = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    t2.row(ui, &pal, true, 0);
                });
            },
        );
        out_unfocused.textures_delta.clear();

        // When unfocused, the accent pill must NOT be painted.
        let mut found_unfocused_pill = false;
        for clipped in &out_unfocused.shapes {
            if let egui::epaint::Shape::Rect(rect_shape) = &clipped.shape
                && rect_shape.fill == pal.accent
                && rect_shape.rect.width() <= 4.0
            {
                found_unfocused_pill = true;
            }
        }
        assert!(
            !found_unfocused_pill,
            "unfocused row must not paint active accent pill"
        );
    }

    #[test]
    fn header_shift_tab_targets_last_toolbar_item() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
        let mut t = table();
        header_frame(&ctx, &mut t, screen, 0.000, vec![]);

        let toolbar_id = egui::Id::unique("mock-toolbar-button");
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("tm-toolbar-focus-items"),
                vec![(toolbar_id, 100.0f32)],
            );
        });

        let header_id = egui::Id::unique(("tm-header-focus", "t"));
        ctx.memory_mut(|m| m.request_focus(header_id));
        header_frame(&ctx, &mut t, screen, 0.016, vec![]);
        assert!(header_has_focus(&ctx, "t"));

        let raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(0.032),
            events: vec![
                egui::Event::ModifiersChanged(egui::Modifiers::SHIFT),
                egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::SHIFT,
                },
            ],
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                t.header(ui, &crate::theme::DARK, None, None);
            });
        });
        out.textures_delta.clear();
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(toolbar_id),
            "Shift+Tab on table header must immediately focus the last toolbar button"
        );
    }

    #[test]
    fn context_menu_kb_in_scrolled_rows() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 500.0));
        let body_id = crate::search::content_focus_id("t");
        ctx.memory_mut(|m| m.request_focus(body_id));

        let run_frame = |ctx: &egui::Context, events: Vec<egui::Event>| {
            let mut table = table();
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    scrolled_rows(
                        "t",
                        ui,
                        &crate::theme::DARK,
                        &mut table,
                        800.0,
                        None,
                        None,
                        2,
                        None,
                        None,
                        None,
                        |ui, table, _, _, range| {
                            for index in range {
                                let (_rect, response) =
                                    table.row(ui, &crate::theme::DARK, index == 1, index);
                                let kb_open = index == 1
                                    && crate::widgets::menu::keyboard_menu_requested(ui.ctx());
                                crate::widgets::menu::context_menu_kb(&response, kb_open, |ui| {
                                    crate::widgets::menu::item(ui, "End task");
                                    crate::widgets::menu::separator(ui);
                                    crate::widgets::menu::check(ui, "Efficiency mode", false);
                                    crate::widgets::menu::separator(ui);
                                    crate::widgets::menu::item(ui, "Go to details");
                                    crate::widgets::menu::submenu(ui, "Create dump file", |ui| {
                                        crate::widgets::menu::item(ui, "Full dump");
                                    });
                                    crate::widgets::menu::item(ui, "Properties");
                                });
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
        };

        // Frame 1: Focus body, press ContextMenu on row 1 (row 0 rendered before it)
        run_frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Menu,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );

        // Frame 2: Menu should be open, item 1 should have requested focus
        run_frame(&ctx, vec![]);
        let item1 = ctx.memory(|m| m.focused()).expect("item 1 must have focus");
        assert_ne!(item1, body_id, "focus must have transferred to menu");

        // Frame 3: Press ArrowUp on first entry -> wraps to last entry
        run_frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::ArrowUp,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        let item_last = ctx
            .memory(|m| m.focused())
            .expect("last item must have focus");
        assert_ne!(item_last, item1, "focus moved away from item 1");
        assert_ne!(item_last, body_id, "focus must not escape to table body");
        assert_ne!(
            item_last,
            egui::Id::unique(("tm-header-focus", "t")),
            "focus must not escape to table header"
        );

        // Frame 4: Press ArrowDown on last entry -> wraps back to first entry
        run_frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        let item_first = ctx
            .memory(|m| m.focused())
            .expect("first item must have focus");
        assert_eq!(
            item_first, item1,
            "ArrowDown on bottom wraps back to item 1"
        );

        // Frame 5: Press Escape -> closes popup and restores focus to table body
        run_frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        crate::widgets::menu::restore_closed_menu_focus(&ctx, false);
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(body_id),
            "Escape restores focus to table body"
        );
    }

    #[test]
    fn rect_excluding_subrects_picks_disjoint_strip_around_glyphs() {
        let outer = Rect::from_min_max(Pos2::new(100.0, 40.0), Pos2::new(190.0, 64.0));
        let g1 = Rect::from_min_max(Pos2::new(107.0, 41.0), Pos2::new(129.0, 63.0));
        let g2 = Rect::from_min_max(Pos2::new(129.0, 41.0), Pos2::new(151.0, 63.0));
        let subs = [g1, g2];

        // Inside glyph 1 -> returns g1.
        assert_eq!(
            rect_excluding_subrects_containing(outer, &subs, Pos2::new(115.0, 50.0)),
            g1
        );
        // Right of glyph 2 -> interior is strictly disjoint from both glyphs.
        let right = rect_excluding_subrects_containing(outer, &subs, Pos2::new(170.0, 50.0));
        assert!(right.contains(Pos2::new(170.0, 50.0)));
        assert!(!right.intersect(g1).is_positive() && !right.intersect(g2).is_positive());
        // Left of glyph 1 -> interior is strictly disjoint from both glyphs.
        let left = rect_excluding_subrects_containing(outer, &subs, Pos2::new(103.0, 50.0));
        assert!(left.contains(Pos2::new(103.0, 50.0)));
        assert!(!left.intersect(g1).is_positive() && !left.intersect(g2).is_positive());
    }

    #[test]
    fn hover_text_at_fixed_pointer_anchors_on_open_and_stays_fixed() {
        let ctx = egui::Context::default();
        crate::theme::install_visuals(&ctx);

        let run_at = |time: f64, pos: Option<Pos2>, tip: &str| -> Option<Rect> {
            let events = pos
                .map(|p| vec![egui::Event::PointerMoved(p)])
                .unwrap_or_default();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let row_rect =
                        Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(400.0, 24.0));
                    let resp = ui.interact(
                        row_rect,
                        egui::Id::unique("fixed-tip-row"),
                        egui::Sense::click().union(egui::Sense::hover()),
                    );
                    let _ = hover_text_at_fixed_pointer(resp, tip);
                },
            );
            out.textures_delta.clear();
            let tip_id = egui::Tooltip::tooltip_id(egui::Id::unique("fixed-tip-row"), 0);
            ctx.memory(|m| m.area_rect(tip_id))
        };

        // Enter widget at t=0.0, then stay still past tooltip_delay (0.5s) so it opens at p_open.
        let p_open = Pos2::new(50.0, 12.0);
        let _ = run_at(0.0, Some(p_open), "cell A");
        let _ = run_at(1.0, None, "cell A");
        let rect1 = run_at(1.05, None, "cell A").expect("tooltip should open after delay");

        // Move within the same cell: tooltip must remain at the original anchor.
        let p_moved = Pos2::new(120.0, 12.0);
        let rect2 = run_at(1.10, Some(p_moved), "cell A").expect("tooltip should remain open");
        assert_eq!(
            rect1.min, rect2.min,
            "tooltip must stay fixed while tip is unchanged"
        );

        // Switch to a different cell tooltip: anchor moves to the new pointer pos.
        let p_other = Pos2::new(260.0, 12.0);
        let rect3 = run_at(1.15, Some(p_other), "cell B").expect("new tooltip should open");
        assert_ne!(
            rect1.min, rect3.min,
            "new cell tooltip should re-anchor near pointer"
        );
    }
}
