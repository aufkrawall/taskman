#![expect(clippy::mem_forget)]

use alloc::sync::Arc;

use ahash::HashMap;
use ecolor::Color32;
use emath::{GuiRounding as _, OrderedFloat, vec2};
use self_cell::self_cell;
use skrifa::{GlyphId, MetadataProvider as _};
use vello_cpu::{color, kurbo};

use crate::{
    ColorImage, FontColorTransferFunction, TextOptions,
    text::{
        FontTweak, GlyphBitmap, VariationCoords,
        font_data::Blob,
        glyph_atlas::SubpixelBin,
        styled_metrics::{LocationHash, StyledMetrics},
        unicode::invisible_char,
    },
};

/// A glyph id and its advance, as resolved from a `char` in one [`FontFace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlyphInfo {
    /// Doesn't need to be unique.
    ///
    /// Is `None` for a special "invisible" glyph.
    pub(crate) id: Option<GlyphId>,

    /// In [`skrifa`]s "unscaled" coordinate system.
    pub advance_width_unscaled: OrderedFloat<f32>,
}

impl GlyphInfo {
    /// A valid, but invisible, glyph of zero-width.
    pub const INVISIBLE: Self = Self {
        id: None,
        advance_width_unscaled: OrderedFloat(0.0),
    };
}

/// Result of resolving a `char` to a [`GlyphId`] within a single [`FontFace`].
///
/// Location-independent: only depends on the font's charmap and `FontTweak`,
/// not on variable-font variation coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum GlyphIdResolution {
    /// A real, visible glyph.
    Glyph(GlyphId),

    /// A valid char, but rendered as zero-width (control chars, joiners, …).
    Invisible,
}

// ----------------------------------------------------------------------------

/// The parsed `skrifa` views into a font file, borrowing from the file's [`Blob`].
struct DependentFontData<'a> {
    skrifa: skrifa::FontRef<'a>,

    /// Index of this face in the font file (a font collection, e.g. `.ttc`, holds several).
    #[cfg(feature = "color_fonts")]
    index: u32,

    /// Does the font have a `COLR`, `sbix`, `CBDT`, or `EBDT` table?
    #[cfg(feature = "color_fonts")]
    has_color_glyphs: bool,

    charmap: skrifa::charmap::Charmap<'a>,
    outline_glyphs: skrifa::outline::OutlineGlyphCollection<'a>,
    metrics: skrifa::metrics::Metrics,

    /// `None` if hinting is off, or if the font cannot be hinted.
    hinting: Option<Hinting>,
}

/// The hinter of a font, together with the engine it was built with.
struct Hinting {
    instance: skrifa::outline::HintingInstance,

    /// Reused each time we reconfigure `instance`. See [`hinting_engine`].
    engine: skrifa::outline::Engine,
}

self_cell! {
    /// A font file together with the parsed [`DependentFontData`] that borrows from it.
    struct FontCell {
        owner: Blob,

        #[covariant]
        dependent: DependentFontData,
    }
}

std::thread_local! {
    /// CLEARCPU (#25): per-thread reusable buffers for glyph outline rasterization, shared
    /// across all font faces while keeping [`FontFace`] `Send + Sync`.
    static RASTER_SCRATCH: core::cell::RefCell<RasterScratch> =
        core::cell::RefCell::new(RasterScratch::default());
}

/// CLEARCPU (#25): reusable buffers for outline flattening and `vello_cpu` rasterization,
/// avoiding a fresh `RenderContext`, `Pixmap`, `Resources`, `BezPath`, and LCD filter
/// staging buffer on every glyph.
struct RasterScratch {
    path: kurbo::BezPath,
    flat_path: kurbo::BezPath,
    ctx: Option<vello_cpu::RenderContext>,
    dest: vello_cpu::Pixmap,
    resources: vello_cpu::Resources,
    filtered_row: Vec<[u8; 3]>,
}

impl Default for RasterScratch {
    fn default() -> Self {
        Self {
            path: kurbo::BezPath::new(),
            flat_path: kurbo::BezPath::new(),
            ctx: None,
            dest: vello_cpu::Pixmap::new(1, 1),
            resources: vello_cpu::Resources::new(),
            filtered_row: Vec::new(),
        }
    }
}

impl RasterScratch {
    /// Drop retained render buffers after an unusually large glyph so one giant heading or
    /// emoji does not pin tens of megabytes in thread-local storage for the process lifetime.
    const MAX_RETAINED_PIXELS: usize = 256 * 256;

    fn render_context(&mut self, width: u16, height: u16) -> &mut vello_cpu::RenderContext {
        match &mut self.ctx {
            Some(ctx) => {
                ctx.reset_and_resize(width, height);
                ctx
            }
            slot @ None => slot.insert(vello_cpu::RenderContext::new_with(
                width,
                height,
                render_settings(),
            )),
        }
    }

    fn shrink_if_oversized(&mut self, width: u16, height: u16) {
        if usize::from(width) * usize::from(height) > Self::MAX_RETAINED_PIXELS {
            self.ctx = None;
            self.dest = vello_cpu::Pixmap::new(1, 1);
            self.filtered_row.clear();
            self.filtered_row.shrink_to_fit();
        }
    }
}

impl FontCell {
    fn px_scale_factor(&self, scale: f32) -> f32 {
        let units_per_em = self.borrow_dependent().metrics.units_per_em as f32;
        scale / units_per_em
    }

    /// Render a glyph to a bitmap: a color glyph if the font has one, else the outline as coverage.
    ///
    /// Returns `None` if the glyph has neither (e.g. a space).
    fn rasterize_glyph(
        &mut self,
        metrics: &StyledMetrics,
        glyph_id: GlyphId,
        bin: SubpixelBin,
        hinting_target: skrifa::outline::Target,
        options: &TextOptions,
        scratch: &mut RasterScratch,
    ) -> Option<GlyphBitmap> {
        let location: skrifa::instance::LocationRef<'_> = (&metrics.location).into();

        // Color emoji fonts often have empty outlines next to their bitmap or `COLR` glyphs,
        // so try those first:
        core::cfg_select! {
            feature = "color_fonts" => {
                if let Some(bitmap) = self.rasterize_color_glyph(metrics, glyph_id, location, scratch) {
                    return Some(bitmap);
                }
            }
            _ => {}
        }

        scratch.path.truncate(0);
        let mut pen = VelloPen {
            path: &mut scratch.path,
            x_offset: bin.as_float() as f64,
        };

        self.with_dependent_mut(|_, font_data| {
            let outline = font_data.outline_glyphs.get(glyph_id)?;

            if let Some(Hinting { instance, engine }) = &mut font_data.hinting {
                let size = skrifa::instance::Size::new(metrics.scale);
                if instance.size() != size
                    || !same_location(instance.location(), location)
                    || instance.target() != hinting_target
                {
                    let options = skrifa::outline::HintingOptions {
                        engine: engine.clone(),
                        target: hinting_target,
                    };
                    instance
                        .reconfigure(&font_data.outline_glyphs, size, location, options)
                        .ok()?;
                }
                let draw_settings = skrifa::outline::DrawSettings::hinted(instance, false);
                outline.draw(draw_settings, &mut pen).ok()?;
            } else {
                let draw_settings = skrifa::outline::DrawSettings::unhinted(
                    skrifa::instance::Size::new(metrics.scale),
                    location,
                );
                outline.draw(draw_settings, &mut pen).ok()?;
            }

            Some(())
        })?;

        let bounds = scratch.path.control_box().expand();
        let width = bounds.width() as u16;
        let height = bounds.height() as u16;
        if width == 0 || height == 0 {
            return None;
        }

        // CLEARCPU (#2, #25): per-channel coverage, and exact grayscale coverage. The path
        // below is upstream's, reusing `scratch` buffers instead of allocating per glyph.
        if !options.subpixel.is_off() {
            flatten_curves_into(&scratch.path, &mut scratch.flat_path);
            return rasterize_subpixel(bounds, options, scratch);
        }
        let use_flat = options.color_transfer_function == FontColorTransferFunction::AtBlend;
        if use_flat {
            flatten_curves_into(&scratch.path, &mut scratch.flat_path);
        }

        let ctx = scratch.render_context(width, height);
        ctx.set_transform(kurbo::Affine::translate((-bounds.x0, -bounds.y0)));
        ctx.set_paint(color::OpaqueColor::<color::Srgb>::WHITE);
        let fill_path = if use_flat {
            &scratch.flat_path
        } else {
            &scratch.path
        };
        // Split borrows of `scratch` so `ctx`, `dest`, and `resources` stay disjoint.
        let ctx = scratch
            .ctx
            .as_mut()
            .expect("render_context initialized ctx above");
        ctx.fill_path(fill_path);
        scratch.dest.resize(width, height);
        ctx.flush();
        ctx.render(&mut scratch.dest, &mut scratch.resources);

        let pixels = scratch
            .dest
            .data_as_u8_slice()
            .chunks_exact(4)
            .map(|px| Color32::from_rgba_premultiplied(px[0], px[1], px[2], px[3]))
            .collect();
        scratch.shrink_if_oversized(width, height);
        let image = ColorImage::new([width as usize, height as usize], pixels);

        Some(GlyphBitmap {
            image,
            offset_px: vec2(bounds.x0 as f32, bounds.y0 as f32),
            is_color: false,
        })
    }

    /// Does this glyph have a color bitmap (`sbix`, `CBDT`) or a `COLR` paint graph?
    ///
    /// Monochrome/grayscale bitmaps (e.g. `EBDT` strikes in MS Gothic) are not color glyphs:
    /// they must be tinted with the text color, so they go through the outline path.
    #[cfg(feature = "color_fonts")]
    fn has_color_glyph(&self, glyph_id: GlyphId, size: skrifa::instance::Size) -> bool {
        let font_data = self.borrow_dependent();
        font_data.has_color_glyphs
            && (font_data.skrifa.color_glyphs().get(glyph_id).is_some()
                || font_data
                    .skrifa
                    .bitmap_strikes()
                    .glyph_for_size(size, glyph_id)
                    .is_some_and(|glyph| is_color_bitmap(&glyph.data)))
    }

    /// Rasterize a bitmap (`sbix`, `CBDT`) or `COLR` glyph, e.g. a color emoji.
    ///
    /// Returns `None` if the glyph has neither.
    ///
    /// Never sub-pixel positioned: [`crate::text::glyph_atlas::GlyphAtlas::allocate_outline`]
    /// bins color glyphs to whole pixels.
    #[cfg(feature = "color_fonts")]
    fn rasterize_color_glyph(
        &self,
        metrics: &StyledMetrics,
        glyph_id: GlyphId,
        location: skrifa::instance::LocationRef<'_>,
        scratch: &mut RasterScratch,
    ) -> Option<GlyphBitmap> {
        use vello_cpu::peniko;

        let font_data = self.borrow_dependent();
        let font_size_px = metrics.scale;
        let size = skrifa::instance::Size::new(font_size_px);

        if !self.has_color_glyph(glyph_id, size) || font_size_px == 0.0 || !font_size_px.is_finite()
        {
            return None;
        }

        // We don't know the bounds of the glyph up front, so we render it onto a
        // canvas with room for one em on each side of the em box, then crop.
        let canvas_size = (3.0 * font_size_px)
            .ceil()
            .clamp(1.0, crate::text::MAX_GLYPH_SIZE as f32) as u16;
        let origin_x = font_size_px as f64;
        let origin_y = 2.0 * font_size_px as f64;

        let font = peniko::FontData::new(
            peniko::Blob::new(Arc::clone(self.borrow_owner())),
            font_data.index,
        );
        let coords: Vec<i16> = location.coords().iter().map(|c| c.to_bits()).collect();

        // Use a local `Resources` here rather than `scratch.resources`: `glyph_run` lazily
        // allocates a 4096x4096 glyph atlas inside `Resources`, which would otherwise stay
        // pinned in thread-local storage for the lifetime of the thread.
        let mut resources = vello_cpu::Resources::new();
        scratch.render_context(canvas_size, canvas_size);
        let ctx = scratch
            .ctx
            .as_mut()
            .expect("render_context initialized ctx above");
        ctx.set_paint(color::OpaqueColor::<color::Srgb>::WHITE);
        let filled = ctx
            .glyph_run(&mut resources, &font)
            .font_size(font_size_px)
            .hint(false)
            .normalized_coords(&coords)
            .fill_glyphs(core::iter::once(vello_cpu::Glyph {
                id: glyph_id.to_u32(),
                x: origin_x as f32,
                y: origin_y as f32,
            }))
            .is_ok();
        if !filled {
            scratch.shrink_if_oversized(canvas_size, canvas_size);
            return None;
        }
        scratch.dest.resize(canvas_size, canvas_size);
        ctx.flush();
        ctx.render(&mut scratch.dest, &mut resources);

        let canvas_size_usize = canvas_size as usize;
        let pixels = scratch.dest.data_as_u8_slice();
        let alpha_at = |x: usize, y: usize| pixels[4 * (y * canvas_size_usize + x) + 3];

        // Crop to the painted pixels:
        let mut min = [canvas_size_usize, canvas_size_usize];
        let mut max = [0, 0];
        for y in 0..canvas_size_usize {
            for x in 0..canvas_size_usize {
                if alpha_at(x, y) != 0 {
                    min = [min[0].min(x), min[1].min(y)];
                    max = [max[0].max(x + 1), max[1].max(y + 1)];
                }
            }
        }
        if max[0] <= min[0] || max[1] <= min[1] {
            scratch.shrink_if_oversized(canvas_size, canvas_size);
            return None; // Nothing painted
        }
        let width = max[0] - min[0];
        let height = max[1] - min[1];

        let cropped: Vec<Color32> = (min[1]..max[1])
            .flat_map(|y| (min[0]..max[0]).map(move |x| (x, y)))
            .map(|(x, y)| {
                let i = 4 * (y * canvas_size_usize + x);
                // `vello_cpu::Pixmap` holds premultiplied RGBA8:
                Color32::from_rgba_premultiplied(
                    pixels[i],
                    pixels[i + 1],
                    pixels[i + 2],
                    pixels[i + 3],
                )
            })
            .collect();
        scratch.shrink_if_oversized(canvas_size, canvas_size);

        Some(GlyphBitmap {
            image: ColorImage::new([width, height], cropped),
            offset_px: vec2(
                min[0] as f32 - origin_x as f32,
                min[1] as f32 - origin_y as f32,
            ),
            is_color: true,
        })
    }
}

/// CLEARCPU (#2, #25): replace the curves of a glyph outline (in pixels) by short lines,
/// writing into a reused `BezPath`.
///
/// `vello_cpu` does this itself, but its lines may be a quarter of a pixel off the curve. In
/// small text that makes round strokes visibly thinner outside and thicker inside.
fn flatten_curves_into(path: &kurbo::BezPath, flat: &mut kurbo::BezPath) {
    const TOLERANCE_PX: f64 = 0.01;
    flat.truncate(0);
    kurbo::flatten(path, TOLERANCE_PX, |element| flat.push(element));
}

/// CLEARCPU (#2, #25): rasterize one glyph outline with per-channel (LCD) coverage,
/// reading `scratch.flat_path` and reusing `scratch`'s `vello_cpu` and filter buffers.
///
/// The outline is filled at **3x horizontal resolution** so each of a pixel's three
/// sub-pixels gets its own coverage sample, then a short symmetric FIR filter turns
/// those samples into per-pixel RGB coverage.
///
/// Hinting is deliberately *not* re-run at 3x: the caller has already grid-fit the
/// outline against the physical pixel grid, and only the sampling is finer. That is
/// what `FreeType` and `DirectWrite` both do, and doing it the other way would snap stems
/// to sub-pixel boundaries and destroy the vertical alignment hinting exists for.
fn rasterize_subpixel(
    mut bounds: kurbo::Rect,
    options: &TextOptions,
    scratch: &mut RasterScratch,
) -> Option<GlyphBitmap> {
    // The 5-tap filter reaches 2/3 of a pixel past the outermost lit sub-pixel. Expanding
    // by a whole *physical* pixel keeps the glyph offset an integer number of pixels, which
    // is what lets `tessellate_glyphs`' rounding -- and the software renderer's 1:1 blit --
    // stay exact.
    bounds.x0 -= 1.0;
    bounds.x1 += 1.0;
    let width = bounds.width() as usize;
    let height = bounds.height() as usize;
    if crate::text::MAX_GLYPH_SIZE < width || crate::text::MAX_GLYPH_SIZE < height {
        return None; // The atlas would refuse it, and `3 * width` might not fit a `u16`.
    }
    let w3 = 3 * width;

    scratch.render_context(w3 as u16, height as u16);
    let ctx = scratch
        .ctx
        .as_mut()
        .expect("render_context initialized ctx above");
    // `kurbo::Affine` composes right-to-left: translate into the bitmap, then stretch
    // horizontally by three.
    ctx.set_transform(
        kurbo::Affine::scale_non_uniform(3.0, 1.0)
            * kurbo::Affine::translate((-bounds.x0, -bounds.y0)),
    );
    ctx.set_paint(color::OpaqueColor::<color::Srgb>::WHITE);
    ctx.fill_path(&scratch.flat_path);
    scratch.dest.resize(w3 as u16, height as u16);
    ctx.flush();
    ctx.render(&mut scratch.dest, &mut scratch.resources);

    // The glyph is painted white, so the alpha channel is the coverage; filter directly
    // from stride-4 RGBA rows without copying into an intermediate `samples: Vec<u8>`.
    let rgba_bytes = scratch.dest.data_as_u8_slice();
    let row_stride = w3 * 4;
    let mut pixels = Vec::with_capacity(width * height);
    for rgba_row in rgba_bytes.chunks_exact(row_stride) {
        crate::text::subpixel::filter_rgba_alpha_row(
            rgba_row,
            width,
            options.lcd_filter,
            &mut scratch.filtered_row,
        );
        pixels.extend(scratch.filtered_row.iter().map(|rgb| {
            lcd_texel(crate::text::subpixel::apply_cleartype_level(
                *rgb,
                options.cleartype_level,
            ))
        }));
    }
    scratch.shrink_if_oversized(w3 as u16, height as u16);

    Some(GlyphBitmap {
        image: ColorImage::new([width, height], pixels),
        offset_px: vec2(bounds.x0 as f32, bounds.y0 as f32),
        is_color: false,
    })
}

/// Pack one filtered RGB-coverage sample into the atlas tag documented in
/// [`crate::text::SubpixelMode`].
#[inline]
fn lcd_texel(rgb: [u8; 3]) -> Color32 {
    // `(0,0,0,0)` is zero coverage and stays as-is. Any non-zero coverage is tagged by
    // alpha zero; renderers recover mean coverage from RGB rather than alpha. Color glyphs
    // keep a non-zero premultiplied alpha and remain distinguishable.
    Color32::from_rgba_premultiplied(rgb[0], rgb[1], rgb[2], 0)
}

/// CLEARCPU: the hinting target actually used for one glyph.
///
/// Under sub-pixel text, fonts hinted by their own TrueType/CFF instructions get
/// `SmoothMode::Lcd` so `GETINFO` reports LCD `ClearType` instead of grayscale `ClearType`;
/// for those fonts that is the only effect. Fonts without instructions go through the
/// autohinter, where `SmoothMode::Lcd` (like `FreeType`'s `FT_LOAD_TARGET_LCD`) also turns
/// horizontal hinting and stem adjustment OFF. That would silently drop the horizontal
/// grid-fitting a `light: false` profile asks for, so the autohinter keeps the requested
/// mode.
fn lcd_aware_hinting_target(
    requested: skrifa::outline::Target,
    subpixel: bool,
    uses_interpreter: bool,
) -> skrifa::outline::Target {
    let mut target = requested;
    if subpixel
        && uses_interpreter
        && let skrifa::outline::Target::Smooth {
            mode: mode @ skrifa::outline::SmoothMode::Normal,
            ..
        } = &mut target
    {
        *mode = skrifa::outline::SmoothMode::Lcd;
    }
    target
}

impl Hinting {
    /// Returns `None` if hinting is off, or if the font cannot be hinted.
    fn new(
        hinting_enabled: bool,
        outlines: &skrifa::outline::OutlineGlyphCollection<'_>,
    ) -> Option<Self> {
        if !hinting_enabled {
            return None;
        }
        let engine = hinting_engine(outlines);

        // The size is `unscaled()`, so the first glyph we draw always reconfigures
        // this with the real size and target.
        let instance = skrifa::outline::HintingInstance::new(
            outlines,
            skrifa::instance::Size::unscaled(),
            skrifa::instance::LocationRef::default(),
            engine.clone(),
        )
        .ok()?;
        Some(Self { instance, engine })
    }
}

/// Pick the hinting engine for a font, like [`skrifa::outline::Engine::AutoFallback`] does.
///
/// For the auto-hinter, this also computes the font's glyph styles.
/// Without them, skrifa computes them again on every `reconfigure`,
/// and that scans the whole font. We reconfigure every time the text size changes,
/// so a screen that mixes text sizes would pay this over and over.
fn hinting_engine(
    outlines: &skrifa::outline::OutlineGlyphCollection<'_>,
) -> skrifa::outline::Engine {
    if outlines.prefer_interpreter() {
        skrifa::outline::Engine::Interpreter
    } else {
        skrifa::outline::Engine::Auto(Some(skrifa::outline::GlyphStyles::new(outlines)))
    }
}

/// Do `a` and `b` describe the same point in variation space?
///
/// [`skrifa::outline::HintingInstance::location`] returns the default location as no
/// coordinates at all, while `axes().location(..)` gives one zero per axis, so `[]` and `[0, 0]`
/// must compare equal.
fn same_location(
    a: skrifa::instance::LocationRef<'_>,
    b: skrifa::instance::LocationRef<'_>,
) -> bool {
    a.coords() == b.coords() || (a.is_default() && b.is_default())
}

/// Collects a `skrifa` glyph outline into a `kurbo` path, flipping Y to point down.
struct VelloPen<'a> {
    path: &'a mut kurbo::BezPath,
    x_offset: f64,
}

impl skrifa::outline::OutlinePen for VelloPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to((x as f64 + self.x_offset, -y as f64));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to((x as f64 + self.x_offset, -y as f64));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.path.quad_to(
            (cx0 as f64 + self.x_offset, -cy0 as f64),
            (x as f64 + self.x_offset, -y as f64),
        );
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.path.curve_to(
            (cx0 as f64 + self.x_offset, -cy0 as f64),
            (cx1 as f64 + self.x_offset, -cy1 as f64),
            (x as f64 + self.x_offset, -y as f64),
        );
    }

    fn close(&mut self) {
        self.path.close_path();
    }
}

/// A specific font face.
/// The interface uses points as the unit for everything.
pub struct FontFace {
    name: String,
    font: FontCell,
    tweak: FontTweak,
    subpixel_binning: bool,

    /// The font as seen by `harfrust`, which caches its parsed GSUB/GPOS tables.
    shaper_font: harfrust::Font,

    /// Location-independent: `char → GlyphId | Invisible`.
    ///
    /// Only depends on the font's charmap + `FontTweak`. A miss means the char
    /// is not in this face's repertoire and the fallback chain should be tried.
    glyph_id_cache: HashMap<char, GlyphIdResolution>,

    /// Location-dependent: `(char, LocationHash) → unscaled advance width`.
    ///
    /// Variable fonts can vary advance widths per axis (HVAR table), so this
    /// must be re-keyed per resolved [`skrifa::instance::Location`].
    advance_width_cache: HashMap<(char, LocationHash), OrderedFloat<f32>>,
}

impl FontFace {
    pub fn new(
        options: TextOptions,
        name: String,
        font_data: Blob,
        index: u32,
        tweak: FontTweak,
    ) -> Result<Self, Box<dyn core::error::Error>> {
        let shaper_font =
            harfrust::Font::new(harfrust::font::Blob::from(Arc::clone(&font_data)), index)
                .ok_or_else(|| format!("harfrust failed to parse font {name:?}"))?;

        let font = FontCell::try_new(font_data, |font_data| {
            let skrifa_font =
                skrifa::FontRef::from_index(AsRef::<[u8]>::as_ref(font_data.as_ref()), index)?;

            let charmap = skrifa_font.charmap();
            let glyphs = skrifa_font.outline_glyphs();

            // Note: We use default location here during initialization because
            // the actual weight will be applied via the stored location during rendering.
            // The metrics won't be significantly different at this unscaled size.
            // TODO(emilk): heed location for vertical metrics too (HVAR/MVAR).
            let metrics = skrifa_font.metrics(
                skrifa::instance::Size::unscaled(),
                skrifa::instance::LocationRef::default(),
            );

            let hinting_enabled = tweak.hinting.unwrap_or(options.font_hinting);
            let hinting = Hinting::new(hinting_enabled, &glyphs);

            #[cfg(feature = "color_fonts")]
            let has_color_glyphs = {
                use skrifa::raw::TableProvider as _;
                skrifa_font.colr().is_ok()
                    || skrifa_font.sbix().is_ok()
                    || skrifa_font.cbdt().is_ok()
                    || skrifa_font.ebdt().is_ok()
            };

            Ok::<DependentFontData<'_>, Box<dyn core::error::Error>>(DependentFontData {
                skrifa: skrifa_font,
                #[cfg(feature = "color_fonts")]
                index,
                #[cfg(feature = "color_fonts")]
                has_color_glyphs,
                charmap,
                outline_glyphs: glyphs,
                metrics,
                hinting,
            })
        })?;

        let subpixel_binning = tweak.subpixel_binning.unwrap_or(options.subpixel_binning);

        Ok(Self {
            name,
            font,
            tweak,
            subpixel_binning,
            shaper_font,
            glyph_id_cache: Default::default(),
            advance_width_cache: Default::default(),
        })
    }

    /// Apply new [`TextOptions`]: hinting on/off and sub-pixel binning.
    ///
    /// Anything cached about glyph ids and advances stays valid, since neither affects them.
    pub(crate) fn set_options(&mut self, options: TextOptions) {
        let Self {
            font,
            tweak,
            subpixel_binning,
            ..
        } = self;
        *subpixel_binning = tweak.subpixel_binning.unwrap_or(options.subpixel_binning);
        let hinting_enabled = tweak.hinting.unwrap_or(options.font_hinting);
        font.with_dependent_mut(|_, font_data| {
            font_data.hinting = Hinting::new(hinting_enabled, &font_data.outline_glyphs);
        });
    }

    /// Code points that will always be replaced by the `.notdef` glyph ("tofu").
    ///
    /// See also [`invisible_char`].
    fn ignore_character(&self, chr: char) -> bool {
        use crate::text::FontDefinitions;

        if !FontDefinitions::builtin_font_names().contains(&self.name.as_str()) {
            return false;
        }

        matches!(
            chr,
            // Strip out a religious symbol with secondary nefarious interpretation:
            '\u{534d}' | '\u{5350}' |

            // Ignore ubuntu-specific stuff in `Ubuntu-Light.ttf`:
            '\u{E0FF}' | '\u{EFFD}' | '\u{F0FF}' | '\u{F200}'
        )
    }

    /// The name the font was installed under, i.e. its key in `FontDefinitions::font_data`.
    #[inline]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Scale factor from the font's unscaled units to `scale` (points or pixels).
    #[inline]
    pub(crate) fn px_scale_factor(&self, scale: f32) -> f32 {
        self.font.px_scale_factor(scale)
    }

    /// An un-ordered iterator over all supported characters.
    pub fn characters(&self) -> impl Iterator<Item = char> + '_ {
        self.font
            .borrow_dependent()
            .charmap
            .mappings()
            .filter_map(|(chr, _)| char::from_u32(chr).filter(|c| !self.ignore_character(*c)))
    }

    /// Resolve a `char` to a [`GlyphId`] within this face.
    ///
    /// Location-independent. Returns `None` when this face cannot represent
    /// the char (the caller should try the fallback chain).
    ///
    /// `\t` and thin spaces share `' '`s glyph id (they just have a custom advance).
    pub(super) fn glyph_id_resolution(&mut self, c: char) -> Option<GlyphIdResolution> {
        if let Some(resolution) = self.glyph_id_cache.get(&c) {
            return Some(*resolution);
        }

        if self.ignore_character(c) {
            return None; // these will result in the `.notdef` glyph ("tofu") when rendering
        }

        let resolution = if c == '\t' || c == '\u{2009}' || c == '\u{202F}' {
            // `\t` and thin spaces are rendered as a space glyph with a custom advance.
            self.glyph_id_resolution(' ')?
        } else if invisible_char(c) {
            GlyphIdResolution::Invisible
        } else {
            let glyph_id = self
                .font
                .borrow_dependent()
                .charmap
                .map(c)
                .filter(|id| *id != GlyphId::NOTDEF)?;
            GlyphIdResolution::Glyph(glyph_id)
        };

        self.glyph_id_cache.insert(c, resolution);
        Some(resolution)
    }

    /// Unscaled advance width for `c` at the given variation location.
    ///
    /// Location-dependent (variable fonts can vary advances via HVAR).
    /// Cached per `(char, LocationHash)`.
    fn advance_width_unscaled(&mut self, c: char, metrics: &StyledMetrics) -> f32 {
        let cache_key = (c, metrics.location_hash);
        if let Some(advance) = self.advance_width_cache.get(&cache_key) {
            return advance.0;
        }

        let advance = match c {
            '\t' => self.tweak.tab_size * self.advance_width_unscaled(' ', metrics),
            '\u{2009}' | '\u{202F}' => {
                // Thin space (U+2009) and narrow no-break space (U+202F),
                // often used as thousands separator.
                self.tweak.thin_space_width * self.advance_width_unscaled(' ', metrics)
            }
            _ => {
                let Some(GlyphIdResolution::Glyph(glyph_id)) = self.glyph_id_resolution(c) else {
                    return 0.0;
                };
                let font_data = self.font.borrow_dependent();
                let glyph_metrics = font_data
                    .skrifa
                    .glyph_metrics(skrifa::instance::Size::unscaled(), &metrics.location);
                glyph_metrics.advance_width(glyph_id).unwrap_or_default()
            }
        };

        self.advance_width_cache.insert(cache_key, advance.into());
        advance
    }

    /// `\n` will result in `None`.
    ///
    /// Caller must pass [`StyledMetrics`] resolved against *this* face so that
    /// variable-font advance widths are looked up at the correct location.
    pub(super) fn glyph_info(&mut self, c: char, metrics: &StyledMetrics) -> Option<GlyphInfo> {
        let resolution = self.glyph_id_resolution(c)?;
        let glyph_info = match resolution {
            GlyphIdResolution::Invisible => GlyphInfo::INVISIBLE,
            GlyphIdResolution::Glyph(glyph_id) => GlyphInfo {
                id: Some(glyph_id),
                advance_width_unscaled: self.advance_width_unscaled(c, metrics).into(),
            },
        };
        Some(glyph_info)
    }

    /// The `.notdef` glyph ("tofu"), rendered in place of chars that no face has.
    pub(super) fn notdef_glyph_info(&self, metrics: &StyledMetrics) -> GlyphInfo {
        let font_data = self.font.borrow_dependent();
        let glyph_metrics = font_data
            .skrifa
            .glyph_metrics(skrifa::instance::Size::unscaled(), &metrics.location);
        GlyphInfo {
            id: Some(GlyphId::NOTDEF),
            advance_width_unscaled: glyph_metrics
                .advance_width(GlyphId::NOTDEF)
                .unwrap_or_default()
                .into(),
        }
    }

    #[inline(always)]
    pub fn styled_metrics(
        &self,
        pixels_per_point: f32,
        font_size: f32,
        coords: &VariationCoords,
    ) -> StyledMetrics {
        let pt_scale_factor = self.font.px_scale_factor(font_size * self.tweak.scale);
        let font_data = self.font.borrow_dependent();
        let ascent = (font_data.metrics.ascent * pt_scale_factor).round_ui();
        let descent = (font_data.metrics.descent * pt_scale_factor).round_ui();
        let line_gap = (font_data.metrics.leading * pt_scale_factor).round_ui();

        let scale = font_size * self.tweak.scale * pixels_per_point;
        let px_scale_factor = self.font.px_scale_factor(scale);

        let y_offset_in_points = ((font_size * self.tweak.scale * self.tweak.y_offset_factor)
            + self.tweak.y_offset)
            .round_ui();

        let axes = font_data.skrifa.axes();
        // Override the default coordinates with ones specified via FontTweak, then the ones specified directly via the
        // argument (probably from TextFormat).
        let settings = core::iter::chain(self.tweak.coords.as_ref(), coords.as_ref());
        let location = axes.location(settings);
        let location_hash = LocationHash::new(&location);

        StyledMetrics {
            pixels_per_point,
            px_scale_factor,
            scale,
            y_offset_in_points,
            ascent,
            row_height: ascent - descent + line_gap,
            location,
            location_hash,
        }
    }

    pub(crate) fn tweak(&self) -> &FontTweak {
        &self.tweak
    }

    pub(crate) fn shaper_font(&self) -> &harfrust::Font {
        &self.shaper_font
    }

    /// Whether to render this face at up to four sub-pixel offsets.
    #[inline]
    pub(crate) fn subpixel_binning(&self) -> bool {
        self.subpixel_binning
    }

    /// Will this glyph be rendered as a color bitmap or `COLR` glyph, e.g. a color emoji?
    pub(crate) fn is_color_glyph(&self, metrics: &StyledMetrics, glyph_id: GlyphId) -> bool {
        core::cfg_select! {
            feature = "color_fonts" => self
                .font
                .has_color_glyph(glyph_id, skrifa::instance::Size::new(metrics.scale)),
            _ => {
                let _ = (self, metrics, glyph_id);
                false
            }
        }
    }

    /// Render a glyph to a bitmap: a color glyph if the font has one, else the outline as coverage.
    ///
    /// Not cached: see [`crate::text::glyph_atlas::GlyphAtlas::allocate_outline`].
    pub(crate) fn rasterize_glyph(
        &mut self,
        metrics: &StyledMetrics,
        glyph_id: GlyphId,
        bin: SubpixelBin,
        options: &TextOptions,
    ) -> Option<GlyphBitmap> {
        let hinting_target = lcd_aware_hinting_target(
            self.tweak.hinting_target.into(),
            !options.subpixel.is_off(),
            self.font
                .borrow_dependent()
                .outline_glyphs
                .prefer_interpreter(),
        );
        RASTER_SCRATCH.with(|scratch| {
            self.font.rasterize_glyph(
                metrics,
                glyph_id,
                bin,
                hinting_target,
                options,
                &mut scratch.borrow_mut(),
            )
        })
    }
}

/// Positioning info for a single glyph, ready for atlas allocation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShapedGlyph {
    pub glyph_id: GlyphId,

    /// Horizontal position of the glyph origin, in physical pixels.
    pub h_pos: f32,

    /// CJK glyphs skip subpixel positioning to save atlas space.
    pub is_cjk: bool,
}

/// Rasterize glyphs on the calling thread.
///
/// If another crate enables the `multithreading` feature of `vello_cpu`,
/// [`vello_cpu::RenderContext::new`] creates a new thread pool for every glyph,
/// which is very slow.
fn render_settings() -> vello_cpu::RenderSettings {
    vello_cpu::RenderSettings {
        num_threads: 0,
        ..Default::default()
    }
}

/// Is this embedded bitmap a color image?
///
/// Only PNG and BGRA data carry color. A [`skrifa::bitmap::BitmapData::Mask`] is a 1-8 bit
/// alpha mask (`EBDT`, or low bit depth `CBDT`) that has to be tinted with the text color.
#[cfg(feature = "color_fonts")]
fn is_color_bitmap(data: &skrifa::bitmap::BitmapData<'_>) -> bool {
    !matches!(data, skrifa::bitmap::BitmapData::Mask(_))
}

#[cfg(test)]
mod tests {
    use skrifa::instance::{LocationRef, NormalizedCoord};

    use super::{lcd_texel, same_location};

    #[test]
    fn lcd_hinting_upgrade_applies_only_to_instruction_hinted_fonts() {
        use skrifa::outline::{SmoothMode, Target};
        let full = Target::Smooth {
            mode: SmoothMode::Normal,
            symmetric_rendering: false,
            preserve_linear_metrics: false,
        };
        let lcd = Target::Smooth {
            mode: SmoothMode::Lcd,
            symmetric_rendering: false,
            preserve_linear_metrics: false,
        };
        assert_eq!(super::lcd_aware_hinting_target(full, true, true), lcd);
        // The autohinter would drop horizontal hinting under `SmoothMode::Lcd`.
        assert_eq!(super::lcd_aware_hinting_target(full, true, false), full);
        assert_eq!(super::lcd_aware_hinting_target(full, false, true), full);
        let light: Target = SmoothMode::Light.into();
        assert_eq!(super::lcd_aware_hinting_target(light, true, true), light);
        assert_eq!(
            super::lcd_aware_hinting_target(Target::Mono, true, true),
            Target::Mono
        );
    }

    /// Coverage of one glyph on a 24x24 point canvas, sampled with 8x8 texels per point.
    ///
    /// At 8 pixels per point the texels are the pixels, at 1 pixel per point each pixel fills 64.
    #[cfg(feature = "default_fonts")]
    fn coverage(ppp: f32, text_options: crate::TextOptions) -> Vec<f32> {
        use crate::text::{FontDefinitions, FontId, Fonts, subpixel::is_lcd_texel};

        let mut fonts = Fonts::new(text_options, FontDefinitions::default());
        let galley = fonts.with_pixels_per_point(ppp).layout_no_wrap(
            "O".to_owned(),
            FontId::proportional(14.0),
            crate::Color32::WHITE,
        );
        let uv = galley.rows[0].row.glyphs[0].uv_rect;
        let atlas = fonts.image();
        let to_px = |points: f32| (points * ppp).round() as i32;
        // The offset is relative to the baseline: move the glyph down into the canvas.
        let (left, top) = (
            to_px(uv.offset.x) + to_px(4.0),
            to_px(uv.offset.y) + to_px(18.0),
        );
        let texels_per_px = 8 / ppp as i32;
        (0..192 * 192)
            .map(|i| {
                let (x, y) = (
                    i % 192 / texels_per_px - left,
                    i / 192 / texels_per_px - top,
                );
                let (w, h) = (uv.max[0] - uv.min[0], uv.max[1] - uv.min[1]);
                if x < 0 || y < 0 || x >= i32::from(w) || y >= i32::from(h) {
                    return 0.0;
                }
                let pos = (
                    uv.min[0] as usize + x as usize,
                    uv.min[1] as usize + y as usize,
                );
                let texel = atlas[pos];
                if is_lcd_texel(texel) {
                    (f32::from(texel.r()) + f32::from(texel.g()) + f32::from(texel.b())) / 3.0
                } else {
                    f32::from(texel.a())
                }
            })
            .collect()
    }

    /// Regression: `vello_cpu` draws curves up to a quarter of a pixel off. At text sizes that
    /// changed the coverage of round letters by about 20 of 255.
    #[cfg(feature = "default_fonts")]
    #[test]
    fn small_round_glyphs_have_exact_coverage() {
        use crate::{FontColorTransferFunction, TextOptions, text::SubpixelMode};

        let at_blend = TextOptions {
            font_hinting: false,
            color_transfer_function: FontColorTransferFunction::AtBlend,
            ..Default::default()
        };
        // The same letter eight times larger, averaged over each small pixel.
        let exact = coverage(8.0, at_blend);
        let pixel_mean = |canvas: &[f32], x: usize, y: usize| {
            let sum: f32 = (0..64)
                .map(|i| canvas[(y * 8 + i / 8) * 192 + x * 8 + i % 8])
                .sum();
            sum / 64.0
        };
        let small = coverage(1.0, at_blend);
        let worst = (0..24 * 24)
            .map(|i| {
                (pixel_mean(&small, i % 24, i / 24) - pixel_mean(&exact, i % 24, i / 24)).abs()
            })
            .fold(0.0, f32::max);
        assert!(exact.iter().any(|&c| c > 200.0), "nothing was drawn");
        assert!(worst < 6.0, "coverage is off by {worst} of 255");

        // LCD coverage is filtered across pixels, so compare the total only.
        let lcd = coverage(
            1.0,
            TextOptions {
                subpixel: SubpixelMode::Rgb,
                ..at_blend
            },
        );
        let (lcd, exact) = (lcd.iter().sum::<f32>(), exact.iter().sum::<f32>());
        assert!((lcd / exact - 1.0).abs() < 0.01, "LCD ink {}", lcd / exact);
    }

    #[test]
    fn lcd_texels_use_zero_alpha_as_the_subpixel_tag() {
        use crate::text::subpixel::is_lcd_texel;

        for rgb in [[255, 128, 0], [128, 128, 128], [255, 255, 255]] {
            let texel = lcd_texel(rgb);
            assert_eq!(texel.to_array(), [rgb[0], rgb[1], rgb[2], 0]);
            assert!(is_lcd_texel(texel));
        }

        assert_eq!(lcd_texel([0, 0, 0]).to_array(), [0, 0, 0, 0]);
        assert!(!is_lcd_texel(lcd_texel([0, 0, 0])));

        let color_glyph = crate::Color32::from_rgba_premultiplied(200, 40, 10, 220);
        assert!(!is_lcd_texel(color_glyph));
    }

    #[test]
    fn default_location_with_and_without_coordinates_is_the_same() {
        let zero = [NormalizedCoord::ZERO, NormalizedCoord::ZERO];
        let bold = [NormalizedCoord::from_f32(0.5), NormalizedCoord::ZERO];
        assert!(same_location(
            LocationRef::new(&[]),
            LocationRef::new(&zero)
        ));
        assert!(same_location(
            LocationRef::new(&bold),
            LocationRef::new(&bold)
        ));
        assert!(!same_location(
            LocationRef::new(&[]),
            LocationRef::new(&bold)
        ));
    }

    /// A tiny TrueType font whose only glyph, `A`, has a square outline plus a
    /// 1-bit `EBDT` bitmap strike at 8 ppem (like the small-size strikes in MS Gothic).
    /// Built with fontTools (`FontBuilder` + an `EBLC`/`EBDT` fragment, bitmap format 1).
    #[cfg(feature = "color_fonts")]
    const EBDT_MASK_FONT: &[u8] = &[
        0x00, 0x01, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x80, 0x00, 0x03, 0x00, 0x40, 0x45, 0x42, 0x44,
        0x54, 0x91, 0x8b, 0x04, 0x09, 0x00, 0x00, 0x02, 0xa0, 0x00, 0x00, 0x00, 0x11, 0x45, 0x42,
        0x4c, 0x43, 0x18, 0x0b, 0x11, 0x6f, 0x00, 0x00, 0x02, 0xb4, 0x00, 0x00, 0x00, 0x50, 0x4f,
        0x53, 0x2f, 0x32, 0x41, 0x38, 0x41, 0xdd, 0x00, 0x00, 0x01, 0x48, 0x00, 0x00, 0x00, 0x60,
        0x63, 0x6d, 0x61, 0x70, 0x00, 0x0c, 0x00, 0x94, 0x00, 0x00, 0x01, 0xb0, 0x00, 0x00, 0x00,
        0x34, 0x67, 0x6c, 0x79, 0x66, 0x5b, 0xd1, 0x56, 0xce, 0x00, 0x00, 0x01, 0xec, 0x00, 0x00,
        0x00, 0x1a, 0x68, 0x65, 0x61, 0x64, 0x30, 0x4a, 0x03, 0xce, 0x00, 0x00, 0x00, 0xcc, 0x00,
        0x00, 0x00, 0x36, 0x68, 0x68, 0x65, 0x61, 0x05, 0xde, 0x02, 0x5b, 0x00, 0x00, 0x01, 0x04,
        0x00, 0x00, 0x00, 0x24, 0x68, 0x6d, 0x74, 0x78, 0x04, 0xb0, 0x00, 0x64, 0x00, 0x00, 0x01,
        0xa8, 0x00, 0x00, 0x00, 0x08, 0x6c, 0x6f, 0x63, 0x61, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x00,
        0x01, 0xe4, 0x00, 0x00, 0x00, 0x06, 0x6d, 0x61, 0x78, 0x70, 0x00, 0x04, 0x00, 0x06, 0x00,
        0x00, 0x01, 0x28, 0x00, 0x00, 0x00, 0x20, 0x6e, 0x61, 0x6d, 0x65, 0xdb, 0x55, 0x75, 0x45,
        0x00, 0x00, 0x02, 0x08, 0x00, 0x00, 0x00, 0x6f, 0x70, 0x6f, 0x73, 0x74, 0x00, 0x28, 0x00,
        0x00, 0x00, 0x00, 0x02, 0x78, 0x00, 0x00, 0x00, 0x26, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x60, 0xed, 0xaf, 0xee, 0x5f, 0x0f, 0x3c, 0xf5, 0x00, 0x03, 0x03, 0xe8, 0x00,
        0x00, 0x00, 0x00, 0xe7, 0x3b, 0xe0, 0x19, 0x00, 0x00, 0x00, 0x00, 0xe7, 0x3b, 0xe0, 0x19,
        0x00, 0x64, 0x00, 0x00, 0x02, 0x58, 0x02, 0xbc, 0x00, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x03, 0x20, 0xff, 0x38, 0x00, 0x00,
        0x02, 0xbc, 0x00, 0x64, 0x00, 0x64, 0x02, 0x58, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x02, 0x00, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03,
        0x02, 0x58, 0x01, 0x90, 0x00, 0x05, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3f, 0x3f, 0x3f, 0x3f,
        0x00, 0x00, 0x00, 0x41, 0x00, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x20, 0x00, 0x00, 0x01, 0xf4, 0x00, 0x00, 0x02, 0xbc, 0x00, 0x64, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x14, 0x00, 0x03, 0x00, 0x01, 0x00, 0x00,
        0x00, 0x14, 0x00, 0x04, 0x00, 0x20, 0x00, 0x00, 0x00, 0x04, 0x00, 0x04, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x41, 0xff, 0xff, 0x00, 0x00, 0x00, 0x41, 0xff, 0xff, 0xff, 0xc0, 0x00, 0x01,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x64, 0x00, 0x00, 0x02, 0x58, 0x02, 0xbc, 0x00, 0x03, 0x00, 0x00, 0x33, 0x11, 0x21, 0x11,
        0x64, 0x01, 0xf4, 0x02, 0xbc, 0xfd, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00,
        0x36, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x07, 0x00, 0x0c, 0x00, 0x03, 0x00, 0x01, 0x04,
        0x09, 0x00, 0x01, 0x00, 0x18, 0x00, 0x13, 0x00, 0x03, 0x00, 0x01, 0x04, 0x09, 0x00, 0x02,
        0x00, 0x0e, 0x00, 0x2b, 0x45, 0x62, 0x64, 0x74, 0x4d, 0x61, 0x73, 0x6b, 0x54, 0x65, 0x73,
        0x74, 0x52, 0x65, 0x67, 0x75, 0x6c, 0x61, 0x72, 0x00, 0x45, 0x00, 0x62, 0x00, 0x64, 0x00,
        0x74, 0x00, 0x4d, 0x00, 0x61, 0x00, 0x73, 0x00, 0x6b, 0x00, 0x54, 0x00, 0x65, 0x00, 0x73,
        0x00, 0x74, 0x00, 0x52, 0x00, 0x65, 0x00, 0x67, 0x00, 0x75, 0x00, 0x6c, 0x00, 0x61, 0x00,
        0x72, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x24, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x08, 0x08, 0x01, 0x07, 0x08, 0xff, 0x81, 0x81, 0x81, 0x81, 0x81, 0x81, 0xff, 0x00,
        0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x38, 0x00,
        0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x07, 0xff, 0x08, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0xff, 0x08, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x08, 0x08, 0x01, 0x01, 0x00, 0x01,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0d,
    ];

    /// Regression test for <https://github.com/emilk/egui/issues/9011>:
    /// a monochrome `EBDT` bitmap must be tinted with the text color like an outline glyph.
    #[cfg(feature = "color_fonts")]
    #[test]
    fn monochrome_bitmap_glyphs_are_not_color_glyphs() {
        use alloc::sync::Arc;

        use ecolor::Color32;

        use crate::text::{FontData, FontDefinitions, FontFamily, FontId, Fonts, TextOptions};

        let mut definitions = FontDefinitions::empty();
        definitions.font_data.insert(
            "ebdt-mask".to_owned(),
            Arc::new(FontData::from_static(EBDT_MASK_FONT)),
        );
        definitions
            .families
            .insert(FontFamily::Proportional, vec!["ebdt-mask".to_owned()]);

        let mut fonts = Fonts::new(TextOptions::default(), definitions);
        for size in [8.0, 14.0] {
            let galley = fonts.with_pixels_per_point(1.0).layout_no_wrap(
                "A".to_owned(),
                FontId::proportional(size),
                Color32::BLACK,
            );
            let glyph = galley.rows[0].row.glyphs[0];
            assert!(!glyph.uv_rect.is_nothing(), "glyph should be rendered");
            assert!(
                !glyph.is_color,
                "a 1-bit EBDT bitmap must be tinted with the text color (size {size})"
            );
        }
    }
}
