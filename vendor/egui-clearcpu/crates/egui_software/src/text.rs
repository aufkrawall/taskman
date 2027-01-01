//! Direct glyph blitting.
//!
//! Text could go through the triangle rasterizer like everything else -- it did in the
//! first version of this crate, and the output was correct. This path exists for one
//! reason that matters and one that is merely nice:
//!
//! * **Sub-pixel (`ClearType`) rendering needs it.** Per-channel coverage has to be blended
//!   per channel, which is not something a generic `vertex * texel` fragment path can
//!   express. A dedicated glyph blit is where that happens.
//! * A glyph is an axis-aligned, 1:1 texel-to-pixel blit, so setting up two gouraud
//!   triangles and interpolating barycentrics for it is pure overhead.
//!
//! # Why 1:1 is guaranteed, not hoped for
//!
//! `epaint::text::text_layout::tessellate_glyphs` builds each glyph quad as
//!
//! ```text
//! left_top   = round_to_pixel(glyph.pos + uv_rect.offset)
//! rect       = Rect::from_min_max(left_top, left_top + uv_rect.size)
//! ```
//!
//! with `uv_rect.size == texel_size / pixels_per_point`. Multiplying back by
//! `pixels_per_point` therefore yields an integer origin and an exactly-integer extent
//! equal to the texel extent. The mapping is 1:1 by construction, at any DPI scale
//! including fractional ones.
//!
//! That still has to be *checked* rather than assumed: italics shear the quad
//! (`text_layout.rs` offsets the top edge by `height * 0.25`), and a rotated
//! [`epaint::TextShape`] rotates it. [`blit_quad`] returns `false` for anything that is
//! not a clean axis-aligned 1:1 blit. The caller then uses the triangle path, converting
//! LCD texels to mean grayscale coverage first so transformed text keeps its weight but
//! cannot smear colored fringes.

use ecolor::Color32;
use epaint::text::SubpixelMode;

use crate::curves::{ColorCurves, TextCurves, div_255};
use crate::raster::ScreenVertex;
use crate::target::{PixelRect, Target, pack_rgb};
use crate::texture::Texture;

/// How close a coordinate must be to an integer to count as pixel-aligned.
///
/// The values arrive as `f32` after a multiply by `pixels_per_point`, so exact equality
/// is too strict; a sixteenth of a pixel is far tighter than any real misalignment and
/// far looser than float noise.
const SNAP_EPS: f32 = 1.0 / 64.0;

/// Try to draw a glyph quad as a direct 1:1 blit.
///
/// `v` is in `add_rect_with_uv` order: left-top, right-top, left-bottom, right-bottom,
/// with `pos` in physical pixels and `uv` in **texels** (not normalised -- the caller
/// must not divide by the atlas size, which would throw away exactness).
///
/// `subpixel` says what the atlas holds, and `curves` turns its coverage into alpha.
///
/// Returns `false` when the quad is not an axis-aligned 1:1 rectangle, leaving the caller
/// to tessellate it instead.
pub fn blit_quad(
    target: &mut Target<'_>,
    clip: PixelRect,
    v: &[ScreenVertex; 4],
    atlas: &Texture,
    subpixel: SubpixelMode,
    curves: &mut TextCurves,
) -> bool {
    let color = v[0].color;
    if color != v[1].color || color != v[2].color || color != v[3].color {
        return false;
    }
    let Some(rect) = validate_1to1_quad(v) else {
        return false;
    };
    if rect.is_empty || color.a() == 0 {
        return true;
    }
    // Coverage carries the alpha, so the correction needs the *straight* text colour. The
    // premultiplied one would darken faded text twice.
    let [sr, sg, sb, _] = color.to_srgba_unmultiplied();
    let color_curves = curves.for_color([sr, sg, sb]);
    blit_rect(
        target,
        clip,
        (rect.x0, rect.y0, rect.x1, rect.y1),
        (rect.u0, rect.v0),
        color,
        [sr, sg, sb],
        atlas,
        subpixel,
        color_curves,
    );
    true
}

/// Same as [`blit_quad`], with `color_curves` and straight `srgb` already hoisted by the
/// caller across a run of identically coloured glyphs.
pub(crate) fn blit_quad_prepared(
    target: &mut Target<'_>,
    clip: PixelRect,
    v: &[ScreenVertex; 4],
    atlas: &Texture,
    subpixel: SubpixelMode,
    color_curves: &ColorCurves,
    srgb: [u8; 3],
) -> bool {
    let color = v[0].color;
    if color != v[1].color || color != v[2].color || color != v[3].color {
        return false;
    }
    let Some(rect) = validate_1to1_quad(v) else {
        return false;
    };
    if rect.is_empty || color.a() == 0 {
        return true;
    }
    blit_rect(
        target,
        clip,
        (rect.x0, rect.y0, rect.x1, rect.y1),
        (rect.u0, rect.v0),
        color,
        srgb,
        atlas,
        subpixel,
        color_curves,
    );
    true
}

struct SnappedQuad {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    u0: i32,
    v0: i32,
    is_empty: bool,
}

#[inline]
fn validate_1to1_quad(v: &[ScreenVertex; 4]) -> Option<SnappedQuad> {
    let (lt, rt, lb, rb) = (&v[0], &v[1], &v[2], &v[3]);

    // Axis-aligned in both position and texture space?
    let aligned = near(lt.x, lb.x)
        && near(rt.x, rb.x)
        && near(lt.y, rt.y)
        && near(lb.y, rb.y)
        && near(lt.u, lb.u)
        && near(rt.u, rb.u)
        && near(lt.v, rt.v)
        && near(lb.v, rb.v);
    if !aligned {
        return None;
    }

    // Integer origin and integer, matching extents.
    let x0 = round_if_snapped(lt.x)?;
    let y0 = round_if_snapped(lt.y)?;
    let x1 = round_if_snapped(rt.x)?;
    let y1 = round_if_snapped(lb.y)?;
    let u0 = round_if_snapped(lt.u)?;
    let v0 = round_if_snapped(lt.v)?;
    let u1 = round_if_snapped(rt.u)?;
    let v1 = round_if_snapped(lb.v)?;
    if x1 - x0 != u1 - u0 || y1 - y0 != v1 - v0 {
        return None; // scaled, not 1:1
    }
    Some(SnappedQuad {
        x0,
        y0,
        x1,
        y1,
        u0,
        v0,
        is_empty: x1 <= x0 || y1 <= y0,
    })
}

/// Blend a single non-LCD texel (grayscale glyph or color emoji) in integer arithmetic for
/// opaque grayscale coverage and exact `blend_over` for translucent/color texels.
#[inline(always)]
fn blend_ordinary_texel(
    texel: Color32,
    dst: u32,
    [cr, cg, cb, ca]: [u8; 4],
    solid_packed: u32,
    curves: &ColorCurves,
) -> Option<u32> {
    let texel = curves.correct_gray(texel);
    let [tr, tg, tb, ta] = texel.to_array();
    if (ta | tr | tg | tb) == 0 {
        return None;
    }
    if ca == 255 && tr == ta && tg == ta && tb == ta {
        if ta == 255 {
            return Some(solid_packed);
        }
        let a = u32::from(ta);
        let inv_a = 255 - a;
        let nr = div_255(u32::from(cr) * a + ((dst >> 16) & 0xff) * inv_a);
        let ng = div_255(u32::from(cg) * a + ((dst >> 8) & 0xff) * inv_a);
        let nb = div_255(u32::from(cb) * a + (dst & 0xff) * inv_a);
        return Some((nr << 16) | (ng << 8) | nb);
    }
    if ta == 255 && ca == 255 && tr == 255 && tg == 255 && tb == 255 {
        return Some(solid_packed);
    }
    let inv_255 = 1.0f32 / 255.0;
    let src = [
        cr as f32 * tr as f32 * inv_255,
        cg as f32 * tg as f32 * inv_255,
        cb as f32 * tb as f32 * inv_255,
        ca as f32 * ta as f32 * inv_255,
    ];
    Some(crate::raster::blend_over(src, dst))
}

/// The blit itself, over an already-validated 1:1 rectangle.
#[expect(clippy::too_many_arguments)]
fn blit_rect(
    target: &mut Target<'_>,
    clip: PixelRect,
    (x0, y0, x1, y1): (i32, i32, i32, i32),
    (u0, v0): (i32, i32),
    color: Color32,
    [sr, sg, sb]: [u8; 3],
    atlas: &Texture,
    subpixel: SubpixelMode,
    curves: &ColorCurves,
) {
    let bounds = clip.intersect(target.bounds()).intersect(PixelRect {
        min_x: x0,
        min_y: y0,
        max_x: x1,
        max_y: y1,
    });
    if bounds.is_empty() {
        return;
    }

    let c_arr @ [cr, cg, cb, ca] = color.to_array();
    if ca == 0 {
        return;
    }
    let solid_packed = pack_rgb(sr, sg, sb);
    let x0_i64 = i64::from(x0);
    let u0_i64 = i64::from(u0);
    let y0_i64 = i64::from(y0);
    let v0_i64 = i64::from(v0);

    // Clamp horizontal and vertical ranges in `i64` against atlas boundaries once for the
    // entire glyph so extreme coordinates cannot overflow `i32` subtractions.
    let x_start_i64 = i64::from(bounds.min_x).max(x0_i64 - u0_i64);
    let x_end_i64 = i64::from(bounds.max_x).min(x0_i64 - u0_i64 + atlas.width as i64);
    if x_start_i64 >= x_end_i64 {
        return;
    }
    let count = (x_end_i64 - x_start_i64) as usize;
    let src_x = (u0_i64 + (x_start_i64 - x0_i64)) as usize;
    let dst_x0 = x_start_i64 as usize;
    let dst_x1 = x_end_i64 as usize;

    let y_start_i64 = i64::from(bounds.min_y).max(y0_i64 - v0_i64);
    let y_end_i64 = i64::from(bounds.max_y).min(y0_i64 - v0_i64 + atlas.height as i64);
    if y_start_i64 >= y_end_i64 {
        return;
    }
    let y_start = y_start_i64 as i32;
    let y_end = y_end_i64 as i32;
    let src_y0 = (v0_i64 + (y_start_i64 - y0_i64)) as usize;

    if target.format == crate::PixelFormat::Argb {
        for (row_idx, y) in (y_start..y_end).enumerate() {
            let start = (src_y0 + row_idx) * atlas.width + src_x;
            let Some(row) = target.row_mut(y as u32) else {
                continue;
            };
            for (&texel, dst) in atlas.pixels[start..start + count]
                .iter()
                .zip(&mut row[dst_x0..dst_x1])
            {
                let [r, g, b, a] = texel.to_array();
                if a == 0 && (r | g | b) == 0 {
                    continue;
                }
                if !subpixel.is_off() && a == 0 {
                    let coverage = if subpixel.swaps_rb() {
                        [b, g, r]
                    } else {
                        [r, g, b]
                    };
                    *dst = curves.blend_on(crate::PixelFormat::Argb, coverage, ca, *dst);
                } else {
                    let texel = curves.correct_gray(texel).to_array();
                    let src =
                        core::array::from_fn(|i| f32::from(texel[i]) * f32::from(c_arr[i]) / 255.0);
                    *dst = crate::PixelFormat::Argb.blend(src, *dst);
                }
            }
        }
        return;
    }
    if !subpixel.is_off() {
        let swaps_rb = subpixel.swaps_rb();
        if ca == 255 {
            if curves.is_achromatic() {
                let lut = &curves.lcd_tables()[0];
                let s = u32::from(sr);
                for (row_idx, y) in (y_start..y_end).enumerate() {
                    let src_start = (src_y0 + row_idx) * atlas.width + src_x;
                    let src_slice = &atlas.pixels[src_start..src_start + count];
                    let Some(dst_row) = target.row_mut(y as u32) else {
                        continue;
                    };
                    let dst_slice = &mut dst_row[dst_x0..dst_x1];
                    for (&texel, dst) in src_slice.iter().zip(dst_slice.iter_mut()) {
                        let [tr, tg, tb, ta] = texel.to_array();
                        if ta == 0 {
                            if (tr | tg | tb) == 0 {
                                continue;
                            }
                            if (tr & tg & tb) == 255 {
                                *dst = solid_packed;
                                continue;
                            }
                            let (c_r, c_b) = if swaps_rb { (tb, tr) } else { (tr, tb) };
                            let ar = u32::from(lut[usize::from(c_r)]);
                            let ag = u32::from(lut[usize::from(tg)]);
                            let ab = u32::from(lut[usize::from(c_b)]);
                            let d = *dst;
                            let nr = div_255(s * ar + ((d >> 16) & 0xff) * (255 - ar));
                            let ng = div_255(s * ag + ((d >> 8) & 0xff) * (255 - ag));
                            let nb = div_255(s * ab + (d & 0xff) * (255 - ab));
                            *dst = (nr << 16) | (ng << 8) | nb;
                        } else if let Some(pixel) =
                            blend_ordinary_texel(texel, *dst, c_arr, solid_packed, curves)
                        {
                            *dst = pixel;
                        }
                    }
                }
            } else {
                for (row_idx, y) in (y_start..y_end).enumerate() {
                    let src_start = (src_y0 + row_idx) * atlas.width + src_x;
                    let src_slice = &atlas.pixels[src_start..src_start + count];
                    let Some(dst_row) = target.row_mut(y as u32) else {
                        continue;
                    };
                    let dst_slice = &mut dst_row[dst_x0..dst_x1];
                    for (&texel, dst) in src_slice.iter().zip(dst_slice.iter_mut()) {
                        let [tr, tg, tb, ta] = texel.to_array();
                        if ta == 0 {
                            if (tr | tg | tb) == 0 {
                                continue;
                            }
                            if (tr & tg & tb) == 255 {
                                *dst = solid_packed;
                                continue;
                            }
                            let cov = if swaps_rb { [tb, tg, tr] } else { [tr, tg, tb] };
                            *dst = curves.blend_lcd_opaque(cov, *dst);
                        } else if let Some(pixel) =
                            blend_ordinary_texel(texel, *dst, c_arr, solid_packed, curves)
                        {
                            *dst = pixel;
                        }
                    }
                }
            }
        } else {
            // Translucent LCD text (`ca < 255`).
            for (row_idx, y) in (y_start..y_end).enumerate() {
                let src_start = (src_y0 + row_idx) * atlas.width + src_x;
                let src_slice = &atlas.pixels[src_start..src_start + count];
                let Some(dst_row) = target.row_mut(y as u32) else {
                    continue;
                };
                let dst_slice = &mut dst_row[dst_x0..dst_x1];
                for (&texel, dst) in src_slice.iter().zip(dst_slice.iter_mut()) {
                    let [tr, tg, tb, ta] = texel.to_array();
                    if ta == 0 {
                        if (tr | tg | tb) == 0 {
                            continue;
                        }
                        let cov = if swaps_rb { [tb, tg, tr] } else { [tr, tg, tb] };
                        *dst = curves.blend_lcd(cov, ca, *dst);
                    } else if let Some(pixel) =
                        blend_ordinary_texel(texel, *dst, c_arr, solid_packed, curves)
                    {
                        *dst = pixel;
                    }
                }
            }
        }
    } else if ca == 255 {
        // Opaque grayscale text: pure integer blend with optional gray LUT.
        let gray_table = curves.gray_table();
        let src_r = u32::from(cr);
        let src_g = u32::from(cg);
        let src_b = u32::from(cb);
        for (row_idx, y) in (y_start..y_end).enumerate() {
            let src_start = (src_y0 + row_idx) * atlas.width + src_x;
            let src_slice = &atlas.pixels[src_start..src_start + count];
            let Some(dst_row) = target.row_mut(y as u32) else {
                continue;
            };
            let dst_slice = &mut dst_row[dst_x0..dst_x1];
            for (&texel, dst) in src_slice.iter().zip(dst_slice.iter_mut()) {
                let [tr, tg, tb, ta] = texel.to_array();
                if (ta | tr | tg | tb) == 0 {
                    continue;
                }
                if tr == ta && tg == ta && tb == ta {
                    let a = match gray_table {
                        Some(table) => table[usize::from(ta)],
                        None => ta,
                    };
                    if a == 0 {
                        continue;
                    }
                    if a == 255 {
                        *dst = solid_packed;
                        continue;
                    }
                    let a = u32::from(a);
                    let inv_a = 255 - a;
                    let d = *dst;
                    let nr = div_255(src_r * a + ((d >> 16) & 0xff) * inv_a);
                    let ng = div_255(src_g * a + ((d >> 8) & 0xff) * inv_a);
                    let nb = div_255(src_b * a + (d & 0xff) * inv_a);
                    *dst = (nr << 16) | (ng << 8) | nb;
                } else if let Some(pixel) =
                    blend_ordinary_texel(texel, *dst, c_arr, solid_packed, curves)
                {
                    *dst = pixel;
                }
            }
        }
    } else {
        for (row_idx, y) in (y_start..y_end).enumerate() {
            let src_start = (src_y0 + row_idx) * atlas.width + src_x;
            let src_slice = &atlas.pixels[src_start..src_start + count];
            let Some(dst_row) = target.row_mut(y as u32) else {
                continue;
            };
            let dst_slice = &mut dst_row[dst_x0..dst_x1];
            for (&texel, dst) in src_slice.iter().zip(dst_slice.iter_mut()) {
                if let Some(pixel) = blend_ordinary_texel(texel, *dst, c_arr, solid_packed, curves)
                {
                    *dst = pixel;
                }
            }
        }
    }
}

#[inline]
fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= SNAP_EPS
}

/// Round to an integer, or `None` if the value is not close enough to one.
#[inline]
fn round_if_snapped(v: f32) -> Option<i32> {
    let r = crate::math::round_exact(v);
    if (v - r).abs() <= SNAP_EPS && r.abs() < i32::MAX as f32 {
        Some(r as i32)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use epaint::textures::TextureOptions;

    fn vert(x: f32, y: f32, u: f32, v: f32, color: Color32) -> ScreenVertex {
        ScreenVertex { x, y, u, v, color }
    }

    /// [`super::blit_quad`] with curves of its own.
    fn blit_quad(
        target: &mut Target<'_>,
        clip: PixelRect,
        v: &[ScreenVertex; 4],
        atlas: &Texture,
        (subpixel, mut curves): (SubpixelMode, TextCurves),
    ) -> bool {
        super::blit_quad(target, clip, v, atlas, subpixel, &mut curves)
    }

    fn gray() -> (SubpixelMode, TextCurves) {
        lcd(SubpixelMode::Off)
    }

    fn lcd(mode: SubpixelMode) -> (SubpixelMode, TextCurves) {
        (mode, TextCurves::default())
    }

    /// Windows' default gamma with this contrast.
    fn lcd_with_contrast(contrast: f32) -> (SubpixelMode, TextCurves) {
        let mut curves = TextCurves::default();
        curves.set_options(&epaint::text::TextOptions {
            text_contrast: contrast,
            ..Default::default()
        });
        (SubpixelMode::Rgb, curves)
    }

    /// A 4x4 atlas whose texels encode their own coordinates in the alpha channel, so a
    /// blit that is off by a texel produces a different, detectable result.
    fn ramp_atlas() -> Texture {
        let mut pixels = Vec::new();
        for y in 0..4 {
            for x in 0..4 {
                let a = ((y * 4 + x) * 17) as u8;
                pixels.push(Color32::from_rgba_premultiplied(a, a, a, a));
            }
        }
        Texture {
            pixels,
            width: 4,
            height: 4,
            options: TextureOptions::LINEAR,
        }
    }

    fn quad(x: f32, y: f32, w: f32, h: f32, u: f32, v: f32, color: Color32) -> [ScreenVertex; 4] {
        [
            vert(x, y, u, v, color),
            vert(x + w, y, u + w, v, color),
            vert(x, y + h, u, v + h, color),
            vert(x + w, y + h, u + w, v + h, color),
        ]
    }

    fn full_clip(w: u32, h: u32) -> PixelRect {
        PixelRect {
            min_x: 0,
            min_y: 0,
            max_x: w as i32,
            max_y: h as i32,
        }
    }

    #[test]
    fn one_glyph_crosses_a_transparent_edge() {
        let mut atlas = ramp_atlas();
        atlas
            .pixels
            .fill(Color32::from_rgba_premultiplied(240, 100, 10, 0));
        let q = quad(0.0, 0.0, 4.0, 4.0, 0.0, 0.0, Color32::from_white_alpha(180));
        for mode in [SubpixelMode::Rgb, SubpixelMode::Bgr] {
            let mut opaque = [0; 16];
            let mut rgba = [0; 16];
            rgba[1] = 0xff00_0000;
            rgba[2] = 0x8000_0000;
            assert!(blit_quad(
                &mut Target::new(&mut opaque, 4, 4).unwrap(),
                full_clip(4, 4),
                &q,
                &atlas,
                lcd(mode)
            ));
            let mut target = Target::new(&mut rgba, 4, 4)
                .unwrap()
                .with_format(crate::PixelFormat::Argb);
            assert!(blit_quad(
                &mut target,
                full_clip(4, 4),
                &q,
                &atlas,
                lcd(mode)
            ));
            assert_eq!(rgba[1], 0xff00_0000 | opaque[1]);
            assert_ne!(rgba[1] as u8, (rgba[1] >> 16) as u8);
            let [b, g, r, a] = rgba[0].to_le_bytes();
            assert!(a > 0 && a < 180);
            assert_eq!([r, g, b], [a; 3]);
            assert_eq!(rgba[2] & 0x00ff_ffff, rgba[0] & 0x00ff_ffff);
            assert_eq!(
                rgba[2] >> 24,
                u32::from(a) + div_255(128 * (255 - u32::from(a)))
            );
        }
    }

    #[test]
    fn a_pixel_aligned_quad_blits_texel_for_texel() {
        let atlas = ramp_atlas();
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        let q = quad(2.0, 2.0, 4.0, 4.0, 0.0, 0.0, Color32::WHITE);
        assert!(blit_quad(&mut target, full_clip(8, 8), &q, &atlas, gray()));

        // Texel (0,0) has alpha 0 -> untouched. Texel (3,3) has alpha 255 -> full white.
        assert_eq!(buf[2 * 8 + 2], 0, "the fully-transparent texel was skipped");
        assert_eq!(buf[5 * 8 + 5], pack_rgb(255, 255, 255), "the opaque texel");
    }

    /// A sheared quad -- what italics produce -- must be refused so the caller falls back
    /// to the triangle path rather than silently drawing it upright.
    #[test]
    fn a_sheared_quad_is_refused() {
        let atlas = ramp_atlas();
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        let mut q = quad(2.0, 2.0, 4.0, 4.0, 0.0, 0.0, Color32::WHITE);
        q[0].x += 1.0; // shear the top edge, as `format.italics` does
        q[1].x += 1.0;
        assert!(!blit_quad(&mut target, full_clip(8, 8), &q, &atlas, gray()));
        assert!(buf.iter().all(|&p| p == 0), "nothing was drawn");
    }

    /// A quad whose destination is larger than its source is scaled, not 1:1, and must be
    /// refused.
    #[test]
    fn a_scaled_quad_is_refused() {
        let atlas = ramp_atlas();
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        let mut q = quad(1.0, 1.0, 6.0, 6.0, 0.0, 0.0, Color32::WHITE);
        q[1].u = 4.0; // 6px wide from 4 texels
        q[3].u = 4.0;
        assert!(!blit_quad(&mut target, full_clip(8, 8), &q, &atlas, gray()));
    }

    /// A quad landing on a half-pixel is not snapped and must be refused, so it keeps the
    /// smoother triangle-path result instead of jumping by half a pixel.
    #[test]
    fn a_half_pixel_offset_quad_is_refused() {
        let atlas = ramp_atlas();
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        let q = quad(2.5, 2.0, 4.0, 4.0, 0.0, 0.0, Color32::WHITE);
        assert!(!blit_quad(&mut target, full_clip(8, 8), &q, &atlas, gray()));
    }

    #[test]
    fn the_clip_rect_is_respected() {
        let atlas = ramp_atlas();
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        let clip = PixelRect {
            min_x: 4,
            min_y: 0,
            max_x: 8,
            max_y: 8,
        };
        let q = quad(2.0, 2.0, 4.0, 4.0, 0.0, 0.0, Color32::WHITE);
        assert!(blit_quad(&mut target, clip, &q, &atlas, gray()));
        for y in 0..8 {
            for x in 0..4 {
                assert_eq!(buf[y * 8 + x], 0, "wrote left of the clip at ({x},{y})");
            }
        }
    }

    /// An empty glyph -- a space has a zero-size `uv_rect` -- is handled, not refused,
    /// so it does not fall through to the tessellator for nothing.
    #[test]
    fn an_empty_glyph_is_accepted_and_draws_nothing() {
        let atlas = ramp_atlas();
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        let q = quad(2.0, 2.0, 0.0, 0.0, 0.0, 0.0, Color32::WHITE);
        assert!(blit_quad(&mut target, full_clip(8, 8), &q, &atlas, gray()));
        assert!(buf.iter().all(|&p| p == 0));
    }

    /// A source rectangle that runs off the atlas must clip rather than wrap onto the
    /// next texel row or panic.
    #[test]
    fn a_source_rect_outside_the_atlas_is_clipped() {
        let atlas = ramp_atlas();
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        let q = quad(0.0, 0.0, 6.0, 6.0, 2.0, 2.0, Color32::WHITE);
        assert!(blit_quad(&mut target, full_clip(8, 8), &q, &atlas, gray()));
    }

    /// A texel whose channels differ must produce a pixel whose channels differ -- that
    /// is sub-pixel rendering. If this ever returns a gray pixel, the per-channel path is
    /// not being taken and there is no `ClearType`.
    #[test]
    fn subpixel_coverage_produces_a_tinted_pixel() {
        let atlas = Texture {
            // Red fully covered, green half, blue not at all. Alpha zero is the explicit
            // LCD tag used by both GPU and CPU renderers.
            pixels: vec![Color32::from_rgba_premultiplied(255, 128, 0, 0)],
            width: 1,
            height: 1,
            options: TextureOptions::NEAREST,
        };
        let mut buf = vec![0u32; 4];
        let mut target = Target::new(&mut buf, 2, 2).unwrap();
        let q = quad(0.0, 0.0, 1.0, 1.0, 0.0, 0.0, Color32::WHITE);
        assert!(blit_quad(
            &mut target,
            full_clip(2, 2),
            &q,
            &atlas,
            lcd(SubpixelMode::Rgb)
        ));

        let (r, g, b) = ((buf[0] >> 16) & 0xff, (buf[0] >> 8) & 0xff, buf[0] & 0xff);
        assert!(r > g && g > b, "expected r > g > b, got {r} {g} {b}");
    }

    /// BGR panels are handled by swapping at blend time rather than by rebuilding the
    /// atlas, because the LCD filter is symmetric. The two orders must therefore be exact
    /// mirrors of each other.
    #[test]
    fn bgr_mirrors_rgb() {
        let atlas = Texture {
            pixels: vec![Color32::from_rgba_premultiplied(255, 128, 0, 0)],
            width: 1,
            height: 1,
            options: TextureOptions::NEAREST,
        };
        let render = |mode| {
            let mut buf = vec![0u32; 4];
            let mut target = Target::new(&mut buf, 2, 2).unwrap();
            let q = quad(0.0, 0.0, 1.0, 1.0, 0.0, 0.0, Color32::WHITE);
            blit_quad(&mut target, full_clip(2, 2), &q, &atlas, lcd(mode));
            buf[0]
        };
        let rgb = render(SubpixelMode::Rgb);
        let bgr = render(SubpixelMode::Bgr);
        assert_eq!(
            (rgb >> 16) & 0xff,
            bgr & 0xff,
            "R of RGB must equal B of BGR"
        );
        assert_eq!(
            rgb & 0xff,
            (bgr >> 16) & 0xff,
            "B of RGB must equal R of BGR"
        );
        assert_eq!((rgb >> 8) & 0xff, (bgr >> 8) & 0xff, "green is unaffected");
    }

    /// Equal coverage on all three channels must produce a neutral pixel -- no tint where
    /// there is no sub-pixel difference. A stray channel swap or an off-by-one in the
    /// tables would show up here as a coloured cast across all text.
    #[test]
    fn equal_coverage_produces_no_tint() {
        let atlas = Texture {
            pixels: vec![Color32::from_rgba_premultiplied(128, 128, 128, 0)],
            width: 1,
            height: 1,
            options: TextureOptions::NEAREST,
        };
        let mut buf = vec![0u32; 4];
        let mut target = Target::new(&mut buf, 2, 2).unwrap();
        let q = quad(0.0, 0.0, 1.0, 1.0, 0.0, 0.0, Color32::WHITE);
        blit_quad(
            &mut target,
            full_clip(2, 2),
            &q,
            &atlas,
            lcd(SubpixelMode::Rgb),
        );
        let (r, g, b) = ((buf[0] >> 16) & 0xff, (buf[0] >> 8) & 0xff, buf[0] & 0xff);
        assert_eq!(r, g);
        assert_eq!(g, b);
    }

    /// Faded text must fade, not shift hue: alpha scales coverage on every channel
    /// equally.
    #[test]
    fn text_alpha_scales_coverage_without_tinting() {
        let atlas = Texture {
            pixels: vec![Color32::from_rgba_premultiplied(255, 255, 255, 0)],
            width: 1,
            height: 1,
            options: TextureOptions::NEAREST,
        };
        let render = |color| {
            let mut buf = vec![0u32; 4];
            let mut target = Target::new(&mut buf, 2, 2).unwrap();
            let q = quad(0.0, 0.0, 1.0, 1.0, 0.0, 0.0, color);
            blit_quad(
                &mut target,
                full_clip(2, 2),
                &q,
                &atlas,
                lcd(SubpixelMode::Rgb),
            );
            buf[0]
        };
        let full = render(Color32::WHITE);
        let half = render(Color32::from_rgba_premultiplied(128, 128, 128, 128));
        assert!(half < full, "half-alpha text should be dimmer");
        let (r, g, b) = ((half >> 16) & 0xff, (half >> 8) & 0xff, half & 0xff);
        assert_eq!(r, g, "fading must not tint");
        assert_eq!(g, b, "fading must not tint");

        // Solid coverage at half opacity must not be boosted by enhanced contrast.
        let render_with_contrast = |contrast| {
            let mut buf = vec![0x002b2b2b; 4];
            let mut target = Target::new(&mut buf, 2, 2).unwrap();
            let q = quad(
                0.0,
                0.0,
                1.0,
                1.0,
                0.0,
                0.0,
                Color32::from_rgba_premultiplied(128, 128, 128, 128),
            );
            blit_quad(
                &mut target,
                full_clip(2, 2),
                &q,
                &atlas,
                lcd_with_contrast(contrast),
            );
            buf[0]
        };
        assert_eq!(
            render_with_contrast(0.5),
            render_with_contrast(0.0),
            "solid interior of translucent LCD text must not change with contrast"
        );
    }

    #[test]
    fn neutral_and_tinted_lcd_coverage_use_contrast_in_the_direct_blit() {
        for coverage in [[128, 128, 128], [255, 96, 16]] {
            let atlas = Texture {
                pixels: vec![Color32::from_rgba_premultiplied(
                    coverage[0],
                    coverage[1],
                    coverage[2],
                    0,
                )],
                width: 1,
                height: 1,
                options: TextureOptions::NEAREST,
            };
            let render = |contrast| {
                let mut buf = vec![0x00ff_ffff; 4];
                let mut target = Target::new(&mut buf, 2, 2).unwrap();
                let q = quad(0.0, 0.0, 1.0, 1.0, 0.0, 0.0, Color32::BLACK);
                assert!(blit_quad(
                    &mut target,
                    full_clip(2, 2),
                    &q,
                    &atlas,
                    lcd_with_contrast(contrast)
                ));
                buf[0]
            };
            let channels =
                |pixel| ((pixel >> 16) & 0xff_u32) + ((pixel >> 8) & 0xff_u32) + (pixel & 0xff_u32);
            assert!(
                channels(render(0.5)) < channels(render(0.0)),
                "LCD coverage {coverage:?} must receive the contrast boost"
            );
        }
    }

    #[test]
    fn mixed_atlas_direct_blit_uses_lcd_only_for_tagged_texels() {
        let neutral_lcd = Color32::from_rgba_premultiplied(128, 128, 128, 0);
        let tinted_lcd = Color32::from_rgba_premultiplied(255, 96, 16, 0);
        let color_glyph = Color32::from_rgba_premultiplied(200, 40, 10, 220);
        let grayscale = Color32::from_rgba_premultiplied(96, 96, 96, 96);
        let zero = Color32::TRANSPARENT;
        let atlas = Texture {
            pixels: vec![neutral_lcd, tinted_lcd, color_glyph, grayscale, zero],
            width: 5,
            height: 1,
            options: TextureOptions::NEAREST,
        };
        let mut buf = vec![0x00101010; 8];
        let mut target = Target::new(&mut buf, 5, 1).unwrap();
        let q = quad(0.0, 0.0, 5.0, 1.0, 0.0, 0.0, Color32::WHITE);
        assert!(blit_quad(
            &mut target,
            full_clip(5, 1),
            &q,
            &atlas,
            lcd(SubpixelMode::Rgb)
        ));

        let neutral = buf[0];
        let tinted = buf[1];
        assert_eq!((neutral >> 16) & 0xff, (neutral >> 8) & 0xff);
        assert_eq!((neutral >> 8) & 0xff, neutral & 0xff);
        assert!(
            ((tinted >> 16) & 0xff) > ((tinted >> 8) & 0xff)
                && ((tinted >> 8) & 0xff) > (tinted & 0xff),
            "tagged tinted coverage must stay on the LCD path"
        );
        assert_ne!(buf[2], 0x00101010, "color glyph used the ordinary blend");
        assert_eq!(
            buf[3],
            crate::raster::blend_over([96.0, 96.0, 96.0, 96.0], 0x00101010),
            "grayscale coverage must use the ordinary premultiplied blend"
        );
        assert_eq!(buf[4], 0x00101010, "zero coverage must draw nothing");
    }
}
