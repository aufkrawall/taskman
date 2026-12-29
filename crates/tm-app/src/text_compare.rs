//! TaskMan's text next to native text, and the text profiles next to each other.
//!
//! Renders a string through each [`TextSmoothing`] profile with the real UI font, the app's own
//! options and the CPU painter. The tests compare the result with Direct2D on Windows and, on
//! request, with FreeType and cairo on Linux. How text looks is also a matter of judgement, so
//! this writes magnified PNGs as well, native text included:
//!
//! ```text
//! TASKMAN_TEXT_COMPARE=target/text cargo test -p tm-app text_compare
//! ```

use eframe::egui::epaint::text::{
    FontData, FontDefinitions, FontFamily, FontTweak, SubpixelMode, VariationCoords,
};
use eframe::egui::{self, Color32, FontId, Pos2, Rect, pos2, vec2};
use egui_software::{Painter, ShapeContext, Target};

use tm_core::settings::TextSmoothing;

const W: u32 = 460;
const H: u32 = 44;
const ZOOM: u32 = 5;
const SAMPLE: &str = "Brave Browser (43)  18.4%  2410 MB";

/// Largest font face the comparison will load.
///
/// A UI face is about two MiB (Segoe UI Variable is 1.9 MiB, Segoe UI 0.9 MiB on
/// the reference Windows 11 build), so this leaves headroom for a larger variable
/// font while still bounding the read. The shape is what matters: the path is
/// fixed, so a file replaced or redirected there — a multi-gigabyte one, a device,
/// a FIFO — has to fail honestly instead of being pulled into memory and rendered
/// as a comparison that "found no differences". Same bounded read as the app's own
/// readers (`settings::read_capped`): at most `limit + 1` bytes, and an overrun is
/// an error rather than a truncated face.
const MAX_FONT_BYTES: u64 = 4 * 1024 * 1024;

/// The UI face for the comparison, or why there is none.
enum UiFont {
    /// The face was read and the comparison can run.
    Loaded(Vec<u8>),
    /// No candidate UI face on this machine (a non-Windows host, or an install
    /// without the Segoe UI files). Callers skip: there is nothing to compare
    /// against, which is not the same answer as "the profiles match".
    Absent,
    /// A candidate exists but cannot be used, with the reason. Callers report it
    /// as a failure — a comparison that rendered nothing would otherwise read
    /// exactly like one that found no differences.
    Unusable(String),
}

/// Read at most `limit` bytes of `path`.
///
/// Asks for one byte more than the limit so an overrun is visible without reading
/// the whole file, the way `settings::read_capped` and the Linux text readers do.
fn read_capped(path: &str, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(16 * 1024);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{path} is larger than the {limit}-byte font limit"),
        ));
    }
    Ok(bytes)
}

/// The real UI font, so the comparison reflects what the app actually draws.
fn ui_font() -> UiFont {
    for path in [
        r"C:\Windows\Fonts\SegUIVar.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
    ] {
        match read_capped(path, MAX_FONT_BYTES) {
            Ok(bytes) => return UiFont::Loaded(bytes),
            // Not installed here: try the next candidate.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return UiFont::Unusable(format!("{path}: {error}")),
        }
    }
    UiFont::Absent
}

fn definitions(
    bytes: &[u8],
    smoothing: TextSmoothing,
    params: &tm_platform::text_rendering::Params,
    coords: VariationCoords,
) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let data = FontData::from_owned(bytes.to_vec()).tweak(FontTweak {
        hinting_target: crate::fonts::hinting_target(smoothing, params.hint_style),
        coords,
        ..Default::default()
    });
    fonts
        .font_data
        .insert("UI".into(), std::sync::Arc::new(data));
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "UI".into());
    fonts
}

/// One rendering configuration.
#[derive(Clone, Copy)]
struct Cfg {
    smoothing: TextSmoothing,
    subpixel: SubpixelMode,
    theme: egui::Theme,
    /// Physical pixels per point. 1.5 is Windows' 150% scaling.
    ppp: f32,
    /// `(background, text)`; `None` uses the theme's page and body-text colours.
    colors: Option<(Color32, Color32)>,
    /// Overrides the app's grayscale coverage curve.
    transfer: Option<egui::epaint::FontColorTransferFunction>,
    /// Platform text parameters; `None` uses what the app currently holds.
    params: Option<tm_platform::text_rendering::Params>,
    /// Segoe UI Variable Text's `wght 400, opsz 10.5` instance (the app's Windows
    /// coordinates); `false` renders the face's default instance, as the app does for a
    /// Fontconfig-selected Linux face.
    segoe_text_coords: bool,
}

impl Cfg {
    fn new(smoothing: TextSmoothing, subpixel: SubpixelMode) -> Self {
        Self {
            smoothing,
            subpixel,
            theme: egui::Theme::Dark,
            ppp: 1.0,
            colors: None,
            transfer: None,
            params: None,
            segoe_text_coords: true,
        }
    }
    #[cfg(target_os = "linux")]
    fn platform(mut self, params: tm_platform::text_rendering::Params) -> Self {
        self.params = Some(params);
        self.segoe_text_coords = false;
        self
    }
    fn colors(mut self, background: Color32, text: Color32) -> Self {
        self.colors = Some((background, text));
        self
    }
    fn transfer(mut self, transfer: egui::epaint::FontColorTransferFunction) -> Self {
        self.transfer = Some(transfer);
        self
    }
    fn theme(mut self, theme: egui::Theme) -> Self {
        self.theme = theme;
        self
    }
    fn ppp(mut self, ppp: f32) -> Self {
        self.ppp = ppp;
        self
    }
}

/// A rendered string and where it was laid out, in physical pixels.
struct Rendered {
    pixels: Vec<u32>,
    /// One advance per character, kerning included.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    advances: Vec<f32>,
    /// Where the first glyph starts, and the baseline.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    origin: (f32, f32),
}

fn render(bytes: &[u8], smoothing: TextSmoothing, subpixel: SubpixelMode) -> Vec<u32> {
    render_cfg(bytes, Cfg::new(smoothing, subpixel))
}

fn render_cfg(bytes: &[u8], cfg: Cfg) -> Vec<u32> {
    render_laid_out(bytes, cfg).pixels
}

/// The page and body-text colours of a theme.
fn theme_colors(theme: egui::Theme) -> (Color32, Color32) {
    let palette = match theme {
        egui::Theme::Dark => (0x19, 0xe6),
        egui::Theme::Light => (0xf3, 0x1a),
    };
    (Color32::from_gray(palette.0), Color32::from_gray(palette.1))
}

fn render_laid_out(bytes: &[u8], cfg: Cfg) -> Rendered {
    let Cfg {
        smoothing,
        subpixel,
        theme,
        ppp,
        colors,
        transfer,
        params,
        segoe_text_coords,
    } = cfg;
    let params = params.unwrap_or_else(crate::theme::subpixel_params);
    let coords = if segoe_text_coords {
        VariationCoords::new([(b"wght", 400.0), (b"opsz", 10.5)])
    } else {
        VariationCoords::default()
    };
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(ppp);
    ctx.set_fonts(definitions(bytes, smoothing, &params, coords));
    for t in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(t, |style| {
            let o = &mut style.visuals.text_options;
            // Exactly what the app picks for this profile.
            crate::theme::configure_text_options(o, smoothing, t, subpixel, &params);
            if let Some(transfer) = transfer {
                o.color_transfer_function = transfer;
            }
        });
    }
    ctx.set_theme(match theme {
        egui::Theme::Dark => egui::ThemePreference::Dark,
        egui::Theme::Light => egui::ThemePreference::Light,
    });
    let (bg_color, fg_color) = colors.unwrap_or(theme_colors(theme));

    let mut advances = Vec::new();
    let mut origin = (0.0, 0.0);
    let mut build = |ui: &mut egui::Ui| {
        let galley =
            ui.painter()
                .layout_no_wrap(SAMPLE.to_owned(), FontId::proportional(13.0), fg_color);
        let pos = pos2(6.0, 12.0);
        let row = &galley.rows[0];
        advances = row.glyphs.iter().map(|g| g.advance_width * ppp).collect();
        let baseline = pos + row.pos.to_vec2() + row.glyphs[0].pos.to_vec2();
        origin = ((baseline.x * ppp).round(), (baseline.y * ppp).round());
        ui.painter().galley(pos, galley, fg_color);
    };
    let input = || egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            Pos2::ZERO,
            vec2(W as f32 / ppp, H as f32 / ppp),
        )),
        ..Default::default()
    };

    let mut painter = Painter::new();

    let apply = |painter: &mut Painter, out: &mut egui::FullOutput| {
        for (id, deltas) in &out.textures_delta.set {
            for d in deltas {
                painter.set_texture(*id, d);
            }
        }
        out.textures_delta.clear();
    };

    let mut warm = ctx.run_ui(input(), &mut build);
    apply(&mut painter, &mut warm);
    let mut out = ctx.run_ui(input(), &mut build);
    apply(&mut painter, &mut out);

    // Like `software_integration`: blend with the options the atlas was rasterized with.
    painter.set_text_options(&ctx.fonts(|f| *f.options()));

    let shape_ctx = ShapeContext {
        pixels_per_point: out.pixels_per_point,
        options: ctx.tessellation_options(|o| *o),
        font_tex_size: ctx.fonts(|f| f.font_image_resolution()),
        prepared_discs: ctx.fonts(|f| f.texture_atlas().prepared_discs()),
    };

    let mut buf = vec![0u32; (W * H) as usize];
    let mut target = Target::new(&mut buf, W, H).expect("target");
    Painter::clear(&mut target, bg_color);
    painter.paint_shapes(&mut target, &shape_ctx, out.shapes);
    Rendered {
        pixels: buf,
        advances,
        origin,
    }
}

/// The same string at the same place in the same colours, drawn by Direct2D.
#[cfg(windows)]
fn render_native(
    ours: &Rendered,
    theme: egui::Theme,
    subpixel: SubpixelMode,
    ppp: f32,
) -> Vec<u32> {
    use crate::dwrite_reference::{Antialias, render};
    let (bg, fg) = theme_colors(theme);
    let rgb = |c: Color32| [c.r(), c.g(), c.b()];
    render(
        SAMPLE,
        &ours.advances,
        13.0 * ppp,
        ours.origin,
        (W, H),
        rgb(bg),
        rgb(fg),
        if subpixel.is_off() {
            Antialias::Grayscale
        } else {
            Antialias::ClearType
        },
    )
    .expect("Direct2D reference rendering failed")
}

/// Nearest-neighbour magnification, so individual sub-pixel fringes stay visible.
fn write_zoomed(path: &std::path::Path, buf: &[u32]) {
    let (ow, oh) = (W * ZOOM, H * ZOOM);
    let mut rgba = Vec::with_capacity((ow * oh * 4) as usize);
    for y in 0..oh {
        for x in 0..ow {
            let px = buf[((y / ZOOM) * W + (x / ZOOM)) as usize];
            rgba.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, px as u8, 0xff]);
        }
    }
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).expect("create dir");
    }
    let file = std::fs::File::create(path).expect("create png");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), ow, oh);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .expect("header")
        .write_image_data(&rgba)
        .expect("data");
    eprintln!("wrote {}", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The face, or `None` when this host simply has no UI font.
    ///
    /// An unusable face is a FAILURE, never a skip: a comparison that rendered
    /// nothing reads exactly like one that found no differences between the
    /// profiles, which is the answer these tests exist to give honestly.
    fn font_or_skip() -> Option<Vec<u8>> {
        match ui_font() {
            UiFont::Loaded(bytes) => Some(bytes),
            UiFont::Absent => None,
            UiFont::Unusable(reason) => panic!("the UI font cannot be used: {reason}"),
        }
    }

    /// A clean directory this test owns, matching the repo's temp-file convention
    /// (PID plus a per-test sequence number, removed afterwards).
    fn temp_dir(name: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tm-text-compare-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temp directory this test owns");
        dir
    }

    /// A normal face comes back byte-identical, a bigger one is refused AFTER the
    /// cap and not truncated, and a missing file stays "not installed".
    ///
    /// Regression: the face was read with `std::fs::read`, so whatever sat at the
    /// fixed font path was pulled into memory whole — a replaced multi-gigabyte
    /// file (or a device/FIFO) instead of a comparison. An overrun used to be
    /// indistinguishable from "no font installed", i.e. from a comparison that
    /// rendered nothing.
    #[test]
    fn the_font_read_is_capped_and_reports_an_unusable_face() {
        let dir = temp_dir("capped");
        let path = dir.join("face.ttf");
        std::fs::write(&path, b"a real face").expect("write the fixture");
        let path = path.to_string_lossy().into_owned();

        // A normal file is unchanged, byte for byte.
        let loaded = read_capped(&path, 1024).expect("a small face is readable");
        assert_eq!(loaded.as_slice(), b"a real face".as_slice());

        // Exactly at the limit still loads; one byte over is an error, not a
        // truncated face that the parser would then reject for the wrong reason.
        assert_eq!(
            read_capped(&path, loaded.len() as u64).expect("at the limit"),
            loaded
        );
        let error = read_capped(&path, loaded.len() as u64 - 1).expect_err("over the limit");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
        assert!(
            error.to_string().contains(path.as_str()),
            "the diagnostic must name the file: {error}"
        );

        // Not installed is its own answer, and the caller treats it as "skip".
        let missing = dir.join("absent.ttf").to_string_lossy().into_owned();
        assert_eq!(
            read_capped(&missing, 1024)
                .expect_err("no such file")
                .kind(),
            std::io::ErrorKind::NotFound
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Write magnified PNGs of every profile and of native text. Off unless `TASKMAN_TEXT_COMPARE` names a
    /// path prefix, so a normal `cargo test` writes nothing.
    #[test]
    fn write_text_smoothing_comparison() {
        let Ok(prefix) = std::env::var("TASKMAN_TEXT_COMPARE") else {
            return;
        };
        let Some(bytes) = font_or_skip() else {
            eprintln!("no system UI font found; skipping");
            return;
        };
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

        for (theme_name, theme) in [("dark", egui::Theme::Dark), ("light", egui::Theme::Light)] {
            for (scale_name, ppp) in [("100", 1.0_f32), ("125", 1.25), ("150", 1.5)] {
                for (aa_name, subpixel) in [("lcd", SubpixelMode::Rgb), ("gray", SubpixelMode::Off)]
                {
                    let write = |name: &str, pixels: &[u32]| {
                        write_zoomed(
                            &base.join(format!(
                                "{prefix}-{theme_name}-{scale_name}-{aa_name}-{name}.png"
                            )),
                            pixels,
                        );
                    };
                    for (name, smoothing) in [
                        ("sharp", TextSmoothing::Sharp),
                        ("standard", TextSmoothing::Standard),
                        ("smooth", TextSmoothing::Smooth),
                    ] {
                        let cfg = Cfg::new(smoothing, subpixel).theme(theme).ppp(ppp);
                        let ours = render_laid_out(&bytes, cfg);
                        write(name, &ours.pixels);
                        #[cfg(windows)]
                        if smoothing == TextSmoothing::Standard {
                            write("native", &render_native(&ours, theme, subpixel, ppp));
                        }
                    }
                }
            }
        }
    }

    /// Under sub-pixel rendering, `Sharp` and `Standard` must produce distinct output
    /// (hinting and weight).
    #[test]
    fn the_profiles_differ_under_subpixel() {
        let Some(bytes) = font_or_skip() else { return };
        let sharp = render(&bytes, TextSmoothing::Sharp, SubpixelMode::Rgb);
        let standard = render(&bytes, TextSmoothing::Standard, SubpixelMode::Rgb);
        assert_ne!(
            sharp, standard,
            "Sharp and Standard rendered identically -- profile settings are not reaching the renderer"
        );
    }

    /// Total light above the background: how "fat" the text is.
    fn ink(buf: &[u32]) -> f64 {
        let bg: u32 = (299 * 0x19 + 587 * 0x19 + 114 * 0x19) / 1000;
        buf.iter()
            .map(|&px| {
                let (r, g, b) = ((px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff);
                let l = (299 * r + 587 * g + 114 * b) / 1000;
                f64::from(l.saturating_sub(bg)) / 255.0
            })
            .sum()
    }

    /// Under sub-pixel rendering, `Sharp` must render *thinner* than `Standard`, or the setting
    /// does nothing. Measured at 100% (1080p) and 150% (4K) scaling.
    #[test]
    fn sharp_renders_thinner_than_standard_under_subpixel() {
        let Some(bytes) = font_or_skip() else { return };
        for ppp in [1.0_f32, 1.5] {
            let at = |sm| {
                ink(&render_cfg(
                    &bytes,
                    Cfg::new(sm, SubpixelMode::Rgb).ppp(ppp),
                ))
            };
            let sharp = at(TextSmoothing::Sharp);
            let standard = at(TextSmoothing::Standard);
            assert!(
                sharp < standard * 0.92,
                "at ppp={ppp}, Sharp ({sharp:.0}) is not meaningfully thinner than Standard ({standard:.0}); the weight/filter control is not reaching the renderer"
            );
            // ...but not so thin that stems start dropping out.
            assert!(
                sharp > standard * 0.6,
                "at ppp={ppp}, Sharp ({sharp:.0}) is far lighter than Standard ({standard:.0}) -- text this faint reads as broken rather than crisp"
            );
        }
    }

    /// Total dark ink below the light background: how "fat" dark-on-light text is.
    fn dark_ink(buf: &[u32]) -> f64 {
        let bg: u32 = (299 * 0xf3 + 587 * 0xf3 + 114 * 0xf3) / 1000;
        buf.iter()
            .map(|&px| {
                let (r, g, b) = ((px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff);
                let l = (299 * r + 587 * g + 114 * b) / 1000;
                f64::from(bg.saturating_sub(l)) / 255.0
            })
            .sum()
    }

    /// The same for dark text, which a lower gamma alone would make heavier.
    #[test]
    fn sharp_renders_thinner_than_standard_under_subpixel_in_light_mode() {
        let Some(bytes) = font_or_skip() else { return };
        for ppp in [1.0_f32, 1.5] {
            let at = |sm| {
                dark_ink(&render_cfg(
                    &bytes,
                    Cfg::new(sm, SubpixelMode::Rgb)
                        .theme(egui::Theme::Light)
                        .ppp(ppp),
                ))
            };
            let sharp = at(TextSmoothing::Sharp);
            let standard = at(TextSmoothing::Standard);
            assert!(
                sharp < standard * 0.94,
                "Light Mode at ppp={ppp}, Sharp ({sharp:.0}) is not thinner than Standard ({standard:.0})"
            );
            assert!(
                sharp > standard * 0.6,
                "Light Mode at ppp={ppp}, Sharp ({sharp:.0}) is far lighter than Standard ({standard:.0})"
            );
        }
    }

    /// Total ink of light text above an arbitrary background colour.
    fn ink_over(buf: &[u32], background: Color32) -> f64 {
        let luma = |r: u32, g: u32, b: u32| (299 * r + 587 * g + 114 * b) / 1000;
        let bg = luma(
            u32::from(background.r()),
            u32::from(background.g()),
            u32::from(background.b()),
        );
        buf.iter()
            .map(|&px| {
                let l = luma((px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff);
                f64::from(l.saturating_sub(bg)) / 255.0
            })
            .sum()
    }

    /// RMS difference in levels (0-255) over the pixels where either image has ink.
    #[cfg(windows)]
    fn rms_levels(a: &[u32], b: &[u32], background: Color32) -> f64 {
        let channels = |px: u32| [(px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff].map(f64::from);
        let background = egui_software::pack_rgb(background.r(), background.g(), background.b());
        let (mut sum, mut count) = (0.0, 0);
        for (&a, &b) in a.iter().zip(b) {
            if a == background && b == background {
                continue;
            }
            for (a, b) in channels(a).into_iter().zip(channels(b)) {
                sum += (a - b).powi(2);
                count += 1;
            }
        }
        (sum / f64::from(count.max(1))).sqrt()
    }

    /// Standard text looks like Windows' own, pixel by pixel, and Sharp is about a tenth thinner
    /// (at 175% its hinting makes up for that).
    ///
    /// The reference is DirectWrite with Direct2D ([`crate::dwrite_reference`]): same face, size,
    /// colours and advances, Windows' default parameters. The RMS difference catches wrong glyph
    /// positions, a wrong filter and a wrong blend. Glyphs on whole pixels, as before 2026-12-24,
    /// gave 32-54 here. Ink is the summed contrast to the background, so it is the weight.
    /// Every number is printed, for the documentation to quote.
    #[cfg(windows)]
    #[test]
    fn standard_text_matches_direct2d() {
        let Some(bytes) = font_or_skip() else { return };
        let mut failures = Vec::new();
        for ppp in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                let weight = |buf: &[u32]| match theme {
                    egui::Theme::Dark => ink(buf),
                    egui::Theme::Light => dark_ink(buf),
                };
                for (aa_name, subpixel) in [
                    ("cleartype", SubpixelMode::Rgb),
                    ("grayscale", SubpixelMode::Off),
                ] {
                    for (name, smoothing, max_rms, band) in [
                        ("sharp", TextSmoothing::Sharp, 34.0, 0.84..=1.03),
                        ("standard", TextSmoothing::Standard, 17.0, 0.97..=1.04),
                    ] {
                        let ours = render_laid_out(
                            &bytes,
                            Cfg::new(smoothing, subpixel).theme(theme).ppp(ppp),
                        );
                        let native = render_native(&ours, theme, subpixel, ppp);
                        let rms = rms_levels(&ours.pixels, &native, theme_colors(theme).0);
                        let ratio = weight(&ours.pixels) / weight(&native);
                        let what = format!(
                            "{ppp} {theme:?} {aa_name} {name}: RMS {rms:.1}, ink {ratio:.3}"
                        );
                        eprintln!("direct2d {what}");
                        if rms > max_rms || !band.contains(&ratio) {
                            failures.push(what);
                        }
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "text drifted from native Windows text:\n{}",
            failures.join("\n")
        );
    }

    /// Letters are spaced like DirectWrite spaces them, kerning included, in every text style.
    ///
    /// `standard_text_matches_direct2d` cannot see this: it hands our advances to the reference.
    /// The fonts are the app's own definitions, so a wrong optical size or weight fails too.
    #[cfg(windows)]
    #[test]
    fn letter_spacing_matches_directwrite() {
        if !std::path::Path::new(r"C:\Windows\Fonts\SegUIVar.ttf").exists() {
            return;
        }
        let ctx = egui::Context::default();
        crate::fonts::reapply(&ctx);
        let mut failures = Vec::new();
        for ppp in [1.0_f32, 1.25, 1.5, 2.0] {
            ctx.set_pixels_per_point(ppp);
            for (font, family, weight) in [
                (FontId::proportional(13.0), "Segoe UI Variable Text", 400),
                (
                    crate::theme::font_semibold(13.0),
                    "Segoe UI Variable Text",
                    600,
                ),
                (
                    crate::theme::font_small(11.0),
                    "Segoe UI Variable Small",
                    400,
                ),
                (
                    crate::theme::font_display(28.0),
                    "Segoe UI Variable Display",
                    400,
                ),
            ] {
                // Plain words, kerning pairs, digits and narrow letters.
                for text in [SAMPLE, "AVAST Type To", "1,234.5 MB 11.7%", "illumination"] {
                    let mut ours = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                        let galley = ui.painter().layout_no_wrap(
                            text.to_owned(),
                            font.clone(),
                            Color32::WHITE,
                        );
                        ours = galley.rows[0]
                            .glyphs
                            .iter()
                            .map(|glyph| glyph.advance_width * ppp)
                            .collect();
                    });
                    out.textures_delta.clear();
                    let native = crate::dwrite_reference::natural_advances(
                        text,
                        family,
                        weight,
                        font.size * ppp,
                    )
                    .expect("DirectWrite layout failed");
                    let same = ours.len() == native.len()
                        && ours.iter().zip(&native).all(|(a, b)| (a - b).abs() < 0.01);
                    if !same {
                        failures.push(format!(
                            "{ppp} {family} {weight} {text:?}:\n  ours   {ours:.2?}\n  native {native:.2?}"
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "letter spacing differs from DirectWrite:\n{}",
            failures.join("\n")
        );
    }

    /// Linux: TaskMan's text weight against FreeType + cairo (`pango-view`), the GTK/cairo
    /// text stack, on the Fontconfig-selected `sans-serif` face with the desktop's own
    /// Fontconfig settings (hint style, LCD filter).
    ///
    /// A diagnostic, not a gate: Linux has no single native renderer (Qt and GTK 4 blend
    /// differently from cairo's image surface) and the face differs per desktop. Off unless
    /// `TASKMAN_LINUX_TEXT_REFERENCE=1`; then it fails only when the reference cannot be
    /// rendered, and prints every ratio.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_weight_against_freetype_cairo() {
        use tm_platform::text_rendering::{HintStyleChoice, LcdFilterChoice};
        if std::env::var_os("TASKMAN_LINUX_TEXT_REFERENCE").is_none() {
            return;
        }
        let (path, _index) = tm_platform::fontconfig::match_face("sans-serif")
            .expect("fc-match resolved no sans-serif face");
        let bytes = std::fs::read(&path).expect("read the sans-serif face");
        let desktop = tm_platform::text_rendering::query(None);
        eprintln!("linux reference: face {path}, fontconfig {desktop:?}");
        let hinting = match desktop.hint_style {
            HintStyleChoice::None => "none",
            HintStyleChoice::Slight => "slight",
            HintStyleChoice::Medium => "medium",
            HintStyleChoice::Full | HintStyleChoice::Default => "full",
        };
        let dir = temp_dir("linux-ref");
        for ppp in [1.0_f32, 1.25, 1.5] {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                let (bg, fg) = match theme {
                    egui::Theme::Dark => ("#191919", "#e6e6e6"),
                    egui::Theme::Light => ("#f3f3f3", "#1a1a1a"),
                };
                let measure = |buf: &[u32]| match theme {
                    egui::Theme::Dark => ink(buf),
                    egui::Theme::Light => dark_ink(buf),
                };
                for (aa, subpixel) in [("gray", SubpixelMode::Off), ("subpixel", SubpixelMode::Rgb)]
                {
                    let png = dir.join(format!("{aa}-{theme:?}-{ppp}.png"));
                    let status = std::process::Command::new("/usr/bin/pango-view")
                        .args([
                            "-q",
                            "--font",
                            // 13 px at 96 dpi. The size stays and the DPI scales, as on a
                            // desktop: a face with optical sizes has other shapes at a larger
                            // font size.
                            "sans-serif 9.75",
                            "--dpi",
                            &(96.0 * ppp).to_string(),
                            "--antialias",
                            aa,
                            "--subpixel-order",
                            "rgb",
                            "--hinting",
                            hinting,
                            "--hint-metrics",
                            "off",
                            "--subpixel-positions",
                            "--foreground",
                            fg,
                            "--background",
                            bg,
                            "--margin",
                            "8",
                            "--text",
                            SAMPLE,
                            "--output",
                        ])
                        .arg(&png)
                        .status()
                        .expect("run /usr/bin/pango-view");
                    assert!(status.success(), "pango-view failed: {status}");
                    let native = measure(&decode_png(&png));
                    // KDE's default is RGB with the default LCD filter; the desktop's own
                    // choice when it made one.
                    let mut params = desktop;
                    if !subpixel.is_off() {
                        params.enabled = true;
                        params.bgr = false;
                        if params.lcd_filter == LcdFilterChoice::PlatformDefault {
                            params.lcd_filter = LcdFilterChoice::Default;
                        }
                    }
                    let mut line = format!("linux ink ratio ppp={ppp} {theme:?} {aa}:");
                    for (name, smoothing) in [
                        ("sharp", TextSmoothing::Sharp),
                        ("standard", TextSmoothing::Standard),
                    ] {
                        let ours = measure(&render_cfg(
                            &bytes,
                            Cfg::new(smoothing, subpixel)
                                .theme(theme)
                                .ppp(ppp)
                                .platform(params),
                        ));
                        line += &format!(" {name}={:.3}", ours / native);
                    }
                    eprintln!("{line}");
                }
            }
        }
    }

    /// `0x00RRGGBB` pixels of an 8-bit RGB or RGBA PNG.
    #[cfg(target_os = "linux")]
    fn decode_png(path: &std::path::Path) -> Vec<u32> {
        let file = std::fs::File::open(path).expect("open png");
        let mut reader = png::Decoder::new(std::io::BufReader::new(file))
            .read_info()
            .expect("png header");
        let mut data = vec![0; reader.output_buffer_size().expect("png size")];
        let info = reader.next_frame(&mut data).expect("png frame");
        assert_eq!(info.bit_depth, png::BitDepth::Eight, "8-bit PNG expected");
        let channels = match info.color_type {
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            other => panic!("unexpected PNG colour type {other:?}"),
        };
        data[..info.buffer_size()]
            .chunks(channels)
            .map(|px| (u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]))
            .collect()
    }

    /// Grayscale text whose polarity opposes the theme -- the Light theme's white label on
    /// an accent button -- must keep light-on-dark weight. A curve chosen by theme would thin
    /// it below raw coverage.
    #[test]
    fn opposite_polarity_grayscale_text_is_not_thinned() {
        let Some(bytes) = font_or_skip() else { return };
        let accent = Color32::from_rgb(0x00, 0x78, 0xd4);
        for ppp in [1.0_f32, 1.5] {
            let cfg = Cfg::new(TextSmoothing::Sharp, SubpixelMode::Off)
                .theme(egui::Theme::Light)
                .ppp(ppp)
                .colors(accent, Color32::WHITE);
            let app = ink_over(&render_cfg(&bytes, cfg), accent);
            let linear = ink_over(
                &render_cfg(
                    &bytes,
                    cfg.transfer(egui::epaint::FontColorTransferFunction::Off),
                ),
                accent,
            );
            assert!(
                app > linear * 1.02,
                "ppp={ppp}: white-on-accent ink {app:.0} is not above linear coverage \
                 {linear:.0}; light text is being thinned like dark text"
            );
        }
    }

    /// Under grayscale fallback (`SubpixelMode::Off` — Linux `rgba=none`, RDP, portrait
    /// monitors, or unsupported GPUs), `Sharp` must stay thinner than `Standard` in both
    /// Dark and Light modes without dropping stems.
    #[test]
    fn sharp_renders_thinner_than_standard_under_grayscale() {
        let Some(bytes) = font_or_skip() else { return };
        for ppp in [1.0_f32, 1.5] {
            let dark_sharp = ink(&render_cfg(
                &bytes,
                Cfg::new(TextSmoothing::Sharp, SubpixelMode::Off).ppp(ppp),
            ));
            let dark_std = ink(&render_cfg(
                &bytes,
                Cfg::new(TextSmoothing::Standard, SubpixelMode::Off).ppp(ppp),
            ));
            assert!(
                dark_sharp < dark_std * 0.98 && dark_sharp > dark_std * 0.65,
                "Grayscale Dark ppp={ppp}: sharp={dark_sharp:.0}, standard={dark_std:.0}"
            );

            let light_sharp = dark_ink(&render_cfg(
                &bytes,
                Cfg::new(TextSmoothing::Sharp, SubpixelMode::Off)
                    .theme(egui::Theme::Light)
                    .ppp(ppp),
            ));
            let light_std = dark_ink(&render_cfg(
                &bytes,
                Cfg::new(TextSmoothing::Standard, SubpixelMode::Off)
                    .theme(egui::Theme::Light)
                    .ppp(ppp),
            ));
            assert!(
                light_sharp < light_std * 0.98 && light_sharp > light_std * 0.65,
                "Grayscale Light ppp={ppp}: sharp={light_sharp:.0}, standard={light_std:.0}"
            );
        }
    }
}
