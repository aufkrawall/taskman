//! A CPU (software) renderer for [`egui`](https://github.com/emilk/egui).
//!
//! This crate paints egui's output into a plain 32-bit pixel buffer with no GPU, no
//! driver, and no shader compiler. It exists because two requirements meet:
//!
//! * **Sub-pixel (`ClearType`) text.** Per-channel glyph coverage needs per-channel alpha
//!   blending. On the CPU that is a per-channel multiply. The WGPU backend has a separate
//!   dual-source font-atlas pipeline for the same atlas contract; transformed text falls
//!   back to grayscale in both renderers.
//! * **No GPU at all**, without falling back to a software *driver* like WARP or
//!   lavapipe, which emulate a whole graphics stack and cost orders of magnitude more
//!   than drawing a 2D UI needs to.
//!
//! # Correctness strategy
//!
//! This renderer is a reimplementation of `egui_glow`'s pipeline, not a new one. Every
//! decision that could differ -- the gamma-space multiply, premultiplied `ONE /
//! ONE_MINUS_SRC_ALPHA` blending, the `round()` in clip-rect conversion, the half-texel
//! offset in bilinear sampling -- is matched deliberately, so that a golden-image diff
//! against the GPU backend is a valid and very sharp correctness test. Where a comment
//! says "matches the GPU", it is load-bearing.
//!
//! # Usage
//!
//! ```no_run
//! # use egui_software::{Painter, Target};
//! # let ctx = egui::Context::default();
//! # let mut pixels = vec![0u32; 800 * 600];
//! # let full_output = ctx.run_ui(Default::default(), |_ui| {});
//! let mut painter = Painter::new();
//! // A texture can have several deltas queued in one frame (a full upload followed by
//! // atlas patches); they must be applied in order.
//! for (id, deltas) in &full_output.textures_delta.set {
//!     for delta in deltas {
//!         painter.set_texture(*id, delta);
//!     }
//! }
//!
//! let primitives = ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
//! let mut target = Target::new(&mut pixels, 800, 600).expect("buffer large enough");
//! Painter::clear(&mut target, egui::Color32::BLACK);
//! painter.paint(&mut target, full_output.pixels_per_point, &primitives);
//!
//! for id in &full_output.textures_delta.free {
//!     painter.free_texture(*id);
//! }
//! ```

mod curves;
mod damage;
mod math;
mod parallel;
mod raster;
mod span;
mod target;
mod text;
mod texture;

pub use damage::{DamageStats, MAX_BUFFER_AGE, TILE_SIZE};
pub use target::{PixelFormat, PixelRect, Target, clip_rect_to_pixels, pack_rgb};
pub use texture::{Texture, TextureStore};

use ecolor::Color32;
use emath::{Pos2, TSTransform};
use epaint::text::Galley;
use epaint::{
    ClippedPrimitive, ClippedShape, ImageDelta, Mesh, PreparedDisc, Primitive, Shape,
    TessellationOptions, Tessellator, TextShape, TextureId,
};

use raster::ScreenVertex;

/// Paints egui primitives into a [`Target`].
///
/// Owns the resident textures, so it must outlive the frames that reference them and be
/// fed every [`epaint::textures::TexturesDelta`] in order.
/// How text is drawn.
///
/// Both modes produce the same pixels for ordinary text; `blit_glyphs_never_matches`
/// asserts it. The setting exists so that test can compare them, and so a bug in the fast
/// path can be worked around without a rebuild of the tessellated one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextMode {
    /// Blit each glyph directly from the atlas. Required for sub-pixel rendering.
    #[default]
    Blit,
    /// Send glyph quads through the triangle rasterizer like any other geometry.
    Tessellate,
}

/// The inputs [`Painter::paint_shapes`] needs to tessellate non-text shapes itself.
///
/// These are exactly what `egui::Context::tessellate` reads out of the context, and a
/// caller holding an `egui::Context` can build one with
/// `ctx.fonts(|f| f.texture_atlas())` plus the memory's tessellation options.
#[derive(Clone)]
pub struct ShapeContext {
    pub pixels_per_point: f32,
    pub options: TessellationOptions,
    /// Size of the font atlas in texels, for UV normalization.
    pub font_tex_size: [usize; 2],
    pub prepared_discs: Vec<PreparedDisc>,
}

#[derive(Clone, PartialEq, Eq)]
struct TessKey {
    pixels_per_point_bits: u32,
    round_rects_to_pixels: bool,
    round_text_to_pixels: bool,
    round_line_segments_to_pixels: bool,
    coarse_tessellation_culling: bool,
    feathering: bool,
    feathering_size_bits: u32,
    prerasterized_discs: bool,
    debug_paint_clip_rects: bool,
    debug_ignore_clip_rects: bool,
    debug_paint_text_rects: bool,
    bezier_tolerance_bits: u32,
    epsilon_bits: u32,
    validate_meshes: bool,
    font_tex_size: [usize; 2],
    prepared_discs_len: usize,
    prepared_discs_hash: u64,
}

impl TessKey {
    fn from_ctx(ctx: &ShapeContext) -> Self {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for d in &ctx.prepared_discs {
            for bits in [
                d.r.to_bits(),
                d.w.to_bits(),
                d.uv.min.x.to_bits(),
                d.uv.min.y.to_bits(),
                d.uv.max.x.to_bits(),
                d.uv.max.y.to_bits(),
            ] {
                h = (h ^ u64::from(bits)).wrapping_mul(0x1000_0000_01b3);
            }
        }
        Self {
            pixels_per_point_bits: ctx.pixels_per_point.to_bits(),
            round_rects_to_pixels: ctx.options.round_rects_to_pixels,
            round_text_to_pixels: ctx.options.round_text_to_pixels,
            round_line_segments_to_pixels: ctx.options.round_line_segments_to_pixels,
            coarse_tessellation_culling: ctx.options.coarse_tessellation_culling,
            feathering: ctx.options.feathering,
            feathering_size_bits: ctx.options.feathering_size_in_pixels.to_bits(),
            prerasterized_discs: ctx.options.prerasterized_discs,
            debug_paint_clip_rects: ctx.options.debug_paint_clip_rects,
            debug_ignore_clip_rects: ctx.options.debug_ignore_clip_rects,
            debug_paint_text_rects: ctx.options.debug_paint_text_rects,
            bezier_tolerance_bits: ctx.options.bezier_tolerance.to_bits(),
            epsilon_bits: ctx.options.epsilon.to_bits(),
            validate_meshes: ctx.options.validate_meshes,
            font_tex_size: ctx.font_tex_size,
            prepared_discs_len: ctx.prepared_discs.len(),
            prepared_discs_hash: h,
        }
    }
}

#[derive(Default)]
pub struct Painter {
    textures: TextureStore,
    text_mode: TextMode,
    /// How many threads may paint a frame, see [`Self::set_max_threads`].
    max_threads: Option<usize>,
    /// What the font atlas holds. `Off` until [`Self::set_text_options`] says otherwise.
    subpixel: epaint::text::SubpixelMode,
    /// Turns glyph coverage into alpha, see [`epaint::text::GlyphBlend`].
    curves: curves::TextCurves,
    /// Primitives that named a texture we do not have. Counted rather than logged per
    /// occurrence, because a missing texture usually means *every* glyph is missing and
    /// per-primitive logging would bury the actual cause.
    missing_texture_draws: usize,
    /// Per-tile frame-to-frame damage tracker for partial clears, painting, and presents.
    damage: damage::DamageTracker,
    /// Reusable scratch buffer for flattened shape bounds during damage planning.
    damage_shape_bounds: Vec<PixelRect>,
    /// Reusable scratch buffer for flattened input shapes.
    flat_shapes: Vec<ClippedShape>,
    /// What each thread but the first keeps between frames. The first one uses `scratch`.
    more_threads: Vec<ThreadState>,
    scratch: Scratch,
}

/// Buffers that are kept between frames.
#[derive(Default)]
struct Scratch {
    /// Reusable batch and primitive buffers for tessellating non-fast-path shapes.
    batch: Vec<ClippedShape>,
    primitives: Vec<ClippedPrimitive>,
    /// Cached tessellator, rebuilt only when `ShapeContext` changes.
    cached_tess: Option<(TessKey, Tessellator)>,
}

/// What a thread needs for itself to paint a part of the frame.
#[derive(Default)]
struct ThreadState {
    curves: curves::TextCurves,
    scratch: Scratch,
}

/// Paints one part of the frame, or all of it.
struct Brush<'a> {
    textures: &'a TextureStore,
    text_mode: TextMode,
    subpixel: epaint::text::SubpixelMode,
    curves: &'a mut curves::TextCurves,
    scratch: &'a mut Scratch,
    missing_texture_draws: usize,
}

impl Painter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_text_mode(&mut self, mode: TextMode) {
        self.text_mode = mode;
    }

    pub fn subpixel(&self) -> epaint::text::SubpixelMode {
        self.subpixel
    }

    /// Follow the options the font atlas was rasterized with.
    ///
    /// Pass the atlas's own options and not a copy from the style. What a texel means depends on
    /// them, so a mismatch draws wrong colours.
    pub fn set_text_options(&mut self, options: &epaint::text::TextOptions) {
        self.subpixel = options.subpixel;
        self.curves.set_options(options);
        for thread in &mut self.more_threads {
            thread.curves.set_options(options);
        }
    }

    /// Large changes are painted by several threads. This limits their number, including the one
    /// that calls the painter. With 1, no thread is started.
    ///
    /// The picture is the same with any number.
    pub fn set_max_threads(&mut self, max_threads: usize) {
        self.max_threads = Some(max_threads.max(1));
    }

    fn brush(&mut self) -> Brush<'_> {
        Brush {
            textures: &self.textures,
            text_mode: self.text_mode,
            subpixel: self.subpixel,
            curves: &mut self.curves,
            scratch: &mut self.scratch,
            missing_texture_draws: 0,
        }
    }

    pub fn text_mode(&self) -> TextMode {
        self.text_mode
    }

    /// Apply one `set` entry from a [`epaint::textures::TexturesDelta`].
    pub fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        self.textures.set(id, delta);
    }

    /// Apply one `free` entry from a [`epaint::textures::TexturesDelta`].
    ///
    /// Must be called *after* painting the frame that the delta came from: egui frees a
    /// texture only once nothing in the finished frame references it any more.
    pub fn free_texture(&mut self, id: TextureId) {
        self.textures.free(id);
    }

    pub fn textures(&self) -> &TextureStore {
        &self.textures
    }

    /// How many primitives so far named a texture that was never uploaded.
    ///
    /// Non-zero means textures are being fed out of order, or freed too early. It is
    /// surfaced rather than logged so a caller can assert on it in tests.
    pub fn missing_texture_draws(&self) -> usize {
        self.missing_texture_draws
    }

    /// Fill the whole target with the given premultiplied colour.
    pub fn clear(target: &mut Target<'_>, color: Color32) {
        let bounds = target.bounds();
        target.fill_rect(bounds, target.format.pack(color));
    }

    /// Paint tessellated primitives.
    ///
    /// `pixels_per_point` must be the value the primitives were tessellated with;
    /// vertex positions are in points and are scaled by it here, exactly as the GPU does
    /// via `u_screen_size` and the physical-pixel viewport.
    pub fn paint(
        &mut self,
        target: &mut Target<'_>,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
    ) {
        let mut brush = self.brush();
        brush.paint_with_scissor(target, pixels_per_point, primitives, target.bounds());
        self.missing_texture_draws += brush.missing_texture_draws;
    }

    /// Paint **untessellated** shapes, intercepting text so glyphs are blitted directly.
    ///
    /// This is the entry point the `Software` renderer uses. [`Painter::paint`] remains
    /// available for callers that already have tessellated primitives, and produces the
    /// same output for everything except that it cannot do sub-pixel text.
    ///
    /// Draw order is preserved exactly: non-text shapes accumulate into a batch that is
    /// flushed through the tessellator whenever a text shape interrupts it, so a label
    /// drawn over a panel still lands over that panel.
    pub fn paint_shapes(
        &mut self,
        target: &mut Target<'_>,
        ctx: &ShapeContext,
        shapes: Vec<ClippedShape>,
    ) {
        let mut flat_shapes = core::mem::take(&mut self.flat_shapes);
        flat_shapes.clear();
        flatten_clipped_shapes(shapes, &mut flat_shapes);
        let bounds = target.bounds();
        let mut brush = self.brush();
        brush.paint_flat_shapes_in_rects(target, ctx, &flat_shapes, None, &[bounds]);
        self.missing_texture_draws += brush.missing_texture_draws;
        flat_shapes.clear();
        self.flat_shapes = flat_shapes;
    }

    /// Clear and repaint only the tiles whose shapes or render state changed
    /// since the previous call, returning the disjoint dirty rectangles so the
    /// caller can skip or restrict `present_with_damage`.
    ///
    /// Pass `force_full = true` whenever the target buffer does not preserve
    /// the previously painted frame (e.g. `softbuffer::Buffer::age() != 1`).
    pub fn paint_shapes_damaged(
        &mut self,
        target: &mut Target<'_>,
        ctx: &ShapeContext,
        shapes: Vec<ClippedShape>,
        clear: Color32,
        force_full: bool,
    ) -> DamageStats {
        self.paint_shapes_damaged_aged(target, ctx, shapes, clear, force_full, 1)
    }

    /// [`Painter::paint_shapes_damaged`] into a buffer that holds the frame presented
    /// `buffer_age` presents ago (`softbuffer::Buffer::age()`), not necessarily the
    /// last one.
    ///
    /// Such a buffer lacks the changes of every frame since, so those tiles are
    /// repainted too, from a short record of what each presented frame changed. Up to
    /// [`MAX_BUFFER_AGE`]; an age of 0 (contents undefined) or beyond what is on
    /// record is painted in full. This is what keeps Wayland incremental: its `wl_shm`
    /// buffers alternate, so every frame reports age 2, and treating that as "repaint
    /// everything" made a one-cell telemetry update cost a whole window.
    pub fn paint_shapes_damaged_aged(
        &mut self,
        target: &mut Target<'_>,
        ctx: &ShapeContext,
        shapes: Vec<ClippedShape>,
        clear: Color32,
        force_full: bool,
        buffer_age: u8,
    ) -> DamageStats {
        let mut flat_shapes = core::mem::take(&mut self.flat_shapes);
        flat_shapes.clear();
        flatten_clipped_shapes(shapes, &mut flat_shapes);
        let bounds = target.bounds();
        let clear_bgrx = target.format.pack(clear);
        let key = damage::FrameKey::new(
            target.width(),
            target.height(),
            ctx,
            (clear_bgrx, target.format),
            self.text_mode,
            self.subpixel,
            self.curves.key(),
        );
        let mut shape_bounds = core::mem::take(&mut self.damage_shape_bounds);
        let stats = self.damage.plan(
            key,
            &flat_shapes,
            ctx,
            &self.textures,
            force_full,
            buffer_age,
            bounds,
            &mut shape_bounds,
        );
        if !stats.dirty_rects.is_empty() {
            self.paint_frame(
                target,
                &parallel::Frame {
                    ctx,
                    shapes: &flat_shapes,
                    shape_bounds: &shape_bounds,
                    dirty_rects: &stats.dirty_rects,
                    clear: clear_bgrx,
                },
            );
        }
        flat_shapes.clear();
        self.flat_shapes = flat_shapes;
        self.damage_shape_bounds = shape_bounds;
        stats
    }

    /// Tell the painter the frame it just painted with
    /// [`Painter::paint_shapes_damaged_aged`] was not presented (nothing to present, a
    /// hidden window, a failed present).
    ///
    /// Its record of per-present changes must count presents, because a buffer's age
    /// does: an unpresented frame left on record would make the next older buffer skip
    /// tiles it still lacks. Dropping the entry only ever repaints more.
    pub fn forget_unpresented_frame(&mut self) {
        self.damage.forget_last_frame();
    }
}

impl Brush<'_> {
    fn paint_with_scissor(
        &mut self,
        target: &mut Target<'_>,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        scissor: PixelRect,
    ) {
        let bounds = target.bounds().intersect(scissor);
        if bounds.is_empty() {
            return;
        }
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let clip = clip_rect_to_pixels(*clip_rect, pixels_per_point, bounds);
            if clip.is_empty() {
                continue;
            }
            match primitive {
                Primitive::Mesh(mesh) => self.paint_mesh(target, clip, pixels_per_point, mesh),
                Primitive::Callback(_) => {
                    // `PaintCallback` hands a raw GPU render pass to the application.
                    // There is no CPU equivalent, and silently dropping it is the same
                    // thing `egui_glow` does when its callback feature is off.
                }
                Primitive::Clear(rect) => {
                    // Transparent black on an ARGB target, black on XRGB.
                    let rect = clip_rect.intersect(*rect);
                    let clip = clip_rect_to_pixels(rect, pixels_per_point, bounds);
                    if !clip.is_empty() {
                        target.fill_rect(clip, 0);
                    }
                }
            }
        }
    }

    fn paint_primitives_in_rects(
        &mut self,
        target: &mut Target<'_>,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        dirty_rects: &[PixelRect],
    ) {
        let target_bounds = target.bounds();
        if target_bounds.is_empty() || dirty_rects.is_empty() {
            return;
        }
        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let prim_clip = clip_rect_to_pixels(*clip_rect, pixels_per_point, target_bounds);
            if prim_clip.is_empty() {
                continue;
            }
            match primitive {
                Primitive::Mesh(mesh) => {
                    if mesh.indices.is_empty() {
                        continue;
                    }
                    // Hoist `all_white_uv` once per primitive across all dirty rects.
                    let all_white_uv = mesh.vertices.iter().all(|v| v.uv == epaint::WHITE_UV);
                    for &dr in dirty_rects {
                        let clip = prim_clip.intersect(dr);
                        if !clip.is_empty() {
                            self.paint_mesh_with_hint(
                                target,
                                clip,
                                pixels_per_point,
                                mesh,
                                all_white_uv,
                            );
                        }
                    }
                }
                Primitive::Callback(_) => {}
                Primitive::Clear(rect) => {
                    let rect = clip_rect.intersect(*rect);
                    let clear_clip = clip_rect_to_pixels(rect, pixels_per_point, target_bounds);
                    if !clear_clip.is_empty() {
                        for &dr in dirty_rects {
                            let clip = clear_clip.intersect(dr);
                            if !clip.is_empty() {
                                target.fill_rect(clip, 0);
                            }
                        }
                    }
                }
            }
        }
    }

    fn take_tessellator(&mut self, ctx: &ShapeContext) -> (TessKey, Tessellator) {
        let key = TessKey::from_ctx(ctx);
        if let Some((cached_key, tess)) = self.scratch.cached_tess.take()
            && cached_key == key
        {
            return (cached_key, tess);
        }
        (key, Self::tessellator(ctx))
    }

    fn paint_flat_shapes_in_rects(
        &mut self,
        target: &mut Target<'_>,
        ctx: &ShapeContext,
        flat_shapes: &[ClippedShape],
        shape_bounds: Option<&[PixelRect]>,
        dirty_rects: &[PixelRect],
    ) {
        let (tess_key, mut tess) = self.take_tessellator(ctx);

        if self.text_mode == TextMode::Tessellate {
            let primitives = tess.tessellate_shapes(flat_shapes.to_vec());
            self.paint_primitives_in_rects(target, ctx.pixels_per_point, &primitives, dirty_rects);
            self.scratch.cached_tess = Some((tess_key, tess));
            return;
        }

        let bounds = target.bounds();
        let mut batch = core::mem::take(&mut self.scratch.batch);
        batch.clear();
        let mut primitives = core::mem::take(&mut self.scratch.primitives);
        primitives.clear();

        let flush_batch = |painter: &mut Self,
                           target: &mut Target<'_>,
                           tess: &mut Tessellator,
                           batch: &mut Vec<ClippedShape>,
                           primitives: &mut Vec<ClippedPrimitive>| {
            if batch.is_empty() {
                return;
            }
            for shape in batch.drain(..) {
                tess.tessellate_clipped_shape(shape, primitives);
            }
            painter.paint_primitives_in_rects(
                target,
                ctx.pixels_per_point,
                primitives,
                dirty_rects,
            );
            primitives.clear();
        };

        for (idx, clipped) in flat_shapes.iter().enumerate() {
            if let Some(sb) = shape_bounds
                && !dirty_rects
                    .iter()
                    .any(|dr| !sb[idx].intersect(*dr).is_empty())
            {
                continue;
            }

            // The fast paths below assume that a shape is drawn where it says it is. A shape
            // that is moved or scaled after tessellation goes through the tessellator, which
            // applies the transform.
            let in_place = clipped.transform_after_tessellation == TSTransform::IDENTITY;

            // Only unrotated text can be blitted; a rotated `TextShape` is not an
            // axis-aligned quad, so it goes through the tessellator like any other
            // geometry and comes out grayscale.
            let is_blittable_text =
                in_place && matches!(&clipped.shape, Shape::Text(t) if t.angle == 0.0);

            // A plain pixel-aligned rect is a span fill, not geometry.
            let fast_rect = match &clipped.shape {
                Shape::Rect(r) if in_place => {
                    span::fast_rect(r, ctx.pixels_per_point, &ctx.options)
                }
                _ => None,
            };

            // An axis-aligned, integer-pixel-wide line segment (e.g. 1px table dividers).
            let fast_line = match &clipped.shape {
                Shape::LineSegment { points, stroke } if in_place => {
                    span::fast_line(*points, *stroke, ctx.pixels_per_point, &ctx.options)
                }
                _ => None,
            };

            // An axis-aligned non-font-atlas textured rect (e.g. process/UI icons).
            let fast_textured = match &clipped.shape {
                Shape::Rect(r) if in_place && fast_rect.is_none() => {
                    span::fast_textured_rect(r, ctx.pixels_per_point, &ctx.options)
                }
                _ => None,
            };

            // A large rounded and/or stroked rect split into fast interior fills + small
            // tessellated corner/border clips.
            let fast_split = match &clipped.shape {
                Shape::Rect(r) if in_place && fast_rect.is_none() && fast_textured.is_none() => {
                    span::fast_rect_interior_split(r, ctx.pixels_per_point, &ctx.options)
                }
                _ => None,
            };

            if !is_blittable_text
                && fast_rect.is_none()
                && fast_line.is_none()
                && fast_textured.is_none()
                && fast_split.is_none()
            {
                batch.push(clipped.clone());
                continue;
            }

            flush_batch(self, target, &mut tess, &mut batch, &mut primitives);

            let clip = clip_rect_to_pixels(clipped.clip_rect, ctx.pixels_per_point, bounds);
            if clip.is_empty() {
                continue;
            }

            if let Some(rect) = fast_rect {
                let Shape::Rect(r) = &clipped.shape else {
                    unreachable!("fast_rect only matches Shape::Rect")
                };
                for &dr in dirty_rects {
                    let scissored = clip.intersect(dr);
                    if !scissored.is_empty() {
                        span::fill(target, scissored, rect, r.fill);
                    }
                }
                continue;
            }

            if let Some(rect) = fast_line {
                let Shape::LineSegment { stroke, .. } = &clipped.shape else {
                    unreachable!("fast_line only matches Shape::LineSegment")
                };
                for &dr in dirty_rects {
                    let scissored = clip.intersect(dr);
                    if !scissored.is_empty() {
                        span::fill(target, scissored, rect, stroke.color);
                    }
                }
                continue;
            }

            if let Some(info) = fast_textured {
                if let Some(tex) = self.textures.get(info.texture_id) {
                    for &dr in dirty_rects {
                        let scissored = clip.intersect(dr);
                        if !scissored.is_empty() {
                            span::blit_textured_rect(target, scissored, info, tex);
                        }
                    }
                } else {
                    self.missing_texture_draws += 1;
                }
                continue;
            }

            if let Some(split) = fast_split {
                for &fill_rect in &split.fill_rects[..split.fill_count] {
                    for &dr in dirty_rects {
                        let scissored = clip.intersect(dr);
                        if !scissored.is_empty() {
                            span::fill(target, scissored, fill_rect, split.fill);
                        }
                    }
                }
                // Only tessellate the shape if at least one corner/border region overlaps
                // the active dirty rects.
                let mut border_regions = [PixelRect::NOTHING; 4];
                let mut border_any = false;
                for (i, &bclip) in split.border_clips[..split.border_count].iter().enumerate() {
                    let b = bclip.intersect(clip);
                    border_regions[i] = b;
                    if !b.is_empty() && dirty_rects.iter().any(|dr| !b.intersect(*dr).is_empty()) {
                        border_any = true;
                    }
                }
                if border_any {
                    tess.tessellate_clipped_shape(clipped.clone(), &mut primitives);
                    for &b in &border_regions[..split.border_count] {
                        if b.is_empty() {
                            continue;
                        }
                        for &dr in dirty_rects {
                            let scissored = b.intersect(dr);
                            if !scissored.is_empty() {
                                self.paint_primitives_in_rects(
                                    target,
                                    ctx.pixels_per_point,
                                    &primitives,
                                    &[scissored],
                                );
                            }
                        }
                    }
                    primitives.clear();
                }
                continue;
            }

            let Shape::Text(text) = &clipped.shape else {
                unreachable!("checked above")
            };
            for &dr in dirty_rects {
                let scissored = clip.intersect(dr);
                if !scissored.is_empty() {
                    self.paint_text(target, scissored, clipped.clip_rect, ctx, text, &mut tess);
                }
            }
        }

        flush_batch(self, target, &mut tess, &mut batch, &mut primitives);
        self.scratch.batch = batch;
        self.scratch.primitives = primitives;
        self.scratch.cached_tess = Some((tess_key, tess));
    }

    /// A tessellator configured for this frame.
    ///
    /// Built once and reused across every batch flush. Constructing one per flush cloned
    /// the prepared-disc list each time, and a frame can flush hundreds of times -- once
    /// per run of shapes interrupted by text or by a fast-path rect.
    fn tessellator(ctx: &ShapeContext) -> Tessellator {
        Tessellator::new(
            ctx.pixels_per_point,
            ctx.options,
            ctx.font_tex_size,
            ctx.prepared_discs.clone(),
        )
    }

    /// Draw one [`TextShape`], blitting its glyphs and rasterizing everything else in the
    /// row mesh (selection backgrounds, strike-through) in the original order.
    ///
    /// The transforms mirror `Tessellator::tessellate_text` line for line: the galley
    /// position rounding, the per-row cull, and the three colour rules. Any divergence
    /// would put text a pixel away from where the GPU puts it.
    fn paint_text(
        &mut self,
        target: &mut Target<'_>,
        clip: PixelRect,
        clip_points: emath::Rect,
        ctx: &ShapeContext,
        text: &TextShape,
        tess: &mut Tessellator,
    ) {
        let galley: &Galley = &text.galley;
        if galley.is_empty() || text.opacity_factor <= 0.0 || clip.is_empty() {
            return;
        }

        let ppp = ctx.pixels_per_point;
        let galley_pos = if ctx.options.round_text_to_pixels {
            Pos2::new(
                math::round_exact(text.pos.x * ppp) / ppp,
                math::round_exact(text.pos.y * ppp) / ppp,
            )
        } else {
            text.pos
        };

        if ctx.options.coarse_tessellation_culling {
            let galley_rect = galley.rect.translate(galley_pos.to_vec2());
            if !clip_points.intersects(galley_rect) {
                return;
            }
        }

        let Some(atlas) = self.textures.get(TextureId::Managed(0)) else {
            self.missing_texture_draws += 1;
            return;
        };

        // Hoist `to_srgba_unmultiplied()` + `TextCurves::for_color_index()` across
        // contiguous runs of identically coloured glyphs within this `TextShape`.
        let mut cached_color: Option<(Color32, usize, [u8; 3])> = None;
        let uv_scale = emath::vec2(
            1.0 / ctx.font_tex_size[0] as f32,
            1.0 / ctx.font_tex_size[1] as f32,
        );

        for row in &galley.rows {
            if row.visuals.mesh.is_empty() {
                continue;
            }
            let final_row_pos = galley_pos + row.pos.to_vec2();
            let row_rect = row.visuals.mesh_bounds.translate(final_row_pos.to_vec2());
            if ctx.options.coarse_tessellation_culling && !clip_points.intersects(row_rect) {
                // Culling per row matters: one `Shape::Text` can span hundreds of lines.
                continue;
            }

            let mesh = &row.visuals.mesh;
            let glyphs = &row.visuals.glyph_vertex_range;
            let resolve_glyph_color = |raw: Color32| -> Color32 {
                let mut color = if let Some(override_color) = text.override_text_color {
                    override_color
                } else if raw == Color32::PLACEHOLDER {
                    text.fallback_color
                } else {
                    raw
                };
                if text.opacity_factor < 1.0 {
                    color = color.gamma_multiply(text.opacity_factor);
                }
                color
            };
            let resolve = |i: usize, normalize_uv: bool| -> ScreenVertex {
                let v = mesh.vertices[i];
                let mut color = v.color;
                if let Some(override_color) = text.override_text_color {
                    // Only the glyphs, not backgrounds or strike-through.
                    if glyphs.contains(&i) {
                        color = override_color;
                    }
                } else if color == Color32::PLACEHOLDER {
                    color = text.fallback_color;
                }
                if text.opacity_factor < 1.0 {
                    color = color.gamma_multiply(text.opacity_factor);
                }
                let pos = final_row_pos + v.pos.to_vec2();
                let (u, vv) = if normalize_uv {
                    (v.uv.x * uv_scale.x, v.uv.y * uv_scale.y)
                } else {
                    (v.uv.x, v.uv.y)
                };
                ScreenVertex {
                    x: pos.x * ppp,
                    y: pos.y * ppp,
                    u,
                    v: vv,
                    color,
                }
            };

            // Walk indices in emission order so backgrounds stay under the glyphs and
            // strike-through stays over them. Standard 4-vertex glyph quads emitted by
            // `Mesh::add_rect_with_uv` (`[b, b+1, b+2, b+2, b+1, b+3]`) consume both
            // triangles in one step and reuse the hoisted color curve lookup.
            let indices = &mesh.indices;
            let verts = &mesh.vertices;
            let mut cursor = 0usize;
            let mut last_quad_base: Option<usize> = None;

            while cursor + 3 <= indices.len() {
                if cursor + 6 <= indices.len() {
                    let b = indices[cursor] as usize;
                    if glyphs.contains(&b)
                        && (b - glyphs.start).is_multiple_of(4)
                        && b + 3 < verts.len()
                    {
                        let b32 = b as u32;
                        let is_standard_quad = (indices[cursor + 1] == b32 + 1
                            && indices[cursor + 2] == b32 + 2
                            && indices[cursor + 3] == b32 + 2
                            && indices[cursor + 4] == b32 + 1
                            && indices[cursor + 5] == b32 + 3)
                            || (indices[cursor + 1] == b32 + 1
                                && indices[cursor + 2] == b32 + 2
                                && indices[cursor + 3] == b32
                                && indices[cursor + 4] == b32 + 2
                                && indices[cursor + 5] == b32 + 3);
                        if is_standard_quad {
                            let v0 = verts[b];
                            let v1 = verts[b + 1];
                            let v2 = verts[b + 2];
                            let v3 = verts[b + 3];
                            if v0.color == v1.color && v0.color == v2.color && v0.color == v3.color
                            {
                                let color = resolve_glyph_color(v0.color);
                                if color.a() == 0 {
                                    cursor += 6;
                                    continue;
                                }
                                let (curve_idx, srgb) = match cached_color {
                                    Some((c, idx, srgb)) if c == color => (idx, srgb),
                                    _ => {
                                        let [sr, sg, sb, _] = color.to_srgba_unmultiplied();
                                        let srgb = [sr, sg, sb];
                                        let idx = self.curves.for_color_index(srgb);
                                        cached_color = Some((color, idx, srgb));
                                        (idx, srgb)
                                    }
                                };
                                let quad = [
                                    ScreenVertex {
                                        x: (final_row_pos.x + v0.pos.x) * ppp,
                                        y: (final_row_pos.y + v0.pos.y) * ppp,
                                        u: v0.uv.x,
                                        v: v0.uv.y,
                                        color,
                                    },
                                    ScreenVertex {
                                        x: (final_row_pos.x + v1.pos.x) * ppp,
                                        y: (final_row_pos.y + v1.pos.y) * ppp,
                                        u: v1.uv.x,
                                        v: v1.uv.y,
                                        color,
                                    },
                                    ScreenVertex {
                                        x: (final_row_pos.x + v2.pos.x) * ppp,
                                        y: (final_row_pos.y + v2.pos.y) * ppp,
                                        u: v2.uv.x,
                                        v: v2.uv.y,
                                        color,
                                    },
                                    ScreenVertex {
                                        x: (final_row_pos.x + v3.pos.x) * ppp,
                                        y: (final_row_pos.y + v3.pos.y) * ppp,
                                        u: v3.uv.x,
                                        v: v3.uv.y,
                                        color,
                                    },
                                ];
                                if text::blit_quad_prepared(
                                    target,
                                    clip,
                                    &quad,
                                    atlas,
                                    self.subpixel,
                                    self.curves.get(curve_idx),
                                    srgb,
                                ) {
                                    cursor += 6;
                                    continue;
                                }
                            }
                        }
                    }
                }

                let idx = [
                    indices[cursor] as usize,
                    indices[cursor + 1] as usize,
                    indices[cursor + 2] as usize,
                ];
                cursor += 3;
                if idx.iter().any(|i| *i >= verts.len()) {
                    continue;
                }

                if idx.iter().all(|i| glyphs.contains(i)) {
                    let lowest = idx.iter().copied().min().unwrap_or(glyphs.start);
                    let base = glyphs.start + ((lowest - glyphs.start) / 4) * 4;
                    if last_quad_base == Some(base) {
                        continue; // the second triangle of a quad already blitted
                    }
                    if base + 3 < verts.len() {
                        let quad = [
                            resolve(base, false),
                            resolve(base + 1, false),
                            resolve(base + 2, false),
                            resolve(base + 3, false),
                        ];
                        // Fallback blitting mutates `self.curves` and can evict the slot
                        // stored in `cached_color`.
                        cached_color = None;
                        if text::blit_quad(target, clip, &quad, atlas, self.subpixel, self.curves) {
                            last_quad_base = Some(base);
                            continue;
                        }
                    }
                }

                let vertices = [
                    resolve(idx[0], true),
                    resolve(idx[1], true),
                    resolve(idx[2], true),
                ];
                cached_color = None;
                raster::triangle_text(target, clip, vertices, atlas, self.curves);
            }
        }

        // The underline is a separate stroke, drawn after the rows like the tessellator
        // does. Routed through the batch path so its geometry is epaint's, not ours.
        if text.underline != epaint::Stroke::NONE {
            let mut shapes = Vec::new();
            for row in &galley.rows {
                if row.visuals.mesh.is_empty() {
                    continue;
                }
                let final_row_pos = galley_pos + row.pos.to_vec2();
                let row_rect = row.visuals.mesh_bounds.translate(final_row_pos.to_vec2());
                shapes.push(ClippedShape::new(
                    clip_points,
                    Shape::line_segment(
                        [row_rect.left_bottom(), row_rect.right_bottom()],
                        text.underline,
                    ),
                ));
            }
            let primitives = tess.tessellate_shapes(shapes);
            self.paint_with_scissor(target, ppp, &primitives, clip);
        }
    }

    fn paint_mesh(
        &mut self,
        target: &mut Target<'_>,
        clip: PixelRect,
        pixels_per_point: f32,
        mesh: &Mesh,
    ) {
        if mesh.indices.is_empty() {
            return;
        }
        let all_white_uv = mesh.vertices.iter().all(|v| v.uv == epaint::WHITE_UV);
        self.paint_mesh_with_hint(target, clip, pixels_per_point, mesh, all_white_uv);
    }

    fn paint_mesh_with_hint(
        &mut self,
        target: &mut Target<'_>,
        clip: PixelRect,
        pixels_per_point: f32,
        mesh: &Mesh,
        all_white_uv: bool,
    ) {
        let Some(texture) = self.textures.get(mesh.texture_id) else {
            self.missing_texture_draws += 1;
            return;
        };

        let sampler = if all_white_uv { None } else { Some(texture) };

        for tri in mesh.indices.as_chunks::<3>().0 {
            let (Some(&a), Some(&b), Some(&c)) = (tri.first(), tri.get(1), tri.get(2)) else {
                continue;
            };
            let (Some(va), Some(vb), Some(vc)) = (
                mesh.vertices.get(a as usize),
                mesh.vertices.get(b as usize),
                mesh.vertices.get(c as usize),
            ) else {
                // Out-of-range index. epaint never emits these, but a malformed
                // user-built `Mesh` would otherwise panic deep in the rasterizer.
                continue;
            };
            let to_screen = |v: &epaint::Vertex| ScreenVertex {
                x: v.pos.x * pixels_per_point,
                y: v.pos.y * pixels_per_point,
                u: v.uv.x,
                v: v.uv.y,
                color: v.color,
            };
            let vertices = [to_screen(va), to_screen(vb), to_screen(vc)];
            // The same test per triangle: one textured vertex anywhere in a batch (a
            // small circle drawn from the atlas's prepared discs, an image) used to send
            // every flat fill and feathered edge merged into that mesh through a bilinear
            // fetch of the white texel -- four texel reads and four roundings per pixel to
            // multiply by one.
            let white = all_white_uv
                || (va.uv == epaint::WHITE_UV
                    && vb.uv == epaint::WHITE_UV
                    && vc.uv == epaint::WHITE_UV);
            let sampler = if white { None } else { sampler };
            let font_atlas = mesh.texture_id == epaint::TextureId::default();
            match sampler {
                Some(atlas) if font_atlas => {
                    raster::triangle_text(target, clip, vertices, atlas, self.curves);
                }
                _ => raster::triangle(target, clip, vertices, sampler),
            }
        }
    }
}

/// Shrink `dr` by any leading opaque `fast_rect`s that overwrite its strips before any
/// other shape touches them, returning the sub-rectangle that still needs `clear_bgrx`.
fn uncovered_clear_rect(
    dr: PixelRect,
    flat_shapes: &[ClippedShape],
    shape_bounds: &[PixelRect],
    ctx: &ShapeContext,
) -> PixelRect {
    let mut rem = dr;
    for (clipped, &sb) in flat_shapes.iter().zip(shape_bounds) {
        if sb.intersect(rem).is_empty() {
            continue;
        }
        if clipped.transform_after_tessellation == TSTransform::IDENTITY
            && let Shape::Rect(r) = &clipped.shape
            && r.fill.a() == 255
            && span::fast_rect(r, ctx.pixels_per_point, &ctx.options).is_some()
        {
            // For an in-place `fast_rect`, `damage::shape_pixel_bounds` computed `sb` as
            // `fast.intersect(clip)`, so `sb` is the exact pixel rect written opaquely.
            let cov = sb;
            if cov.min_x <= rem.min_x && cov.max_x >= rem.max_x {
                if cov.min_y <= rem.min_y && cov.max_y >= rem.max_y {
                    return PixelRect::NOTHING;
                } else if cov.min_y <= rem.min_y {
                    rem.min_y = cov.max_y;
                } else if cov.max_y >= rem.max_y {
                    rem.max_y = cov.min_y;
                } else {
                    break;
                }
            } else if cov.min_y <= rem.min_y && cov.max_y >= rem.max_y {
                if cov.min_x <= rem.min_x {
                    rem.min_x = cov.max_x;
                } else if cov.max_x >= rem.max_x {
                    rem.max_x = cov.min_x;
                } else {
                    break;
                }
            } else {
                break;
            }
            if rem.is_empty() {
                return PixelRect::NOTHING;
            }
        } else {
            break;
        }
    }
    rem
}

fn flatten_clipped_shapes(shapes: Vec<ClippedShape>, out: &mut Vec<ClippedShape>) {
    out.reserve(shapes.len());
    for clipped in shapes {
        flatten_clipped_shape(clipped, out);
    }
}

fn flatten_clipped_shape(clipped: ClippedShape, out: &mut Vec<ClippedShape>) {
    match clipped.shape {
        Shape::Noop => {}
        Shape::Vec(children) => {
            let clip_rect = clipped.clip_rect;
            let transform_after_tessellation = clipped.transform_after_tessellation;
            for shape in children {
                flatten_clipped_shape(
                    ClippedShape {
                        clip_rect,
                        shape,
                        transform_after_tessellation,
                    },
                    out,
                );
            }
        }
        _ => out.push(clipped),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emath::{Rect, pos2};
    use epaint::{ColorImage, Vertex, textures::TextureOptions};

    fn white_atlas() -> (TextureId, ImageDelta) {
        // A 1x1 opaque white texture standing in for the font atlas, so `WHITE_UV`
        // (which is (0,0)) resolves to white.
        (
            TextureId::Managed(0),
            ImageDelta::full(
                ColorImage::new([1, 1], vec![Color32::WHITE]),
                TextureOptions::NEAREST,
            ),
        )
    }

    fn quad(rect: Rect, color: Color32) -> Mesh {
        let mut mesh = Mesh::default();
        for pos in [
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ] {
            mesh.vertices.push(Vertex {
                pos,
                uv: epaint::WHITE_UV,
                color,
            });
        }
        mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        mesh
    }

    fn paint_one(mesh: Mesh, ppp: f32, w: u32, h: u32) -> Vec<u32> {
        let mut painter = Painter::new();
        let (id, delta) = white_atlas();
        painter.set_texture(id, &delta);
        let mut buf = vec![0u32; (w * h) as usize];
        let mut target = Target::new(&mut buf, w, h).unwrap();
        painter.paint(
            &mut target,
            ppp,
            &[ClippedPrimitive {
                clip_rect: Rect::from_min_max(pos2(0.0, 0.0), pos2(w as f32, h as f32)),
                primitive: Primitive::Mesh(mesh),
            }],
        );
        assert_eq!(painter.missing_texture_draws(), 0);
        buf
    }

    #[test]
    fn an_opaque_quad_lands_on_exact_pixel_bounds() {
        let w = 16;
        let h = 16;
        let buf = paint_one(
            quad(
                Rect::from_min_max(pos2(4.0, 4.0), pos2(12.0, 12.0)),
                Color32::WHITE,
            ),
            1.0,
            w,
            h,
        );
        let at = |x: u32, y: u32| buf[(y * w + x) as usize];
        assert_eq!(at(4, 4), pack_rgb(255, 255, 255), "first covered pixel");
        assert_eq!(at(11, 11), pack_rgb(255, 255, 255), "last covered pixel");
        assert_eq!(at(3, 4), 0, "just outside on the left");
        assert_eq!(at(12, 11), 0, "max is exclusive");
    }

    /// Vertex positions are in points; `pixels_per_point` scales them. A quad of 4..12
    /// points at ppp 2 must cover 8..24 physical pixels.
    #[test]
    fn pixels_per_point_scales_geometry_like_the_gpu_viewport() {
        let w = 32;
        let h = 32;
        let buf = paint_one(
            quad(
                Rect::from_min_max(pos2(4.0, 4.0), pos2(12.0, 12.0)),
                Color32::WHITE,
            ),
            2.0,
            w,
            h,
        );
        let at = |x: u32, y: u32| buf[(y * w + x) as usize];
        assert_eq!(at(8, 8), pack_rgb(255, 255, 255));
        assert_eq!(at(23, 23), pack_rgb(255, 255, 255));
        assert_eq!(at(7, 8), 0);
        assert_eq!(at(24, 23), 0);
    }

    /// A mesh whose indices point past the end of its vertex list must be skipped, not
    /// panic. epaint never emits this, but application code can build a `Mesh` by hand.
    #[test]
    fn out_of_range_indices_are_skipped() {
        let mut mesh = quad(
            Rect::from_min_max(pos2(2.0, 2.0), pos2(6.0, 6.0)),
            Color32::WHITE,
        );
        mesh.indices.extend_from_slice(&[0, 1, 99]);
        let buf = paint_one(mesh, 1.0, 8, 8);
        assert!(
            buf.iter().any(|&p| p != 0),
            "the valid triangles still drew"
        );
    }

    #[test]
    fn a_mesh_naming_an_unknown_texture_is_counted_not_drawn() {
        let mut painter = Painter::new();
        let mut mesh = quad(
            Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0)),
            Color32::WHITE,
        );
        mesh.texture_id = TextureId::Managed(7);
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        painter.paint(
            &mut target,
            1.0,
            &[ClippedPrimitive {
                clip_rect: Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0)),
                primitive: Primitive::Mesh(mesh),
            }],
        );
        assert_eq!(painter.missing_texture_draws(), 1);
        assert!(buf.iter().all(|&p| p == 0));
    }

    #[test]
    fn clear_fills_the_whole_target() {
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        Painter::clear(&mut target, Color32::from_rgb(0x19, 0x19, 0x19));
        assert!(buf.iter().all(|&p| p == pack_rgb(0x19, 0x19, 0x19)));
    }

    /// Translucent paint over a known background must follow `src + dst*(1-a)` in gamma
    /// space -- the same arithmetic the GPU's blend unit performs.
    #[test]
    fn translucent_paint_blends_in_gamma_space() {
        let mut painter = Painter::new();
        let (id, delta) = white_atlas();
        painter.set_texture(id, &delta);
        let mut buf = vec![0u32; 64];
        let mut target = Target::new(&mut buf, 8, 8).unwrap();
        Painter::clear(&mut target, Color32::from_rgb(100, 100, 100));
        // Premultiplied 50% white.
        let c = Color32::from_rgba_premultiplied(128, 128, 128, 128);
        painter.paint(
            &mut target,
            1.0,
            &[ClippedPrimitive {
                clip_rect: Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0)),
                primitive: Primitive::Mesh(quad(
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0)),
                    c,
                )),
            }],
        );
        // 128 + 100 * (1 - 128/255) = 128 + 100*0.498 = 177.8 -> 178
        let expected: f32 = 128.0 + 100.0 * (1.0 - 128.0 / 255.0);
        let got = (buf[0] >> 16) & 0xff;
        assert_eq!(got, expected.round() as u32);
    }
}
