//! Small vector icons drawn with egui's painter — crisp at any DPI, zero
//! binary size, theme-aware stroke color.

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // full glyph set kept for future tabs
pub enum Icon {
    Processes,
    Performance,
    History,
    Startup,
    Users,
    Details,
    Services,
    Settings,
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Search,
    Close,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Plus,
    Check,
    Hamburger,
    Leaf,
    Pause,
    Ellipsis,
    Play,
    StopSquare,
    Restart,
    SlashCircle,
    Person,
    RunTask,
    OpenExternal,
    Properties,
    /// Indent/branch mark: the Details Name column is in its process-tree
    /// state (neither ascending nor descending).
    Hierarchy,
    /// Kernel drivers / hardware modules chip icon.
    Drivers,
    /// Trash bin icon for permanent deletion actions.
    Trash,
}

/// Draw an icon centered in `rect`, stroked with `color`.
pub fn draw(ui: &egui::Ui, icon: Icon, rect: Rect, color: Color32) {
    let painter = ui.painter();
    let c = rect.center();
    let s = rect.size().min_elem() * 0.5; // half-size for geometry
    let stroke = Stroke::new((rect.size().min_elem() * 0.055).max(1.0), color);

    let line = |a: Pos2, b: Pos2| painter.line_segment([a, b], stroke);
    let circle = |center: Pos2, r: f32, filled: bool| {
        if filled {
            painter.circle_filled(center, r, color)
        } else {
            painter.circle_stroke(center, r, stroke)
        }
    };
    let p = |dx: f32, dy: f32| Pos2::new(c.x + dx * s / 10.0, c.y + dy * s / 10.0);

    match icon {
        Icon::Processes => {
            // Stacked list rows.
            for dy in [-6.0f32, 0.0, 6.0] {
                line(p(-8.0, dy), p(8.0, dy));
            }
            circle(p(-8.0, -6.0), 1.4, true);
            circle(p(-8.0, 0.0), 1.4, true);
            circle(p(-8.0, 6.0), 1.4, true);
        }
        Icon::Performance => {
            // Pulse/heartbeat line.
            let pts = [
                p(-9.0, 0.0),
                p(-4.0, 0.0),
                p(-2.0, -7.0),
                p(1.0, 7.0),
                p(3.5, 0.0),
                p(9.0, 0.0),
            ];
            painter.add(egui::Shape::line(pts.to_vec(), stroke));
        }
        Icon::History => {
            circle(c, 8.0 * s / 10.0, false);
            line(p(0.0, -5.0), p(0.0, 0.5));
            line(p(0.0, 0.5), p(4.5, 3.0));
        }
        Icon::Startup => {
            // Rocket-ish arrow out of box.
            line(p(-8.0, -8.0), p(-8.0, 8.0));
            line(p(-8.0, 8.0), p(8.0, 8.0));
            line(p(-4.0, 4.0), p(6.0, -6.0));
            line(p(6.0, -6.0), p(6.0, -1.0));
            line(p(6.0, -6.0), p(1.0, -6.0));
        }
        Icon::Users => {
            circle(p(-3.0, -3.0), 3.5, false);
            // shoulders as two short strokes
            line(p(-7.5, 8.0), p(-5.0, 5.0));
            line(p(1.5, 5.0), p(4.0, 8.0));
            circle(p(5.5, -3.5), 3.0, false);
        }
        Icon::Details => {
            // Three horizontal sliders.
            for (dy, kx) in [(-5.0f32, 2.0), (0.0, -3.0), (5.0, 4.0)] {
                line(p(-8.0, dy), p(8.0, dy));
                circle(p(kx, dy), 2.0, true);
            }
        }
        Icon::Services => {
            // Gear simplified: circle + 6 teeth.
            circle(c, 4.5, false);
            circle(c, 1.6, true);
            for a in 0..6 {
                let angle = a as f32 * std::f32::consts::TAU / 6.0;
                let dir = Vec2::new(angle.cos(), angle.sin());
                let a1 = c + dir * 5.5 * s / 10.0;
                let a2 = c + dir * 8.5 * s / 10.0;
                painter.line_segment([a1, a2], stroke);
            }
        }
        Icon::Settings => draw(ui, Icon::Services, rect, color),
        Icon::Cpu => {
            // Chip.
            painter.rect_stroke(
                Rect::from_min_max(p(-5.0, -5.0), p(5.0, 5.0)),
                1.0,
                stroke,
                egui::StrokeKind::Inside,
            );
            for i in [-3.0, 0.0, 3.0] {
                line(p(i, -5.0), p(i, -8.0));
                line(p(i, 5.0), p(i, 8.0));
                line(p(-5.0, i), p(-8.0, i));
                line(p(5.0, i), p(8.0, i));
            }
        }
        Icon::Memory => {
            // Memory stick.
            painter.rect_stroke(
                Rect::from_min_max(p(-9.0, -4.0), p(9.0, 4.0)),
                1.0,
                stroke,
                egui::StrokeKind::Inside,
            );
            for i in [-6.0, -2.0, 2.0, 6.0] {
                line(p(i, -4.0), p(i, 1.0));
                line(p(i, 4.0), p(i, 6.5));
            }
        }
        Icon::Disk => {
            // Drive cylinder simplified to rounded rect + dot.
            painter.rect_stroke(
                Rect::from_min_max(p(-8.0, -5.0), p(8.0, 5.0)),
                2.0,
                stroke,
                egui::StrokeKind::Inside,
            );
            circle(p(4.5, 1.5), 1.5, true);
            line(p(-5.0, -1.5), p(1.0, -1.5));
        }
        Icon::Network => {
            // Two nodes + link.
            circle(p(-6.0, -5.0), 3.0, false);
            circle(p(6.0, 5.0), 3.0, false);
            line(p(-4.0, -3.5), p(4.0, 3.5));
        }
        Icon::Gpu => {
            painter.rect_stroke(
                Rect::from_min_max(p(-9.0, -5.0), p(9.0, 5.0)),
                1.5,
                stroke,
                egui::StrokeKind::Inside,
            );
            circle(p(-3.0, 0.0), 2.5, false);
            circle(p(3.5, 0.0), 2.5, false);
            line(p(-9.0, 5.0), p(-9.0, 8.0));
            line(p(9.0, 5.0), p(9.0, 8.0));
        }
        Icon::Search => {
            circle(p(-2.0, -2.0), 5.0, false);
            line(p(1.5, 1.5), p(7.0, 7.0));
        }
        Icon::Close => {
            line(p(-5.0, -5.0), p(5.0, 5.0));
            line(p(5.0, -5.0), p(-5.0, 5.0));
        }
        Icon::ChevronRight => {
            line(p(-3.0, -6.0), p(4.0, 0.0));
            line(p(4.0, 0.0), p(-3.0, 6.0));
        }
        Icon::ChevronDown => {
            line(p(-6.0, -3.0), p(0.0, 4.0));
            line(p(0.0, 4.0), p(6.0, -3.0));
        }
        Icon::ChevronUp => {
            line(p(-6.0, 3.0), p(0.0, -4.0));
            line(p(0.0, -4.0), p(6.0, 3.0));
        }
        Icon::Plus => {
            line(p(0.0, -6.0), p(0.0, 6.0));
            line(p(-6.0, 0.0), p(6.0, 0.0));
        }
        Icon::Check => {
            line(p(-6.0, 0.0), p(-1.5, 5.0));
            line(p(-1.5, 5.0), p(6.5, -5.0));
        }
        Icon::Hamburger => {
            for dy in [-6.0f32, 0.0, 6.0] {
                line(p(-8.0, dy), p(8.0, dy));
            }
        }
        Icon::Leaf => {
            // Efficiency mode uses the Win11-style double-leaf outline. Two
            // separate pointed blades read clearly at status-column size and
            // avoid the filled teardrop/silhouette looking like a spoon.
            let quad = |from: Pos2, control: Pos2, to: Pos2| {
                let mut points = Vec::with_capacity(7);
                for i in 0..=6 {
                    let t = i as f32 / 6.0;
                    let u = 1.0 - t;
                    points.push(Pos2::new(
                        u * u * from.x + 2.0 * u * t * control.x + t * t * to.x,
                        u * u * from.y + 2.0 * u * t * control.y + t * t * to.y,
                    ));
                }
                points
            };
            let leaf = |base: Pos2, tip: Pos2, outer: Pos2, inner: Pos2| {
                let mut outline = quad(base, outer, tip);
                outline.extend(quad(tip, inner, base).into_iter().skip(1));
                painter.add(Shape::line(outline, stroke));
            };

            let big_base = p(-1.0, 4.0);
            let small_base = p(-1.0, 2.0);
            leaf(big_base, p(7.0, -5.0), p(8.0, 1.0), p(2.0, -6.0));
            leaf(small_base, p(-7.0, -3.0), p(-7.0, 1.0), p(-3.0, -4.5));

            // Shared stem plus a short vein in each blade keeps the two
            // outlines visually connected without turning them into one blob.
            line(p(-4.0, 8.0), big_base);
            line(big_base, p(4.6, -2.5));
            line(small_base, p(-5.0, -1.3));
        }
        Icon::Pause => {
            // Suspended: the native status glyph is a circled pause. Keep all
            // geometry mirrored about the exact center so it stays visually
            // balanced even in the compact Details status column.
            circle(c, 7.0 * s / 10.0, false);
            line(p(-2.6, -3.4), p(-2.6, 3.4));
            line(p(2.6, -3.4), p(2.6, 3.4));
        }
        Icon::Ellipsis => {
            circle(p(-6.0, 0.0), 1.6, true);
            circle(p(0.0, 0.0), 1.6, true);
            circle(p(6.0, 0.0), 1.6, true);
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![p(-5.0, -6.5), p(-5.0, 6.5), p(7.0, 0.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::StopSquare => {
            painter.rect_filled(Rect::from_min_max(p(-5.5, -5.5), p(5.5, 5.5)), 1.0, color);
        }
        Icon::Restart => {
            painter.add(Shape::line(
                {
                    let mut pts = Vec::new();
                    for i in 0..=16 {
                        let a = -0.6 + i as f32 / 16.0 * (std::f32::consts::TAU - 1.2);
                        pts.push(Pos2::new(
                            c.x + a.cos() * 7.0 * s / 10.0,
                            c.y + a.sin() * 7.0 * s / 10.0,
                        ));
                    }
                    pts
                },
                stroke,
            ));
            painter.add(Shape::convex_polygon(
                vec![p(9.0, -3.0), p(3.0, -6.5), p(3.0, 0.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::SlashCircle => {
            circle(c, 7.5, false);
            line(p(-4.5, 4.5), p(4.5, -4.5));
        }
        Icon::Person => {
            circle(p(0.0, -3.5), 3.6, true);
            // Shoulders as filled arc approximation.
            painter.add(Shape::convex_polygon(
                vec![
                    p(-7.0, 8.0),
                    p(-5.5, 3.5),
                    p(0.0, 1.5),
                    p(5.5, 3.5),
                    p(7.0, 8.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::RunTask => {
            // Window outline with a plus, like TM's "Neuen Task ausführen".
            painter.rect_stroke(
                Rect::from_min_max(p(-8.0, -6.0), p(4.0, 6.0)),
                1.0,
                stroke,
                egui::StrokeKind::Inside,
            );
            line(p(-8.0, -3.0), p(4.0, -3.0));
            line(p(7.0, -4.5), p(7.0, 2.5));
            line(p(3.5, -1.0), p(10.5, -1.0));
        }
        Icon::OpenExternal => {
            // Arrow leaving a box.
            line(p(-8.0, -4.0), p(-8.0, 8.0));
            line(p(-8.0, 8.0), p(4.0, 8.0));
            line(p(4.0, 8.0), p(4.0, 3.0));
            line(p(-2.0, 0.0), p(8.0, -8.0));
            line(p(8.0, -8.0), p(8.0, -2.0));
            line(p(8.0, -8.0), p(2.5, -8.0));
        }
        Icon::Properties => {
            // Gear with small dots (simplified properties glyph).
            circle(c, 5.5, false);
            circle(c, 1.8, true);
            for a in 0..8 {
                let angle = a as f32 * std::f32::consts::TAU / 8.0;
                let dir = Vec2::new(angle.cos(), angle.sin());
                let a1 = c + dir * 6.5 * s / 10.0;
                let a2 = c + dir * 8.5 * s / 10.0;
                painter.line_segment([a1, a2], stroke);
            }
        }
        Icon::Hierarchy => {
            // One root branching to two children: a vertical spine with two
            // elbows, the shape Windows uses for "indented/tree" views. Read
            // as "this column is showing a tree", not as a sort direction.
            line(p(-6.0, -7.0), p(-6.0, 7.0));
            line(p(-6.0, 0.0), p(2.0, 0.0));
            line(p(-6.0, -6.0), p(2.0, -6.0));
            line(p(-6.0, 6.0), p(2.0, 6.0));
            circle(p(4.0, -6.0), 1.6, true);
            circle(p(4.0, 6.0), 1.6, true);
        }
        Icon::Drivers => {
            // Microchip / kernel module outline with pins.
            painter.rect_stroke(
                Rect::from_min_max(p(-5.0, -5.0), p(5.0, 5.0)),
                1.0,
                stroke,
                egui::StrokeKind::Inside,
            );
            for offset in [-3.0f32, 0.0, 3.0] {
                line(p(offset, -8.5), p(offset, -5.0));
                line(p(offset, 5.0), p(offset, 8.5));
                line(p(-8.5, offset), p(-5.0, offset));
                line(p(5.0, offset), p(8.5, offset));
            }
        }
        Icon::Trash => {
            // Lid bar + handle, bin outline, and two inner vertical ribs.
            line(p(-7.0, -5.0), p(7.0, -5.0));
            line(p(-3.0, -5.0), p(-2.2, -7.5));
            line(p(-2.2, -7.5), p(2.2, -7.5));
            line(p(2.2, -7.5), p(3.0, -5.0));
            line(p(-5.2, -5.0), p(-4.4, 7.2));
            line(p(-4.4, 7.2), p(4.4, 7.2));
            line(p(4.4, 7.2), p(5.2, -5.0));
            line(p(-1.8, -2.0), p(-1.5, 4.5));
            line(p(1.8, -2.0), p(1.5, 4.5));
        }
    }
}

/// Draw an icon at an absolute rect (convenience wrapper).
pub fn draw_at(ui: &egui::Ui, rect: egui::Rect, icon: Icon, color: Color32) {
    draw(ui, icon, rect, color);
}
