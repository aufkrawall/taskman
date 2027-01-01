//! CLEARCPU (#15): what [`super::Renderer`] needs to draw sub-pixel (LCD) text.

pub(super) fn subpixel_order_code(mode: epaint::text::SubpixelMode) -> u32 {
    match mode {
        epaint::text::SubpixelMode::Off => 0,
        epaint::text::SubpixelMode::Rgb => 1,
        epaint::text::SubpixelMode::Bgr => 2,
    }
}

fn supports_subpixel_features(features: wgpu::Features) -> bool {
    features.contains(wgpu::Features::DUAL_SOURCE_BLENDING)
}

/// Whether the dual-source LCD pipeline can be built.
///
/// The device has to advertise dual-source blending, and the dual-source shader has to pass
/// the deterministic validation that the renderer runs before it asks the backend to
/// compile it. Folding the second half in keeps the capability answer fail-closed: a device
/// that advertises the feature but cannot build the pipeline must not be described as
/// sub-pixel capable.
pub(super) fn subpixel_text_supported(features: wgpu::Features, shader_valid: bool) -> bool {
    supports_subpixel_features(features) && shader_valid
}

pub(super) fn lcd_shader_source() -> String {
    format!(
        "enable dual_source_blending;\n{}{}{}",
        include_str!("../egui.wgsl"),
        include_str!("../egui_lcd.wgsl"),
        include_str!("../egui_lcd_dual.wgsl")
    )
}

pub(super) fn channel_shader() -> &'static str {
    concat!(
        include_str!("../egui.wgsl"),
        include_str!("../egui_lcd.wgsl"),
        include_str!("../egui_lcd_channels.wgsl")
    )
}

pub(super) fn channel_shader_validation() -> &'static Result<(), String> {
    static VALIDATION: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    VALIDATION.get_or_init(|| validate_lcd_shader_source(channel_shader()))
}

/// Parse and validate the complete LCD WGSL before asking a backend to compile it.
///
/// This is deterministic CPU-side coverage in the normal `egui-wgpu` test suite, including
/// on hosts with no dual-source adapter. It catches both fragment entry points, the
/// extension declaration, `@blend_src` interface shape and derivative use.
fn validate_lcd_shader_source(source: &str) -> Result<(), String> {
    let module =
        wgpu::naga::front::wgsl::parse_str(source).map_err(|error| error.emit_to_string(source))?;
    wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .map_err(|error| error.emit_to_string(source))?;
    Ok(())
}

/// The deterministic validation result for the LCD shader source, computed once.
///
/// The source is a compile-time constant, so its parse and validation outcome cannot differ
/// between devices or calls. Caching it lets the capability predicate answer without asking
/// the backend, and keeps the renderer from validating the same source a second time.
pub(super) fn lcd_shader_validation() -> &'static Result<(), String> {
    static VALIDATION: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    VALIDATION.get_or_init(|| validate_lcd_shader_source(&lcd_shader_source()))
}

/// Resolve an error scope without an unbounded wait.
///
/// wgpu may deliver validation results through a future or a device callback. One
/// non-blocking poll covers the normal immediate case; a bounded device wait covers a
/// deferred callback. If neither resolves, the caller retains the ordinary pipeline and
/// leaves LCD capability false rather than risking startup.
pub(super) fn bounded_validation_error(
    device: &wgpu::Device,
    error: impl core::future::Future<Output = Option<wgpu::Error>>,
) -> Result<Option<wgpu::Error>, ()> {
    let mut error = std::pin::pin!(error);
    let waker = core::task::Waker::noop();
    let mut context = core::task::Context::from_waker(waker);
    match error.as_mut().poll(&mut context) {
        core::task::Poll::Ready(error) => return Ok(error),
        core::task::Poll::Pending => {}
    }
    device.poll(wgpu::PollType::Poll).map_err(|_error| ())?;
    match error.as_mut().poll(&mut context) {
        core::task::Poll::Ready(error) => return Ok(error),
        core::task::Poll::Pending => {}
    }
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(core::time::Duration::from_millis(250)),
        })
        .map_err(|_error| ())?;
    match error.as_mut().poll(&mut context) {
        core::task::Poll::Ready(error) => Ok(error),
        core::task::Poll::Pending => Err(()),
    }
}

/// Did the managed font atlas contain LCD coverage after `delta`, given the previous
/// state?
///
/// LCD texels have `alpha == 0` and at least one non-zero RGB channel. A full replacement
/// starts over because it is a newly rasterized atlas. A partial update only allocates new
/// glyph slots, so once enabled it must not rescan every unrelated later atlas delta.
pub(super) fn font_subpixel_after(was: bool, delta: &epaint::ImageDelta) -> bool {
    if was && delta.pos.is_some() {
        return true;
    }
    let epaint::ImageData::Color(image) = &delta.image;
    image
        .pixels()
        .iter()
        .copied()
        .any(epaint::text::subpixel::is_lcd_texel)
}

/// Whether this upload has to be converted to grayscale coverage.
///
/// "The atlas is rasterized for per-channel coverage" and "this renderer can blend that" are
/// two independent facts. The second is decided from a prediction (the renderer only builds
/// the LCD pipeline when `supports_subpixel_text` allows it) and the backend can still refuse
/// it, so an LCD atlas can arrive at a renderer that will draw it with the ordinary
/// premultiplied blend. There its alpha of zero makes glyph texels invisible on a dark
/// background and additive on a light one, so the upload is converted instead: degraded
/// antialiased text, never corrupted text.
pub(super) fn atlas_upload_needs_grayscale(
    texture_id: epaint::TextureId,
    lcd_pipeline_present: bool,
    font_atlas_has_subpixel: bool,
) -> bool {
    !lcd_pipeline_present && texture_id == epaint::TextureId::default() && font_atlas_has_subpixel
}

/// The grayscale form of one atlas texel, for a renderer without the LCD pipeline.
///
/// An LCD-tagged texel stores one coverage per channel and alpha zero; the mean of the three
/// is its coverage, stored premultiplied — the same rule `egui_software`'s transformed-text
/// fallback uses, so degraded WGPU text weighs like degraded CPU text. Every other texel
/// (grayscale glyph, color glyph, zero coverage) is already what the ordinary blend expects and
/// is returned unchanged.
pub(super) fn lcd_texel_as_grayscale(texel: epaint::Color32) -> epaint::Color32 {
    if !epaint::text::subpixel::is_lcd_texel(texel) {
        return texel;
    }
    let [r, g, b, _] = texel.to_array();
    let gray = ((u32::from(r) + u32::from(g) + u32::from(b) + 1) / 3) as u8;
    epaint::Color32::from_rgba_premultiplied(gray, gray, gray, gray)
}

#[cfg(test)]
mod lcd_degradation_tests {
    use super::{atlas_upload_needs_grayscale, lcd_texel_as_grayscale};
    use epaint::{Color32, TextureId};

    #[test]
    fn an_lcd_atlas_is_degraded_only_without_the_pipeline() {
        // The pipeline exists: the atlas is blended per channel, so nothing is converted.
        assert!(!atlas_upload_needs_grayscale(
            TextureId::default(),
            true,
            true
        ));
        // No pipeline and an LCD atlas: the case the prediction got wrong. Convert.
        assert!(atlas_upload_needs_grayscale(
            TextureId::default(),
            false,
            true
        ));
        // No pipeline but a grayscale atlas: the ordinary blend is correct already.
        assert!(!atlas_upload_needs_grayscale(
            TextureId::default(),
            false,
            false
        ));
        // A user texture is never LCD-tagged (premultiplied alpha zero implies RGB zero), so it
        // must never be rewritten.
        assert!(!atlas_upload_needs_grayscale(
            TextureId::Managed(1),
            false,
            true
        ));
    }

    #[test]
    fn degraded_lcd_texels_become_mean_premultiplied_gray() {
        // Per-channel coverage with the LCD tag: the mean of the three coverages, premultiplied,
        // is the same rule `egui_software`'s transformed-text fallback uses.
        let tinted = Color32::from_rgba_premultiplied(120, 90, 60, 0);
        assert_eq!(
            lcd_texel_as_grayscale(tinted).to_array(),
            [90, 90, 90, 90],
            "(120 + 90 + 60 + 1) / 3 == 90"
        );
        let neutral = Color32::from_rgba_premultiplied(128, 128, 128, 0);
        let neutral_gray = lcd_texel_as_grayscale(neutral).to_array();
        assert_eq!(neutral_gray, [128, 128, 128, 128]);
        let full = Color32::from_rgba_premultiplied(255, 255, 255, 0);
        assert_eq!(
            lcd_texel_as_grayscale(full).to_array(),
            [255, 255, 255, 255]
        );

        // Everything the ordinary blend already understands is left alone: grayscale glyphs,
        // premultiplied color glyphs and zero coverage (which must stay invisible).
        let grayscale = Color32::from_rgba_premultiplied(90, 90, 90, 90);
        assert_eq!(lcd_texel_as_grayscale(grayscale), grayscale);
        let color_glyph = Color32::from_rgba_premultiplied(100, 30, 20, 200);
        assert_eq!(lcd_texel_as_grayscale(color_glyph), color_glyph);
        let nothing = lcd_texel_as_grayscale(Color32::TRANSPARENT);
        assert_eq!(nothing, Color32::TRANSPARENT);
    }
}

#[expect(clippy::fn_params_excessive_bools)]
pub(super) fn use_lcd_pipeline(
    texture_id: epaint::TextureId,
    all_white_uv: bool,
    lcd_available: bool,
    font_atlas_has_subpixel: bool,
    mode: epaint::text::SubpixelMode,
) -> bool {
    lcd_available
        && texture_id == epaint::TextureId::default()
        && !all_white_uv
        && font_atlas_has_subpixel
        && !mode.is_off()
}

/// The shader and this helper use the same "one texel per display pixel, at its center"
/// policy. It exists as a pure function so the transform fallback stays regression-tested
/// without requiring a GPU in unit tests.
#[cfg(test)]
fn texel_mapping_is_one_to_one(
    dx: [f32; 2],
    dy: [f32; 2],
    texel_center_fraction: [f32; 2],
) -> bool {
    let error = (dx[0] - 1.0).abs() + dx[1].abs() + dy[0].abs() + (dy[1] - 1.0).abs();
    error < 0.01 && texel_center_fraction[0] < 0.02 && texel_center_fraction[1] < 0.02
}

#[cfg(test)]
mod tests {
    use super::{
        super::UniformBuffer, font_subpixel_after, lcd_shader_source, lcd_shader_validation,
        subpixel_order_code, subpixel_text_supported, supports_subpixel_features,
        texel_mapping_is_one_to_one, use_lcd_pipeline, validate_lcd_shader_source,
    };
    use epaint::{Color32, ColorImage, ImageDelta, textures::TextureOptions};

    fn delta(texel: Color32, pos: Option<[usize; 2]>) -> ImageDelta {
        let image = ColorImage::filled([2, 2], texel);
        match pos {
            Some(pos) => ImageDelta::partial(pos, image, TextureOptions::LINEAR),
            None => ImageDelta::full(image, TextureOptions::LINEAR),
        }
    }

    #[test]
    fn font_atlas_subpixel_state_tracks_full_and_partial_updates() {
        let grayscale = Color32::from_rgba_premultiplied(90, 90, 90, 90);
        let color_glyph = Color32::from_rgba_premultiplied(100, 30, 20, 200);
        let tinted_lcd = Color32::from_rgba_premultiplied(120, 90, 60, 0);
        let neutral_lcd = Color32::from_rgba_premultiplied(128, 128, 128, 0);
        let full_lcd = Color32::from_rgba_premultiplied(255, 255, 255, 0);

        // Partial additions can turn it on but never turn it off.
        assert!(!font_subpixel_after(false, &delta(grayscale, Some([0, 0]))));
        assert!(!font_subpixel_after(
            false,
            &delta(color_glyph, Some([0, 0]))
        ));
        assert!(!font_subpixel_after(
            false,
            &delta(Color32::TRANSPARENT, Some([0, 0]))
        ));
        assert!(font_subpixel_after(
            false,
            &delta(neutral_lcd, Some([0, 0]))
        ));
        assert!(font_subpixel_after(false, &delta(tinted_lcd, Some([0, 0]))));
        assert!(font_subpixel_after(false, &delta(full_lcd, Some([0, 0]))));
        assert!(font_subpixel_after(true, &delta(grayscale, Some([4, 0]))));
        assert!(font_subpixel_after(true, &delta(color_glyph, Some([4, 0]))));

        // A full replacement is a new atlas and always starts from its own contents.
        assert!(font_subpixel_after(false, &delta(neutral_lcd, None)));
        assert!(font_subpixel_after(false, &delta(tinted_lcd, None)));
        assert!(!font_subpixel_after(true, &delta(grayscale, None)));
        assert!(!font_subpixel_after(true, &delta(color_glyph, None)));
        assert!(!font_subpixel_after(
            true,
            &delta(Color32::TRANSPARENT, None)
        ));
    }

    #[test]
    fn dual_source_support_requires_the_device_feature() {
        assert!(!supports_subpixel_features(wgpu::Features::empty()));
        assert!(supports_subpixel_features(
            wgpu::Features::DUAL_SOURCE_BLENDING
        ));
        assert!(supports_subpixel_features(
            wgpu::Features::DUAL_SOURCE_BLENDING | wgpu::Features::DEPTH_CLIP_CONTROL
        ));
    }

    #[test]
    fn subpixel_capability_requires_the_blend_and_a_valid_shader() {
        let dual_source = wgpu::Features::DUAL_SOURCE_BLENDING;
        assert!(subpixel_text_supported(dual_source, true));

        // The device advertising the blend is not the whole answer: a renderer that cannot
        // validate the dual-source shader never builds the LCD pipeline, so describing it as
        // sub-pixel capable would leave LCD-rasterized texels drawn additively by the
        // ordinary pipeline.
        assert!(!subpixel_text_supported(dual_source, false));

        assert!(!subpixel_text_supported(wgpu::Features::empty(), true));
        assert!(!subpixel_text_supported(wgpu::Features::empty(), false));
    }

    #[test]
    fn an_unusable_lcd_shader_source_is_rejected() {
        // The capability predicate trusts `lcd_shader_validation`, so its fail-closed half
        // only holds if a broken source really is rejected. A source that does not resolve at
        // all:
        let unresolved = "enable dual_source_blending;\nfn fs_main() { dpdx_missing(1.0); }";
        assert!(validate_lcd_shader_source(unresolved).is_err());

        // The second is a source that parses but does not validate: `@blend_src` may only be
        // 0 or 1.
        let broken = lcd_shader_source().replace("@blend_src(1)", "@blend_src(2)");
        assert_ne!(
            broken,
            lcd_shader_source(),
            "the shader must use @blend_src(1)"
        );
        let validation = validate_lcd_shader_source(&broken);
        assert!(
            validation.is_err(),
            "an out-of-range blend source must fail"
        );

        // End to end: the feature alone is not the answer, the shipped shader plus the feature
        // is, and a shader that failed validation removes it. Without the positive control the
        // negative one below would hold even if the predicate ignored its arguments.
        assert!(subpixel_text_supported(
            wgpu::Features::DUAL_SOURCE_BLENDING,
            validate_lcd_shader_source(&lcd_shader_source()).is_ok()
        ));
        assert!(!subpixel_text_supported(
            wgpu::Features::DUAL_SOURCE_BLENDING,
            validation.is_ok()
        ));
    }

    #[test]
    fn lcd_shader_validation_of_the_shipped_source_is_cached() {
        let first = lcd_shader_validation();
        if let Err(error) = first {
            panic!("the shipped LCD shader must validate:\n{error}");
        }

        // The capability predicate runs on every query and in `Renderer::new`; the source is a
        // constant, so its validation must not be repeated.
        assert!(core::ptr::eq(first, lcd_shader_validation()));
    }

    /// `Renderer` sets this constant by name for both pipelines.
    #[test]
    fn both_shaders_can_leave_out_the_manual_texture_filter() {
        for source in [include_str!("../egui.wgsl"), &lcd_shader_source()] {
            let module = wgpu::naga::front::wgsl::parse_str(source).expect("valid WGSL");
            assert!(
                module
                    .overrides
                    .iter()
                    .any(|(_, constant)| constant.name.as_deref()
                        == Some("manual_texture_filtering"))
            );
        }
    }

    #[test]
    fn lcd_pipeline_is_only_for_default_subpixel_font_atlas() {
        let mode = epaint::text::SubpixelMode::Rgb;
        assert!(use_lcd_pipeline(
            epaint::TextureId::default(),
            false,
            true,
            true,
            mode
        ));
        assert!(
            !use_lcd_pipeline(epaint::TextureId::default(), true, true, true, mode),
            "untextured solid geometry uses WHITE_UV and must stay on the ordinary pipeline"
        );
        assert!(!use_lcd_pipeline(
            epaint::TextureId::User(7),
            false,
            true,
            true,
            mode
        ));
        assert!(!use_lcd_pipeline(
            epaint::TextureId::default(),
            false,
            false,
            true,
            mode
        ));
        assert!(!use_lcd_pipeline(
            epaint::TextureId::default(),
            false,
            true,
            false,
            mode
        ));
        assert!(!use_lcd_pipeline(
            epaint::TextureId::default(),
            false,
            true,
            true,
            epaint::text::SubpixelMode::Off
        ));
    }

    #[test]
    fn transformed_or_fractional_texel_mapping_falls_back() {
        let centered = [0.0, 0.0];
        assert!(texel_mapping_is_one_to_one(
            [1.0, 0.0],
            [0.0, 1.0],
            centered
        ));
        assert!(!texel_mapping_is_one_to_one(
            [0.98, 0.20],
            [-0.20, 0.98],
            centered
        ));
        assert!(!texel_mapping_is_one_to_one(
            [1.37, 0.0],
            [0.0, 1.37],
            centered
        ));
        assert!(!texel_mapping_is_one_to_one(
            [1.0, 0.0],
            [0.0, 1.0],
            [0.25, 0.0]
        ));
    }

    #[test]
    fn the_stripe_order_has_a_shader_code() {
        use epaint::text::SubpixelMode;
        assert_eq!(subpixel_order_code(SubpixelMode::Off), 0);
        assert_eq!(subpixel_order_code(SubpixelMode::Rgb), 1);
        assert_eq!(subpixel_order_code(SubpixelMode::Bgr), 2);
    }

    #[test]
    fn uniform_layout_is_wgsl_compatible_and_explicitly_padded() {
        assert_eq!(
            core::mem::offset_of!(UniformBuffer, screen_size_in_points),
            0
        );
        assert_eq!(core::mem::offset_of!(UniformBuffer, dithering), 8);
        assert_eq!(
            core::mem::offset_of!(UniformBuffer, predictable_texture_filtering),
            12
        );
        assert_eq!(core::mem::offset_of!(UniformBuffer, subpixel_order), 16);
        assert_eq!(core::mem::offset_of!(UniformBuffer, text_contrast), 20);
        assert_eq!(
            core::mem::offset_of!(UniformBuffer, text_grayscale_contrast),
            24
        );
        assert_eq!(core::mem::offset_of!(UniformBuffer, font_atlas), 28);
        assert_eq!(core::mem::offset_of!(UniformBuffer, text_gamma_ratios), 32);
        assert_eq!(core::mem::size_of::<UniformBuffer>(), 48);
        assert!(core::mem::size_of::<UniformBuffer>().is_multiple_of(16));
    }

    #[test]
    fn lcd_shader_omits_dithering_on_lcd_coverage_path() {
        let source = include_str!("../egui_lcd.wgsl");
        let subpixel_branch = source
            .split("if subpixel_texel {")
            .nth(1)
            .and_then(|rest| rest.split("} else {").next())
            .expect("egui_lcd.wgsl must contain the subpixel_texel branch");
        assert!(
            !subpixel_branch.contains("dither_interleaved"),
            "LCD coverage path must stay deterministic without spatial dithering noise"
        );
    }

    #[test]
    fn channel_shader_needs_no_dual_source_features() {
        let source = super::channel_shader();
        assert!(!source.contains("@blend_src"));
        super::channel_shader_validation()
            .as_ref()
            .expect("valid channel WGSL");
    }

    #[test]
    fn lcd_wgsl_parses_and_validates_both_fragment_entry_points() {
        let source = lcd_shader_source();
        assert!(source.starts_with("enable dual_source_blending;"));
        assert!(source.contains("@blend_src(0)"));
        assert!(source.contains("@blend_src(1)"));
        assert!(source.contains("dpdx("));
        assert!(source.contains("dpdy("));
        assert!(source.contains("fn fs_lcd_linear_framebuffer("));
        assert!(source.contains("fn fs_lcd_gamma_framebuffer("));
        validate_lcd_shader_source(&source)
            .unwrap_or_else(|error| panic!("LCD WGSL failed Naga validation:\n{error}"));
    }
}
