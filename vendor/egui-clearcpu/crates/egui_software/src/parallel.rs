//! Paints a frame with several threads.
//!
//! The target is split into horizontal bands, and each of them is painted like a frame of its own,
//! clipped to its rows. No pixel depends on another one's row, and a clip never changes a pixel
//! inside of it, so the picture is the same as with one thread. The damage tracker already relies
//! on that when it repaints a few tiles.

use core::sync::atomic::{AtomicUsize, Ordering};

use epaint::{ClippedShape, mutex::Mutex};

use crate::{
    Brush, Painter, PixelRect, ShapeContext, Target, TextMode, ThreadState, uncovered_clear_rect,
};

/// Fewer pixels than this per thread are not worth starting it.
const MIN_PIXELS_PER_THREAD: i64 = 400_000;

/// More threads than this hardly help: planning the frame and copying it to the window stay on one.
const DEFAULT_MAX_THREADS: usize = 4;

/// Text is not spread evenly over a window. With more bands than threads, one that is done early
/// takes over some of the work.
const BANDS_PER_THREAD: usize = 2;

/// What has to be painted.
pub(crate) struct Frame<'a> {
    pub ctx: &'a ShapeContext,
    pub shapes: &'a [ClippedShape],
    /// The pixels that each of `shapes` can change.
    pub shape_bounds: &'a [PixelRect],
    pub dirty_rects: &'a [PixelRect],
    pub clear: u32,
}

impl Painter {
    pub(crate) fn paint_frame(&mut self, target: &mut Target<'_>, frame: &Frame<'_>) {
        let pixels: i64 = frame.dirty_rects.iter().map(|rect| rect.area()).sum();
        let max_threads = *self.max_threads.get_or_insert_with(|| {
            std::thread::available_parallelism()
                .map_or(1, |cores| cores.get().min(DEFAULT_MAX_THREADS))
        });
        let threads = usize::try_from(pixels / MIN_PIXELS_PER_THREAD)
            .unwrap_or(1)
            .clamp(1, max_threads);
        self.paint_frame_with(target, frame, threads);
    }

    fn paint_frame_with(&mut self, target: &mut Target<'_>, frame: &Frame<'_>, threads: usize) {
        if threads <= 1 {
            let mut brush = self.brush();
            brush.paint_frame(target, frame);
            self.missing_texture_draws += brush.missing_texture_draws;
            return;
        }

        while self.more_threads.len() < threads - 1 {
            self.more_threads.push(ThreadState {
                curves: self.curves.without_tables(),
                ..Default::default()
            });
        }
        let Self {
            textures,
            text_mode,
            subpixel,
            curves,
            scratch,
            more_threads,
            missing_texture_draws,
            ..
        } = self;

        let ends = band_ends(frame.dirty_rects, threads * BANDS_PER_THREAD);
        let bands = Mutex::new(target.split(ends).into_iter());
        let missing = AtomicUsize::new(0);
        let paint_bands = |mut brush: Brush<'_>| {
            loop {
                // Not `while let`: that would hold the lock while the band is painted.
                let band = bands.lock().next();
                let Some(mut band) = band else {
                    break;
                };
                brush.paint_frame(&mut band, frame);
            }
            missing.fetch_add(brush.missing_texture_draws, Ordering::Relaxed);
        };

        let brush = Brush {
            textures,
            text_mode: *text_mode,
            subpixel: *subpixel,
            curves,
            scratch,
            missing_texture_draws: 0,
        };
        std::thread::scope(|scope| {
            for thread in &mut more_threads[..threads - 1] {
                let brush = Brush {
                    curves: &mut thread.curves,
                    scratch: &mut thread.scratch,
                    ..brush
                };
                let paint_bands = &paint_bands;
                let spawned = std::thread::Builder::new()
                    .name("egui_software".to_owned())
                    .spawn_scoped(scope, move || paint_bands(brush));
                if spawned.is_err() {
                    break; // The threads that did start paint everything.
                }
            }
            paint_bands(brush);
        });
        *missing_texture_draws += missing.into_inner();
    }
}

impl Brush<'_> {
    /// Clears and paints the dirty part of `target`.
    fn paint_frame(&mut self, target: &mut Target<'_>, frame: &Frame<'_>) {
        let bounds = target.bounds();
        let dirty_rects: Vec<PixelRect> = frame
            .dirty_rects
            .iter()
            .map(|rect| rect.intersect(bounds))
            .filter(|rect| !rect.is_empty())
            .collect();
        if dirty_rects.is_empty() {
            return;
        }
        for &rect in &dirty_rects {
            let clear_rect = if self.text_mode == TextMode::Blit {
                uncovered_clear_rect(rect, frame.shapes, frame.shape_bounds, frame.ctx)
            } else {
                rect
            };
            if !clear_rect.is_empty() {
                target.fill_rect(clear_rect, frame.clear);
            }
        }
        self.paint_flat_shapes_in_rects(
            target,
            frame.ctx,
            frame.shapes,
            Some(frame.shape_bounds),
            &dirty_rects,
        );
    }
}

/// The last rows of `count` bands with about the same number of dirty pixels, except for the last
/// band.
fn band_ends(dirty_rects: &[PixelRect], count: usize) -> Vec<u32> {
    // The number of dirty pixels per row changes only where a rect starts or ends.
    let mut edges: Vec<(i32, i64)> = dirty_rects
        .iter()
        .flat_map(|rect| {
            let width = i64::from(rect.width());
            [(rect.min_y, width), (rect.max_y, -width)]
        })
        .collect();
    edges.sort_unstable();

    let total: i64 = dirty_rects.iter().map(|rect| rect.area()).sum();
    let mut ends = Vec::new();
    let mut width = 0;
    let mut row = 0;
    let mut pixels = 0; // above `row`
    for (edge, change) in edges {
        let below = pixels + width * i64::from(edge - row);
        while ends.len() + 1 < count {
            let wanted = total * (ends.len() as i64 + 1) / count as i64;
            if below <= wanted || width == 0 {
                break;
            }
            ends.push((row + ((wanted - pixels) / width) as i32).max(0) as u32);
        }
        (row, pixels) = (edge, below);
        width += change;
    }
    ends
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(min_x: i32, min_y: i32, max_x: i32, max_y: i32) -> PixelRect {
        PixelRect {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    #[test]
    fn bands_share_the_dirty_pixels() {
        assert_eq!(band_ends(&[rect(0, 0, 100, 80)], 4), [20, 40, 60]);
        assert_eq!(band_ends(&[rect(0, 100, 100, 180)], 2), [140]);
        // Nothing is dirty between the rects.
        let rects = [rect(0, 0, 100, 10), rect(0, 500, 100, 510)];
        assert_eq!(band_ends(&rects, 4), [5, 500, 505]);
        // Side by side.
        let rects = [rect(0, 0, 10, 30), rect(50, 10, 60, 40)];
        assert_eq!(band_ends(&rects, 2), [20]);
        assert_eq!(band_ends(&[], 4), [0; 0]);
    }

    #[test]
    fn bands_cover_every_row_once() {
        let mut pixels = vec![0; 10 * 7 - 3];
        let mut target = Target::with_stride(&mut pixels, 7, 7, 10).expect("large enough");
        let mut bands = target.split([0, 2, 2, 5, 99]);
        let rows: Vec<_> = bands
            .iter()
            .map(|band| (band.bounds().min_y, band.bounds().max_y))
            .collect();
        assert_eq!(rows, [(0, 2), (2, 5), (5, 7)]);
        for (i, band) in bands.iter_mut().enumerate() {
            band.fill_rect(rect(0, 0, 7, 7), i as u32 + 1);
            assert!(band.row_mut(7).is_none());
        }
        assert!(bands[1].row(1).is_none() && bands[1].row(5).is_none());
        drop(bands);
        for (y, expected) in [1, 1, 2, 2, 2, 3, 3].into_iter().enumerate() {
            assert_eq!(target.row(y as u32), Some(&[expected; 7][..]), "row {y}");
        }
    }
}
