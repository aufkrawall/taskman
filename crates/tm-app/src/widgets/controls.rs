//! Win11-style controls painted by hand so their look never depends on
//! egui's state-derived widget styles (which left checkboxes invisible in
//! dark mode until the first hover).

use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};

use crate::theme::Palette;

/// Straight-alpha RGB lerp `a -> b` at fraction `t`.
fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// A Task-Manager-style checkbox: 18×18 rounded box, 1 px border; checked =
/// accent fill with a white check mark; disabled = dimmed; hover = accent
/// border over a faint theme-appropriate tint. Fully painted here, so it
/// renders identically on the first frame — no hover required.
pub fn checkbox(
    ui: &mut egui::Ui,
    checked: &mut bool,
    text: &str,
    pal: &Palette,
) -> egui::Response {
    checkbox_enabled(ui, checked, text, true, pal)
}

/// The box of a checkbox without its text or focus ring.
pub fn paint_checkbox(
    p: &egui::Painter,
    box_rect: Rect,
    checked: bool,
    enabled: bool,
    hovered: bool,
    pressed: bool,
    pal: &Palette,
) {
    let (fill, border) = if checked {
        if pressed {
            (pal.accent.gamma_multiply(0.75), Stroke::NONE)
        } else if hovered {
            // Checked hover: deepen/brighten the accent toward the text
            // color — never a white flood (which glared in dark mode).
            (blend(pal.accent, pal.text, 0.12), Stroke::NONE)
        } else {
            (pal.accent, Stroke::NONE)
        }
    } else if pressed {
        (
            Color32::from_rgba_premultiplied(0, 0, 0, 20),
            Stroke::new(1.0, pal.text_dim),
        )
    } else if hovered {
        // Win11-style hover: accent border over a faint tint of the local
        // card background — reads correctly on dark AND light surfaces.
        (
            blend(pal.card_bg, pal.accent, 0.10),
            Stroke::new(1.0, pal.accent),
        )
    } else {
        (
            Color32::from_rgba_premultiplied(0, 0, 0, 12),
            Stroke::new(1.0, pal.text_dim),
        )
    };
    let fill = if enabled {
        fill
    } else {
        Color32::from_rgba_premultiplied(0, 0, 0, 8)
    };

    let radius = CornerRadius::same(4);
    p.rect_filled(box_rect, radius, fill);
    if border != Stroke::NONE {
        p.rect_stroke(box_rect, radius, border, egui::StrokeKind::Inside);
    }
    if checked {
        // Check mark, white on accent (dim when disabled).
        let c = box_rect.center();
        let s = 4.5f32;
        let a = Pos2::new(c.x - s, c.y + 0.5);
        let b = Pos2::new(c.x - s * 0.25, c.y + s * 0.75);
        let d = Pos2::new(c.x + s, c.y - s * 0.75);
        let color = if enabled {
            pal.accent_text
        } else {
            pal.text_dim
        };
        p.add(egui::Shape::line(vec![a, b, d], Stroke::new(2.0, color)));
    }
}

/// Disabled variant (grayed out, not clickable).
pub fn checkbox_enabled(
    ui: &mut egui::Ui,
    checked: &mut bool,
    text: &str,
    enabled: bool,
    pal: &Palette,
) -> egui::Response {
    const BOX: f32 = 18.0;
    let spacing = ui.spacing().item_spacing.x;
    let text_color = if enabled { pal.text } else { pal.text_dim };
    let label_galley = (!text.is_empty()).then(|| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), FontId::proportional(13.0), text_color)
    });
    let text_w = label_galley.as_ref().map_or(0.0, |g| g.size().x);
    let w = if text.is_empty() {
        BOX
    } else {
        BOX + spacing + text_w
    };
    let h = BOX.max(ui.spacing().interact_size.y);
    // A DISABLED checkbox must not stay in the Tab order as a dead stop: it
    // keeps the hover sense only (same precedent as `icon_button`), while an
    // enabled one stays click-sensed and keyboard-focusable so Tab reaches it
    // and Space toggles it.
    let (rect, mut resp) = ui.allocate_exact_size(
        Vec2::new(w, h),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let box_rect = Rect::from_center_size(
        Pos2::new(rect.left() + BOX / 2.0, rect.center().y),
        Vec2::splat(BOX),
    );

    if enabled && resp.clicked() {
        *checked = !*checked;
        resp.mark_changed();
    }

    let hovered = enabled && resp.hovered();
    let focused = enabled && resp.has_focus();
    let pressed = enabled && resp.is_pointer_button_down_on();

    paint_checkbox(
        ui.painter(),
        box_rect,
        *checked,
        enabled,
        hovered,
        pressed,
        pal,
    );
    let p = ui.painter();
    if focused {
        // Keyboard focus must be visible even for this hand-painted control;
        // egui cannot supply its normal checkbox focus ring for us.
        p.rect_stroke(
            box_rect.expand(2.0),
            CornerRadius::same(6),
            Stroke::new(1.5, pal.accent),
            egui::StrokeKind::Outside,
        );
    }

    if let Some(galley) = label_galley {
        let pos = egui::Align2::LEFT_CENTER
            .anchor_size(
                Pos2::new(box_rect.right() + spacing, rect.center().y),
                galley.size(),
            )
            .min;
        ui.painter().galley(pos, galley, text_color);
    }

    resp.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::CheckBox,
            enabled && ui.is_enabled(),
            *checked,
            text,
        )
    });
    resp
}

/// Small frameless icon button for dialog row affordances (e.g. the
/// Select-columns dialog's move up/down chevrons). Disabled state dims the
/// glyph and swallows clicks; hover gets a faint highlight.
pub fn icon_button(
    ui: &mut egui::Ui,
    id: egui::Id,
    icon: crate::icons::Icon,
    label: &str,
    enabled: bool,
    pal: &Palette,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(22.0, 20.0), Sense::hover());
    let resp = ui.interact(rect, id, sense);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    let active = enabled && resp.hovered();
    if active {
        ui.painter()
            .rect_filled(rect, 3.0, Color32::from_white_alpha(12));
    }
    // Keyboard focus needs a visible ring like every other hand-painted
    // control: egui paints none for a raw allocation, so a focused chevron
    // would be an invisible Tab stop.
    if enabled && resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            6.0,
            Stroke::new(1.5, pal.accent),
            egui::StrokeKind::Outside,
        );
    }
    let color = if !enabled {
        pal.text_dim.gamma_multiply(0.45)
    } else if active || resp.is_pointer_button_down_on() {
        pal.text
    } else {
        pal.text_dim
    };
    crate::icons::draw_at(ui, rect.shrink2(egui::vec2(4.0, 3.0)), icon, color);
    resp
}
