//! Fast path for pixel-aligned, axis-aligned rectangles.
//!
//! This is not a micro-optimisation. A typical UI is overwhelmingly rectangles -- panel
//! and window backgrounds, every table row, every heat cell, chart backgrounds, menu rows
//! -- and the panel fills alone cover the entire window. Sending those through the
//! tessellator and the generic triangle rasterizer costs roughly fifty operations per
//! pixel (three edge tests, barycentric weights, a gouraud shade, a blend) to compute a
//! constant. At 1920x1200 that is the difference between a frame that costs a millisecond
//! and one that costs a hundred.
//!
//! # Why this is allowed to be exact rather than approximate
//!
//! epaint rounds rectangles to the pixel grid by default
//! (`TessellationOptions::round_rects_to_pixels`), and its anti-aliasing is a feathered
//! fringe baked into the geometry. For a *pixel-aligned* rect that fringe lands exactly on
//! the boundary, so the triangle rasterizer -- sampling at pixel centres -- produces a
//! fully opaque interior and leaves the outside untouched. There is no partial coverage to
//! reproduce. Filling the rounded integer rectangle is therefore not an approximation of
//! the tessellated result; it *is* the tessellated result.
//!
//! That equivalence is asserted rather than trusted: `tests/spans.rs` renders every
//! accepted rect both ways and requires the buffers to match bit for bit.
//!
//! # What is deliberately excluded
//!
//! The guard in [`fast_rect`] is narrow on purpose. Rounded corners, blur (shadows),
//! textured brushes, rotation, strokes and sub-pixel-sized rects all have real geometry
//! that the tessellator handles correctly and this does not. Widening the guard to "look
//! close enough" is how a fast path starts drawing subtly wrong pixels.

use ecolor::Color32;
use emath::{Pos2, Rect};
use epaint::textures::{TextureFilter, TextureWrapMode};
use epaint::{RectShape, Stroke, StrokeKind, TessellationOptions, TextureId};

use crate::math::{ceil_exact, floor_exact, round_exact, round_to_u8};
use crate::target::{PixelRect, Target, pack_rgb};
use crate::texture::Texture;

/// The integer pixel rectangle to fill, if this shape qualifies for the fast path.
///
/// Returns `None` whenever the tessellator would produce anything other than a solid
/// axis-aligned block of one colour.
pub fn fast_rect(
    shape: &RectShape,
    pixels_per_point: f32,
    options: &TessellationOptions,
) -> Option<PixelRect> {
    let RectShape {
        rect,
        corner_radius,
        fill,
        stroke,
        blur_width,
        brush,
        angle,
        round_to_pixels,
        ..
    } = shape;

    if !corner_radius.is_same() || corner_radius.nw != 0 {
        return None; // rounded corners have arcs
    }
    if *blur_width != 0.0 || brush.is_some() || *angle != 0.0 {
        return None; // shadows, textures and rotation are real geometry
    }
    if !stroke.is_empty() {
        return None; // the stroke is a separate band; let the tessellator place it
    }
    if *fill == Color32::TRANSPARENT {
        return None; // nothing to draw, but let the normal path decide that
    }
    if options.feathering && options.feathering_size_in_pixels > 1.0001 {
        return None; // wider feathering bleeds outside the pixel-aligned edges
    }
    if !round_to_pixels.unwrap_or(options.round_rects_to_pixels) {
        return None; // not snapped, so the edges genuinely are anti-aliased
    }
    if !rect.is_finite() || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }

    // Same rounding the tessellator applies, then into physical pixels.
    let min_x = round_exact(rect.min.x * pixels_per_point);
    let min_y = round_exact(rect.min.y * pixels_per_point);
    let max_x = round_exact(rect.max.x * pixels_per_point);
    let max_y = round_exact(rect.max.y * pixels_per_point);
    if ![min_x, min_y, max_x, max_y].iter().all(|v| v.is_finite()) {
        return None;
    }

    // A rect thinner than the feathering is drawn by the tessellator as a faded line
    // rather than a solid block -- that is how sub-pixel-width chart gridlines stay light
    // -- so anything that small must not take this path.
    let feather_px = 1.0;
    if max_x - min_x < 2.0 * feather_px || max_y - min_y < 2.0 * feather_px {
        return None;
    }

    // These casts saturate rather than wrap, and no margin is added after them, so an
    // edge that overflows `i32` can only end up further off screen: every caller
    // intersects the result with a clip or target rect. A path that adds a margin cannot
    // rely on that -- `damage::shape_pixel_bounds` clamps in points before its cast.
    Some(PixelRect {
        min_x: min_x as i32,
        min_y: min_y as i32,
        max_x: max_x as i32,
        max_y: max_y as i32,
    })
}

/// Fast path for axis-aligned, pixel-snapped `Shape::LineSegment`s with an exact integer
/// width in physical pixels (such as 1 px table dividers and separators).
///
/// Mirrors `Tessellator::tessellate_line_segment` + `stroke_and_fill_path`'s thick-line
/// open-path feathering when `feathering_size_in_pixels == 1.0`.
pub fn fast_line(
    points: [Pos2; 2],
    stroke: Stroke,
    pixels_per_point: f32,
    options: &TessellationOptions,
) -> Option<PixelRect> {
    if stroke.width <= 0.0 || !stroke.width.is_finite() || stroke.color == Color32::TRANSPARENT {
        return None;
    }
    if !options.round_line_segments_to_pixels
        || !options.feathering
        || (options.feathering_size_in_pixels - 1.0).abs() > 1.0e-4
    {
        return None;
    }
    let [a, b] = points;
    if !a.is_finite() || !b.is_finite() {
        return None;
    }
    let width_px_f = stroke.width * pixels_per_point;
    let width_px = round_exact(width_px_f);
    if width_px < 1.0 || width_px > 64.0 || (width_px_f - width_px).abs() > 1.0e-4 {
        return None;
    }
    let w_px = width_px as i32;
    let feathering_pts = options.feathering_size_in_pixels / pixels_per_point;
    let quarter_pixel = 0.25 * feathering_pts;

    const PX_LIMIT: f32 = 1.0e7;
    if a.x == b.x && a.y != b.y {
        let (y_lo, y_hi) = if a.y < b.y { (a.y, b.y) } else { (b.y, a.y) };
        let y0_f = round_exact((y_lo + quarter_pixel) * pixels_per_point - 0.5);
        let y1_f = round_exact((y_hi - quarter_pixel) * pixels_per_point - 0.5);
        if y0_f.abs() > PX_LIMIT || y1_f.abs() > PX_LIMIT || y0_f >= y1_f {
            return None;
        }
        let (min_x, max_x) = if w_px % 2 == 1 {
            let cx = round_exact(a.x * pixels_per_point - 0.5);
            if cx.abs() > PX_LIMIT {
                return None;
            }
            let half = w_px / 2;
            (cx as i32 - half, cx as i32 + half + 1)
        } else {
            let cx = round_exact(a.x * pixels_per_point);
            if cx.abs() > PX_LIMIT {
                return None;
            }
            let half = w_px / 2;
            (cx as i32 - half, cx as i32 + half)
        };
        Some(PixelRect {
            min_x,
            min_y: y0_f as i32,
            max_x,
            max_y: y1_f as i32 + 1,
        })
    } else if a.y == b.y && a.x != b.x {
        let (x_lo, x_hi) = if a.x < b.x { (a.x, b.x) } else { (b.x, a.x) };
        let x0_f = round_exact((x_lo + quarter_pixel) * pixels_per_point - 0.5);
        let x1_f = round_exact((x_hi - quarter_pixel) * pixels_per_point - 0.5);
        if x0_f.abs() > PX_LIMIT || x1_f.abs() > PX_LIMIT || x0_f >= x1_f {
            return None;
        }
        let (min_y, max_y) = if w_px % 2 == 1 {
            let cy = round_exact(a.y * pixels_per_point - 0.5);
            if cy.abs() > PX_LIMIT {
                return None;
            }
            let half = w_px / 2;
            (cy as i32 - half, cy as i32 + half + 1)
        } else {
            let cy = round_exact(a.y * pixels_per_point);
            if cy.abs() > PX_LIMIT {
                return None;
            }
            let half = w_px / 2;
            (cy as i32 - half, cy as i32 + half)
        };
        Some(PixelRect {
            min_x: x0_f as i32,
            min_y,
            max_x: x1_f as i32 + 1,
            max_y,
        })
    } else {
        None
    }
}

/// Parameters for a fast-path axis-aligned textured rectangle (typically UI / process icons).
#[derive(Clone, Copy)]
pub struct FastTexturedRect {
    pub rect: PixelRect,
    pub texture_id: TextureId,
    pub uv: Rect,
    pub tint: Color32,
}

/// Qualify an unrotated, square, unstroked textured `RectShape` (excluding the managed
/// font atlas, which uses `TextCurves` / LCD coverage rules).
pub fn fast_textured_rect(
    shape: &RectShape,
    pixels_per_point: f32,
    options: &TessellationOptions,
) -> Option<FastTexturedRect> {
    let RectShape {
        rect,
        corner_radius,
        fill,
        stroke,
        blur_width,
        brush,
        angle,
        round_to_pixels,
        ..
    } = shape;

    let brush = brush.as_deref()?;
    if brush.fill_texture_id == TextureId::default() {
        return None;
    }
    if !corner_radius.is_same() || corner_radius.nw != 0 {
        return None;
    }
    if *blur_width != 0.0 || *angle != 0.0 || !stroke.is_empty() || *fill == Color32::TRANSPARENT {
        return None;
    }
    if options.feathering && options.feathering_size_in_pixels > 1.0001 {
        return None;
    }
    if !round_to_pixels.unwrap_or(options.round_rects_to_pixels) {
        return None;
    }
    if !rect.is_finite()
        || rect.width() <= 0.0
        || rect.height() <= 0.0
        || rect.min.x < -1.0e6
        || rect.min.y < -1.0e6
        || rect.max.x > 1.0e6
        || rect.max.y > 1.0e6
    {
        return None;
    }
    if !brush.uv.min.is_finite() || !brush.uv.max.is_finite() {
        return None;
    }

    let min_x = round_exact(rect.min.x * pixels_per_point);
    let min_y = round_exact(rect.min.y * pixels_per_point);
    let max_x = round_exact(rect.max.x * pixels_per_point);
    let max_y = round_exact(rect.max.y * pixels_per_point);
    if ![min_x, min_y, max_x, max_y]
        .iter()
        .all(|v| v.is_finite() && v.abs() <= 1.0e7)
    {
        return None;
    }
    if max_x - min_x < 2.0 || max_y - min_y < 2.0 {
        return None;
    }

    Some(FastTexturedRect {
        rect: PixelRect {
            min_x: min_x as i32,
            min_y: min_y as i32,
            max_x: max_x as i32,
            max_y: max_y as i32,
        },
        texture_id: brush.fill_texture_id,
        uv: brush.uv,
        tint: *fill,
    })
}

#[inline(always)]
fn wrap_texel(v: i64, size: i64, mode: TextureWrapMode) -> usize {
    if size <= 0 {
        return 0;
    }
    let wrapped = match mode {
        TextureWrapMode::ClampToEdge => v.clamp(0, size - 1),
        TextureWrapMode::Repeat => v.rem_euclid(size),
        TextureWrapMode::MirroredRepeat => {
            let period = 2 * size;
            let m = v.rem_euclid(period);
            if m < size { m } else { period - 1 - m }
        }
    };
    wrapped as usize
}

#[inline(always)]
fn blend_texel_white(texel: Color32, dst: &mut u32) {
    let [r, g, b, a] = texel.to_array();
    if (r | g | b | a) == 0 {
        return;
    }
    if a == 255 {
        *dst = pack_rgb(r, g, b);
        return;
    }
    let inv_a = 255 - u32::from(a);
    let d = *dst;
    let nr = u32::from(r) + div_255_round(((d >> 16) & 0xff) * inv_a);
    let ng = u32::from(g) + div_255_round(((d >> 8) & 0xff) * inv_a);
    let nb = u32::from(b) + div_255_round((d & 0xff) * inv_a);
    *dst = (nr.min(255) << 16) | (ng.min(255) << 8) | nb.min(255);
}

#[inline(always)]
fn blend_texel_tinted(texel: Color32, tint: [f32; 4], dst: &mut u32, format: crate::PixelFormat) {
    let [tr, tg, tb, ta] = texel.to_array();
    if (ta | tr | tg | tb) == 0 {
        return;
    }
    let inv_255 = 1.0 / 255.0;
    let src = [
        tint[0] * tr as f32 * inv_255,
        tint[1] * tg as f32 * inv_255,
        tint[2] * tb as f32 * inv_255,
        tint[3] * ta as f32 * inv_255,
    ];
    if src[0] > 0.0 || src[1] > 0.0 || src[2] > 0.0 || src[3] > 0.0 {
        *dst = format.blend(src, *dst);
    }
}

/// Blit a qualified axis-aligned textured rectangle directly without triangle setup.
///
/// Uses a zero-interpolation 1:1 copy when source texels line up with destination pixels,
/// and a scanline-hoisted bilinear/nearest sampler otherwise.
pub fn blit_textured_rect(
    target: &mut Target<'_>,
    clip: PixelRect,
    info: FastTexturedRect,
    tex: &Texture,
) {
    if tex.width == 0 || tex.height == 0 {
        return;
    }
    let bounds = clip.intersect(target.bounds()).intersect(info.rect);
    if bounds.is_empty() {
        return;
    }

    let rect_w = info.rect.width();
    let rect_h = info.rect.height();
    if rect_w <= 0 || rect_h <= 0 {
        return;
    }

    let format = target.format;
    let is_white = info.tint == Color32::WHITE && format == crate::PixelFormat::Xrgb;
    let tint_f = info.tint.to_array().map(f32::from);

    // Exact 1:1 texel-to-pixel alignment check:
    // At pixel center `(x + 0.5)`, `u * tex.width - 0.5` lands on an exact integer texel,
    // so both `Linear` and `Nearest` sample a single texel with zero interpolation.
    let u0_f = info.uv.min.x * tex.width as f32;
    let u1_f = info.uv.max.x * tex.width as f32;
    let v0_f = info.uv.min.y * tex.height as f32;
    let v1_f = info.uv.max.y * tex.height as f32;
    let u0_r = round_exact(u0_f);
    let u1_r = round_exact(u1_f);
    let v0_r = round_exact(v0_f);
    let v1_r = round_exact(v1_f);
    let eps = 1.0e-4;
    let exact_1to1 = (u0_f - u0_r).abs() <= eps
        && (u1_f - u1_r).abs() <= eps
        && (v0_f - v0_r).abs() <= eps
        && (v1_f - v1_r).abs() <= eps
        && (u1_r - u0_r) == rect_w as f32
        && (v1_r - v0_r) == rect_h as f32
        && u0_r >= 0.0
        && v0_r >= 0.0
        && u1_r <= tex.width as f32
        && v1_r <= tex.height as f32;

    if exact_1to1 {
        let u0 = u0_r as i32;
        let v0 = v0_r as i32;
        let x_off = u0 + (bounds.min_x - info.rect.min_x);
        let count = (bounds.max_x - bounds.min_x) as usize;
        for y in bounds.min_y..bounds.max_y {
            let src_y = (v0 + (y - info.rect.min_y)) as usize;
            let src_start = src_y * tex.width + x_off as usize;
            let src_slice = &tex.pixels[src_start..src_start + count];
            let Some(dst_row) = target.row_mut(y as u32) else {
                continue;
            };
            let dst_slice = &mut dst_row[bounds.min_x as usize..bounds.max_x as usize];
            if is_white {
                for (&texel, dst) in src_slice.iter().zip(dst_slice.iter_mut()) {
                    blend_texel_white(texel, dst);
                }
            } else {
                for (&texel, dst) in src_slice.iter().zip(dst_slice.iter_mut()) {
                    blend_texel_tinted(texel, tint_f, dst, format);
                }
            }
        }
        return;
    }

    // Scaled axis-aligned blit: hoist row-constant `v` lookup outside the horizontal loop.
    let inv_w = 1.0 / rect_w as f32;
    let inv_h = 1.0 / rect_h as f32;
    let du = (info.uv.max.x - info.uv.min.x) * inv_w;
    let dv = (info.uv.max.y - info.uv.min.y) * inv_h;
    let tex_w_f = tex.width as f32;
    let tex_h_f = tex.height as f32;
    let tex_w_i = tex.width as i64;
    let tex_h_i = tex.height as i64;
    let wrap_mode = tex.options.wrap_mode;

    let step_tx = du * tex_w_f;
    let start_dx = (bounds.min_x - info.rect.min_x) as f32 + 0.5;
    if tex.options.magnification == TextureFilter::Linear {
        let start_tx = (info.uv.min.x + start_dx * du) * tex_w_f - 0.5;

        for y in bounds.min_y..bounds.max_y {
            let dy = (y - info.rect.min_y) as f32 + 0.5;
            let ty = (info.uv.min.y + dy * dv) * tex_h_f - 0.5;
            let y0_f = floor_exact(ty);
            let fy = ty - y0_f;
            let y0 = y0_f as i64;
            let row0_idx = wrap_texel(y0, tex_h_i, wrap_mode) * tex.width;
            let row1_idx = wrap_texel(y0.saturating_add(1), tex_h_i, wrap_mode) * tex.width;
            let row0 = &tex.pixels[row0_idx..row0_idx + tex.width];
            let row1 = &tex.pixels[row1_idx..row1_idx + tex.width];

            let Some(dst_row) = target.row_mut(y as u32) else {
                continue;
            };
            let dst_slice = &mut dst_row[bounds.min_x as usize..bounds.max_x as usize];

            for (col, dst) in dst_slice.iter_mut().enumerate() {
                let tx = start_tx + col as f32 * step_tx;
                let x0_f = floor_exact(tx);
                let fx = tx - x0_f;
                let x0 = x0_f as i64;
                let (ix0, ix1) = if x0 >= 0 && x0 < tex_w_i - 1 {
                    (x0 as usize, (x0 + 1) as usize)
                } else {
                    (
                        wrap_texel(x0, tex_w_i, wrap_mode),
                        wrap_texel(x0.saturating_add(1), tex_w_i, wrap_mode),
                    )
                };
                let c00 = row0[ix0];
                let c10 = row0[ix1];
                let c01 = row1[ix0];
                let c11 = row1[ix1];
                let texel = if c00 == c10 && c00 == c01 && c00 == c11 {
                    c00
                } else {
                    let mut out = [0u8; 4];
                    for (i, o) in out.iter_mut().enumerate() {
                        let top = c00[i] as f32 + (c10[i] as f32 - c00[i] as f32) * fx;
                        let bottom = c01[i] as f32 + (c11[i] as f32 - c01[i] as f32) * fx;
                        *o = round_to_u8(top + (bottom - top) * fy) as u8;
                    }
                    Color32::from_rgba_premultiplied(out[0], out[1], out[2], out[3])
                };
                if is_white {
                    blend_texel_white(texel, dst);
                } else {
                    blend_texel_tinted(texel, tint_f, dst, format);
                }
            }
        }
    } else {
        let start_tx = (info.uv.min.x + start_dx * du) * tex_w_f;

        for y in bounds.min_y..bounds.max_y {
            let dy = (y - info.rect.min_y) as f32 + 0.5;
            let ty = (info.uv.min.y + dy * dv) * tex_h_f;
            let row_idx = wrap_texel(floor_exact(ty) as i64, tex_h_i, wrap_mode) * tex.width;
            let src_row = &tex.pixels[row_idx..row_idx + tex.width];

            let Some(dst_row) = target.row_mut(y as u32) else {
                continue;
            };
            let dst_slice = &mut dst_row[bounds.min_x as usize..bounds.max_x as usize];

            for (col, dst) in dst_slice.iter_mut().enumerate() {
                let tx = start_tx + col as f32 * step_tx;
                let ix = wrap_texel(floor_exact(tx) as i64, tex_w_i, wrap_mode);
                let texel = src_row[ix];
                if is_white {
                    blend_texel_white(texel, dst);
                } else {
                    blend_texel_tinted(texel, tint_f, dst, format);
                }
            }
        }
    }
}

/// Disjoint partition of a large rounded and/or stroked axis-aligned rectangle into:
/// - `fill_rects`: pure solid interior boxes filled directly via [`fill`], and
/// - `border_clips`: small corner or border strip scissors painted with the tessellated mesh.
///
/// Every pixel of the shape belongs to at most one region across `fill_rects` and
/// `border_clips`, so translucent fills are never blended twice.
pub struct RectInteriorSplit {
    pub fill_rects: [PixelRect; 3],
    pub fill_count: usize,
    pub border_clips: [PixelRect; 4],
    pub border_count: usize,
    pub fill: Color32,
}

/// Split a rounded and/or stroked pixel-aligned `RectShape` into fast interior fills plus
/// small tessellated corner/border clips when the interior is large enough to benefit.
pub fn fast_rect_interior_split(
    shape: &RectShape,
    pixels_per_point: f32,
    options: &TessellationOptions,
) -> Option<RectInteriorSplit> {
    let RectShape {
        rect,
        corner_radius,
        fill,
        stroke,
        stroke_kind,
        blur_width,
        brush,
        angle,
        round_to_pixels,
    } = shape;

    if *fill == Color32::TRANSPARENT || *blur_width != 0.0 || brush.is_some() || *angle != 0.0 {
        return None;
    }
    if !round_to_pixels.unwrap_or(options.round_rects_to_pixels) {
        return None;
    }
    if !rect.is_finite() || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    // `tessellate_rect` clamps rect coordinates to +/-1e7.
    if rect.min.x < -1.0e6 || rect.min.y < -1.0e6 || rect.max.x > 1.0e6 || rect.max.y > 1.0e6 {
        return None;
    }
    let feather_px = if options.feathering {
        options.feathering_size_in_pixels.max(0.0)
    } else {
        0.0
    };
    let feather_pts = feather_px / pixels_per_point;
    if rect.width() <= 2.0 * feather_pts || rect.height() <= 2.0 * feather_pts {
        return None;
    }

    let has_stroke = !stroke.is_empty();
    if has_stroke && (!stroke.width.is_finite() || stroke.width > 1.0e4) {
        return None;
    }
    let has_corners = corner_radius.nw > 0
        || corner_radius.ne > 0
        || corner_radius.sw > 0
        || corner_radius.se > 0;
    if !has_stroke && !has_corners {
        return None; // handled by `fast_rect`
    }
    if !has_stroke && feather_px > 1.0001 {
        return None; // wider feathering bleeds outside the straight pixel edges
    }

    // Compute exact pixel bounds of the rounded rect (matching `tessellate_rect`).
    let (min_x_f, min_y_f, max_x_f, max_y_f) = if has_stroke && *stroke_kind == StrokeKind::Middle {
        let mut r = *rect;
        stroke.round_center_to_pixel(pixels_per_point, &mut r.min.x);
        stroke.round_center_to_pixel(pixels_per_point, &mut r.min.y);
        stroke.round_center_to_pixel(pixels_per_point, &mut r.max.x);
        stroke.round_center_to_pixel(pixels_per_point, &mut r.max.y);
        (
            floor_exact(r.min.x * pixels_per_point),
            floor_exact(r.min.y * pixels_per_point),
            ceil_exact(r.max.x * pixels_per_point),
            ceil_exact(r.max.y * pixels_per_point),
        )
    } else {
        (
            round_exact(rect.min.x * pixels_per_point),
            round_exact(rect.min.y * pixels_per_point),
            round_exact(rect.max.x * pixels_per_point),
            round_exact(rect.max.y * pixels_per_point),
        )
    };
    if ![min_x_f, min_y_f, max_x_f, max_y_f]
        .iter()
        .all(|v| v.is_finite() && v.abs() <= 1.0e7)
    {
        return None;
    }
    let (min_x, min_y, max_x, max_y) = (
        min_x_f as i32,
        min_y_f as i32,
        max_x_f as i32,
        max_y_f as i32,
    );
    if max_x - min_x < 16 || max_y - min_y < 16 {
        return None;
    }

    // `tessellate_rect` adds `extra_cr_tweak = 0.4` to every non-zero corner radius, and
    // expands by stroke width for Middle/Outside. Add 2px safety margin for feathering and
    // pixel rounding so every pixel inside `fill_rects` is strictly in the solid interior.
    let cr_expand_pts = match stroke_kind {
        StrokeKind::Inside => 0.0,
        StrokeKind::Middle => stroke.width * 0.5,
        StrokeKind::Outside => stroke.width,
    };
    let cr_px = |r: u8| -> i32 {
        if r == 0 {
            0
        } else {
            let eff_pts = (f32::from(r) + cr_expand_pts + 0.4).max(stroke.width + 0.1);
            ceil_exact(eff_pts * pixels_per_point + feather_px) as i32 + 2
        }
    };
    let nw = cr_px(corner_radius.nw);
    let ne = cr_px(corner_radius.ne);
    let sw = cr_px(corner_radius.sw);
    let se = cr_px(corner_radius.se);

    if !has_stroke {
        // Unstroked rounded rect: outer edges are pixel-aligned straight lines with zero
        // partial coverage outside the four small `cr x cr` corner boxes.
        let top_h = nw.max(ne);
        let bot_h = sw.max(se);
        let mid_y0 = min_y + top_h;
        let mid_y1 = max_y - bot_h;
        if mid_y1 <= mid_y0 {
            return None;
        }
        let mid_rect = PixelRect {
            min_x,
            min_y: mid_y0,
            max_x,
            max_y: mid_y1,
        };
        if mid_rect.area() < 256 {
            return None;
        }

        let mut fill_rects = [PixelRect::NOTHING; 3];
        let mut fill_count = 0;
        let mut border_clips = [PixelRect::NOTHING; 4];
        let mut border_count = 0;

        fill_rects[fill_count] = mid_rect;
        fill_count += 1;

        if top_h > 0 {
            let top_mid_x0 = min_x + nw;
            let top_mid_x1 = max_x - ne;
            if top_mid_x1 > top_mid_x0 {
                fill_rects[fill_count] = PixelRect {
                    min_x: top_mid_x0,
                    min_y,
                    max_x: top_mid_x1,
                    max_y: mid_y0,
                };
                fill_count += 1;
                if nw > 0 {
                    border_clips[border_count] = PixelRect {
                        min_x,
                        min_y,
                        max_x: top_mid_x0,
                        max_y: mid_y0,
                    };
                    border_count += 1;
                }
                if ne > 0 {
                    border_clips[border_count] = PixelRect {
                        min_x: top_mid_x1,
                        min_y,
                        max_x,
                        max_y: mid_y0,
                    };
                    border_count += 1;
                }
            } else {
                border_clips[border_count] = PixelRect {
                    min_x,
                    min_y,
                    max_x,
                    max_y: mid_y0,
                };
                border_count += 1;
            }
        }

        if bot_h > 0 {
            let bot_mid_x0 = min_x + sw;
            let bot_mid_x1 = max_x - se;
            if bot_mid_x1 > bot_mid_x0 {
                fill_rects[fill_count] = PixelRect {
                    min_x: bot_mid_x0,
                    min_y: mid_y1,
                    max_x: bot_mid_x1,
                    max_y,
                };
                fill_count += 1;
                if sw > 0 {
                    border_clips[border_count] = PixelRect {
                        min_x,
                        min_y: mid_y1,
                        max_x: bot_mid_x0,
                        max_y,
                    };
                    border_count += 1;
                }
                if se > 0 {
                    border_clips[border_count] = PixelRect {
                        min_x: bot_mid_x1,
                        min_y: mid_y1,
                        max_x,
                        max_y,
                    };
                    border_count += 1;
                }
            } else {
                border_clips[border_count] = PixelRect {
                    min_x,
                    min_y: mid_y1,
                    max_x,
                    max_y,
                };
                border_count += 1;
            }
        }

        return Some(RectInteriorSplit {
            fill_rects,
            fill_count,
            border_clips,
            border_count,
            fill: *fill,
        });
    }

    // Stroked rect (square or rounded): one solid interior box plus 4 thin disjoint border
    // strips covering the stroke + corners + outer feathering.
    let stroke_in_px = ceil_exact((stroke.width + feather_pts) * pixels_per_point) as i32 + 2;
    let stroke_out_px = ceil_exact((cr_expand_pts + feather_pts) * pixels_per_point) as i32 + 2;
    let ox0 = min_x - stroke_out_px;
    let oy0 = min_y - stroke_out_px;
    let ox1 = max_x + stroke_out_px;
    let oy1 = max_y + stroke_out_px;

    let ix0 = min_x + stroke_in_px;
    let ix1 = max_x - stroke_in_px;
    let iy0 = min_y + stroke_in_px.max(nw).max(ne);
    let iy1 = max_y - stroke_in_px.max(sw).max(se);
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }
    let interior = PixelRect {
        min_x: ix0,
        min_y: iy0,
        max_x: ix1,
        max_y: iy1,
    };
    if interior.area() < 256 {
        return None;
    }

    Some(RectInteriorSplit {
        fill_rects: [interior, PixelRect::NOTHING, PixelRect::NOTHING],
        fill_count: 1,
        border_clips: [
            // Top strip (full outer width)
            PixelRect {
                min_x: ox0,
                min_y: oy0,
                max_x: ox1,
                max_y: iy0,
            },
            // Bottom strip (full outer width)
            PixelRect {
                min_x: ox0,
                min_y: iy1,
                max_x: ox1,
                max_y: oy1,
            },
            // Left strip (between top & bottom)
            PixelRect {
                min_x: ox0,
                min_y: iy0,
                max_x: ix0,
                max_y: iy1,
            },
            // Right strip (between top & bottom)
            PixelRect {
                min_x: ix1,
                min_y: iy0,
                max_x: ox1,
                max_y: iy1,
            },
        ],
        border_count: 4,
        fill: *fill,
    })
}

#[inline(always)]
pub(crate) fn div_255_round(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

/// Blend a uniform premultiplied `color` over every pixel in `span`.
///
/// Uses branch-free SWAR (R+B packed in one `u32`, G in another) processed in 4-pixel
/// chunks so LLVM auto-vectorizes the loop onto baseline SSE2 / NEON with zero `unsafe`,
/// matching [`crate::raster::blend_over`]'s rounding bit-for-bit.
pub(crate) fn blend_uniform_span(span: &mut [u32], color: Color32) {
    let [r, g, b, a] = color.to_array();
    if (r | g | b | a) == 0 {
        return;
    }
    if a == 255 {
        span.fill(pack_rgb(r, g, b));
        return;
    }

    let inv_a = 255u32 - u32::from(a);
    let src_r = u32::from(r);
    let src_g = u32::from(g);
    let src_b = u32::from(b);

    // For normal premultiplied colours (`r, g, b <= a`), `src + div_255_round(dst * inv_a)`
    // can never exceed `a + (255 - a) = 255`, so per-channel saturation is unnecessary and
    // R+B can be computed together in one 32-bit lane pair without cross-lane carry.
    if r <= a && g <= a && b <= a {
        let src_rb = (src_r << 16) | src_b;
        let (chunks, tail) = span.as_chunks_mut::<4>();
        for chunk in chunks {
            for dst in chunk.iter_mut() {
                let d = *dst;
                let rb = d & 0x00ff_00ff;
                let g_ch = (d >> 8) & 0x00ff;
                let rb_t = rb * inv_a + 0x0080_0080;
                let rb_out = ((rb_t + ((rb_t >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff;
                let g_t = g_ch * inv_a + 128;
                let g_out = (g_t + (g_t >> 8)) >> 8;
                *dst = (src_rb + rb_out) | ((src_g + g_out) << 8);
            }
        }
        for dst in tail {
            let d = *dst;
            let rb = d & 0x00ff_00ff;
            let g_ch = (d >> 8) & 0x00ff;
            let rb_t = rb * inv_a + 0x0080_0080;
            let rb_out = ((rb_t + ((rb_t >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff;
            let g_t = g_ch * inv_a + 128;
            let g_out = (g_t + (g_t >> 8)) >> 8;
            *dst = (src_rb + rb_out) | ((src_g + g_out) << 8);
        }
    } else {
        // Super-bright / additive premultiplied colour: clamp each channel to 255.
        for dst in span {
            let d = *dst;
            let nr = (src_r + div_255_round(((d >> 16) & 0xff) * inv_a)).min(255);
            let ng = (src_g + div_255_round(((d >> 8) & 0xff) * inv_a)).min(255);
            let nb = (src_b + div_255_round((d & 0xff) * inv_a)).min(255);
            *dst = (nr << 16) | (ng << 8) | nb;
        }
    }
}

pub(crate) fn blend_span(span: &mut [u32], color: Color32, format: crate::PixelFormat) {
    if format == crate::PixelFormat::Xrgb {
        blend_uniform_span(span, color);
    } else if color.a() == 255 {
        span.fill(format.pack(color));
    } else if color.r() <= color.a() && color.g() <= color.a() && color.b() <= color.a() {
        // The same paired lanes as XRGB, with alpha beside green.
        let src = format.pack(color);
        let inv = 255 - u32::from(color.a());
        let scale = |pair: u32| {
            let t = (pair & 0x00ff_00ff) * inv + 0x0080_0080;
            ((t + ((t >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff
        };
        for dst in span {
            *dst = src + (scale(*dst) | (scale(*dst >> 8) << 8));
        }
    } else {
        let src = color.to_array().map(f32::from);
        for dst in span {
            *dst = format.blend(src, *dst);
        }
    }
}

/// Fill `rect` with a premultiplied colour, clipped.
pub fn fill(target: &mut Target<'_>, clip: PixelRect, rect: PixelRect, color: Color32) {
    let bounds = clip.intersect(target.bounds()).intersect(rect);
    if bounds.is_empty() {
        return;
    }
    let [r, g, b, a] = color.to_array();
    if (r | g | b | a) == 0 {
        return;
    }
    if a == 255 {
        target.fill_rect(bounds, target.format.pack(color));
        return;
    }

    let format = target.format;
    for y in bounds.min_y..bounds.max_y {
        let Some(row) = target.row_mut(y as u32) else {
            continue;
        };
        let Some(span) = row.get_mut(bounds.min_x as usize..bounds.max_x as usize) else {
            continue;
        };
        blend_span(span, color, format);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emath::pos2;
    use epaint::CornerRadius;

    fn plain(rect: Rect, fill: Color32) -> RectShape {
        RectShape::filled(rect, CornerRadius::ZERO, fill)
    }

    fn default_opts() -> TessellationOptions {
        TessellationOptions::default()
    }

    #[test]
    fn a_plain_pixel_aligned_rect_qualifies() {
        let s = plain(
            Rect::from_min_max(pos2(4.0, 8.0), pos2(20.0, 24.0)),
            Color32::WHITE,
        );
        assert_eq!(
            fast_rect(&s, 1.0, &default_opts()),
            Some(PixelRect {
                min_x: 4,
                min_y: 8,
                max_x: 20,
                max_y: 24
            })
        );
    }

    #[test]
    fn pixels_per_point_scales_the_result() {
        let s = plain(
            Rect::from_min_max(pos2(4.0, 8.0), pos2(20.0, 24.0)),
            Color32::WHITE,
        );
        let r = fast_rect(&s, 2.0, &default_opts()).expect("qualifies");
        assert_eq!((r.min_x, r.min_y, r.max_x, r.max_y), (8, 16, 40, 48));
    }

    /// Everything with real geometry must be refused, or the fast path draws the wrong
    /// shape. Each of these is a distinct way to get it wrong.
    #[test]
    fn shapes_with_real_geometry_are_refused() {
        let opts = default_opts();
        let base = Rect::from_min_max(pos2(4.0, 4.0), pos2(20.0, 20.0));

        let rounded = RectShape::filled(base, CornerRadius::same(4), Color32::WHITE);
        assert!(fast_rect(&rounded, 1.0, &opts).is_none(), "rounded corners");

        let mut blurred = plain(base, Color32::WHITE);
        blurred.blur_width = 4.0;
        assert!(fast_rect(&blurred, 1.0, &opts).is_none(), "blur / shadow");

        let mut rotated = plain(base, Color32::WHITE);
        rotated.angle = 0.3;
        assert!(fast_rect(&rotated, 1.0, &opts).is_none(), "rotation");

        let stroked = RectShape::new(
            base,
            CornerRadius::ZERO,
            Color32::WHITE,
            Stroke::new(1.0, Color32::RED),
            StrokeKind::Inside,
        );
        assert!(fast_rect(&stroked, 1.0, &opts).is_none(), "stroke");

        let mut unsnapped = plain(base, Color32::WHITE);
        unsnapped.round_to_pixels = Some(false);
        assert!(fast_rect(&unsnapped, 1.0, &opts).is_none(), "not snapped");

        let transparent = plain(base, Color32::TRANSPARENT);
        assert!(fast_rect(&transparent, 1.0, &opts).is_none(), "no fill");

        let wide_feather = TessellationOptions {
            feathering_size_in_pixels: 3.0,
            ..opts
        };
        assert!(
            fast_rect(&plain(base, Color32::WHITE), 1.0, &wide_feather).is_none(),
            "wide feathering"
        );

        let additive = plain(base, Color32::from_rgb_additive(32, 64, 96));
        assert!(
            fast_rect(&additive, 1.0, &opts).is_some(),
            "additive fill qualifies"
        );
    }

    /// A rect narrower than the feathering is drawn by the tessellator as a *faded* line,
    /// which is how 0.75px gridlines stay light. Taking the fast path would
    /// snap them to a solid pixel and make the chrome heavier than intended.
    #[test]
    fn sub_pixel_sized_rects_are_refused() {
        let thin = plain(
            Rect::from_min_max(pos2(4.0, 4.0), pos2(20.0, 4.75)),
            Color32::WHITE,
        );
        assert!(fast_rect(&thin, 1.0, &default_opts()).is_none());
    }

    #[test]
    fn degenerate_rects_are_refused() {
        let opts = default_opts();
        for r in [
            Rect::from_min_max(pos2(4.0, 4.0), pos2(4.0, 20.0)),
            Rect::from_min_max(pos2(20.0, 4.0), pos2(4.0, 20.0)),
            Rect::from_min_max(pos2(f32::NAN, 4.0), pos2(20.0, 20.0)),
        ] {
            assert!(
                fast_rect(&plain(r, Color32::WHITE), 1.0, &opts).is_none(),
                "{r:?}"
            );
        }
    }

    #[test]
    fn argb_span_keeps_alpha_for_every_source_opacity() {
        let format = crate::PixelFormat::Argb;
        for a in 0..=255 {
            let color = Color32::from_rgba_premultiplied(a / 2, a, 0, a);
            let mut pixels = [0, 0x2010_0820, 0x80_40_80_00, 0xffff_ffff];
            let expected = pixels.map(|dst| format.blend(color.to_array().map(f32::from), dst));
            super::blend_span(&mut pixels, color, format);
            assert_eq!(pixels, expected);
        }
    }

    #[test]
    fn opaque_fill_writes_exactly_the_rect() {
        let mut buf = vec![0u32; 64];
        let mut t = Target::new(&mut buf, 8, 8).unwrap();
        let clip = t.bounds();
        fill(
            &mut t,
            clip,
            PixelRect {
                min_x: 2,
                min_y: 2,
                max_x: 6,
                max_y: 6,
            },
            Color32::from_rgb(0x4c, 0xc2, 0xff),
        );
        assert_eq!(buf[2 * 8 + 2], pack_rgb(0x4c, 0xc2, 0xff));
        assert_eq!(buf[5 * 8 + 5], pack_rgb(0x4c, 0xc2, 0xff));
        assert_eq!(buf[8 + 2], 0, "row above untouched");
        assert_eq!(buf[2 * 8 + 6], 0, "max is exclusive");
    }

    /// The translucent path must agree with the triangle rasterizer's blend exactly, or a
    /// hover highlight drawn by one and a row fill drawn by the other will not match.
    #[test]
    fn translucent_fill_matches_the_triangle_blend() {
        let src = Color32::from_rgba_premultiplied(0x20, 0x40, 0x60, 0x80);
        let dst = pack_rgb(0x19, 0x40, 0xff);

        let mut buf = vec![dst; 4];
        let mut t = Target::new(&mut buf, 2, 2).unwrap();
        let clip = t.bounds();
        fill(
            &mut t,
            clip,
            PixelRect {
                min_x: 0,
                min_y: 0,
                max_x: 2,
                max_y: 2,
            },
            src,
        );

        let expected = crate::raster::blend_over(
            [
                src.r() as f32,
                src.g() as f32,
                src.b() as f32,
                src.a() as f32,
            ],
            dst,
        );
        assert_eq!(buf[0], expected);
    }

    /// Verify the 4-pixel SWAR blender matches float `blend_over` bit-for-bit across
    /// every alpha value, normal premultiplied colours, and super-bright additive colours.
    #[test]
    fn swar_blend_uniform_span_matches_blend_over_exhaustively() {
        let dsts = [
            pack_rgb(0, 0, 0),
            pack_rgb(0x19, 0x40, 0xff),
            pack_rgb(0x80, 0x7f, 0xfe),
            pack_rgb(0x33, 0xaa, 0x55),
            pack_rgb(255, 255, 255),
        ];
        for a in 0..=255u8 {
            let normal = Color32::from_rgba_premultiplied(a / 3, a / 2, a, a);
            let additive = Color32::from_rgba_premultiplied(200, 120, 255, a);
            for color in [normal, additive] {
                let mut buf = dsts;
                blend_uniform_span(&mut buf, color);
                let src_f = color.to_array().map(f32::from);
                for (got, &dst) in buf.iter().zip(&dsts) {
                    let want = crate::raster::blend_over(src_f, dst);
                    assert_eq!(*got, want, "a={a} color={color:?} dst={dst:06x}");
                }
            }
        }
    }

    #[test]
    fn the_clip_rect_is_respected() {
        let mut buf = vec![0u32; 64];
        let mut t = Target::new(&mut buf, 8, 8).unwrap();
        fill(
            &mut t,
            PixelRect {
                min_x: 4,
                min_y: 0,
                max_x: 8,
                max_y: 8,
            },
            PixelRect {
                min_x: 0,
                min_y: 0,
                max_x: 8,
                max_y: 8,
            },
            Color32::WHITE,
        );
        for y in 0..8 {
            for x in 0..4 {
                assert_eq!(buf[y * 8 + x], 0, "wrote left of the clip at ({x},{y})");
            }
        }
    }
}
