//! A frame has to look the same, no matter how many threads paint it.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Shape, Stroke, StrokeKind, vec2};
use egui_software::{Painter, ShapeContext, Target};
use epaint::text::SubpixelMode;

const WIDTH: u32 = 1600;
const HEIGHT: u32 = 1400; // enough pixels for five threads
const STRIDE: u32 = WIDTH + 32;
const PIXELS_PER_POINT: f32 = 1.25;

/// Everything that the painter draws in another way, spread over all bands.
fn content(ui: &egui::Ui, frame: usize) {
    let painter = ui.painter();
    let offset = 7.4 * frame as f32;
    let colors = [
        Color32::WHITE,
        Color32::from_rgb(118, 185, 0),
        Color32::from_rgba_unmultiplied(90, 160, 255, 130),
    ];
    for row in 0..70 {
        let y = 18.0 * row as f32 - offset;
        let color = colors[row % 3];
        let rect = Rect::from_min_size(Pos2::new(300.0, y), vec2(260.0, 17.3));
        match row % 4 {
            0 => _ = painter.rect_filled(rect, 0.0, color.gamma_multiply(0.4)),
            1 => _ = painter.rect_filled(rect, 5.0, color),
            2 => {
                let stroke = Stroke::new(1.0, color);
                let kind = StrokeKind::Inside;
                painter.rect(rect, CornerRadius::same(4), color, stroke, kind);
            }
            _ => _ = painter.circle_filled(rect.center(), 23.7, color),
        }
        painter.line_segment(
            [
                Pos2::new(0.0, y),
                Pos2::new(1200.0, y + (row % 2) as f32 * 9.0),
            ],
            Stroke::new(1.0, color),
        );
        let text = format!("Row {row}: The quick brown fox jumps over the lazy dog");
        painter.text(
            Pos2::new(10.0, y),
            Align2::LEFT_TOP,
            text,
            FontId::proportional(13.0),
            color,
        );
    }

    // Tall shapes that many bands share.
    let galley = painter.layout_no_wrap("rotated ".repeat(20), FontId::monospace(20.0), colors[1]);
    let rotated = epaint::TextShape::new(Pos2::new(700.0, 20.0), galley, colors[1]);
    painter.add(Shape::Text(rotated.with_angle(1.2)));
    let mut underlined = egui::text::LayoutJob::default();
    for line in 0..50 {
        let format = egui::TextFormat {
            underline: Stroke::new(1.0, colors[0]),
            background: colors[2],
            color: colors[line % 3],
            ..Default::default()
        };
        underlined.append(&format!("line {line}\n"), 0.0, format);
    }
    painter.galley(
        Pos2::new(1000.0, 10.0 - offset),
        painter.layout_job(underlined),
        colors[0],
    );
    let clipped = painter.with_clip_rect(Rect::from_x_y_ranges(900.0..=990.0, 100.0..=1000.5));
    clipped.circle_filled(Pos2::new(900.0, 500.0), 480.0, colors[2]);
}

/// Paints a few frames, and returns the picture after each of them.
fn pictures(threads: usize, subpixel: SubpixelMode) -> Vec<Vec<u32>> {
    let ctx = egui::Context::default();
    ctx.all_styles_mut(|style| style.visuals.text_options.subpixel = subpixel);
    let mut painter = Painter::new();
    painter.set_max_threads(threads);
    let mut pixels = vec![0; (STRIDE * HEIGHT) as usize];
    let mut pictures = Vec::new();
    for frame in 0..4 {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                vec2(WIDTH as f32, HEIGHT as f32) / PIXELS_PER_POINT,
            )),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(PIXELS_PER_POINT);
        let mut output = ctx.run_ui(input, |ui| content(ui, frame));
        painter.set_text_options(&ctx.fonts(|fonts| *fonts.options()));
        #[expect(clippy::iter_over_hash_type)] // only the order per texture matters
        for (id, deltas) in &output.textures_delta.set {
            for delta in deltas {
                painter.set_texture(*id, delta);
            }
        }
        let shape_ctx = ctx.fonts(|fonts| ShapeContext {
            pixels_per_point: output.pixels_per_point,
            options: Default::default(),
            font_tex_size: fonts.font_image_resolution(),
            prepared_discs: fonts.texture_atlas().prepared_discs(),
        });
        assert_eq!(output.pixels_per_point, PIXELS_PER_POINT, "scale");
        let mut target =
            Target::with_stride(&mut pixels, WIDTH, HEIGHT, STRIDE).expect("large enough");
        let shapes = core::mem::take(&mut output.shapes);
        let damage = painter.paint_shapes_damaged(
            &mut target,
            &shape_ctx,
            shapes,
            Color32::from_rgb(20, 22, 26),
            frame == 0,
        );
        output.drop_without_applying_deltas();
        assert!(0 < damage.dirty_tiles, "nothing changed");
        assert_eq!(painter.missing_texture_draws(), 0, "missing textures");
        pictures.push(pixels.clone());
    }
    pictures
}

#[test]
fn the_picture_does_not_depend_on_the_number_of_threads() {
    for subpixel in [SubpixelMode::Off, SubpixelMode::Rgb] {
        let expected = pictures(1, subpixel);
        assert_ne!(expected[0], expected[1], "the frames differ");
        for threads in [2, 3, 5] {
            for (frame, picture) in pictures(threads, subpixel).iter().enumerate() {
                let first = picture
                    .iter()
                    .zip(&expected[frame])
                    .position(|(a, b)| a != b);
                let first = first.map(|i| (i as u32 % STRIDE, i as u32 / STRIDE));
                assert_eq!(
                    first, None,
                    "first wrong pixel of frame {frame} with {threads} threads, {subpixel:?}"
                );
            }
        }
    }
}
