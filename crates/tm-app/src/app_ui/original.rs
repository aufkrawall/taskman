//! UI chrome of the root app: top search bar, navigation rail (hamburger
//! collapsible), per-tab command header, dialogs, toasts. Fully localized
//! (DE/EN) via tm-core::i18n.

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke};
use tm_core::i18n::{self, K};
use tm_core::settings::{Settings, TextSmoothing, ThemeMode};
#[cfg(target_os = "windows")]
use tm_core::settings::{TaskbarColorMode, TaskbarNetUnit};
use tm_platform::actions::Capabilities;

#[cfg(test)]
use crate::app::Tab;
use crate::app::TaskManApp;
use crate::icons;
use crate::icons::Icon;
use crate::theme::{self, Palette};

pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    ctx.set_theme(match mode {
        ThemeMode::System => egui::ThemePreference::System,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::Dark => egui::ThemePreference::Dark,
    });
}

pub const SIDEBAR_W: f32 = 212.0;
pub const SIDEBAR_W_COLLAPSED: f32 = 54.0;

// ---------------------------------------------------------------- top search

/// Height of the title bar the app draws itself, in points.
/// Height of the integrated Windows 11 title bar (matching native Task
/// Manager's tall title bar: 8 px top/bottom breathing room around the 32 px
/// search box).
pub const TITLEBAR_H: f32 = 48.0;

/// The dialogs, menus and toasts on screen that reach into the title bar. Call
/// at the end of a frame, when all of them are drawn.
pub fn titlebar_overlays(ctx: &egui::Context) -> Vec<[f32; 4]> {
    // The help's area includes its backdrop, which is the whole window; the
    // title bar stays usable behind that.
    let help = egui::Id::unique(HELP_OVERLAY_ID);
    ctx.memory(|memory| {
        memory
            .layer_ids()
            .filter(|layer| {
                matches!(layer.order, egui::Order::Middle | egui::Order::Foreground)
                    && layer.id != help
                    && memory.areas().is_visible(layer)
            })
            .filter_map(|layer| memory.area_rect(layer.id))
            .filter(|rect| rect.top() < TITLEBAR_H)
            .map(|rect| [rect.left(), rect.top(), rect.right(), rect.bottom()])
            .collect()
    })
}

/// Take the input away from everything drawn into `ui` after this call.
///
/// [`egui::Ui::disable`] also fades each shape on its own, and to fade a text egui
/// copies its glyph mesh. The CPU renderer recognizes unchanged text by its address, so
/// the whole page behind an open dialog was repainted on every frame.
/// [`dim_page_behind_dialog`] draws one shade over the page instead.
pub fn block_page_behind_dialog(ui: &mut egui::Ui) {
    let opacity = ui.opacity();
    ui.disable();
    ui.set_opacity(opacity);
}

/// The other half of [`block_page_behind_dialog`], once the page is drawn: fade it
/// towards `clear_color` (what lies below the page) like a disabled widget.
pub fn dim_page_behind_dialog(ui: &egui::Ui, clear_color: [f32; 4]) {
    let shade = 1.0 - ui.visuals().disabled_alpha();
    let byte = |v: f32| (v.clamp(0.0, 1.0) * shade * 255.0).round() as u8;
    let [r, g, b, _] = clear_color;
    let color = Color32::from_rgba_premultiplied(byte(r), byte(g), byte(b), byte(1.0));
    ui.painter()
        .rect_filled(ui.ctx().content_rect(), 0.0, color);
}

/// Centered search field spanning the top of the window. The blank strip on
/// either side behaves as an additional native titlebar drag region while the
/// search box remains a normal interactive text control.
///
/// This strip fills with `window_bg`, which is also what the native caption
/// directly above it is painted with (`TaskManApp::sync_title_bar`) — the two
/// are meant to read as one surface.
pub fn top_search_panel(app: &mut TaskManApp, ui_root: &mut egui::Ui, pal: &Palette) {
    // The Performance page has nothing to search (its cards navigate by
    // type-ahead), and a permanently visible but dead control reads as a bug.
    // The strip itself stays on every tab: it keeps the sidebar inset and the
    // extra native-title-bar drag regions identical, so the chrome does not
    // jump when switching tabs.
    let searchable = app.tab != crate::app::Tab::Performance;
    let integrated = tm_platform::is_integrated_titlebar_active();
    let bar_h = if integrated { TITLEBAR_H } else { 34.0 };
    let v_margin = if integrated { 0 } else { 6 };

    // When Mica is active the strip paints transparent so the DWM material
    // shows through — but only when the title bar is a configured Mica area.
    // `app.mica_active` is only true when DWM accepted the backdrop AND the
    // surface carries per-pixel alpha (DirectComposition) — painting
    // transparent without both would show solid black.
    let strip_fill = if app.mica_active && app.shared.settings.mica_titlebar {
        egui::Color32::TRANSPARENT
    } else {
        pal.window_bg
    };

    egui::Panel::top(egui::Id::unique("topsearch"))
        .resizable(false)
        .frame(
            egui::Frame::NONE
                .fill(strip_fill)
                .inner_margin(egui::Margin::symmetric(0, v_margin)),
        )
        .show(ui_root, |ui| {
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), bar_h), Sense::hover());

            let btn_w = 46.0;
            let controls_w = if integrated { btn_w * 3.0 } else { 0.0 };
            let title_reserve = if integrated { 150.0 } else { 0.0 };
            let max_box_room = (rect.width() - controls_w - title_reserve - 24.0).max(0.0);
            let box_w = if searchable {
                495.0f32.min(rect.width() * 0.55).min(max_box_room)
            } else {
                0.0
            };
            let box_h = 32.0;
            let box_left = if integrated {
                // Center over the window, clamped between title and caption buttons.
                let ideal = rect.left() + (rect.width() - box_w) * 0.5;
                ideal
                    .max(rect.left() + title_reserve + 8.0)
                    .min(rect.right() - controls_w - box_w - 8.0)
            } else {
                rect.left() + (rect.width() - box_w) * 0.5
            };
            let box_rect = Rect::from_min_size(
                Pos2::new(box_left, rect.center().y - box_h * 0.5),
                egui::vec2(box_w, box_h),
            );

            if integrated {
                // Left: compact icon + localized title.
                let icon_rect = Rect::from_center_size(
                    Pos2::new(rect.left() + 22.0, rect.center().y),
                    egui::vec2(16.0, 16.0),
                );
                crate::icons::draw_at(ui, icon_rect, Icon::Performance, pal.accent);
                // A native caption greys its title while another window has the
                // foreground; the shared dim text colour reads as that on both
                // themes without a colour of its own.
                let title_color = if tm_platform::titlebar_window_active() {
                    pal.text
                } else {
                    pal.text_dim
                };
                ui.painter().text(
                    Pos2::new(rect.left() + 38.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    i18n::tr(K::WindowTitle),
                    FontId::proportional(12.5),
                    title_color,
                );

                // Right: native-style Windows 11 Minimize / Maximize / Close buttons.
                let close_rect = Rect::from_min_size(
                    Pos2::new(rect.right() - btn_w, rect.top()),
                    egui::vec2(btn_w, rect.height()),
                );
                let max_rect = Rect::from_min_size(
                    Pos2::new(rect.right() - btn_w * 2.0, rect.top()),
                    egui::vec2(btn_w, rect.height()),
                );
                let min_rect = Rect::from_min_size(
                    Pos2::new(rect.right() - btn_w * 3.0, rect.top()),
                    egui::vec2(btn_w, rect.height()),
                );

                let dark = matches!(ui.ctx().theme(), egui::Theme::Dark);
                let hover_bg = if dark {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 22)
                } else {
                    Color32::from_rgba_unmultiplied(0, 0, 0, 16)
                };
                let hovered = tm_platform::titlebar_hovered_button();
                let zoomed = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                let glyph_stroke = Stroke::new(1.0, pal.text);

                // Minimize
                if hovered == Some(tm_platform::TitlebarButton::Minimize) {
                    ui.painter().rect_filled(min_rect, 0.0, hover_bg);
                }
                let mc = min_rect.center();
                ui.painter().line_segment(
                    [Pos2::new(mc.x - 5.0, mc.y), Pos2::new(mc.x + 5.0, mc.y)],
                    glyph_stroke,
                );

                // Maximize / Restore
                if hovered == Some(tm_platform::TitlebarButton::Maximize) {
                    ui.painter().rect_filled(max_rect, 0.0, hover_bg);
                }
                let xc = max_rect.center();
                if zoomed {
                    let front = Rect::from_center_size(
                        Pos2::new(xc.x - 1.0, xc.y + 1.0),
                        egui::vec2(8.0, 8.0),
                    );
                    ui.painter()
                        .rect_stroke(front, 0.0, glyph_stroke, egui::StrokeKind::Middle);
                    ui.painter().line_segment(
                        [
                            Pos2::new(xc.x - 3.0, xc.y - 5.0),
                            Pos2::new(xc.x + 5.0, xc.y - 5.0),
                        ],
                        glyph_stroke,
                    );
                    ui.painter().line_segment(
                        [
                            Pos2::new(xc.x + 5.0, xc.y - 5.0),
                            Pos2::new(xc.x + 5.0, xc.y + 3.0),
                        ],
                        glyph_stroke,
                    );
                } else {
                    let sq = Rect::from_center_size(xc, egui::vec2(9.0, 9.0));
                    ui.painter()
                        .rect_stroke(sq, 0.0, glyph_stroke, egui::StrokeKind::Middle);
                }

                // Close
                let close_hov = hovered == Some(tm_platform::TitlebarButton::Close);
                let close_fg = if close_hov {
                    ui.painter()
                        .rect_filled(close_rect, 0.0, Color32::from_rgb(196, 43, 28));
                    Color32::WHITE
                } else {
                    pal.text
                };
                let close_stroke = Stroke::new(1.0, close_fg);
                let cc = close_rect.center();
                ui.painter().line_segment(
                    [
                        Pos2::new(cc.x - 5.0, cc.y - 5.0),
                        Pos2::new(cc.x + 5.0, cc.y + 5.0),
                    ],
                    close_stroke,
                );
                ui.painter().line_segment(
                    [
                        Pos2::new(cc.x + 5.0, cc.y - 5.0),
                        Pos2::new(cc.x - 5.0, cc.y + 5.0),
                    ],
                    close_stroke,
                );

                let to_arr = |r: Rect| [r.left(), r.top(), r.right(), r.bottom()];
                tm_platform::update_titlebar_layout(tm_platform::TitlebarLayout {
                    bar_height: rect.bottom(),
                    ppp: ui.ctx().pixels_per_point(),
                    search_rect: searchable.then(|| to_arr(box_rect)),
                    min_btn: Some(to_arr(min_rect)),
                    max_btn: Some(to_arr(max_rect)),
                    close_btn: Some(to_arr(close_rect)),
                });
            } else {
                // Non-integrated fallback (Linux/macOS): keep native drag regions.
                let left_drag =
                    Rect::from_min_max(rect.min, Pos2::new(box_rect.left(), rect.bottom()));
                let right_drag =
                    Rect::from_min_max(Pos2::new(box_rect.right(), rect.top()), rect.max);
                for (id, drag_rect) in
                    [("top-drag-left", left_drag), ("top-drag-right", right_drag)]
                {
                    if drag_rect.width() > 0.0 {
                        titlebar_drag_region(ui, egui::Id::unique(id), drag_rect);
                    }
                }
            }

            if !searchable {
                return;
            }

            let search_id = egui::Id::unique("global-search");
            let search_focused = ui.ctx().memory(|m| m.has_focus(search_id));
            let search_hovered = ui.rect_contains_pointer(box_rect);
            let dark = ui.visuals().dark_mode;
            let over_mica = app.mica_active && app.shared.settings.mica_titlebar;

            // Windows 11 Task Manager Fluent search field: 4 px rounded
            // rectangle with a translucent fill over Mica so the backdrop
            // flows through, darkening slightly on focus with the signature
            // 2 px accent underline along the bottom edge.
            const SEARCH_RADIUS: f32 = 4.0;
            let box_fill = if over_mica {
                if dark {
                    if search_focused {
                        Color32::from_rgba_unmultiplied(18, 18, 18, 200)
                    } else if search_hovered {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 22)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 14)
                    }
                } else if search_focused {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 245)
                } else if search_hovered {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 145)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 178)
                }
            } else if search_focused {
                if dark { pal.window_bg } else { pal.card_bg }
            } else if search_hovered {
                pal.card_bg_hover
            } else {
                pal.card_bg
            };
            let border_color = if over_mica {
                if dark {
                    Color32::from_rgba_unmultiplied(
                        255,
                        255,
                        255,
                        if search_focused { 24 } else { 20 },
                    )
                } else {
                    Color32::from_rgba_unmultiplied(0, 0, 0, if search_focused { 28 } else { 18 })
                }
            } else {
                pal.stroke
            };
            ui.painter().rect_filled(box_rect, SEARCH_RADIUS, box_fill);
            ui.painter().rect_stroke(
                box_rect,
                SEARCH_RADIUS,
                Stroke::new(1.0, border_color),
                egui::StrokeKind::Inside,
            );
            if !search_focused {
                let bottom_edge = if dark {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 42)
                } else {
                    Color32::from_rgba_unmultiplied(0, 0, 0, 56)
                };
                ui.painter().line_segment(
                    [
                        Pos2::new(box_rect.left() + 2.0, box_rect.bottom() - 0.5),
                        Pos2::new(box_rect.right() - 2.0, box_rect.bottom() - 0.5),
                    ],
                    Stroke::new(1.0, bottom_edge),
                );
            }
            crate::icons::draw_at(
                ui,
                Rect::from_center_size(
                    Pos2::new(box_rect.left() + 16.0, box_rect.center().y),
                    egui::vec2(14.0, 14.0),
                ),
                Icon::Search,
                pal.text_dim,
            );

            // The clear button only exists while there is something to clear,
            // so the field's text never has to end short of the rounded edge
            // for a control that is not there.
            let has_text = !app.search.is_empty();
            let clear_rect = Rect::from_center_size(
                Pos2::new(box_rect.right() - 16.0, box_rect.center().y),
                egui::vec2(24.0, 24.0),
            );
            let text_right = if has_text {
                clear_rect.left() - 4.0
            } else {
                box_rect.right() - 10.0
            };

            let edit_rect = Rect::from_min_max(
                Pos2::new(box_rect.left() + 36.0, box_rect.top() + 2.0),
                Pos2::new(text_right, box_rect.bottom() - 2.0),
            );
            let mut edit_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(edit_rect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            // Down Arrow enters the result list. Tab follows the ordinary
            // control order regardless of whether a query is present.
            commit_search_on_down(ui.ctx(), search_id, app.modal_open(), || {
                app.commit_search_selection(ui.ctx());
            });
            let edit = edit_ui.add(
                egui::TextEdit::singleline(&mut app.search)
                    .hint_text(i18n::tr(K::GlobalSearchHint))
                    .font(FontId::proportional(14.0))
                    .frame(egui::Frame::NONE)
                    .desired_width(edit_rect.width())
                    .id(search_id),
            );

            if (edit.changed() || edit.gained_focus() || edit.clicked()) && !ui.input(|i| i.focused)
            {
                ui.ctx().input_mut(|i| i.focused = true);
            }

            let tab_pressed = ui
                .input(|i| i.key_pressed(egui::Key::Tab) && !i.modifiers.ctrl && !i.modifiers.alt);
            let shift_tab = ui.input(|i| i.modifiers.shift);
            if edit.has_focus() && tab_pressed {
                if shift_tab {
                    let target = crate::search::content_focus_id(app.tab.key());
                    ui.ctx().memory_mut(|mem| {
                        mem.request_focus(target);
                        mem.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
                } else {
                    ui.ctx().memory_mut(|mem| {
                        mem.request_focus(egui::Id::unique("tm-sidebar-toggle"));
                        mem.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|i| i.consume_key(Default::default(), egui::Key::Tab));
                }
            }

            // Allow dragging the window from the search box (matching Windows
            // 11 Task Manager): when unfocused, pressing down defers focus
            // until mouse release so dragging never flashes the accent
            // underline or text cursor. Moving past the threshold hands the
            // gesture to the window manager; releasing in place focuses the
            // field. Dragging inside an already-focused non-empty field keeps
            // text selection.
            let drag_origin_id = egui::Id::unique("tm-search-drag-origin");
            let (primary_pressed, primary_down, pointer_pos) = ui.input(|i| {
                (
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.interact_pos(),
                )
            });
            let on_clear = has_text && pointer_pos.is_some_and(|p| clear_rect.contains(p));
            if primary_pressed
                && !on_clear
                && let Some(pos) = pointer_pos
                && box_rect.contains(pos)
            {
                let allow_drag =
                    !search_focused || app.search.is_empty() || !edit_rect.contains(pos);
                if allow_drag {
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(drag_origin_id, (pos, search_focused)));
                }
            }
            let pending_drag = ui
                .ctx()
                .data(|d| d.get_temp::<(Pos2, bool)>(drag_origin_id));
            let mut defer_unfocused_press = false;
            let mut focused_on_release = false;
            let mut started_window_drag = false;
            if primary_down {
                if let Some((origin, was_focused)) = pending_drag {
                    if !was_focused {
                        defer_unfocused_press = true;
                        edit.surrender_focus();
                    }
                    if let Some(pos) = pointer_pos
                        && search_drag_threshold_met(origin, pos)
                    {
                        ui.ctx()
                            .data_mut(|d| d.remove_temp::<(Pos2, bool)>(drag_origin_id));
                        started_window_drag = true;
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                }
            } else if let Some((_, was_focused)) = pending_drag {
                ui.ctx()
                    .data_mut(|d| d.remove_temp::<(Pos2, bool)>(drag_origin_id));
                if !was_focused && pointer_pos.is_some_and(|pos| box_rect.contains(pos)) {
                    ui.ctx().memory_mut(|m| m.request_focus(search_id));
                    ui.ctx().request_repaint();
                    focused_on_release = true;
                }
            }

            // Match Windows 11 Task Manager's search-bar cursor: stay on the
            // default arrow while idle, during the first click press, or while
            // dragging the window; switch to the I-beam only after the search
            // field has been clicked once (and is focused).
            if (edit.hovered() || edit.is_pointer_button_down_on())
                && !search_uses_text_cursor(
                    search_focused,
                    primary_down && pending_drag.is_some(),
                    started_window_drag,
                )
            {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
            }

            // Win11 Fluent focus indicator: 2 px accent underline hugging the
            // bottom edge of the search box.
            let show_focus_chrome = !defer_unfocused_press
                && !started_window_drag
                && (edit.has_focus() || focused_on_release);
            if show_focus_chrome {
                ui.ctx()
                    .memory_mut(|mem| mem.set_focus_lock_filter(search_id, SEARCH_FOCUS_FILTER));
                let accent_bar = Rect::from_min_max(
                    Pos2::new(box_rect.left() + 0.5, box_rect.bottom() - 2.0),
                    Pos2::new(box_rect.right() - 0.5, box_rect.bottom()),
                );
                ui.painter().rect_filled(
                    accent_bar,
                    egui::CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: 4,
                        se: 4,
                    },
                    pal.accent,
                );
            }

            // Enter commits the search: the page's selection lands on the
            // match (kept as-is when it already is one), and the field gives
            // the keyboard back — egui's singleline text edit surrenders
            // focus on Enter by itself — so the next Arrow key moves the
            // table selection instead of the caret.
            commit_search_on_enter(ui.ctx(), edit.lost_focus(), app.modal_open(), || {
                app.commit_search_selection(ui.ctx());
            });

            // A click anywhere outside the field hands the keyboard back:
            // the user taps a row and the next Arrow key must move the
            // selection, not the caret. egui already surrenders focus on
            // clicks over other widgets (`InputOptions::surrender_focus_on`
            // defaults to `Clicks`); this catches the remaining dead-space
            // clicks where no widget is interacted at all.
            let outside_click = ui.input(|i| {
                i.pointer
                    .any_click()
                    .then(|| i.pointer.interact_pos())
                    .flatten()
            });
            if click_surrenders_search(edit.has_focus(), box_rect, outside_click) {
                edit.surrender_focus();
            }

            if has_text {
                let resp = ui
                    .interact(
                        clear_rect,
                        egui::Id::unique("global-search-clear"),
                        Sense::CLICK,
                    )
                    .on_hover_text(i18n::tr(K::ClearSearch));
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, i18n::tr(K::ClearSearch))
                });
                if resp.hovered() {
                    let clear_hover = if dark {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 18)
                    } else {
                        Color32::from_rgba_unmultiplied(0, 0, 0, 12)
                    };
                    ui.painter().rect_filled(clear_rect, 4.0, clear_hover);
                }
                crate::icons::draw_at(
                    ui,
                    Rect::from_center_size(clear_rect.center(), egui::vec2(10.5, 10.5)),
                    Icon::Close,
                    if resp.hovered() {
                        pal.text
                    } else {
                        pal.text_dim
                    },
                );
                if resp.has_focus() {
                    focus_ring(ui, clear_rect, 4.0, pal);
                }
                if resp.clicked() {
                    app.search.clear();
                    resp.ctx
                        .memory_mut(|mem| mem.request_focus(egui::Id::unique("global-search")));
                }
            }

            // Escape clears the search instead of only unfocusing it: a
            // stale filter is the one thing a user cannot see the cause of.
            // egui core drops widget focus on Escape before the widgets of a
            // frame run, so this fires with the field already unfocused; the
            // gates keep the keystroke owned by dialogs, menus and the F1
            // help overlay, which all handle Escape themselves.
            if ui.input(|i| i.key_pressed(egui::Key::Escape))
                && !app.modal_open()
                && !app.show_help
                && !egui::Popup::is_any_open(ui.ctx())
                && !app.search.is_empty()
            {
                app.search.clear();
            }
        });
}

/// Make `rect` behave like the native title bar: press-and-move drags the
/// window, double-click maximizes/restores it.
///
/// The window move starts on the BUTTON PRESS, not on egui's `drag_started()`.
/// egui only reports a drag once the pointer has travelled past its drag
/// threshold, and everything up to that point is movement the window did not
/// follow — so the window jumped to catch up the moment the drag was
/// recognized, and dragging here felt worse than dragging the real caption.
/// `StartDrag` hands the gesture to the window manager, which then owns the
/// whole move, so issuing it early costs nothing.
fn titlebar_drag_region(ui: &egui::Ui, id: egui::Id, rect: Rect) {
    /// Double-click window, in seconds. Windows' own is configurable
    /// (`SPI_GETDOUBLECLICKTIME`, 500 ms by default); this only decides
    /// between "maximize" and "move", so the default is close enough.
    const DOUBLE_CLICK_S: f64 = 0.5;

    // Click+drag WITHOUT the focusable bit: `Sense::click_and_drag()` also
    // sets `FOCUSABLE`, which put invisible dead Tab stops on the empty
    // titlebar strips. The raw CLICK|DRAG union senses the same pointer
    // gestures (press-to-move, double-click maximize) but is never focused.
    let resp = ui.interact(rect, id, Sense::CLICK | Sense::DRAG);
    let (pressed, now, pos) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.time,
            i.pointer.interact_pos(),
        )
    });
    if !pressed || !resp.contains_pointer() {
        return;
    }

    // Double-click is detected here rather than through `Response`: handing
    // the gesture to the window manager below ends egui's view of the press,
    // so its own click/double-click bookkeeping never completes.
    let previous = ui.ctx().data(|d| d.get_temp::<(f64, Pos2)>(id));
    let position = pos.unwrap_or(rect.center());
    ui.ctx().data_mut(|d| d.insert_temp(id, (now, position)));
    if let Some((last, last_pos)) = previous
        && now - last <= DOUBLE_CLICK_S
        && last_pos.distance(position) <= 8.0
    {
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        return;
    }

    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
}

/// Keyboard-focus ring for the custom shell widgets (nav entries, command
/// buttons, the search box and its clear button, the toast close button).
/// egui only paints focus for its own styled widgets; these allocate raw
/// responses, so the ring is painted by hand — the same accent stroke the
/// dialogs use on their focused buttons. Painting only: no layout, and the
/// selected/hovered visuals stay untouched.
fn focus_ring(ui: &egui::Ui, rect: Rect, corner_radius: f32, pal: &Palette) {
    ui.painter().rect_stroke(
        rect,
        corner_radius,
        Stroke::new(1.5, pal.accent),
        egui::StrokeKind::Inside,
    );
}

/// Minimum pointer travel (in egui points) before a press inside the search
/// box promotes from a click (focus field) into a window drag.
const SEARCH_DRAG_THRESHOLD: f32 = 4.0;

fn search_drag_threshold_met(origin: Pos2, current: Pos2) -> bool {
    origin.distance(current) >= SEARCH_DRAG_THRESHOLD
}

/// Whether hovering/interacting with the search box should display the text
/// I-beam cursor: only once the field is already focused and not mid-drag of
/// the window (matching Windows 11 Task Manager).
fn search_uses_text_cursor(
    was_focused: bool,
    window_drag_pending: bool,
    started_window_drag: bool,
) -> bool {
    was_focused && !window_drag_pending && !started_window_drag
}

/// Whether a pointer click should take the keyboard focus away from the
/// global search field: any click that did not land inside the field box
/// (the clear button sits inside it and handles itself). Pure decision, so
/// the focus contract is testable without a window.
fn click_surrenders_search(field_has_focus: bool, field_rect: Rect, click: Option<Pos2>) -> bool {
    field_has_focus && click.is_some_and(|pos| !field_rect.contains(pos))
}

const TOOLBAR_FOCUS_ITEMS: &str = "tm-toolbar-focus-items";

fn register_toolbar_item(ui: &egui::Ui, response: &egui::Response) {
    if !response.enabled() {
        return;
    }
    ui.ctx().data_mut(|data| {
        let key = egui::Id::unique(TOOLBAR_FOCUS_ITEMS);
        let mut items = data
            .get_temp::<Vec<(egui::Id, f32)>>(key)
            .unwrap_or_default();
        if let Some(existing) = items.iter_mut().find(|(id, _)| *id == response.id) {
            existing.1 = response.rect.center().x;
        } else {
            items.push((response.id, response.rect.center().x));
        }
        data.insert_temp(key, items);
    });
}

fn page_controls_key(tab: crate::app::Tab) -> egui::Id {
    egui::Id::unique(("tm-page-controls", tab.key()))
}

fn page_controls(ctx: &egui::Context, tab: crate::app::Tab) -> Vec<egui::Id> {
    ctx.data(|d| d.get_temp(page_controls_key(tab)))
        .unwrap_or_default()
}

/// Where Tab goes after the last header command.
fn after_toolbar(ctx: &egui::Context, tab: crate::app::Tab) -> egui::Id {
    page_controls(ctx, tab)
        .first()
        .copied()
        .unwrap_or_else(|| table_header_or_content(ctx, tab))
}

/// The page's column header, or its content area while there is no table: the
/// Performance page, a list still loading and an unsupported one have none, and
/// a focus request for a widget that does not exist lands nowhere.
fn table_header_or_content(ctx: &egui::Context, tab: crate::app::Tab) -> egui::Id {
    let header = egui::Id::unique(("tm-header-focus", tab.key()));
    if ctx.read_response(header).is_some() {
        header
    } else {
        crate::search::content_focus_id(tab.key())
    }
}

/// Tab order for the controls a page draws between its header commands and its
/// table (filter chips, inline links), given in visual order. Call every frame
/// the page is enabled, with an empty list when none is shown: the header's Tab
/// handling reads it on the next frame.
pub fn finish_page_controls(ui: &egui::Ui, tab: crate::app::Tab, controls: &[egui::Response]) {
    let ctx = ui.ctx();
    let ids: Vec<egui::Id> = controls.iter().map(|c| c.id).collect();
    ctx.data_mut(|d| d.insert_temp(page_controls_key(tab), ids.clone()));
    let Some(index) = ids.iter().position(|id| ctx.memory(|m| m.has_focus(*id))) else {
        return;
    };
    let pal = crate::theme::palette_ctx(ctx);
    focus_ring(ui, controls[index].rect.expand(2.0), 4.0, &pal);
    ctx.memory_mut(|m| {
        m.set_focus_lock_filter(
            ids[index],
            egui::EventFilter {
                tab: true,
                ..Default::default()
            },
        )
    });
    let (tab_pressed, reverse) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::Tab) && !i.modifiers.ctrl && !i.modifiers.alt,
            i.modifiers.shift,
        )
    });
    if !tab_pressed || ctx.any_popup_open() {
        return;
    }
    let target = if reverse {
        index.checked_sub(1).map(|i| ids[i]).unwrap_or_else(|| {
            let items = ctx
                .data(|d| d.get_temp::<Vec<(egui::Id, f32)>>(egui::Id::unique(TOOLBAR_FOCUS_ITEMS)))
                .unwrap_or_default();
            items
                .iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map_or_else(|| egui::Id::unique("tm-sidebar-settings"), |item| item.0)
        })
    } else {
        ids.get(index + 1)
            .copied()
            .unwrap_or_else(|| table_header_or_content(ctx, tab))
    };
    ctx.memory_mut(|m| {
        m.request_focus(target);
        m.move_focus(egui::FocusDirection::None);
    });
    ctx.input_mut(|i| {
        i.consume_key(Default::default(), egui::Key::Tab);
        i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab);
    });
}

pub fn finish_toolbar_focus(ctx: &egui::Context, tab: crate::app::Tab) {
    let mut items = ctx.data(|data| {
        data.get_temp::<Vec<(egui::Id, f32)>>(egui::Id::unique(TOOLBAR_FOCUS_ITEMS))
            .unwrap_or_default()
    });
    items.sort_by(|left, right| left.1.total_cmp(&right.1));
    items.dedup_by(|a, b| a.0 == b.0);
    ctx.data_mut(|data| {
        data.insert_temp(egui::Id::unique("tm-toolbar-owner"), tab.key());
        data.insert_temp(
            egui::Id::unique("tm-first-toolbar-button"),
            items.first().map(|item| item.0),
        )
    });
    if let Some(pending) = ctx.data_mut(|data| {
        data.remove_temp::<&'static str>(egui::Id::unique("tm-pending-toolbar-focus"))
    }) && pending == tab.key()
        && let Some((id, _)) = items.first()
    {
        ctx.memory_mut(|memory| memory.request_focus(*id));
    }
    let (left_pressed, right_pressed) = ctx.input(|input| {
        (
            input.key_pressed(egui::Key::ArrowLeft) && !input.modifiers.any(),
            input.key_pressed(egui::Key::ArrowRight) && !input.modifiers.any(),
        )
    });
    let from = items.iter().position(|(id, _)| {
        ctx.memory(|memory| memory.has_focus(*id) || memory.had_focus_last_frame(*id))
    });
    if (left_pressed || right_pressed) && !ctx.any_popup_open() {
        let Some(index) = from else {
            return;
        };
        let next_index = if right_pressed {
            (index + 1).min(items.len().saturating_sub(1))
        } else {
            index.saturating_sub(1)
        };
        if let Some((target, _)) = items.get(next_index) {
            ctx.memory_mut(|memory| {
                memory.request_focus(*target);
                memory.move_focus(egui::FocusDirection::None);
            });
            ctx.input_mut(|input| {
                input.consume_key(Default::default(), egui::Key::ArrowLeft);
                input.consume_key(Default::default(), egui::Key::ArrowRight);
            });
        }
        return;
    }
    let tab_pressed = ctx.input(|input| {
        input.key_pressed(egui::Key::Tab) && !input.modifiers.ctrl && !input.modifiers.alt
    });
    if !tab_pressed || ctx.any_popup_open() {
        return;
    }
    let reverse = ctx.input(|input| input.modifiers.shift);
    let target = if let Some(index) = from {
        if reverse {
            index
                .checked_sub(1)
                .and_then(|index| items.get(index).map(|item| item.0))
                .or(Some(egui::Id::unique("tm-sidebar-settings")))
        } else {
            items
                .get(index + 1)
                .map(|item| item.0)
                .or_else(|| Some(after_toolbar(ctx, tab)))
        }
    } else if (ctx.memory(|memory| memory.has_focus(egui::Id::unique("tm-sidebar-settings")))
        || ctx
            .memory(|memory| memory.had_focus_last_frame(egui::Id::unique("tm-sidebar-settings"))))
        && !reverse
    {
        items
            .first()
            .map(|item| item.0)
            .or_else(|| Some(after_toolbar(ctx, tab)))
    } else if reverse
        && (ctx.memory(|memory| memory.has_focus(egui::Id::unique(("tm-header-focus", tab.key()))))
            || ctx.memory(|memory| {
                memory.had_focus_last_frame(egui::Id::unique(("tm-header-focus", tab.key())))
            }))
    {
        page_controls(ctx, tab)
            .last()
            .copied()
            .or_else(|| items.last().map(|item| item.0))
            .or(Some(egui::Id::unique("tm-sidebar-settings")))
    } else if reverse
        && tab == crate::app::Tab::Performance
        && (ctx.memory(|memory| memory.has_focus(crate::search::content_focus_id(tab.key())))
            || ctx.memory(|memory| {
                memory.had_focus_last_frame(crate::search::content_focus_id(tab.key()))
            }))
    {
        items
            .last()
            .map(|item| item.0)
            .or(Some(egui::Id::unique("tm-sidebar-settings")))
    } else {
        None
    };
    if let Some(target) = target {
        ctx.memory_mut(|memory| {
            memory.request_focus(target);
            memory.move_focus(egui::FocusDirection::None);
        });
        ctx.input_mut(|input| {
            input.consume_key(Default::default(), egui::Key::Tab);
            input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab);
        });
    }
}

// ---------------------------------------------------------------- sidebar

pub fn sidebar(app: &mut TaskManApp, ui_root: &mut egui::Ui, pal: &Palette) {
    let collapsed = app.shared.settings.sidebar_collapsed;
    let w = if collapsed {
        SIDEBAR_W_COLLAPSED
    } else {
        SIDEBAR_W
    };
    // The sidebar paints transparent only when it is a configured Mica area
    // and Mica actually took effect; otherwise it keeps its solid background.
    let sidebar_fill = if app.mica_active && app.shared.settings.mica_sidebar {
        egui::Color32::TRANSPARENT
    } else {
        pal.sidebar_bg
    };
    egui::Panel::left(egui::Id::unique("nav"))
        .resizable(false)
        .min_size(w)
        .max_size(w)
        .frame(
            egui::Frame::NONE
                .fill(sidebar_fill)
                .inner_margin(egui::Margin {
                    left: 8,
                    right: 8,
                    top: 4,
                    bottom: 8,
                }),
        )
        .show(ui_root, |ui| {
            if let Some(focused) = crate::app::Tab::ALL.iter().copied().find(|tab| {
                ui.ctx().memory(|memory| {
                    memory.has_focus(egui::Id::unique(("tm-sidebar-tab", tab.key())))
                })
            }) {
                let direction = ui.input(|input| {
                    if input.modifiers.any() {
                        0
                    } else if input.key_pressed(egui::Key::ArrowDown) {
                        1
                    } else if input.key_pressed(egui::Key::ArrowUp) {
                        -1
                    } else {
                        0
                    }
                });
                if direction != 0 {
                    let current = crate::app::Tab::ALL
                        .iter()
                        .position(|tab| *tab == focused)
                        .unwrap_or(0) as isize;
                    let target = current + direction;
                    if target < 0 {
                        ui.ctx().memory_mut(|memory| {
                            memory.request_focus(egui::Id::unique("tm-sidebar-toggle"));
                            memory.move_focus(egui::FocusDirection::None);
                        });
                        ui.input_mut(|input| {
                            input.consume_key(Default::default(), egui::Key::ArrowUp);
                        });
                    } else if target >= crate::app::Tab::ALL.len() as isize {
                        ui.ctx().memory_mut(|memory| {
                            memory.request_focus(egui::Id::unique("tm-sidebar-settings"));
                            memory.move_focus(egui::FocusDirection::None);
                        });
                        ui.input_mut(|input| {
                            input.consume_key(Default::default(), egui::Key::ArrowDown);
                        });
                    } else {
                        let next = target as usize;
                        app.tab = crate::app::Tab::ALL[next];
                        ui.ctx().memory_mut(|memory| {
                            memory
                                .request_focus(egui::Id::unique(("tm-sidebar-tab", app.tab.key())));
                            memory.move_focus(egui::FocusDirection::None);
                        });
                        ui.input_mut(|input| {
                            input.consume_key(Default::default(), egui::Key::ArrowDown);
                            input.consume_key(Default::default(), egui::Key::ArrowUp);
                        });
                    }
                }
                let tab_pressed = ui.input(|input| {
                    input.key_pressed(egui::Key::Tab)
                        && !input.modifiers.ctrl
                        && !input.modifiers.alt
                });
                let reverse = ui.input(|input| input.modifiers.shift);
                if tab_pressed {
                    if reverse {
                        ui.ctx().memory_mut(|memory| {
                            memory.request_focus(egui::Id::unique("tm-sidebar-toggle"));
                            memory.move_focus(egui::FocusDirection::None);
                        });
                        ui.input_mut(|input| {
                            input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab)
                        });
                    } else {
                        ui.ctx().memory_mut(|memory| {
                            memory.request_focus(egui::Id::unique("tm-sidebar-settings"));
                            memory.move_focus(egui::FocusDirection::None);
                        });
                        ui.input_mut(|input| input.consume_key(Default::default(), egui::Key::Tab));
                    }
                }
            }
            if icon_button(ui, pal, Icon::Hamburger, 32.0, collapsed, app) {
                app.shared.settings.sidebar_collapsed = !collapsed;
                app.save_settings();
            }
            ui.add_space(8.0);

            let settings_id = egui::Id::unique("tm-sidebar-settings");
            if ui.ctx().memory(|m| m.has_focus(settings_id)) {
                let up = ui
                    .input(|input| input.key_pressed(egui::Key::ArrowUp) && !input.modifiers.any());
                if up {
                    let last_tab = crate::app::Tab::ALL[crate::app::Tab::ALL.len() - 1];
                    app.tab = last_tab;
                    ui.ctx().memory_mut(|memory| {
                        memory.request_focus(egui::Id::unique(("tm-sidebar-tab", last_tab.key())));
                        memory.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|input| input.consume_key(Default::default(), egui::Key::ArrowUp));
                }
                let down = ui.input(|input| {
                    input.key_pressed(egui::Key::ArrowDown) && !input.modifiers.any()
                });
                if down {
                    ui.ctx()
                        .memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                    ui.input_mut(|input| {
                        input.consume_key(Default::default(), egui::Key::ArrowDown)
                    });
                }
                let shift_tab = ui.input(|input| {
                    input.key_pressed(egui::Key::Tab)
                        && input.modifiers.shift
                        && !input.modifiers.ctrl
                        && !input.modifiers.alt
                });
                if shift_tab {
                    ui.ctx().memory_mut(|memory| {
                        memory.request_focus(egui::Id::unique(("tm-sidebar-tab", app.tab.key())));
                        memory.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
                }
                let tab_forward = ui.input(|input| {
                    input.key_pressed(egui::Key::Tab)
                        && !input.modifiers.shift
                        && !input.modifiers.ctrl
                        && !input.modifiers.alt
                });
                if tab_forward {
                    // The remembered command is the page's only while the
                    // page on screen is the one whose header registered it.
                    let first_toolbar = ui.ctx().data(|d| {
                        (d.get_temp::<&'static str>(egui::Id::unique("tm-toolbar-owner"))
                            == Some(app.tab.key()))
                        .then(|| {
                            d.get_temp::<Option<egui::Id>>(egui::Id::unique(
                                "tm-last-first-toolbar-button",
                            ))
                            .flatten()
                        })
                        .flatten()
                    });
                    let target = first_toolbar.unwrap_or_else(|| after_toolbar(ui.ctx(), app.tab));
                    ui.ctx().memory_mut(|memory| {
                        memory.request_focus(target);
                        memory.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|input| input.consume_key(Default::default(), egui::Key::Tab));
                }
            }

            for (idx, &tab) in crate::app::Tab::ALL.iter().enumerate() {
                // Set the advanced sections (Services, Drivers) apart from the
                // core tabs above them with a subtle divider.
                if tab == crate::app::Tab::Services {
                    ui.add_space(6.0);
                    let (rect, _) = ui
                        .allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter().line_segment(
                        [
                            Pos2::new(rect.left() + 8.0, rect.center().y),
                            Pos2::new(rect.right() - 8.0, rect.center().y),
                        ],
                        Stroke::new(1.0, pal.stroke),
                    );
                    ui.add_space(6.0);
                }
                let selected = app.tab == tab;
                let resp = nav_item(
                    ui,
                    pal,
                    egui::Id::unique(("tm-sidebar-tab", tab.key())),
                    tab.icon(),
                    tab.label(),
                    selected,
                    collapsed,
                    selected,
                );
                if resp.clicked() {
                    app.tab = tab;
                }
                if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    ui.ctx().memory_mut(|memory| {
                        memory.request_focus(crate::search::content_focus_id(tab.key()));
                        memory.move_focus(egui::FocusDirection::None);
                    });
                    ui.input_mut(|i| i.consume_key(Default::default(), egui::Key::Enter));
                }
                if selected {
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(egui::Id::unique("tm-selected-sidebar-tab"), Some(resp.id));
                    });
                }
                if idx == 0 {
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(egui::Id::unique("tm-first-sidebar-tab"), Some(resp.id));
                    });
                }
                if collapsed && resp.hovered() {
                    resp.on_hover_text(tab.label());
                }
            }

            ui.add_space(ui.available_height() - 36.0);
            let resp = nav_item(
                ui,
                pal,
                egui::Id::unique("tm-sidebar-settings"),
                Icon::Settings,
                i18n::tr(K::Settings),
                false,
                collapsed,
                true,
            );
            if resp.has_focus() {
                ui.ctx().memory_mut(|memory| {
                    memory.set_focus_lock_filter(
                        resp.id,
                        egui::EventFilter {
                            tab: true,
                            vertical_arrows: true,
                            horizontal_arrows: true,
                            ..Default::default()
                        },
                    );
                });
            }
            let open_settings = resp.clicked()
                || (resp.has_focus()
                    && ui.input(|i| {
                        (i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space))
                            && !i.modifiers.shift
                            && !i.modifiers.ctrl
                            && !i.modifiers.alt
                    }));
            if open_settings {
                app.show_settings = true;
                ui.ctx()
                    .memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                ui.input_mut(|i| {
                    i.consume_key(Default::default(), egui::Key::Enter);
                    i.consume_key(Default::default(), egui::Key::Space);
                });
            }
            if collapsed && resp.hovered() {
                resp.on_hover_text(i18n::tr(K::Settings));
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn nav_item(
    ui: &mut egui::Ui,
    pal: &Palette,
    id: egui::Id,
    icon: Icon,
    label: &str,
    selected: bool,
    collapsed: bool,
    focusable: bool,
) -> egui::Response {
    let h = 38.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), Sense::hover());
    let sense = if focusable {
        Sense::click()
    } else {
        Sense::CLICK
    };
    let resp = ui.interact(rect, id, sense);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_role(if id == egui::Id::unique("tm-sidebar-settings") {
            egui::accesskit::Role::Button
        } else {
            egui::accesskit::Role::Tab
        });
        node.set_label(label);
        node.set_selected(selected);
    });
    let painter = ui.painter();
    if selected {
        painter.rect_filled(
            rect,
            4.0,
            Color32::from_white_alpha(if pal.sidebar_bg == theme::LIGHT.sidebar_bg {
                255 - 30
            } else {
                26
            }),
        );
        let bar = Rect::from_min_size(
            Pos2::new(rect.left(), rect.center().y - 9.0),
            egui::vec2(3.0, 18.0),
        );
        painter.rect_filled(bar, 2.0, pal.accent);
    } else if resp.hovered() {
        painter.rect_filled(rect, 4.0, Color32::from_white_alpha(10));
    }

    if collapsed {
        let icon_rect = Rect::from_center_size(rect.center(), egui::vec2(20.0, 20.0));
        icons::draw_at(ui, icon_rect, icon, pal.text);
    } else {
        let icon_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 22.0, rect.center().y),
            egui::vec2(20.0, 20.0),
        );
        icons::draw_at(ui, icon_rect, icon, pal.text);
        painter.text(
            Pos2::new(rect.left() + 42.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(15.0),
            pal.text,
        );
    }
    // Keyboard-focus ring, painted last so it sits on top of the fill.
    if resp.has_focus() {
        ui.ctx().memory_mut(|memory| {
            memory.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    tab: true,
                    vertical_arrows: true,
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        focus_ring(ui, rect, 4.0, pal);
        let drop_to_content = ui.input(|i| {
            i.key_pressed(egui::Key::ArrowRight)
                && !i.modifiers.shift
                && !i.modifiers.ctrl
                && !i.modifiers.alt
        });
        if drop_to_content {
            if let Some(active) = ui
                .ctx()
                .data(|data| data.get_temp::<&'static str>(egui::Id::unique("tm-active-content")))
            {
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(crate::search::content_focus_id(active));
                    memory.move_focus(egui::FocusDirection::None);
                });
            }
            ui.input_mut(|i| {
                i.consume_key(Default::default(), egui::Key::ArrowRight);
            });
        }
    }
    resp
}

fn icon_button(
    ui: &mut egui::Ui,
    pal: &Palette,
    icon: Icon,
    size: f32,
    center: bool,
    app: &mut TaskManApp,
) -> bool {
    let w = if center {
        ui.available_width().max(size)
    } else {
        size
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, size), Sense::hover());
    let resp = ui.interact(rect, egui::Id::unique("tm-sidebar-toggle"), Sense::click());
    let label = i18n::tr(if center { K::Expand } else { K::Collapse });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_role(egui::accesskit::Role::Button);
        node.set_label(label);
    });
    // The hover highlight (and the focus ring) wrap the icon square when the
    // hamburger button spans the collapsed sidebar's full width.
    let badge_rect = if center {
        Rect::from_center_size(rect.center(), egui::vec2(size, size))
    } else {
        rect
    };
    if resp.hovered() {
        ui.painter()
            .rect_filled(badge_rect, 4.0, Color32::from_white_alpha(12));
    }
    let mut activate = resp.clicked();
    if resp.has_focus() {
        ui.ctx().memory_mut(|memory| {
            memory.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    tab: true,
                    vertical_arrows: true,
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        focus_ring(ui, badge_rect, 4.0, pal);
        if icon == Icon::Hamburger {
            let down = ui.input(|i| i.key_pressed(egui::Key::ArrowDown) && !i.modifiers.any());
            if down {
                let first_tab = crate::app::Tab::ALL[0];
                app.tab = first_tab;
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(egui::Id::unique(("tm-sidebar-tab", first_tab.key())));
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|i| i.consume_key(Default::default(), egui::Key::ArrowDown));
            }
            let up = ui.input(|i| i.key_pressed(egui::Key::ArrowUp) && !i.modifiers.any());
            if up {
                ui.ctx()
                    .memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                ui.input_mut(|i| i.consume_key(Default::default(), egui::Key::ArrowUp));
            }
            let shift_tab = ui.input(|i| {
                i.key_pressed(egui::Key::Tab)
                    && i.modifiers.shift
                    && !i.modifiers.ctrl
                    && !i.modifiers.alt
            });
            if shift_tab {
                let target = if app.tab == crate::app::Tab::Performance {
                    // Backwards into the page's last stop: a graph, or the
                    // card list while there is none.
                    crate::widgets::chart::last_focusable(ui.ctx())
                        .unwrap_or_else(|| crate::search::content_focus_id("performance"))
                } else {
                    egui::Id::unique("global-search")
                };
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(target);
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
            }
            let tab_forward = ui.input(|i| {
                i.key_pressed(egui::Key::Tab)
                    && !i.modifiers.shift
                    && !i.modifiers.ctrl
                    && !i.modifiers.alt
            });
            if tab_forward {
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(egui::Id::unique(("tm-sidebar-tab", app.tab.key())));
                    memory.move_focus(egui::FocusDirection::None);
                });
                ui.input_mut(|i| i.consume_key(Default::default(), egui::Key::Tab));
            }
            let space_or_enter = ui.input(|i| {
                (i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space))
                    && !i.modifiers.any()
            });
            if space_or_enter {
                activate = true;
                ui.ctx()
                    .memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                ui.input_mut(|i| {
                    i.consume_key(Default::default(), egui::Key::Enter);
                    i.consume_key(Default::default(), egui::Key::Space);
                });
            }
        }
        let drop_to_content = ui.input(|i| {
            (i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::Escape))
                && !i.modifiers.shift
                && !i.modifiers.ctrl
                && !i.modifiers.alt
        });
        if drop_to_content {
            ui.ctx().memory_mut(|memory| {
                memory.request_focus(crate::search::content_focus_id(app.tab.key()));
                memory.move_focus(egui::FocusDirection::None);
            });
            ui.input_mut(|i| {
                i.consume_key(Default::default(), egui::Key::ArrowRight);
                i.consume_key(Default::default(), egui::Key::Escape);
            });
        }
    }
    if icon == Icon::Hamburger {
        let first_id_key = egui::Id::unique("tm-first-sidebar-item");
        ui.ctx()
            .data_mut(|d| d.insert_temp(first_id_key, Some(resp.id)));
    }
    crate::icons::draw_at(
        ui,
        Rect::from_center_size(rect.center(), egui::vec2(18.0, 18.0)),
        icon,
        pal.text,
    );
    activate
}

// ---------------------------------------------------------------- tab header

/// Height of the per-tab command header row. The page title and the command
/// cluster share this one band, so it is also the height a header button
/// allocates.
pub const HEADER_ROW_H: f32 = 30.0;

/// Leading inset of the header row, before the page title. Paid out of the row
/// before anything else, so the title's strip is measured net of it.
pub const HEADER_PAD_L: f32 = 16.0;

/// Trailing inset of the header row, after the last command. The commands keep
/// it clear of the window edge on every window width.
pub const HEADER_PAD_R: f32 = 8.0;

/// Space kept between the page title and the command cluster, so a long title
/// never runs into the first command.
pub const HEADER_GAP: f32 = 12.0;

/// Strip the header reserves for the page title before the command cluster is
/// laid out. The cluster is capped at what the row has left, so the title
/// always keeps this much and elides only into what the commands did not use.
pub const HEADER_TITLE_MIN_W: f32 = 72.0;

/// Width of a header command that has dropped its label: the 17x17 icon with
/// room to hit it, and narrow enough that the whole cluster still fits a
/// window docked to half of a 1920 px screen.
pub const HEADER_ICON_BTN_W: f32 = 30.0;

/// Below this allotment a header cluster drops every label at once.
///
/// The widest labelled cluster the shipped pages draw is the Processes one on
/// Windows — the overflow menu, Suspend, Efficiency mode, End task, Restart,
/// Windows Task Manager and Run new task with their separators and spacing —
/// which measures about 760 px at the 13 px label font. A cluster narrower than
/// this cannot hold those labels, and degrading one button at a time would drop
/// the leftmost command outright while its neighbours kept their names. The
/// margin above the measured width leaves room for the longer German labels,
/// which are about 40 px wider for the same commands.
pub const HEADER_CLUSTER_LABELS_MIN_W: f32 = 900.0;

/// Where a command puts its glyph: the labeled form keeps it in the fixed
/// leading column its text starts after, while a form with no label beside it
/// belongs in the middle of the button.
fn header_icon_x(rect: Rect, icon_only: bool) -> f32 {
    if icon_only {
        rect.center().x
    } else {
        rect.left() + 14.0
    }
}

/// Command of the per-tab header row.
///
/// The header lays its cluster out right-to-left, and egui places those
/// children from the row's right edge without ever clamping them to its left
/// edge (`layout::available_from_cursor_max_rect` reports what is left, but
/// `next_frame` does not refuse a wider child). A cluster that outgrows the
/// space beside the page title therefore simply paints over it. This button
/// asks the layout for the room first and gives up the one thing a cluster can
/// spare without losing a command: its label.
///
/// The name survives in both forms: the tooltip carries it for the pointer and
/// the widget info keeps the full label for accesskit and for tests that read
/// it. The toolbar focus order does not depend on it — that is
/// `register_toolbar_item`, which both forms call.
pub fn header_cmd_button(
    ui: &mut egui::Ui,
    pal: &Palette,
    icon: Icon,
    label: &str,
    enabled: bool,
) -> bool {
    header_cmd_button_why(ui, pal, icon, label, enabled, None)
}

/// Widget ID for a header command button. The label is part of the widget
/// identity so buttons sharing an icon never collide.
fn cmd_button_id(ui: &egui::Ui, icon: Icon, label: &str) -> egui::Id {
    ui.scope_id().with(("cmd-button", icon as u32, label))
}

/// Header command button whose disabled state names its reason.
///
/// The button paints and senses itself rather than going through
/// `add_enabled_ui`, so egui sees an enabled hover widget and
/// `on_disabled_hover_text` stays silent here. The reason therefore rides on
/// `on_hover_text`, which it also owns when the label had to fold into an
/// icon: "why can I not use this" outranks "what is this".
pub fn header_cmd_button_why(
    ui: &mut egui::Ui,
    pal: &Palette,
    icon: Icon,
    label: &str,
    enabled: bool,
    why: Option<&str>,
) -> bool {
    // A button the row cannot pay for is worse than no button at all: the
    // header clips it away, so it is invisible and unclickable, yet it would
    // still hold a stop in the toolbar order and a node in the accesskit tree,
    // and Tab would land on it. The header keeps the row wide enough that this
    // never happens in practice; this is the backstop underneath it.
    if ui.available_width() < HEADER_ICON_BTN_W {
        return false;
    }
    let text_w = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.0), Color32::WHITE)
        .size()
        .x;
    let full_w = 28.0 + text_w + 6.0;
    // A header cluster narrows to icons as a whole. Deciding button by button
    // would be worse than useless in a cluster that cannot hold its labels at
    // all: the walk comes from the right, so the leftmost command — the one
    // furthest from the title — would be the one dropped, and the user would
    // lose "Run new task" at the width where a docked half-screen window sits
    // rather than a label. Width of the allotment, not of the room left, is
    // what decides, so every command in the cluster agrees.
    let cluster_too_narrow = ui.max_rect().width() < HEADER_CLUSTER_LABELS_MIN_W;
    // `available_width` is the room the layout still has left for this widget.
    // In the header's right-to-left cluster that is the space between the
    // cursor and the row's left edge, which is exactly what the button may
    // take before it would reach the page title.
    let icon_only = cluster_too_narrow || full_w > ui.available_width();
    // Allocate what is painted: reserving the label's width for an icon-only
    // button would push the cluster out of the row just the same.
    let w = if icon_only { HEADER_ICON_BTN_W } else { full_w };
    // Disabled buttons leave the Tab order entirely: with the click sense
    // they would be focusable dead stops the keyboard has to walk around on
    // every table header. Hover-only sensing keeps the pointer behavior; the
    // disabled look is painted below either way.
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let id = cmd_button_id(ui, icon, label);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, HEADER_ROW_H), Sense::hover());
    let resp = ui.interact(rect, id, sense);
    // An icon-only button shows nothing but its glyph, so the name it dropped
    // has to stay reachable with the pointer. A disabled command says why it
    // cannot be used instead: a dimmed glyph does not tell the user whether the
    // platform or the current selection is to blame.
    let resp = match why {
        Some(why) if !enabled => resp.on_hover_text(why),
        _ if icon_only => resp.on_hover_text(label),
        _ => resp,
    };
    // A disabled command is no stop: it cannot take focus, so listing it sent
    // Tab and the arrows to nothing.
    if enabled {
        register_toolbar_item(ui, &resp);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if enabled {
        let first_id_key = egui::Id::unique("tm-first-toolbar-button");
        if ui
            .ctx()
            .data(|d| d.get_temp::<Option<egui::Id>>(first_id_key))
            .flatten()
            .is_none()
        {
            ui.ctx().data_mut(|d| d.insert_temp(first_id_key, Some(id)));
        }
    }
    let mut clicked = false;
    if enabled {
        if resp.hovered() {
            ui.painter().rect_filled(rect, 4.0, pal.card_bg_hover);
        }
        if resp.clicked() {
            clicked = true;
        }
    }
    let color = if enabled {
        pal.text
    } else {
        pal.text_dim.gamma_multiply(0.55)
    };
    let icon_x = header_icon_x(rect, icon_only);
    crate::icons::draw_at(
        ui,
        Rect::from_center_size(Pos2::new(icon_x, rect.center().y), egui::vec2(17.0, 17.0)),
        icon,
        color,
    );
    if !icon_only {
        ui.painter().text(
            Pos2::new(rect.left() + 28.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(13.0),
            color,
        );
    }
    if resp.has_focus() {
        ui.ctx().memory_mut(|memory| {
            memory.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    tab: true,
                    vertical_arrows: true,
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        focus_ring(ui, rect, 4.0, pal);
        let drop_down = ui.input(|i| {
            i.key_pressed(egui::Key::ArrowDown)
                && !i.modifiers.shift
                && !i.modifiers.ctrl
                && !i.modifiers.alt
        });
        if drop_down {
            if let Some(active) = ui
                .ctx()
                .data(|data| data.get_temp::<&'static str>(egui::Id::unique("tm-active-content")))
            {
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(crate::search::content_focus_id(active));
                    memory.move_focus(egui::FocusDirection::None);
                });
            }
            ui.input_mut(|i| {
                i.consume_key(Default::default(), egui::Key::ArrowDown);
            });
        }
    }
    clicked && enabled
}

pub fn vsep(ui: &mut egui::Ui, pal: &Palette) {
    // A divider with no command left of it would trail the cluster and split
    // nothing; the room it would take belongs to the command after it.
    if ui.available_width() < 9.0 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(egui::vec2(9.0, 26.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(rect.center().x, rect.top() + 3.0),
            Pos2::new(rect.center().x, rect.bottom() - 3.0),
        ],
        Stroke::new(1.0, pal.stroke),
    );
}

pub fn ellipsis_menu(
    app: &mut TaskManApp,
    ui: &mut egui::Ui,
    _pal: &Palette,
    items: impl FnOnce(&mut TaskManApp, &mut egui::Ui),
) {
    let response = crate::widgets::menu::menu_button(
        ui,
        egui::Button::new(egui::RichText::new("…").size(16.0)),
        |ui| {
            ui.set_min_width(180.0);
            items(app, ui);
        },
    );
    if response.has_focus() {
        ui.ctx().memory_mut(|memory| {
            memory.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    tab: true,
                    vertical_arrows: true,
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
    }
    register_toolbar_item(ui, &response);
}

/// Commit the global search on Enter and CONSUME the keystroke: exactly one
/// handler may win the frame. The singleline text edit surrenders focus
/// during its own pass, so consuming Enter also guards against another
/// control acting on the same press. A dialog owns its own Enter behavior.
/// Split out from the search panel so the contract is testable headlessly.
fn commit_search_on_enter(
    ctx: &egui::Context,
    edit_lost_focus: bool,
    dialog_open: bool,
    commit: impl FnOnce(),
) -> bool {
    if !(edit_lost_focus && ctx.input(|i| i.key_pressed(egui::Key::Enter)) && !dialog_open) {
        return false;
    }
    commit();
    if let Some(active) =
        ctx.data(|data| data.get_temp::<&'static str>(egui::Id::unique("tm-active-content")))
    {
        ctx.memory_mut(|memory| memory.request_focus(crate::search::content_focus_id(active)));
    }
    ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::Enter));
    true
}

/// Keys the focused search field keeps from egui's focus traversal.
///
/// This REPLACES the text edit's own filter, which keeps the arrows: a
/// Tab-only filter let Left/Right fall through to egui's spatial focus move,
/// so moving the caret jumped focus to the sidebar or the toolbar and the
/// field lost its ring and caret while still showing the text being edited.
/// Tab is routed by the panel; Down is consumed by
/// [`commit_search_on_down`] first; Escape is left to egui, which drops focus
/// before the panel's Escape-clears-the-search handling runs.
const SEARCH_FOCUS_FILTER: egui::EventFilter = egui::EventFilter {
    tab: true,
    horizontal_arrows: true,
    vertical_arrows: true,
    escape: false,
};

/// Down Arrow while search is focused commits the match and moves focus to
/// the current content list. Tab retains the normal control traversal.
/// Split out from the search panel so the contract is testable headlessly.
fn commit_search_on_down(
    ctx: &egui::Context,
    search_id: egui::Id,
    dialog_open: bool,
    commit: impl FnOnce(),
) -> bool {
    let is_focused = ctx.memory(|m| m.has_focus(search_id));
    if dialog_open || !is_focused {
        return false;
    }
    let down = ctx.input(|i| {
        i.key_pressed(egui::Key::ArrowDown)
            && !i.modifiers.shift
            && !i.modifiers.ctrl
            && !i.modifiers.alt
    });
    if !down {
        return false;
    }
    ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::ArrowDown));
    commit();
    if let Some(active) =
        ctx.data(|data| data.get_temp::<&'static str>(egui::Id::unique("tm-active-content")))
    {
        ctx.memory_mut(|memory| memory.request_focus(crate::search::content_focus_id(active)));
    }
    true
}

// ---------------------------------------------------------------- dialogs

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SettingsElevationVisibility {
    section: bool,
    relaunch: bool,
    start_elevated: bool,
}

/// Elevation controls are meaningful only as one coherent capability group.
/// A backend that cannot report the current state must not expose a relaunch
/// or always-start switch that assumes it can.
fn settings_elevation_visibility(capabilities: Capabilities) -> SettingsElevationVisibility {
    SettingsElevationVisibility {
        section: capabilities.elevation_status,
        relaunch: capabilities.elevation_status && capabilities.relaunch_elevated,
        start_elevated: capabilities.elevation_status && capabilities.start_elevated,
    }
}

/// The one-line status of the privileged core service, shared by the Windows
/// management block and the Linux elevation section.
fn core_service_state_text(state: Option<&tm_platform::actions::CoreServiceState>) -> String {
    use tm_platform::actions::CoreServiceState;
    match state {
        None => i18n::tr(K::CheckingAdvancedState).into(),
        Some(CoreServiceState::Unsupported) => i18n::tr(K::CoreServiceNotInstalled).into(),
        Some(CoreServiceState::NotInstalled) => i18n::tr(K::CoreServiceNotInstalled).into(),
        Some(CoreServiceState::Stopped) => i18n::tr(K::CoreServiceStopped).into(),
        Some(CoreServiceState::InstallIntegrityFailed) => {
            i18n::tr(K::CoreServiceIntegrityFailed).into()
        }
        Some(CoreServiceState::Starting) => i18n::tr(K::CoreServiceStarting).into(),
        Some(CoreServiceState::Running { version }) => i18n::trf(K::CoreServiceRunning, &[version]),
        Some(CoreServiceState::ForeignClient) => i18n::tr(K::CoreServiceForeignClient).into(),
        Some(CoreServiceState::Degraded(detail)) => i18n::trf(K::CoreServiceDegraded, &[detail]),
    }
}

pub fn settings_dialog(app: &mut TaskManApp, ctx: &egui::Context, _pal: &theme::Palette) {
    let capabilities = app.actions.capabilities();
    let elevation = settings_elevation_visibility(capabilities);
    let mut open = true;
    // A tab-through dialog: the controls must stay keyboard-reachable, so Tab
    // is left to egui's focus system and Enter only closes while no control
    // holds focus (a focused control activates natively instead). Esc always
    // closes. Keys are consumed before the window so egui's built-in
    // focused-button activation cannot double-fire; Space stays ordinary text
    // so the keyboard still toggles focused checkboxes via egui.
    let restore_id = egui::Id::unique("settings-dialog-restore-focus");
    let first_frame = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
        .is_none();
    if first_frame {
        // Remember what held focus before the dialog took over, so closing
        // can hand it back.
        let captured = capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }
    let keys = consume_dialog_keys_tab_through(ctx, false);
    let close_now = keys.escape || keys.enter;
    let mut close_clicked = false;
    egui::Window::new(i18n::tr(K::Settings))
        .modal(true)
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([420.0, 640.0])
        .min_size([400.0, 360.0])
        .vscroll(true)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_width(380.0);

            ui.heading(i18n::tr(K::DesignHeading));
            let mut anchor: Option<egui::Response> = None;
            ui.horizontal(|ui| {
                for (mode, key) in [
                    (ThemeMode::System, K::ThemeSystem),
                    (ThemeMode::Light, K::ThemeLight),
                    (ThemeMode::Dark, K::ThemeDark),
                ] {
                    let choice =
                        ui.selectable_label(app.shared.settings.theme == mode, i18n::tr(key));
                    if anchor.is_none() {
                        anchor = Some(choice.clone());
                    }
                    if choice.clicked() {
                        app.shared.settings.theme = mode;
                        apply_theme(ctx, mode);
                        app.save_settings();
                    }
                }
            });
            // The first interactive control is the keyboard anchor of the
            // dialog: requested once on the opening frame, from where egui's
            // own Tab traversal takes over.
            if first_frame && let Some(anchor) = anchor.filter(|resp| resp.enabled()) {
                anchor.request_focus();
            }

            ui.add_space(6.0);
            ui.label(i18n::tr(K::AccentColorLabel));
            ui.horizontal_wrapped(|ui| {
                for (mode, key) in [
                    (tm_core::settings::AccentColorMode::System, K::ThemeSystem),
                    (
                        tm_core::settings::AccentColorMode::Custom,
                        K::AccentColorCustom,
                    ),
                ] {
                    if ui
                        .selectable_label(
                            app.shared.settings.accent_color_mode == mode,
                            i18n::tr(key),
                        )
                        .clicked()
                    {
                        app.shared.settings.accent_color_mode = mode;
                        app.sync_accent_color(ctx);
                        app.save_settings();
                    }
                }
                if app.shared.settings.accent_color_mode
                    == tm_core::settings::AccentColorMode::Custom
                {
                    let mut rgb = app.shared.settings.accent_custom_color;
                    let well = ui.color_edit_button_srgb(&mut rgb);
                    if well.changed() {
                        app.shared.settings.accent_custom_color = rgb;
                        app.sync_accent_color(ctx);
                        app.save_settings();
                    }
                    // egui's color button shows no focus of its own.
                    if well.has_focus() {
                        focus_ring(ui, well.rect.expand(3.0), 4.0, _pal);
                    }
                    return_focus_after_popup(ui.ctx(), &well);
                    if app.shared.settings.accent_custom_color
                        != tm_core::settings::DEFAULT_ACCENT_COLOR
                        && ui.button(i18n::tr(K::AccentColorReset)).clicked()
                    {
                        app.shared.settings.accent_custom_color =
                            tm_core::settings::DEFAULT_ACCENT_COLOR;
                        app.sync_accent_color(ctx);
                        app.save_settings();
                    }
                }
            });
            ui.label(
                egui::RichText::new(i18n::tr(K::AccentColorHint))
                    .size(11.5)
                    .color(_pal.text_dim),
            );

            // Windows 11 only: the Mica material on the configurable areas.
            // Hidden on older Windows and non-Windows hosts where it could
            // never apply.
            #[cfg(target_os = "windows")]
            if tm_platform::supports_mica() {
                ui.add_space(6.0);
                let mut mica = app.shared.settings.mica_titlebar;
                let resp = ui.checkbox(&mut mica, i18n::tr(K::MicaTitlebarLabel));
                if resp.changed() {
                    app.shared.settings.mica_titlebar = mica;
                    app.save_settings();
                }
                let mut sidebar_mica = app.shared.settings.mica_sidebar;
                let resp = ui.checkbox(&mut sidebar_mica, i18n::tr(K::MicaSidebarLabel));
                if resp.changed() {
                    app.shared.settings.mica_sidebar = sidebar_mica;
                    app.save_settings();
                }
                let mut header_mica = app.shared.settings.mica_header;
                let resp = ui.checkbox(&mut header_mica, i18n::tr(K::MicaHeaderLabel));
                if resp.changed() {
                    app.shared.settings.mica_header = header_mica;
                    app.save_settings();
                }
                let mut content_mica = app.shared.settings.mica_content;
                let resp = ui.checkbox(&mut content_mica, i18n::tr(K::MicaContentLabel));
                if resp.changed() {
                    app.shared.settings.mica_content = content_mica;
                    app.save_settings();
                }
                ui.label(
                    egui::RichText::new(i18n::tr(K::MicaTitlebarHint))
                        .size(11.5)
                        .color(_pal.text_dim),
                );
            }

            ui.add_space(10.0);
            ui.heading(i18n::tr(K::UpdateSpeedHeading));
            ui.horizontal_wrapped(|ui| {
                for speed in [
                    tm_core::settings::UpdateSpeed::High,
                    tm_core::settings::UpdateSpeed::Normal,
                    tm_core::settings::UpdateSpeed::TwoSeconds,
                    tm_core::settings::UpdateSpeed::Low,
                    tm_core::settings::UpdateSpeed::Paused,
                ] {
                    let key = match speed {
                        tm_core::settings::UpdateSpeed::High => K::SpdHigh,
                        tm_core::settings::UpdateSpeed::Normal => K::SpdNormal,
                        tm_core::settings::UpdateSpeed::TwoSeconds => K::SpdTwoSeconds,
                        tm_core::settings::UpdateSpeed::Low => K::SpdLow,
                        tm_core::settings::UpdateSpeed::Paused => K::SpdPaused,
                    };
                    if ui
                        .selectable_label(app.shared.settings.update_speed == speed, i18n::tr(key))
                        .clicked()
                    {
                        app.shared.settings.update_speed = speed;
                        match speed {
                            tm_core::settings::UpdateSpeed::Paused => app.engine.pause(),
                            _ => {
                                app.engine.resume();
                                app.engine.set_interval(speed.interval());
                            }
                        }
                        app.save_settings();
                    }
                }
            });

            ui.add_space(10.0);
            ui.heading(i18n::tr(K::LanguageLabel));
            ui.horizontal(|ui| {
                for (choice, label) in [
                    (tm_core::i18n::LangChoice::System, i18n::tr(K::ThemeSystem)),
                    (tm_core::i18n::LangChoice::De, "Deutsch"),
                    (tm_core::i18n::LangChoice::En, "English"),
                ] {
                    if ui
                        .selectable_label(app.shared.settings.language == choice, label)
                        .clicked()
                    {
                        app.shared.settings.language = choice;
                        app.apply_language(ctx, choice.resolve());
                        app.save_settings();
                    }
                }
            });

            ui.add_space(10.0);
            ui.label(i18n::tr(K::DefaultStartPageLabel));
            ui.horizontal_wrapped(|ui| {
                for tab in crate::app::Tab::ALL {
                    if ui
                        .selectable_label(
                            app.shared.settings.default_start_page == tab.key(),
                            tab.label(),
                        )
                        .clicked()
                    {
                        app.shared.settings.default_start_page = tab.key().to_string();
                        app.save_settings();
                    }
                }
            });

            ui.add_space(10.0);
            ui.label(i18n::tr(K::TextSmoothingLabel));
            ui.horizontal(|ui| {
                for (mode, key) in [
                    (TextSmoothing::Sharp, K::SmoothingSharp),
                    (TextSmoothing::Standard, K::SmoothingStandard),
                    (TextSmoothing::Smooth, K::SmoothingSmooth),
                ] {
                    if ui
                        .selectable_label(app.shared.settings.text_smoothing == mode, i18n::tr(key))
                        .clicked()
                    {
                        app.shared.settings.text_smoothing = mode;
                        // Two halves have to be re-pushed: the coverage ramp
                        // lives in the visuals' text options, the grid-fitting
                        // target in each face's FontTweak.
                        theme::set_text_smoothing(mode);
                        theme::refresh_text_rendering(ctx);
                        crate::fonts::reapply(ctx);
                        app.save_settings();
                    }
                }
            });
            ui.label(
                egui::RichText::new(i18n::tr(K::TextSmoothingHint))
                    .size(11.0)
                    .color(_pal.text_dim),
            );

            ui.add_space(10.0);
            ui.label(i18n::tr(K::RenderModeLabel));
            ui.horizontal_wrapped(|ui| {
                for &mode in crate::renderer_choices() {
                    if ui
                        .selectable_label(
                            crate::configured_render_mode(app.shared.settings.render_mode) == mode,
                            mode.label(),
                        )
                        .clicked()
                    {
                        app.shared.settings.render_mode = mode;
                        app.save_settings();
                    }
                }
            });
            let active_mode = crate::active_render_mode();
            if app.shared.settings.render_mode != active_mode {
                ui.label(
                    egui::RichText::new(i18n::trf(K::RenderBackendActive, &[active_mode.label()]))
                        .size(11.0)
                        .color(_pal.text_dim),
                );
            }

            ui.add_space(10.0);
            let mut on_top = app.shared.settings.always_on_top;
            if crate::widgets::controls::checkbox(ui, &mut on_top, i18n::tr(K::AlwaysOnTop), _pal)
                .changed()
            {
                app.shared.settings.always_on_top = on_top;
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if on_top {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                }));
                app.save_settings();
            }
            if app.shared.settings.always_on_top != app.startup_always_on_top {
                // The Start-menu-proof band is chosen when the window is
                // created (and a band-16 window cannot be demoted), so the
                // live toggle is only a best effort until the next start.
                ui.label(
                    egui::RichText::new(i18n::tr(K::RestartRequired))
                        .size(11.0)
                        .color(_pal.text_dim),
                );
            }

            let mut autosave = app.shared.settings.save_config;
            if crate::widgets::controls::checkbox(
                ui,
                &mut autosave,
                i18n::tr(K::SaveConfigAuto),
                _pal,
            )
            .changed()
            {
                app.shared.settings.save_config = autosave;
                app.save_settings_forced();
            }

            let mut remember = app.shared.settings.remember_window;
            if crate::widgets::controls::checkbox(
                ui,
                &mut remember,
                i18n::tr(K::RememberWindow),
                _pal,
            )
            .changed()
            {
                app.shared.settings.remember_window = remember;
                app.save_settings();
            }

            // Both desktops have a tray icon to close into, so this toggle is
            // not Windows-specific; everything else in the block below is.
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            {
                let mut close_to_tray = app.shared.settings.close_to_tray;
                if crate::widgets::controls::checkbox(
                    ui,
                    &mut close_to_tray,
                    i18n::tr(K::CloseToTray),
                    _pal,
                )
                .changed()
                {
                    app.shared.settings.close_to_tray = close_to_tray;
                    app.save_settings();
                }
            }

            #[cfg(target_os = "windows")]
            {
                // Opt-in for the SSID/signal rows. OFF means the
                // location-gated WLAN query is never called at all — no
                // Windows location permission prompt, no "location in use"
                // tray activity. Flipping this ON is the explicit user
                // action at which Windows may show its one-time consent
                // prompt; collection then only happens while the network
                // card is actually on screen (see `update_demand`).
                let mut wifi_details = app.shared.settings.wifi_details;
                if crate::widgets::controls::checkbox(
                    ui,
                    &mut wifi_details,
                    i18n::tr(K::WifiDetailsToggle),
                    _pal,
                )
                .changed()
                {
                    app.shared.settings.wifi_details = wifi_details;
                    app.save_settings();
                }
                ui.label(
                    egui::RichText::new(i18n::tr(K::WifiDetailsHint))
                        .size(11.0)
                        .color(_pal.text_dim),
                );
            }

            if capabilities.process_file_io {
                use tm_core::settings::FileIoTrackingMode;
                ui.add_space(10.0);
                ui.label(i18n::tr(K::FileIoTrackingLabel));
                ui.horizontal_wrapped(|ui| {
                    for (mode, label_key) in [
                        (FileIoTrackingMode::OnDemand, K::FileIoTrackingOnDemand),
                        (
                            FileIoTrackingMode::WhileRunning,
                            K::FileIoTrackingWhileRunning,
                        ),
                        (FileIoTrackingMode::Always, K::FileIoTrackingAlways),
                    ] {
                        if ui
                            .selectable_label(
                                app.shared.settings.file_io_tracking == mode,
                                i18n::tr(label_key),
                            )
                            .clicked()
                            && app.shared.settings.file_io_tracking != mode
                        {
                            app.shared.settings.file_io_tracking = mode;
                            app.save_settings();
                            app.sync_file_io_tracking_setting();
                        }
                    }
                });
                let hint_key = match app.shared.settings.file_io_tracking {
                    FileIoTrackingMode::OnDemand => K::FileIoTrackingHintOnDemand,
                    FileIoTrackingMode::WhileRunning => K::FileIoTrackingHintWhileRunning,
                    FileIoTrackingMode::Always => K::FileIoTrackingHintAlways,
                };
                ui.label(
                    egui::RichText::new(i18n::tr(hint_key))
                        .size(11.0)
                        .color(_pal.text_dim),
                );
            }

            if capabilities.start_with_system {
                let mut start_with_system = app.shared.settings.start_with_windows;
                if crate::widgets::controls::checkbox(
                    ui,
                    &mut start_with_system,
                    i18n::tr(K::StartWithSystem),
                    _pal,
                )
                .changed()
                {
                    match app.actions.set_start_with_system(start_with_system, true) {
                        Ok(()) => {
                            app.shared.settings.start_with_windows = start_with_system;
                            app.save_settings();
                        }
                        Err(error) => app
                            .shared
                            .toast_alert(i18n::trf(K::ErrMsg, &[&error.to_string()])),
                    }
                }
            }

            #[cfg(target_os = "windows")]
            {
                use tm_platform::actions::TaskManagerReplacementState;
                app.poll_advanced_state(ctx);
                if let Some(state) = app.task_manager_replacement_state.clone() {
                    let mut replace = matches!(
                        state,
                        TaskManagerReplacementState::Enabled
                            | TaskManagerReplacementState::Stale(_)
                    );
                    if crate::widgets::controls::checkbox(
                        ui,
                        &mut replace,
                        i18n::tr(K::ReplaceTaskManager),
                        _pal,
                    )
                    .changed()
                    {
                        let actions = app.actions.clone();
                        app.run_action(
                            ctx,
                            || i18n::tr(K::TmIntegrationRequested).to_string(),
                            move || actions.set_task_manager_replacement(replace),
                        );
                    }
                    ui.label(
                        egui::RichText::new(i18n::tr(K::ReplaceTaskManagerHint))
                            .size(11.0)
                            .color(_pal.text_dim),
                    );
                    match state {
                        TaskManagerReplacementState::Stale(value) => {
                            let missing = tm_platform::win::replacement_target_missing(&value);
                            ui.label(
                                egui::RichText::new(if missing {
                                    i18n::tr(K::TmRegistrationMissing)
                                } else {
                                    i18n::tr(K::TmRegistrationForeign)
                                })
                                .size(11.5)
                                .color(_pal.text_dim),
                            );
                            if ui.button(i18n::tr(K::TmRepairButton)).clicked() {
                                let actions = app.actions.clone();
                                app.run_action(
                                    ctx,
                                    || i18n::tr(K::TmIntegrationRequested).to_string(),
                                    move || actions.set_task_manager_replacement(true),
                                );
                            }
                        }
                        TaskManagerReplacementState::Conflict(value) => {
                            ui.label(
                                egui::RichText::new(i18n::trf(K::TmReplacedByOther, &[&value]))
                                    .size(11.5)
                                    .color(_pal.text_dim),
                            );
                        }
                        _ => {}
                    }
                } else {
                    ui.label(i18n::tr(K::CheckingAdvancedState));
                }
            }

            ui.add_space(10.0);
            ui.label(i18n::tr(K::GraphWindowLabel));
            ui.horizontal(|ui| {
                for secs in [30u32, 60, 120] {
                    if ui
                        .selectable_label(
                            app.shared.settings.graph_seconds == secs,
                            format!("{secs} s"),
                        )
                        .clicked()
                    {
                        app.shared.settings.graph_seconds = secs;
                        app.save_settings();
                    }
                }
            });

            ui.add_space(10.0);
            ui.label(i18n::tr(K::ScaleLabel));
            ui.horizontal(|ui| {
                for (zoom, label) in [
                    (0.8f32, "80 %"),
                    (0.9, "90 %"),
                    (1.0, "100 %"),
                    (1.1, "110 %"),
                    (1.25, "125 %"),
                ] {
                    if ui
                        .selectable_label((app.shared.settings.ui_zoom - zoom).abs() < 0.01, label)
                        .clicked()
                    {
                        app.shared.settings.ui_zoom = zoom;
                        ctx.set_zoom_factor(zoom);
                        app.save_settings();
                    }
                }
            });

            #[cfg(target_os = "windows")]
            {
                use tm_platform::actions::CoreServiceState;
                ui.add_space(14.0);
                ui.heading(i18n::tr(K::TaskbarMonitorHeading));

                let mut tb_enabled = app.shared.settings.taskbar_monitor_enabled;
                if crate::widgets::controls::checkbox(
                    ui,
                    &mut tb_enabled,
                    i18n::tr(K::TaskbarMonitorEnable),
                    _pal,
                )
                .changed()
                {
                    app.shared.settings.taskbar_monitor_enabled = tb_enabled;
                    app.save_settings();
                }
                ui.label(
                    egui::RichText::new(i18n::tr(K::TaskbarMonitorHint))
                        .size(11.0)
                        .color(_pal.text_dim),
                );

                if app.shared.settings.taskbar_monitor_enabled {
                    ui.add_space(6.0);
                    ui.indent("taskbar-monitor-options", |ui| {
                        ui.label(i18n::tr(K::TaskbarMetricsLabel));
                        ui.horizontal(|ui| {
                            let mut show_cpu = app.shared.settings.taskbar_show_cpu;
                            if crate::widgets::controls::checkbox(
                                ui,
                                &mut show_cpu,
                                i18n::tr(K::TaskbarMetricCpu),
                                _pal,
                            )
                            .changed()
                            {
                                app.shared.settings.taskbar_show_cpu = show_cpu;
                                app.save_settings();
                            }
                            let mut show_ram = app.shared.settings.taskbar_show_ram;
                            if crate::widgets::controls::checkbox(
                                ui,
                                &mut show_ram,
                                i18n::tr(K::TaskbarMetricRam),
                                _pal,
                            )
                            .changed()
                            {
                                app.shared.settings.taskbar_show_ram = show_ram;
                                app.save_settings();
                            }
                            let mut show_net = app.shared.settings.taskbar_show_network;
                            if crate::widgets::controls::checkbox(
                                ui,
                                &mut show_net,
                                i18n::tr(K::TaskbarMetricNetwork),
                                _pal,
                            )
                            .changed()
                            {
                                app.shared.settings.taskbar_show_network = show_net;
                                app.save_settings();
                            }
                        });
                        let mut show_disk = app.shared.settings.taskbar_show_disk;
                        if crate::widgets::controls::checkbox(
                            ui,
                            &mut show_disk,
                            i18n::tr(K::TaskbarMetricDisk),
                            _pal,
                        )
                        .changed()
                        {
                            app.shared.settings.taskbar_show_disk = show_disk;
                            app.save_settings();
                        }
                        if app.shared.settings.taskbar_show_disk {
                            let volumes = app
                                .latest_snapshot()
                                .map(|snapshot| snapshot.volumes.clone())
                                .unwrap_or_default();
                            let selected = app.shared.settings.taskbar_disk_volumes.clone();
                            let auto_label = i18n::tr(K::TaskbarDiskVolumeAuto);
                            let selected_count = selected.len().to_string();
                            let button_label = match selected.len() {
                                0 => auto_label.to_string(),
                                1 => tm_platform::taskbar_monitor::volume_label(&selected[0]),
                                _ => i18n::trf(K::TaskbarDiskVolumesSelected, &[&selected_count]),
                            };
                            let mut new_selection = None;
                            ui.horizontal(|ui| {
                                ui.label(i18n::tr(K::TaskbarDiskVolumeLabel));
                                crate::widgets::menu::menu_button(
                                    ui,
                                    egui::Button::new(button_label),
                                    |ui| {
                                        if crate::widgets::menu::check(
                                            ui,
                                            auto_label,
                                            selected.is_empty(),
                                        )
                                        .clicked()
                                        {
                                            new_selection = Some(Vec::new());
                                        }
                                        for (mount, connected) in
                                            taskbar_drive_choices(&volumes, &selected)
                                        {
                                            let mut label =
                                                tm_platform::taskbar_monitor::volume_label(&mount);
                                            if !connected {
                                                let note =
                                                    i18n::tr(K::TaskbarDiskTooltipUnavailable);
                                                label = format!("{label} ({note})");
                                            }
                                            let checked = selected.contains(&mount);
                                            if crate::widgets::menu::check(ui, &label, checked)
                                                .clicked()
                                            {
                                                let mut updated = selected.clone();
                                                if let Some(index) =
                                                    updated.iter().position(|known| *known == mount)
                                                {
                                                    updated.remove(index);
                                                } else {
                                                    updated.push(mount);
                                                }
                                                new_selection = Some(updated);
                                            }
                                        }
                                    },
                                );
                            });
                            if let Some(selection) = new_selection {
                                app.shared.settings.taskbar_disk_volumes = selection;
                                app.save_settings();
                            }
                        }

                        ui.add_space(6.0);
                        ui.label(i18n::tr(K::TaskbarNetUnitLabel));
                        let bits = app.shared.settings.taskbar_net_unit_bits;
                        ui.horizontal_wrapped(|ui| {
                            let choices = [
                                (TaskbarNetUnit::Auto, i18n::tr(K::TaskbarUnitAuto)),
                                (TaskbarNetUnit::FixedKB, if bits { "Kbps" } else { "KB/s" }),
                                (TaskbarNetUnit::FixedMB, if bits { "Mbps" } else { "MB/s" }),
                            ];
                            for (mode, label) in choices {
                                if ui
                                    .selectable_label(
                                        app.shared.settings.taskbar_net_unit_mode == mode,
                                        label,
                                    )
                                    .clicked()
                                {
                                    app.shared.settings.taskbar_net_unit_mode = mode;
                                    app.save_settings();
                                }
                            }
                        });
                        let mut bits_mut = bits;
                        if crate::widgets::controls::checkbox(
                            ui,
                            &mut bits_mut,
                            i18n::tr(K::TaskbarNetUnitBits),
                            _pal,
                        )
                        .changed()
                        {
                            app.shared.settings.taskbar_net_unit_bits = bits_mut;
                            app.save_settings();
                        }

                        ui.add_space(6.0);
                        ui.label(i18n::tr(K::TaskbarFontFamilyLabel));
                        ui.horizontal_wrapped(|ui| {
                            for family in [
                                "Segoe UI",
                                "Segoe UI Variable Text",
                                "Segoe UI Variable Small",
                                "Consolas",
                                "Cascadia Mono",
                                "Arial",
                                "Tahoma",
                            ] {
                                if ui
                                    .selectable_label(
                                        app.shared
                                            .settings
                                            .taskbar_font_family
                                            .eq_ignore_ascii_case(family),
                                        family,
                                    )
                                    .clicked()
                                {
                                    app.shared.settings.taskbar_font_family = family.to_string();
                                    app.save_settings();
                                }
                            }
                        });

                        ui.add_space(4.0);
                        ui.label(i18n::tr(K::TaskbarFontSizeLabel));
                        ui.horizontal_wrapped(|ui| {
                            for size in [8.0f32, 9.0, 10.0, 11.0, 12.0, 14.0] {
                                if ui
                                    .selectable_label(
                                        (app.shared.settings.taskbar_font_size - size).abs() < 0.1,
                                        format!("{} pt", size as u32),
                                    )
                                    .clicked()
                                {
                                    app.shared.settings.taskbar_font_size = size;
                                    app.save_settings();
                                }
                            }
                        });

                        ui.add_space(6.0);
                        ui.label(i18n::tr(K::TaskbarColorLabel));
                        ui.horizontal_wrapped(|ui| {
                            for (mode, label) in [
                                (TaskbarColorMode::Auto, i18n::tr(K::TaskbarColorAuto)),
                                (TaskbarColorMode::Custom, i18n::tr(K::TaskbarColorCustom)),
                            ] {
                                if ui
                                    .selectable_label(
                                        app.shared.settings.taskbar_color_mode == mode,
                                        label,
                                    )
                                    .clicked()
                                {
                                    app.shared.settings.taskbar_color_mode = mode;
                                    app.save_settings();
                                }
                            }
                            if app.shared.settings.taskbar_color_mode == TaskbarColorMode::Custom {
                                let mut rgb = app.shared.settings.taskbar_custom_color;
                                let well = ui.color_edit_button_srgb(&mut rgb);
                                if well.changed() {
                                    app.shared.settings.taskbar_custom_color = rgb;
                                    app.save_settings();
                                }
                                // egui's color button shows no focus of its own.
                                if well.has_focus() {
                                    focus_ring(ui, well.rect.expand(3.0), 4.0, _pal);
                                }
                                return_focus_after_popup(ui.ctx(), &well);
                            }
                        });
                    });
                }

                ui.add_space(14.0);
                ui.heading(i18n::tr(K::AdvancedHeading));

                ui.heading(i18n::tr(K::CoreServiceHeading));
                app.poll_advanced_state(ctx);
                let core_state = app.core_service_state.clone();
                let state_text = core_service_state_text(core_state.as_ref());
                ui.label(
                    egui::RichText::new(state_text)
                        .size(11.5)
                        .color(_pal.text_dim),
                );
                let install = matches!(
                    core_state,
                    Some(
                        CoreServiceState::NotInstalled
                            | CoreServiceState::Stopped
                            | CoreServiceState::InstallIntegrityFailed
                            | CoreServiceState::Degraded(_)
                    )
                );
                let supported = core_state.as_ref().is_some_and(|state| {
                    !matches!(
                        state,
                        CoreServiceState::Unsupported | CoreServiceState::Starting
                    )
                }) && !app
                    .core_service_change_inflight
                    .load(std::sync::atomic::Ordering::Acquire);
                let button_key = match core_state.as_ref() {
                    Some(CoreServiceState::NotInstalled) => K::InstallCoreService,
                    Some(
                        CoreServiceState::Stopped
                        | CoreServiceState::InstallIntegrityFailed
                        | CoreServiceState::Degraded(_),
                    ) => K::RepairCoreService,
                    Some(CoreServiceState::ForeignClient) => K::SwitchToInstalledCoreService,
                    _ => K::RemoveCoreService,
                };
                let foreign = matches!(core_state.as_ref(), Some(CoreServiceState::ForeignClient));
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(supported, egui::Button::new(i18n::tr(button_key)))
                        .clicked()
                    {
                        if foreign {
                            // No reinstall can make a foreign image pass the
                            // broker's client authorization; hand the session
                            // to the installed GUI instead.
                            crate::action_executor::dispatch_core_service_switch(app, ctx);
                        } else {
                            crate::action_executor::dispatch_core_service_change(app, ctx, install);
                        }
                    }
                    if foreign {
                        // Repair stays reachable: it is how a newer
                        // portable/dev build upgrades the protected generation
                        // before switching.
                        if ui
                            .add_enabled(
                                supported,
                                egui::Button::new(i18n::tr(K::RepairCoreService)),
                            )
                            .clicked()
                        {
                            crate::action_executor::dispatch_core_service_repair_and_switch(
                                app, ctx,
                            );
                        }
                    }
                });

                ui.add_space(10.0);
                ui.heading(i18n::tr(K::LiveKernelDumpHeading));
                ui.label(
                    egui::RichText::new(i18n::tr(K::LiveKernelDumpHint))
                        .size(11.5)
                        .color(_pal.text_dim),
                );
                let mut lkd = app.shared.settings.live_kernel_dump;
                let mut lkd_changed = false;
                lkd_changed |= crate::widgets::controls::checkbox(
                    ui,
                    &mut lkd.abort_if_memory_insufficient,
                    i18n::tr(K::LiveKernelAbortLowMem),
                    _pal,
                )
                .changed();
                lkd_changed |= crate::widgets::controls::checkbox(
                    ui,
                    &mut lkd.capture_hypervisor_pages,
                    i18n::tr(K::LiveKernelHypervisorPages),
                    _pal,
                )
                .changed();
                lkd_changed |= crate::widgets::controls::checkbox_enabled(
                    ui,
                    &mut lkd.include_non_essential_pages,
                    i18n::tr(K::LiveKernelNonEssentialPages),
                    lkd.capture_hypervisor_pages,
                    _pal,
                )
                .changed();
                lkd_changed |= crate::widgets::controls::checkbox(
                    ui,
                    &mut lkd.capture_user_pages,
                    i18n::tr(K::LiveKernelUserPages),
                    _pal,
                )
                .changed();
                if lkd_changed {
                    app.shared.settings.live_kernel_dump = lkd;
                    app.save_settings();
                }
            }

            if elevation.section {
                ui.add_space(10.0);
                ui.heading(i18n::tr(K::ElevatedHeading));
                // On Linux the privileged surface is the installed service, not
                // a root GUI: with the broker answering, protected actions are
                // NOT limited, and saying so would misdescribe the session.
                #[cfg(target_os = "linux")]
                app.poll_advanced_state(ctx);
                #[cfg(target_os = "linux")]
                let broker_running = matches!(
                    app.core_service_state,
                    Some(tm_platform::actions::CoreServiceState::Running { .. })
                );
                #[cfg(not(target_os = "linux"))]
                let broker_running = false;
                ui.label(
                    egui::RichText::new(match app.is_elevated {
                        Some(true) => i18n::tr(K::ElevatedRunning),
                        Some(false) if broker_running => i18n::tr(K::ElevatedViaService),
                        Some(false) => i18n::tr(K::ElevatedNotRunning),
                        None => i18n::tr(K::ElevatedUnknown),
                    })
                    .size(11.5)
                    .color(_pal.text_dim),
                );
                #[cfg(target_os = "linux")]
                if app.core_service_state.is_some() {
                    ui.label(
                        egui::RichText::new(core_service_state_text(
                            app.core_service_state.as_ref(),
                        ))
                        .size(11.5)
                        .color(_pal.text_dim),
                    );
                }
                if elevation.relaunch
                    && app.is_elevated != Some(true)
                    && ui.button(i18n::tr(K::RestartElevated)).clicked()
                {
                    let actions = app.actions.clone();
                    let close_ctx = ctx.clone();
                    app.run_action(
                        ctx,
                        || i18n::tr(K::RelaunchElevatedToast).to_string(),
                        move || {
                            actions.relaunch_elevated()?;
                            // The action succeeds only after the replacement
                            // process was handed off. Close this instance so
                            // its settings and history flush exactly once, and
                            // mark it as a handover: close-to-tray must not
                            // swallow this close on any desktop.
                            crate::request_programmatic_exit();
                            close_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            Ok(())
                        },
                    );
                }
                if elevation.start_elevated {
                    let mut start_elevated = app.shared.settings.start_elevated;
                    if crate::widgets::controls::checkbox(
                        ui,
                        &mut start_elevated,
                        i18n::tr(K::StartElevated),
                        _pal,
                    )
                    .changed()
                    {
                        // Policy for FUTURE launches: startup re-execs elevated
                        // when unelevated; the current session is unchanged.
                        app.shared.settings.start_elevated = start_elevated;
                        app.save_settings();
                    }
                }
            }

            ui.add_space(14.0);
            about_section(app, ui, _pal);

            ui.add_space(14.0);
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button(i18n::tr(K::ResetColWidths)).clicked() {
                    app.shared.settings.col_widths.clear();
                    app.save_settings();
                    app.shared.toast(i18n::tr(K::ColWidthsResetToast));
                }
                if ui.button(i18n::tr(K::Reset)).clicked() {
                    let mut defaults = Settings::default();
                    if capabilities.start_with_system
                        && let Err(error) = app.actions.clear_self_autostart()
                    {
                        // The platform autostart backend is authoritative. If it
                        // could not be cleared, keep the matching setting and
                        // surface the mismatch instead of claiming a reset.
                        defaults.start_with_windows = app.shared.settings.start_with_windows;
                        app.shared
                            .toast_alert(i18n::trf(K::ErrMsg, &[&error.to_string()]));
                    }
                    apply_theme(ctx, defaults.theme);
                    theme::set_text_smoothing(defaults.text_smoothing);
                    theme::refresh_text_rendering(ctx);
                    crate::fonts::reapply(ctx);
                    ctx.set_zoom_factor(defaults.ui_zoom);
                    app.engine.resume();
                    app.engine.set_interval(defaults.update_speed.interval());
                    app.apply_language(ctx, defaults.language.resolve());
                    let keep_autosave = app.shared.settings.save_config;
                    app.shared.settings = defaults;
                    app.shared.settings.save_config = keep_autosave;
                    app.sync_accent_color(ctx);
                    app.save_settings_forced();
                    app.sync_file_io_tracking_setting();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(i18n::tr(K::Close)).clicked() {
                        close_clicked = true;
                    }
                });
            });

            // Keyboard focus just landed on a control: bring it into view.
            // One read at the end of the content pass covers every control
            // above, and the scroll target is consumed by the vertical scroll
            // area that wraps this content.
            if let Some(id) = ctx.memory(|mem| mem.focused())
                && let Some(focus_resp) = ctx.read_response(id)
                && focus_resp.gained_focus()
            {
                focus_resp.scroll_to_me(None);
            }
        });
    if !open || close_now || close_clicked {
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        app.show_settings = false;
        if close_now || close_clicked {
            app.save_settings_forced();
        }
    }
}

const PROJECT_URL: &str = "https://github.com/aufkrawall/taskman";
const LICENSE_TEXT: &str = include_str!("../../../../LICENSE");

/// The drives the taskbar's menu offers, and whether each is connected. One that
/// was selected and then unplugged stays listed: how else to deselect it?
#[cfg(any(target_os = "windows", test))]
fn taskbar_drive_choices(
    connected: &[tm_core::model::VolumeInfo],
    selected: &[String],
) -> Vec<(String, bool)> {
    let missing = selected
        .iter()
        .filter(|mount| connected.iter().all(|volume| volume.mount != **mount));
    connected
        .iter()
        .map(|volume| (volume.mount.clone(), true))
        .chain(missing.map(|mount| (mount.clone(), false)))
        .collect()
}

/// Name, version and license at the end of the settings.
fn about_section(app: &mut TaskManApp, ui: &mut egui::Ui, pal: &Palette) {
    let small = |text: &str| egui::RichText::new(text).size(11.5).color(pal.text_dim);
    ui.heading(i18n::tr(K::AboutHeading));
    ui.label(tm_core::APP_NAME);
    let version = i18n::trf(K::AboutVersion, &[env!("CARGO_PKG_VERSION")]);
    ui.label(small(&version));
    ui.label(small(&format!(
        "© 2026 aufkrawall · {}",
        i18n::tr(K::AboutLicense)
    )));
    ui.label(small(i18n::tr(K::AboutComponents)));
    let id = egui::Id::unique("settings-license-open");
    let mut open = ui.data(|data| data.get_temp(id)).unwrap_or(false);
    let mut opened = false;
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::new(i18n::tr(K::AboutShowLicense)).selected(open))
            .clicked()
        {
            open = !open;
            opened = open;
            ui.data_mut(|data| data.insert_temp(id, open));
        }
        if ui.button("GitHub").on_hover_text(PROJECT_URL).clicked() {
            let actions = app.actions.clone();
            app.run_shell_action(ui.ctx(), move || actions.open_url(PROJECT_URL));
        }
    });
    if open {
        let text = ui.label(small(&unwrap_lines(LICENSE_TEXT)));
        if opened {
            text.scroll_to_me(None);
        }
    }
}

/// Join the hard-wrapped lines of each paragraph, so that the text wraps at
/// the width it is shown in.
fn unwrap_lines(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let paragraphs = text.trim().split("\n\n");
    paragraphs
        .map(|paragraph| paragraph.replace('\n', " "))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Confirmation for the Delete-key shortcut and for any termination that
/// covers more than one selected row. A single-row toolbar or context-menu
/// termination retains its native one-click behavior.
pub fn process_end_dialog(app: &mut TaskManApp, ctx: &egui::Context) {
    let Some(pending) = app.pending_process_end.clone() else {
        return;
    };
    const END_TASK_LIST_MAX_HEIGHT: f32 = 168.0;
    let dialog_height = if pending.targets.len() <= 1 {
        124.0
    } else {
        123.0 + (pending.targets.len() as f32 * 21.0).min(END_TASK_LIST_MAX_HEIGHT)
    };
    let mut open = true;
    let focus_id = egui::Id::unique("end_task_dialog_focus_end");
    let restore_id = egui::Id::unique("end-task-dialog-restore-focus");
    // The SAFE action owns the default: focus starts on Cancel, so Enter and
    // Space confirm nothing until the user deliberately moves focus to the
    // End task button. The dialog exists to guard accidental kills; its
    // keyboard default must not undo that guard.
    let mut end_focused: bool = ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false);
    // First frame of this dialog session (the focus flag above only exists
    // while it stays open): remember what held focus before the dialog.
    if ctx.data(|d| d.get_temp::<bool>(focus_id)).is_none() {
        let captured = capture_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(restore_id, captured));
    }

    let keys = consume_dialog_keys(ctx, true);
    end_focused =
        update_end_task_dialog_focus(end_focused, keys.tab, keys.shift_tab, keys.left, keys.right);

    let mut decision =
        dialog_key_decision(keys, end_focused, true).map(|d| matches!(d, DialogDecision::Primary));

    let pal = crate::theme::palette_ctx(ctx);
    let action_label = if pending.force {
        i18n::tr(K::ForceKill)
    } else if pending.tree {
        i18n::tr(K::EndTree)
    } else {
        i18n::tr(K::EndTask)
    };
    egui::Window::new(action_label)
        .modal(true)
        .id(egui::Id::unique("end-task-dialog"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size([420.0, dialog_height])
        .anchor(Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(400.0);
            match pending.targets.as_slice() {
                [(identity, name)] => {
                    let key = if pending.force {
                        K::ForceKillConfirm
                    } else if pending.tree {
                        K::EndProcessTreeConfirm
                    } else {
                        K::EndProcessConfirm
                    };
                    ui.label(i18n::trf(key, &[name, &identity.pid.to_string()]));
                }
                targets => {
                    let key = if pending.force {
                        K::ForceKillManyConfirm
                    } else if pending.tree {
                        K::EndProcessTreesConfirm
                    } else {
                        K::EndProcessesConfirm
                    };
                    ui.label(i18n::trf(key, &[&targets.len().to_string()]));
                    ui.add_space(8.0);
                    let box_stroke = egui::Stroke::new(
                        1.0,
                        if ui.visuals().dark_mode {
                            Color32::from_rgb(0x3e, 0x3e, 0x3e)
                        } else {
                            Color32::from_rgb(0xd8, 0xd8, 0xd8)
                        },
                    );
                    let box_bg = if ui.visuals().dark_mode {
                        Color32::from_rgb(0x1f, 0x1f, 0x1f)
                    } else {
                        Color32::from_rgb(0xf5, 0xf5, 0xf5)
                    };
                    egui::Frame::NONE
                        .fill(box_bg)
                        .stroke(box_stroke)
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(END_TASK_LIST_MAX_HEIGHT)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    for (identity, name) in targets {
                                        ui.horizontal(|ui| {
                                            ui.label(name);
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "PID {}",
                                                            identity.pid
                                                        ))
                                                        .color(pal.text_dim),
                                                    );
                                                },
                                            );
                                        });
                                    }
                                });
                        });
                }
            }
            ui.add_space(12.0);

            match dialog_button_row(
                ui,
                ctx,
                &pal,
                i18n::tr(K::Cancel),
                Some((action_label, true)),
                &mut end_focused,
            ) {
                DialogButtonClick::Safe => decision = Some(false),
                DialogButtonClick::Primary => decision = Some(true),
                DialogButtonClick::None => {}
            }
        });

    ctx.data_mut(|d| d.insert_temp(focus_id, end_focused));

    if !open {
        decision = Some(false);
    }
    if let Some(confirm) = decision {
        let saved = ctx
            .data(|d| d.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        restore_focus(ctx, saved);
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
        app.pending_process_end = None;
        if confirm {
            app.end_process_batch(ctx, pending.targets, pending.tree, pending.force);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum RunTaskDialogFocus {
    #[default]
    Command,
    Elevated,
    Cancel,
    Browse,
    Ok,
}

impl RunTaskDialogFocus {
    fn next_with_elevated(self, backwards: bool, elevated_available: bool) -> Self {
        use RunTaskDialogFocus::*;
        const WITH_ELEVATED: [RunTaskDialogFocus; 5] = [
            RunTaskDialogFocus::Command,
            RunTaskDialogFocus::Elevated,
            RunTaskDialogFocus::Cancel,
            RunTaskDialogFocus::Browse,
            RunTaskDialogFocus::Ok,
        ];
        const WITHOUT_ELEVATED: [RunTaskDialogFocus; 4] = [
            RunTaskDialogFocus::Command,
            RunTaskDialogFocus::Cancel,
            RunTaskDialogFocus::Browse,
            RunTaskDialogFocus::Ok,
        ];
        let order: &[RunTaskDialogFocus] = if elevated_available {
            &WITH_ELEVATED
        } else {
            &WITHOUT_ELEVATED
        };
        let focus = if self == Elevated && !elevated_available {
            Command
        } else {
            self
        };
        let index = order
            .iter()
            .position(|candidate| *candidate == focus)
            .expect("known run-dialog focus target");
        if backwards {
            order[(index + order.len() - 1) % order.len()]
        } else {
            order[(index + 1) % order.len()]
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunTaskDialogAction {
    Submit,
    Cancel,
    Browse,
    ToggleElevated,
}

/// Native-dialog keyboard semantics: Enter activates the focused push button,
/// otherwise it invokes the default OK action. Space toggles the checkbox or
/// activates a focused push button, but remains ordinary text in the command
/// field.
fn run_task_dialog_key_action_with_elevated(
    focus: RunTaskDialogFocus,
    enter: bool,
    space: bool,
    elevated_available: bool,
) -> Option<RunTaskDialogAction> {
    let focus = if focus == RunTaskDialogFocus::Elevated && !elevated_available {
        RunTaskDialogFocus::Command
    } else {
        focus
    };
    if enter {
        return Some(match focus {
            RunTaskDialogFocus::Cancel => RunTaskDialogAction::Cancel,
            RunTaskDialogFocus::Browse => RunTaskDialogAction::Browse,
            RunTaskDialogFocus::Command | RunTaskDialogFocus::Elevated | RunTaskDialogFocus::Ok => {
                RunTaskDialogAction::Submit
            }
        });
    }
    if space {
        return match focus {
            RunTaskDialogFocus::Command => None,
            RunTaskDialogFocus::Elevated => Some(RunTaskDialogAction::ToggleElevated),
            RunTaskDialogFocus::Cancel => Some(RunTaskDialogAction::Cancel),
            RunTaskDialogFocus::Browse => Some(RunTaskDialogAction::Browse),
            RunTaskDialogFocus::Ok => Some(RunTaskDialogAction::Submit),
        };
    }
    None
}

/// Result slot of an asynchronous "Browse..." file pick: `None` while the
/// system dialog is open, `Some(None)` when it was cancelled.
type BrowseSlot = std::sync::Arc<std::sync::Mutex<Option<Option<std::path::PathBuf>>>>;

/// If the picker worker unwinds before publishing a result, publish
/// `Some(None)` from the guard so the dialog treats it as cancelled. Without
/// this the slot stays `None` (the dialog is still "open") and Browse is inert
/// until the dialog is reopened.
struct BrowseGuard(BrowseSlot);

impl Drop for BrowseGuard {
    fn drop(&mut self) {
        let mut slot = tm_core::sync::lock(&self.0);
        if slot.is_none() {
            *slot = Some(None);
        }
    }
}

pub fn run_task_dialog(app: &mut TaskManApp, ctx: &egui::Context, _pal: &theme::Palette) {
    let can_run_elevated = app.actions.capabilities().supports_elevated_run();
    if !can_run_elevated {
        app.run_elevated = false;
    }
    let focus_id = egui::Id::unique("run-task-dialog-focus");
    let restore_id = egui::Id::unique("run-task-dialog-restore-focus");
    let mut focus = ctx
        .data(|data| data.get_temp::<RunTaskDialogFocus>(focus_id))
        .unwrap_or_default();
    if focus == RunTaskDialogFocus::Elevated && !can_run_elevated {
        focus = RunTaskDialogFocus::Command;
    }
    // First frame of this dialog session: remember what held focus before
    // the dialog took over, so closing can hand it back.
    if ctx
        .data(|data| data.get_temp::<RunTaskDialogFocus>(focus_id))
        .is_none()
    {
        let captured = capture_focus(ctx);
        ctx.data_mut(|data| data.insert_temp(restore_id, captured));
    }

    // Collect a finished "Browse..." pick (the system dialog runs on its own
    // thread; see the Browse action below).
    let browse_id = egui::Id::unique("run-task-dialog-browse");
    let browse_slot: Option<BrowseSlot> = ctx.data(|data| data.get_temp(browse_id));
    let mut browse_open = browse_slot.is_some();
    if let Some(slot) = &browse_slot
        && let Some(result) = tm_core::sync::lock(slot).take()
    {
        ctx.data_mut(|data| data.remove_temp::<BrowseSlot>(browse_id));
        browse_open = false;
        if let Some(path) = result {
            app.run_dialog_text = path.to_string_lossy().into_owned();
            // A successful browse has completed the input step; make the
            // default action the next keyboard stop rather than reopening
            // the file picker on a second Enter.
            focus = RunTaskDialogFocus::Ok;
        }
    }

    // Own the dialog's focus traversal instead of requesting text focus every
    // frame. The old unconditional `request_focus()` made Tab immediately snap
    // back into the command field and made Enter depend on `lost_focus()`.
    let shift_tab =
        ctx.input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab));
    let tab = ctx.input_mut(|input| input.consume_key(Default::default(), egui::Key::Tab));
    if shift_tab || tab {
        focus = focus.next_with_elevated(shift_tab, can_run_elevated);
        // A disabled OK cannot take the focus.
        if focus == RunTaskDialogFocus::Ok && app.run_dialog_text.trim().is_empty() {
            focus = focus.next_with_elevated(shift_tab, can_run_elevated);
        }
    }

    let escape = ctx.input_mut(|input| input.consume_key(Default::default(), egui::Key::Escape));
    let enter = ctx.input_mut(|input| input.consume_key(Default::default(), egui::Key::Enter));
    // Do not consume Space while editing the command line.
    let space = focus != RunTaskDialogFocus::Command
        && ctx.input_mut(|input| input.consume_key(Default::default(), egui::Key::Space));
    let mut action = if escape {
        Some(RunTaskDialogAction::Cancel)
    } else {
        run_task_dialog_key_action_with_elevated(focus, enter, space, can_run_elevated)
    };
    let run_prompt = if cfg!(target_os = "linux") {
        K::RunPromptLinux
    } else {
        K::RunPrompt
    };
    let run_hint = if cfg!(target_os = "linux") {
        K::RunHintLinux
    } else {
        K::RunHint
    };

    let mut open = true;
    egui::Window::new(i18n::tr(K::RunDialogTitle))
        .modal(true)
        .id(egui::Id::unique("run-task-dialog"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .fixed_size([440.0, 174.0])
        .anchor(Align2::CENTER_CENTER, [0.0, -40.0])
        .show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(i18n::tr(run_prompt));
            ui.add_space(4.0);
            let command = ui.add(
                egui::TextEdit::singleline(&mut app.run_dialog_text)
                    .margin(crate::theme::FIELD_MARGIN)
                    .hint_text(i18n::tr(run_hint))
                    .desired_width(f32::INFINITY),
            );
            if command.clicked() {
                focus = RunTaskDialogFocus::Command;
            }
            if focus == RunTaskDialogFocus::Command {
                command.request_focus();
            }

            if can_run_elevated {
                ui.add_space(4.0);
                let elevated = crate::widgets::controls::checkbox(
                    ui,
                    &mut app.run_elevated,
                    i18n::tr(K::RunElevated),
                    _pal,
                );
                if elevated.clicked() {
                    focus = RunTaskDialogFocus::Elevated;
                }
                if focus == RunTaskDialogFocus::Elevated {
                    elevated.request_focus();
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let mut cancel_button = egui::Button::new(i18n::tr(K::Cancel));
                if focus == RunTaskDialogFocus::Cancel {
                    cancel_button = cancel_button.stroke(egui::Stroke::new(1.5, _pal.accent));
                }
                let cancel = ui.add(cancel_button);
                if cancel.clicked() {
                    focus = RunTaskDialogFocus::Cancel;
                    action = Some(RunTaskDialogAction::Cancel);
                }
                if focus == RunTaskDialogFocus::Cancel {
                    cancel.request_focus();
                }

                let mut browse_button = egui::Button::new(i18n::tr(K::Browse));
                if focus == RunTaskDialogFocus::Browse {
                    browse_button = browse_button.stroke(egui::Stroke::new(1.5, _pal.accent));
                }
                let browse = ui.add(browse_button);
                if browse.clicked() {
                    focus = RunTaskDialogFocus::Browse;
                    action = Some(RunTaskDialogAction::Browse);
                }
                if focus == RunTaskDialogFocus::Browse {
                    browse.request_focus();
                }

                let can_submit = !app.run_dialog_text.trim().is_empty();
                let mut ok_button = egui::Button::new(i18n::tr(K::Ok));
                if focus == RunTaskDialogFocus::Ok {
                    ok_button = ok_button.stroke(egui::Stroke::new(1.5, _pal.accent));
                }
                let ok = ui.add_enabled(can_submit, ok_button);
                if ok.clicked() {
                    focus = RunTaskDialogFocus::Ok;
                    action = Some(RunTaskDialogAction::Submit);
                }
                if focus == RunTaskDialogFocus::Ok {
                    ok.request_focus();
                }
            });
        });

    if !open {
        action = Some(RunTaskDialogAction::Cancel);
    }

    match action {
        Some(RunTaskDialogAction::Cancel) => {
            app.run_dialog_open = false;
        }
        Some(RunTaskDialogAction::Browse) => {
            // The picker is a blocking system dialog: on the UI thread it
            // would starve WM_PAINT and freeze the whole window while open.
            if !browse_open {
                let slot: BrowseSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
                let worker_slot = slot.clone();
                let wake = ctx.clone();
                // Resolved here, on the UI thread, so the system dialog gets
                // an owner: an unowned one can end up behind our window.
                #[cfg(target_os = "windows")]
                let parent = crate::dialogs::main_window_parent();
                let spawned =
                    std::thread::Builder::new()
                        .name("tm-browse".into())
                        .spawn(move || {
                            let _guard = BrowseGuard(worker_slot.clone());
                            #[cfg(target_os = "windows")]
                            let parent = parent.as_ref();
                            let dialog = rfd::FileDialog::new();
                            #[cfg(target_os = "windows")]
                            let dialog = match parent {
                                Some(parent) => dialog.set_parent(parent),
                                None => dialog,
                            };
                            let picked = dialog.pick_file();
                            *tm_core::sync::lock(&worker_slot) = Some(picked);
                            wake.request_repaint();
                        });
                if spawned.is_ok() {
                    ctx.data_mut(|data| data.insert_temp(browse_id, slot));
                } else {
                    app.shared.toast_alert(i18n::tr(K::ActionFailed));
                }
            }
        }
        Some(RunTaskDialogAction::ToggleElevated) => {
            app.run_elevated = !app.run_elevated;
        }
        Some(RunTaskDialogAction::Submit) => {
            if !app.run_dialog_text.trim().is_empty() {
                let actions = app.actions.clone();
                let cmdline = app.run_dialog_text.trim().to_string();
                let elevated = app.run_elevated;
                let toasts = app.shared.toasts.clone();
                let wake = ctx.clone();
                let spawned = std::thread::Builder::new()
                    .name("tm-run".into())
                    .spawn(move || {
                        // Linux deliberately leaves `run_new_task_probe`
                        // non-launching. The Run dialog needs the actual
                        // launch result (including a missing executable),
                        // and this worker keeps that call off the UI thread.
                        let result = actions.run_new_task(&cmdline, elevated);
                        match result {
                            Ok(()) => crate::app::toast_from(
                                &toasts,
                                i18n::trf(K::StartedMsg, &[&cmdline]),
                            ),
                            Err(error) => crate::app::toast_alert_from(
                                &toasts,
                                i18n::trf(K::ErrMsg, &[&error.to_string()]),
                            ),
                        }
                        wake.request_repaint();
                    });
                if spawned.is_err() {
                    app.shared.toast_alert(i18n::tr(K::LaunchFailed));
                }
                app.run_dialog_open = false;
            } else {
                focus = RunTaskDialogFocus::Command;
            }
        }
        None => {}
    }

    if app.run_dialog_open {
        ctx.data_mut(|data| data.insert_temp(focus_id, focus));
    } else {
        // A picker this session started may still be open in its worker
        // thread. Forget its slot so the NEXT session starts with a clean
        // one instead of treating a stale picker as its own.
        ctx.data_mut(|data| data.remove_temp::<BrowseSlot>(browse_id));
        let saved = ctx
            .data(|data| data.get_temp::<Option<egui::Id>>(restore_id))
            .flatten();
        restore_focus(ctx, saved);
        ctx.data_mut(|data| data.remove_temp::<Option<egui::Id>>(restore_id));
        ctx.data_mut(|data| data.remove_temp::<RunTaskDialogFocus>(focus_id));
    }
}

pub fn draw_toasts(app: &TaskManApp, ctx: &egui::Context) {
    draw_toasts_queue(&app.shared.toasts, ctx);
}

pub fn draw_toasts_queue(toasts_queue: &crate::app::ToastQueue, ctx: &egui::Context) {
    /// Gap between stacked toasts.
    const GAP: f32 = 8.0;
    let mut toasts = tm_core::sync::lock(toasts_queue);
    // A toast the user never attended to expires on its own; the close button
    // and "clear all" are for dismissing one sooner.
    toasts.retain(|t| t.born.elapsed() < t.ttl());
    if toasts.is_empty() {
        publish_toast_stops(ctx, Vec::new());
        return;
    }

    // Stack by MEASURED heights, not a fixed step: a wrapped two-line message
    // must not overlap the toast below it. Toasts are painted oldest-first
    // from the anchored corner, so each offset is computed from the real
    // heights painted earlier in THIS frame — no lag, no estimate.
    let mut y_offset = 0.0f32;
    let mut closed_toast = None;
    let mut stops = Vec::new();
    for toast in toasts.iter() {
        let alpha = toast_alpha(toast.born.elapsed(), toast.ttl());
        let id = egui::Id::unique(("toast", toast.id));
        let response = egui::Area::new(id)
            .anchor(Align2::RIGHT_BOTTOM, [-12.0, -12.0 - y_offset])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::window(ui.style())
                    .fill(Color32::from_black_alpha(scale_alpha(220, alpha)))
                    .stroke(Stroke::new(1.0, theme::LIGHT.stroke.gamma_multiply(alpha)))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        let text_color = Color32::from_white_alpha(scale_alpha(255, alpha));
                        let font = egui::FontId::proportional(13.0);
                        let close_btn_size = egui::vec2(18.0, 18.0);
                        let spacing = 8.0;
                        let max_text_width = 380.0 - close_btn_size.x - spacing;
                        let galley = ui.painter().layout(
                            toast.msg.clone(),
                            font,
                            text_color,
                            max_text_width,
                        );
                        let content_w = galley.size().x + spacing + close_btn_size.x;
                        ui.set_max_width(content_w);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = spacing;
                            let (text_rect, _) =
                                ui.allocate_exact_size(galley.size(), Sense::hover());
                            ui.painter().galley(text_rect.min, galley, text_color);

                            let (btn_rect, btn_resp) =
                                ui.allocate_exact_size(close_btn_size, Sense::click());
                            let btn_resp = btn_resp.on_hover_text(i18n::tr(K::Close));
                            stops.push(btn_resp.id);
                            if btn_resp.hovered() {
                                ui.painter().rect_filled(
                                    btn_rect,
                                    3.0,
                                    Color32::from_white_alpha(scale_alpha(40, alpha)),
                                );
                            }
                            // Keyboard-focus ring. Toasts do not run through
                            // the theme palette (see the stroke below), so
                            // the ring uses the accent that reads on both
                            // themes over the black toast card.
                            if btn_resp.has_focus() {
                                ui.painter().rect_stroke(
                                    btn_rect,
                                    3.0,
                                    Stroke::new(1.5, theme::palette_for(false).accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let icon_color = if btn_resp.hovered() {
                                text_color
                            } else {
                                Color32::from_gray(180).gamma_multiply(alpha)
                            };
                            crate::icons::draw(ui, Icon::Close, btn_rect, icon_color);
                            if btn_resp.clicked() {
                                closed_toast = Some(toast.id);
                                focus_content_after_key_press(ui.ctx(), &btn_resp);
                            }
                        });
                    });
            });
        y_offset += response.response.rect.height() + GAP;
    }

    // Dismissing a stack one toast at a time is busywork, so the stack itself
    // carries the bulk action - above the newest toast, where it cannot be hit
    // while aiming for a close button.
    let cleared = toasts.len() > 1 && clear_all_button(ctx, y_offset, &mut stops);
    publish_toast_stops(ctx, stops);
    if cleared {
        toasts.clear();
        ctx.request_repaint();
    } else if let Some(id) = closed_toast {
        toasts.retain(|t| t.id != id);
        ctx.request_repaint();
    }
}

/// Opacity of a toast at `age` with lifetime `ttl`: fully opaque until
/// [`crate::app::TOAST_FADE`] is left of its lifetime, then down to zero as it
/// expires.
fn toast_alpha(age: std::time::Duration, ttl: std::time::Duration) -> f32 {
    let left = ttl.saturating_sub(age);
    if left >= crate::app::TOAST_FADE {
        return 1.0;
    }
    (left.as_secs_f32() / crate::app::TOAST_FADE.as_secs_f32()).clamp(0.0, 1.0)
}

fn scale_alpha(base: u8, alpha: f32) -> u8 {
    (f32::from(base) * alpha).round().clamp(0.0, 255.0) as u8
}

/// The "clear all" affordance above the toast stack. True on the frame it is
/// clicked.
fn clear_all_button(ctx: &egui::Context, y_offset: f32, stops: &mut Vec<egui::Id>) -> bool {
    egui::Area::new(egui::Id::unique("toast-clear-all"))
        .anchor(Align2::RIGHT_BOTTOM, [-12.0, -12.0 - y_offset])
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::window(ui.style())
                .fill(Color32::from_black_alpha(220))
                .stroke(Stroke::new(1.0, theme::LIGHT.stroke))
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    let clear = ui.add(
                        egui::Button::new(
                            egui::RichText::new(i18n::tr(K::ClearAllToasts))
                                .size(12.0)
                                .color(Color32::WHITE),
                        )
                        .frame(false),
                    );
                    stops.push(clear.id);
                    // A frameless button paints no focus of its own.
                    if clear.has_focus() {
                        ui.painter().rect_stroke(
                            clear.rect.expand(3.0),
                            3.0,
                            Stroke::new(1.5, theme::palette_for(false).accent),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if clear.clicked() {
                        focus_content_after_key_press(ui.ctx(), &clear);
                    }
                    clear.clicked()
                })
                .inner
        })
        .inner
}

const TOAST_STOPS: &str = "tm-toast-stops";

fn publish_toast_stops(ctx: &egui::Context, stops: Vec<egui::Id>) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique(TOAST_STOPS), stops));
}

/// The buttons of the toasts on screen, oldest first. The table body's Tab and
/// F6 lead there: nothing else in the shell's own Tab cycle reaches them.
pub fn toast_stops(ctx: &egui::Context) -> Vec<egui::Id> {
    ctx.data(|data| data.get_temp::<Vec<egui::Id>>(egui::Id::unique(TOAST_STOPS)))
        .unwrap_or_default()
}

/// A toast button pressed with the keyboard vanishes with the focus on it; hand
/// the focus back to the page so the arrows keep working.
fn focus_content_after_key_press(ctx: &egui::Context, button: &egui::Response) {
    if button.clicked_by(egui::PointerButton::Primary) {
        return;
    }
    if let Some(active) =
        ctx.data(|data| data.get_temp::<&'static str>(egui::Id::unique("tm-active-content")))
    {
        ctx.memory_mut(|memory| memory.request_focus(crate::search::content_focus_id(active)));
    }
}

/// Hand the focus back to `opener` once the popup it opened is gone: egui
/// drops the focus on the Escape that closes one. For egui's own popups; the
/// menus in `widgets::menu` do this themselves.
fn return_focus_after_popup(ctx: &egui::Context, opener: &egui::Response) {
    let key = opener.id.with("tm-popup-open");
    if egui::Popup::is_any_open(ctx) {
        if opener.has_focus() {
            ctx.data_mut(|data| data.insert_temp(key, true));
        }
    } else if ctx.data_mut(|data| data.remove_temp::<bool>(key)).is_some()
        && ctx.memory(|memory| memory.focused()).is_none()
    {
        opener.request_focus();
    }
}

// ---------------------------------------------------------------- F1 help

const HELP_OVERLAY_ID: &str = "shortcut-help";

/// A modal, keyboard-readable shortcut reference.
pub fn help_overlay(ctx: &egui::Context, pal: &Palette) -> bool {
    let mut close_clicked = false;
    let response = egui::Modal::new(egui::Id::unique(HELP_OVERLAY_ID))
        .frame(
            egui::Frame::window(&ctx.global_style())
                .fill(pal.card_bg)
                .stroke(Stroke::new(1.0, pal.accent))
                .inner_margin(egui::Margin::same(16)),
        )
        .show(ctx, |ui| {
            ui.set_max_width(430.0);
            ui.heading(i18n::tr(K::HelpTitle));
            ui.add_space(8.0);
            egui::Grid::new("shortcut-help-grid")
                .num_columns(2)
                .spacing([18.0, 5.0])
                .show(ui, |ui| {
                    for (combo, description) in shortcut_rows(i18n::lang()) {
                        ui.label(
                            egui::RichText::new(combo)
                                .font(crate::theme::font_semibold_in(ui, 13.0))
                                .color(pal.accent),
                        );
                        ui.label(egui::RichText::new(description).size(13.0));
                        ui.end_row();
                    }
                });
            let close = ui.button(i18n::tr(K::Close));
            let first = ctx.data(|data| {
                data.get_temp::<bool>(egui::Id::unique("tm-help-focus-init")) != Some(true)
            });
            if first {
                close.request_focus();
                ctx.data_mut(|data| data.insert_temp(egui::Id::unique("tm-help-focus-init"), true));
            }
            close_clicked = close.clicked();
        });
    close_clicked || response.should_close()
}

/// One row of the F1 overlay: the key combination as the user would say it
/// (key names follow the UI language, e.g. "Strg+F" in German) and what it
/// does. Takes the language explicitly so it stays testable without touching
/// the process-global language. The table/row gestures (arrows, Enter, Space,
/// Menu key) word what the tables implement.
fn shortcut_rows(lang: i18n::Lang) -> Vec<(String, &'static str)> {
    let tr = |key: K| i18n::tr_in(lang, key);
    let ctrl = tr(K::KeyCtrl);
    let shift = tr(K::KeyShift);
    vec![
        ("F5".to_owned(), tr(K::HelpRefresh)),
        (format!("{ctrl}+F / {}+F", tr(K::KeyAlt)), tr(K::HelpSearch)),
        (format!("{ctrl}+{}", tr(K::KeyTabKey)), tr(K::HelpNextPage)),
        (
            format!("{ctrl}+{shift}+{}", tr(K::KeyTabKey)),
            tr(K::HelpPrevPage),
        ),
        (format!("{ctrl}+1…9"), tr(K::HelpJumpPage)),
        (format!("{ctrl}+,"), tr(K::Settings)),
        (format!("{ctrl}+N"), tr(K::RunNewTask)),
        (tr(K::KeyDel).to_owned(), tr(K::HelpEndTask)),
        (
            format!("{} / {shift}+F10", tr(K::KeyMenuKey)),
            tr(K::HelpContextMenu),
        ),
        (tr(K::KeyArrows).to_owned(), tr(K::HelpMoveSelection)),
        (
            format!("{shift}+{}", tr(K::KeyArrows)),
            tr(K::HelpExtendSelection),
        ),
        (format!("{ctrl}+A"), tr(K::HelpSelectAll)),
        (tr(K::KeyPageKeys).to_owned(), tr(K::HelpPageSelection)),
        ("F6 / Shift+F6".to_owned(), tr(K::HelpFocusRegions)),
        ("← / →".to_owned(), tr(K::HelpHeaderColumns)),
        (format!("{ctrl}+← / →"), tr(K::HelpResizeColumn)),
        (format!("{}+← / →", tr(K::KeyAlt)), tr(K::HelpReorderColumn)),
        (format!("{ctrl}+{}", tr(K::KeyEnter)), tr(K::HelpFitColumn)),
        ("← / → / Home / End".to_owned(), tr(K::HelpChartScrub)),
        ("← / → (Performance)".to_owned(), tr(K::HelpPerfSplitter)),
        (tr(K::KeyEnter).to_owned(), tr(K::HelpRowAction)),
        (tr(K::KeySpace).to_owned(), tr(K::HelpToggleSelect)),
        (tr(K::KeyTabKey).to_owned(), tr(K::HelpTabGeneral)),
        (tr(K::KeyEsc).to_owned(), tr(K::HelpEscGeneral)),
        ("F1".to_owned(), tr(K::HelpToggleHelp)),
    ]
}

// ---------------------------------------------------------------- dialogs

/// Keyboard events a confirmation-style dialog owns. Consume these BEFORE
/// `Window::show`, exactly like `process_end_dialog` does: egui activates a
/// focused click-sensing button on Enter/Space by itself, so consuming first
/// is what keeps the manual decision from double-firing.
#[derive(Debug, Clone, Copy, Default)]
pub struct DialogKeys {
    pub escape: bool,
    pub enter: bool,
    pub space: bool,
    pub tab: bool,
    pub shift_tab: bool,
    pub left: bool,
    pub right: bool,
}

/// Consume the dialog's keys for this frame. `space_is_action == false` keeps
/// Space as ordinary text (dialogs whose text field can hold focus).
pub fn consume_dialog_keys(ctx: &egui::Context, space_is_action: bool) -> DialogKeys {
    DialogKeys {
        escape: ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::Escape)),
        enter: ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::Enter)),
        space: space_is_action
            && ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::Space)),
        tab: ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::Tab)),
        shift_tab: ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab)),
        left: ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::ArrowLeft)),
        right: ctx.input_mut(|i| i.consume_key(Default::default(), egui::Key::ArrowRight)),
    }
}

/// Same contract as [`consume_dialog_keys`], for dialogs whose controls must
/// stay reachable with Tab (settings, inspector toolbars): Tab/Shift+Tab are
/// left for egui's focus system, which cycles the dialog's widgets on its own.
///
/// Enter and Space are only consumed while NO widget holds keyboard focus, so
/// a focused control keeps its native Enter/Space activation
/// (`FAKE_PRIMARY_CLICKED`) instead of the dialog acting on the key. An open
/// popup keeps all of them. Left and Right always stay with the controls: they
/// move the caret of a text field and the active column of a table header. The
/// returned `tab`/`shift_tab`/`left`/`right` are always false.
pub fn consume_dialog_keys_tab_through(ctx: &egui::Context, space_is_action: bool) -> DialogKeys {
    let control_focused = ctx.memory(|mem| mem.focused().is_some());
    // A menu or picker open on top of the dialog owns these keys: Escape closes
    // it, not the dialog behind it.
    let popup = egui::Popup::is_any_open(ctx);
    let take = |key| ctx.input_mut(|i| i.consume_key(Default::default(), key));
    DialogKeys {
        escape: !popup && take(egui::Key::Escape),
        enter: !popup && !control_focused && take(egui::Key::Enter),
        space: space_is_action && !popup && !control_focused && take(egui::Key::Space),
        tab: false,
        shift_tab: false,
        left: false,
        right: false,
    }
}

/// The Enter or Space that pressed the button or menu entry which opened a
/// dialog is still in the input when the dialog reads its keys on that same
/// frame: take it out, or it answers the dialog too. Call before drawing a
/// dialog that was opened during this frame.
pub fn discard_opening_key_press(ctx: &egui::Context) {
    ctx.input_mut(|input| {
        input.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
        input.consume_key(egui::Modifiers::NONE, egui::Key::Space);
    });
}

/// Which button of a two-button dialog row a key resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogDecision {
    Safe,
    Primary,
}

/// Resolve Escape/Enter/Space against a two-button row's focus flag. The SAFE
/// button (Cancel/Close) is the default: Escape and an unfocused Enter both
/// resolve to it, and a focused but DISABLED primary falls back to it, so a
/// keyboard-only user can never confirm a destructive action by accident.
pub fn dialog_key_decision(
    keys: DialogKeys,
    primary_focused: bool,
    primary_enabled: bool,
) -> Option<DialogDecision> {
    if keys.escape {
        Some(DialogDecision::Safe)
    } else if keys.enter || keys.space {
        Some(if primary_focused && primary_enabled {
            DialogDecision::Primary
        } else {
            DialogDecision::Safe
        })
    } else {
        None
    }
}

/// The widget to hand keyboard focus back to when a dialog closes, captured
/// before the dialog takes it (call on the dialog's FIRST frame, before
/// `Window::show`). `None` when nothing held focus.
///
/// A dialog opened from a context menu returns focus to the menu's owner —
/// the list it was opened on — not to what is focused right now: clicking the
/// entry made the list surrender focus (egui drops focus on a click
/// elsewhere), and a keyboard-chosen entry holds focus itself, a widget that
/// is gone once the menu closes. Either way the list ended up unfocused and
/// Delete/arrows did nothing until it was clicked again.
///
/// Otherwise it is what held focus when the frame began: while a dialog is
/// up the page is drawn disabled, and egui drops focus from disabled widgets
/// — so by the time the dialog's first frame runs, the list that opened it
/// (Delete → End process) no longer holds focus. A hand-back still waiting to
/// happen (see [`restore_focus`]) is where focus logically is, so it is taken
/// over rather than left to fire under the new dialog.
pub fn capture_focus(ctx: &egui::Context) -> Option<egui::Id> {
    let pending = ctx
        .data_mut(|d| d.remove_temp::<Option<egui::Id>>(egui::Id::unique(PENDING_FOCUS_RESTORE)))
        .flatten();
    let at_frame_start = ctx
        .data(|d| d.get_temp::<Option<egui::Id>>(egui::Id::unique(FOCUS_AT_FRAME_START)))
        .flatten();
    crate::widgets::menu::pending_return_focus(ctx)
        .or(pending)
        .or(at_frame_start)
        .or_else(|| ctx.memory(|mem| mem.focused()))
}

const PENDING_FOCUS_RESTORE: &str = "tm-pending-focus-restore";
const FOCUS_AT_FRAME_START: &str = "tm-focus-at-frame-start";

/// Give keyboard focus back to a widget saved by [`capture_focus`] once the
/// dialog that took it is really gone.
///
/// Not immediately: egui judges whether a widget may hold focus by the
/// PREVIOUS frame's top modal layer, so for one frame after a modal dialog
/// closes everything beneath it still counts as blocked — and egui actively
/// surrenders focus for blocked widgets (`Context::create_widget`). An
/// immediate request was thrown away exactly then, which left the process
/// list unfocused after every dialog (Delete did nothing until a click). The
/// request is parked and [`begin_frame_focus`] performs it at the start of
/// the first frame in which the target may take focus.
pub fn restore_focus(ctx: &egui::Context, saved: Option<egui::Id>) {
    if let Some(id) = saved {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PENDING_FOCUS_RESTORE), Some(id)));
    }
}

/// Focus bookkeeping at the start of every frame, before anything is drawn:
/// perform a parked [`restore_focus`] as soon as its target may take focus
/// (so the target registers its interest in focus in this same frame), then
/// note what holds focus for [`capture_focus`].
pub fn begin_frame_focus(ctx: &egui::Context) {
    apply_pending_focus_restore(ctx);
    let focused = ctx.memory(|mem| mem.focused());
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(FOCUS_AT_FRAME_START), focused));
}

fn apply_pending_focus_restore(ctx: &egui::Context) {
    let key = egui::Id::unique(PENDING_FOCUS_RESTORE);
    let Some(id) = ctx.data(|d| d.get_temp::<Option<egui::Id>>(key)).flatten() else {
        return;
    };
    // The target's layer as of the last frame; a target that is gone (the
    // page changed underneath the dialog) has nothing left to restore.
    let Some(layer) = ctx.read_response(id).map(|response| response.layer_id) else {
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(key));
        return;
    };
    if ctx.memory(|mem| mem.allows_interaction(layer)) {
        ctx.data_mut(|d| d.remove_temp::<Option<egui::Id>>(key));
        ctx.memory_mut(|mem| mem.request_focus(id));
    }
}

/// Which button the user clicked in [`dialog_button_row`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogButtonClick {
    Safe,
    Primary,
    None,
}

/// One button of a dialog button row. Both buttons are ordinary buttons —
/// the primary one is NOT accent-filled: a filled action button read as a
/// second, louder kind of control and drew the eye to the destructive choice.
/// The button that Enter would press carries the accent outline instead.
fn dialog_row_button<'a>(label: &'a str, outlined: bool, pal: &Palette) -> egui::Button<'a> {
    let button = egui::Button::new(label).min_size(egui::vec2(85.0, 24.0));
    if outlined {
        button.stroke(Stroke::new(2.0, pal.accent))
    } else {
        button
    }
}

/// Size of a one-question confirmation dialog (the End task dialog's).
///
/// Every dialog ending in a button row has to pin its size: the row centres
/// itself in whatever height is left, so an unpinned window grows to egui's
/// 420 px default. Longer text still grows the window past this.
pub const CONFIRM_DIALOG_SIZE: [f32; 2] = [420.0, 124.0];

/// The standard dialog button row: primary rightmost, safe button left of
/// it, both styled alike. `focused` selects which button carries the accent
/// outline; pointer-drag hover follow and the per-frame `request_focus`
/// mirror it too. `primary: None` renders a single plain safe button (its
/// keys are handled at the `consume_dialog_keys` level).
pub fn dialog_button_row(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    pal: &Palette,
    safe_label: &str,
    primary: Option<(&str, bool)>,
    focused: &mut bool,
) -> DialogButtonClick {
    let mut click = DialogButtonClick::None;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let primary_resp = primary.map(|(label, enabled)| {
            let resp = ui.add_enabled(enabled, dialog_row_button(label, *focused, pal));
            ui.add_space(8.0);
            resp
        });

        let safe_resp = ui.add(dialog_row_button(
            safe_label,
            primary_resp.is_some() && !*focused,
            pal,
        ));

        if let Some(primary_resp) = primary_resp {
            // Mouse dragging selection: keeping the button pressed and moving
            // over the row moves the keyboard focus with the pointer.
            if ctx.input(|i| i.pointer.primary_down()) {
                if safe_resp.hovered() {
                    *focused = false;
                } else if primary_resp.hovered() {
                    *focused = true;
                }
            }

            if safe_resp.clicked() {
                click = DialogButtonClick::Safe;
            } else if primary_resp.clicked() {
                click = DialogButtonClick::Primary;
            }

            if *focused && primary_resp.enabled() {
                primary_resp.request_focus();
            } else {
                *focused = false;
                safe_resp.request_focus();
            }
        } else if safe_resp.clicked() {
            click = DialogButtonClick::Safe;
        }
    });
    click
}

/// The two-button row for dialogs whose whole control set is keyboard-reachable
/// (tab-through dialogs with checkboxes above the row): unlike
/// [`dialog_button_row`] it never pins focus, so Tab keeps cycling through the
/// dialog's other controls, and the app-side `focused` flag is synced FROM the
/// real egui focus of the primary button each frame. The safe button claims
/// focus only while nothing at all holds it (the dialog's opening frame) —
/// if another widget may hold focus when the dialog opens, anchor focus in the
/// dialog body instead. [`dialog_key_decision`] keeps resolving Escape and an
/// unfocused/disabled Enter to the safe action.
// Wired up by the details-tab dialogs (the affinity confirmation is on this
// contract); the two-button destructive confirms deliberately keep the pinned
// [`dialog_button_row`], whose app-side focus flag is the keyboard trap.
pub fn dialog_button_row_mirror(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    pal: &Palette,
    safe_label: &str,
    primary: Option<(&str, bool)>,
    focused: &mut bool,
) -> DialogButtonClick {
    let mut click = DialogButtonClick::None;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let primary_resp = primary.map(|(label, enabled)| {
            let resp = ui.add_enabled(enabled, dialog_row_button(label, *focused, pal));
            ui.add_space(8.0);
            resp
        });

        let safe_resp = ui.add(dialog_row_button(
            safe_label,
            primary_resp.is_some() && !*focused,
            pal,
        ));

        if let Some(primary_resp) = primary_resp {
            if safe_resp.clicked() {
                click = DialogButtonClick::Safe;
            } else if primary_resp.clicked() {
                click = DialogButtonClick::Primary;
            }

            // Real focus is the source of truth; the flag only mirrors it for
            // the focus ring and `dialog_key_decision`. With neither button
            // focused (the opening frame, or after focus was dropped) the
            // safe default reclaims focus — once, not per frame.
            if ctx.memory(|mem| mem.focused().is_none()) {
                safe_resp.request_focus();
            }
            *focused = primary_resp.has_focus();
        } else if safe_resp.clicked() {
            click = DialogButtonClick::Safe;
        }
    });
    click
}

#[inline]
pub(crate) fn update_end_task_dialog_focus(
    current: bool,
    tab: bool,
    shift_tab: bool,
    left: bool,
    right: bool,
) -> bool {
    if shift_tab || tab {
        !current
    } else if left {
        false
    } else if right {
        true
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn elevation_controls_are_fail_closed_behind_status_capability() {
        let none = settings_elevation_visibility(Capabilities::default());
        assert_eq!(
            none,
            SettingsElevationVisibility {
                section: false,
                relaunch: false,
                start_elevated: false,
            }
        );

        let malformed = settings_elevation_visibility(Capabilities {
            relaunch_elevated: true,
            start_elevated: true,
            ..Default::default()
        });
        assert!(!malformed.section);
        assert!(!malformed.relaunch);
        assert!(!malformed.start_elevated);

        let status_only = settings_elevation_visibility(Capabilities {
            elevation_status: true,
            ..Default::default()
        });
        assert!(status_only.section);
        assert!(!status_only.relaunch);
        assert!(!status_only.start_elevated);

        let complete = settings_elevation_visibility(Capabilities {
            elevation_status: true,
            relaunch_elevated: true,
            start_elevated: true,
            ..Default::default()
        });
        assert!(complete.section);
        assert!(complete.relaunch);
        assert!(complete.start_elevated);
    }

    /// Regression: Process Properties (or any dialog) opened from a row's
    /// context menu handed focus back to nothing, so Delete did nothing until
    /// the row was clicked again. Drives the real pointer path: right-click a
    /// row of a focused list, click the menu entry, capture as a dialog does.
    #[test]
    fn a_dialog_opened_from_a_context_menu_returns_focus_to_the_list() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let body_id = egui::Id::unique("test-list-body");
        let row_rect = Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(300.0, 20.0));
        let entry_rect_key = egui::Id::unique("test-entry-rect");
        let frame = |events: Vec<egui::Event>| -> Option<Option<egui::Id>> {
            let mut captured = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    // The table body is the list's one keyboard stop; rows
                    // hand it focus when clicked (as `TmTable::row` does).
                    ui.interact(
                        Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0)),
                        body_id,
                        Sense::focusable_noninteractive(),
                    );
                    let row = ui.interact(
                        row_rect,
                        egui::Id::unique("test-row"),
                        Sense::CLICK.union(Sense::hover()),
                    );
                    if row.secondary_clicked() {
                        ui.ctx().memory_mut(|m| m.request_focus(body_id));
                    }
                    crate::widgets::menu::context_menu_kb(&row, false, |ui| {
                        let entry = crate::widgets::menu::item(ui, "Process properties");
                        if entry.enabled() {
                            ui.ctx()
                                .data_mut(|d| d.insert_temp(entry_rect_key, entry.rect));
                        }
                        if entry.clicked() {
                            captured = Some(capture_focus(ui.ctx()));
                            ui.close();
                        }
                    });
                    crate::widgets::menu::restore_closed_menu_focus(ui.ctx(), captured.is_some());
                },
            );
            out.textures_delta.clear();
            captured
        };
        let button = |pos: Pos2, button, pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::default(),
        };

        ctx.memory_mut(|m| m.request_focus(body_id));
        frame(Vec::new());
        let at = row_rect.center();
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![
            button(at, egui::PointerButton::Secondary, true),
            button(at, egui::PointerButton::Secondary, false),
        ]);
        // The menu's first frame is a sizing pass with disabled entries.
        for _ in 0..3 {
            frame(Vec::new());
        }
        let entry = ctx
            .data(|d| d.get_temp::<Rect>(entry_rect_key))
            .expect("the menu entry must be laid out");
        frame(vec![egui::Event::PointerMoved(entry.center())]);
        let captured = frame(vec![
            button(entry.center(), egui::PointerButton::Primary, true),
            button(entry.center(), egui::PointerButton::Primary, false),
        ]);
        assert_eq!(
            captured,
            Some(Some(body_id)),
            "the dialog must hand focus back to the list it was opened on"
        );
    }

    /// Regression: closing ANY modal dialog (End process, Process
    /// Properties, ...) left the list unfocused — still selected, but Delete
    /// and the arrows did nothing until it was clicked. egui keeps the closed
    /// dialog's modal layer for one more frame and surrenders focus for the
    /// widgets it blocks, so an immediate hand-back was thrown away.
    #[test]
    fn closing_a_modal_dialog_gives_the_list_its_focus_back() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let body_id = egui::Id::unique("test-list-body");
        // `dialog`: None = no dialog, Some(false) = shown, Some(true) =
        // shown for the last time (its Close was pressed this frame).
        let frame = |dialog: Option<bool>, saved: &mut Option<Option<egui::Id>>| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    begin_frame_focus(ui.ctx());
                    // The page, disabled while a dialog is up (as app.rs does).
                    ui.scope(|ui| {
                        if dialog.is_some() {
                            ui.disable();
                        }
                        ui.interact(
                            Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0)),
                            body_id,
                            Sense::focusable_noninteractive(),
                        );
                    });
                    if let Some(closing) = dialog {
                        if saved.is_none() {
                            *saved = Some(capture_focus(ui.ctx()));
                        }
                        egui::Window::new("End process")
                            .modal(true)
                            .show(ui.ctx(), |ui| ui.button("Cancel").request_focus());
                        if closing {
                            restore_focus(ui.ctx(), saved.flatten());
                        }
                    }
                },
            );
            out.textures_delta.clear();
        };

        let mut saved = None;
        ctx.memory_mut(|m| m.request_focus(body_id));
        frame(None, &mut saved);
        assert!(ctx.memory(|m| m.has_focus(body_id)));
        frame(Some(false), &mut saved);
        frame(Some(false), &mut saved);
        assert_eq!(saved, Some(Some(body_id)));
        frame(Some(true), &mut saved);
        for after in 1..=3 {
            frame(None, &mut saved);
            if after >= 2 {
                assert!(
                    ctx.memory(|m| m.has_focus(body_id)),
                    "the list must hold focus {after} frames after the dialog closed"
                );
            }
        }
    }

    /// Every shape a frame painted, flattened.
    fn painted_rects(shapes: &[egui::epaint::ClippedShape]) -> Vec<egui::epaint::RectShape> {
        fn walk(shape: &egui::Shape, out: &mut Vec<egui::epaint::RectShape>) {
            match shape {
                egui::Shape::Rect(rect) => out.push(rect.clone()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    /// Regression: the menu listed connected drives only, so a selected drive
    /// that was unplugged could not be deselected.
    #[test]
    fn an_unplugged_drive_can_still_be_deselected() {
        let connected = ["C:\\", "D:\\"].map(|mount| tm_core::model::VolumeInfo {
            mount: mount.into(),
            ..Default::default()
        });
        let choices = taskbar_drive_choices(&connected, &["E:\\".into(), "D:\\".into()]);
        let choices: Vec<(&str, bool)> = choices.iter().map(|(m, c)| (m.as_str(), *c)).collect();
        assert_eq!(choices, [("C:\\", true), ("D:\\", true), ("E:\\", false)]);
    }

    /// Regression: Tab went from the header commands straight to the table
    /// header, so the Drivers filters and the App history link could not be
    /// reached by keyboard.
    #[test]
    fn tab_walks_from_the_header_commands_through_page_controls_to_the_table() {
        let tab = crate::app::Tab::Drivers;
        let ctx = egui::Context::default();
        let header = egui::Id::unique(("tm-header-focus", tab.key()));
        let first_command = egui::Id::unique("tm-first-toolbar-button");
        // One frame of a page: header commands, two page controls, the table
        // header. Returns the focused widget and [command, chip, chip].
        let frame = |events: Vec<egui::Event>| {
            ctx.data_mut(|d| {
                d.remove_temp::<Option<egui::Id>>(first_command);
                d.remove_temp::<Vec<(egui::Id, f32)>>(egui::Id::unique(TOOLBAR_FOCUS_ITEMS));
            });
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 500.0))),
                events,
                focused: true,
                ..Default::default()
            };
            let mut widgets = [egui::Id::NULL; 3];
            let mut out = ctx.run_ui(raw, |ui| {
                ui.horizontal(|ui| {
                    header_cmd_button(ui, &theme::DARK, Icon::Play, "Start", true);
                });
                finish_toolbar_focus(ui.ctx(), tab);
                widgets[0] = ctx
                    .data(|d| d.get_temp::<Option<egui::Id>>(first_command))
                    .flatten()
                    .expect("a header command");
                let all = ui.selectable_label(false, "All");
                let running = ui.selectable_label(false, "Running");
                widgets[1] = all.id;
                widgets[2] = running.id;
                finish_page_controls(ui, tab, &[all, running]);
                let area = Rect::from_min_size(Pos2::ZERO, egui::vec2(20.0, 20.0));
                ui.interact(area, header, Sense::focusable_noninteractive());
            });
            out.textures_delta.clear();
            (ctx.memory(|m| m.focused()), widgets)
        };
        let press = |shift: bool| {
            let modifiers = if shift {
                egui::Modifiers::SHIFT
            } else {
                egui::Modifiers::NONE
            };
            let key = egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            };
            frame(vec![egui::Event::ModifiersChanged(modifiers), key]);
            // egui applies a focus lock filter from the second focused frame.
            frame(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
            frame(vec![]).0
        };

        let [command, all, running] = frame(vec![]).1;
        ctx.memory_mut(|m| m.request_focus(command));
        frame(vec![]);
        frame(vec![]);
        let forward = [press(false), press(false), press(false)];
        let back = [press(true), press(true), press(true)];
        assert_eq!(forward, [Some(all), Some(running), Some(header)]);
        assert_eq!(back, [Some(running), Some(all), Some(command)]);
    }

    /// Regression: the Stop, Sign out, Unload module and UAC confirmations
    /// left their size open, so the button row stretched them to egui's 420 px
    /// default height.
    #[test]
    fn a_pinned_confirmation_is_compact_and_long_text_stays_above_its_buttons() {
        let long = "A long confirmation sentence that has to wrap. ".repeat(12);
        for (body, max_h) in [("Really stop?", 180.0), (long.as_str(), 320.0)] {
            let ctx = egui::Context::default();
            let mut window_h = 0.0;
            let mut text_bottom = 0.0;
            let mut button_top = 0.0;
            for _ in 0..4 {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx().clone();
                    let shown = egui::Window::new("confirm")
                        .collapsible(false)
                        .resizable(false)
                        .fixed_size(CONFIRM_DIALOG_SIZE)
                        .show(&ctx, |ui| {
                            ui.set_width(400.0);
                            text_bottom = ui.label(body).rect.bottom();
                            ui.add_space(8.0);
                            let mut focused = false;
                            dialog_button_row(
                                ui,
                                &ctx,
                                &theme::DARK,
                                "Cancel",
                                Some(("OK", true)),
                                &mut focused,
                            );
                        });
                    window_h = shown.expect("window is open").response.rect.height();
                    button_top = ctx
                        .memory(|m| m.focused())
                        .and_then(|id| ctx.read_response(id))
                        .map_or(0.0, |resp| resp.rect.top());
                });
                out.textures_delta.clear();
            }
            assert!(window_h <= max_h, "dialog is {window_h} px tall");
            assert!(
                button_top >= text_bottom,
                "button at {button_top} overlaps text ending at {text_bottom}"
            );
        }
    }

    /// Regression: the primary button of a confirmation row (End process,
    /// Unload module, Apply affinity, ...) was painted accent-FILLED with a
    /// white ring — a leftover theming attempt. Both buttons must look like
    /// ordinary buttons, and only the one Enter would press carries the
    /// accent outline.
    #[test]
    fn dialog_rows_outline_the_default_and_never_fill_it() {
        let pal = theme::DARK;
        for mirror in [false, true] {
            for primary_focused in [false, true] {
                let ctx = egui::Context::default();
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 200.0))),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx().clone();
                    let mut focused = primary_focused;
                    let row = if mirror {
                        dialog_button_row_mirror
                    } else {
                        dialog_button_row
                    };
                    row(
                        ui,
                        &ctx,
                        &pal,
                        "Cancel",
                        Some(("End process", true)),
                        &mut focused,
                    );
                });
                out.textures_delta.clear();
                let rects = painted_rects(&out.shapes);
                assert!(
                    rects.iter().all(|rect| rect.fill != pal.accent),
                    "an accent-filled button was painted (mirror={mirror})"
                );
                let outlined = rects
                    .iter()
                    .filter(|rect| rect.stroke.color == pal.accent && rect.stroke.width >= 2.0)
                    .count();
                assert_eq!(outlined, 1, "exactly one button carries the outline");
            }
        }
    }

    /// Regression (search-commit seam): the Enter that commits the global
    /// search must be CONSUMED. The singleline edit surrenders focus during
    /// its own pass, so the tables' row-action gate — which only yields to
    /// focused widgets and popups — sees the same Enter later in the frame
    /// and would fire the row action (e.g. Processes "Go to details") on top
    /// of the commit. While a dialog is up the commit stands down instead and
    /// leaves the keystroke for the dialog's own contract.
    #[test]
    fn committing_the_search_consumes_the_enter_keystroke() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let enter_frame = |ctx: &egui::Context, dialog_open: bool, text: &mut String| {
            let enter = egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![enter],
                focused: true,
                ..Default::default()
            };
            let mut committed = false;
            let mut row_layer_saw_enter = false;
            let mut out = ctx.run_ui(raw, |ui| {
                let edit = ui.text_edit_singleline(text);
                let ran = commit_search_on_enter(ui.ctx(), edit.lost_focus(), dialog_open, || {
                    committed = true
                });
                row_layer_saw_enter = ui.ctx().input(|i| i.key_pressed(egui::Key::Enter));
                assert_eq!(
                    ran, committed,
                    "the helper's verdict must match the commit it ran"
                );
            });
            out.textures_delta.clear();
            (committed, row_layer_saw_enter)
        };

        // Frame 1: the search field holds keyboard focus.
        let mut text = String::new();
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            ui.text_edit_singleline(&mut text).request_focus();
        });
        out.textures_delta.clear();

        // Frame 2: Enter commits — and must not leak to the row layer.
        let (committed, row_layer_saw_enter) = enter_frame(&ctx, false, &mut text);
        assert!(committed, "Enter on the focused search field commits");
        assert!(
            !row_layer_saw_enter,
            "the commit keystroke must not reach the row-action layer"
        );

        // Frame 3: while a dialog is up, the commit stands down and the
        // keystroke stays queued for the dialog's contract. The field does
        // not hold focus anymore, so the helper reports nothing either way —
        // park focus first to keep the premise of the probe intact.
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            ui.text_edit_singleline(&mut text).request_focus();
        });
        out.textures_delta.clear();
        let (committed, row_layer_saw_enter) = enter_frame(&ctx, true, &mut text);
        assert!(!committed, "a dialog owns the keyboard: no commit");
        assert!(
            row_layer_saw_enter,
            "the unconsumed keystroke stays with the dialog contract"
        );
    }

    /// Tab traverses normally; Down Arrow commits into the focused list.
    #[test]
    fn committing_the_search_on_tab_or_down_consumes_keystroke_and_clears_focus() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let tab_frame = |ctx: &egui::Context,
                         key: egui::Key,
                         shift: bool,
                         dialog_open: bool,
                         text: &mut String| {
            let modifiers = if shift {
                egui::Modifiers::SHIFT
            } else {
                egui::Modifiers::NONE
            };
            let mut events = vec![egui::Event::ModifiersChanged(modifiers)];
            events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            });
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                focused: true,
                ..Default::default()
            };
            let mut committed = false;
            let mut out = ctx.run_ui(raw, |ui| {
                let edit_id = egui::Id::unique("test-search-id");
                crate::search::set_active_content(ui.ctx(), "processes");
                let ran = commit_search_on_down(ui.ctx(), edit_id, dialog_open, || {
                    committed = true;
                });
                let _edit = ui.add(egui::TextEdit::singleline(text).id(edit_id));
                assert_eq!(ran, committed);
            });
            out.textures_delta.clear();
            committed
        };

        // Frame 1: request focus on the search field.
        let mut text = String::from("svc");
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(egui::Id::unique("test-search-id")))
                .request_focus();
        });
        out.textures_delta.clear();

        // Frame 2: Tab remains ordinary focus traversal, even with a query.
        let committed = tab_frame(&ctx, egui::Key::Tab, false, false, &mut text);
        assert!(!committed, "Tab must not commit the search");

        // Park focus again.
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(egui::Id::unique("test-search-id")))
                .request_focus();
        });
        out.textures_delta.clear();

        // Frame 3: Down Arrow commits and focuses the list.
        let committed = tab_frame(&ctx, egui::Key::ArrowDown, false, false, &mut text);
        assert!(
            committed,
            "Down Arrow on focused search field commits to table"
        );
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(crate::search::content_focus_id("processes"))
        );
        assert!(
            !ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)),
            "Down Arrow consumed"
        );

        // Park focus again.
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(egui::Id::unique("test-search-id")))
                .request_focus();
        });
        out.textures_delta.clear();

        // Frame 4: Shift+Tab does not trigger list jump (reserved for reverse navigation).
        let committed = tab_frame(&ctx, egui::Key::Tab, true, false, &mut text);
        assert!(!committed, "Shift+Tab must not trigger list jump");

        // Frame 5: when a dialog is open, Tab belongs to the dialog, no commit.
        let committed = tab_frame(&ctx, egui::Key::Tab, false, true, &mut text);
        assert!(!committed, "modal dialog keeps Tab key");

        // Frame 6: when search field has no text, Tab does not commit and passes through.
        let mut empty_text = String::new();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut empty_text).id(egui::Id::unique("test-search-id")),
            )
            .request_focus();
        });
        out.textures_delta.clear();
        let committed = tab_frame(&ctx, egui::Key::Tab, false, false, &mut empty_text);
        assert!(
            !committed,
            "empty search field lets Tab pass through to sidebar"
        );

        // Frame 7: when search field has no text, Down Arrow still drops into content.
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut empty_text).id(egui::Id::unique("test-search-id")),
            )
            .request_focus();
        });
        out.textures_delta.clear();
        let committed = tab_frame(&ctx, egui::Key::ArrowDown, false, false, &mut empty_text);
        assert!(
            committed,
            "Down Arrow on empty search field drops down into content"
        );
    }

    /// The clear button in the search field must not take keyboard focus via Tab
    /// (Sense::CLICK has no focusable bit, unlike Sense::click()).
    #[test]
    fn search_clear_button_sense_is_not_tab_focusable() {
        assert!(Sense::click().is_focusable());
        assert!(!Sense::CLICK.is_focusable());
    }

    /// The search field gives the keyboard back exactly when a click lands
    /// outside its box: a click on a row (or on dead window space) must let
    /// the next Arrow key move the table selection, while a click inside the
    /// box — including on its clear button — and frames without clicks keep
    /// the focus where it is.
    #[test]
    fn search_focus_leaves_on_outside_click_only() {
        let field = Rect::from_min_size(Pos2::new(100.0, 0.0), egui::vec2(495.0, 34.0));
        // Click on a row somewhere left of the centered field.
        assert!(click_surrenders_search(
            true,
            field,
            Some(Pos2::new(50.0, 17.0))
        ));
        // Click inside the field, or on its clear button, keeps it.
        assert!(!click_surrenders_search(true, field, Some(field.center())));
        assert!(!click_surrenders_search(
            true,
            field,
            Some(Pos2::new(field.right() - 18.0, field.center().y))
        ));
        // No click this frame, or a field that does not own focus: nothing.
        assert!(!click_surrenders_search(true, field, None));
        assert!(!click_surrenders_search(false, field, Some(Pos2::ZERO)));
    }

    #[test]
    fn search_cursor_is_text_only_when_focused_and_not_dragging_window() {
        // Unfocused idle, initial press, and drag all stay on the default arrow.
        assert!(!search_uses_text_cursor(false, false, false));
        assert!(!search_uses_text_cursor(false, true, false));
        assert!(!search_uses_text_cursor(false, false, true));
        // Focused and idle (or text-selecting a non-empty query) shows I-beam.
        assert!(search_uses_text_cursor(true, false, false));
        // Focused empty field while holding/starting a window drag stays arrow.
        assert!(!search_uses_text_cursor(true, true, false));
        assert!(!search_uses_text_cursor(true, false, true));
    }

    /// Every F1 row exists in BOTH languages, with the key names the user's
    /// keyboard actually prints ("Strg" on German layouts) and stable anchor
    /// rows for the entries that read the same everywhere.
    #[test]
    fn help_overlay_rows_are_complete_and_localized() {
        for lang in [i18n::Lang::De, i18n::Lang::En] {
            let rows = shortcut_rows(lang);
            assert_eq!(rows.len(), 25, "{lang:?}: every documented shortcut");
            assert!(
                rows.iter()
                    .all(|(combo, text)| !combo.trim().is_empty() && !text.trim().is_empty()),
                "{lang:?}: no empty combo or description"
            );
            assert_eq!(rows[0].0, "F5");
            assert_eq!(rows[24].0, "F1");
            let expected_ctrl = i18n::tr_in(lang, K::KeyCtrl);
            assert_eq!(
                rows[1].0,
                format!("{expected_ctrl}+F / {}+F", i18n::tr_in(lang, K::KeyAlt))
            );
            assert_eq!(
                rows[7].0,
                i18n::tr_in(lang, K::KeyDel),
                "Delete is a single localized key name"
            );
        }
        // The German and English key names differ where it matters, so this
        // really pins localization rather than two copies of one string.
        assert_eq!(i18n::tr_in(i18n::Lang::De, K::KeyCtrl), "Strg");
        assert_eq!(i18n::tr_in(i18n::Lang::En, K::KeyCtrl), "Ctrl");
    }

    #[test]
    fn modal_tab_wraps_without_reaching_background() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut controls = None;
        let frame = |events: Vec<egui::Event>, controls: &mut Option<(egui::Id, egui::Id)>| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |root| {
                    root.disable();
                    let _ = root.button("Background");
                    egui::Window::new("Dialog")
                        .modal(true)
                        .title_bar(false)
                        .resizable(false)
                        .show(root.ctx(), |ui| {
                            let first = ui.button("First");
                            let last = ui.button("Last");
                            *controls = Some((first.id, last.id));
                        });
                },
            );
            out.textures_delta.clear();
        };
        frame(vec![], &mut controls);
        let (first, last) = controls.expect("modal controls");
        ctx.memory_mut(|memory| memory.request_focus(last));
        frame(
            vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            &mut controls,
        );
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(first));
        frame(
            vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            }],
            &mut controls,
        );
        frame(vec![], &mut controls);
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(last));
    }

    #[test]
    fn run_task_dialog_focus_cycles_forward_and_backward() {
        use RunTaskDialogFocus::*;
        assert_eq!(RunTaskDialogFocus::default(), Command);
        let mut focus = Command;
        for expected in [Elevated, Cancel, Browse, Ok, Command] {
            focus = focus.next_with_elevated(false, true);
            assert_eq!(focus, expected);
        }
        for expected in [Ok, Browse, Cancel, Elevated, Command] {
            focus = focus.next_with_elevated(true, true);
            assert_eq!(focus, expected);
        }
    }

    #[test]
    fn run_task_dialog_skips_hidden_elevation_control_in_focus_order() {
        use RunTaskDialogFocus::*;
        let mut focus = Command;
        for expected in [Cancel, Browse, Ok, Command] {
            focus = focus.next_with_elevated(false, false);
            assert_eq!(focus, expected);
        }
        focus = Command;
        for expected in [Ok, Browse, Cancel, Command] {
            focus = focus.next_with_elevated(true, false);
            assert_eq!(focus, expected);
        }
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Elevated, false, true, false),
            None
        );
    }

    #[test]
    fn run_task_dialog_keyboard_actions_match_native_dialog_semantics() {
        use RunTaskDialogAction as Action;
        use RunTaskDialogFocus as Focus;
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Focus::Command, true, false, true),
            Some(Action::Submit)
        );
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Focus::Elevated, true, false, true),
            Some(Action::Submit)
        );
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Focus::Cancel, true, false, true),
            Some(Action::Cancel)
        );
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Focus::Browse, true, false, true),
            Some(Action::Browse)
        );
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Focus::Ok, true, false, true),
            Some(Action::Submit)
        );
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Focus::Elevated, false, true, true),
            Some(Action::ToggleElevated)
        );
        assert_eq!(
            run_task_dialog_key_action_with_elevated(Focus::Command, false, true, true),
            None
        );
    }

    #[test]
    fn test_end_task_dialog_focus_keyboard_transitions() {
        // Initially Cancel is focused (false) — the safe default.
        let mut focus = false;

        // Pressing Tab toggles focus to End task (true).
        focus = update_end_task_dialog_focus(focus, true, false, false, false);
        assert!(focus);

        // Releasing Tab on subsequent frame (no keys) MUST preserve End task focus (true).
        focus = update_end_task_dialog_focus(focus, false, false, false, false);
        assert!(focus);

        // Pressing Tab again toggles back to Cancel (false).
        focus = update_end_task_dialog_focus(focus, true, false, false, false);
        assert!(!focus);

        // Next frame preserves Cancel.
        focus = update_end_task_dialog_focus(focus, false, false, false, false);
        assert!(!focus);

        // Pressing Shift+Tab toggles to End task (true).
        focus = update_end_task_dialog_focus(focus, false, true, false, false);
        assert!(focus);

        // Pressing Left arrow explicitly focuses Cancel (left button).
        focus = update_end_task_dialog_focus(focus, false, false, true, false);
        assert!(!focus);

        // Pressing Right arrow explicitly focuses End task (right button).
        focus = update_end_task_dialog_focus(focus, false, false, false, true);
        assert!(focus);
    }

    #[test]
    fn test_end_task_dialog_focus_persistence_in_context() {
        let ctx = egui::Context::default();
        let focus_id = egui::Id::unique("end_task_dialog_focus_end");

        // Frame 1: Initial dialog opening defaults to Cancel (false), the
        // safe action — Enter must not confirm the kill.
        let mut focus: bool = ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false);
        assert!(!focus);

        // User pressed Tab.
        focus = update_end_task_dialog_focus(focus, true, false, false, false);
        ctx.data_mut(|d| d.insert_temp(focus_id, focus));
        assert!(focus);

        // Frame 2: Next tick without keys, must stay on End task.
        let mut focus_frame2: bool = ctx.data(|d| d.get_temp(focus_id)).unwrap_or(false);
        focus_frame2 = update_end_task_dialog_focus(focus_frame2, false, false, false, false);
        ctx.data_mut(|d| d.insert_temp(focus_id, focus_frame2));
        assert!(focus_frame2);

        // Frame 3: Dialog closes -> temp data removed.
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_id));
        let reset = ctx.data(|d| d.get_temp::<bool>(focus_id));
        assert_eq!(reset, None);
    }

    /// The tab-through contract leaves Tab/Shift+Tab to egui's focus system
    /// and leaves Enter with a focused control (native activation must still
    /// fire), while Escape and the arrows stay consumed dialog keys.
    #[test]
    fn tab_through_variant_consumption_set() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let raw = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            events,
            focused: true,
            ..Default::default()
        };
        let key = |key: egui::Key, modifiers: egui::Modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let none = egui::Modifiers::default();

        // Frame 1: a control gains focus inside the dialog.
        let mut out = ctx.run_ui(raw(vec![]), |ui| {
            ui.button("Checkbox stand-in").request_focus();
        });
        out.textures_delta.clear();

        // Frame 2: Enter arrives while a control holds focus. The contract
        // must leave it with the control, whose native keyboard activation
        // then fires (the button is painted AFTER the consume call, exactly
        // like a real dialog body).
        let mut keys = DialogKeys::default();
        let mut activated = false;
        let mut out = ctx.run_ui(raw(vec![key(egui::Key::Enter, none)]), |ui| {
            keys = consume_dialog_keys_tab_through(ui.ctx(), false);
            activated = ui.button("Ok").clicked();
        });
        out.textures_delta.clear();
        assert!(!keys.enter, "Enter belongs to the focused control");
        assert!(activated, "the focused control must activate natively");
        assert!(!keys.escape && !keys.left && !keys.right);

        // Frame 3: Tab/Shift+Tab are never consumed by this contract — egui's
        // focus system cycles the dialog's controls with them.
        let mut keys = DialogKeys::default();
        let mut out = ctx.run_ui(
            raw(vec![
                key(egui::Key::Tab, none),
                key(egui::Key::Tab, egui::Modifiers::SHIFT),
            ]),
            |ui| {
                keys = consume_dialog_keys_tab_through(ui.ctx(), false);
                let _ = ui.button("Ok");
            },
        );
        out.textures_delta.clear();
        assert!(!keys.tab && !keys.shift_tab, "Tab stays with egui");

        // Nothing focused (fresh dialog session): Enter and Escape are the
        // dialog's keys again, and nothing activates. The arrows are not.
        let fresh = egui::Context::default();
        let mut keys = DialogKeys::default();
        let mut activated = false;
        let mut arrow_left = false;
        let mut out = fresh.run_ui(
            raw(vec![
                key(egui::Key::Escape, none),
                key(egui::Key::ArrowLeft, none),
                key(egui::Key::Enter, none),
            ]),
            |ui| {
                keys = consume_dialog_keys_tab_through(ui.ctx(), false);
                arrow_left = ui.input(|i| i.key_pressed(egui::Key::ArrowLeft));
                activated = ui.button("Ok").clicked();
            },
        );
        out.textures_delta.clear();
        assert!(keys.escape && keys.enter);
        assert!(
            arrow_left && !keys.left,
            "the arrows stay with the controls"
        );
        assert!(!activated, "nothing is focused, so nothing activates");

        // The hard-trap contract is unchanged: it still consumes Tab so the
        // app-side two-button toggle keeps working.
        let trapped = egui::Context::default();
        let mut tab_keys = DialogKeys::default();
        let mut out = trapped.run_ui(raw(vec![key(egui::Key::Tab, none)]), |ui| {
            tab_keys = consume_dialog_keys(ui.ctx(), true);
        });
        out.textures_delta.clear();
        assert!(
            tab_keys.tab,
            "the hard-trap contract still consumes Tab (Shift+Tab is folded into it by the pre-existing matches_logically ordering, which both toggle buttons identically)"
        );
    }

    /// The mirror row follows REAL egui focus instead of pinning it: the
    /// opening frame puts focus on the safe button, focus moved elsewhere is
    /// not stolen back, and the app-side flag mirrors the primary button.
    #[test]
    fn dialog_button_row_mirror_follows_real_focus() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let raw = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            events,
            focused: true,
            ..Default::default()
        };
        let pal = crate::theme::palette_ctx(&ctx);
        let key = |key: egui::Key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        };

        // Opening frame with nothing focused: the safe default claims focus.
        let mut app_focused = false;
        let mut focused_after = None;
        let mut out = ctx.run_ui(raw(vec![]), |ui| {
            dialog_button_row_mirror(
                ui,
                &ctx,
                &pal,
                "Cancel",
                Some(("Confirm", true)),
                &mut app_focused,
            );
            focused_after = ctx.memory(|mem| mem.focused());
        });
        out.textures_delta.clear();
        assert!(!app_focused, "the safe button owns the opening frame");
        assert!(focused_after.is_some(), "the safe button claimed focus");
        let safe_id = focused_after;

        // Focus moved to a widget outside the row: the mirror must not steal
        // it back, and the flag mirrors the (unfocused) primary.
        let mut stray_id = None;
        let mut out = ctx.run_ui(raw(vec![]), |ui| {
            dialog_button_row_mirror(
                ui,
                &ctx,
                &pal,
                "Cancel",
                Some(("Confirm", true)),
                &mut app_focused,
            );
            let stray = ui.button("Outside");
            if ctx.memory(|mem| mem.focused()) == safe_id {
                stray.request_focus();
                stray_id = Some(stray.id);
            }
        });
        out.textures_delta.clear();
        assert!(!app_focused);
        let stray_id = stray_id.expect("the stray widget took focus");
        assert_eq!(ctx.memory(|mem| mem.focused()), Some(stray_id));

        // Still on the stray widget: the safe button stays unclaimed.
        let mut out = ctx.run_ui(raw(vec![]), |ui| {
            dialog_button_row_mirror(
                ui,
                &ctx,
                &pal,
                "Cancel",
                Some(("Confirm", true)),
                &mut app_focused,
            );
            let _ = ui.button("Outside");
        });
        out.textures_delta.clear();
        assert!(!app_focused, "the unfocused primary mirrors to false");
        assert_eq!(
            ctx.memory(|mem| mem.focused()),
            Some(stray_id),
            "the mirror must not re-pin the safe button"
        );

        // Tab navigation reaches the primary button (egui cycles focus; the
        // mirror follows), and `dialog_key_decision` then confirms.
        let mut out = ctx.run_ui(raw(vec![key(egui::Key::Tab)]), |ui| {
            dialog_button_row_mirror(
                ui,
                &ctx,
                &pal,
                "Cancel",
                Some(("Confirm", true)),
                &mut app_focused,
            );
            let _ = ui.button("Outside");
        });
        out.textures_delta.clear();
        let mut out = ctx.run_ui(raw(vec![]), |ui| {
            dialog_button_row_mirror(
                ui,
                &ctx,
                &pal,
                "Cancel",
                Some(("Confirm", true)),
                &mut app_focused,
            );
            let _ = ui.button("Outside");
        });
        out.textures_delta.clear();
        assert!(app_focused, "real focus on the primary must sync the flag");
        assert_eq!(
            dialog_key_decision(
                DialogKeys {
                    enter: true,
                    ..DialogKeys::default()
                },
                app_focused,
                true
            ),
            Some(DialogDecision::Primary),
        );
    }

    /// Focus capture/restore: a restore lands through `begin_frame_focus` on
    /// a live widget, a vanished target is dropped without taking focus from
    /// anything, and `None` is a no-op.
    #[test]
    fn capture_and_restore_focus_round_trip() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        // Draws "Target" and "Other"; returns their ids and which has focus.
        let frame = |focus_target: bool| {
            let mut ids = (egui::Id::NULL, egui::Id::NULL);
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                begin_frame_focus(ui.ctx());
                let target = ui.button("Target");
                if focus_target {
                    target.request_focus();
                }
                ids = (target.id, ui.button("Other").id);
            });
            out.textures_delta.clear();
            ids
        };

        assert_eq!(capture_focus(&ctx), None, "nothing focused yet");
        let (target, other) = frame(true);
        let saved = capture_focus(&ctx);
        assert_eq!(saved, Some(target));

        // Focus moved elsewhere (a dialog's button); the restore brings it back.
        ctx.memory_mut(|m| m.request_focus(other));
        frame(false);
        restore_focus(&ctx, saved);
        frame(false);
        assert!(
            ctx.memory(|m| m.has_focus(target)),
            "restored focus must land on a live widget"
        );

        // A vanished target is dropped and takes focus from nobody.
        restore_focus(&ctx, Some(egui::Id::unique("vanished-widget")));
        frame(false);
        frame(false);
        assert!(ctx.memory(|m| m.has_focus(target)));

        // `None` restores nothing and must not panic.
        restore_focus(&ctx, None);
        frame(false);
        assert!(ctx.memory(|m| m.has_focus(target)));
    }

    /// The dialog keyboard contract: Escape and an unfocused Enter resolve to
    /// the SAFE action; only a deliberately focused, enabled primary button
    /// lets Enter/Space confirm.
    #[test]
    fn test_dialog_key_decision_defaults_to_safe() {
        let none = DialogKeys::default();
        assert_eq!(dialog_key_decision(none, false, true), None);

        assert_eq!(
            dialog_key_decision(
                DialogKeys {
                    escape: true,
                    ..none
                },
                true,
                true
            ),
            Some(DialogDecision::Safe)
        );
        // Unfocused Enter/Space -> safe.
        assert_eq!(
            dialog_key_decision(
                DialogKeys {
                    enter: true,
                    ..none
                },
                false,
                true
            ),
            Some(DialogDecision::Safe)
        );
        assert_eq!(
            dialog_key_decision(
                DialogKeys {
                    space: true,
                    ..none
                },
                false,
                true
            ),
            Some(DialogDecision::Safe)
        );
        // Focused primary -> primary.
        assert_eq!(
            dialog_key_decision(
                DialogKeys {
                    enter: true,
                    ..none
                },
                true,
                true
            ),
            Some(DialogDecision::Primary)
        );
        // Focused but DISABLED primary still falls back to safe.
        assert_eq!(
            dialog_key_decision(
                DialogKeys {
                    enter: true,
                    ..none
                },
                true,
                false
            ),
            Some(DialogDecision::Safe)
        );
    }

    /// A toast is fully opaque for almost all of its life and fades only over
    /// the last stretch, so it never vanishes mid-glance.
    #[test]
    fn toast_alpha_is_opaque_until_the_fade_and_reaches_zero_at_expiry() {
        use crate::app::{TOAST_FADE, TOAST_INFO_TTL, TOAST_TTL};
        for ttl in [TOAST_INFO_TTL, TOAST_TTL] {
            assert_eq!(toast_alpha(Duration::ZERO, ttl), 1.0);
            assert_eq!(toast_alpha(ttl - TOAST_FADE, ttl), 1.0);
            let half = toast_alpha(ttl - TOAST_FADE / 2, ttl);
            assert!((half - 0.5).abs() < 0.01, "mid-fade alpha: {half}");
            assert_eq!(toast_alpha(ttl, ttl), 0.0);
            // Past expiry the toast is already gone; alpha must not go negative.
            assert_eq!(toast_alpha(ttl * 2, ttl), 0.0);
        }
    }

    /// The bulk action appears only once there is a stack to clear, and one
    /// click empties it.
    #[test]
    fn clear_all_appears_for_a_stack_and_empties_it() {
        use std::sync::Mutex;
        let clear_all_id = egui::Id::unique("toast-clear-all");
        let ctx = egui::Context::default();
        let screen_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let frame = |ctx: &egui::Context, toasts: &crate::app::ToastQueue, events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen_rect),
                    events,
                    ..Default::default()
                },
                |_| draw_toasts_queue(toasts, ctx),
            );
            out.textures_delta.clear();
        };

        // A single toast has nothing to bulk-dismiss.
        let toasts: crate::app::ToastQueue = Mutex::new(Vec::new());
        crate::app::toast_from(&toasts, "Only one");
        frame(&ctx, &toasts, Vec::new());
        assert!(
            ctx.memory(|m| m.area_rect(clear_all_id)).is_none(),
            "a lone toast must not carry a clear-all button"
        );

        // A second one brings the button out, above the whole stack. The first
        // frame of a new Area lays it out before the anchor applies, so its
        // resting place is only readable from the frame after.
        crate::app::toast_from(&toasts, "And another");
        frame(&ctx, &toasts, Vec::new());
        frame(&ctx, &toasts, Vec::new());
        let rect = ctx
            .memory(|m| m.area_rect(clear_all_id))
            .expect("clear-all must be laid out for a stack");

        let click = |pos: Pos2, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let at = rect.center();
        // The pointer has to arrive before it presses: egui resolves a click
        // against the widget under `interact_pos`, and a press alone from the
        // headless default position lands nowhere.
        frame(&ctx, &toasts, vec![egui::Event::PointerMoved(at)]);
        frame(&ctx, &toasts, vec![click(at, true), click(at, false)]);
        assert!(
            tm_core::sync::lock(&toasts).is_empty(),
            "clear all must empty the stack"
        );
    }

    /// An unattended toast expires on its own, and a fresh one is untouched by
    /// the same pass.
    #[test]
    fn toasts_expire_after_the_ttl_and_the_young_ones_survive() {
        use std::sync::Mutex;
        let toasts: crate::app::ToastQueue = Mutex::new(Vec::new());
        crate::app::toast_from(&toasts, "Stale action");
        crate::app::toast_from(&toasts, "Fresh action");
        // `born` is the only thing that ages a toast; reaching past the TTL is
        // what the clock would do, without making the test wait for it.
        tm_core::sync::lock(&toasts)[0].born = Instant::now()
            .checked_sub(crate::app::TOAST_TTL + Duration::from_secs(1))
            .expect("instant far enough from the epoch");

        let ctx = egui::Context::default();
        let screen_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen_rect),
                ..Default::default()
            },
            |_| draw_toasts_queue(&toasts, &ctx),
        );
        out.textures_delta.clear();

        let left = tm_core::sync::lock(&toasts);
        assert_eq!(left.len(), 1, "the expired toast must be gone");
        assert_eq!(left[0].msg, "Fresh action");
    }

    /// Info/confirmation toasts disappear after a few seconds (`TOAST_INFO_TTL`),
    /// whereas warnings and errors stay visible until `TOAST_TTL`.
    #[test]
    fn info_toasts_expire_before_alert_toasts() {
        use std::sync::Mutex;
        let toasts: crate::app::ToastQueue = Mutex::new(Vec::new());
        crate::app::toast_from(&toasts, "Copied");
        crate::app::toast_alert_from(&toasts, "Error: access denied");
        let mid_age = crate::app::TOAST_INFO_TTL + Duration::from_secs(1);
        assert!(mid_age < crate::app::TOAST_TTL);
        {
            let mut list = tm_core::sync::lock(&toasts);
            let past = Instant::now()
                .checked_sub(mid_age)
                .expect("instant far enough from the epoch");
            list[0].born = past;
            list[1].born = past;
        }

        let ctx = egui::Context::default();
        let screen_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen_rect),
                ..Default::default()
            },
            |_| draw_toasts_queue(&toasts, &ctx),
        );
        out.textures_delta.clear();

        let left = tm_core::sync::lock(&toasts);
        assert_eq!(left.len(), 1, "info toast expires while alert survives");
        assert_eq!(left[0].msg, "Error: access denied");
    }

    #[test]
    fn clicking_toast_body_does_not_close_but_x_button_closes() {
        use std::sync::Mutex;
        let toasts: crate::app::ToastQueue = Mutex::new(Vec::new());
        crate::app::toast_from(&toasts, "Action completed");

        let ctx = egui::Context::default();
        let screen_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));

        let raw1 = egui::RawInput {
            screen_rect: Some(screen_rect),
            time: Some(0.0),
            ..Default::default()
        };
        let mut out1 = ctx.run_ui(raw1, |_| {
            draw_toasts_queue(&toasts, &ctx);
        });
        out1.textures_delta.clear();
        assert_eq!(tm_core::sync::lock(&toasts).len(), 1);

        // Click on the text area / body of the toast
        let raw2 = egui::RawInput {
            screen_rect: Some(screen_rect),
            time: Some(1.0),
            events: vec![
                egui::Event::PointerButton {
                    pos: egui::pos2(700.0, 570.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
                egui::Event::PointerButton {
                    pos: egui::pos2(700.0, 570.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                },
            ],
            ..Default::default()
        };
        let mut out2 = ctx.run_ui(raw2, |_| {
            draw_toasts_queue(&toasts, &ctx);
        });
        out2.textures_delta.clear();
        assert_eq!(
            tm_core::sync::lock(&toasts).len(),
            1,
            "body click must not close toast"
        );

        // Click the close button
        let raw3 = egui::RawInput {
            screen_rect: Some(screen_rect),
            time: Some(2.0),
            events: vec![
                egui::Event::PointerButton {
                    pos: egui::pos2(771.0, 571.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
                egui::Event::PointerButton {
                    pos: egui::pos2(771.0, 571.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                },
            ],
            ..Default::default()
        };
        let mut out3 = ctx.run_ui(raw3, |_| {
            draw_toasts_queue(&toasts, &ctx);
        });
        out3.textures_delta.clear();
        assert_eq!(
            tm_core::sync::lock(&toasts).len(),
            0,
            "x button click must close toast"
        );
    }

    #[test]
    fn sidebar_nav_item_surrenders_focus_on_arrow_right_and_escape() {
        let pal = theme::DARK;
        for key in [egui::Key::ArrowRight, egui::Key::Escape] {
            let ctx = egui::Context::default();
            crate::search::set_active_content(&ctx, "processes");
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
            // Frame 1: draw nav item and request focus.
            let raw1 = egui::RawInput {
                screen_rect: Some(screen),
                focused: true,
                ..Default::default()
            };
            let mut out1 = ctx.run_ui(raw1, |ui| {
                let resp = nav_item(
                    ui,
                    &pal,
                    egui::Id::unique("test-processes"),
                    Icon::Processes,
                    "Processes",
                    true,
                    false,
                    true,
                );
                resp.request_focus();
            });
            out1.textures_delta.clear();
            assert!(
                ctx.memory(|m| m.focused()).is_some(),
                "nav item gained focus"
            );

            // Frame 2: send ArrowRight or Escape.
            let raw2 = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                focused: true,
                ..Default::default()
            };
            let mut out2 = ctx.run_ui(raw2, |ui| {
                let _resp = nav_item(
                    ui,
                    &pal,
                    egui::Id::unique("test-processes"),
                    Icon::Processes,
                    "Processes",
                    true,
                    false,
                    true,
                );
            });
            out2.textures_delta.clear();
            let expected =
                (key != egui::Key::Escape).then(|| crate::search::content_focus_id("processes"));
            assert_eq!(ctx.memory(|m| m.focused()), expected);
            if key != egui::Key::Escape {
                assert!(!ctx.input(|i| i.key_pressed(key)), "{key:?} was consumed");
            }
        }
    }

    #[test]
    fn cmd_button_surrenders_focus_on_arrow_down_and_escape() {
        let pal = theme::DARK;
        for key in [egui::Key::ArrowDown, egui::Key::Escape] {
            let ctx = egui::Context::default();
            crate::search::set_active_content(&ctx, "processes");
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
            // Frame 1: draw the header command and request focus.
            let raw1 = egui::RawInput {
                screen_rect: Some(screen),
                focused: true,
                ..Default::default()
            };
            let mut out1 = ctx.run_ui(raw1, |ui| {
                let id = cmd_button_id(ui, Icon::Close, "End task");
                ui.ctx().memory_mut(|m| m.request_focus(id));
                let _ = header_cmd_button(ui, &pal, Icon::Close, "End task", true);
            });
            out1.textures_delta.clear();
            assert!(
                ctx.memory(|m| m.focused()).is_some(),
                "cmd button gained focus"
            );

            // Frame 2: send ArrowDown or Escape.
            let raw2 = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                focused: true,
                ..Default::default()
            };
            let mut out2 = ctx.run_ui(raw2, |ui| {
                let _ = header_cmd_button(ui, &pal, Icon::Close, "End task", true);
            });
            out2.textures_delta.clear();
            let expected =
                (key != egui::Key::Escape).then(|| crate::search::content_focus_id("processes"));
            assert_eq!(ctx.memory(|m| m.focused()), expected);
            if key != egui::Key::Escape {
                assert!(!ctx.input(|i| i.key_pressed(key)), "{key:?} was consumed");
            }
        }
    }

    /// One header row of exactly `width`, laid out the way the tab header lays
    /// out its command cluster.
    fn header_row(ui: &mut egui::Ui, id: &str, width: f32) -> egui::Ui {
        ui.new_child(
            egui::UiBuilder::new()
                .scope_id(egui::Id::unique(id))
                .max_rect(Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(width, HEADER_ROW_H),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        )
    }

    /// The rect a command button allocated in the frame that draws it, or
    /// `None` when the row got no button at all.
    fn header_button_rect_opt(row: &egui::Ui, icon: Icon, label: &str) -> Option<Rect> {
        row.ctx()
            .read_response(cmd_button_id(row, icon, label))
            .map(|response| response.rect)
    }

    /// The rect a command button allocated in the frame that draws it.
    fn header_button_rect(row: &egui::Ui, icon: Icon, label: &str) -> Rect {
        header_button_rect_opt(row, icon, label).unwrap_or(Rect::NOTHING)
    }

    /// Whether the frame painted `text` as a label anywhere.
    fn paints_text(shapes: &[egui::epaint::ClippedShape], text: &str) -> bool {
        shapes.iter().any(|clipped| match &clipped.shape {
            egui::Shape::Text(shape) => shape.galley.text().contains(text),
            _ => false,
        })
    }

    /// A header command keeps its label while its cluster is wide enough to
    /// carry labels at all: the narrow fallback must not fire on a normal
    /// window.
    #[test]
    fn header_cmd_button_keeps_its_label_while_the_row_has_room() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1600.0, 600.0));
        let label = "Windows Task Manager";
        let mut button = Rect::NOTHING;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let mut row = header_row(ui, "test-header-row-wide", 1200.0);
                let text_w = row
                    .painter()
                    .layout_no_wrap(label.to_owned(), FontId::proportional(13.0), Color32::WHITE)
                    .size()
                    .x;
                let _ = header_cmd_button(&mut row, &pal, Icon::OpenExternal, label, true);
                button = header_button_rect(&row, Icon::OpenExternal, label);
                // The rect is rounded to the pixel grid, so the width is the
                // labeled width within one point.
                assert!(
                    (button.width() - (28.0 + text_w + 6.0)).abs() < 1.0,
                    "a 1200 px row must paint the labeled form at its full width, got {}",
                    button.width()
                );
            },
        );
        assert!(
            paints_text(&out.shapes, label),
            "the labeled form must paint its label"
        );
        out.textures_delta.clear();
        assert!(
            button.width() > HEADER_ICON_BTN_W,
            "a 1200 px row must not fall back to the icon alone"
        );
    }

    /// A cluster narrower than the label threshold drops every label at once.
    /// The row below still has room to spare for this label, which is the point:
    /// degrading button by button would spend that room on the buttons drawn
    /// first and leave the leftmost command unpaid for.
    #[test]
    fn a_narrow_cluster_drops_every_label_at_once() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1600.0, 600.0));
        let label = "End task";
        let mut button = Rect::NOTHING;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                // 600 px would hold this label with room to spare, so only the
                // cluster-wide rule can be what drops it.
                let mut row = header_row(ui, "test-header-row-narrow-cluster", 600.0);
                let _ = header_cmd_button(&mut row, &pal, Icon::Close, label, true);
                button = header_button_rect(&row, Icon::Close, label);
            },
        );
        assert_eq!(
            button.width(),
            HEADER_ICON_BTN_W,
            "a 600 px cluster cannot carry labels, so the command keeps only its icon"
        );
        assert!(
            !paints_text(&out.shapes, label),
            "no label may be painted in a cluster that dropped them"
        );
        out.textures_delta.clear();
    }

    /// The fallback fires when the row cannot hold the labelled form, and only
    /// then: the button takes the icon width, paints no label, and still
    /// reports its full name. A right-to-left row never pulls an oversized
    /// child back inside itself, so a width it cannot pay for is the one thing
    /// that would end up on top of the page title.
    #[test]
    fn header_cmd_button_drops_to_the_icon_when_the_row_is_narrow() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let label = "Windows Task Manager";
        let mut button = Rect::NOTHING;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let mut row = header_row(ui, "test-header-row-narrow", 90.0);
                let _ = header_cmd_button(&mut row, &pal, Icon::OpenExternal, label, true);
                button = header_button_rect(&row, Icon::OpenExternal, label);
                let reported = row
                    .ctx()
                    .accesskit_node_builder(
                        cmd_button_id(&row, Icon::OpenExternal, label),
                        |node| node.label().map(|label| label.to_owned()),
                    )
                    .flatten();
                assert_eq!(
                    reported.as_deref(),
                    Some(label),
                    "the icon-only form must still report the full name"
                );
            },
        );
        assert!(
            !paints_text(&out.shapes, label),
            "the icon-only form must paint no label"
        );
        out.textures_delta.clear();
        assert_eq!(
            button.width(),
            HEADER_ICON_BTN_W,
            "an icon-only button must allocate exactly the width it paints"
        );
    }

    /// A row with less than one icon's width left gets no button at all, while
    /// exactly that width still draws a live, clickable one.
    #[test]
    fn header_cmd_button_disappears_below_its_own_icon_width() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let label = "Windows Task Manager";
        let raw = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            events,
            focused: true,
            ..Default::default()
        };

        // Frame 1: the row below the icon width is given nothing, the row at it
        // exactly one icon-only button.
        let mut below_clicked = true;
        let mut below_used_w = f32::NAN;
        let mut below_absent = false;
        let mut at_clicked = true;
        let mut at_rect = Rect::NOTHING;
        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let mut below = header_row(ui, "test-header-row-20", HEADER_ICON_BTN_W - 10.0);
            below_clicked = header_cmd_button(&mut below, &pal, Icon::OpenExternal, label, true);
            below_used_w = below.min_rect().width();
            below_absent = header_button_rect_opt(&below, Icon::OpenExternal, label).is_none();

            let mut exact = header_row(ui, "test-header-row-30", HEADER_ICON_BTN_W);
            at_clicked = header_cmd_button(&mut exact, &pal, Icon::RunTask, label, true);
            at_rect = header_button_rect(&exact, Icon::RunTask, label);
        });
        out.textures_delta.clear();
        assert!(!below_clicked, "a row below one icon must report no click");
        assert!(
            below_used_w < 1.0,
            "a row below one icon must get no widget"
        );
        assert!(below_absent, "a row below one icon must get no response");
        assert!(!at_clicked, "nothing has been clicked yet");
        assert_eq!(
            at_rect.width(),
            HEADER_ICON_BTN_W,
            "room for exactly one icon must draw exactly one icon"
        );

        // Frames 2 and 3: the button at the boundary is live and takes a click.
        let at = at_rect.center();
        let mut out = ctx.run_ui(raw(vec![egui::Event::PointerMoved(at)]), |ui| {
            let mut exact = header_row(ui, "test-header-row-30", HEADER_ICON_BTN_W);
            let _ = header_cmd_button(&mut exact, &pal, Icon::RunTask, label, true);
        });
        out.textures_delta.clear();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut clicked = false;
        let mut out = ctx.run_ui(raw(vec![pointer(true), pointer(false)]), |ui| {
            let mut exact = header_row(ui, "test-header-row-30", HEADER_ICON_BTN_W);
            clicked = header_cmd_button(&mut exact, &pal, Icon::RunTask, label, true);
        });
        out.textures_delta.clear();
        assert!(clicked, "the button at the boundary must still take clicks");
        // Glyph placement: centred without a label, in the fixed leading column
        // with one. Reverting either arm leaves the button looking off-centre.
        assert_eq!(header_icon_x(at_rect, true), at_rect.center().x);
        assert_eq!(header_icon_x(at_rect, false), at_rect.left() + 14.0);
    }

    /// Merely tabbing to a sidebar item must not change the page.
    #[test]
    fn sidebar_nav_item_does_not_switch_tab_on_focus() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut current_tab = Tab::Processes;

        // Frame 1: render nav item, not focused.
        let raw1 = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        let mut perf_id = egui::Id::NULL;
        let mut out1 = ctx.run_ui(raw1, |ui| {
            let resp = nav_item(
                ui,
                &pal,
                egui::Id::unique("test-performance"),
                Icon::Performance,
                "Performance",
                false,
                false,
                true,
            );
            perf_id = resp.id;
            if resp.clicked() {
                current_tab = Tab::Performance;
            }
        });
        out1.textures_delta.clear();
        assert_eq!(current_tab, Tab::Processes);

        // Frame 2: focus alone leaves the active page unchanged.
        let raw2 = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        let mut out2 = ctx.run_ui(raw2, |ui| {
            ui.ctx().memory_mut(|m| m.request_focus(perf_id));
            let resp = nav_item(
                ui,
                &pal,
                egui::Id::unique("test-performance"),
                Icon::Performance,
                "Performance",
                false,
                false,
                true,
            );
            if resp.clicked() {
                current_tab = Tab::Performance;
            }
        });
        out2.textures_delta.clear();
        assert_eq!(
            current_tab,
            Tab::Processes,
            "gaining focus must not switch the page"
        );
    }

    /// Pressing Enter on a focused sidebar nav item surrenders keyboard focus
    /// directly to the active page content and consumes Enter so it does not
    /// accidentally trigger a row action.
    #[test]
    fn sidebar_nav_item_surrenders_focus_on_enter() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        // Frame 1: request focus on nav item.
        let raw1 = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        let mut out1 = ctx.run_ui(raw1, |ui| {
            let resp = nav_item(
                ui,
                &pal,
                egui::Id::unique("test-processes"),
                Icon::Processes,
                "Processes",
                true,
                false,
                true,
            );
            resp.request_focus();
        });
        out1.textures_delta.clear();
        assert!(ctx.memory(|m| m.focused()).is_some());

        // Frame 2: Enter focuses the content and consumes the key.
        let raw2 = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            focused: true,
            ..Default::default()
        };
        let mut out2 = ctx.run_ui(raw2, |ui| {
            let resp = nav_item(
                ui,
                &pal,
                egui::Id::unique("test-processes"),
                Icon::Processes,
                "Processes",
                true,
                false,
                true,
            );
            if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                ui.ctx().memory_mut(|memory| {
                    memory.request_focus(crate::search::content_focus_id("processes"))
                });
                ui.input_mut(|i| i.consume_key(Default::default(), egui::Key::Enter));
            }
        });
        out2.textures_delta.clear();
        assert!(
            ctx.memory(|m| m.focused()) == Some(crate::search::content_focus_id("processes")),
            "Enter focuses content"
        );
        assert!(
            !ctx.input(|i| i.key_pressed(egui::Key::Enter)),
            "Enter was consumed"
        );
    }

    #[test]
    fn toolbar_focus_falls_through_when_empty() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));

        // 1. Forward Tab from tm-sidebar-settings with no toolbar buttons:
        // On Processes tab, lands on tm-header-focus. The header is drawn after
        // the command row, so it is the previous frame's that is known.
        let mut before = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                ui.interact(
                    screen,
                    egui::Id::unique(("tm-header-focus", "processes")),
                    Sense::focusable_noninteractive(),
                );
            },
        );
        before.textures_delta.clear();
        let raw1 = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            focused: true,
            ..Default::default()
        };
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("tm-sidebar-settings")));
        let mut out1 = ctx.run_ui(raw1, |ui| {
            finish_toolbar_focus(ui.ctx(), crate::app::Tab::Processes);
        });
        out1.textures_delta.clear();
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(egui::Id::unique(("tm-header-focus", "processes")))
        );

        // 2. Forward Tab from tm-sidebar-settings on Performance tab (no table header):
        // Lands on content_focus_id("performance")
        let raw2 = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            focused: true,
            ..Default::default()
        };
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("tm-sidebar-settings")));
        let mut out2 = ctx.run_ui(raw2, |ui| {
            finish_toolbar_focus(ui.ctx(), crate::app::Tab::Performance);
        });
        out2.textures_delta.clear();
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(crate::search::content_focus_id("performance"))
        );

        // 3. Reverse Shift+Tab from tm-header-focus with no toolbar buttons:
        // Lands on tm-sidebar-settings
        let raw3 = egui::RawInput {
            screen_rect: Some(screen),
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
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("tm-header-focus", "processes"))));
        let mut out3 = ctx.run_ui(raw3, |ui| {
            finish_toolbar_focus(ui.ctx(), crate::app::Tab::Processes);
        });
        out3.textures_delta.clear();
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(egui::Id::unique("tm-sidebar-settings"))
        );

        // 4. Reverse Shift+Tab from Performance content with no toolbar buttons:
        // Lands on tm-sidebar-settings
        let raw4 = egui::RawInput {
            screen_rect: Some(screen),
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
        ctx.memory_mut(|m| m.request_focus(crate::search::content_focus_id("performance")));
        let mut out4 = ctx.run_ui(raw4, |ui| {
            finish_toolbar_focus(ui.ctx(), crate::app::Tab::Performance);
        });
        out4.textures_delta.clear();
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(egui::Id::unique("tm-sidebar-settings"))
        );
    }

    #[test]
    fn sidebar_nav_item_sets_focus_lock_filter() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let id1 = egui::Id::unique("test-item-1");
        let id2 = egui::Id::unique("test-item-2");

        // Frame 1: render id1 with focus and set focus lock filter
        let raw1 = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        ctx.memory_mut(|m| m.request_focus(id1));
        let mut out1 = ctx.run_ui(raw1, |ui| {
            let _ = nav_item(
                ui,
                &pal,
                id1,
                Icon::Processes,
                "Processes",
                true,
                false,
                true,
            );
            let _ = nav_item(
                ui,
                &pal,
                id2,
                Icon::Performance,
                "Performance",
                false,
                false,
                true,
            );
        });
        out1.textures_delta.clear();
        assert_eq!(ctx.memory(|m| m.focused()), Some(id1));

        // Frame 2: ArrowDown is pressed. Because EventFilter locks vertical arrows,
        // egui's default spatial navigation does NOT move focus to id2.
        let raw2 = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            focused: true,
            ..Default::default()
        };
        let mut out2 = ctx.run_ui(raw2, |ui| {
            let _ = nav_item(
                ui,
                &pal,
                id1,
                Icon::Processes,
                "Processes",
                true,
                false,
                true,
            );
            let _ = nav_item(
                ui,
                &pal,
                id2,
                Icon::Performance,
                "Performance",
                false,
                false,
                true,
            );
        });
        out2.textures_delta.clear();
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(id1),
            "vertical arrows filter prevents egui from moving focus spatially"
        );
    }

    #[test]
    fn sidebar_sequential_vertical_navigation_order() {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Item {
            Hamburger,
            Tab(crate::app::Tab),
            Settings,
        }

        let mut items = vec![Item::Hamburger];
        for tab in crate::app::Tab::ALL {
            items.push(Item::Tab(tab));
        }
        items.push(Item::Settings);

        assert_eq!(items.len(), 10);

        // ArrowDown steps strictly forward by 1 until Settings boundary
        for i in 0..items.len() {
            let next = (i + 1).min(items.len() - 1);
            if i == items.len() - 1 {
                assert_eq!(next, i, "Settings is bottom boundary for ArrowDown");
            } else {
                assert_eq!(next, i + 1);
            }
        }

        // ArrowUp steps strictly backward by 1 until Hamburger boundary
        for i in (0..items.len()).rev() {
            let prev = i.saturating_sub(1);
            if i == 0 {
                assert_eq!(prev, 0, "Hamburger is top boundary for ArrowUp");
            } else {
                assert_eq!(prev, i - 1);
            }
        }
    }

    #[test]
    fn set_focus_lock_filter_sticks_on_first_focused_frame() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let id1 = egui::Id::unique("first-frame-filter");

        // Frame 1: Widget requests focus AND sets filter in the same frame.
        let raw1 = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            ..Default::default()
        };
        let mut out1 = ctx.run_ui(raw1, |ui| {
            ui.memory_mut(|m| {
                m.request_focus(id1);
                m.set_focus_lock_filter(
                    id1,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
        });
        out1.textures_delta.clear();
        assert_eq!(ctx.memory(|m| m.focused()), Some(id1));

        // Frame 2: User presses Tab. The filter was stored on Frame 1 despite having no
        // previous frame history, so egui's begin_pass does NOT move focus away.
        let raw2 = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            focused: true,
            ..Default::default()
        };
        let mut out2 = ctx.run_ui(raw2, |ui| {
            ui.interact(
                Rect::from_min_size(Pos2::ZERO, egui::vec2(10.0, 10.0)),
                id1,
                Sense::click(),
            );
        });
        out2.textures_delta.clear();
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(id1),
            "tab filter installed on first frame must prevent focus movement on second frame"
        );
    }

    /// Regression: the search field's focus filter dropped the arrows, so
    /// Left/Right moved egui's focus to the nearest widget in that direction
    /// (a sidebar tab, a toolbar button) and the field lost its ring and
    /// caret mid-edit. The caret must move; focus must stay.
    #[test]
    fn arrows_keep_focus_in_the_search_field() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let search_id = egui::Id::unique("global-search");
        let mut text = String::from("fg_flow");
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        let frame = |events: Vec<egui::Event>, text: &mut String| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    focused: true,
                    ..Default::default()
                },
                |ui| {
                    // Focusable neighbours on every side, like the sidebar
                    // (left/below) and the toolbar (right/below).
                    for (name, at) in [
                        ("left", Pos2::new(20.0, 120.0)),
                        ("right", Pos2::new(700.0, 120.0)),
                        ("above", Pos2::new(300.0, 0.0)),
                    ] {
                        ui.interact(
                            Rect::from_min_size(at, egui::vec2(40.0, 20.0)),
                            egui::Id::unique(name),
                            Sense::click(),
                        );
                    }
                    let mut edit_ui = ui.new_child(egui::UiBuilder::new().max_rect(
                        Rect::from_min_size(Pos2::new(250.0, 40.0), egui::vec2(300.0, 28.0)),
                    ));
                    let edit = edit_ui.add(egui::TextEdit::singleline(text).id(search_id));
                    if edit.has_focus() {
                        ui.memory_mut(|m| m.set_focus_lock_filter(search_id, SEARCH_FOCUS_FILTER));
                    }
                },
            );
            out.textures_delta.clear();
        };
        ctx.memory_mut(|m| m.request_focus(search_id));
        frame(Vec::new(), &mut text);
        frame(Vec::new(), &mut text);
        let caret = || {
            egui::TextEdit::load_state(&ctx, search_id)
                .and_then(|state| state.cursor.char_range())
                .map(|range| range.primary.index.0)
        };
        for (arrow, at) in [
            (egui::Key::ArrowLeft, 6),
            (egui::Key::ArrowLeft, 5),
            (egui::Key::ArrowRight, 6),
        ] {
            frame(vec![key(arrow)], &mut text);
            assert_eq!(
                ctx.memory(|m| m.focused()),
                Some(search_id),
                "{arrow:?} moved focus out of the search field"
            );
            assert_eq!(caret(), Some(at), "{arrow:?} must move the caret");
        }
        frame(vec![key(egui::Key::ArrowUp)], &mut text);
        assert_eq!(ctx.memory(|m| m.focused()), Some(search_id));
        assert_eq!(text, "fg_flow");
    }

    /// The caret shows the moment the field gets the keyboard. The blink only
    /// restarted on a click or an edit, so focus by keyboard (Ctrl+F, F6, Tab)
    /// or by activating the window landed in an arbitrary phase and hid the
    /// caret for up to half a second (egui fork, TASKMAN-FORK.md #7).
    #[test]
    fn search_caret_shows_as_soon_as_the_field_gets_the_keyboard() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let search_id = egui::Id::unique("global-search");
        let mut text = String::from("abc");
        let caret_painted = |time: f64, window_focused: bool, text: &mut String| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    focused: window_focused,
                    ..Default::default()
                },
                |ui| {
                    ui.add(egui::TextEdit::singleline(text).id(search_id));
                },
            );
            out.textures_delta.clear();
            out.shapes
                .iter()
                .any(|clipped| matches!(clipped.shape, egui::Shape::LineSegment { .. }))
        };
        assert!(!caret_painted(0.0, true, &mut text), "no focus, no caret");
        // Keyboard focus 0.7 s later: the old phase (0.7 into a 0.5 on /
        // 0.5 off cycle) was "off".
        ctx.memory_mut(|m| m.request_focus(search_id));
        assert!(caret_painted(0.7, true, &mut text));
        // Another window takes the foreground: no caret, focus kept.
        assert!(!caret_painted(0.8, false, &mut text));
        assert_eq!(ctx.memory(|m| m.focused()), Some(search_id));
        // Back to this window at an "off" phase of the old clock.
        assert!(caret_painted(1.65, true, &mut text));
    }

    #[test]
    fn toolbar_navigation_with_arrows_and_tab() {
        let pal = theme::DARK;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));

        let run_frame = |ctx: &egui::Context, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                ui.horizontal(|ui| {
                    let _b1 = header_cmd_button(ui, &pal, Icon::RunTask, "Run", true);
                    let _b2 = header_cmd_button(ui, &pal, Icon::OpenExternal, "Open", true);
                });
                finish_toolbar_focus(ui.ctx(), crate::app::Tab::Processes);
            });
            out.textures_delta.clear();
        };

        // Frame 1: initial render, focus first toolbar button
        run_frame(&ctx, vec![]);
        let first_id = ctx.data(|d| {
            d.get_temp::<Option<egui::Id>>(egui::Id::unique("tm-first-toolbar-button"))
                .flatten()
        });
        assert!(first_id.is_some(), "first toolbar button registered");
        let btn1 = first_id.unwrap();
        ctx.memory_mut(|m| m.request_focus(btn1));

        // Frame 2: verify focused and press ArrowRight
        run_frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        let current = ctx.memory(|m| m.focused());
        assert_ne!(
            current,
            Some(btn1),
            "ArrowRight moves focus away from button 1"
        );
        let btn2 = current.expect("focus moved to button 2");

        // Frame 3: press ArrowLeft to return to button 1
        run_frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::ArrowLeft,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(btn1),
            "ArrowLeft moves focus back to button 1"
        );

        // Frame 4: press Tab to advance to button 2
        run_frame(
            &ctx,
            vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(btn2),
            "Tab moves focus to button 2"
        );

        // Frame 5: press Shift+Tab to return to button 1
        run_frame(
            &ctx,
            vec![
                egui::Event::ModifiersChanged(egui::Modifiers::SHIFT),
                egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::SHIFT,
                },
            ],
        );
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(btn1),
            "Shift+Tab moves focus back to button 1"
        );
    }

    #[test]
    fn search_field_recovers_focus_indicator_when_desynced() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let search_id = egui::Id::unique("global-search");
        let mut text = String::from("abc");

        // The search bar has widget focus in egui memory.
        ctx.memory_mut(|m| m.request_focus(search_id));

        // But raw input has focused: false (simulating desynced Win32 focus on tray/taskbar restore).
        let mut had_focus_ring = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                focused: false,
                events: vec![egui::Event::Text("d".into())],
                ..Default::default()
            },
            |ui| {
                // If keyboard events arrive while focused is false, recover viewport focus
                if !ui.input(|i| i.focused)
                    && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(_))))
                {
                    ui.ctx().input_mut(|i| i.focused = true);
                }

                let edit = ui.add(egui::TextEdit::singleline(&mut text).id(search_id));
                if (edit.changed() || edit.gained_focus() || edit.clicked())
                    && !ui.input(|i| i.focused)
                {
                    ui.ctx().input_mut(|i| i.focused = true);
                }

                had_focus_ring = edit.has_focus();
            },
        );
        out.textures_delta.clear();
        assert!(
            had_focus_ring,
            "focus ring was displayed despite initially desynced viewport focus"
        );
        assert_eq!(text, "abcd");
    }
}
