//! The rectangle fast path must be invisible.
//!
//! `span::fast_rect` skips the tessellator and the triangle rasterizer for plain
//! pixel-aligned rectangles, which is the single biggest cost saving in the renderer --
//! panel backgrounds alone cover every pixel of the window. A fast path is only
//! legitimate if its output is *identical*, so every rectangle it accepts is rendered
//! both ways here and the buffers must match bit for bit.
//!
//! Unlike the glyph blitter, bit-identity is the right bar here rather than one LSB: both
//! paths compute the same constant colour with the same blend, so any difference at all is
//! a bug rather than float noise.

use egui_software::{Painter, ShapeContext, Target, TextMode, pack_rgb};
use epaint::{
    ClippedShape, Color32, ColorImage, CornerRadius, ImageDelta, Rect, RectShape, Shape, Stroke,
    StrokeKind, TessellationOptions, TextureId, pos2, textures::TextureOptions,
};

const W: u32 = 96;
const H: u32 = 72;
const BG: Color32 = Color32::from_rgb(0x19, 0x19, 0x19);

fn ctx(ppp: f32) -> ShapeContext {
    ShapeContext {
        pixels_per_point: ppp,
        options: TessellationOptions::default(),
        font_tex_size: [1, 1],
        prepared_discs: vec![],
    }
}

/// Render shapes through `paint_shapes` (fast paths live) or through the tessellator only.
fn render(shapes: &[Shape], ppp: f32, fast: bool) -> Vec<u32> {
    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let mut painter = Painter::new();
    painter.set_text_mode(TextMode::Blit);
    painter.set_texture(TextureId::Managed(0), &atlas);

    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(W as f32 / ppp, H as f32 / ppp));
    let clipped: Vec<ClippedShape> = shapes
        .iter()
        .cloned()
        .map(|shape| ClippedShape::new(clip, shape))
        .collect();

    let mut buf = vec![0u32; (W * H) as usize];
    let mut target = Target::new(&mut buf, W, H).expect("target");
    Painter::clear(&mut target, BG);

    let c = ctx(ppp);
    if fast {
        painter.paint_shapes(&mut target, &c, clipped);
    } else {
        // The reference: straight through epaint's tessellator, no fast paths.
        let primitives = epaint::Tessellator::new(
            c.pixels_per_point,
            c.options,
            c.font_tex_size,
            c.prepared_discs.clone(),
        )
        .tessellate_shapes(clipped);
        painter.paint(&mut target, ppp, &primitives);
    }
    assert_eq!(painter.missing_texture_draws(), 0, "textures resolved");
    buf
}

fn assert_identical(shapes: &[Shape], ppp: f32, what: &str) {
    let fast = render(shapes, ppp, true);
    let slow = render(shapes, ppp, false);

    let bg = pack_rgb(BG.r(), BG.g(), BG.b());
    let painted = fast.iter().filter(|&&p| p != bg).count();
    assert!(painted > 20, "{what}: only {painted} pixels drawn");

    let diff: Vec<usize> = fast
        .iter()
        .zip(&slow)
        .enumerate()
        .filter_map(|(i, (a, b))| (a != b).then_some(i))
        .collect();
    assert!(
        diff.is_empty(),
        "{what}: the fast path differs at {} of {} pixels (first at x={}, y={}: \
         {:06x} fast vs {:06x} tessellated)",
        diff.len(),
        fast.len(),
        diff[0] as u32 % W,
        diff[0] as u32 / W,
        fast[diff[0]],
        slow[diff[0]],
    );
}

fn filled(x0: f32, y0: f32, x1: f32, y1: f32, c: Color32) -> Shape {
    Shape::rect_filled(
        Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)),
        CornerRadius::ZERO,
        c,
    )
}

#[test]
fn an_opaque_rect_is_identical() {
    assert_identical(
        &[filled(
            8.0,
            8.0,
            80.0,
            60.0,
            Color32::from_rgb(0x4c, 0xc2, 0xff),
        )],
        1.0,
        "opaque rect",
    );
}

/// The heat band and the row-hover highlight are translucent, so the blended path has to
/// agree too -- and its rounding is the easiest thing to get subtly wrong.
#[test]
fn a_translucent_rect_is_identical() {
    assert_identical(
        &[
            filled(0.0, 0.0, 96.0, 72.0, Color32::from_rgb(0x2b, 0x2b, 0x2b)),
            filled(
                8.0,
                8.0,
                80.0,
                60.0,
                Color32::from_rgba_premultiplied(0x20, 0x40, 0x60, 0x80),
            ),
        ],
        1.0,
        "translucent rect",
    );
}

/// Every alpha value must round the same way in both paths.
#[test]
fn every_alpha_rounds_identically() {
    for a in [1u8, 7, 32, 64, 100, 127, 128, 200, 254] {
        assert_identical(
            &[
                filled(0.0, 0.0, 96.0, 72.0, Color32::from_rgb(0x40, 0x18, 0x77)),
                filled(
                    4.0,
                    4.0,
                    90.0,
                    68.0,
                    Color32::from_rgba_premultiplied(a / 2, a / 3, a, a),
                ),
            ],
            1.0,
            &format!("alpha {a}"),
        );
    }
}

#[test]
fn fractional_dpi_scales_are_identical() {
    for ppp in [1.25f32, 1.5, 2.0] {
        assert_identical(
            &[filled(
                4.0,
                4.0,
                40.0,
                30.0,
                Color32::from_rgb(0x6f, 0xc2, 0x68),
            )],
            ppp,
            &format!("ppp {ppp}"),
        );
    }
}

/// A row of adjacent rects, as `heat_cells` paints: they must tile with no seam and no
/// double-blend, in both paths.
#[test]
fn adjacent_rects_tile_identically() {
    let mut shapes = vec![filled(
        0.0,
        0.0,
        96.0,
        72.0,
        Color32::from_rgb(0x19, 0x19, 0x19),
    )];
    for i in 0..6 {
        let x = 6.0 + i as f32 * 14.0;
        shapes.push(filled(
            x,
            20.0,
            x + 14.0,
            40.0,
            Color32::from_rgba_premultiplied(0x14 + i * 4, 0x27, 0x40, 0xc0),
        ));
    }
    assert_identical(&shapes, 1.0, "tiled cells");
}

/// Shapes the fast path refuses must still render, and identically -- this is what proves
/// the refusals fall through rather than being dropped.
#[test]
fn refused_shapes_still_render_identically() {
    let r = Rect::from_min_max(pos2(8.0, 8.0), pos2(80.0, 60.0));

    assert_identical(
        &[Shape::rect_filled(r, CornerRadius::same(8), Color32::WHITE)],
        1.0,
        "rounded corners",
    );

    assert_identical(
        &[Shape::Rect(RectShape::new(
            r,
            CornerRadius::ZERO,
            Color32::from_rgb(0x2b, 0x2b, 0x2b),
            Stroke::new(1.0, Color32::from_rgb(0x4c, 0xc2, 0xff)),
            StrokeKind::Inside,
        ))],
        1.0,
        "stroked rect",
    );

    let mut unsnapped = RectShape::filled(r, CornerRadius::ZERO, Color32::WHITE);
    unsnapped.round_to_pixels = Some(false);
    assert_identical(&[Shape::Rect(unsnapped)], 1.0, "unsnapped rect");
}

/// Interleaving fast-path rects with tessellated shapes must not reorder anything: the
/// batch has to be flushed before each fast rect.
#[test]
fn draw_order_survives_the_fast_path() {
    let shapes = vec![
        // A rounded rect (tessellated) under...
        Shape::rect_filled(
            Rect::from_min_max(pos2(8.0, 8.0), pos2(80.0, 60.0)),
            CornerRadius::same(6),
            Color32::from_rgb(0xff, 0x00, 0x00),
        ),
        // ...an opaque fast rect, which must cover it...
        filled(16.0, 16.0, 70.0, 50.0, Color32::from_rgb(0x00, 0xff, 0x00)),
        // ...and another rounded rect on top of that.
        Shape::rect_filled(
            Rect::from_min_max(pos2(24.0, 24.0), pos2(60.0, 44.0)),
            CornerRadius::same(4),
            Color32::from_rgb(0x00, 0x00, 0xff),
        ),
    ];
    assert_identical(&shapes, 1.0, "interleaved order");

    // And confirm the middle layer really did cover the one below it.
    let buf = render(&shapes, 1.0, true);
    assert_eq!(
        buf[(18 * W + 18) as usize],
        pack_rgb(0, 0xff, 0),
        "the fast rect did not cover the shape drawn before it"
    );
}

/// A rect larger than the clip must be clipped identically.
#[test]
fn oversized_rects_clip_identically() {
    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let inner = Rect::from_min_max(pos2(20.0, 16.0), pos2(60.0, 48.0));
    let shape = filled(-50.0, -50.0, 200.0, 200.0, Color32::WHITE);

    let mut bufs = Vec::new();
    for fast in [true, false] {
        let mut painter = Painter::new();
        painter.set_texture(TextureId::Managed(0), &atlas);
        let mut buf = vec![0u32; (W * H) as usize];
        let mut target = Target::new(&mut buf, W, H).expect("target");
        Painter::clear(&mut target, BG);
        let c = ctx(1.0);
        let clipped = vec![ClippedShape::new(inner, shape.clone())];
        if fast {
            painter.paint_shapes(&mut target, &c, clipped);
        } else {
            let prims =
                epaint::Tessellator::new(1.0, c.options, [1, 1], vec![]).tessellate_shapes(clipped);
            painter.paint(&mut target, 1.0, &prims);
        }
        bufs.push(buf);
    }
    assert_eq!(bufs[0], bufs[1], "clipping differs between the paths");

    let bg = pack_rgb(BG.r(), BG.g(), BG.b());
    for y in 0..H {
        for x in 0..W {
            let inside = (20..60).contains(&x) && (16..48).contains(&y);
            if !inside {
                assert_eq!(
                    bufs[0][(y * W + x) as usize],
                    bg,
                    "painted outside the clip"
                );
            }
        }
    }
}

/// Axis-aligned integer-pixel-wide `LineSegment`s (both directions, opaque and
/// translucent, 1..=3 px wide, integer and fractional DPI) must match the tessellator
/// bit for bit.
#[test]
fn axis_aligned_line_segments_are_identical() {
    for ppp in [1.0f32, 1.25, 1.5, 2.0] {
        for w_px in [1.0f32, 2.0, 3.0] {
            let width = w_px / ppp;
            for color in [
                Color32::from_rgb(0x4c, 0xc2, 0xff),
                Color32::from_rgba_premultiplied(0x20, 0x40, 0x60, 0x80),
            ] {
                let shapes = vec![
                    // Vertical down & up
                    Shape::line_segment([pos2(10.0, 6.0), pos2(10.0, 34.0)], (width, color)),
                    Shape::line_segment([pos2(20.3, 34.0), pos2(20.3, 6.0)], (width, color)),
                    // Horizontal right & left
                    Shape::line_segment([pos2(6.0, 12.0), pos2(44.0, 12.0)], (width, color)),
                    Shape::line_segment([pos2(44.0, 24.7), pos2(6.0, 24.7)], (width, color)),
                ];
                assert_identical(&shapes, ppp, &format!("lines ppp={ppp} w_px={w_px}"));
            }
        }
    }
}

/// Rounded and/or stroked rects that take `fast_rect_interior_split` must match the
/// tessellator bit for bit across corner radii, stroke kinds, translucency and DPI scales.
#[test]
fn rounded_and_stroked_rect_splits_are_identical() {
    let r = Rect::from_min_max(pos2(4.0, 4.0), pos2(60.0, 44.0));
    let bg = filled(0.0, 0.0, 96.0, 72.0, Color32::from_rgb(0x24, 0x24, 0x24));
    let trans_fill = Color32::from_rgba_premultiplied(0x18, 0x36, 0x54, 0x90);
    let opaque_fill = Color32::from_rgb(0x30, 0x50, 0x70);

    for ppp in [1.0f32, 1.25, 1.5, 2.0] {
        let rr = Rect::from_min_max(
            pos2(4.0, 4.0),
            pos2((W as f32 / ppp) - 4.0, (H as f32 / ppp) - 4.0),
        );
        // Unstroked symmetric & asymmetric rounded rects (opaque + translucent)
        for fill in [opaque_fill, trans_fill] {
            assert_identical(
                &[
                    bg.clone(),
                    Shape::rect_filled(rr, CornerRadius::same(4), fill),
                ],
                ppp,
                &format!("unstroked rounded ppp={ppp}"),
            );
            assert_identical(
                &[
                    bg.clone(),
                    Shape::rect_filled(
                        rr,
                        CornerRadius {
                            nw: 6,
                            ne: 0,
                            sw: 3,
                            se: 5,
                        },
                        fill,
                    ),
                ],
                ppp,
                &format!("asymmetric rounded ppp={ppp}"),
            );
        }
        // Stroked square and rounded rects across all StrokeKinds
        for kind in [StrokeKind::Inside, StrokeKind::Middle, StrokeKind::Outside] {
            for cr in [CornerRadius::ZERO, CornerRadius::same(4)] {
                for stroke_w in [0.5f32, 1.0, 2.0] {
                    assert_identical(
                        &[
                            bg.clone(),
                            Shape::Rect(RectShape::new(
                                rr,
                                cr,
                                trans_fill,
                                Stroke::new(
                                    stroke_w,
                                    Color32::from_rgba_premultiplied(0x30, 0x60, 0x90, 0xc0),
                                ),
                                kind,
                            )),
                        ],
                        ppp,
                        &format!("stroked kind={kind:?} cr={cr:?} w={stroke_w} ppp={ppp}"),
                    );
                }
            }
        }
    }
    // Sanity check a mid-sized rect too.
    assert_identical(
        &[
            bg,
            Shape::rect_filled(r, CornerRadius::same(6), opaque_fill),
        ],
        1.0,
        "mid rounded rect",
    );
}

/// Axis-aligned textured rects (1:1 icon blit and scaled bilinear/nearest) must match the
/// tessellator (bit-exact on 1:1 and nearest; <= 1 LSB on scaled bilinear where barycentric
/// vs linear UV stepping can differ by a float ULP at a half-step boundary).
#[test]
fn textured_rect_fast_path_matches_tessellator() {
    use epaint::{Brush, textures::TextureFilter};
    use std::sync::Arc;

    let mut icon_pixels = Vec::with_capacity(16 * 16);
    for y in 0..16u16 {
        for x in 0..16u16 {
            let a = if (x + y) % 5 == 0 {
                0
            } else if (x + y) % 3 == 0 {
                255
            } else {
                ((x * 11 + y * 7) % 250).max(1) as u8
            };
            let r = (((x * 16) * u16::from(a)) / 255) as u8;
            let g = (((y * 16) * u16::from(a)) / 255) as u8;
            let b = ((((x ^ y) * 16) * u16::from(a)) / 255) as u8;
            icon_pixels.push(Color32::from_rgba_premultiplied(r, g, b, a));
        }
    }

    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let icon_id = TextureId::Managed(1);
    let full_uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

    for filter in [TextureFilter::Linear, TextureFilter::Nearest] {
        let tex_opts = TextureOptions {
            magnification: filter,
            minification: filter,
            ..Default::default()
        };
        let icon_delta = ImageDelta::full(ColorImage::new([16, 16], icon_pixels.clone()), tex_opts);
        for (label, rect, ppp, tint) in [
            (
                "1:1 white",
                Rect::from_min_max(pos2(8.0, 8.0), pos2(24.0, 24.0)),
                1.0f32,
                Color32::WHITE,
            ),
            (
                "1:1 tinted",
                Rect::from_min_max(pos2(8.0, 8.0), pos2(24.0, 24.0)),
                1.0f32,
                Color32::from_rgba_premultiplied(120, 160, 200, 200),
            ),
            (
                "scaled white",
                Rect::from_min_max(pos2(8.0, 8.0), pos2(24.0, 24.0)),
                // 2.0x puts Nearest pixel centers at .25/.75 (away from exact integer
                // texel discontinuities where 1-ULP barycentric drift picks a neighbor).
                if filter == TextureFilter::Nearest {
                    2.0f32
                } else {
                    1.5f32
                },
                Color32::WHITE,
            ),
            (
                "scaled tinted",
                Rect::from_min_max(pos2(8.0, 8.0), pos2(24.0, 24.0)),
                if filter == TextureFilter::Nearest {
                    2.0f32
                } else {
                    1.5f32
                },
                Color32::from_rgba_premultiplied(100, 180, 120, 210),
            ),
        ] {
            let mut shape = RectShape::filled(rect, CornerRadius::ZERO, tint);
            shape.brush = Some(Arc::new(Brush {
                fill_texture_id: icon_id,
                uv: full_uv,
            }));
            let shapes = vec![
                filled(0.0, 0.0, 96.0, 72.0, Color32::from_rgb(0x28, 0x24, 0x20)),
                Shape::Rect(shape),
            ];
            let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(W as f32 / ppp, H as f32 / ppp));
            let clipped: Vec<ClippedShape> = shapes
                .into_iter()
                .map(|s| ClippedShape::new(clip, s))
                .collect();

            let mut bufs = Vec::new();
            for fast in [true, false] {
                let mut painter = Painter::new();
                painter.set_texture(TextureId::Managed(0), &atlas);
                painter.set_texture(icon_id, &icon_delta);
                let mut buf = vec![0u32; (W * H) as usize];
                let mut target = Target::new(&mut buf, W, H).expect("target");
                Painter::clear(&mut target, BG);
                let c = ctx(ppp);
                if fast {
                    painter.paint_shapes(&mut target, &c, clipped.clone());
                } else {
                    let prims = epaint::Tessellator::new(ppp, c.options, [1, 1], vec![])
                        .tessellate_shapes(clipped.clone());
                    painter.paint(&mut target, ppp, &prims);
                }
                assert_eq!(painter.missing_texture_draws(), 0);
                bufs.push(buf);
            }

            // Check interior pixels strictly (0 diff on 1:1, <= 1 LSB on scaled bilinear)
            // and allow up to 2 LSB only on the 1-px right/bottom feathering edge where
            // `raster::triangle_impl` intentionally uses biased edge weights for barycentrics
            // (which can nudge both bilerp and blend_over across .5 boundaries together).
            let r_min_x = (rect.min.x * ppp).round() as u32;
            let r_min_y = (rect.min.y * ppp).round() as u32;
            let r_max_x = (rect.max.x * ppp).round() as u32;
            let r_max_y = (rect.max.y * ppp).round() as u32;
            let is_1to1 = (ppp - 1.0).abs() < 1e-4;
            let interior_limit = u8::from(!is_1to1);
            let edge_limit = 2;

            for (idx, (&a, &b)) in bufs[0].iter().zip(&bufs[1]).enumerate() {
                let x = idx as u32 % W;
                let y = idx as u32 / W;
                let on_feather_edge = (x + 1 == r_max_x && y >= r_min_y && y < r_max_y)
                    || (y + 1 == r_max_y && x >= r_min_x && x < r_max_x);
                let limit = if on_feather_edge {
                    edge_limit
                } else {
                    interior_limit
                };
                for shift in [16, 8, 0] {
                    let da = ((a >> shift) & 0xff) as u8;
                    let db = ((b >> shift) & 0xff) as u8;
                    let d = da.abs_diff(db);
                    assert!(
                        d <= limit,
                        "{label} ({filter:?}): diff {d} > {limit} at ({x}, {y}): {a:06x} fast vs {b:06x} slow"
                    );
                }
            }
        }
    }
}

/// Clear-elision in `paint_shapes_damaged` must produce the exact same pixels as full
/// clear + paint even when leading opaque panels cover all or part of the window.
#[test]
fn clear_elision_matches_full_clear_for_multi_panel_layouts() {
    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(W as f32, H as f32));
    // Side panel (0..24) + top bar (24..96, 0..16) + central panel (24..96, 16..72),
    // with a translucent overlay on top and a partial layout leaving bottom-right exposed.
    let layouts = [
        vec![
            ClippedShape::new(
                clip,
                filled(0.0, 0.0, 24.0, 72.0, Color32::from_rgb(32, 32, 32)),
            ),
            ClippedShape::new(
                clip,
                filled(
                    4.0,
                    4.0,
                    20.0,
                    20.0,
                    Color32::from_rgba_premultiplied(20, 40, 60, 128),
                ),
            ),
            ClippedShape::new(
                clip,
                filled(24.0, 0.0, 96.0, 16.0, Color32::from_rgb(40, 40, 40)),
            ),
            ClippedShape::new(
                clip,
                filled(24.0, 16.0, 96.0, 72.0, Color32::from_rgb(24, 24, 24)),
            ),
        ],
        vec![
            ClippedShape::new(
                clip,
                filled(0.0, 0.0, 24.0, 72.0, Color32::from_rgb(32, 32, 32)),
            ),
            // Leaves (24..96, 0..72) showing clear color under a translucent rect!
            ClippedShape::new(
                clip,
                filled(
                    12.0,
                    12.0,
                    80.0,
                    60.0,
                    Color32::from_rgba_premultiplied(20, 60, 100, 128),
                ),
            ),
        ],
    ];

    let c = ctx(1.0);
    for (idx, shapes) in layouts.into_iter().enumerate() {
        let mut dmg_painter = Painter::new();
        dmg_painter.set_texture(TextureId::Managed(0), &atlas);
        let mut dmg_buf = vec![0x00ff_00ff; (W * H) as usize]; // sentinel junk before paint!
        {
            let mut target = Target::new(&mut dmg_buf, W, H).expect("target");
            dmg_painter.paint_shapes_damaged(&mut target, &c, shapes.clone(), BG, true);
        }

        let mut ref_painter = Painter::new();
        ref_painter.set_texture(TextureId::Managed(0), &atlas);
        let mut ref_buf = vec![0u32; (W * H) as usize];
        {
            let mut target = Target::new(&mut ref_buf, W, H).expect("target");
            Painter::clear(&mut target, BG);
            ref_painter.paint_shapes(&mut target, &c, shapes);
        }
        assert_eq!(dmg_buf, ref_buf, "layout {idx} diverged");
    }
}

/// Additive premultiplied colors (`a == 0`, non-zero RGB) must add to the destination
/// identically through uniform triangles and textured rects instead of being skipped.
#[test]
fn additive_colors_and_texels_blend_identically() {
    use epaint::{Brush, textures::TextureFilter};
    use std::sync::Arc;

    let bg = filled(0.0, 0.0, 96.0, 72.0, Color32::from_rgb(0x20, 0x30, 0x40));
    let additive_rect = filled(
        12.0,
        12.0,
        60.0,
        48.0,
        Color32::from_rgb_additive(64, 96, 128),
    );
    let uniform_fast = render(&[bg.clone(), additive_rect.clone()], 1.0, true);
    let uniform_slow = render(&[bg.clone(), additive_rect], 1.0, false);
    assert_eq!(uniform_fast, uniform_slow, "additive uniform rect diverged");
    // Confirm the additive uniform rect actually brightened the interior (not both no-ops).
    assert_eq!(uniform_fast[20 * W as usize + 20], 0x0060_90c0);

    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let tex_id = TextureId::Managed(1);
    let tex_delta = ImageDelta::full(
        ColorImage::new(
            [16, 16],
            vec![Color32::from_rgb_additive(40, 80, 120); 16 * 16],
        ),
        TextureOptions {
            magnification: TextureFilter::Nearest,
            minification: TextureFilter::Nearest,
            ..Default::default()
        },
    );
    let mut textured = RectShape::filled(
        Rect::from_min_max(pos2(10.0, 10.0), pos2(26.0, 26.0)),
        CornerRadius::ZERO,
        Color32::WHITE,
    );
    textured.brush = Some(Arc::new(Brush {
        fill_texture_id: tex_id,
        uv: Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
    }));
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(W as f32, H as f32));
    let clipped = vec![
        ClippedShape::new(clip, bg),
        ClippedShape::new(clip, Shape::Rect(textured)),
    ];
    let c = ctx(1.0);
    let mut fast_buf = vec![0u32; (W * H) as usize];
    let mut slow_buf = vec![0u32; (W * H) as usize];
    {
        let mut painter = Painter::new();
        painter.set_texture(TextureId::Managed(0), &atlas);
        painter.set_texture(tex_id, &tex_delta);
        let mut target = Target::new(&mut fast_buf, W, H).expect("target");
        Painter::clear(&mut target, BG);
        painter.paint_shapes(&mut target, &c, clipped.clone());
    }
    {
        let mut painter = Painter::new();
        painter.set_texture(TextureId::Managed(0), &atlas);
        painter.set_texture(tex_id, &tex_delta);
        let mut target = Target::new(&mut slow_buf, W, H).expect("target");
        Painter::clear(&mut target, BG);
        let prims =
            epaint::Tessellator::new(1.0, c.options, [1, 1], vec![]).tessellate_shapes(clipped);
        painter.paint(&mut target, 1.0, &prims);
    }
    assert_eq!(fast_buf, slow_buf, "additive textured rect diverged");
    // Confirm the additive texels actually brightened the interior (not both no-ops).
    assert_eq!(fast_buf[14 * W as usize + 14], 0x0048_80b8);
}

/// Oversized textured rects must fall back cleanly without `i32` width/offset overflow.
#[test]
fn oversized_textured_rect_does_not_overflow() {
    use epaint::Brush;
    use std::sync::Arc;

    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let tex_id = TextureId::Managed(1);
    let tex_delta = ImageDelta::full(
        ColorImage::new([4, 4], vec![Color32::from_rgb(0x40, 0x80, 0xc0); 16]),
        TextureOptions::LINEAR,
    );
    let mut big = RectShape::filled(
        Rect::from_min_max(pos2(-1.0e9, -1.0e9), pos2(1.0e9, 1.0e9)),
        CornerRadius::ZERO,
        Color32::WHITE,
    );
    big.brush = Some(Arc::new(Brush {
        fill_texture_id: tex_id,
        uv: Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
    }));
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(W as f32, H as f32));
    let clipped = vec![ClippedShape::new(clip, Shape::Rect(big))];
    let mut painter = Painter::new();
    painter.set_texture(TextureId::Managed(0), &atlas);
    painter.set_texture(tex_id, &tex_delta);
    let mut buf = vec![0u32; (W * H) as usize];
    let mut target = Target::new(&mut buf, W, H).expect("target");
    Painter::clear(&mut target, BG);
    painter.paint_shapes(&mut target, &ctx(1.0), clipped);
}

/// Wider feathering (`feathering_size_in_pixels > 1.0`) softens straight edges past the
/// pixel-aligned rect, so `fast_rect` and `fast_textured_rect` must fall back to the
/// tessellator and match it bit-for-bit.
#[test]
fn wide_feathering_falls_back_to_tessellator() {
    use epaint::{Brush, textures::TextureFilter};
    use std::sync::Arc;

    let mut c = ctx(1.0);
    c.options.feathering = true;
    c.options.feathering_size_in_pixels = 3.0;

    let atlas = ImageDelta::full(
        ColorImage::new([1, 1], vec![Color32::WHITE]),
        TextureOptions::NEAREST,
    );
    let tex_id = TextureId::Managed(1);
    let tex_delta = ImageDelta::full(
        ColorImage::new([16, 16], vec![Color32::from_rgb(0x30, 0xb0, 0x70); 16 * 16]),
        TextureOptions {
            magnification: TextureFilter::Nearest,
            minification: TextureFilter::Nearest,
            ..Default::default()
        },
    );
    let mut textured = RectShape::filled(
        Rect::from_min_max(pos2(48.0, 12.0), pos2(80.0, 44.0)),
        CornerRadius::ZERO,
        Color32::WHITE,
    );
    textured.brush = Some(Arc::new(Brush {
        fill_texture_id: tex_id,
        uv: Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
    }));
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(W as f32, H as f32));
    let clipped = vec![
        ClippedShape::new(
            clip,
            filled(10.0, 12.0, 40.0, 44.0, Color32::from_rgb(0xe0, 0x80, 0x20)),
        ),
        ClippedShape::new(clip, Shape::Rect(textured)),
    ];

    let mut fast_buf = vec![0u32; (W * H) as usize];
    let mut slow_buf = vec![0u32; (W * H) as usize];
    {
        let mut painter = Painter::new();
        painter.set_texture(TextureId::Managed(0), &atlas);
        painter.set_texture(tex_id, &tex_delta);
        let mut target = Target::new(&mut fast_buf, W, H).expect("target");
        Painter::clear(&mut target, BG);
        painter.paint_shapes(&mut target, &c, clipped.clone());
    }
    {
        let mut painter = Painter::new();
        painter.set_texture(TextureId::Managed(0), &atlas);
        painter.set_texture(tex_id, &tex_delta);
        let mut target = Target::new(&mut slow_buf, W, H).expect("target");
        Painter::clear(&mut target, BG);
        let prims =
            epaint::Tessellator::new(1.0, c.options, [1, 1], vec![]).tessellate_shapes(clipped);
        painter.paint(&mut target, 1.0, &prims);
    }
    assert_eq!(
        fast_buf, slow_buf,
        "wide feathering diverged from tessellator"
    );
}

/// Non-finite triangle vertices must be skipped rather than snapping to `(0, 0)`.
#[test]
fn nan_triangle_vertex_draws_nothing() {
    let mut mesh = epaint::Mesh::default();
    mesh.vertices.push(epaint::Vertex {
        pos: pos2(f32::NAN, 10.0),
        uv: epaint::WHITE_UV,
        color: Color32::WHITE,
    });
    mesh.vertices.push(epaint::Vertex {
        pos: pos2(40.0, 0.0),
        uv: epaint::WHITE_UV,
        color: Color32::WHITE,
    });
    mesh.vertices.push(epaint::Vertex {
        pos: pos2(0.0, 40.0),
        uv: epaint::WHITE_UV,
        color: Color32::WHITE,
    });
    mesh.indices.extend_from_slice(&[0, 1, 2]);
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(W as f32, H as f32));
    let prim = epaint::ClippedPrimitive {
        clip_rect: clip,
        primitive: epaint::Primitive::Mesh(mesh),
    };
    let mut buf = vec![0u32; (W * H) as usize];
    let mut target = Target::new(&mut buf, W, H).expect("target");
    Painter::clear(&mut target, BG);
    let mut painter = Painter::new();
    painter.paint(&mut target, 1.0, &[prim]);
    let expected = vec![pack_rgb(BG.r(), BG.g(), BG.b()); (W * H) as usize];
    assert_eq!(buf, expected, "triangle with NaN vertex must not paint");
}

/// Regression test: mixing upright glyphs with >16 distinct italic fallback colors in one
/// galley must not let `paint_text`'s `cached_color` index point at an evicted `TextCurves`
/// ring slot.
#[test]
fn paint_text_invalidates_cached_color_across_fallback_curve_evictions() {
    use epaint::text::{
        FontDefinitions, FontId, Fonts, LayoutJob, SubpixelMode, TextFormat, TextOptions,
    };

    let text_opts = TextOptions {
        subpixel: SubpixelMode::Rgb,
        ..Default::default()
    };
    let mut fonts = Fonts::new(text_opts, FontDefinitions::default());
    let mut job = LayoutJob::default();
    let first_color = Color32::from_rgb(240, 40, 40);
    job.append(
        "A\n",
        0.0,
        TextFormat {
            font_id: FontId::proportional(14.0),
            color: first_color,
            ..Default::default()
        },
    );
    // 20 distinct italic glyphs go through the fallback `raster::triangle_text` path and
    // wrap `TextCurves`'s 16-entry ring buffer, evicting `first_color`'s original slot.
    for i in 0..20u8 {
        job.append(
            "X",
            0.0,
            TextFormat {
                font_id: FontId::proportional(14.0),
                color: Color32::from_rgb(20 + i * 10, 220 - i * 8, 60 + i * 7),
                italics: true,
                ..Default::default()
            },
        );
    }
    // Same color as row 0's upright glyph, immediately after the fallback evicted its slot.
    job.append(
        "\nA",
        0.0,
        TextFormat {
            font_id: FontId::proportional(14.0),
            color: first_color,
            ..Default::default()
        },
    );

    let galley = std::sync::Arc::new(fonts.layout_uncached(1.0, std::sync::Arc::new(job)));
    let delta = fonts.font_image_delta().expect("atlas delta");
    let tex_size = fonts.font_image_resolution();

    let (w, h) = (320u32, 96u32);
    let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(w as f32, h as f32));
    let pos = pos2(4.0, 4.0);
    let shape = ClippedShape::new(
        clip,
        Shape::Text(epaint::TextShape::new(
            pos,
            std::sync::Arc::clone(&galley),
            Color32::WHITE,
        )),
    );
    let shape_ctx = ShapeContext {
        pixels_per_point: 1.0,
        options: TessellationOptions::default(),
        font_tex_size: tex_size,
        prepared_discs: vec![],
    };

    let mut painter = Painter::new();
    painter.set_text_mode(TextMode::Blit);
    painter.set_text_options(&text_opts);
    painter.set_texture(TextureId::Managed(0), &delta);
    let mut buf = vec![0u32; (w * h) as usize];
    let mut target = Target::new(&mut buf, w, h).expect("target");
    Painter::clear(&mut target, BG);
    painter.paint_shapes(&mut target, &shape_ctx, vec![shape]);

    let row0 = galley.rows[0].rect().translate(pos.to_vec2());
    let row2 = galley.rows[2].rect().translate(pos.to_vec2());
    let row_pixels = |rect: Rect| -> Vec<u32> {
        let y0 = rect.min.y.floor().max(0.0) as usize;
        let y1 = rect.max.y.ceil().min(h as f32) as usize;
        let x0 = rect.min.x.floor().max(0.0) as usize;
        let x1 = rect.max.x.ceil().min(w as f32) as usize;
        let mut out = Vec::new();
        for y in y0..y1 {
            out.extend_from_slice(&buf[y * w as usize + x0..y * w as usize + x1]);
        }
        out
    };
    let bg_packed = pack_rgb(BG.r(), BG.g(), BG.b());
    let first_a = row_pixels(row0);
    let trailing_a = row_pixels(row2);
    assert!(
        first_a.iter().any(|&px| px != bg_packed),
        "row 0 'A' must have painted pixels"
    );
    assert_eq!(
        trailing_a, first_a,
        "trailing red 'A' must match row 0 after fallback curve ring eviction"
    );
}
