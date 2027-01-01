//! Disabled and half-transparent text.
//!
//! egui fades it through [`egui::epaint::TextShape::opacity_factor`] instead of rewriting the
//! colors in a copy of its galley. That must not show, and the text must keep its identity
//! from frame to frame, because the damage tracker recognizes a galley by its address.

use egui::epaint::{ClippedPrimitive, ClippedShape, Shape, shape_transform::adjust_colors};
use egui::{Color32, Rect, RichText, Stroke, TextFormat, TextureId, Ui, pos2, vec2};
use egui_software::{Painter, ShapeContext, Target};

const W: u32 = 360;
const H: u32 = 140;
const OPACITY: f32 = 0.35;

fn texts(ui: &mut Ui) {
    ui.label("Plain text takes the fallback color");
    ui.colored_label(Color32::from_rgb(220, 90, 40), "Colored text");
    ui.label(
        RichText::new("Background and strikethrough")
            .background_color(Color32::from_rgb(20, 60, 130))
            .strikethrough(),
    );
    let mut job = egui::text::LayoutJob::default();
    for color in [
        Color32::LIGHT_GREEN,
        Color32::from_rgba_unmultiplied(250, 240, 10, 90),
    ] {
        let format = TextFormat {
            color,
            underline: Stroke::new(1.0, color),
            ..Default::default()
        };
        job.append("one of two sections ", 0.0, format);
    }
    ui.label(job);
    let galley = ui.fonts_mut(|f| {
        f.layout_no_wrap(
            "overridden".to_owned(),
            egui::FontId::default(),
            Color32::RED,
        )
    });
    ui.painter().add(Shape::Vec(vec![
        egui::epaint::TextShape::new(pos2(200.0, 10.0), galley, Color32::RED)
            .with_override_text_color(Color32::LIGHT_BLUE)
            .with_underline(Stroke::new(2.0, Color32::LIGHT_YELLOW))
            .into(),
    ]));
}

/// One pass of `texts` with the given opacity.
fn run(ctx: &egui::Context, painter: &mut Painter, opacity: f32) -> Vec<ClippedShape> {
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(W as f32, H as f32),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        ui.set_opacity(opacity);
        texts(ui);
    });
    #[expect(clippy::iter_over_hash_type)] // the order between textures is irrelevant
    for (id, deltas) in &output.textures_delta.set {
        for delta in deltas {
            painter.set_texture(*id, delta);
        }
    }
    output.textures_delta.clear();
    output.shapes
}

fn meshes(ctx: &egui::Context, shapes: Vec<ClippedShape>) -> Vec<ClippedPrimitive> {
    ctx.tessellate(shapes, 1.0)
}

#[test]
fn faded_text_looks_like_text_with_faded_vertices() {
    let ctx = egui::Context::default();
    let mut painter = Painter::new();
    let faded = run(&ctx, &mut painter, OPACITY);
    let mut reference = run(&ctx, &mut painter, 1.0);
    for clipped in &mut reference {
        adjust_colors(&mut clipped.shape, |color| {
            if *color != Color32::PLACEHOLDER {
                *color = color.gamma_multiply(OPACITY);
            }
        });
    }

    let (faded, reference) = (meshes(&ctx, faded), meshes(&ctx, reference));
    assert_eq!(faded.len(), reference.len());
    let mut vertices = 0;
    for (a, b) in faded.iter().zip(&reference) {
        assert_eq!(a.clip_rect, b.clip_rect);
        let (egui::epaint::Primitive::Mesh(a), egui::epaint::Primitive::Mesh(b)) =
            (&a.primitive, &b.primitive)
        else {
            panic!("only meshes expected");
        };
        assert_eq!(a.vertices, b.vertices);
        assert_eq!(a.indices, b.indices);
        vertices += a.vertices.len();
    }
    assert!(vertices > 400, "the texts laid out no glyphs");
}

#[test]
fn unchanged_faded_text_is_not_repainted() {
    let ctx = egui::Context::default();
    let mut painter = Painter::new();
    let mut pixels = vec![0u32; (W * H) as usize];
    let mut dirty = Vec::new();
    for frame in 0..4 {
        let shapes = run(&ctx, &mut painter, OPACITY);
        let shape_ctx = ShapeContext {
            pixels_per_point: 1.0,
            options: ctx.tessellation_options(|options| *options),
            font_tex_size: ctx.fonts(|fonts| fonts.font_image_resolution()),
            prepared_discs: ctx.fonts(|fonts| fonts.texture_atlas().prepared_discs()),
        };
        assert!(painter.textures().get(TextureId::Managed(0)).is_some());
        let mut target = Target::new(&mut pixels, W, H).expect("the buffer has this size");
        let stats = painter.paint_shapes_damaged(
            &mut target,
            &shape_ctx,
            shapes,
            Color32::BLACK,
            frame == 0,
        );
        dirty.push(stats.dirty_tiles);
    }
    assert_eq!(dirty[2..], [0, 0], "tiles painted per frame: {dirty:?}");
}
