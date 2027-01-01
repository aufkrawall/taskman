//! Shapes that epaint moves or scales after tessellation, `Shape::Clear` and `Shape::Band`.
//!
//! The fast paths for text and rectangles draw a shape where it says it is, so they must
//! not touch a shape with a transform, and the damage tracker has to follow the transform
//! or an animated popup leaves a trail.

use egui_software::{Painter, ShapeContext, Target, TextMode, pack_rgb};
use epaint::{
    BandPoint, BandShape, ClippedShape, Color32, ColorImage, CornerRadius, ImageDelta, Rect, Shape,
    Stroke, TessellationOptions, TextureId, emath::TSTransform, pos2, textures::TextureOptions,
    vec2,
};

const W: u32 = 320;
const H: u32 = 256;
const BG: Color32 = Color32::from_rgb(0x19, 0x19, 0x19);

fn ctx() -> ShapeContext {
    ShapeContext {
        pixels_per_point: 1.0,
        options: TessellationOptions::default(),
        font_tex_size: [1, 1],
        prepared_discs: vec![],
    }
}

fn painter(mode: TextMode) -> Painter {
    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let mut painter = Painter::new();
    painter.set_text_mode(mode);
    painter.set_texture(TextureId::Managed(0), &atlas);
    painter
}

fn screen() -> Rect {
    Rect::from_min_size(pos2(0.0, 0.0), vec2(W as f32, H as f32))
}

fn panel(rect: Rect, color: Color32) -> Shape {
    Shape::rect_filled(rect, CornerRadius::ZERO, color)
}

fn from_scratch(mode: TextMode, shapes: Vec<ClippedShape>) -> Vec<u32> {
    let mut buf = vec![0u32; (W * H) as usize];
    let mut target = Target::new(&mut buf, W, H).expect("target");
    painter(mode).paint_shapes_damaged(&mut target, &ctx(), shapes, BG, true);
    buf
}

/// A popup scaling into place around its center, over a static background.
fn popup_frame(scaling: f32) -> Vec<ClippedShape> {
    let popup = Rect::from_min_size(pos2(130.0, 70.0), vec2(120.0, 130.0));
    let center = popup.center().to_vec2();
    let transform = TSTransform::new(center - scaling * center, scaling);
    let band = [(140.0, 4.0), (180.0, 20.0), (240.0, 8.0)]
        .map(|(x, width)| BandPoint::from_pos_and_width(pos2(x, 150.0), width));
    let mut shapes = vec![ClippedShape::new(
        screen(),
        panel(screen().shrink(20.0), Color32::from_rgb(40, 44, 52)),
    )];
    shapes.extend(
        [
            panel(popup, Color32::from_rgb(200, 60, 40)),
            Shape::from(BandShape::new(
                band.to_vec(),
                Color32::from_rgb(90, 140, 255),
                Stroke::new(1.0, Color32::WHITE),
            )),
        ]
        .map(|shape| ClippedShape {
            clip_rect: screen(),
            shape,
            transform_after_tessellation: transform,
        }),
    );
    shapes
}

#[test]
fn a_transformed_rect_is_drawn_where_the_transform_puts_it() {
    let shape = ClippedShape {
        clip_rect: screen(),
        shape: panel(
            Rect::from_min_size(pos2(10.0, 10.0), vec2(40.0, 40.0)),
            Color32::WHITE,
        ),
        transform_after_tessellation: TSTransform::new(vec2(100.0, 50.0), 2.0),
    };
    let buf = from_scratch(TextMode::Blit, vec![shape]);
    let at = |x: u32, y: u32| buf[(y * W + x) as usize];
    let bg = pack_rgb(BG.r(), BG.g(), BG.b());
    assert_eq!(at(30, 30), bg, "nothing at the untransformed position");
    assert_eq!(
        at(160, 110),
        pack_rgb(255, 255, 255),
        "center of the result"
    );
    assert_eq!(at(125, 75), pack_rgb(255, 255, 255), "near its top left");
    assert_eq!(
        at(195, 145),
        pack_rgb(255, 255, 255),
        "near its bottom right"
    );
    assert_eq!(at(205, 110), bg, "right of the result");
}

#[test]
fn both_text_modes_agree_on_transformed_shapes() {
    for scaling in [0.8, 0.93, 1.0] {
        assert_eq!(
            from_scratch(TextMode::Blit, popup_frame(scaling)),
            from_scratch(TextMode::Tessellate, popup_frame(scaling)),
            "scaling {scaling}"
        );
    }
}

/// Every incrementally painted frame of the animation equals a full repaint, and it does
/// not repaint the whole window for a popup.
#[test]
fn an_animated_transform_leaves_no_trail() {
    let mut painter = painter(TextMode::Blit);
    let mut buf = vec![0u32; (W * H) as usize];
    for (i, scaling) in [0.8, 0.9, 1.0, 1.0, 0.97, 0.85].into_iter().enumerate() {
        let mut target = Target::new(&mut buf, W, H).expect("target");
        let stats =
            painter.paint_shapes_damaged(&mut target, &ctx(), popup_frame(scaling), BG, i == 0);
        assert_eq!(
            buf,
            from_scratch(TextMode::Blit, popup_frame(scaling)),
            "frame {i} differs from a full repaint"
        );
        match i {
            0 => {}
            3 => assert_eq!(stats.dirty_tiles, 0, "an unchanged frame repaints nothing"),
            _ => assert!(
                0 < stats.dirty_tiles && stats.dirty_tiles < stats.total_tiles,
                "frame {i}: {} of {} tiles",
                stats.dirty_tiles,
                stats.total_tiles
            ),
        }
    }
}

#[test]
fn clear_replaces_what_is_below_it_inside_its_clip_rect() {
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 256.0));
    let shapes = vec![
        ClippedShape::new(screen(), panel(screen(), Color32::WHITE)),
        ClippedShape::new(
            clip,
            Shape::Clear(Rect::from_min_max(pos2(50.0, 50.0), pos2(150.0, 100.0))),
        ),
    ];
    let buf = from_scratch(TextMode::Blit, shapes);
    for y in 0..H {
        for x in 0..W {
            let cleared = (50..100).contains(&x) && (50..100).contains(&y);
            let expected = if cleared { 0 } else { pack_rgb(255, 255, 255) };
            assert_eq!(buf[(y * W + x) as usize], expected, "({x},{y})");
        }
    }
}
