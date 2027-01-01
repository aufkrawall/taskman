//! The pixel buffer the software renderer draws into.

use core::ops::Range;

use emath::Rect;

/// How the fourth byte of a software surface is interpreted.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum PixelFormat {
    /// Opaque softbuffer pixels; the high byte is zero.
    #[default]
    Xrgb,
    /// Premultiplied ARGB for compositing window systems.
    Argb,
}

impl PixelFormat {
    pub(crate) fn pack(self, color: ecolor::Color32) -> u32 {
        let alpha = if self == Self::Argb { color.a() } else { 0 };
        (u32::from(alpha) << 24) | pack_rgb(color.r(), color.g(), color.b())
    }

    pub(crate) fn blend(self, src: [f32; 4], dst: u32) -> u32 {
        let rgb = crate::raster::blend_over(src, dst);
        if self == Self::Argb {
            let a = src[3] + (dst >> 24) as f32 * (1.0 - src[3] / 255.0);
            rgb | (crate::math::round_to_u8(a) << 24)
        } else {
            rgb
        }
    }
}

/// A borrowed 32-bit-per-pixel render target.
///
/// One `u32` per pixel. The default is opaque `0x00RRGGBB` for softbuffer and GDI.
/// For compositing, use [`Self::with_format`] with [`PixelFormat::Argb`] to read and
/// write premultiplied `0xAARRGGBB`. Clear a fresh buffer before painting into it.
///
/// Rows are `stride` pixels apart, which is not necessarily `width`: a platform may pad
/// scanlines for alignment.
pub struct Target<'a> {
    pixels: &'a mut [u32],
    pub(crate) format: PixelFormat,
    width: u32,
    height: u32,
    stride: u32,
    /// The rows that `pixels` holds. All of them, except for a part made by [`Self::split`].
    rows: Range<u32>,
}

impl<'a> Target<'a> {
    /// Wrap a buffer whose rows are tightly packed.
    ///
    /// Returns `None` if `pixels` is too small to hold `width * height`.
    pub fn new(pixels: &'a mut [u32], width: u32, height: u32) -> Option<Self> {
        Self::with_stride(pixels, width, height, width)
    }

    /// Wrap a buffer whose rows are `stride` pixels apart.
    pub fn with_stride(
        pixels: &'a mut [u32],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Option<Self> {
        if stride < width {
            return None;
        }
        let needed = (stride as usize).checked_mul(height as usize)?;
        // The final row only needs `width`, not the full `stride`, so a buffer that is
        // short by the last row's padding is still usable.
        let needed = needed
            .checked_sub((stride - width) as usize)
            .unwrap_or(needed);
        if pixels.len() < needed {
            return None;
        }
        Some(Self {
            pixels,
            width,
            height,
            stride,
            rows: 0..height,
            format: PixelFormat::Xrgb,
        })
    }

    /// Interpret this buffer in the specified pixel format on every read and write.
    pub fn with_format(mut self, format: PixelFormat) -> Self {
        self.format = format;
        self
    }

    /// Splits the target into horizontal bands that can be painted at the same time.
    ///
    /// Each one ends at the next row of `ends`, which have to ascend, and the last one at the last
    /// row. A band has the coordinates of the whole target and ignores what is outside of it.
    pub(crate) fn split(&mut self, ends: impl IntoIterator<Item = u32>) -> Vec<Target<'_>> {
        let (width, height, stride) = (self.width, self.height, self.stride);
        let mut start = self.rows.start;
        let last = self.rows.end;
        let mut rest = &mut *self.pixels;
        let mut bands = Vec::new();
        for end in ends.into_iter().chain([last]) {
            let end = end.clamp(start, last);
            if end == start {
                continue;
            }
            // The last row may lack its padding.
            let len = ((end - start) as usize * stride as usize).min(rest.len());
            let (pixels, below) = rest.split_at_mut(len);
            rest = below;
            bands.push(Target {
                pixels,
                width,
                height,
                stride,
                rows: start..end,
                format: self.format,
            });
            start = end;
        }
        bands
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn stride(&self) -> u32 {
        self.stride
    }

    /// The whole target as an integer rectangle, or the part of it that can be painted.
    #[inline]
    pub fn bounds(&self) -> PixelRect {
        PixelRect {
            min_x: 0,
            min_y: self.rows.start as i32,
            max_x: self.width as i32,
            max_y: self.rows.end as i32,
        }
    }

    /// Where a row starts in `pixels`.
    #[inline]
    fn row_start(&self, y: u32) -> Option<usize> {
        self.rows
            .contains(&y)
            .then(|| (y - self.rows.start) as usize * self.stride as usize)
    }

    /// One row of pixels, `width` long (padding excluded).
    ///
    /// Slicing a row once and iterating it lets the bounds check be hoisted out of the
    /// inner loop, which is why the rasterizer needs no `unsafe`.
    #[inline]
    pub fn row_mut(&mut self, y: u32) -> Option<&mut [u32]> {
        let start = self.row_start(y)?;
        self.pixels.get_mut(start..start + self.width as usize)
    }

    #[inline]
    pub fn row(&self, y: u32) -> Option<&[u32]> {
        let start = self.row_start(y)?;
        self.pixels.get(start..start + self.width as usize)
    }

    /// Fill an already-clipped rectangle with a pixel packed in this target's format.
    pub fn fill_rect(&mut self, rect: PixelRect, bgrx: u32) {
        let min_y = (rect.min_y.max(0) as u32).max(self.rows.start);
        let max_y = (rect.max_y.max(0) as u32).min(self.rows.end);
        if min_y >= max_y {
            return;
        }
        let min_x = rect.min_x.max(0) as usize;
        let max_x = (rect.max_x.max(0) as usize).min(self.width as usize);
        if min_x >= max_x {
            return;
        }
        // Full target fast path (e.g. Painter::clear): single contiguous vectorised memset.
        if min_x == 0
            && max_x == self.width as usize
            && (min_y..max_y) == self.rows
            && self.stride == self.width
        {
            let total = (self.width as usize) * self.rows.len();
            self.pixels[..total].fill(bgrx);
            return;
        }
        let span_len = max_x - min_x;
        for y in min_y..max_y {
            let start = (y - self.rows.start) as usize * self.stride as usize + min_x;
            self.pixels[start..start + span_len].fill(bgrx);
        }
    }

    /// Copy the target out as an `epaint::ColorImage`, preserving its alpha.
    ///
    /// Used by the golden-image parity tests and by screenshot capture.
    pub fn to_color_image(&self) -> epaint::ColorImage {
        let mut pixels = Vec::with_capacity((self.width as usize) * (self.height as usize));
        for y in 0..self.height {
            let Some(row) = self.row(y) else { continue };
            pixels.extend(row.iter().map(|&px| {
                let a = if self.format == PixelFormat::Argb {
                    (px >> 24) as u8
                } else {
                    255
                };
                ecolor::Color32::from_rgba_premultiplied(
                    (px >> 16) as u8,
                    (px >> 8) as u8,
                    px as u8,
                    a,
                )
            }));
        }
        epaint::ColorImage::new([self.width as usize, self.height as usize], pixels)
    }
}

/// An integer, half-open pixel rectangle: `min` inclusive, `max` exclusive.
///
/// Everything downstream of clipping works in these, never in floats. The GPU's scissor
/// is also integer, so a clip never cuts a pixel in half and clipping is an exact
/// rectangle intersection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

impl PixelRect {
    pub const NOTHING: Self = Self {
        min_x: 0,
        min_y: 0,
        max_x: 0,
        max_y: 0,
    };

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.max_x <= self.min_x || self.max_y <= self.min_y
    }

    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.max(other.min_x),
            min_y: self.min_y.max(other.min_y),
            max_x: self.max_x.min(other.max_x),
            max_y: self.max_y.min(other.max_y),
        }
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    #[inline]
    pub fn area(self) -> i64 {
        i64::from(self.width()) * i64::from(self.height())
    }

    #[inline]
    pub fn width(&self) -> i32 {
        (self.max_x - self.min_x).max(0)
    }

    #[inline]
    pub fn height(&self) -> i32 {
        (self.max_y - self.min_y).max(0)
    }
}

/// Convert an egui clip rect (in points) to integer physical pixels.
///
/// This reproduces `egui_glow`'s `set_clip_rect` **exactly**, including its use of
/// `round()` rather than floor/ceil on the outer edges. Diverging here would shift
/// clipped content by a pixel relative to the GPU backends and break the parity tests,
/// so any change must be made in both places.
pub fn clip_rect_to_pixels(clip_rect: Rect, pixels_per_point: f32, bounds: PixelRect) -> PixelRect {
    let min_x = crate::math::round_exact(pixels_per_point * clip_rect.min.x) as i32;
    let min_y = crate::math::round_exact(pixels_per_point * clip_rect.min.y) as i32;
    let max_x = crate::math::round_exact(pixels_per_point * clip_rect.max.x) as i32;
    let max_y = crate::math::round_exact(pixels_per_point * clip_rect.max.y) as i32;

    let min_x = min_x.clamp(bounds.min_x, bounds.max_x);
    let min_y = min_y.clamp(bounds.min_y, bounds.max_y);
    let max_x = max_x.clamp(min_x, bounds.max_x);
    let max_y = max_y.clamp(min_y, bounds.max_y);

    PixelRect {
        min_x,
        min_y,
        max_x,
        max_y,
    }
}

/// Pack an opaque colour into the target's `0x00RRGGBB` layout.
#[inline]
pub fn pack_rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_buffer_is_rejected_rather_than_panicking_later() {
        let mut small = vec![0u32; 10];
        assert!(Target::new(&mut small, 4, 4).is_none());
        let mut ok = vec![0u32; 16];
        assert!(Target::new(&mut ok, 4, 4).is_some());
    }

    /// The last row does not need its stride padding, only its `width` pixels. A buffer
    /// sized exactly for that must be accepted, because that is what a padded platform
    /// surface actually hands us.
    #[test]
    fn the_last_row_does_not_need_its_padding() {
        let mut buf = vec![0u32; 4 * 3 + 2]; // 3 full rows of stride 4, plus 2 of the last
        assert!(Target::with_stride(&mut buf, 2, 4, 4).is_some());
    }

    #[test]
    fn stride_smaller_than_width_is_rejected() {
        let mut buf = vec![0u32; 64];
        assert!(Target::with_stride(&mut buf, 8, 4, 4).is_none());
    }

    /// Clip conversion must match `egui_glow::set_clip_rect`, including the clamp that
    /// keeps `max >= min` so an off-screen rect degenerates to empty instead of negative.
    #[test]
    fn clip_conversion_matches_the_gpu_and_clamps_to_the_target() {
        let bounds = PixelRect {
            min_x: 0,
            min_y: 0,
            max_x: 100,
            max_y: 50,
        };
        let r = clip_rect_to_pixels(
            Rect::from_min_max(emath::pos2(10.0, 5.0), emath::pos2(20.0, 15.0)),
            2.0,
            bounds,
        );
        assert_eq!(
            r,
            PixelRect {
                min_x: 20,
                min_y: 10,
                max_x: 40,
                max_y: 30
            }
        );

        // Entirely off the right edge: clamps to an empty rect at the border, never
        // to max < min.
        let off = clip_rect_to_pixels(
            Rect::from_min_max(emath::pos2(500.0, 5.0), emath::pos2(600.0, 15.0)),
            1.0,
            bounds,
        );
        assert!(off.is_empty());
        assert!(off.max_x >= off.min_x && off.max_y >= off.min_y);
    }

    #[test]
    fn rounding_follows_the_gpu_rather_than_expanding_outward() {
        let bounds = PixelRect {
            min_x: 0,
            min_y: 0,
            max_x: 100,
            max_y: 100,
        };
        // 10.4 -> 10 and 20.6 -> 21: round(), not floor()/ceil().
        let r = clip_rect_to_pixels(
            Rect::from_min_max(emath::pos2(10.4, 10.4), emath::pos2(20.6, 20.6)),
            1.0,
            bounds,
        );
        assert_eq!(r.min_x, 10);
        assert_eq!(r.max_x, 21);
    }
}
