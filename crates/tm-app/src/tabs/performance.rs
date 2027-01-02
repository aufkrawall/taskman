//! Performance tab: device cards with mini graphs on the left, TM-style
//! detail pages on the right (per-core grid for CPU, big rolling charts,
//! big-value stats + key/value list below).

use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2};
use tm_core::format;
use tm_core::i18n::{self, K};

use crate::app::{HistoryPoint, TaskManApp};
use crate::search;
use crate::theme::{self, Palette};
use crate::widgets::chart::{
    MultiSeries, TimeAxis, ValueFmt, chart_multi, core_chart_grouped, fmt_percent,
};
use crate::widgets::menu;

/// Time-based visible slice: every point whose timestamp lies inside the
/// configured window (§14.3), plus the one point just BEFORE it. Works
/// identically at High/Normal/Low update speeds and with irregular gaps.
///
/// That leading point is what lets a chart paint its left edge. The x axis
/// opens at `newest - window` (see `chart::TimeAxis`), but samples land
/// wherever the sampler ticked, so the oldest sample INSIDE the window sits
/// up to one full interval to the right of that edge — and a series that
/// starts there begins with an unpainted wedge. The wedge is a fixed
/// FRACTION of the axis, so it scales with the chart: a pixel on a card
/// sparkline, a visible notch on a maximized Performance page. Carrying the
/// straddling sample lets the polyline enter the chart at its true slope;
/// `chart::x_on_axis` places it off the left edge and the painter clips the
/// overhang.
pub fn visible_slice(history: &[HistoryPoint], seconds: u32) -> &[HistoryPoint] {
    crate::widgets::chart::visible_window(history, seconds, |point| point.t_ms)
}

/// Human label for the graph window ("30 Sekunden"/"30 seconds", "2 min")
/// instead of a hardcoded caption (§14.5).
pub fn window_label(seconds: u32) -> String {
    if seconds < 60 {
        format!(
            "{seconds} {}",
            tm_core::i18n::tr(tm_core::i18n::K::SecondsSuffix)
        )
    } else {
        format!(
            "{} {}",
            seconds / 60,
            tm_core::i18n::tr(tm_core::i18n::K::MinShort)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
}

fn resource_color(pal: &Palette, kind: ResourceKind) -> Color32 {
    match kind {
        ResourceKind::Cpu => pal.cpu_graph,
        ResourceKind::Memory => pal.memory_graph,
        ResourceKind::Disk => pal.disk_graph,
        ResourceKind::Network => pal.network_graph,
        ResourceKind::Gpu => pal.gpu_graph,
    }
}

#[derive(Clone)]
pub struct ResourceEntry {
    pub kind: ResourceKind,
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub value_line: String,
}

/// Cached per-tick Performance view data so idle/hover/scroll frames avoid
/// rebuilding the resource card list and sparkline series on every repaint.
#[derive(Default)]
pub struct Cache {
    entries_key: Option<(u64, i18n::Lang)>,
    entries: Vec<ResourceEntry>,
    card_series_key: Option<(u64, usize, u64, u32, i18n::Lang)>,
    card_series: Vec<Vec<Option<f64>>>,
}

/// Gutter between the page edges and the content — captions, titles, stats
/// and charts all share it so their edges line up.
const GUTTER: f32 = 16.0;

/// The card column's width handle: also the card list's next Tab stop.
const CARD_SPLITTER_ID: &str = "performance-card-splitter";

/// Kernel-time color. Task Manager draws the kernel share as a deeper band of
/// the same accent (§14.4) and we did too — as `cpu_graph.gamma_multiply()`,
/// which is the same cyan at reduced ALPHA, so on a busy core the band and the
/// total it sits inside were one blur. `cpu_kernel_graph` is an opaque indigo
/// instead: still cool, still subordinate, but a hue apart.
fn kernel_color(pal: &Palette) -> Color32 {
    pal.cpu_kernel_graph
}

pub fn show(app: &mut TaskManApp, ui: &mut egui::Ui) {
    let pal = theme::palette(ui);
    let Some(snap) = app.latest_snapshot() else {
        ui.centered_and_justified(|ui| ui.label(i18n::tr(K::GatheringData)));
        return;
    };

    crate::app_ui::tab_header(
        app,
        ui,
        &pal,
        |_app, _ui| {},
        |app, ui| {
            if menu::item(ui, i18n::tr(K::RefreshNow)).clicked() {
                // Regression fix (audit §9): this used to close the menu
                // without doing anything — Refresh now must actually force a
                // fresh sample plus tab-local cache invalidation.
                app.refresh_all();
                ui.close();
            }
        },
    );

    // Selection persists by stable resource key so adapter/device
    // reordering cannot silently switch the selected page (§14.2).
    let lang = i18n::lang();
    let entries_key = (snap.timestamp_ms, lang);
    let mut cache = std::mem::take(&mut app.perf_cache);
    if cache.entries_key != Some(entries_key) {
        cache.entries = build_resource_list_from(&snap);
        cache.entries_key = Some(entries_key);
    }
    let series_key = (
        snap.timestamp_ms,
        app.history.len(),
        app.history.last().map_or(0, |p| p.t_ms),
        app.shared.settings.graph_seconds,
        lang,
    );
    if cache.card_series_key != Some(series_key) {
        let win = window(app);
        cache.card_series = cache
            .entries
            .iter()
            .map(|e| match e.kind {
                ResourceKind::Cpu => cpu_total_series(win),
                ResourceKind::Memory => memory_share_series(win),
                ResourceKind::Disk => disk_activity_series(win, &e.key),
                ResourceKind::Network => net_series(win, &e.key, 1),
                ResourceKind::Gpu => gpu_util_series(win, &e.key),
            })
            .collect();
        cache.card_series_key = Some(series_key);
    }
    let entries = &cache.entries;
    let card_series = &cache.card_series;
    if !entries.iter().any(|e| e.key == app.perf_selected_key) {
        app.perf_selected_key = entries
            .first()
            .map_or_else(|| "cpu".into(), |e| e.key.clone());
    }

    // While a dialog is up it owns the keyboard: card selection, type-ahead
    // and arrow keys all stand down (`TaskManApp::modal_open`).
    let dialog_open = app.modal_open();
    // Task-Manager-style type navigation over the resource cards: a plain
    // letter selects the next card whose title begins with it, and the card
    // column scrolls vertically to keep it in view.
    if let Some(typed) = search::list_type_ahead(ui.ctx(), "performance", dialog_open) {
        let selected = Some(app.perf_selected_key.clone());
        let candidates = entries
            .iter()
            .map(|e| (e.key.clone(), e.title.as_str()))
            .collect::<Vec<_>>();
        if let Some(key) = search::type_ahead_match(candidates, selected, &typed) {
            app.perf_selected_key = key.clone();
            app.perf_jump_to = Some(key.clone());
            app.shared.settings.perf_selected_key = key;
            app.save_settings();
        }
    }

    // Arrow/Home/End/Page movement through the cards, in the same
    // build_resource_list order the type-ahead walks. The card list is not
    // virtualized, so the one-shot `perf_jump_to` + `scroll_to_me` route is
    // the safe scroll path here.
    if let Some(nav) = search::list_nav(ui.ctx(), dialog_open) {
        let current = entries.iter().position(|e| e.key == app.perf_selected_key);
        // A page is the card column's visible span: 64 px cards plus the
        // item spacing between them.
        let page_rows = (ui.available_height() / (CARD_H + 8.0)).max(1.0) as usize;
        if let Some(next) = search::moved_index(entries.len(), current, nav, page_rows)
            && let Some(entry) = entries.get(next)
        {
            app.perf_selected_key = entry.key.clone();
            app.perf_jump_to = Some(entry.key.clone());
            app.shared.settings.perf_selected_key = entry.key.clone();
            app.save_settings();
        }
    }

    ui.horizontal_top(|ui| {
        // ---------------- left column of cards (user-resizable) -------------
        let mut card_w = app.shared.settings.perf_card_width.clamp(180.0, 520.0);
        let card_rect = egui::Rect::from_min_size(
            ui.available_rect_before_wrap().min,
            egui::vec2(card_w, ui.available_height()),
        );
        let cards_focus = ui.interact(
            card_rect,
            search::content_focus_id("performance"),
            egui::Sense::focusable_noninteractive(),
        );
        if cards_focus.has_focus() {
            ui.ctx().memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    cards_focus.id,
                    egui::EventFilter {
                        tab: true,
                        vertical_arrows: true,
                        horizontal_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let tab_pressed = ui.input(|input| {
                input.key_pressed(egui::Key::Tab) && !input.modifiers.ctrl && !input.modifiers.alt
            });
            let reverse = ui.input(|input| input.modifiers.shift);
            if tab_pressed {
                if reverse {
                    let last_toolbar = ui.ctx().data(|d| {
                        d.get_temp::<Vec<(egui::Id, f32)>>(egui::Id::unique(
                            "tm-toolbar-focus-items",
                        ))
                        .and_then(|items| {
                            let mut sorted = items;
                            sorted.sort_by(|l, r| l.1.total_cmp(&r.1));
                            sorted.last().map(|item| item.0)
                        })
                    });
                    let target =
                        last_toolbar.unwrap_or_else(|| egui::Id::unique("tm-sidebar-settings"));
                    ui.ctx().memory_mut(|memory| {
                        memory.request_focus(target);
                        memory.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
                } else {
                    // On to the splitter; egui walks the graphs from there.
                    ui.ctx().memory_mut(|memory| {
                        memory.request_focus(egui::Id::unique(CARD_SPLITTER_ID));
                        memory.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|input| input.consume_key(Default::default(), egui::Key::Tab));
                }
            }
        }
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::unique("tm-content-present"), "performance")
        });
        let ak = ui.ctx().is_accesskit_enabled();
        cards_focus
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Unknown, true, app.tab.label()));
        if ak {
            ui.ctx().accesskit_node_builder(cards_focus.id, |node| {
                node.set_role(egui::accesskit::Role::List);
                node.set_label(app.tab.label());
                node.set_size_of_set(entries.len());
            });
        }
        egui::ScrollArea::vertical()
            .id_salt("perf-cards")
            .show(ui, |ui| {
                ui.set_width(card_w);
                ui.vertical(|ui| {
                    for (index, (e, samples)) in entries.iter().zip(card_series.iter()).enumerate()
                    {
                        let selected = e.key == app.perf_selected_key;
                        card_ui(
                            app,
                            ui,
                            &pal,
                            e,
                            selected,
                            samples,
                            index,
                            entries.len(),
                            ak,
                        );
                    }
                    ui.add_space(8.0);
                });
            });

        // Drag splitter between the card column and the detail area.
        // egui's `drag_delta()` is movement since LAST FRAME, so it must
        // accumulate onto the LIVE width each frame. A frozen drag-start
        // value plus one frame of delta reset `card_w` to ~its starting
        // value every frame, so the splitter never followed the cursor
        // (the same root cause as the table column resize bug).
        let split_h = ui.available_height();
        let (srect, _) = ui.allocate_exact_size(egui::vec2(10.0, split_h), egui::Sense::hover());
        let sresp = ui.interact(
            srect,
            egui::Id::unique(CARD_SPLITTER_ID),
            egui::Sense::click_and_drag(),
        );
        sresp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Unknown, true, i18n::tr(K::PerfCardsWidth))
        });
        if ak {
            ui.ctx().accesskit_node_builder(sresp.id, |node| {
                node.set_role(egui::accesskit::Role::Splitter);
                node.set_label(i18n::tr(K::PerfCardsWidth));
                node.set_value(format!("{} px", card_w.round()));
            });
        }
        if sresp.hovered() || sresp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        if sresp.dragged() {
            card_w = (card_w + sresp.drag_delta().x).clamp(180.0, 520.0);
            app.shared.settings.perf_card_width = card_w;
            ui.painter().line_segment(
                [
                    Pos2::new(srect.center().x, srect.top()),
                    Pos2::new(srect.center().x, srect.bottom()),
                ],
                egui::Stroke::new(2.0, pal.accent),
            );
        }
        if sresp.has_focus() {
            ui.painter().rect_stroke(
                srect.shrink(1.0),
                2.0,
                egui::Stroke::new(2.0, pal.accent),
                egui::StrokeKind::Inside,
            );
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    sresp.id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        ..Default::default()
                    },
                )
            });
            let key = ui.input(|input| {
                [egui::Key::ArrowLeft, egui::Key::ArrowRight]
                    .into_iter()
                    .find(|key| input.key_pressed(*key) && !input.modifiers.alt)
                    .map(|key| (key, input.modifiers))
            });
            if let Some((key, modifiers)) = key {
                let delta = if modifiers.shift { 32.0 } else { 8.0 };
                let direction = if key == egui::Key::ArrowRight {
                    1.0
                } else {
                    -1.0
                };
                card_w = (card_w + delta * direction).clamp(180.0, 520.0);
                app.shared.settings.perf_card_width = card_w;
                app.save_settings();
                ui.input_mut(|input| {
                    input.consume_key(modifiers, key);
                });
                ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
            }
        }

        ui.add_space(6.0);

        // ---------------- right detail area ---------------------------------
        if let Some(sel) = entries.iter().find(|e| e.key == app.perf_selected_key) {
            egui::ScrollArea::vertical()
                .id_salt("perf-detail")
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.vertical(|ui| match sel.kind {
                        ResourceKind::Cpu => cpu_page(app, ui, &pal),
                        ResourceKind::Memory => memory_page(app, ui, &pal),
                        ResourceKind::Disk => disk_page(app, ui, &pal, sel),
                        ResourceKind::Network => network_page(app, ui, &pal, sel),
                        ResourceKind::Gpu => gpu_page(app, ui, &pal, sel),
                    });
                });
        }
    });
    app.perf_cache = cache;
}

// ---------------------------------------------------------------- cards

/// Left inset of a resource card's mini graph.
const CARD_PAD: f32 = 10.0;
/// Vertical inset of the mini graph inside the card.
const CARD_CHART_INSET: f32 = 8.0;
/// Mini-graph width, in the same 1.55 aspect the cell has always had.
const CARD_CHART_W: f32 = 74.0;
/// Card height (also the unit of the PageUp/PageDown card-span estimate).
const CARD_H: f32 = 64.0;

#[allow(clippy::too_many_arguments)]
fn card_ui(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    pal: &Palette,
    e: &ResourceEntry,
    selected: bool,
    samples: &[Option<f64>],
    index: usize,
    total: usize,
    ak: bool,
) {
    let size = egui::vec2(ui.available_width(), CARD_H);
    // Click-sense WITHOUT the focusable bit (same model as the tablekit
    // rows): the visible selection is the only indicator, and egui's spatial
    // navigation must not drift keyboard focus onto the card column — a
    // focused card would eat the app's arrow navigation and show a dead
    // surface with no ring of its own. Tooltips and clicks are unchanged.
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let resp = ui.interact(
        rect,
        egui::Id::unique(("performance-card", e.kind as u8, e.key.as_str())),
        egui::Sense::CLICK,
    );
    let list_id = search::content_focus_id("performance");
    if ak {
        ui.ctx().register_accesskit_parent(resp.id, list_id);
        ui.ctx().accesskit_node_builder(resp.id, |node| {
            node.set_role(egui::accesskit::Role::ListItem);
            node.set_label(e.title.as_str());
            node.set_value(e.value_line.as_str());
            node.set_selected(selected);
            node.set_position_in_set(index + 1);
            node.set_size_of_set(total);
        });
        if selected {
            ui.ctx().accesskit_node_builder(list_id, |node| {
                node.set_active_descendant(resp.id.accesskit_id());
            });
        }
    }
    // Selected and hovered cards are lifted onto `card_bg`; the mini graph
    // inside then has to sink to keep a visible cell of its own, or it merges
    // with the card it sits on.
    let raised = selected || resp.hovered();
    if selected {
        let focused = ui.memory(|m| m.has_focus(list_id));
        let stroke_color = if focused { pal.accent } else { pal.text_dim };
        ui.painter().rect_filled(rect, 3.0, pal.card_bg);
        ui.painter().rect_stroke(
            rect,
            3.0,
            egui::Stroke::new(1.2, stroke_color),
            egui::StrokeKind::Inside,
        );
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 3.0, pal.card_bg);
    }
    if resp.clicked() {
        ui.ctx()
            .memory_mut(|memory| memory.request_focus(search::content_focus_id("performance")));
        app.perf_selected_key = e.key.clone();
        app.shared.settings.perf_selected_key = app.perf_selected_key.clone();
        app.save_settings();
    }

    // Consume a one-shot type-ahead scroll request for this card. The card
    // list is fully rendered (not virtualized), so the response always
    // exists; `None` align scrolls minimally on the vertical axis only.
    if app.perf_jump_to.as_deref() == Some(e.key.as_str()) {
        resp.scroll_to_me(None);
        app.perf_jump_to = None;
    }

    // Mini graph on the left, painted into the card rect.
    //
    // Sized against the text block beside it rather than by itself: title
    // (17 px) over two 13 px lines occupy some 49 px of the 64 px card, and a
    // 40 px cell next to that reads as a thumbnail of a graph rather than as
    // the card's subject. The cell keeps its 1.55 aspect, so it grows in both
    // directions and the curve inside it does not stretch.
    let chart_rect = egui::Rect::from_min_size(
        Pos2::new(rect.left() + CARD_PAD, rect.top() + CARD_CHART_INSET),
        egui::vec2(CARD_CHART_W, rect.height() - 2.0 * CARD_CHART_INSET),
    );
    let color = resource_color(pal, e.kind);
    let cell_bg = if raised {
        pal.card_bg_sunken
    } else {
        pal.card_bg
    };
    crate::widgets::chart::paint_sparkline_with_gaps(ui, chart_rect, samples, color, cell_bg);

    // Text block: title / subtitle / value. Ellipsized — painter text is
    // drawn unclipped, so long adapter names would bleed past the card.
    let tx = rect.left() + CARD_PAD + CARD_CHART_W + 12.0;
    let max_text_w = rect.right() - 8.0 - tx;
    let title_font = FontId::proportional(17.0);
    let small_font = FontId::proportional(13.0);
    paint_ellipsized(
        ui,
        Pos2::new(tx, rect.top() + 13.0),
        Align2::LEFT_CENTER,
        &e.title,
        title_font,
        pal.text,
        max_text_w,
    );
    if !e.subtitle.is_empty() {
        paint_ellipsized(
            ui,
            Pos2::new(tx, rect.top() + 30.0),
            Align2::LEFT_CENTER,
            &e.subtitle,
            small_font.clone(),
            pal.text_dim,
            max_text_w,
        );
    }
    paint_ellipsized(
        ui,
        Pos2::new(tx, rect.top() + 47.0),
        Align2::LEFT_CENTER,
        &e.value_line,
        small_font,
        pal.text_dim,
        max_text_w,
    );
}

/// Share of `total` that `v` is, in percent, or `None` when no total was
/// reported.
///
/// A share is a derived reading: without a total there is no percentage, only
/// the one a division guard invents. `Some(0.0)` here plotted a calm,
/// measured-looking 0 % on the card whose text line had already read "\u{2014}".
fn pct_of(v: u64, total: u64) -> Option<f64> {
    if total == 0 {
        None
    } else {
        Some(v as f64 / total as f64 * 100.0)
    }
}

/// Memory share history for the card sparkline, `None` where that tick reported
/// no total (see [`pct_of`]).
fn memory_share_series(win: &[HistoryPoint]) -> Vec<Option<f64>> {
    gap_series(win, |point| {
        pct_of(point.mem_used_bytes, point.mem_total_bytes)
    })
}

/// Commit charge history for the Committed chart, in GiB, `None` where that
/// tick reported no commit limit.
///
/// Commit charge is a Windows figure: macOS leaves every commit field at 0 and
/// a Linux kernel without `CommitLimit` reports none either, so 0 is
/// "not reported" (see [`commit_reported`]). Plotted as a sample it drew a
/// measured-looking flat line with a "0 B" hover readout under a caption that
/// already reads "\u{2014}" for the same missing measurement (see
/// [`bytes_or_dash`]). A tick without a limit is a gap; a reported limit with
/// nothing committed stays a real 0 GiB reading.
fn commit_series(win: &[HistoryPoint]) -> Vec<Option<f64>> {
    gap_series(win, |h| {
        (h.commit_limit_bytes > 0).then_some(h.commit_used_bytes as f64 / 1024.0 / 1024.0 / 1024.0)
    })
}

/// Utilization history of one adapter for the card sparkline, `None` where the
/// tick had no measurement.
///
/// [`gpu_series`] answers `NaN` for those ticks because the GPU page's callers
/// test `is_finite`; the card contract is the `Option` shape every other card
/// series uses, so a missing sample is stated once rather than as a sentinel
/// each painter has to remember to filter.
fn gpu_util_series(win: &[HistoryPoint], key: &str) -> Vec<Option<f64>> {
    gpu_series(win, key, GpuField::Util)
        .into_iter()
        .map(|value| value.is_finite().then_some(value))
        .collect()
}

fn build_resource_list_from(snap: &tm_core::model::Snapshot) -> Vec<ResourceEntry> {
    let mut out = Vec::with_capacity(2 + snap.disks.len() + snap.networks.len() + snap.gpus.len());

    out.push(ResourceEntry {
        kind: ResourceKind::Cpu,
        key: "cpu".into(),
        title: "CPU".into(),
        subtitle: String::new(),
        value_line: format!(
            "{}  {}",
            cpu_util_text(&snap.cpu),
            format::format_freq_ghz(snap.cpu.freq_mhz)
        ),
    });

    out.push(ResourceEntry {
        kind: ResourceKind::Memory,
        key: "mem".into(),
        title: i18n::tr(K::MemTitle).into(),
        subtitle: String::new(),
        value_line: memory_usage_text(&snap.memory),
    });

    for d in &snap.disks {
        out.push(ResourceEntry {
            kind: ResourceKind::Disk,
            key: d.mount.clone(),
            title: format!("{} {}", i18n::tr(K::DiskTitle), d.id),
            subtitle: disk_media_label(d),
            value_line: format!(
                "{}{}",
                d.active_pct
                    .map_or_else(|| "\u{2014}".into(), format::format_pct_hdr),
                d.temperature_c
                    .map(|t| format!("  ({t:.0} °C)"))
                    .unwrap_or_default()
            ),
        });
    }

    for n in &snap.networks {
        if n.kind == "Loopback" {
            continue;
        }
        // Card subtitle: adapter model when known, else the interface name.
        let subtitle = if !n.desc.is_empty() {
            n.desc.clone()
        } else if n.kind.is_empty() {
            String::new()
        } else {
            n.name.clone()
        };
        out.push(ResourceEntry {
            kind: ResourceKind::Network,
            key: n.name.clone(),
            title: if n.kind.is_empty() {
                n.name.clone()
            } else {
                n.kind.clone()
            },
            subtitle,
            value_line: i18n::trf(
                K::CardSentRecv,
                &[
                    &format::format_rate(n.sent_bps),
                    &format::format_rate(n.recv_bps),
                ],
            ),
        });
    }

    for g in &snap.gpus {
        out.push(ResourceEntry {
            kind: ResourceKind::Gpu,
            key: g.id.to_string(),
            title: format!("GPU {}", g.id),
            subtitle: g.name.clone(),
            value_line: format!(
                "{}{}",
                gpu_util_text(g),
                g.temperature_c
                    .map(|t| format!("  ({t:.0} °C)"))
                    .unwrap_or_default()
            ),
        });
    }
    out
}

fn disk_media_label(d: &tm_core::model::DiskInfo) -> String {
    let s = d.media.label().to_string();
    if s.is_empty() { d.mount.clone() } else { s }
}

// ---------------------------------------------------------------- helpers

/// Lay out `s` in `font` and `color`, ellipsizing so it fits `max_w`.
///
/// Lays out directly in the final `color` and returns the ready `Arc<Galley>`
/// so callers paint it in one pass instead of laying out twice (first in white
/// to measure and then again in the real color to paint).
fn layout_ellipsized(
    ui: &egui::Ui,
    s: &str,
    font: &FontId,
    color: Color32,
    max_w: f32,
) -> Option<std::sync::Arc<egui::Galley>> {
    if max_w <= 0.0 || s.is_empty() {
        return None;
    }
    let painter = ui.painter();
    let full = painter.layout_no_wrap(s.to_owned(), font.clone(), color);
    if full.size().x <= max_w {
        return Some(full);
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    let mut best: Option<std::sync::Arc<egui::Galley>> = None;
    let mut buf = String::with_capacity(s.len() + 3);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        buf.clear();
        buf.extend(chars[..mid].iter());
        buf.push('…');
        let galley = painter.layout_no_wrap(buf.clone(), font.clone(), color);
        if galley.size().x <= max_w {
            lo = mid;
            best = Some(galley);
        } else {
            hi = mid - 1;
        }
    }
    let mut trimmed: String = chars[..lo].iter().collect();
    let had_trailing_space = trimmed.ends_with(' ');
    while trimmed.ends_with(' ') {
        trimmed.pop();
    }
    if !had_trailing_space && let Some(galley) = best {
        return Some(galley);
    }
    trimmed.push('…');
    Some(painter.layout_no_wrap(trimmed, font.clone(), color))
}

fn paint_ellipsized(
    ui: &egui::Ui,
    pos: Pos2,
    anchor: Align2,
    s: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
) {
    if let Some(galley) = layout_ellipsized(ui, s, &font, color, max_w) {
        let rect = anchor.anchor_size(pos, galley.size());
        ui.painter().galley(rect.min, galley, color);
    }
}

/// Chart block inset by the page gutter so chart edges align with the
/// caption text above (the old code drew charts flush-left at avail−64 —
/// misaligned on BOTH sides).
#[allow(clippy::too_many_arguments)]
fn page_chart(
    ui: &mut egui::Ui,
    id: &'static str,
    label: &str,
    width: f32,
    height: f32,
    series: &[MultiSeries],
    y_max: f64,
    axis: Option<TimeAxis>,
    fmt: ValueFmt,
) -> egui::Response {
    let response = ui
        .push_id(id, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(GUTTER);
                chart_multi(ui, egui::vec2(width, height), series, y_max, axis, fmt)
            })
            .inner
        })
        .inner;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Unknown, true, label));
    if ui.ctx().is_accesskit_enabled() {
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_label(label));
    }
    response
}

/// Hover-readout formatters. Each chart plots in whatever unit its y scale is
/// expressed in, so the readout has to convert back — a bare number would
/// leave the reader guessing whether "1,4" means gigabytes or gigabits.
fn fmt_gib(v: f64) -> String {
    format::format_bytes_loc((v.max(0.0) * 1024.0 * 1024.0 * 1024.0) as u64)
}

fn fmt_mib(v: f64) -> String {
    format::format_bytes_loc((v.max(0.0) * 1024.0 * 1024.0) as u64)
}

/// Byte rate, for the Ethernet and disk transfer charts. NOT bits: realistic
/// traffic quoted in kbps reads as noise, which is why the network page moved
/// to KB/s and MB/s throughout.
fn fmt_byte_rate(v: f64) -> String {
    format::format_rate(v)
}

/// The time-windowed history slice shared by all pages this frame.
fn window(app: &TaskManApp) -> &[HistoryPoint] {
    visible_slice(&app.history, app.shared.settings.graph_seconds)
}

/// One sample per window point, `None` where that point carries no measurement
/// for this series.
///
/// `None` is not interchangeable with `0.0`. A fabricated zero is a reading the
/// user can act on ("the drive is idle", "the adapter is silent") when the
/// truth is "this tick has no sample". The charts split their geometry on gaps,
/// so a missing sample breaks the line instead of drawing the fill-less
/// straight stroke a sentinel value used to produce across the plot. Every
/// series on this page goes through here; the plain `Vec<f64>` form this used
/// to sit next to is gone, because a series that cannot say "no sample" is how
/// those zeros got in.
fn gap_series(win: &[HistoryPoint], f: impl Fn(&HistoryPoint) -> Option<f64>) -> Vec<Option<f64>> {
    win.iter().map(f).collect()
}

fn timestamps(win: &[HistoryPoint]) -> Vec<u64> {
    win.iter().map(|h| h.t_ms).collect()
}

/// Read or write history of one mounted volume, `None` where that mount is not
/// in the tick's snapshot at all — or where its counters came from a source
/// that was not running for that tick.
///
/// The series is still exactly as long as the window — indices must stay
/// aligned with the shared timestamps, otherwise samples plot at wrong x
/// positions (cliffs and shifted curves). What changed is the value for a tick
/// that does not list the mount: it is a gap, not a 0 B/s reading. `map_or(0.0,
/// ..)` made an unmounted or unenumerated drive look idle AND dropped a hard
/// vertical jump into the graph next to the ticks that did measure, i.e. a
/// stroke that belongs to no data run.
///
/// "Measured" is the tick's own `DiskInfo::rates_measured` flag, NOT the
/// presence of an activity percentage: macOS reports byte rates from
/// `IOBlockStorageDriver` while it has no busy-time source at all, so keying the
/// gap on `active_pct` would hide real throughput there. A local disk read
/// carries the flag from the platform sample (see `HistoryPoint::disks`), and a
/// tick whose rates are placeholders becomes a gap instead of a `0 B/s`
/// reading. A measured zero still plots as zero.
fn disk_series(
    win: &[HistoryPoint],
    key: &str,
    pick: impl Fn(&(String, Option<f32>, f64, f64, bool)) -> f64,
) -> Vec<Option<f64>> {
    win.iter()
        .map(|h| {
            h.disks
                .iter()
                .find(|entry| entry.0 == key)
                .filter(|entry| entry.4)
                .map(&pick)
        })
        .collect()
}

fn disk_activity_series(win: &[HistoryPoint], key: &str) -> Vec<Option<f64>> {
    win.iter()
        .map(|h| {
            h.disks
                .iter()
                .find(|(mount, ..)| mount == key)
                .and_then(|d| d.1)
                .map(f64::from)
        })
        .collect()
}

/// Receive (`idx == 1`) or send (`idx == 2`) history of one adapter.
///
/// Same contract as [`disk_series`]: one sample per window point, and `None`
/// where the adapter is not in the tick's snapshot at all (unplugged, disabled,
/// or not enumerated that tick). That used to be a fabricated 0 B/s, which both
/// invented a reading and drew a cliff down to it. Zero traffic from an adapter
/// that IS there stays a measured `Some(0.0)`.
fn net_series(win: &[HistoryPoint], key: &str, idx: usize) -> Vec<Option<f64>> {
    // No zero-filtering either: dropping samples shortens the series and
    // desynchronizes it from `timestamps_ms`. Measured zero plots as zero —
    // honest and aligned.
    win.iter()
        .map(|h| {
            h.nets
                .iter()
                .find(|(m, ..)| m == key)
                .map(|(_, recv, sent)| if idx == 1 { *recv } else { *sent })
        })
        .collect()
}

/// Highest MEASURED value across some gap series, for a chart's y scale.
///
/// Gaps are skipped rather than counted as a zero reading. A non-finite sample
/// is skipped as well: `f64::max` would ignore it, but the scale would then be
/// decided by whatever `nice_rate_max` makes of the remaining peak - and a
/// non-finite peak of its own would silently collapse a rate chart to its
/// 1 KB/s floor, which reads as "nothing happened" on a chart that is in fact
/// reporting bytes. Filtering here keeps the scale a function of real readings.
fn peak_measured<'a>(samples: impl Iterator<Item = &'a Option<f64>>) -> f64 {
    samples
        .filter_map(|sample| *sample)
        .filter(|value| value.is_finite())
        .fold(0.0f64, f64::max)
}

/// Whether an engine the adapter did not report on a tick can only mean that
/// engine was idle there.
///
/// PDH publishes a GPU Engine instance only while something is scheduled on
/// it, but the engine TYPES a Windows adapter knows are a fixed enumeration:
/// a missing instance is an idle engine, and "Copy 0 %" is a reading. The
/// Linux backends name an adapter's engines from what the driver exposes (DRM
/// fdinfo engine keys, NVML codec counters), and the proprietary NVIDIA
/// driver publishes no copy-engine counter at all - an engine that never
/// appears there is one the platform cannot measure, and a zero would claim
/// it can. Same shape of decision as `shows_shared` further down this page.
fn unreported_engine_is_idle() -> bool {
    cfg!(target_os = "windows")
}

/// Whether this adapter reported `engine` anywhere in the visible window.
fn engine_in_window(win: &[HistoryPoint], key: &str, engine: &str) -> bool {
    win.iter().any(|h| {
        h.gpu_engines
            .iter()
            .any(|(id, name, _)| id.to_string() == key && name == engine)
    })
}

/// Whether this adapter measures `engine` at all: in the newest snapshot or
/// anywhere in the visible window.
fn engine_measured(
    win: &[HistoryPoint],
    snapshot: &[tm_core::model::GpuEngine],
    key: &str,
    engine: &str,
) -> bool {
    snapshot.iter().any(|e| e.name == engine) || engine_in_window(win, key, engine)
}

/// Utilization history of ONE engine type on one adapter.
///
/// A tick where the adapter reported no instance of that engine is a real
/// zero, not a gap, where the platform's engine enumeration is fixed and the
/// engine is merely idle: PDH omits an idle engine instance, so "no NVENC
/// instance" means nothing was encoding. That reading is only available for
/// an engine the adapter measures at all, which is why a series with no
/// sample in the whole window is gaps throughout instead: a flat 0 % line
/// would claim the platform can measure hardware it never reported.
fn gpu_engine_series(win: &[HistoryPoint], key: &str, engine: &str) -> Vec<f64> {
    if !engine_in_window(win, key, engine) && !unreported_engine_is_idle() {
        return vec![f64::NAN; win.len()];
    }
    win.iter()
        .map(|h| {
            let Some(adapter) = h.gpus.iter().find(|point| point.id.to_string() == key) else {
                return f64::NAN;
            };
            if !adapter.util_pct_available {
                return f64::NAN;
            }
            h.gpu_engines
                .iter()
                .filter(|(id, name, _)| id.to_string() == key && name == engine)
                .map(|(.., util)| f64::from(*util))
                .fold(0.0f64, f64::max)
        })
        .collect()
}

/// Engine types this adapter has reported at any point in the visible window,
/// in a stable order.
///
/// Taken from the history and not just the newest snapshot on purpose: the
/// snapshot's engine list is sorted by utilization and truncated, so an engine
/// that has just gone idle would drop out of the menu the moment the user
/// wanted to look at what it had been doing.
fn gpu_engine_names(
    win: &[HistoryPoint],
    snapshot: &[tm_core::model::GpuEngine],
    key: &str,
) -> Vec<String> {
    let has_measurement = !snapshot.is_empty()
        || win.iter().any(|point| {
            point
                .gpu_engines
                .iter()
                .any(|(id, ..)| id.to_string() == key)
        });
    if !has_measurement {
        return Vec::new();
    }
    let mut names: Vec<String> = vec![
        "3D".into(),
        "Copy".into(),
        "VideoEncode".into(),
        "VideoDecode".into(),
        "Compute".into(),
    ];
    for e in snapshot {
        if !names.contains(&e.name) {
            names.push(e.name.clone());
        }
    }
    for (id, name, _) in win.iter().flat_map(|h| h.gpu_engines.iter()) {
        if id.to_string() == key && !names.contains(name) {
            names.push(name.clone());
        }
    }
    names.sort_by(|a, b| engine_rank(a).cmp(&engine_rank(b)).then_with(|| a.cmp(b)));
    names
}

/// Task Manager's engine ordering: the ones a person looks for first.
/// Anything unrecognized keeps its name order after them.
fn engine_rank(name: &str) -> u8 {
    match name {
        "3D" => 0,
        "Copy" => 1,
        "VideoEncode" => 2,
        "VideoDecode" => 3,
        "Compute" => 4,
        "VideoProcessing" => 5,
        "Security" => 6,
        _ => 7,
    }
}

/// Human-readable engine label. PDH reports the raw D3D engine-type names, and
/// "VideoEncode" in the graph caption of a task manager should read the way it
/// does in every other task manager.
fn engine_label(name: &str) -> String {
    match name {
        "VideoDecode" => "Video Decode".to_string(),
        "VideoEncode" => "Video Encode".to_string(),
        "VideoProcessing" => "Video Processing".to_string(),
        other => other.to_string(),
    }
}

/// Selected field of one GPU's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuField {
    Util,
    Dedicated,
    Shared,
}

fn gpu_series(win: &[HistoryPoint], key: &str, field: GpuField) -> Vec<f64> {
    win.iter()
        .map(|h| {
            h.gpus
                .iter()
                .find(|point| point.id.to_string() == key)
                .map_or(f64::NAN, |point| match field {
                    GpuField::Util if point.util_pct_available => point.util_pct as f64,
                    GpuField::Util => f64::NAN,
                    GpuField::Dedicated if point.dedicated_mem_available => {
                        point.dedicated_used_bytes as f64
                    }
                    GpuField::Dedicated => f64::NAN,
                    GpuField::Shared if point.shared_mem_available => {
                        point.shared_used_bytes as f64
                    }
                    GpuField::Shared => f64::NAN,
                })
        })
        .collect()
}

fn gpu_util_text(gpu: &tm_core::model::GpuInfo) -> String {
    if gpu.util_pct_available {
        format::format_pct_hdr(gpu.util_pct)
    } else {
        "\u{2014}".to_string()
    }
}

fn cpu_util_text(cpu: &tm_core::model::CpuInfo) -> String {
    if cpu.utilization_pct_available {
        format::format_pct_hdr(cpu.utilization_pct)
    } else {
        "\u{2014}".to_string()
    }
}

/// Memory page header: "used/total (share)", or "\u{2014}" while the platform
/// reports no total.
///
/// The whole line goes, not just the share: with `total_bytes == 0` the byte
/// pair is equally unmeasured, and "13.6 GB/0 B" claims a total the platform
/// never gave.
fn memory_usage_text(mem: &tm_core::model::MemoryInfo) -> String {
    let Some(pct) = mem.used_pct() else {
        return "\u{2014}".to_string();
    };
    format!(
        "{}/{} ({})",
        format::format_bytes_loc(mem.used_bytes),
        format::format_bytes_loc(mem.total_bytes),
        format::format_pct_hdr(pct)
    )
}

/// A byte total for a caption, or "\u{2014}" when the platform reports no such
/// total.
///
/// `format_bytes_loc(0)` states a measured zero, so a caption carrying a total
/// the platform never gave would contradict the header above it — which already
/// reads "\u{2014}" for the same missing measurement (see [`memory_usage_text`]).
fn bytes_or_dash(bytes: u64) -> String {
    if bytes == 0 {
        "\u{2014}".to_string()
    } else {
        format::format_bytes_loc(bytes)
    }
}

/// Page title row: big name left, detail right.
fn page_title(ui: &mut egui::Ui, pal: &Palette, title: &str, right: &str) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), egui::Sense::hover());
    ui.painter().text(
        Pos2::new(rect.left() + GUTTER, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(31.0),
        pal.text,
    );
    ui.painter().text(
        Pos2::new(rect.right() - GUTTER, rect.center().y),
        Align2::RIGHT_CENTER,
        right,
        FontId::proportional(17.0),
        pal.text,
    );
}

/// Caption row: dim caption left, scale max right.
fn caption(ui: &mut egui::Ui, pal: &Palette, left: &str, right: &str) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 20.0), egui::Sense::hover());
    ui.painter().text(
        Pos2::new(rect.left() + GUTTER, rect.center().y),
        Align2::LEFT_CENTER,
        left,
        FontId::proportional(11.5),
        pal.text_dim,
    );
    ui.painter().text(
        Pos2::new(rect.right() - GUTTER, rect.center().y),
        Align2::RIGHT_CENTER,
        right,
        FontId::proportional(11.5),
        pal.text_dim,
    );
    resp
}

/// Caption whose left label carries a "this switches" dropdown marker and
/// then either a trailing part (", 1min") or a right-aligned current value
/// ("1 %"). The marker is drawn, not typed: a `▾` glyph renders as a tofu box
/// in any font that lacks it (Segoe UI Variable does), and a switchable
/// graph's affordance must never read as a broken placeholder.
#[allow(clippy::too_many_arguments)]
fn caption_dropdown_impl(
    ui: &mut egui::Ui,
    pal: &Palette,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    width: f32,
    left_inset: f32,
    right_inset: f32,
    title: &str,
    after_arrow: Option<&str>,
    right_text: Option<&str>,
) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 20.0), egui::Sense::hover());
    let painter = ui.painter();
    let font = FontId::proportional(11.5);
    let center_y = rect.center().y;
    let left = rect.left() + left_inset;
    let s = 3.2f32;

    let right_galley =
        right_text.map(|text| painter.layout_no_wrap(text.to_owned(), font.clone(), pal.text_dim));
    let right_w = right_galley
        .as_ref()
        .map_or(0.0, |galley| galley.size().x + 8.0);
    let after_galley =
        after_arrow.map(|text| painter.layout_no_wrap(text.to_owned(), font.clone(), pal.text_dim));
    let after_w = after_galley.as_ref().map_or(0.0, |galley| galley.size().x);
    let max_title_w = (rect.right() - right_inset - left - right_w - after_w - 18.0).max(24.0);
    let title_galley = layout_ellipsized(ui, title, &font, pal.text_dim, max_title_w);
    let title_width = title_galley.as_ref().map_or(0.0, |galley| galley.size().x);
    let marker_x = left + title_width + 5.0;

    let dropdown_rect = egui::Rect::from_min_max(
        Pos2::new(left, rect.top()),
        Pos2::new(marker_x + s + 6.0, rect.bottom()),
    );
    let arrow_resp = ui
        .interact(
            dropdown_rect,
            ui.scope_id().with(id_salt),
            egui::Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    arrow_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    if arrow_resp.has_focus() {
        painter.rect_stroke(
            dropdown_rect,
            2.0,
            egui::Stroke::new(2.0, pal.accent),
            egui::StrokeKind::Inside,
        );
    }

    let is_hovered = arrow_resp.hovered();
    let text_color = if is_hovered { pal.text } else { pal.text_dim };

    if let Some(galley) = title_galley {
        let galley = if is_hovered {
            painter.layout_no_wrap(galley.text().to_owned(), font.clone(), text_color)
        } else {
            galley
        };
        let pos = Align2::LEFT_CENTER
            .anchor_size(Pos2::new(left, center_y), galley.size())
            .min;
        painter.galley(pos, galley, text_color);
    }
    painter.add(egui::Shape::convex_polygon(
        vec![
            Pos2::new(marker_x - s, center_y - s * 0.45),
            Pos2::new(marker_x + s, center_y - s * 0.45),
            Pos2::new(marker_x, center_y + s * 0.7),
        ],
        text_color,
        egui::Stroke::NONE,
    ));
    if let Some(galley) = after_galley {
        let pos = Align2::LEFT_CENTER
            .anchor_size(Pos2::new(marker_x + s + 4.0, center_y), galley.size())
            .min;
        painter.galley(pos, galley, pal.text_dim);
    }
    if let Some(galley) = right_galley {
        let pos = Align2::RIGHT_CENTER
            .anchor_size(
                Pos2::new(rect.right() - right_inset, center_y),
                galley.size(),
            )
            .min;
        painter.galley(pos, galley, pal.text_dim);
    }
    arrow_resp
}

fn caption_dropdown(ui: &mut egui::Ui, pal: &Palette, title: &str, rest: &str) -> egui::Response {
    let suffix = format!(", {rest}");
    caption_dropdown_impl(
        ui,
        pal,
        "gpu_metric_arrow",
        ui.available_width(),
        GUTTER,
        GUTTER,
        title,
        Some(&suffix),
        None,
    )
}

fn caption_dropdown_cell(
    ui: &mut egui::Ui,
    pal: &Palette,
    slot: usize,
    width: f32,
    title: &str,
    right_pct: &str,
) -> egui::Response {
    caption_dropdown_impl(
        ui,
        pal,
        ("gpu_metric_arrow", slot),
        width,
        0.0,
        0.0,
        title,
        None,
        Some(right_pct),
    )
}

/// Big-value stat (label above, large number below).
fn big_stat(ui: &mut egui::Ui, pal: &Palette, label: &str, value: &str, w: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 56.0), egui::Sense::hover());
    let label_font = FontId::proportional(13.0);
    let value_font = crate::theme::font_display_in(ui, 23.0);
    paint_ellipsized(
        ui,
        Pos2::new(rect.left(), rect.top() + 9.0),
        Align2::LEFT_CENTER,
        label,
        label_font,
        pal.text_dim,
        w - 4.0,
    );
    paint_ellipsized(
        ui,
        Pos2::new(rect.left(), rect.bottom() - 12.0),
        Align2::LEFT_CENTER,
        value,
        value_font,
        pal.text,
        w - 4.0,
    );
}

/// Medium stat (label above, medium number below).
fn med_stat(ui: &mut egui::Ui, pal: &Palette, label: &str, value: &str, w: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 48.0), egui::Sense::hover());
    let label_font = FontId::proportional(13.0);
    let value_font = crate::theme::font_display_in(ui, 23.0);
    paint_ellipsized(
        ui,
        Pos2::new(rect.left(), rect.top() + 9.0),
        Align2::LEFT_CENTER,
        label,
        label_font,
        pal.text_dim,
        w - 4.0,
    );
    paint_ellipsized(
        ui,
        Pos2::new(rect.left(), rect.bottom() - 12.0),
        Align2::LEFT_CENTER,
        value,
        value_font,
        pal.text,
        w - 4.0,
    );
}

/// Key/value row for the right-hand details list. Fixed 190 px key column
/// (like TM); both sides ellipsized so long localized keys can never
/// collide with the value and long values stay inside the page gutter.
fn kv_row(ui: &mut egui::Ui, pal: &Palette, key: &str, value: &str) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 23.0), egui::Sense::hover());
    let key_font = FontId::proportional(13.0);
    let value_font = FontId::proportional(13.0);
    let value_x = rect.left() + 190.0;
    paint_ellipsized(
        ui,
        Pos2::new(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        key,
        key_font,
        pal.text_dim,
        190.0 - 8.0,
    );
    paint_ellipsized(
        ui,
        Pos2::new(value_x, rect.center().y),
        Align2::LEFT_CENTER,
        value,
        value_font,
        pal.text,
        rect.right() - GUTTER - value_x,
    );
}

fn content_width(ui: &egui::Ui) -> f32 {
    ui.available_width() - 2.0 * GUTTER
}

/// Calculates in-use (active) physical memory for the composition bar.
///
/// The kernel's page lists partition RAM into: Active (in use) + Modified +
/// Standby + Free. `mem.used_bytes` is `total_bytes - available_bytes` (where
/// available is Standby + Free), so `mem.used_bytes` already represents
/// active + modified and must NOT subtract standby again.
fn memory_composition_used(mem: &tm_core::model::MemoryInfo) -> u64 {
    let non_in_use = mem
        .modified_bytes
        .saturating_add(mem.standby_bytes)
        .saturating_add(mem.free_bytes);
    mem.total_bytes
        .saturating_sub(non_in_use)
        .max(mem.used_bytes.saturating_sub(mem.modified_bytes))
}

/// Native Task Manager's memory composition bar: one horizontal strip whose
/// segments are the kernel's page lists. Drawn only when the platform
/// reported them — a bar built from zeros would claim every list is empty.
fn memory_composition_bar(ui: &mut egui::Ui, pal: &Palette, mem: &tm_core::model::MemoryInfo) {
    if mem.modified_bytes == 0 && mem.standby_bytes == 0 && mem.free_bytes == 0 {
        return;
    }
    let used = memory_composition_used(mem);
    let segments = [
        (used, i18n::tr(K::StatInUse), pal.memory_graph),
        (
            mem.modified_bytes,
            i18n::tr(K::MemModified),
            pal.disk_write_graph,
        ),
        (
            mem.standby_bytes,
            i18n::tr(K::MemStandby),
            theme::toned(pal, pal.memory_graph, 0.62),
        ),
        (mem.free_bytes, i18n::tr(K::MemFree), pal.card_bg_hover),
    ];
    let total: u64 = segments.iter().map(|(bytes, ..)| *bytes).sum();
    if total == 0 {
        return;
    }

    let width = content_width(ui);
    let bar_h = 18.0;
    ui.horizontal(|ui| {
        ui.add_space(GUTTER);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, bar_h), egui::Sense::hover());
        let mut x = rect.left();
        for (bytes, _, color) in segments {
            if bytes == 0 {
                continue;
            }
            let w = rect.width() * (bytes as f32 / total as f32);
            let seg =
                egui::Rect::from_min_size(egui::Pos2::new(x, rect.top()), egui::vec2(w, bar_h));
            ui.painter().rect_filled(seg, 0.0, color);
            x += w;
        }
        ui.painter().rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, pal.stroke),
            egui::StrokeKind::Inside,
        );
    });

    // Legend rows carry the numbers: a strip alone cannot say how many bytes a
    // segment holds, and the segments have no hover targets of their own.
    ui.horizontal(|ui| {
        ui.add_space(GUTTER);
        for (bytes, label, color) in segments {
            let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().rect_filled(dot, 2.0, color);
            ui.label(
                egui::RichText::new(format!("{label} {}", format::format_bytes_loc(bytes)))
                    .size(11.5)
                    .color(pal.text_dim),
            );
            ui.add_space(10.0);
        }
    });
}

/// Page-bottom layout: big stats on the left, key/value details on the
/// right — or stacked vertically when the detail area is too narrow for
/// both (otherwise egui squeezes the kv column to zero width and the
/// details silently vanish).
fn stats_block(
    ui: &mut egui::Ui,
    stats_w: f32,
    stats: impl FnOnce(&mut egui::Ui),
    details: impl FnOnce(&mut egui::Ui),
) {
    const KV_MIN: f32 = 260.0;
    const GAP: f32 = 30.0;
    if ui.available_width() >= GUTTER + stats_w + GAP + KV_MIN {
        ui.horizontal_top(|ui| {
            ui.add_space(GUTTER);
            stats(ui);
            ui.add_space(GAP);
            details(ui);
        });
    } else {
        ui.add_space(12.0);
        ui.horizontal_top(|ui| {
            ui.add_space(GUTTER);
            stats(ui);
        });
        ui.add_space(12.0);
        ui.horizontal_top(|ui| {
            ui.add_space(GUTTER);
            details(ui);
        });
    }
}

// ---------------------------------------------------------------- CPU page

fn logical_grid_layout(width: f32, cores: usize) -> (usize, f32, f32) {
    const GAP: f32 = 8.0;
    if cores == 0 {
        return (1, width.max(60.0), 48.0);
    }
    let min_cols = if cores > 1 { 2 } else { 1 };
    let max_cols = (((width + GAP) / (78.0 + GAP)).floor() as usize)
        .max(min_cols)
        .min(cores);
    let page_aspect = (width / 420.0).clamp(1.0, 2.4);
    let target =
        ((cores as f32 * page_aspect / 1.8).sqrt().round() as usize).clamp(min_cols, max_cols);

    // Prefer an even final row when a nearby column count divides the core
    // count. This keeps 16→4×4 and 64→8×8 while still adapting on narrow UI.
    let start = target.saturating_sub(2).max(min_cols);
    let end = (target + 2).min(max_cols);
    let cols = (start..=end)
        .min_by(|a, b| {
            let score = |cols: usize| {
                let blanks = (cols - cores % cols) % cols;
                (cols.abs_diff(target) as f32) + blanks as f32 * 0.45
            };
            score(*a)
                .partial_cmp(&score(*b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(target);
    let cell_width = ((width - GAP * (cols - 1) as f32) / cols as f32).max(42.0);
    let cell_height = (cell_width / 1.9).clamp(48.0, 86.0);
    (cols, cell_width, cell_height)
}

/// Number of tiles the logical-processor grid keeps: the newest per-core
/// measurement in the visible window, else the newest snapshot's own count.
///
/// The grid used to be sized from `snap.cpu.per_core_pct.len()` alone. A tick
/// where the sampler had no CPU window (Windows publishes an empty vector when
/// its two-sample load delta is missing, Linux when `/proc/stat` could not be
/// read) therefore reported zero cores, and the whole page flipped to the
/// aggregate chart — and back again one tick later. The count is a property of
/// the machine, not of a single tick, so it is taken from the newest point that
/// actually measured per-core load; a tick without per-core data keeps the grid
/// and shows unavailable samples in every tile (see [`per_core_series`]).
fn grid_core_count(win: &[HistoryPoint], snapshot_len: usize) -> usize {
    win.iter()
        .rev()
        .find_map(|point| (!point.per_core.is_empty()).then_some(point.per_core.len()))
        .unwrap_or(snapshot_len)
}

/// `true` when a point's kernel sample belongs to the same tick AND the same
/// core set as its per-core values.
///
/// The aggregate CPU band and the per-core kernel tiles share this one rule (see
/// [`cpu_kernel_series`] and [`per_core_series`]) so a page can never chart a
/// kernel band it cannot vouch for: a truncated or stale kernel vector would
/// otherwise be paired with per-core values it does not describe, and the band
/// would be drawn against a different core set than the tile underneath it.
///
/// The tick's own CPU window belongs in the rule, not beside it. It used to be
/// an `&&` at the aggregate call site only, which left the per-core tiles
/// charting a kernel band on a blind tick while the aggregate chart showed a
/// gap for the very same instant — one page, two answers.
fn kernel_sample_usable(point: &HistoryPoint) -> bool {
    point.cpu_available
        && !point.per_core_kernel.is_empty()
        && point.per_core_kernel.len() == point.per_core.len()
}

/// Aggregate utilization history, `None` where the tick had no usable CPU
/// window. Shared by the CPU card sparkline and the aggregate chart so both read
/// a missing sample the same way.
fn cpu_total_series(win: &[HistoryPoint]) -> Vec<Option<f64>> {
    gap_series(win, |point| {
        point.cpu_available.then_some(f64::from(point.cpu_total))
    })
}

/// Aggregate kernel-time history, `None` unless the tick has a CPU window and a
/// per-core kernel sample that lines up with its per-core values.
fn cpu_kernel_series(win: &[HistoryPoint]) -> Vec<Option<f64>> {
    gap_series(win, |point| {
        kernel_sample_usable(point).then_some(f64::from(point.cpu_kernel))
    })
}

/// One gap series per tile of the logical-processor grid.
///
/// `values` selects the per-core vector of one history point and answers `None`
/// when that point has no usable measurement for the grid at all. A point whose
/// vector is missing, or does not describe `cores` tiles (a topology change, a
/// tick without per-core data), has NO measurement for any tile: every series
/// gets a `None` at that instant. Pushing a sentinel instead is what put a
/// stroke that belongs to no data run across the tiles — a gap read as a value
/// drew a straight line that bridged the missing region — and a fabricated 0 %
/// would additionally claim that a busy core was idle.
fn per_core_series<'a>(
    win: &'a [HistoryPoint],
    cores: usize,
    values: impl Fn(&'a HistoryPoint) -> Option<&'a [f32]>,
) -> Vec<Vec<Option<f64>>> {
    let mut out: Vec<Vec<Option<f64>>> =
        (0..cores).map(|_| Vec::with_capacity(win.len())).collect();
    for point in win {
        match values(point).filter(|measured| measured.len() == cores) {
            Some(measured) => {
                for (tile, value) in out.iter_mut().zip(measured) {
                    // A non-finite per-core sample is a backend's "no value" too.
                    tile.push(value.is_finite().then_some(f64::from(*value)));
                }
            }
            None => {
                for tile in &mut out {
                    tile.push(None);
                }
            }
        }
    }
    out
}

/// One tile's samples in the painter's convention: `f64` with NaN for "this
/// tile has no measurement at that instant".
///
/// `core_chart*` takes `&[f64]` and splits its geometry on non-finite samples.
/// The series themselves stay `Option<f64>` so that "no measurement" is stated
/// once, where the data is extracted, instead of being re-derived from a
/// sentinel by every consumer.
fn tile_samples(samples: &[Option<f64>]) -> Vec<f64> {
    samples
        .iter()
        .map(|sample| sample.unwrap_or(f64::NAN))
        .collect()
}

/// Percentage readout for a gap-aware sample: the value, or the same dash the
/// charts show for a sample they have no measurement for.
fn fmt_sample_percent(sample: Option<f64>) -> String {
    sample
        .filter(|value| value.is_finite())
        .map_or_else(|| "\u{2014}".to_string(), fmt_percent)
}

fn cpu_page(app: &mut TaskManApp, ui: &mut egui::Ui, pal: &Palette) {
    let Some(snap) = app.latest_snapshot() else {
        return;
    };
    // Immutable extraction phase: everything the page renders is pulled out
    // of `app` up front so interaction callbacks can take &mut freely.
    let win = window(app);
    let ts = timestamps(win);
    let axis = TimeAxis::new(&ts, app.shared.settings.graph_seconds);
    let total_series = cpu_total_series(win);
    let kernel_series = cpu_kernel_series(win);
    // The grid's tile count comes from the newest per-core MEASUREMENT, not
    // from the newest snapshot, so a tick without per-core data cannot flip the
    // page to the aggregate chart (see `grid_core_count`).
    let cores = grid_core_count(win, snap.cpu.per_core_pct.len());
    let core_hist = per_core_series(win, cores, |point| Some(point.per_core.as_slice()));
    // Kernel tiles follow the aggregate band's usability rule exactly
    // (`kernel_sample_usable`): a tick that fails it has no kernel sample for
    // any tile either.
    let core_kern = per_core_series(win, cores, |point| {
        if kernel_sample_usable(point) {
            Some(point.per_core_kernel.as_slice())
        } else {
            None
        }
    });
    let logical_mode = app.shared.settings.cpu_graph_mode == "logical";
    let kernels = app.shared.settings.show_kernel_times;

    page_title(ui, pal, "CPU", &snap.cpu.brand);

    caption(
        ui,
        pal,
        &i18n::trf(
            K::UtilizationWindow,
            &[&window_label(app.shared.settings.graph_seconds)],
        ),
        "100 %",
    );

    let width = content_width(ui);

    if logical_mode && cores > 0 {
        // Responsive per-logical-processor grid. Four columns remains the
        // common 16-thread layout; high-core-count CPUs gain columns instead
        // of creating a needlessly tall page.
        let (cols, cell_w, cell_h) = logical_grid_layout(width, cores);
        let gap = 8.0;
        ui.horizontal_top(|ui| {
            ui.add_space(GUTTER);
            let grid_h = cores.div_ceil(cols) as f32 * (cell_h + gap) - gap;
            let grid_rect = egui::Rect::from_min_size(
                ui.available_rect_before_wrap().min,
                egui::vec2(width, grid_h),
            );
            let group = ui.interact(
                grid_rect,
                egui::Id::unique("cpu-logical-chart-group"),
                egui::Sense::focusable_noninteractive(),
            );
            crate::widgets::chart::note_focusable(ui.ctx(), group.id);
            group.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Unknown, true, i18n::tr(K::CpuGraphLogical))
            });
            ui.ctx().accesskit_node_builder(group.id, |node| {
                node.set_role(egui::accesskit::Role::Group);
                node.set_label(i18n::tr(K::CpuGraphLogical));
            });
            let core_id = group.id.with("selected-core");
            let mut selected_core = ui
                .ctx()
                .data(|data| data.get_temp::<usize>(core_id))
                .unwrap_or(0)
                .min(cores - 1);
            let sample = crate::widgets::chart::keyboard_sample(ui, &group, Some(axis), ts.len());
            let core_key = if group.has_focus() && sample.is_some_and(|(_, changed)| !changed) {
                ui.input(|input| {
                    [egui::Key::ArrowUp, egui::Key::ArrowDown]
                        .into_iter()
                        .find(|key| input.key_pressed(*key) && !input.modifiers.any())
                })
            } else {
                None
            };
            if let Some(key) = core_key {
                selected_core = if key == egui::Key::ArrowDown {
                    (selected_core + 1).min(cores - 1)
                } else {
                    selected_core.saturating_sub(1)
                };
                ui.ctx()
                    .data_mut(|data| data.insert_temp(core_id, selected_core));
                ui.input_mut(|input| {
                    input.consume_key(Default::default(), key);
                });
                ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
            }
            if let Some((sample_index, changed)) = sample
                && let Some(value) = core_hist[selected_core].get(sample_index)
            {
                crate::widgets::chart::chart_accessible_value(
                    ui,
                    &group,
                    format!(
                        "CPU {selected_core}, {}: {}",
                        crate::widgets::chart::sample_age(Some(axis), sample_index),
                        fmt_sample_percent(*value)
                    ),
                    changed || core_key.is_some(),
                );
            }
            egui::Grid::new("core-grid")
                .spacing([gap, gap])
                .start_row(0)
                .show(ui, |ui| {
                    for i in 0..cores {
                        // The tiles speak the painter's convention (NaN = no
                        // measurement); the series above state the same thing
                        // as `None` where it is known.
                        let tile = tile_samples(&core_hist[i]);
                        let tile_kernel = if kernels {
                            Some(tile_samples(&core_kern[i]))
                        } else {
                            None
                        };
                        let response = core_chart_grouped(
                            ui,
                            egui::vec2(cell_w, cell_h),
                            &tile,
                            tile_kernel
                                .as_deref()
                                .map(|kernel| (kernel, kernel_color(pal))),
                            pal.cpu_graph,
                            &format!("CPU {i}"),
                            Some(axis),
                            sample
                                .filter(|_| i == selected_core)
                                .map(|(index, _)| index),
                        );
                        cpu_graph_context_menu(app, &response);
                        if (i + 1) % cols == 0 {
                            ui.end_row();
                        }
                    }
                });
            if group.has_focus() {
                ui.painter().rect_stroke(
                    grid_rect.shrink(1.0),
                    3.0,
                    egui::Stroke::new(2.0, pal.accent),
                    egui::StrokeKind::Inside,
                );
            }
            cpu_graph_context_menu(app, &group);
        });
    } else {
        // Overall utilization: one aggregate series (+ kernel overlay).
        // Kernel first so the primary total series paints on top.
        let mut chart_series = Vec::with_capacity(2);
        if kernels {
            chart_series.push(MultiSeries::with_gaps(
                i18n::tr(K::ShowKernelTimesShort),
                kernel_series,
                kernel_color(pal),
            ));
        }
        chart_series.push(MultiSeries::with_gaps(
            i18n::tr(K::SeriesTotal),
            total_series,
            pal.cpu_graph,
        ));
        let resp = page_chart(
            ui,
            "cpu-overall-chart",
            "CPU",
            width,
            180.0,
            &chart_series,
            100.0,
            Some(axis),
            fmt_percent,
        );
        cpu_graph_context_menu(app, &resp);
    }

    ui.add_space(10.0);

    // Stats: left big values, right key/value list.
    stats_block(
        ui,
        490.0,
        |ui| {
            ui.vertical(|ui| {
                let w = 150.0;
                ui.horizontal_top(|ui| {
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatUtilization),
                        &cpu_util_text(&snap.cpu),
                        w,
                    );
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatSpeed),
                        &format::format_freq_ghz(snap.cpu.freq_mhz),
                        w + 30.0,
                    );
                });
                ui.horizontal_top(|ui| {
                    med_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatProcesses),
                        &snap.system.process_count.to_string(),
                        w,
                    );
                    med_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatThreads),
                        &snap.system.thread_count.to_string(),
                        w,
                    );
                    med_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatHandles),
                        &snap.system.handle_count.to_string(),
                        w,
                    );
                });
                big_stat(
                    ui,
                    pal,
                    i18n::tr(K::StatUptime),
                    &snap
                        .system
                        .uptime_s
                        .map_or_else(|| "—".to_owned(), format::format_uptime),
                    w + 60.0,
                );
            });
        },
        |ui| {
            ui.vertical(|ui| {
                let gb = |kb: u64| -> String {
                    if kb == 0 {
                        "\u{2014}".into()
                    } else {
                        format::format_bytes_loc(kb * 1024)
                    }
                };
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvBaseSpeed),
                    &if snap.cpu.freq_base_mhz > 0.0 {
                        format::format_freq_ghz(snap.cpu.freq_base_mhz)
                    } else {
                        "\u{2014}".into()
                    },
                );
                // 0 is the model's "unknown" for both counts (macOS reports no
                // core topology), so it renders like the unknown base speed.
                let count = |n: usize| {
                    if n == 0 {
                        "\u{2014}".to_string()
                    } else {
                        n.to_string()
                    }
                };
                kv_row(ui, pal, i18n::tr(K::KvSockets), &count(snap.cpu.sockets));
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvCores),
                    &count(snap.cpu.physical_cores),
                );
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvLogical),
                    &snap.cpu.logical_count.to_string(),
                );
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvVirtualization),
                    match snap.cpu.virtualization.as_str() {
                        "Enabled" => i18n::tr(K::VirtEnabled),
                        "Disabled" => i18n::tr(K::VirtDisabled),
                        other => other,
                    },
                );
                kv_row(ui, pal, i18n::tr(K::KvL1Cache), &gb(snap.cpu.l1_kb));
                kv_row(ui, pal, i18n::tr(K::KvL2Cache), &gb(snap.cpu.l2_kb));
                kv_row(ui, pal, i18n::tr(K::KvL3Cache), &gb(snap.cpu.l3_kb));
            });
        },
    );
    ui.add_space(16.0);
}

fn time_window_menu_items(app: &mut TaskManApp, ui: &mut egui::Ui) {
    menu::title(ui, i18n::tr(K::GraphWindowLabel));
    menu::separator(ui);
    for secs in [30u32, 60, 120] {
        let current = app.shared.settings.graph_seconds == secs;
        if menu::check(ui, &format!("{secs} s"), current).clicked() {
            app.shared.settings.graph_seconds = secs;
            app.save_settings();
            ui.close();
        }
    }
}

/// Right-click or Menu-key context menu for the graphs that have no other options (memory, disk,
/// network): the time window is the one thing they can change, and a native
/// Task Manager user right-clicks every graph expecting *something*.
fn time_window_context_menu(app: &mut TaskManApp, resp: &egui::Response) {
    let kb_open = resp.has_focus()
        && !app.modal_open()
        && !resp.ctx.any_popup_open()
        && menu::keyboard_menu_requested(&resp.ctx);
    menu::context_menu_kb(resp, kb_open, |ui| {
        ui.set_min_width(170.0);
        time_window_menu_items(app, ui);
    });
}

/// Context menu on the CPU graphs: change graph to overall/logical and
/// toggle the kernel-times overlay (§14.4).
fn cpu_graph_context_menu(app: &mut TaskManApp, resp: &egui::Response) {
    let kb_open = resp.has_focus()
        && !app.modal_open()
        && !resp.ctx.any_popup_open()
        && menu::keyboard_menu_requested(&resp.ctx);
    menu::context_menu_kb(resp, kb_open, |ui| {
        for (mode, key) in [
            ("overall", K::CpuGraphOverall),
            ("logical", K::CpuGraphLogical),
        ] {
            let current = app.shared.settings.cpu_graph_mode == mode;
            if menu::check(ui, i18n::tr(key), current).clicked() {
                app.shared.settings.cpu_graph_mode = mode.into();
                app.save_settings();
                ui.close();
            }
        }
        menu::separator(ui);
        let mut k = app.shared.settings.show_kernel_times;
        if menu::toggle(ui, i18n::tr(K::ShowKernelTimes), &mut k).changed() {
            app.shared.settings.show_kernel_times = k;
            app.save_settings();
        }
    });
}

/// Right-click menu on the GPU utilization graph: "change graph to", the way
/// Task Manager exposes the same choice.
///
/// The adapter's own utilization number is the BUSIEST engine, not a sum, so
/// "Overall" and a single engine are answers to different questions —
/// switching to Video Encode is the only way to see whether NVENC is busy
/// while the 3D engine is pinned.
fn gpu_graph_menu_contents(
    ui: &mut egui::Ui,
    current: &str,
    engines: &[String],
    multi_engine: bool,
    chosen: &mut Option<String>,
    toggled_multi: &mut Option<bool>,
) {
    menu::title(ui, i18n::tr(K::ChangeGraphTo));
    menu::separator(ui);
    if menu::check(ui, i18n::tr(K::CpuGraphOverall), current == "overall").clicked() {
        *chosen = Some("overall".to_string());
        ui.close();
    }
    if !engines.is_empty() {
        if menu::check(ui, i18n::tr(K::GpuAllEngines), current == "all").clicked() {
            *chosen = Some("all".to_string());
            ui.close();
        }
        menu::separator(ui);
        for engine in engines {
            if menu::check(ui, &engine_label(engine), current == *engine).clicked() {
                *chosen = Some(engine.clone());
                ui.close();
            }
        }
        menu::separator(ui);
        if menu::check(ui, i18n::tr(K::GpuMultiEngine), multi_engine).clicked() {
            *toggled_multi = Some(!multi_engine);
            ui.close();
        }
    }
}

fn current_gpu_slot_mode(app: &TaskManApp, slot: Option<usize>) -> String {
    match slot {
        Some(idx) => app.shared.settings.gpu_graph_engines[idx].clone(),
        None => app.shared.settings.gpu_graph_mode.clone(),
    }
}

fn apply_gpu_menu_choice(
    app: &mut TaskManApp,
    slot: Option<usize>,
    chosen: Option<String>,
    toggled_multi: Option<bool>,
) {
    let mut changed = false;
    if let Some(mode) = chosen {
        match slot {
            Some(idx) => app.shared.settings.gpu_graph_engines[idx] = mode,
            None => app.shared.settings.gpu_graph_mode = mode,
        }
        changed = true;
    }
    if let Some(multi) = toggled_multi {
        app.shared.settings.gpu_multi_engine = multi;
        changed = true;
    }
    if changed {
        app.save_settings();
    }
}

fn gpu_graph_context_menu(
    app: &mut TaskManApp,
    resp: &egui::Response,
    slot: Option<usize>,
    engines: &[String],
) {
    let current = current_gpu_slot_mode(app, slot);
    let multi_engine = app.shared.settings.gpu_multi_engine;
    let mut chosen = None;
    let mut toggled_multi = None;
    let kb_open = resp.has_focus()
        && !app.modal_open()
        && !resp.ctx.any_popup_open()
        && menu::keyboard_menu_requested(&resp.ctx);
    menu::context_menu_kb(resp, kb_open, |ui| {
        gpu_graph_menu_contents(
            ui,
            &current,
            engines,
            multi_engine,
            &mut chosen,
            &mut toggled_multi,
        );
        menu::separator(ui);
        time_window_menu_items(app, ui);
    });
    apply_gpu_menu_choice(app, slot, chosen, toggled_multi);
}

fn gpu_graph_dropdown_menu(
    app: &mut TaskManApp,
    resp: &egui::Response,
    slot: Option<usize>,
    engines: &[String],
) {
    let current = current_gpu_slot_mode(app, slot);
    let multi_engine = app.shared.settings.gpu_multi_engine;
    let mut chosen = None;
    let mut toggled_multi = None;
    menu::dropdown_menu(resp, |ui| {
        gpu_graph_menu_contents(
            ui,
            &current,
            engines,
            multi_engine,
            &mut chosen,
            &mut toggled_multi,
        );
    });
    apply_gpu_menu_choice(app, slot, chosen, toggled_multi);
}

// ---------------------------------------------------------------- Memory page

/// A byte reading that is only a reading once the platform reported a RAM
/// total.
///
/// `total_bytes == 0` is the model's "nothing reported" signal, and the header
/// above these rows already reads "\u{2014}" for it (see
/// [`memory_usage_text`]): In use, Total and Available are equally unmeasured
/// in that state, so printing their zeros would contradict the line right above
/// them. A MEASURED zero (an empty cache, a full machine) stays a number,
/// which is why this takes the answer rather than testing the value.
fn mem_bytes_or_dash(reported: bool, bytes: u64) -> String {
    if reported {
        format::format_bytes_loc(bytes)
    } else {
        "\u{2014}".to_string()
    }
}

/// A byte RATE that is only a reading once the tick measured the counter source
/// it comes from.
///
/// The disk backends write `0.0` into `read_bps`/`write_bps` when no interval
/// exists yet or their counter source is not running, and say so in
/// `DiskInfo::rates_measured` — which is NOT the same flag as `active_pct`, a
/// percentage macOS never has (see [`disk_series`]). Printing the placeholder
/// would state an idle drive nobody measured.
fn rate_or_dash(measured: bool, bytes_per_s: f64) -> String {
    if measured {
        format::format_rate_mb(bytes_per_s)
    } else {
        "\u{2014}".to_string()
    }
}

/// `DiskInfo::avg_resp_ms` is 0 when no request completed in the interval or
/// the platform has no source for it. Neither is a response time.
fn response_time_or_dash(avg_resp_ms: f32) -> String {
    if avg_resp_ms > 0.0 {
        format!("{avg_resp_ms:.1} ms")
    } else {
        "\u{2014}".to_string()
    }
}

/// Always takes its line, so the rows below it stay put when the disk goes idle.
fn response_time_row(ui: &mut egui::Ui, pal: &Palette, avg_resp_ms: f32) {
    kv_row(
        ui,
        pal,
        i18n::tr(K::KvAvgResponse),
        &response_time_or_dash(avg_resp_ms),
    );
}

/// Commit charge, cache and the pools are Windows figures: macOS leaves them
/// all at 0 and a Linux kernel without `CommitLimit` reports no commit charge
/// either, so 0 means "not reported", not "measured zero". A row gated on one
/// of these predicates is dropped the way the pagefile row is dropped without
/// swap, so the page never states a value nobody measured (see
/// [`commit_series`] for the same rule on the Committed chart).
///
/// In use, Total and Available stay ungated on their OWN value — a measured
/// zero is a reading — but not on the RAM total, which is what
/// `MemoryInfo::used_pct` keys on as well.
fn commit_reported(m: &tm_core::model::MemoryInfo) -> bool {
    m.commit_total_bytes > 0
}

fn cached_reported(m: &tm_core::model::MemoryInfo) -> bool {
    m.cached_bytes > 0
}

fn paged_pool_reported(m: &tm_core::model::MemoryInfo) -> bool {
    m.paged_pool_bytes > 0
}

fn non_paged_pool_reported(m: &tm_core::model::MemoryInfo) -> bool {
    m.non_paged_pool_bytes > 0
}

/// Whether any pool/cache row exists at all, so the row group is skipped
/// instead of laying out an empty `horizontal_top` strip.
fn pools_reported(m: &tm_core::model::MemoryInfo) -> bool {
    cached_reported(m) || paged_pool_reported(m) || non_paged_pool_reported(m)
}

/// "Page file" on Windows; Linux and macOS call the same backing store swap.
fn swap_label_key() -> K {
    if cfg!(target_os = "windows") {
        K::KvPagefile
    } else {
        K::KvSwap
    }
}

/// Swap usage against its size ("1.2 GB / 32.0 GB"): the used figure alone
/// reads as a bare "0 B" on a machine that has swap but is not using it, which
/// says nothing about how much there is.
fn swap_usage_text(m: &tm_core::model::MemoryInfo) -> String {
    format!(
        "{} / {}",
        format::format_bytes_loc(m.swap_used_bytes),
        format::format_bytes_loc(m.swap_total_bytes)
    )
}

fn memory_page(app: &mut TaskManApp, ui: &mut egui::Ui, pal: &Palette) {
    let Some(snap) = app.latest_snapshot() else {
        return;
    };
    let total_gb = snap.memory.total_bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    page_title(
        ui,
        pal,
        i18n::tr(K::MemTitle),
        &memory_usage_text(&snap.memory),
    );
    let window_text = window_label(app.shared.settings.graph_seconds);
    caption(
        ui,
        pal,
        &i18n::trf(K::MemUsageWindow, &[&window_text]),
        &bytes_or_dash(snap.memory.total_bytes),
    );

    let win = window(app);
    let ts = timestamps(win);
    let axis = TimeAxis::new(&ts, app.shared.settings.graph_seconds);
    let width = content_width(ui);
    let used: Vec<Option<f64>> = gap_series(win, |h| {
        // Same predicate as the header: no RAM total reported is no reading,
        // so the plot breaks instead of drawing a flat 0 GiB line.
        (h.mem_total_bytes > 0).then_some(h.mem_used_bytes as f64 / 1024.0 / 1024.0 / 1024.0)
    });
    let in_use_chart = page_chart(
        ui,
        "memory-in-use-chart",
        i18n::tr(K::StatInUse),
        width,
        180.0,
        &[MultiSeries::with_gaps(
            i18n::tr(K::StatInUse),
            used,
            pal.memory_graph,
        )],
        total_gb.max(0.1),
        Some(axis),
        fmt_gib,
    );
    let mut chart_menus = vec![in_use_chart];

    caption(
        ui,
        pal,
        &i18n::trf(K::CommittedWindow, &[&window_text]),
        &bytes_or_dash(snap.memory.commit_total_bytes),
    );
    let commit = commit_series(win);
    let commit_limit = snap.memory.commit_total_bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    let committed_chart = page_chart(
        ui,
        "memory-committed-chart",
        i18n::tr(K::StatCommitted),
        width,
        120.0,
        &[MultiSeries::with_gaps(
            i18n::tr(K::StatCommitted),
            commit,
            theme::toned(pal, pal.memory_graph, 0.62),
        )],
        commit_limit.max(0.1),
        Some(axis),
        fmt_gib,
    );
    chart_menus.push(committed_chart);

    ui.add_space(10.0);
    memory_composition_bar(ui, pal, &snap.memory);
    ui.add_space(6.0);
    let m = &snap.memory;
    stats_block(
        ui,
        590.0,
        |ui| {
            ui.vertical(|ui| {
                let w = 170.0;
                big_stat(
                    ui,
                    pal,
                    i18n::tr(K::StatInUse),
                    &mem_bytes_or_dash(m.total_bytes > 0, m.used_bytes),
                    w + 20.0,
                );
                if commit_reported(m) {
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatCommitted),
                        &format!(
                            "{}/{}",
                            format::format_bytes_loc(m.commit_used_bytes),
                            format::format_bytes_loc(m.commit_total_bytes)
                        ),
                        w + 60.0,
                    );
                }
                if pools_reported(m) {
                    ui.horizontal_top(|ui| {
                        if cached_reported(m) {
                            med_stat(
                                ui,
                                pal,
                                i18n::tr(K::StatCached),
                                &format::format_bytes_loc(m.cached_bytes),
                                w,
                            );
                        }
                        if paged_pool_reported(m) {
                            med_stat(
                                ui,
                                pal,
                                i18n::tr(K::StatPagedPool),
                                &format::format_bytes_loc(m.paged_pool_bytes),
                                w,
                            );
                        }
                        if non_paged_pool_reported(m) {
                            med_stat(
                                ui,
                                pal,
                                i18n::tr(K::StatNonPagedPool),
                                &format::format_bytes_loc(m.non_paged_pool_bytes),
                                w + 40.0,
                            );
                        }
                    });
                }
            });
        },
        |ui| {
            ui.vertical(|ui| {
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvTotal),
                    &mem_bytes_or_dash(m.total_bytes > 0, m.total_bytes),
                );
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvAvailable),
                    &mem_bytes_or_dash(m.total_bytes > 0, m.available_bytes),
                );
                if commit_reported(m) {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvCommitLimit),
                        &format::format_bytes_loc(m.commit_total_bytes),
                    );
                }
                if m.swap_total_bytes > 0 {
                    kv_row(ui, pal, i18n::tr(swap_label_key()), &swap_usage_text(m));
                }
                // Hardware facts (SMBIOS) — the original Task Manager's
                // Speed / Slots used / Form factor / Hardware reserved rows.
                if m.speed_mts > 0 {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvRamSpeed),
                        &format!("{} MT/s", m.speed_mts),
                    );
                }
                if m.slots_total > 0 {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvSlotsUsed),
                        &format!("{} / {}", m.slots_used, m.slots_total),
                    );
                }
                if !m.form_factor.is_empty() {
                    kv_row(ui, pal, i18n::tr(K::KvFormFactor), &m.form_factor);
                }
                if m.installed_bytes > 0 {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvHwReserved),
                        &format::format_bytes_loc(m.hw_reserved_bytes),
                    );
                }
            });
        },
    );

    // ---- Per-pagefile actual usage (NOT commit charge) ----
    pagefiles_section(ui, pal, m);

    // Attached here, not beside the charts: `window(app)` borrows the app's
    // history for the whole page body.
    for chart in &chart_menus {
        time_window_context_menu(app, chart);
    }
    ui.add_space(16.0);
}

/// Per-pagefile usage rows below the memory stats block.
///
/// Shows each pagefile's path, used/total bytes, percentage, and a thin
/// progress bar. "None" when the query succeeded but no pagefile exists;
/// "—" when the platform could not enumerate them at all.
fn pagefiles_section(ui: &mut egui::Ui, pal: &Palette, m: &tm_core::model::MemoryInfo) {
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(GUTTER);
        ui.label(
            egui::RichText::new(i18n::tr(K::PageFilesHeading))
                .size(13.0)
                .color(pal.text_dim),
        );
    });
    ui.add_space(4.0);

    if !m.page_files_available {
        ui.horizontal(|ui| {
            ui.add_space(GUTTER);
            ui.label(egui::RichText::new("—").size(12.0).color(pal.text_dim));
        });
        return;
    }
    if m.page_files.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(GUTTER);
            ui.label(
                egui::RichText::new(i18n::tr(K::NoPageFiles))
                    .size(12.0)
                    .color(pal.text_dim),
            );
        });
        return;
    }

    for pf in &m.page_files {
        ui.horizontal(|ui| {
            ui.add_space(GUTTER);
            let row_w = content_width(ui);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(row_w, 40.0), egui::Sense::hover());

            // Path line.
            paint_ellipsized(
                ui,
                Pos2::new(rect.left(), rect.top() + 8.0),
                Align2::LEFT_CENTER,
                &pf.path,
                FontId::proportional(12.0),
                pal.text,
                row_w,
            );

            // Usage line: "342 MB / 4.0 GB (8.3%)" + optional peak.
            let usage = match pf.used_pct() {
                Some(pct) => format!(
                    "{} / {} ({:.1}%)",
                    format::format_bytes_loc(pf.used_bytes),
                    format::format_bytes_loc(pf.total_bytes),
                    pct,
                ),
                None => format!(
                    "{} / {}",
                    format::format_bytes_loc(pf.used_bytes),
                    format::format_bytes_loc(pf.total_bytes),
                ),
            };
            let usage_text = match pf.peak_bytes {
                Some(peak) if peak > 0 => format!(
                    "{}    {}",
                    usage,
                    i18n::trf(K::PageFilePeak, &[&format::format_bytes_loc(peak)]),
                ),
                _ => usage,
            };
            paint_ellipsized(
                ui,
                Pos2::new(rect.left(), rect.top() + 24.0),
                Align2::LEFT_CENTER,
                &usage_text,
                FontId::proportional(11.0),
                pal.text_dim,
                row_w,
            );

            // Thin progress bar at the bottom of the row.
            if let Some(pct) = pf.used_pct() {
                let bar_rect = egui::Rect::from_min_size(
                    egui::Pos2::new(rect.left(), rect.bottom() - 4.0),
                    egui::vec2(row_w, 3.0),
                );
                ui.painter().rect_filled(bar_rect, 1.0, pal.card_bg_hover);
                let fill_w = row_w * (pct / 100.0).clamp(0.0, 1.0);
                if fill_w > 0.0 {
                    let fill_rect = egui::Rect::from_min_size(
                        egui::Pos2::new(rect.left(), rect.bottom() - 4.0),
                        egui::vec2(fill_w, 3.0),
                    );
                    ui.painter().rect_filled(fill_rect, 1.0, pal.memory_graph);
                }
            }
        });
        ui.add_space(2.0);
    }
}

// ---------------------------------------------------------------- Disk page

fn disk_page(app: &mut TaskManApp, ui: &mut egui::Ui, pal: &Palette, entry: &ResourceEntry) {
    let Some(snap) = app.latest_snapshot() else {
        return;
    };
    let Some(disk) = snap.disks.iter().find(|d| d.mount == entry.key) else {
        return;
    };
    // Native Task Manager names the drive model at the right of the title.
    let title_detail = if disk.model.is_empty() {
        disk_media_label(disk)
    } else {
        disk.model.clone()
    };
    page_title(ui, pal, &entry.title, &title_detail);
    let window_text = window_label(app.shared.settings.graph_seconds);
    caption(
        ui,
        pal,
        &i18n::trf(K::ActiveTimeWindow, &[&window_text]),
        "100 %",
    );

    let win = window(app);
    let ts = timestamps(win);
    let axis = TimeAxis::new(&ts, app.shared.settings.graph_seconds);
    let width = content_width(ui);
    let active = disk_activity_series(win, &entry.key);
    let disk_active_chart = page_chart(
        ui,
        "disk-active-chart",
        i18n::tr(K::StatActiveTime),
        width,
        160.0,
        &[MultiSeries::with_gaps(
            i18n::tr(K::StatActiveTime),
            active,
            pal.disk_graph,
        )],
        100.0,
        Some(axis),
        fmt_percent,
    );
    let mut chart_menus = vec![disk_active_chart];

    let read = disk_series(win, &entry.key, |d| d.2);
    let write = disk_series(win, &entry.key, |d| d.3);
    // The scale caption used to print a bare "1234": the number was in KB/s
    // but nothing on screen said so. Plot bytes per second and label the peak.
    // A ROUNDED scale, not the raw peak: with the peak as the y max the top
    // label and the whole curve rescale on every tick, which makes two
    // consecutive frames impossible to compare. The peak comes from the
    // MEASURED samples only — a gap is not a reading — and `nice_rate_max`
    // keeps its own floor, so an all-gap window still yields a usable scale.
    let peak = format::nice_rate_max(peak_measured(read.iter().chain(write.iter())));
    caption(
        ui,
        pal,
        &i18n::trf(K::TransferRateWindow, &[&window_text]),
        &format::format_rate(peak),
    );
    let disk_transfer_chart = page_chart(
        ui,
        "disk-transfer-chart",
        i18n::tr(K::StatRead),
        width,
        160.0,
        &[
            MultiSeries::with_gaps(i18n::tr(K::StatRead), read, pal.disk_graph),
            MultiSeries::with_gaps(i18n::tr(K::StatWrite), write, pal.disk_write_graph),
        ],
        peak,
        Some(axis),
        fmt_byte_rate,
    );
    chart_menus.push(disk_transfer_chart);

    ui.add_space(10.0);
    stats_block(
        ui,
        560.0,
        |ui| {
            ui.vertical(|ui| {
                let w = 170.0;
                // The rates' own measurement flag, not the activity percentage
                // (see `disk_series`): macOS has throughput without a busy-time
                // source, and Windows has neither while its PDH group is asleep.
                // Either way the platform's 0.0 placeholder must not print as
                // "0 B/s".
                let counters_measured = disk.rates_measured;
                ui.horizontal_top(|ui| {
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatActiveTime),
                        &disk
                            .active_pct
                            .map_or_else(|| "\u{2014}".into(), format::format_pct_hdr),
                        w,
                    );
                    if let Some(t) = disk.temperature_c {
                        big_stat(
                            ui,
                            pal,
                            i18n::tr(K::StatTemperature),
                            &format!("{t:.0} °C"),
                            w,
                        );
                    }
                });
                ui.horizontal_top(|ui| {
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatRead),
                        &rate_or_dash(counters_measured, disk.read_bps),
                        w,
                    );
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatWrite),
                        &rate_or_dash(counters_measured, disk.write_bps),
                        w,
                    );
                });
            });
        },
        |ui| {
            ui.vertical(|ui| {
                response_time_row(ui, pal, disk.avg_resp_ms);
                if !disk.media.label().is_empty() {
                    kv_row(ui, pal, i18n::tr(K::KvDiskType), disk.media.label());
                }
                if !disk.volumes.is_empty() {
                    kv_row(ui, pal, i18n::tr(K::KvVolumes), &disk.volumes.join(", "));
                }
                // A disk without a mounted volume has no formatted capacity
                // to report; "0 B" would be a fabricated measurement.
                if disk.total_bytes > 0 {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvCapacity),
                        &format::format_bytes_loc(disk.total_bytes),
                    );
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvUsedSpace),
                        &format::format_bytes_loc(disk.total_bytes - disk.free_bytes),
                    );
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvFreeSpace),
                        &format::format_bytes_loc(disk.free_bytes),
                    );
                }
                if let Some(smart) = &disk.smart
                    && (smart.has_health_data()
                        || !smart.serial.is_empty()
                        || !smart.firmware.is_empty()
                        || !smart.interface_name.is_empty()
                        || !smart.standard.is_empty())
                {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(i18n::tr(K::SmartHeading))
                            .size(12.0)
                            .strong()
                            .color(pal.text_dim),
                    );
                    // Keep only essentials visible above the fold.
                    if let Some(health) = smart.health_pct {
                        let warning = smart.critical_warning != 0
                            || health <= 10
                            || smart.media_errors.is_some_and(|e| e > 0)
                            || smart
                                .available_spare_pct
                                .zip(smart.available_spare_threshold_pct)
                                .is_some_and(|(spare, thresh)| spare <= thresh);
                        let status = if warning {
                            i18n::trf(K::SmartHealthWarning, &[&health.to_string()])
                        } else {
                            i18n::trf(K::SmartHealthGood, &[&health.to_string()])
                        };
                        kv_row(ui, pal, i18n::tr(K::KvSmartHealth), &status);
                    }
                    if let Some(hours) = smart.power_on_hours {
                        kv_row(
                            ui,
                            pal,
                            i18n::tr(K::KvPowerOnHours),
                            &format!("{} h", format::format_thousands(hours)),
                        );
                    }
                    if let Some(writes) = smart.total_host_written_bytes {
                        kv_row(
                            ui,
                            pal,
                            i18n::tr(K::KvTotalHostWrites),
                            &format::format_bytes_loc(writes),
                        );
                    }

                    let attrs = smart.nvme_attributes();
                    let has_details = !attrs.is_empty()
                        || !smart.firmware.is_empty()
                        || !smart.serial.is_empty()
                        || !smart.interface_name.is_empty()
                        || !smart.standard.is_empty()
                        || smart.total_host_read_bytes.is_some()
                        || smart.power_cycles.is_some()
                        || smart.available_spare_pct.is_some()
                        || smart.unsafe_shutdowns.is_some()
                        || smart.media_errors.is_some()
                        || smart.error_log_entries.is_some();
                    if has_details {
                        ui.add_space(6.0);
                        let toggle_id = ui.make_persistent_id(("smart-attrs-open", &disk.mount));
                        let mut open = ui
                            .ctx()
                            .data(|d| d.get_temp::<bool>(toggle_id).unwrap_or(false));
                        let btn_label = if open {
                            i18n::tr(K::SmartHideDetails)
                        } else {
                            i18n::tr(K::SmartShowDetails)
                        };
                        let btn_icon = if open {
                            crate::icons::Icon::ChevronDown
                        } else {
                            crate::icons::Icon::ChevronRight
                        };
                        if flat_smart_toggle_button(ui, pal, toggle_id, btn_icon, btn_label) {
                            open = !open;
                            ui.ctx().data_mut(|d| d.insert_temp(toggle_id, open));
                        }
                        if open {
                            ui.add_space(4.0);
                            if !smart.firmware.is_empty() {
                                kv_row(ui, pal, i18n::tr(K::KvFirmware), &smart.firmware);
                            }
                            if !smart.serial.is_empty() {
                                kv_row(ui, pal, i18n::tr(K::KvSerialNumber), &smart.serial);
                            }
                            if !smart.interface_name.is_empty() {
                                kv_row(ui, pal, i18n::tr(K::KvInterface), &smart.interface_name);
                            }
                            if !smart.standard.is_empty() {
                                kv_row(ui, pal, i18n::tr(K::KvStandard), &smart.standard);
                            }
                            if let Some(reads) = smart.total_host_read_bytes {
                                kv_row(
                                    ui,
                                    pal,
                                    i18n::tr(K::KvTotalHostReads),
                                    &format::format_bytes_loc(reads),
                                );
                            }
                            if let Some(cycles) = smart.power_cycles {
                                kv_row(
                                    ui,
                                    pal,
                                    i18n::tr(K::KvPowerCycles),
                                    &format::format_thousands(cycles),
                                );
                            }
                            if let Some(spare) = smart.available_spare_pct {
                                let text = match smart.available_spare_threshold_pct {
                                    Some(thresh) => i18n::trf(
                                        K::SmartSpareThreshold,
                                        &[&spare.to_string(), &thresh.to_string()],
                                    ),
                                    None => format!("{spare} %"),
                                };
                                kv_row(ui, pal, i18n::tr(K::KvAvailableSpare), &text);
                            }
                            if let Some(unsafe_sd) = smart.unsafe_shutdowns {
                                kv_row(
                                    ui,
                                    pal,
                                    i18n::tr(K::KvUnsafeShutdowns),
                                    &format::format_thousands(unsafe_sd),
                                );
                            }
                            if let Some(media_err) = smart.media_errors {
                                kv_row(
                                    ui,
                                    pal,
                                    i18n::tr(K::KvMediaErrors),
                                    &format::format_thousands(media_err),
                                );
                            }
                            if let Some(err_entries) = smart.error_log_entries {
                                kv_row(
                                    ui,
                                    pal,
                                    i18n::tr(K::KvErrorLogEntries),
                                    &format::format_thousands(err_entries),
                                );
                            }
                            if !attrs.is_empty() {
                                ui.add_space(6.0);
                                egui::Grid::new(("smart-attrs-grid", &disk.mount))
                                    .striped(true)
                                    .spacing([14.0, 3.0])
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new(i18n::tr(K::SmartColId))
                                                .strong()
                                                .color(pal.text_dim),
                                        );
                                        ui.label(
                                            egui::RichText::new(i18n::tr(K::SmartColAttribute))
                                                .strong()
                                                .color(pal.text_dim),
                                        );
                                        ui.label(
                                            egui::RichText::new(i18n::tr(K::SmartColRawHex))
                                                .strong()
                                                .color(pal.text_dim),
                                        );
                                        ui.label(
                                            egui::RichText::new(i18n::tr(K::SmartColDecimal))
                                                .strong()
                                                .color(pal.text_dim),
                                        );
                                        ui.end_row();
                                        for attr in &attrs {
                                            ui.label(
                                                egui::RichText::new(format!("{:02X}", attr.id))
                                                    .monospace()
                                                    .color(pal.text_dim),
                                            );
                                            ui.label(attr.name);
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{:016X}",
                                                    attr.raw_value
                                                ))
                                                .monospace(),
                                            );
                                            ui.label(
                                                egui::RichText::new(&attr.decimal).monospace(),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            }
                        }
                    }
                }
            });
        },
    );
    for chart in &chart_menus {
        time_window_context_menu(app, chart);
    }
    ui.add_space(16.0);
}

// ---------------------------------------------------------------- Network page

fn flat_smart_toggle_button(
    ui: &mut egui::Ui,
    pal: &Palette,
    id: egui::Id,
    icon: crate::icons::Icon,
    label: &str,
) -> bool {
    let font = egui::FontId::proportional(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), pal.text);
    let w = 28.0 + galley.size().x + 8.0;
    let h = 28.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    let resp = ui.interact(rect, id, egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(4), pal.card_bg_hover);
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            6.0,
            egui::Stroke::new(1.5, pal.accent),
            egui::StrokeKind::Outside,
        );
    }
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 14.0, rect.center().y),
        egui::vec2(14.0, 14.0),
    );
    crate::icons::draw(ui, icon, icon_rect, pal.text);
    ui.painter().text(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        pal.text,
    );
    resp.clicked()
}

fn network_page(app: &mut TaskManApp, ui: &mut egui::Ui, pal: &Palette, entry: &ResourceEntry) {
    // Proof for the demand model: this is the only surface that shows the
    // Wi-Fi details rows, so painting it is what may unlock the opt-in,
    // location-gated collection (`update_demand` consumes the flag).
    app.mark_perf_net_card_painted();
    let Some(snap) = app.latest_snapshot() else {
        return;
    };
    let Some(net) = snap.networks.iter().find(|n| n.name == entry.key) else {
        return;
    };
    page_title(ui, pal, &entry.title, &net.name);

    let win = window(app);
    let ts = timestamps(win);
    let axis = TimeAxis::new(&ts, app.shared.settings.graph_seconds);
    let width = content_width(ui);

    let recv = net_series(win, &entry.key, 1);
    let sent = net_series(win, &entry.key, 2);
    // Measured samples only, exactly as on the disk transfer chart: an adapter
    // that is not in this tick's snapshot must not set the scale either.
    let peak = format::nice_rate_max(peak_measured(recv.iter().chain(sent.iter())));
    let window_text = window_label(app.shared.settings.graph_seconds);
    caption(
        ui,
        pal,
        &i18n::trf(K::ThroughputWindow, &[&window_text]),
        &format::format_rate(peak),
    );
    let network_chart = page_chart(
        ui,
        "network-throughput-chart",
        i18n::tr(K::StatReceive),
        width,
        230.0,
        &[
            MultiSeries::with_gaps(i18n::tr(K::StatReceive), recv, pal.network_graph),
            MultiSeries::with_gaps(i18n::tr(K::StatSend), sent, pal.network_send_graph),
        ],
        peak,
        Some(axis),
        fmt_byte_rate,
    );
    time_window_context_menu(app, &network_chart);

    ui.add_space(10.0);
    stats_block(
        ui,
        400.0,
        |ui| {
            ui.vertical(|ui| {
                let w = 180.0;
                big_stat(
                    ui,
                    pal,
                    i18n::tr(K::StatReceive),
                    &format::format_rate(net.recv_bps),
                    w,
                );
                big_stat(
                    ui,
                    pal,
                    i18n::tr(K::StatSend),
                    &format::format_rate(net.sent_bps),
                    w,
                );
            });
        },
        |ui| {
            ui.vertical(|ui| {
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvTotalReceived),
                    &format::format_bytes_loc(net.total_recv_bytes),
                );
                kv_row(
                    ui,
                    pal,
                    i18n::tr(K::KvTotalSent),
                    &format::format_bytes_loc(net.total_sent_bytes),
                );
                if !net.desc.is_empty() {
                    kv_row(ui, pal, i18n::tr(K::KvAdapter), &net.desc);
                }
                if net.link_bps > 0 {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvLinkSpeed),
                        &format::format_link_speed(net.link_bps as f64),
                    );
                }
                if let Some(ssid) = &net.ssid {
                    kv_row(ui, pal, i18n::tr(K::KvSsid), ssid);
                }
                if let Some(signal) = net.signal_quality_pct {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvSignal),
                        &format!("{} %", signal.min(100)),
                    );
                }
                if net.wifi_access_denied {
                    // Windows refused the location-gated query — say so
                    // instead of silently dropping the rows, and offer the
                    // one place where that can be changed.
                    ui.label(
                        egui::RichText::new(i18n::tr(K::WifiDeniedHint))
                            .size(11.0)
                            .color(pal.text_dim),
                    );
                    if ui
                        .add(egui::Button::new(i18n::tr(K::OpenLocationSettings)).small())
                        .clicked()
                    {
                        let actions = app.actions.clone();
                        app.run_shell_action(ui.ctx(), move || {
                            actions.open_url("ms-settings:privacy-location")
                        });
                    }
                }
                if let Some(ipv4) = &net.ipv4 {
                    kv_row(ui, pal, i18n::tr(K::KvIpv4), ipv4);
                }
                if let Some(ipv6) = &net.ipv6 {
                    kv_row(ui, pal, i18n::tr(K::KvIpv6), ipv6);
                }
            });
        },
    );
    ui.add_space(16.0);
}

// ---------------------------------------------------------------- GPU page

struct GpuEngineChartSpec {
    resolved_mode: String,
    title: String,
    right_pct: String,
    series: Vec<MultiSeries>,
}

fn gpu_grid_layout(width: f32) -> (usize, f32, f32) {
    const GAP: f32 = 10.0;
    let cols = if width < 420.0 { 1 } else { 2 };
    let cell_w = ((width - GAP * (cols - 1) as f32) / cols as f32).max(120.0);
    let cell_h = if cols == 2 { 106.0 } else { 92.0 };
    (cols, cell_w, cell_h)
}

fn gpu_engine_chart_spec(
    win: &[HistoryPoint],
    gpu: &tm_core::model::GpuInfo,
    key: &str,
    requested: &str,
    engines: &[String],
    pal: &Palette,
) -> GpuEngineChartSpec {
    // An engine this adapter never reported falls back to the overall
    // (busiest-engine) view rather than drawing a flat zero the user cannot
    // tell from an idle engine. The slot then has to SAY it is substituted:
    // every slot silently titled "Utilization" read as four broken graphs,
    // not as one engine the platform cannot measure.
    let own_engine = engines.iter().any(|e| e == requested)
        && (unreported_engine_is_idle() || engine_measured(win, &gpu.engines, key, requested));
    let substituted = !matches!(requested, "overall" | "all") && !own_engine;
    let resolved_mode = if substituted || (requested == "all" && engines.is_empty()) {
        "overall".to_string()
    } else {
        requested.to_string()
    };

    match resolved_mode.as_str() {
        "all" => GpuEngineChartSpec {
            resolved_mode,
            title: i18n::tr(K::GpuAllEngines).to_string(),
            right_pct: gpu_util_text(gpu),
            series: engines
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    MultiSeries::new(
                        engine_label(name),
                        gpu_engine_series(win, key, name),
                        // One hue, stepped in brightness: these are shares of
                        // the same adapter, and a second accent colour on this
                        // page would read as a different resource.
                        theme::toned(pal, pal.gpu_graph, 1.0 - 0.13 * (index.min(5) as f32)),
                    )
                })
                .collect(),
        },
        "overall" => GpuEngineChartSpec {
            resolved_mode,
            title: if substituted {
                i18n::trf(K::GpuEngineNotReported, &[&engine_label(requested)])
            } else {
                i18n::tr(K::StatUtilization).to_string()
            },
            right_pct: gpu_util_text(gpu),
            series: vec![MultiSeries::new(
                i18n::tr(K::StatUtilization),
                gpu_series(win, key, GpuField::Util),
                pal.gpu_graph,
            )],
        },
        engine => {
            // `util_pct_available` describes the adapter's aggregate; a
            // per-engine number exists only where the adapter reported that
            // engine. Reading 0.0 for a missing one stated a measured idle
            // for an engine the platform cannot see at all.
            let pct = gpu
                .engines
                .iter()
                .find(|e| e.name == engine)
                .map(|e| e.util_pct);
            let label = engine_label(engine);
            let series = vec![MultiSeries::new(
                label.clone(),
                gpu_engine_series(win, key, engine),
                pal.gpu_graph,
            )];
            GpuEngineChartSpec {
                resolved_mode,
                title: label,
                right_pct: pct.map_or_else(|| "\u{2014}".to_string(), format::format_pct_hdr),
                series,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn gpu_memory_chart(
    ui: &mut egui::Ui,
    pal: &Palette,
    id: &'static str,
    chart_label: &str,
    window_key: K,
    window_text: &str,
    samples_bytes: Vec<f64>,
    capacity_bytes: u64,
    available: bool,
    width: f32,
    height: f32,
    axis: TimeAxis,
) -> egui::Response {
    let peak = samples_bytes
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value > 0.0)
        .fold(0.0f64, f64::max) as u64;
    let max_bytes = capacity_bytes.max(peak).max(1);
    caption(
        ui,
        pal,
        &i18n::trf(window_key, &[window_text]),
        &if available {
            format::format_bytes_loc(max_bytes)
        } else {
            "\u{2014}".into()
        },
    );
    // Mebibytes, matching `fmt_mib` — avoids mislabelling MiB values as GB.
    let mib: Vec<f64> = samples_bytes
        .into_iter()
        .map(|v| v / 1024.0 / 1024.0)
        .collect();
    page_chart(
        ui,
        id,
        chart_label,
        width,
        height,
        &[MultiSeries::new(
            chart_label,
            mib,
            theme::toned(pal, pal.gpu_graph, 0.62),
        )],
        max_bytes as f64 / 1024.0 / 1024.0,
        Some(axis),
        fmt_mib,
    )
}

fn gpu_mem_ratio_value(used_bytes: u64, total_bytes: u64) -> String {
    if total_bytes > 0 {
        format!(
            "{}/{}",
            format::format_bytes_loc(used_bytes),
            format::format_bytes_loc(total_bytes)
        )
    } else {
        format::format_bytes_loc(used_bytes)
    }
}

fn gpu_total_mem_value(gpu: &tm_core::model::GpuInfo) -> String {
    match (gpu.dedicated_mem_available, gpu.shared_mem_available) {
        (true, true) if gpu.mem_total_bytes > 0 && gpu.shared_total_bytes > 0 => {
            gpu_mem_ratio_value(
                gpu.dedicated_used_bytes
                    .saturating_add(gpu.shared_used_bytes),
                gpu.mem_total_bytes.saturating_add(gpu.shared_total_bytes),
            )
        }
        (true, true) => "\u{2014}".into(),
        (true, false) => gpu_mem_ratio_value(gpu.dedicated_used_bytes, gpu.mem_total_bytes),
        (false, true) => gpu_mem_ratio_value(gpu.shared_used_bytes, gpu.shared_total_bytes),
        (false, false) => "\u{2014}".into(),
    }
}

fn gpu_page(app: &mut TaskManApp, ui: &mut egui::Ui, pal: &Palette, entry: &ResourceEntry) {
    let Some(snap) = app.latest_snapshot() else {
        return;
    };
    let Some(gpu) = snap.gpus.iter().find(|g| g.id.to_string() == entry.key) else {
        return;
    };
    page_title(ui, pal, &entry.title, &gpu.name);

    let win = window(app);
    let ts = timestamps(win);
    let axis = TimeAxis::new(&ts, app.shared.settings.graph_seconds);
    let width = content_width(ui);
    let window_text = window_label(app.shared.settings.graph_seconds);
    let engines = gpu_engine_names(win, &gpu.engines, &entry.key);
    let multi_engine = app.shared.settings.gpu_multi_engine && !engines.is_empty();

    let mut engine_menus: Vec<(Option<usize>, egui::Response, egui::Response)> = Vec::new();
    let mut visible_engines: Vec<String> = Vec::new();

    if multi_engine {
        let (cols, cell_w, cell_h) = gpu_grid_layout(width);
        let slot_modes = app.shared.settings.gpu_graph_engines.clone();
        ui.horizontal(|ui| {
            ui.add_space(GUTTER);
            egui::Grid::new("gpu-engine-grid")
                .spacing([10.0, 8.0])
                .show(ui, |ui| {
                    for (slot, requested) in slot_modes.iter().enumerate() {
                        let spec =
                            gpu_engine_chart_spec(win, gpu, &entry.key, requested, &engines, pal);
                        visible_engines.push(spec.resolved_mode);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            let cap_resp = caption_dropdown_cell(
                                ui,
                                pal,
                                slot,
                                cell_w,
                                &spec.title,
                                &spec.right_pct,
                            );
                            let chart = ui
                                .push_id(("gpu-engine-chart", slot), |ui| {
                                    chart_multi(
                                        ui,
                                        egui::vec2(cell_w, cell_h),
                                        &spec.series,
                                        100.0,
                                        Some(axis),
                                        fmt_percent,
                                    )
                                })
                                .inner;
                            chart.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Unknown, true, &spec.title)
                            });
                            ui.ctx().accesskit_node_builder(chart.id, |node| {
                                node.set_label(spec.title.as_str());
                            });
                            engine_menus.push((Some(slot), cap_resp, chart));
                        });
                        if (slot + 1) % cols == 0 {
                            ui.end_row();
                        }
                    }
                });
        });
        ui.add_space(6.0);
    } else {
        let requested = app.shared.settings.gpu_graph_mode.clone();
        let spec = gpu_engine_chart_spec(win, gpu, &entry.key, &requested, &engines, pal);
        visible_engines.push(spec.resolved_mode);
        let cap_resp = caption_dropdown(ui, pal, &spec.title, &window_text);
        let chart = page_chart(
            ui,
            "gpu-utilization-chart",
            i18n::tr(K::GpuTitle),
            width,
            150.0,
            &spec.series,
            100.0,
            Some(axis),
            fmt_percent,
        );
        engine_menus.push((None, cap_resp, chart));
    }

    let mem_chart_h = if multi_engine { 92.0 } else { 130.0 };
    let dedicated_chart = gpu_memory_chart(
        ui,
        pal,
        "gpu-dedicated-chart",
        i18n::tr(K::GpuDedicatedStat),
        K::GpuDedicatedWindow,
        &window_text,
        gpu_series(win, &entry.key, GpuField::Dedicated),
        gpu.mem_total_bytes,
        gpu.dedicated_mem_available,
        width,
        mem_chart_h,
        axis,
    );
    // Windows always has a shared pool (its counters may only be asleep). A
    // Linux driver either publishes one (amdgpu/i915 GTT) or has no such
    // concept exposed at all (the proprietary NVIDIA driver): an always-empty
    // chart and a permanent "—" there would only read as a broken reading.
    let shows_shared = cfg!(target_os = "windows") || gpu.shared_mem_available;
    let shared_chart = shows_shared.then(|| {
        gpu_memory_chart(
            ui,
            pal,
            "gpu-shared-chart",
            i18n::tr(K::GpuSharedStat),
            K::GpuSharedWindow,
            &window_text,
            gpu_series(win, &entry.key, GpuField::Shared),
            gpu.shared_total_bytes,
            gpu.shared_mem_available,
            width,
            mem_chart_h,
            axis,
        )
    });

    ui.add_space(10.0);
    stats_block(
        ui,
        436.0,
        |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    let w = 195.0;
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::StatUtilization),
                        &gpu_util_text(gpu),
                        w,
                    );
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::GpuMemStat),
                        &gpu_total_mem_value(gpu),
                        w,
                    );
                });
                ui.add_space(16.0);
                ui.vertical(|ui| {
                    let w = 225.0;
                    big_stat(
                        ui,
                        pal,
                        i18n::tr(K::PropGpuDedicated),
                        &if gpu.dedicated_mem_available {
                            gpu_mem_ratio_value(gpu.dedicated_used_bytes, gpu.mem_total_bytes)
                        } else {
                            "\u{2014}".into()
                        },
                        w,
                    );
                    if shows_shared {
                        big_stat(
                            ui,
                            pal,
                            i18n::tr(K::PropGpuShared),
                            &if gpu.shared_mem_available {
                                gpu_mem_ratio_value(gpu.shared_used_bytes, gpu.shared_total_bytes)
                            } else {
                                "\u{2014}".into()
                            },
                            w,
                        );
                    }
                    if let Some(t) = gpu.temperature_c {
                        big_stat(
                            ui,
                            pal,
                            i18n::tr(K::StatTemperature),
                            &format!("{t:.0} °C"),
                            w,
                        );
                    }
                });
            });
        },
        |ui| {
            ui.vertical(|ui| {
                if !gpu.driver_version.is_empty() {
                    kv_row(ui, pal, i18n::tr(K::KvDriverVersion), &gpu.driver_version);
                }
                if let Some(date_s) = gpu.driver_date_epoch_s {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvDriverDate),
                        &format::format_date(date_s),
                    );
                }
                if !gpu.directx_version.is_empty() {
                    kv_row(ui, pal, i18n::tr(K::KvDirectXVersion), &gpu.directx_version);
                }
                if let Some((bus, dev, func)) = gpu.pci_location {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvPhysicalLocation),
                        &i18n::trf(
                            K::PciLocationFmt,
                            &[&bus.to_string(), &dev.to_string(), &func.to_string()],
                        ),
                    );
                }
                if gpu.hardware_reserved_bytes > 0 {
                    kv_row(
                        ui,
                        pal,
                        i18n::tr(K::KvHwReserved),
                        &format::format_bytes_loc(gpu.hardware_reserved_bytes),
                    );
                }
                // Surface any active engine that is not already plotted in the
                // visible graph slot(s) so background work on vendor engines
                // (e.g. JPEG/OFA) remains noticeable without repeating idle rows.
                for e in gpu
                    .engines
                    .iter()
                    .filter(|e| e.util_pct > 0.0 && !visible_engines.contains(&e.name))
                    .take(4)
                {
                    kv_row(
                        ui,
                        pal,
                        &format!("{} {}:", i18n::tr(K::KvEnginePrefix), engine_label(&e.name)),
                        &format::format_pct_hdr(e.util_pct),
                    );
                }
            });
        },
    );

    // Menus mutate settings, so they run once the history borrow has ended.
    for (slot, cap_resp, chart) in &engine_menus {
        gpu_graph_dropdown_menu(app, cap_resp, *slot, &engines);
        gpu_graph_context_menu(app, chart, *slot, &engines);
    }
    time_window_context_menu(app, &dedicated_chart);
    if let Some(shared_chart) = &shared_chart {
        time_window_context_menu(app, shared_chart);
    }
    ui.add_space(16.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(t_ms: u64) -> HistoryPoint {
        HistoryPoint {
            t_ms,
            ..Default::default()
        }
    }

    #[test]
    fn graph_window_is_time_based_at_high_normal_low_intervals() {
        // 500 ms sampling, 60 s window.
        let fast: Vec<HistoryPoint> = (0..=120).map(|i| pt(i * 500)).collect();
        assert_eq!(visible_slice(&fast, 60).len(), 121);

        // 1 s sampling.
        let normal: Vec<HistoryPoint> = (0..=60).map(|i| pt(i * 1000)).collect();
        assert_eq!(visible_slice(&normal, 60).len(), 61);

        // 4 s sampling: only points within the last 60 s survive even though
        // the buffer holds far fewer samples than a count-based window would.
        let slow: Vec<HistoryPoint> = (0..=15).map(|i| pt(i * 4000)).collect();
        let slice = visible_slice(&slow, 60);
        let span_ms = slice.last().unwrap().t_ms - slice.first().unwrap().t_ms;
        assert!((56_000..=60_000).contains(&span_ms), "span {span_ms}");
    }

    #[test]
    fn graph_window_handles_irregular_timestamps() {
        // A delayed sample must plot by its true time, not shift everything:
        // points at 0s, 2s, 40s(delay), 41s → 60 s window keeps all four.
        let irr: Vec<HistoryPoint> = [0u64, 2000, 40_000, 41_000]
            .iter()
            .map(|t| pt(*t))
            .collect();
        assert_eq!(visible_slice(&irr, 60).len(), 4);
        // Window of 10 s keeps the last two plus the straddling sample the
        // charts need to paint their left edge.
        assert_eq!(visible_slice(&irr, 10).len(), 3);
    }

    /// Regression: the graphs left an unpainted wedge at their left edge.
    ///
    /// The axis opens at `newest - window`, but samples land where the
    /// sampler ticked; whenever the spacing does not divide the window the
    /// oldest sample INSIDE it is short of that edge, and with nothing older
    /// to draw from the series simply started late. The wedge is a fraction
    /// of the axis, so it is invisible on a card sparkline and several pixels
    /// wide on a maximized Performance page.
    #[test]
    fn the_window_carries_the_sample_before_the_left_edge() {
        // 1.3 s spacing against a 10 s window: newest at 10 400 ms, so the
        // axis opens at 400 ms and the oldest in-window sample is at 1 300.
        let hist: Vec<HistoryPoint> = (0..=8).map(|i| pt(i * 1300)).collect();
        let axis_start = hist.last().unwrap().t_ms - 10_000;
        let win = visible_slice(&hist, 10);
        assert!(
            win.first().is_some_and(|p| p.t_ms < axis_start),
            "nothing to paint the edge with: window starts at {:?}, axis at {axis_start}",
            win.first().map(|p| p.t_ms)
        );
        // Exactly one: further points would only add clipped-away geometry.
        assert_eq!(win.iter().filter(|p| p.t_ms < axis_start).count(), 1);
    }

    /// Regression: a wall-clock step BACKWARD (e.g. NTP correction after
    /// resume) leaves older points with larger timestamps than the newest
    /// ones. The slice must still keep the newest samples in view — a
    /// binary search over the temporarily-unsorted buffer could not
    /// guarantee that, and the charts degraded with it.
    #[test]
    fn visible_slice_keeps_newest_point_after_backward_clock_step() {
        let mut hist: Vec<HistoryPoint> = (0..120u64).map(|i| pt(i * 1000)).collect();
        // Clock jumps back 30 s; new samples append with smaller timestamps.
        hist.push(pt(90_000));
        hist.push(pt(91_000));
        let win = visible_slice(&hist, 60);
        assert_eq!(
            win.last().unwrap().t_ms,
            91_000,
            "newest point must stay in view"
        );
        assert_eq!(
            win.first().unwrap().t_ms,
            90_000,
            "pre-jump points must not mix into the post-jump window"
        );
        assert!(win.len() >= 2, "window must still hold plottable data");
    }

    #[test]
    fn window_label_formats_seconds_and_minutes() {
        assert!(window_label(30).contains('3'));
        assert!(window_label(60).contains('1'));
        assert!(window_label(120).contains('2'));
    }

    #[test]
    fn logical_grid_adapts_to_core_count_and_width() {
        let (cols_16, width_16, height_16) = logical_grid_layout(800.0, 16);
        assert_eq!(cols_16, 4);
        assert!(width_16 > height_16);

        let (cols_64, _, _) = logical_grid_layout(800.0, 64);
        assert!(cols_64 >= 8, "64 threads should not become a 16-row strip");

        let (narrow, _, _) = logical_grid_layout(360.0, 16);
        assert!(narrow < cols_16);
    }

    /// Regression: the memory header read "13.6 GB/0 B (0.0 %)" when the
    /// platform reported no total — a byte pair and a share it never
    /// measured. Unreported is the whole line "\u{2014}"; a measured machine
    /// still states its used/total and share, zero included.
    #[test]
    fn the_memory_header_states_unavailable_until_a_total_is_reported() {
        assert_eq!(
            memory_usage_text(&tm_core::model::MemoryInfo::default()),
            "\u{2014}"
        );

        let measured = tm_core::model::MemoryInfo {
            total_bytes: 16 * 1024 * 1024 * 1024,
            used_bytes: 4 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        assert_eq!(
            memory_usage_text(&measured),
            format!(
                "{}/{} ({})",
                format::format_bytes_loc(measured.used_bytes),
                format::format_bytes_loc(measured.total_bytes),
                format::format_pct_hdr(25.0)
            )
        );

        let idle = tm_core::model::MemoryInfo {
            total_bytes: 16 * 1024 * 1024 * 1024,
            used_bytes: 0,
            ..Default::default()
        };
        assert_eq!(
            memory_usage_text(&idle),
            format!(
                "{}/{} ({})",
                format::format_bytes_loc(0),
                format::format_bytes_loc(idle.total_bytes),
                format::format_pct_hdr(0.0)
            ),
            "a measured zero is a number, not a missing reading"
        );
    }

    /// Regression: the caption under the memory title printed a byte total
    /// under a title that had already given up. "0 B" underneath "Memory
    /// \u{2014}" states a total nobody measured; a caption without one reads
    /// the same dash the header does.
    #[test]
    fn an_unreported_total_reads_as_unavailable_in_the_caption() {
        assert_eq!(bytes_or_dash(0), "\u{2014}");
        assert_eq!(
            bytes_or_dash(16 * 1024 * 1024 * 1024),
            format::format_bytes_loc(16 * 1024 * 1024 * 1024)
        );
    }

    /// Regression: the Committed / Commit limit / Cached / Paged / Non-paged
    /// rows used to be built from figures only Windows reports. On a macOS
    /// machine every one of those fields is 0, so the page stated five
    /// measurements nobody took. Each row is gated on the predicate that
    /// answers "did the platform report this at all"; without the seam no test
    /// could see the decision, which is why the rows are pinned here.
    #[test]
    fn the_memory_page_drops_unreported_commit_and_pool_rows() {
        let gib = 1024 * 1024 * 1024;
        // macOS shape: real total/used/available, nothing for the Windows set.
        let darwin = tm_core::model::MemoryInfo {
            total_bytes: 16 * gib,
            used_bytes: 4 * gib,
            available_bytes: 12 * gib,
            ..Default::default()
        };
        assert!(!commit_reported(&darwin), "Committed and Commit limit");
        assert!(
            !pools_reported(&darwin),
            "the Cached / Paged / Non-paged group"
        );
        assert!(!cached_reported(&darwin), "Cached");
        assert!(!paged_pool_reported(&darwin), "Paged pool");
        assert!(!non_paged_pool_reported(&darwin), "Non-paged pool");

        // Windows: the same rows carry readings and are shown again.
        let windows = tm_core::model::MemoryInfo {
            commit_total_bytes: 20 * gib,
            commit_used_bytes: 5 * gib,
            cached_bytes: 2 * gib,
            paged_pool_bytes: 300 * 1024 * 1024,
            non_paged_pool_bytes: 100 * 1024 * 1024,
            ..darwin.clone()
        };
        assert!(commit_reported(&windows), "Committed and Commit limit");
        assert!(pools_reported(&windows));
        assert!(cached_reported(&windows), "Cached");
        assert!(paged_pool_reported(&windows), "Paged pool");
        assert!(non_paged_pool_reported(&windows), "Non-paged pool");

        // The gating is "0 = unreported" for exactly those five rows, not a
        // rule that hides every zero: In use keeps stating a measured 0 B
        // underneath a real total, and Total/Available have no gate at all.
        let idle = tm_core::model::MemoryInfo {
            used_bytes: 0,
            ..darwin.clone()
        };
        assert!(!commit_reported(&idle));
        assert!(!pools_reported(&idle));
        assert_eq!(
            memory_usage_text(&idle),
            format!(
                "{}/{} ({})",
                format::format_bytes_loc(0),
                format::format_bytes_loc(idle.total_bytes),
                format::format_pct_hdr(0.0)
            ),
            "a zero on an ungated row is a number, not a missing reading"
        );
    }

    /// Regression: the memory card's sparkline plotted a measured-looking 0 %
    /// on a tick that reported no total — the card's text line had already
    /// given up and read "\u{2014}", so the graph below it contradicted it.
    /// A share is derived from a total; without one there is no sample.
    #[test]
    fn the_memory_card_sparkline_gaps_an_unreported_total() {
        let gib = 1024 * 1024 * 1024;
        let mut measured = pt(1_000);
        measured.mem_total_bytes = 16 * gib;
        measured.mem_used_bytes = 4 * gib;
        let mut unmeasured = pt(2_000);
        unmeasured.mem_total_bytes = 0;
        unmeasured.mem_used_bytes = 0;

        assert_eq!(
            memory_share_series(&[measured.clone(), unmeasured, measured.clone()]),
            vec![Some(25.0), None, Some(25.0)],
            "an unreported total is a gap, not an idle 0 %"
        );

        // A measured total with nothing used stays a real 0 % reading.
        let mut idle = pt(3_000);
        idle.mem_total_bytes = 16 * gib;
        assert_eq!(pct_of(0, 16 * gib), Some(0.0));
        assert_eq!(memory_share_series(&[idle]), vec![Some(0.0)]);
    }

    /// Regression: with `total_bytes == 0` — the model's "nothing reported"
    /// signal — the title already read "\u{2014}" while the stats block stated
    /// "In use 0 B"/"Total 0 B" and the read/write cards stated "0 MB/s" for a
    /// disk whose counter source was asleep. A measured zero must still be a
    /// number in both cases, so the predicates take the answer, not the value.
    #[test]
    fn unreported_figures_read_unavailable_but_a_measured_zero_does_not() {
        assert_eq!(mem_bytes_or_dash(false, 0), "\u{2014}");
        assert_eq!(mem_bytes_or_dash(false, 8 * 1024 * 1024), "\u{2014}");
        assert_eq!(mem_bytes_or_dash(true, 0), format::format_bytes_loc(0));
        assert_eq!(rate_or_dash(false, 0.0), "\u{2014}");
        assert_eq!(rate_or_dash(true, 0.0), format::format_rate_mb(0.0));
    }

    /// Regression: the row was only drawn for a response time above zero, so
    /// every row below it moved up whenever the disk went idle.
    #[test]
    fn an_idle_disk_keeps_its_response_time_row() {
        assert_eq!(response_time_or_dash(0.0), "\u{2014}");
        assert_eq!(response_time_or_dash(1.25), format!("{:.1} ms", 1.25));

        let row_height = |avg_resp_ms: f32| {
            let mut height = 0.0;
            let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
                let top = ui.cursor().top();
                response_time_row(ui, &crate::theme::DARK, avg_resp_ms);
                height = ui.cursor().top() - top;
            });
            output.textures_delta.clear();
            height
        };
        assert!(row_height(0.0) > 0.0, "an idle disk still has the row");
        assert_eq!(row_height(0.0), row_height(1.25));
    }

    /// Regression: the Committed chart built its series with `series(..)` and
    /// `MultiSeries::new`, so a platform that reports no commit charge plotted
    /// a measured-looking flat 0 GiB line with a "0 B" hover readout — under a
    /// caption that reads "\u{2014}" for the same missing measurement. An
    /// unreported limit is a gap; a reported one still plots its reading.
    #[test]
    fn the_committed_chart_gaps_an_unreported_commit_limit() {
        let gib = 1024 * 1024 * 1024;
        let mut measured = pt(1_000);
        measured.commit_limit_bytes = 20 * gib;
        measured.commit_used_bytes = 5 * gib;
        let mut unmeasured = pt(2_000);
        unmeasured.commit_limit_bytes = 0;
        unmeasured.commit_used_bytes = 0;

        assert_eq!(
            commit_series(&[measured.clone(), unmeasured, measured.clone()]),
            vec![Some(5.0), None, Some(5.0)],
            "an unreported commit limit is a gap, not an idle 0 GiB charge"
        );

        // A reported limit with nothing committed stays a real 0 GiB sample.
        let mut idle = pt(3_000);
        idle.commit_limit_bytes = 20 * gib;
        assert_eq!(commit_series(&[idle]), vec![Some(0.0)]);
    }

    /// The card series answers `Option` for every resource, so a tick without
    /// a GPU measurement is a gap here too — not `Some(NaN)` that each painter
    /// has to remember to filter.
    #[test]
    fn the_gpu_card_sparkline_states_a_missing_sample_as_a_gap() {
        let mut blind = pt(1_000);
        blind.gpus = vec![crate::app::GpuHistoryPoint {
            id: 0,
            util_pct_available: false,
            ..Default::default()
        }];
        let mut measured = pt(2_000);
        measured.gpus = vec![crate::app::GpuHistoryPoint {
            id: 0,
            util_pct_available: true,
            util_pct: 42.0,
            ..Default::default()
        }];

        assert_eq!(
            gpu_util_series(&[blind, measured, pt(3_000)], "0"),
            vec![None, Some(42.0), None]
        );
    }

    /// Regression: the series extractors used to SKIP window points without
    /// the requested device (and net_series even dropped zero-traffic
    /// samples). The shortened series then desynchronized from the shared
    /// timestamp vector, plotting samples at wrong x positions.
    ///
    /// A point without the device is still one sample — a GAP — so the length
    /// contract survives the gap-aware series.
    #[test]
    fn series_extractors_stay_aligned_with_window() {
        let mut hit = pt(500);
        hit.nets = vec![("eth".into(), 10.0, 20.0)];
        hit.disks = vec![("C:".into(), Some(50.0), 1.0, 2.0, true)];
        let win = vec![pt(0), hit, pt(1000)];

        let net = net_series(&win, "eth", 1);
        assert_eq!(
            net,
            vec![None, Some(10.0), None],
            "len must equal window len"
        );
        let sent = net_series(&win, "eth", 2);
        assert_eq!(sent, vec![None, Some(20.0), None]);
        let disk = disk_activity_series(&win, "C:");
        assert_eq!(disk, vec![None, Some(50.0), None]);
        let read = disk_series(&win, "C:", |d| d.2);
        assert_eq!(read, vec![None, Some(1.0), None]);
        let gpu = gpu_series(&win, "0", GpuField::Util);
        assert!(gpu.iter().all(|value| value.is_nan()));
    }

    #[test]
    fn disk_activity_history_distinguishes_missing_from_measured_idle() {
        let mut missing = pt(1_000);
        missing.disks = vec![("C:".into(), None, 0.0, 0.0, false)];
        let mut idle = pt(2_000);
        idle.disks = vec![("C:".into(), Some(0.0), 0.0, 0.0, true)];
        assert_eq!(
            disk_activity_series(&[pt(0), missing.clone(), idle.clone()], "C:"),
            vec![None, None, Some(0.0)]
        );
        // The transfer series gaps where the tick says its rates are
        // placeholders (`rates_measured: false` — no counter source on Windows,
        // no interval yet on Linux), so a `Some(0.0)` here would print "0 B/s"
        // for a drive nobody measured. A measured idle stays a real zero.
        assert_eq!(
            disk_series(&[pt(0), missing, idle], "C:", |d| d.2),
            vec![None, None, Some(0.0)]
        );
        assert_eq!(
            disk_series(&[pt(0), pt(1_000)], "C:", |d| d.2),
            vec![None, None]
        );
        assert_eq!(
            disk_activity_series(&[pt(0), pt(1_000)], "C:"),
            vec![None, None]
        );
    }

    /// A measured rate does not need a busy-time percentage.
    ///
    /// Regression: the transfer series gapped on `active_pct.is_none()`, and
    /// macOS leaves that at `None` for its whole life (it reports
    /// `IOBlockStorageDriver` bytes and has no per-disk busy-time source), so
    /// real throughput was hidden behind a permanent gap and two "—" cards —
    /// the mirror image of the fabricated zero the gap was added to remove.
    #[test]
    fn a_measured_rate_charts_without_an_activity_percentage() {
        let mut macos = pt(1_000);
        macos.disks = vec![("disk1s1".into(), None, 2_048.0, 1_024.0, true)];
        let mut windows_waiting = pt(2_000);
        windows_waiting.disks = vec![("C:".into(), None, 0.0, 0.0, false)];

        assert_eq!(
            disk_activity_series(&[macos.clone(), windows_waiting.clone()], "disk1s1"),
            vec![None, None],
            "no busy-time source is still no percentage"
        );
        assert_eq!(
            disk_series(&[macos.clone()], "disk1s1", |d| d.2),
            vec![Some(2_048.0)],
            "measured bytes must chart without an activity percentage"
        );
        assert_eq!(
            disk_series(&[macos], "disk1s1", |d| d.3),
            vec![Some(1_024.0)]
        );
        assert_eq!(
            disk_series(&[windows_waiting], "C:", |d| d.2),
            vec![None],
            "a placeholder rate is a gap, not 0 B/s"
        );
    }

    /// Regression: a tick without per-core data flipped the whole CPU page to
    /// the aggregate chart.
    ///
    /// Both platform backends can publish a CPU snapshot whose per-core vector
    /// is empty (Windows when its two-sample load delta is missing, Linux when
    /// `/proc/stat` could not be read). Sizing the grid from
    /// `snap.cpu.per_core_pct.len()` made that tick report zero cores, so the
    /// logical-processor tiles vanished and came back one tick later. The count
    /// is a property of the machine: it now comes from the newest per-core
    /// MEASUREMENT, and the tick that has none is unavailable in every tile.
    #[test]
    fn the_logical_grid_keeps_its_tiles_while_per_core_data_is_unavailable() {
        let mut measured = pt(1_000);
        measured.per_core = vec![10.0, 20.0, 30.0, 40.0];
        measured.per_core_kernel = vec![1.0, 2.0, 3.0, 4.0];
        let blind_tick = pt(2_000);
        let win = [measured, blind_tick];

        // The snapshot behind `blind_tick` carries no per-core data at all.
        let cores = grid_core_count(&win, 0);
        assert_eq!(cores, 4, "the grid must keep the 4 tiles it measured");

        let hist = per_core_series(&win, cores, |point| Some(point.per_core.as_slice()));
        assert_eq!(hist.len(), cores, "one series per tile");
        assert_eq!(hist[0], vec![Some(10.0), None]);
        assert_eq!(hist[3], vec![Some(40.0), None]);
        assert!(
            hist.iter().all(|tile| tile[1].is_none()),
            "the blind tick is unavailable in every tile, never 0 %"
        );

        // The painter's convention is NaN for exactly those samples.
        let tile = tile_samples(&hist[1]);
        assert_eq!(tile[0], 20.0);
        assert!(tile[1].is_nan(), "a gap must reach the tile as NaN");

        // Nothing measured anywhere yet: the snapshot's own count is the only
        // thing left to go on.
        assert_eq!(grid_core_count(&[pt(0)], 16), 16);
        assert_eq!(grid_core_count(&[], 0), 0);
    }

    /// A topology change (a VM grows or shrinks its vCPU count, a core is
    /// offlined) makes the older per-core vectors describe a DIFFERENT grid:
    /// they are gaps, not a value for whatever core happens to sit at that
    /// index. The newest measurement decides how many tiles there are.
    #[test]
    fn a_topology_change_gaps_the_tiles_instead_of_mapping_cores_by_index() {
        let mut eight = pt(1_000);
        eight.per_core = vec![5.0; 8];
        eight.per_core_kernel = vec![0.5; 8];
        let mut sixteen = pt(2_000);
        sixteen.per_core = vec![7.0; 16];
        sixteen.per_core_kernel = vec![0.7; 16];
        let win = [eight.clone(), sixteen.clone()];

        let cores = grid_core_count(&win, 0);
        assert_eq!(cores, 16, "the newest measurement owns the topology");
        let hist = per_core_series(&win, cores, |point| Some(point.per_core.as_slice()));
        assert_eq!(hist.len(), 16);
        assert!(
            hist.iter().all(|tile| tile[0].is_none()),
            "an 8-core tick says nothing about a 16-tile grid"
        );
        assert!(hist.iter().all(|tile| tile[1] == Some(7.0)));

        // Shrinking back is the same rule in the other direction: the 16-core
        // tick is not squeezed into 8 tiles by index.
        let mut back = pt(3_000);
        back.per_core = vec![3.0; 8];
        let win = [eight, sixteen, back];
        let cores = grid_core_count(&win, 0);
        assert_eq!(cores, 8);
        let hist = per_core_series(&win, cores, |point| Some(point.per_core.as_slice()));
        assert!(hist.iter().all(|tile| tile[1].is_none()));
        assert!(hist.iter().all(|tile| tile[2] == Some(3.0)));
    }

    /// A mount or adapter that is MISSING at that instant is a gap; a drive
    /// that is present and idle is a measured 0.
    ///
    /// `disk_series`/`net_series` used `map_or(0.0, ..)`, so an unmounted
    /// volume or an adapter that had dropped out of the snapshot charted as
    /// real 0 B/s readings — a fabricated value, and a hard vertical jump
    /// next to the ticks that DID measure.
    #[test]
    fn an_absent_disk_or_adapter_is_a_gap_while_a_measured_idle_one_is_zero() {
        let mut absent = pt(1_000);
        absent.disks = vec![("D:".into(), None, 0.0, 0.0, false)];
        absent.nets = vec![("wlan".into(), 0.0, 0.0)];
        let mut idle = pt(2_000);
        idle.disks = vec![("C:".into(), Some(0.0), 0.0, 0.0, true)];
        idle.nets = vec![("eth".into(), 0.0, 0.0)];
        let win = vec![pt(0), idle.clone(), absent, pt(3_000)];

        assert_eq!(
            disk_series(&win, "C:", |d| d.2),
            vec![None, Some(0.0), None, None],
            "len must equal window len"
        );
        assert_eq!(
            disk_series(&win, "C:", |d| d.3),
            vec![None, Some(0.0), None, None]
        );
        assert_eq!(
            net_series(&win, "eth", 1),
            vec![None, Some(0.0), None, None],
            "an absent adapter is not 0 B/s"
        );
        assert_eq!(
            net_series(&win, "eth", 2),
            vec![None, Some(0.0), None, None]
        );
        // The device that IS in the snapshot keeps reporting its own value.
        assert_eq!(
            net_series(&win, "wlan", 1),
            vec![None, None, Some(0.0), None]
        );

        // Real traffic passes through unchanged on both direction slots.
        let mut busy = pt(4_000);
        busy.disks = vec![("C:".into(), Some(50.0), 1_000.0, 500.0, true)];
        busy.nets = vec![("eth".into(), 2_000.0, 300.0)];
        let win = vec![idle, busy];
        assert_eq!(
            disk_series(&win, "C:", |d| d.2),
            vec![Some(0.0), Some(1_000.0)]
        );
        assert_eq!(
            disk_series(&win, "C:", |d| d.3),
            vec![Some(0.0), Some(500.0)]
        );
        assert_eq!(net_series(&win, "eth", 1), vec![Some(0.0), Some(2_000.0)]);
        assert_eq!(net_series(&win, "eth", 2), vec![Some(0.0), Some(300.0)]);

        // The chart scale ignores gaps instead of counting them as zero.
        let peaks: [Option<f64>; 4] = [Some(4.0), None, Some(9.0), None];
        assert_eq!(peak_measured(peaks.iter()), 9.0);
        let all_gaps: [Option<f64>; 2] = [None, None];
        assert_eq!(peak_measured(all_gaps.iter()), 0.0);
    }

    /// The aggregate kernel band and the per-core kernel tiles must agree on
    /// WHICH ticks have a kernel sample.
    ///
    /// A truncated or stale `per_core_kernel` (a backend that dropped a core
    /// between the two vectors) cannot be vouched for: charting `cpu_kernel`
    /// beside it, or tile `i` of a shorter vector, paints a band that describes
    /// a core set the values do not come from.
    #[test]
    fn the_kernel_band_is_only_charted_where_it_matches_the_per_core_values() {
        let mut matched = pt(1_000);
        matched.cpu_available = true;
        matched.cpu_kernel = 12.0;
        matched.per_core = vec![10.0, 20.0, 30.0, 40.0];
        matched.per_core_kernel = vec![1.0, 2.0, 3.0, 4.0];
        let mut truncated = pt(2_000);
        truncated.cpu_available = true;
        truncated.cpu_kernel = 9.0;
        truncated.per_core = vec![10.0, 20.0, 30.0, 40.0];
        truncated.per_core_kernel = vec![1.0, 2.0];
        let mut no_window = pt(3_000);
        no_window.cpu_kernel = 5.0;
        no_window.per_core = vec![10.0, 20.0, 30.0, 40.0];
        no_window.per_core_kernel = vec![1.0, 2.0, 3.0, 4.0];
        let win = [matched, truncated, no_window];

        assert_eq!(
            cpu_kernel_series(&win),
            vec![Some(12.0), None, None],
            "no CPU window, or a kernel vector that does not describe the cores"
        );
        let cores = grid_core_count(&win, 0);
        assert_eq!(cores, 4);
        let kern = per_core_series(&win, cores, |point| {
            if kernel_sample_usable(point) {
                Some(point.per_core_kernel.as_slice())
            } else {
                None
            }
        });
        // Same ticks, tile by tile: 1 and 2 are gaps in every tile, so no tile
        // charts a kernel band the aggregate band would not. Tile `i` carries
        // its OWN core's kernel share (the vectors are zipped in order, not
        // broadcast), so the first tick is 1, 2, 3, 4.
        assert_eq!(
            kern.iter().map(|tile| tile[0]).collect::<Vec<_>>(),
            vec![Some(1.0), Some(2.0), Some(3.0), Some(4.0)]
        );
        assert!(
            kern.iter()
                .all(|tile| tile[1].is_none() && tile[2].is_none()),
            "an unusable kernel vector must not be charted per core either"
        );
    }

    /// The adapter's own utilization is the BUSIEST engine, so charting one
    /// specific engine has to read the per-engine samples — otherwise "Video
    /// Encode" would silently plot the 3D load.
    #[test]
    fn a_gpu_engine_series_follows_that_engine_only() {
        let mut busy = pt(500);
        busy.gpus = vec![
            crate::app::GpuHistoryPoint {
                id: 0,
                util_pct_available: true,
                util_pct: 90.0,
                ..Default::default()
            },
            crate::app::GpuHistoryPoint {
                id: 1,
                util_pct_available: true,
                util_pct: 5.0,
                ..Default::default()
            },
        ];
        busy.gpu_engines = vec![
            (0, "3D".into(), 90.0),
            (0, "VideoEncode".into(), 12.0),
            (1, "3D".into(), 5.0),
        ];
        let win = vec![pt(0), busy.clone(), pt(1000)];

        let video = gpu_engine_series(&win, "0", "VideoEncode");
        assert!(video[0].is_nan());
        assert_eq!(video[1], 12.0);
        assert!(video[2].is_nan());
        let three_d = gpu_engine_series(&win, "0", "3D");
        assert!(three_d[0].is_nan());
        assert_eq!(three_d[1], 90.0);
        assert!(three_d[2].is_nan());
        // Another adapter's engine of the same name must not bleed in.
        let other = gpu_engine_series(&win, "1", "3D");
        assert!(other[0].is_nan());
        assert_eq!(other[1], 5.0);
        assert!(other[2].is_nan());

        // An engine the adapter reported and then omitted for a tick is a
        // measured idle zero on that tick: it is hardware the platform does
        // measure, and nothing was scheduled on it.
        let mut with_copy = busy.clone();
        with_copy.gpu_engines = vec![(0, "3D".into(), 90.0), (0, "Copy".into(), 4.0)];
        let mut copy_idle = pt(1_500);
        copy_idle.gpus = busy.gpus.clone();
        copy_idle.gpu_engines = vec![(0, "3D".into(), 90.0)];
        assert_eq!(
            gpu_engine_series(&[with_copy, copy_idle], "0", "Copy"),
            vec![4.0, 0.0],
            "a measured idle tick stays a real zero"
        );

        // Regression: an engine this adapter never reported ANYWHERE in the
        // window is not idle, it is unmeasured - the proprietary NVIDIA driver
        // on Linux publishes no copy-engine counter at all, and a flat 0 % line
        // claimed hardware the platform cannot see. PDH's fixed engine
        // enumeration is the one place where a missing instance really does
        // mean nothing was scheduled.
        let copy = gpu_engine_series(&win, "0", "Copy");
        assert!(copy[0].is_nan());
        assert!(copy[2].is_nan());
        if unreported_engine_is_idle() {
            assert_eq!(copy[1], 0.0);
        } else {
            assert!(
                copy[1].is_nan(),
                "an engine the adapter never reported must gap, not chart 0 %: {copy:?}"
            );
        }

        // A present adapter whose engine sample failed is unknown, not a
        // fabricated zero.
        let mut unavailable = pt(1_500);
        unavailable.gpus = vec![crate::app::GpuHistoryPoint {
            id: 0,
            util_pct_available: false,
            ..Default::default()
        }];
        let win = vec![busy, unavailable];
        let unavailable = gpu_engine_series(&win, "0", "3D");
        assert_eq!(unavailable[0], 90.0);
        assert!(unavailable[1].is_nan());
    }

    /// An engine that has gone idle drops out of the snapshot's truncated,
    /// utilization-sorted list — but it must stay in the menu, because
    /// "what was the encoder doing" is asked after the encoding stops.
    #[test]
    fn the_engine_menu_remembers_engines_seen_in_the_window() {
        let mut earlier = pt(0);
        earlier.gpu_engines = vec![(0, "CustomSecurity".into(), 40.0)];
        let win = vec![earlier, pt(1000)];
        let snapshot = [tm_core::model::GpuEngine {
            name: "3D".into(),
            util_pct: 7.0,
        }];

        let names = gpu_engine_names(&win, &snapshot, "0");
        assert!(names.iter().any(|i| i == "3D"));
        assert!(names.iter().any(|i| i == "VideoEncode"));
        assert!(names.iter().any(|i| i == "CustomSecurity"));
        // Ordering is by role, not by the order they were discovered in.
        let mut reversed = names.clone();
        reversed.reverse();
        assert_eq!(gpu_engine_names(&win, &snapshot, "0"), names);
        assert_ne!(reversed, names);
    }

    #[test]
    fn engine_labels_are_spelled_the_way_people_read_them() {
        assert_eq!(engine_label("VideoEncode"), "Video Encode");
        assert_eq!(engine_label("VideoDecode"), "Video Decode");
        assert_eq!(engine_label("3D"), "3D");
        assert_eq!(engine_label("Compute"), "Compute");
    }

    /// The substituted caption is the only place the page says why a slot shows
    /// another graph, so both languages must carry both facts: the engine is not
    /// reported, and the graph is the overall view.
    #[test]
    fn the_substituted_engine_caption_states_the_engine_and_the_view() {
        let en = i18n::tr_in(i18n::Lang::En, K::GpuEngineNotReported);
        assert!(
            en.contains("not reported") && en.contains("overall"),
            "English caption does not say both facts: {en:?}"
        );
        let de = i18n::tr_in(i18n::Lang::De, K::GpuEngineNotReported);
        assert!(
            de.contains("nicht gemeldet") && de.contains("Gesamtauslastung"),
            "German caption does not say both facts: {de:?}"
        );
        for lang in [i18n::Lang::De, i18n::Lang::En] {
            assert!(
                i18n::tr_in(lang, K::GpuEngineNotReported).starts_with("{} —"),
                "{lang:?} caption must lead with the engine name"
            );
        }
    }

    #[test]
    fn gpu_shared_memory_series_follows_adapter_and_aligns_with_window() {
        let mut p1 = pt(500);
        p1.gpus = vec![
            crate::app::GpuHistoryPoint {
                id: 0,
                shared_mem_available: true,
                dedicated_used_bytes: 1_000,
                shared_used_bytes: 2_000,
                ..Default::default()
            },
            crate::app::GpuHistoryPoint {
                id: 1,
                shared_mem_available: true,
                dedicated_used_bytes: 5_000,
                shared_used_bytes: 9_000,
                ..Default::default()
            },
        ];
        let win = vec![pt(0), p1, pt(1000)];
        let gpu0 = gpu_series(&win, "0", GpuField::Shared);
        assert!(gpu0[0].is_nan());
        assert_eq!(gpu0[1], 2000.0);
        assert!(gpu0[2].is_nan());
        let gpu1 = gpu_series(&win, "1", GpuField::Shared);
        assert!(gpu1[0].is_nan());
        assert_eq!(gpu1[1], 9000.0);
        assert!(gpu1[2].is_nan());
    }

    #[test]
    fn gpu_grid_layout_uses_two_columns_and_collapses_when_narrow() {
        let (cols_wide, w_wide, h_wide) = gpu_grid_layout(700.0);
        assert_eq!(cols_wide, 2);
        assert!((w_wide - 345.0).abs() < 0.01);
        assert!(h_wide > 90.0);

        let (cols_narrow, w_narrow, _) = gpu_grid_layout(360.0);
        assert_eq!(cols_narrow, 1);
        assert!((w_narrow - 360.0).abs() < 0.01);
    }

    #[test]
    fn gpu_engine_chart_spec_resolves_engines_and_falls_back_cleanly() {
        let mut p1 = pt(500);
        p1.gpus = vec![crate::app::GpuHistoryPoint {
            id: 0,
            util_pct_available: true,
            util_pct: 42.0,
            ..Default::default()
        }];
        p1.gpu_engines = vec![(0, "3D".into(), 42.0), (0, "VideoEncode".into(), 18.0)];
        let win = vec![pt(0), p1];
        let gpu = tm_core::model::GpuInfo {
            id: 0,
            util_pct_available: true,
            util_pct: 42.0,
            engines: vec![
                tm_core::model::GpuEngine {
                    name: "3D".into(),
                    util_pct: 42.0,
                },
                tm_core::model::GpuEngine {
                    name: "VideoEncode".into(),
                    util_pct: 18.0,
                },
            ],
            ..Default::default()
        };
        let pal = crate::theme::DARK;
        let engines = gpu_engine_names(&win, &gpu.engines, "0");

        let enc = gpu_engine_chart_spec(&win, &gpu, "0", "VideoEncode", &engines, &pal);
        assert_eq!(enc.resolved_mode, "VideoEncode");
        assert_eq!(enc.title, "Video Encode");
        assert_eq!(enc.right_pct, format::format_pct_hdr(18.0));

        // Unknown engine on this adapter falls back to overall instead of a flat
        // zero - and says so: the caption names the engine it stands in for and
        // the view it shows instead.
        let missing = gpu_engine_chart_spec(&win, &gpu, "0", "UnknownVendorEngine", &engines, &pal);
        assert_eq!(missing.resolved_mode, "overall");
        assert_eq!(missing.right_pct, format::format_pct_hdr(42.0));
        assert_eq!(
            missing.title,
            i18n::trf(
                K::GpuEngineNotReported,
                &[&engine_label("UnknownVendorEngine")]
            ),
            "a substituted slot must explain the graph it shows"
        );

        // The header states the engine's own sample, and a reported idle engine
        // is a real 0 % rather than a missing reading.
        let idle = tm_core::model::GpuInfo {
            engines: vec![tm_core::model::GpuEngine {
                name: "VideoEncode".into(),
                util_pct: 0.0,
            }],
            ..gpu.clone()
        };
        let idle_enc = gpu_engine_chart_spec(&win, &idle, "0", "VideoEncode", &engines, &pal);
        assert_eq!(idle_enc.resolved_mode, "VideoEncode");
        assert_eq!(idle_enc.title, "Video Encode");
        assert_eq!(idle_enc.right_pct, format::format_pct_hdr(0.0));

        // The window holds a VideoEncode sample but the newest snapshot does
        // not: the slot is a real engine slot, and its header has no current
        // reading - the dash, not a fabricated 0 %.
        let stale = tm_core::model::GpuInfo {
            engines: vec![tm_core::model::GpuEngine {
                name: "3D".into(),
                util_pct: 42.0,
            }],
            ..gpu.clone()
        };
        let stale_enc = gpu_engine_chart_spec(&win, &stale, "0", "VideoEncode", &engines, &pal);
        assert_eq!(stale_enc.resolved_mode, "VideoEncode");
        assert_eq!(stale_enc.title, "Video Encode");
        assert_eq!(
            stale_enc.right_pct, "\u{2014}",
            "an engine with no current sample is unavailable, not 0 %"
        );
    }

    /// The reported defect: four slots configured (overall, Copy, Video Encode,
    /// Video Decode) on an adapter that reports only 3D and Video Encode drew
    /// the overall graph in every slot, so the page showed the same Utilization
    /// chart four times with no explanation.
    ///
    /// A Linux driver that publishes no counter for an engine (the proprietary
    /// NVIDIA driver has no copy-engine counter at all) puts the slot on the
    /// overall view WITH its reason in the caption. PDH's engine enumeration is
    /// fixed, so an idle Copy really is a reading of its own there: the slot
    /// keeps its title and graphs PDH's zero.
    #[test]
    fn a_slot_for_an_engine_this_adapter_cannot_measure_says_so() {
        let mut p1 = pt(500);
        p1.gpus = vec![crate::app::GpuHistoryPoint {
            id: 0,
            util_pct_available: true,
            util_pct: 42.0,
            ..Default::default()
        }];
        p1.gpu_engines = vec![(0, "3D".into(), 42.0), (0, "VideoEncode".into(), 18.0)];
        let win = vec![pt(0), p1];
        let gpu = tm_core::model::GpuInfo {
            id: 0,
            util_pct_available: true,
            util_pct: 42.0,
            engines: vec![
                tm_core::model::GpuEngine {
                    name: "3D".into(),
                    util_pct: 42.0,
                },
                tm_core::model::GpuEngine {
                    name: "VideoEncode".into(),
                    util_pct: 18.0,
                },
            ],
            ..Default::default()
        };
        let pal = crate::theme::DARK;
        // The menu list offers every standard engine as soon as the adapter
        // reports any engine data, so "Copy" is selectable without ever having
        // been measured here.
        let engines = gpu_engine_names(&win, &gpu.engines, "0");
        assert!(engines.iter().any(|e| e == "Copy"));

        let copy = gpu_engine_chart_spec(&win, &gpu, "0", "Copy", &engines, &pal);
        if unreported_engine_is_idle() {
            assert_eq!(copy.resolved_mode, "Copy");
            assert_eq!(copy.title, "Copy");
            assert_eq!(copy.right_pct, "\u{2014}");
        } else {
            assert_eq!(copy.resolved_mode, "overall");
            assert_eq!(
                copy.title,
                i18n::trf(K::GpuEngineNotReported, &[&engine_label("Copy")])
            );
            assert_eq!(copy.right_pct, format::format_pct_hdr(42.0));
            assert_eq!(
                copy.series[0].samples[1],
                Some(42.0),
                "the substituted slot charts the overall view, not a zero line"
            );
        }
    }

    #[test]
    fn unavailable_gpu_utilization_is_not_rendered_as_idle_zero() {
        let gpu = tm_core::model::GpuInfo {
            id: 0,
            util_pct_available: false,
            util_pct: 0.0,
            ..Default::default()
        };
        assert_eq!(gpu_util_text(&gpu), "\u{2014}");
        assert_eq!(gpu_total_mem_value(&gpu), "\u{2014}");

        let measured_idle = tm_core::model::GpuInfo {
            util_pct_available: true,
            ..gpu
        };
        assert_eq!(gpu_util_text(&measured_idle), format::format_pct_hdr(0.0));
    }

    #[test]
    fn unavailable_cpu_utilization_is_not_rendered_as_idle_zero() {
        let mut cpu = tm_core::model::CpuInfo::default();
        assert_eq!(cpu_util_text(&cpu), "\u{2014}");

        cpu.utilization_pct_available = true;
        assert_eq!(cpu_util_text(&cpu), format::format_pct_hdr(0.0));
    }

    #[test]
    fn gpu_total_mem_omits_capacity_unless_both_capacities_are_known() {
        let known = tm_core::model::GpuInfo {
            dedicated_mem_available: true,
            shared_mem_available: true,
            dedicated_used_bytes: 2 * 1024 * 1024 * 1024,
            shared_used_bytes: 1024 * 1024 * 1024,
            mem_total_bytes: 12 * 1024 * 1024 * 1024,
            shared_total_bytes: 16 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let ratio = gpu_total_mem_value(&known);
        assert!(ratio.contains('/'), "expected used/total, got {ratio}");

        // When shared capacity is unknown (0), do not divide dedicated+shared
        // against dedicated-only capacity.
        let unknown_shared_cap = tm_core::model::GpuInfo {
            shared_total_bytes: 0,
            ..known
        };
        assert_eq!(gpu_total_mem_value(&unknown_shared_cap), "\u{2014}");
    }

    #[test]
    fn memory_composition_used_does_not_zero_out_with_standby_cache() {
        let mem = tm_core::model::MemoryInfo {
            total_bytes: 32 * 1024 * 1024 * 1024,
            used_bytes: 8 * 1024 * 1024 * 1024,
            available_bytes: 24 * 1024 * 1024 * 1024,
            cached_bytes: 14 * 1024 * 1024 * 1024,
            modified_bytes: 100 * 1024 * 1024,
            standby_bytes: 14 * 1024 * 1024 * 1024,
            free_bytes: 10 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let used = memory_composition_used(&mem);
        // Previously, `used_bytes.saturating_sub(modified).saturating_sub(standby)`
        // resulted in 8 GB - 0.1 GB - 14 GB = 0 B.
        assert!(used > 0, "used memory must not be 0 B: got {used}");
        let expected = (32 * 1024 * 1024 * 1024u64)
            - (100 * 1024 * 1024 + 14 * 1024 * 1024 * 1024 + 10 * 1024 * 1024 * 1024);
        assert_eq!(used, expected);
    }
}
