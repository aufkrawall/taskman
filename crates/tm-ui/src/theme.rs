//! Theme: Windows-11-Task-Manager palette for dark and light mode plus the
//! blue heat-map gradient used by the table value cells.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use egui::{self, Color32, CornerRadius, FontFamily, FontId, Visuals};
use tm_core::settings::{DEFAULT_ACCENT_COLOR, TextSmoothing};

/// Semibold UI face (`Segoe UI Variable` `wght: 600` on Win11, bold fallback elsewhere).
pub fn font_semibold(size: f32) -> FontId {
    FontId::new(
        size,
        FontFamily::Name(Arc::from(crate::fonts::FAMILY_SEMIBOLD)),
    )
}

/// Display optical-size face for large KPI readouts (`Segoe UI Variable` `opsz: 36` on Win11).
pub fn font_display(size: f32) -> FontId {
    FontId::new(
        size,
        FontFamily::Name(Arc::from(crate::fonts::FAMILY_DISPLAY)),
    )
}

/// Small optical-size face for captions, axis ticks, and sublabels (`opsz: 8` on Win11).
pub fn font_small(size: f32) -> FontId {
    FontId::new(
        size,
        FontFamily::Name(Arc::from(crate::fonts::FAMILY_SMALL)),
    )
}

fn named_family_in(ui: &egui::Ui, name: &'static str, size: f32) -> FontId {
    if matches!(
        ui.style().text_styles.get(&egui::TextStyle::Heading),
        Some(id) if matches!(id.family, FontFamily::Name(_))
    ) {
        FontId::new(size, FontFamily::Name(Arc::from(name)))
    } else {
        FontId::proportional(size)
    }
}

/// Like [`font_semibold`], falling back to `Proportional` in isolated widget
/// tests that run on a bare `egui::Context::default()` without `install_visuals`.
pub fn font_semibold_in(ui: &egui::Ui, size: f32) -> FontId {
    named_family_in(ui, crate::fonts::FAMILY_SEMIBOLD, size)
}

/// Like [`font_display`], with the same bare-context fallback as [`font_semibold_in`].
pub fn font_display_in(ui: &egui::Ui, size: f32) -> FontId {
    named_family_in(ui, crate::fonts::FAMILY_DISPLAY, size)
}

/// Like [`font_small`], with the same bare-context fallback as [`font_semibold_in`].
pub fn font_small_in(ui: &egui::Ui, size: f32) -> FontId {
    named_family_in(ui, crate::fonts::FAMILY_SMALL, size)
}

/// Whether the active renderer can display sub-pixel (`ClearType`) text.
///
/// This is an interlock, not a preference. An atlas rasterized with per-channel coverage
/// is only meaningful to a renderer that blends per channel. The software painter always
/// can; WGPU can only after its device enabled dual-source blending; Glow and unsupported
/// WGPU draw rainbow-tinted text. `main.rs` sets this once the renderer is known.
static SUBPIXEL_CAPABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The platform's text-rendering parameters, refreshed when Windows reports a monitor
/// placement/DPI change.
static SUBPIXEL_PARAMS: std::sync::Mutex<Option<tm_platform::text_rendering::Params>> =
    std::sync::Mutex::new(None);

/// Record that the active renderer blends per channel, and the display's parameters.
pub fn set_subpixel_capable(capable: bool, params: tm_platform::text_rendering::Params) {
    SUBPIXEL_CAPABLE.store(capable, Ordering::Relaxed);
    let _ = set_subpixel_params(params);
}

/// Update the display policy without changing the renderer capability.
///
/// This is used when the window moves to another monitor. The renderer is not recreated:
/// the next frame reads the new parameters from the atlas options and uploads them to the
/// renderer uniform. Returns whether the atlas/options actually need reinstalling.
pub fn set_subpixel_params(params: tm_platform::text_rendering::Params) -> bool {
    let mut current = SUBPIXEL_PARAMS.lock().unwrap_or_else(|e| e.into_inner());
    if *current == Some(params) {
        return false;
    }
    *current = Some(params);
    true
}

/// The sub-pixel mode to rasterize glyphs with, or `Off`.
pub fn subpixel_mode() -> egui::epaint::text::SubpixelMode {
    let params = *SUBPIXEL_PARAMS.lock().unwrap_or_else(|e| e.into_inner());
    resolve_subpixel_mode(
        SUBPIXEL_CAPABLE.load(Ordering::Relaxed),
        env_subpixel(),
        params,
    )
}

fn resolve_subpixel_mode(
    capable: bool,
    forced: Option<bool>,
    params: Option<tm_platform::text_rendering::Params>,
) -> egui::epaint::text::SubpixelMode {
    use egui::epaint::text::SubpixelMode;
    // The override can force off, but can never energize an unsupported renderer or a
    // platform policy whose channel order is unknown.
    if forced == Some(false) || !capable {
        return SubpixelMode::Off;
    }
    match params {
        Some(p) if p.enabled => {
            if p.bgr {
                SubpixelMode::Bgr
            } else {
                SubpixelMode::Rgb
            }
        }
        _ => SubpixelMode::Off,
    }
}

/// The display's text blend parameters, for the software renderer.
pub fn subpixel_params() -> tm_platform::text_rendering::Params {
    (*SUBPIXEL_PARAMS.lock().unwrap_or_else(|e| e.into_inner())).unwrap_or_default()
}

/// `TASKMAN_SUBPIXEL=0` forces sub-pixel text off. `=1` requests the supported policy for
/// A/B comparison, but never overrides a disabled platform policy or renderer capability.
fn env_subpixel() -> Option<bool> {
    static OVERRIDE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| match std::env::var("TASKMAN_SUBPIXEL").ok()?.trim() {
        "0" | "off" | "false" => Some(false),
        "1" | "on" | "true" => Some(true),
        _ => None,
    })
}

/// Active text profile. Process-global like the UI language, because
/// [`install_visuals`] is called from contexts that do not carry settings
/// (startup, per-frame theme re-check).
static SMOOTHING: AtomicU8 = AtomicU8::new(SMOOTHING_AT_START);
const SMOOTHING_AT_START: u8 = 0;

fn smoothing_code(v: TextSmoothing) -> u8 {
    match v {
        TextSmoothing::Sharp => 0,
        TextSmoothing::Standard => 1,
        TextSmoothing::Smooth => 2,
    }
}

/// Publish the user's text profile. Returns true when it changed, so
/// the caller can reinstall visuals; egui rebuilds the glyph atlas by itself
/// once the new text options reach it, so no restart is needed.
pub fn set_text_smoothing(v: TextSmoothing) -> bool {
    SMOOTHING.swap(smoothing_code(v), Ordering::Relaxed) != smoothing_code(v)
}

pub fn text_smoothing() -> TextSmoothing {
    match SMOOTHING.load(Ordering::Relaxed) {
        1 => TextSmoothing::Standard,
        2 => TextSmoothing::Smooth,
        _ => TextSmoothing::Sharp,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub window_bg: Color32,
    pub panel_bg: Color32,
    pub card_bg: Color32,
    pub card_bg_hover: Color32,
    /// Inset surface for a graph cell sitting ON a highlighted card. A
    /// sparkline that keeps `card_bg` while its card is selected or hovered
    /// paints the same colour as the card behind it, so the cell dissolves
    /// into the row exactly when the user is pointing at it.
    pub card_bg_sunken: Color32,
    pub sidebar_bg: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub cpu_graph: Color32,
    pub memory_graph: Color32,
    pub disk_graph: Color32,
    pub network_graph: Color32,
    pub gpu_graph: Color32,
    /// Partner colours for the three charts that overlay two series at once.
    ///
    /// These used to be `gamma_multiply(0.6)` of the resource colour, which is
    /// not a shade at all: it scales the ALPHA along with the components, so
    /// both halves of a pair were the same hue and told apart only by how much
    /// background showed through — and the chart's own area fill then thinned
    /// that further. Each partner is now an opaque colour of its own, chosen
    /// to differ in HUE from its primary, which is what still reads at a
    /// glance on a 160 px tall graph.
    pub cpu_kernel_graph: Color32,
    pub disk_write_graph: Color32,
    pub network_send_graph: Color32,
    pub stroke: Color32,
    pub chart_grid: Color32,
    /// Floor of the heat gradient: the tint EVERY numeric cell carries, even
    /// at zero. Win11 TM has no uncolored value cells, so neither do we.
    pub heat_base: Color32,
    /// Top of the heat gradient (the column's busiest process).
    pub heat_high: Color32,
    /// Thin separators drawn between heat cells inside the blue band.
    pub heat_sep: Color32,
    /// Efficiency-mode leaf.
    pub ok_green: Color32,
    /// Suspended/paused status glyph.
    pub warn_orange: Color32,
    /// Purple text for externally-injected / external modules.
    pub injected_text: Color32,
    /// Subtle purple row background for externally-injected modules.
    pub injected_bg: Color32,
    /// Badge background for influence reason chips.
    pub injected_badge: Color32,
}

pub const DARK: Palette = Palette {
    // Win11 TM dark: content area 0x191919, sidebar/chrome slightly lighter.
    window_bg: Color32::from_rgb(0x19, 0x19, 0x19),
    panel_bg: Color32::from_rgb(0x20, 0x20, 0x20),
    card_bg: Color32::from_rgb(0x2b, 0x2b, 0x2b),
    card_bg_hover: Color32::from_rgb(0x38, 0x38, 0x38),
    card_bg_sunken: Color32::from_rgb(0x1b, 0x1b, 0x1b),
    sidebar_bg: Color32::from_rgb(0x20, 0x20, 0x20),
    text: Color32::from_rgb(0xff, 0xff, 0xff),
    text_dim: Color32::from_rgb(0x9d, 0x9d, 0x9d),
    accent: Color32::from_rgb(0x4c, 0xc2, 0xff),
    accent_text: Color32::from_rgb(0x00, 0x1b, 0x2e),
    cpu_graph: Color32::from_rgb(0x4c, 0xc2, 0xff),
    memory_graph: Color32::from_rgb(0xa9, 0x72, 0xe8),
    disk_graph: Color32::from_rgb(0x6f, 0xc2, 0x68),
    network_graph: Color32::from_rgb(0xdc, 0x72, 0xb8),
    gpu_graph: Color32::from_rgb(0xe0, 0x91, 0x4f),
    // Indigo under the cyan total, gold against the green read, teal against
    // the magenta receive.
    cpu_kernel_graph: Color32::from_rgb(0x3a, 0x63, 0xd9),
    disk_write_graph: Color32::from_rgb(0xe8, 0xa0, 0x20),
    network_send_graph: Color32::from_rgb(0x45, 0xc4, 0xb0),
    stroke: Color32::from_rgb(0x2d, 0x2d, 0x2d),
    chart_grid: Color32::from_rgb(0x37, 0x37, 0x37),
    heat_base: Color32::from_rgb(0x14, 0x27, 0x40),
    heat_high: Color32::from_rgb(0x2e, 0x6f, 0xc4),
    heat_sep: Color32::from_rgb(0x29, 0x32, 0x3f),
    ok_green: Color32::from_rgb(0x6c, 0xcb, 0x6f),
    warn_orange: Color32::from_rgb(0xf2, 0xa2, 0x3c),
    // Same purple family as memory_graph (0xa972e8), tuned for text and
    // row-tint contrast against the dark content background.
    injected_text: Color32::from_rgb(0xc9, 0x9a, 0xf0),
    injected_bg: Color32::from_rgb(0x2a, 0x1e, 0x3d),
    injected_badge: Color32::from_rgb(0x4a, 0x35, 0x6b),
};

pub const LIGHT: Palette = Palette {
    window_bg: Color32::from_rgb(0xf3, 0xf3, 0xf3),
    panel_bg: Color32::from_rgb(0xfb, 0xfb, 0xfb),
    card_bg: Color32::from_rgb(0xff, 0xff, 0xff),
    card_bg_hover: Color32::from_rgb(0xf0, 0xf6, 0xfc),
    card_bg_sunken: Color32::from_rgb(0xed, 0xed, 0xed),
    sidebar_bg: Color32::from_rgb(0xe9, 0xe9, 0xe9),
    text: Color32::from_rgb(0x1a, 0x1a, 0x1a),
    text_dim: Color32::from_rgb(0x5f, 0x5f, 0x5f),
    accent: Color32::from_rgb(0x00, 0x78, 0xd4),
    accent_text: Color32::WHITE,
    cpu_graph: Color32::from_rgb(0x00, 0x78, 0xd4),
    memory_graph: Color32::from_rgb(0x74, 0x4d, 0xa9),
    disk_graph: Color32::from_rgb(0x2f, 0x82, 0x2f),
    network_graph: Color32::from_rgb(0x9b, 0x3f, 0x82),
    gpu_graph: Color32::from_rgb(0xa8, 0x5a, 0x20),
    // Same three hue relationships, re-tuned against a white card: the dark
    // theme's tones would all read as pastel smears on it.
    cpu_kernel_graph: Color32::from_rgb(0x5a, 0x3e, 0xa8),
    disk_write_graph: Color32::from_rgb(0xb0, 0x6a, 0x00),
    network_send_graph: Color32::from_rgb(0x0e, 0x7a, 0x6b),
    stroke: Color32::from_rgb(0xdd, 0xdd, 0xdd),
    chart_grid: Color32::from_rgb(0xe2, 0xe2, 0xe2),
    heat_base: Color32::from_rgb(0xef, 0xf5, 0xfd),
    heat_high: Color32::from_rgb(0x8a, 0xba, 0xea),
    heat_sep: Color32::from_rgb(0xc8, 0xc8, 0xc8),
    ok_green: Color32::from_rgb(0x0f, 0x7b, 0x0f),
    warn_orange: Color32::from_rgb(0xb4, 0x6b, 0x00),
    // Darker purple for readability on the light content background.
    injected_text: Color32::from_rgb(0x6b, 0x3f, 0x9e),
    injected_bg: Color32::from_rgb(0xf0, 0xe8, 0xf7),
    injected_badge: Color32::from_rgb(0xd8, 0xc4, 0xea),
};

/// Inner margin of framed text fields. egui would derive it from the button
/// padding, which makes the filter boxes taller than the rows around them.
pub const FIELD_MARGIN: egui::Margin = egui::Margin::symmetric(4, 2);

/// Active accent palette state. Initialized to `(DARK, LIGHT)` for the
/// built-in blue (`DEFAULT_ACCENT_COLOR`) so tests and startup before
/// `sync_accent_color` use the calibrated default palette without any lock
/// contention or OS queries.
struct AccentState {
    source: ([u8; 3], Option<[u8; 3]>),
    dark: Palette,
    light: Palette,
}

static ACCENT: RwLock<AccentState> = RwLock::new(AccentState {
    source: (DEFAULT_ACCENT_COLOR, None),
    dark: DARK,
    light: LIGHT,
});

/// Monotonic counter bumped whenever [`set_accent_color`] changes the active
/// palette, so [`ensure_visuals`] reinstalls egui visuals on the next frame.
static ACCENT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Publish the active accent color (`base` sRGB, plus optional Windows 11
/// `AccentLight2` for Dark mode). Returns `true` when the palette changed.
pub fn set_accent_color(base: [u8; 3], light2: Option<[u8; 3]>) -> bool {
    let source = (base, light2);
    {
        let current = ACCENT.read().unwrap_or_else(|e| e.into_inner());
        if current.source == source {
            return false;
        }
    }
    let (dark, light) = palettes_for_accent(base, light2);
    let mut guard = ACCENT.write().unwrap_or_else(|e| e.into_inner());
    if guard.source == source {
        return false;
    }
    guard.source = source;
    guard.dark = dark;
    guard.light = light;
    ACCENT_GENERATION.fetch_add(1, Ordering::AcqRel);
    true
}

/// Active palette for an explicit dark/light polarity.
pub fn palette_for(dark: bool) -> Palette {
    let guard = ACCENT.read().unwrap_or_else(|e| e.into_inner());
    if dark { guard.dark } else { guard.light }
}

/// Derive dark and light [`Palette`]s from an arbitrary sRGB accent color.
///
/// Matches Windows 11 Task Manager: the accent drives both UI highlights and
/// the table usage heat-map gradient (`heat_base`..`heat_high`), while keeping
/// text legible (WCAG >= 4.5:1) even for bright hues like yellow or dark hues
/// like navy. The built-in default blue returns the calibrated [`DARK`] and
/// [`LIGHT`] constants verbatim.
pub fn palettes_for_accent(base: [u8; 3], light2: Option<[u8; 3]>) -> (Palette, Palette) {
    const DEFAULT_DARK_LIGHT2: [u8; 3] = [0x4c, 0xc2, 0xff];
    if base == DEFAULT_ACCENT_COLOR && light2.is_none_or(|l| l == DEFAULT_DARK_LIGHT2) {
        return (DARK, LIGHT);
    }

    let (h, s, _) = rgb_to_hsl(base);

    // Dark-mode UI accent: honor Windows' `AccentLight2` when provided and
    // legible on dark cards; otherwise derive a luminous shade of the same hue.
    let dark_accent = if let Some([r, g, b]) = light2 {
        let candidate = Color32::from_rgb(r, g, b);
        if contrast_ratio(candidate, DARK.card_bg) >= 4.5 {
            candidate
        } else {
            let (lh, ls, _) = rgb_to_hsl([r, g, b]);
            hsl_at_luminance(lh, ls.min(0.95), 0.36)
        }
    } else {
        let candidate = Color32::from_rgb(base[0], base[1], base[2]);
        let luma = relative_luminance(candidate);
        if contrast_ratio(candidate, DARK.card_bg) >= 5.5 && luma <= 0.78 {
            candidate
        } else {
            hsl_at_luminance(h, s.min(0.95), 0.38)
        }
    };

    // Light-mode UI accent: keep the chosen color verbatim when it already
    // clears 4.5:1 on white cards (like Windows' default blue, red, purple,
    // green); darken bright hues like yellow so focus rings and icons stay crisp.
    let base_color = Color32::from_rgb(base[0], base[1], base[2]);
    let light_accent = if contrast_ratio(base_color, LIGHT.card_bg) >= 4.5 {
        base_color
    } else {
        hsl_at_luminance(h, s.min(0.95), 0.175)
    };

    let dark_heat_base = hsl_at_luminance(h, (s * 0.55).min(0.60), 0.021);
    let dark_heat_high = hsl_at_luminance(h, (s * 0.72).min(0.72), 0.145);
    let dark_heat_sep = lerp_rgb(Color32::from_rgb(0x36, 0x36, 0x36), dark_heat_base, 0.45);

    let light_heat_base = hsl_at_luminance(h, (s * 0.70).min(0.75), 0.905);
    let light_heat_high = hsl_at_luminance(h, (s * 0.70).min(0.72), 0.47);

    let mut dark = DARK;
    dark.accent = dark_accent;
    dark.accent_text = contrasting_text(dark_accent);
    dark.heat_base = dark_heat_base;
    dark.heat_high = dark_heat_high;
    dark.heat_sep = dark_heat_sep;

    let mut light = LIGHT;
    light.accent = light_accent;
    light.accent_text = contrasting_text(light_accent);
    light.card_bg_hover = lerp_rgb(Color32::WHITE, light_accent, 0.06);
    light.heat_base = light_heat_base;
    light.heat_high = light_heat_high;

    (dark, light)
}

fn contrasting_text(bg: Color32) -> Color32 {
    let dark_ink = Color32::from_rgb(0x11, 0x11, 0x11);
    if contrast_ratio(Color32::WHITE, bg) >= contrast_ratio(dark_ink, bg) {
        Color32::WHITE
    } else {
        dark_ink
    }
}

fn linearize_srgb(channel: u8) -> f32 {
    let s = f32::from(channel) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(c: Color32) -> f32 {
    0.2126 * linearize_srgb(c.r()) + 0.7152 * linearize_srgb(c.g()) + 0.0722 * linearize_srgb(c.b())
}

fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn rgb_to_hsl([r, g, b]: [u8; 3]) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - rf).abs() < 1e-6 {
        ((gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }) * 60.0
    } else if (max - gf).abs() < 1e-6 {
        ((bf - rf) / d + 2.0) * 60.0
    } else {
        ((rf - gf) / d + 4.0) * 60.0
    };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Color32 {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c * 0.5;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(to_u8(r), to_u8(g), to_u8(b))
}

/// Find the HSL lightness `l` for `(h, s)` whose WCAG relative luminance best
/// matches `target`. Luminance is monotonic in `l`, so binary search converges
/// to 8-bit exactness in 16 steps for every hue.
fn hsl_at_luminance(h: f32, s: f32, target: f32) -> Color32 {
    let target = target.clamp(0.0, 1.0);
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    for _ in 0..16 {
        let mid = (lo + hi) * 0.5;
        if relative_luminance(hsl_to_rgb(h, s, mid)) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hsl_to_rgb(h, s, (lo + hi) * 0.5)
}

/// Active palette derived from egui's dark-mode flag.
pub fn palette(ui: &egui::Ui) -> Palette {
    palette_for(ui.visuals().dark_mode)
}

pub fn apply_startup(ctx: &egui::Context) {
    // Follow the OS theme preference by default; user override handled in settings.
    ctx.set_theme(egui::ThemePreference::System);
    install_visuals(ctx);
}

/// Force the glyph atlas to be rebuilt with the current text options.
/// `install_visuals` alone is enough — egui compares the incoming
/// `TextOptions` against the atlas's and recreates it on a difference — but
/// the repaint request makes the change visible immediately instead of at the
/// next unrelated event.
pub fn refresh_text_rendering(ctx: &egui::Context) {
    install_visuals(ctx);
    ctx.request_repaint();
}

/// The text-rendering half of the visuals: exactly what
/// [`apply_text_aa`] derives from the smoothing setting and the display's
/// ClearType parameters.
///
/// Two different values mean the glyph atlas has to be rasterized again, so
/// this — not just the weight setting — is what [`ensure_visuals`] compares.
/// The parameters can change without the dark/light mode or the weight
/// moving: a monitor with its own ClearType calibration, or the startup
/// query landing after the first frame on a slow display stack.
fn text_aa_state(theme: egui::Theme) -> egui::epaint::TextOptions {
    let mut opts = egui::epaint::TextOptions::default();
    apply_text_aa(&mut opts, theme);
    opts
}

/// Re-install custom visuals when the active dark/light mode, accent color,
/// or glyph rendering changed. Cheap enough to call every frame.
pub fn ensure_visuals(ctx: &egui::Context) {
    let state = (
        ctx.style_of(egui::Theme::Dark).visuals.dark_mode,
        ACCENT_GENERATION.load(Ordering::Acquire),
        text_aa_state(egui::Theme::Dark),
        text_aa_state(egui::Theme::Light),
    );
    let applied = ctx.data(|d| {
        d.get_temp::<(
            bool,
            u64,
            egui::epaint::TextOptions,
            egui::epaint::TextOptions,
        )>(egui::Id::unique("tm-visuals-dark"))
    });
    if applied != Some(state) {
        install_visuals(ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("tm-visuals-dark"), state));
    }
}

pub fn install_visuals(ctx: &egui::Context) {
    crate::fonts::ensure_named_families(ctx);
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            if theme == egui::Theme::Dark {
                style.visuals = dark_visuals();
            } else {
                style.visuals = light_visuals();
            }
            apply_text_aa(&mut style.visuals.text_options, theme);
            // Centralized text-style ladder so egui widgets and the
            // hand-painted chrome share one scale, matched to Win11 TM's
            // measured sizes: body/button/table text 13, dialog section
            // headings = tab titles 15.5 (semibold), small 11.0 (small optical
            // size), monospace 12.0 (debug overlay & diagnostic hex values).
            // Without this, egui's defaults (13.0/18.0) leak into every
            // dialog, menu and label next to 13 px chrome.
            style.text_styles = [
                (egui::TextStyle::Small, font_small(11.0)),
                (egui::TextStyle::Body, FontId::proportional(13.0)),
                (egui::TextStyle::Button, FontId::proportional(13.0)),
                (egui::TextStyle::Heading, font_semibold(15.5)),
                (egui::TextStyle::Monospace, FontId::monospace(12.0)),
            ]
            .into();
            style.visuals.window_corner_radius = CornerRadius::same(8);
            style.visuals.menu_corner_radius = CornerRadius::same(8);
            // No grip: it would lie on top of the button in a dialog's lower
            // right corner. Dialogs resize at every edge and corner, and the
            // pointer and the highlighted edge show it.
            style.visuals.resize_corner_size = 0.0;
            // Allow tooltip delay to rely on a single scheduled repaint after
            // `tooltip_delay` rather than calling `request_repaint()` every
            // frame while the pointer moves over a tooltipped widget.
            style.interaction.show_tooltips_only_when_still = false;
            // Menus, dialogs, tooltips and hover highlights appear at once.
            // egui fades each of them in over 0.2 s by default, which delays
            // what the user asked for and repaints on every refresh meanwhile.
            style.animation_time = 0.0;
            // The same for a list that brings the keyboard's row into view.
            style.scroll_animation = egui::style::ScrollAnimation::none();
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 4.0);
            style.spacing.interact_size = egui::vec2(40.0, 18.0);
            // Win11-style scroll bars: a thin idle handle that expands on
            // hover — but with their full lane RESERVED, never painted over
            // the content.
            //
            // `floating` here means "draw like an overlay bar" (thin handle,
            // hover expansion, foreground color). `floating_allocated_width`
            // is what decides whether the bar costs layout space: at 0 the
            // bar sits INSIDE the viewport and covers the last ~14 px of
            // every row, card and dialog it belongs to. Reserving the full
            // bar width (`bar_width` + `bar_outer_margin`) moves it just
            // outside the content rect, so nothing is ever occluded and the
            // handle still animates within its own lane.
            //
            // Do NOT "simplify" this to `floating: false`. egui decides
            // whether a bar is needed against the OUTER rect for floating
            // bars and against the shrunken INNER rect for solid ones — with
            // solid bars, content whose height depends on its width (wrapped
            // labels) can flip the bar on and off every frame.
            style.spacing.scroll = egui::style::ScrollStyle {
                floating: true,
                bar_width: 12.0,
                floating_width: 5.0,
                floating_allocated_width: 14.0,
                bar_inner_margin: 2.0,
                bar_outer_margin: 2.0,
                foreground_color: true,
                // Visible while idle — a scrollbar you can't see is useless.
                dormant_handle_opacity: 0.5,
                dormant_background_opacity: 0.0,
                active_handle_opacity: 0.65,
                active_background_opacity: 0.30,
                interact_handle_opacity: 1.0,
                interact_background_opacity: 0.45,
                // No fade-out gradients at the edges of a scroll area. egui
                // paints a 20 px background-coloured ramp at the top and
                // bottom of anything scrollable, which over a dense table of
                // rows reads as a shadow lying on the list — a second,
                // moving edge next to the header and the window frame. Task
                // Manager's lists have hard edges; so do these.
                fade: egui::style::ScrollFadeStyle {
                    strength: 0.0,
                    ..Default::default()
                },
                // Lists stop at their edge instead of bouncing past it, like
                // Task Manager's.
                kinetic: egui::style::KineticScrollStyle {
                    rubber_band: false,
                    ..Default::default()
                },
                ..Default::default()
            };
        });
    }
}

/// Glyph anti-aliasing, as close to the Windows UI look as egui allows.
///
/// The fork stores per-channel LCD coverage in the atlas's RGB channels. The software
/// painter always consumes it; WGPU does so through a dual-source font-atlas pipeline
/// when the device enabled that feature. Glow and unsupported WGPU adapters remain on the
/// grayscale path, so the renderer interlock above decides whether LCD rasterization is
/// valid at all.
fn apply_text_aa(opts: &mut egui::epaint::TextOptions, theme: egui::Theme) {
    let smoothing = env_smoothing().unwrap_or_else(text_smoothing);
    configure_text_options(opts, smoothing, theme, subpixel_mode(), &subpixel_params());
}

/// Every text option the app derives from a text profile, the theme, the renderer-gated
/// sub-pixel mode and the platform's parameters.
///
/// The one definition, shared with `text_compare` so its measurements are of what the app
/// renders. Only `Sharp` depends on the theme.
pub fn configure_text_options(
    opts: &mut egui::epaint::TextOptions,
    smoothing: TextSmoothing,
    theme: egui::Theme,
    subpixel: egui::epaint::text::SubpixelMode,
    params: &tm_platform::text_rendering::Params,
) {
    use tm_platform::text_rendering::HintStyleChoice;

    opts.subpixel = subpixel;
    opts.cleartype_level = params.cleartype_level;
    opts.lcd_filter = lcd_filter(smoothing, params.lcd_filter);

    // The renderer turns coverage into alpha, for LCD and for grayscale text
    // (`epaint::text::GlyphBlend`).
    opts.color_transfer_function = egui::epaint::FontColorTransferFunction::AtBlend;
    let weight = TextWeight::new(smoothing, theme, params);
    opts.text_gamma = weight.gamma;
    opts.text_contrast = weight.contrast;
    opts.text_grayscale_contrast = weight.grayscale_contrast;

    // Glyphs at quarter pixels, because rounding each one to a whole pixel makes the gaps
    // between letters uneven. Only a Linux desktop that asks for medium or full hinting wants
    // whole pixels: that hinting puts the stems on them.
    opts.subpixel_binning = !matches!(
        params.hint_style,
        HintStyleChoice::Medium | HintStyleChoice::Full
    );
    opts.font_hinting = params.hint_style != HintStyleChoice::None;
    // `max_texture_side` is not set here: `Context::update_fonts_mut` overwrites it on every
    // pass with the renderer's own limit.
}

/// Map platform LCD filter preference and text profile to epaint's 5-tap filter.
pub fn lcd_filter(
    smoothing: TextSmoothing,
    choice: tm_platform::text_rendering::LcdFilterChoice,
) -> egui::epaint::LcdFilter {
    use tm_platform::text_rendering::LcdFilterChoice;
    match (smoothing, choice) {
        // `LIGHT` averages three stripes, like DirectWrite does.
        (TextSmoothing::Sharp | TextSmoothing::Standard, LcdFilterChoice::PlatformDefault)
        | (_, LcdFilterChoice::Light) => egui::epaint::LcdFilter::LIGHT,
        (TextSmoothing::Smooth, LcdFilterChoice::PlatformDefault)
        | (_, LcdFilterChoice::Default) => egui::epaint::LcdFilter::FREETYPE_DEFAULT,
        // fontconfig's legacy filter and epaint's classic ClearType filter have the same
        // role; use the normalized five-tap approximation rather than inventing an
        // unverified FreeType coefficient table.
        (_, LcdFilterChoice::Legacy) => egui::epaint::LcdFilter::CLASSIC,
        (_, LcdFilterChoice::None) => egui::epaint::LcdFilter::NONE,
    }
}

/// The parameters of `epaint::text::GlyphBlend` for a text profile.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TextWeight {
    gamma: f32,
    contrast: f32,
    grayscale_contrast: f32,
}

impl TextWeight {
    /// Factor on the gamma for `Sharp` in the dark theme. Less gamma thins light text, but makes
    /// dark text heavier, so the light theme keeps the platform's gamma.
    const SHARP_DARK_GAMMA: f32 = 0.72;
    /// Taken off both contrasts for `Sharp` in the light theme, which thins dark text.
    const SHARP_LIGHT_CONTRAST: f32 = 0.5;

    /// `Sharp` is about a tenth thinner than native text (`text_compare` measures it). On a
    /// platform that blends plainly (Linux) there is no correction to take away, and `Sharp`
    /// has the same weight as `Standard`.
    fn new(
        smoothing: TextSmoothing,
        theme: egui::Theme,
        params: &tm_platform::text_rendering::Params,
    ) -> Self {
        let native = Self {
            gamma: params.gamma,
            contrast: params.contrast,
            grayscale_contrast: params.grayscale_contrast,
        };
        if smoothing != TextSmoothing::Sharp {
            return native;
        }
        match theme {
            // Without contrast, the few dark texts of this theme keep their weight.
            egui::Theme::Dark => Self {
                gamma: (native.gamma * Self::SHARP_DARK_GAMMA).max(1.0),
                contrast: 0.0,
                grayscale_contrast: 0.0,
            },
            egui::Theme::Light => {
                let less = |contrast: f32| (contrast - Self::SHARP_LIGHT_CONTRAST).max(0.0);
                Self {
                    gamma: native.gamma,
                    contrast: less(native.contrast),
                    grayscale_contrast: less(native.grayscale_contrast),
                }
            }
        }
    }
}

/// `TASKMAN_TEXT_SMOOTHING=sharp|standard|smooth` overrides the setting for
/// A/B comparisons without touching the user's config.
fn env_smoothing() -> Option<TextSmoothing> {
    static OVERRIDE: std::sync::OnceLock<Option<TextSmoothing>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let raw = std::env::var("TASKMAN_TEXT_SMOOTHING").ok()?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "sharp" => Some(TextSmoothing::Sharp),
            "standard" => Some(TextSmoothing::Standard),
            "smooth" => Some(TextSmoothing::Smooth),
            _ => None,
        }
    })
}

pub fn dark_visuals() -> Visuals {
    let pal = palette_for(true);
    let mut v = Visuals::dark();
    v.panel_fill = pal.panel_bg;
    v.extreme_bg_color = pal.window_bg;
    v.faint_bg_color = Color32::from_rgb(0x24, 0x24, 0x24);
    v.window_fill = Color32::from_rgb(0x2b, 0x2b, 0x2b);
    v.selection.bg_fill = pal.accent.gamma_multiply(0.35);
    v.selection.stroke = egui::Stroke::new(1.0, pal.accent);
    // Checkbox/radio/slider backgrounds MUST contrast with the window fill
    // (0x2b2b2b): a same-color fill with no stroke renders the control box
    // invisible until the first hover switches to the `hovered` visuals.
    // Keep `weak_bg_fill` for buttons; give must-fill widgets their own look.
    v.widgets.inactive.bg_fill = Color32::from_rgb(0x37, 0x37, 0x37);
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(0x76, 0x76, 0x76));
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.6, Color32::from_rgb(0xd4, 0xd4, 0xd4));
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x3a, 0x3a, 0x3a);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(0x9a, 0x9a, 0x9a));
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.6, Color32::WHITE);
    v.widgets.active.bg_fill = Color32::from_rgb(0x40, 0x40, 0x40);
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, pal.accent);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.6, Color32::WHITE);
    v.widgets.inactive.weak_bg_fill = Color32::from_gray(60);
    v.widgets.hovered.weak_bg_fill = Color32::from_gray(70);
    v.widgets.active.weak_bg_fill = Color32::from_gray(55);
    set_widget_corners(&mut v);
    v.override_text_color = Some(pal.text);
    v
}

pub fn light_visuals() -> Visuals {
    let pal = palette_for(false);
    let mut v = Visuals::light();
    v.panel_fill = pal.panel_bg;
    v.extreme_bg_color = pal.window_bg;
    v.faint_bg_color = Color32::from_rgb(0xf6, 0xf6, 0xf6);
    v.window_fill = Color32::WHITE;
    v.selection.bg_fill = pal.accent.gamma_multiply(0.30);
    v.selection.stroke = egui::Stroke::new(1.0, pal.accent);
    // Same treatment as dark mode: visible border + fill for must-fill
    // widgets so checkboxes never blend into the dialog background.
    v.widgets.inactive.bg_fill = Color32::WHITE;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(0x8a, 0x8a, 0x8a));
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.6, Color32::from_rgb(0x33, 0x33, 0x33));
    v.widgets.hovered.bg_fill = pal.card_bg_hover;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, pal.accent);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.6, Color32::from_rgb(0x11, 0x11, 0x11));
    v.widgets.active.bg_fill = if pal.accent == LIGHT.accent {
        Color32::from_rgb(0xe2, 0xee, 0xfa)
    } else {
        lerp_rgb(Color32::WHITE, pal.accent, 0.12)
    };
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, pal.accent);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.6, Color32::BLACK);
    set_widget_corners(&mut v);
    v.override_text_color = Some(pal.text);
    v
}

/// Nearly square controls, like the dense tables around them. egui's own
/// defaults are rounder and change between releases.
fn set_widget_corners(v: &mut Visuals) {
    let w = &mut v.widgets;
    for state in [
        &mut w.noninteractive,
        &mut w.inactive,
        &mut w.active,
        &mut w.open,
    ] {
        state.corner_radius = CornerRadius::same(2);
    }
    w.hovered.corner_radius = CornerRadius::same(3);
}

/// Map a normalized per-column intensity `[0..=1]` to the blue heat gradient
/// used by every numeric table cell.
///
/// Two deliberate properties, both taken from Win11 TM:
/// * `t == 0` still returns `heat_base` — an idle process shows a pale blue
///   cell, never an unpainted hole in the band.
/// * The ramp is ease-OUT (`sqrt`), not ease-in. Intensities are normalized
///   against the column MAXIMUM, so with one busy process the entire rest of
///   the column sits near zero; an ease-in curve collapsed all of them onto
///   the base tint and made the heat map look binary.
pub fn heat_blue(pal: &Palette, t: f32) -> Color32 {
    let f = t.clamp(0.0, 1.0).sqrt();
    lerp_rgb(pal.heat_base, pal.heat_high, f)
}

/// A subordinate tone of `color`: mixed `factor` of the way from the card
/// surface towards the full colour, and OPAQUE.
///
/// `Color32::gamma_multiply` looks like it does this but scales the alpha too,
/// so "a quieter shade" came out as "the same colour at 62 % opacity". That
/// darkens on the dark theme and washes out on the light one — and since
/// `widgets::chart` already paints series fills translucent, the two alphas
/// compounded until a subordinate series barely existed. Mixing towards the
/// card keeps the intended quietness in both themes without spending alpha.
pub fn toned(pal: &Palette, color: Color32, factor: f32) -> Color32 {
    lerp_rgb(pal.card_bg, color, factor.clamp(0.0, 1.0))
}

fn lerp_rgb(a: Color32, b: Color32, f: f32) -> Color32 {
    let ch = |a: u8, b: u8| {
        (a as f32 + (b as f32 - a as f32) * f)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

/// Palette for a context (outside of any Ui).
pub fn palette_ctx(ctx: &egui::Context) -> Palette {
    palette_for(matches!(ctx.theme(), egui::Theme::Dark))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subpixel_override_can_force_off_but_never_bypasses_platform_or_renderer_capability() {
        use egui::epaint::text::SubpixelMode;

        let rgb = tm_platform::text_rendering::Params {
            enabled: true,
            ..Default::default()
        };
        let bgr = tm_platform::text_rendering::Params { bgr: true, ..rgb };
        let disabled = tm_platform::text_rendering::Params {
            enabled: false,
            ..rgb
        };

        assert_eq!(
            resolve_subpixel_mode(true, None, Some(bgr)),
            SubpixelMode::Bgr
        );
        assert_eq!(
            resolve_subpixel_mode(true, Some(true), Some(rgb)),
            SubpixelMode::Rgb
        );
        assert_eq!(
            resolve_subpixel_mode(true, Some(false), Some(rgb)),
            SubpixelMode::Off
        );
        assert_eq!(
            resolve_subpixel_mode(false, Some(true), Some(rgb)),
            SubpixelMode::Off
        );
        assert_eq!(
            resolve_subpixel_mode(true, Some(true), Some(disabled)),
            SubpixelMode::Off
        );
    }

    #[test]
    fn fontconfig_lcdfilter_choices_map_to_filter_tables() {
        use tm_platform::text_rendering::LcdFilterChoice;
        // Windows names no filter: `LIGHT` is DirectWrite's own.
        assert_eq!(
            lcd_filter(TextSmoothing::Sharp, LcdFilterChoice::PlatformDefault),
            egui::epaint::LcdFilter::LIGHT
        );
        assert_eq!(
            lcd_filter(TextSmoothing::Standard, LcdFilterChoice::PlatformDefault),
            egui::epaint::LcdFilter::LIGHT
        );
        assert_eq!(
            lcd_filter(TextSmoothing::Smooth, LcdFilterChoice::PlatformDefault),
            egui::epaint::LcdFilter::FREETYPE_DEFAULT
        );
        // Explicit Linux Fontconfig `lcdfilter: default` is respected even under `Sharp`.
        assert_eq!(
            lcd_filter(TextSmoothing::Sharp, LcdFilterChoice::Default),
            egui::epaint::LcdFilter::FREETYPE_DEFAULT
        );
        assert_eq!(
            lcd_filter(TextSmoothing::Standard, LcdFilterChoice::Default),
            egui::epaint::LcdFilter::FREETYPE_DEFAULT
        );
        assert_eq!(
            lcd_filter(TextSmoothing::Smooth, LcdFilterChoice::Default),
            egui::epaint::LcdFilter::FREETYPE_DEFAULT
        );
        assert_eq!(
            lcd_filter(TextSmoothing::Standard, LcdFilterChoice::Light),
            egui::epaint::LcdFilter::LIGHT
        );
        assert_eq!(
            lcd_filter(TextSmoothing::Sharp, LcdFilterChoice::Legacy),
            egui::epaint::LcdFilter::CLASSIC
        );
        assert_eq!(
            lcd_filter(TextSmoothing::Sharp, LcdFilterChoice::None),
            egui::epaint::LcdFilter::NONE
        );
    }

    fn options(
        smoothing: TextSmoothing,
        theme: egui::Theme,
        params: &tm_platform::text_rendering::Params,
    ) -> egui::epaint::TextOptions {
        let mut opts = egui::epaint::TextOptions::default();
        configure_text_options(
            &mut opts,
            smoothing,
            theme,
            egui::epaint::text::SubpixelMode::Rgb,
            params,
        );
        opts
    }

    /// Standard text must look like the platform's: its parameters reach the renderer unchanged.
    #[test]
    fn standard_uses_the_platforms_blend_parameters() {
        let tuned = tm_platform::text_rendering::Params {
            gamma: 2.0,
            contrast: 1.5,
            grayscale_contrast: 0.7,
            ..Default::default()
        };
        for smoothing in [TextSmoothing::Standard, TextSmoothing::Smooth] {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                let opts = options(smoothing, theme, &tuned);
                assert_eq!(
                    (
                        opts.text_gamma,
                        opts.text_contrast,
                        opts.text_grayscale_contrast
                    ),
                    (2.0, 1.5, 0.7)
                );
            }
        }
    }

    /// Until the settings are loaded, the app must draw with the default profile. Otherwise the
    /// first frame builds an atlas that is thrown away.
    #[test]
    fn the_profile_before_the_settings_are_loaded_is_the_default() {
        assert_eq!(smoothing_code(TextSmoothing::default()), SMOOTHING_AT_START);
        assert_eq!(SMOOTHING_AT_START, 0, "`text_smoothing` falls back to it");
    }

    /// Regression: glyphs were rounded to whole pixels, up to a pixel off, in every profile but
    /// Smooth.
    #[test]
    fn glyphs_sit_on_quarter_pixels_unless_full_hinting_was_asked_for() {
        use tm_platform::text_rendering::{HintStyleChoice, Params};
        for smoothing in [
            TextSmoothing::Sharp,
            TextSmoothing::Standard,
            TextSmoothing::Smooth,
        ] {
            for (hint_style, quarter_pixels) in [
                (HintStyleChoice::Default, true),
                (HintStyleChoice::None, true),
                (HintStyleChoice::Slight, true),
                (HintStyleChoice::Medium, false),
                (HintStyleChoice::Full, false),
            ] {
                let params = Params {
                    hint_style,
                    ..Default::default()
                };
                assert_eq!(
                    options(smoothing, egui::Theme::Dark, &params).subpixel_binning,
                    quarter_pixels,
                    "{smoothing:?} {hint_style:?}"
                );
            }
        }
    }

    /// The heat map must have no unpainted floor and must rise smoothly:
    /// an idle process still shows the base tint, and every step up in
    /// intensity is at least as blue as the one below it.
    #[test]
    fn heat_gradient_starts_at_the_base_tint_and_rises_monotonically() {
        for pal in [DARK, LIGHT] {
            assert_eq!(heat_blue(&pal, 0.0), pal.heat_base);
            assert_eq!(heat_blue(&pal, 1.0), pal.heat_high);
            assert_eq!(heat_blue(&pal, -3.0), pal.heat_base, "clamped");
            assert_eq!(heat_blue(&pal, 7.0), pal.heat_high, "clamped");

            let mut previous = heat_blue(&pal, 0.0);
            for step in 1..=20 {
                let next = heat_blue(&pal, step as f32 / 20.0);
                let toward_high = |a: Color32, b: Color32| {
                    // distance to heat_high must never grow
                    let d = |c: Color32| {
                        (c.r() as i32 - pal.heat_high.r() as i32).abs()
                            + (c.g() as i32 - pal.heat_high.g() as i32).abs()
                            + (c.b() as i32 - pal.heat_high.b() as i32).abs()
                    };
                    d(b) <= d(a)
                };
                assert!(toward_high(previous, next), "step {step} regressed");
                previous = next;
            }
        }
    }

    /// Weighted channel distance, the crude stand-in for "tells apart at a
    /// glance" used by the pairing test below.
    fn distance(a: Color32, b: Color32) -> i32 {
        let d = |x: u8, y: u8| (x as i32 - y as i32).abs();
        (2 * d(a.r(), b.r()) + 5 * d(a.g(), b.g()) + d(a.b(), b.b())) / 8
    }

    /// Both halves of an overlaid pair must be OPAQUE and far enough apart to
    /// read as two series.
    ///
    /// Opacity is the part that regressed: the partners were
    /// `gamma_multiply(0.6)` of the primary, and that scales alpha along with
    /// the components — so "the darker one" was really "the same colour, more
    /// background showing through", which `widgets::chart` then painted behind
    /// its own translucent area fill. Disk read/write, network send/receive
    /// and CPU user/kernel all came out as one smear.
    #[test]
    fn paired_series_are_opaque_and_far_apart() {
        for pal in [DARK, LIGHT] {
            for (name, primary, partner) in [
                ("cpu", pal.cpu_graph, pal.cpu_kernel_graph),
                ("disk", pal.disk_graph, pal.disk_write_graph),
                ("network", pal.network_graph, pal.network_send_graph),
            ] {
                assert_eq!(primary.a(), 255, "{name} primary is translucent");
                assert_eq!(partner.a(), 255, "{name} partner is translucent");
                let d = distance(primary, partner);
                assert!(d >= 50, "{name}: {primary:?} vs {partner:?} is only {d}");
                // Each half must also stand clear of the card it is drawn on.
                for c in [primary, partner] {
                    let d = distance(c, pal.card_bg);
                    assert!(d >= 40, "{name}: {c:?} is only {d} off the card");
                }
            }
        }
    }

    /// A subordinate tone stays opaque and moves towards the CARD, not towards
    /// black — the light theme would otherwise make the quiet series the
    /// loudest thing on the page.
    #[test]
    fn a_subordinate_tone_is_opaque_and_sits_between_card_and_colour() {
        for pal in [DARK, LIGHT] {
            let quiet = toned(&pal, pal.memory_graph, 0.62);
            assert_eq!(quiet.a(), 255);
            assert!(distance(quiet, pal.card_bg) < distance(pal.memory_graph, pal.card_bg));
            assert!(distance(quiet, pal.card_bg) >= 30, "faded into the card");
            assert_eq!(toned(&pal, pal.memory_graph, 1.0), pal.memory_graph);
            assert_eq!(toned(&pal, pal.memory_graph, 0.0), pal.card_bg);
        }
    }

    /// A low but non-zero share of the column maximum must be visibly
    /// bluer than an idle cell — the old ease-in curve crushed it back onto
    /// the base tint and made the heat map look binary.
    #[test]
    fn small_intensities_are_visible_above_the_base() {
        for pal in [DARK, LIGHT] {
            let idle = heat_blue(&pal, 0.0);
            let small = heat_blue(&pal, 0.05);
            let delta = (small.r() as i32 - idle.r() as i32).abs()
                + (small.g() as i32 - idle.g() as i32).abs()
                + (small.b() as i32 - idle.b() as i32).abs();
            assert!(delta >= 8, "5% of the column max is invisible: {delta}");
        }
    }

    #[test]
    fn installed_text_styles_and_light_visuals_match_contract() {
        let ctx = egui::Context::default();
        install_visuals(&ctx);
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let style = ctx.style_of(theme);
            assert_eq!(
                style.text_styles[&egui::TextStyle::Monospace],
                FontId::monospace(12.0),
                "TextStyle::Monospace must use the Monospace family"
            );
            assert_eq!(
                style.text_styles[&egui::TextStyle::Heading],
                font_semibold(15.5)
            );
            assert_eq!(style.text_styles[&egui::TextStyle::Small], font_small(11.0));
            // egui changes these defaults between releases; the look must not follow.
            assert_eq!(style.spacing.interact_size, egui::vec2(40.0, 18.0));
            assert_eq!(
                style.visuals.widgets.inactive.corner_radius,
                CornerRadius::same(2)
            );
            assert_eq!(
                style.visuals.widgets.hovered.corner_radius,
                CornerRadius::same(3)
            );
            assert!(!style.spacing.scroll.kinetic.rubber_band);
        }
        assert_eq!(light_visuals().override_text_color, Some(LIGHT.text));
        assert_eq!(dark_visuals().override_text_color, Some(DARK.text));
    }

    /// Sharp thins the text of its theme, and does not thicken text of the other polarity, such
    /// as the light text on a dark toast in the light theme.
    #[test]
    fn sharp_is_thinner_than_standard() {
        use egui::epaint::text::GlyphBlend;
        let windows = tm_platform::text_rendering::Params::default();
        for (theme, own, other) in [
            (
                egui::Theme::Dark,
                [[1.0; 3], [0.8; 3]],
                [[0.1; 3], [0.0; 3]],
            ),
            (
                egui::Theme::Light,
                [[0.1; 3], [0.0; 3]],
                [[1.0; 3], [0.8; 3]],
            ),
        ] {
            let sharp = GlyphBlend::from(&options(TextSmoothing::Sharp, theme, &windows));
            let standard = GlyphBlend::from(&options(TextSmoothing::Standard, theme, &windows));
            // LCD and grayscale alpha, averaged over all coverages: the weight of a glyph's edges.
            let weights = |blend: &GlyphBlend, text: [f32; 3]| {
                let mean = |alpha: &dyn Fn(f32) -> f32| {
                    (1..255).map(|c| alpha(c as f32 / 255.0)).sum::<f32>() / 254.0
                };
                [
                    mean(&|coverage| blend.lcd_alpha([coverage; 3], text)[0]),
                    mean(&|coverage| blend.grayscale_alpha(coverage, text)),
                ]
            };
            for (texts, max) in [(own, 0.95), (other, 1.03)] {
                for text in texts {
                    for (thin, normal) in weights(&sharp, text)
                        .into_iter()
                        .zip(weights(&standard, text))
                    {
                        assert!(
                            thin <= normal * max && thin > normal * 0.75,
                            "{theme:?}, text {text:?}: {thin} against {normal}"
                        );
                    }
                }
            }
        }
    }

    /// Linux blends plainly, in every profile.
    #[test]
    fn plain_blending_stays_plain() {
        let linux = tm_platform::text_rendering::Params {
            gamma: 1.0,
            contrast: 0.0,
            grayscale_contrast: 0.0,
            ..Default::default()
        };
        for smoothing in [
            TextSmoothing::Sharp,
            TextSmoothing::Standard,
            TextSmoothing::Smooth,
        ] {
            let opts = options(smoothing, egui::Theme::Dark, &linux);
            assert_eq!(
                (
                    opts.text_gamma,
                    opts.text_contrast,
                    opts.text_grayscale_contrast
                ),
                (1.0, 0.0, 0.0),
                "{smoothing:?}"
            );
        }
    }

    #[test]
    fn default_blue_accent_preserves_calibrated_palettes_verbatim() {
        assert_eq!(
            palettes_for_accent(DEFAULT_ACCENT_COLOR, None),
            (DARK, LIGHT)
        );
        assert_eq!(
            palettes_for_accent(DEFAULT_ACCENT_COLOR, Some([0x4c, 0xc2, 0xff])),
            (DARK, LIGHT)
        );
    }

    /// Every Windows accent family — including tricky extremes like bright
    /// yellow, dark navy, pure white, pure black, and neutral gray — must yield
    /// high-contrast accents and readable, clearly stepped heat-map cells in
    /// both dark and light mode.
    #[test]
    fn derived_accent_palettes_preserve_contrast_and_heat_separation_across_hues() {
        let samples = [
            ("purple", [0x88, 0x17, 0x98], Some([0xd1, 0x6f, 0xe0])),
            ("red", [0xe8, 0x11, 0x23], Some([0xff, 0x6b, 0x76])),
            ("orange", [0xf7, 0x63, 0x0c], None),
            ("yellow", [0xff, 0xb9, 0x00], None),
            ("green", [0x10, 0x89, 0x3e], None),
            ("teal", [0x00, 0xb2, 0x94], None),
            ("pink", [0xe3, 0x00, 0x8c], None),
            ("navy", [0x00, 0x1a, 0x4d], Some([0x10, 0x18, 0x30])),
            ("gray", [0x60, 0x60, 0x60], None),
            ("white", [0xff, 0xff, 0xff], None),
            ("black", [0x00, 0x00, 0x00], None),
        ];

        for (name, base, light2) in samples {
            let (dark, light) = palettes_for_accent(base, light2);
            for (mode, pal) in [("dark", dark), ("light", light)] {
                assert!(
                    contrast_ratio(pal.accent, pal.card_bg) >= 4.4,
                    "{name}/{mode}: accent {:?} contrast on card {:?} = {:.2}",
                    pal.accent,
                    pal.card_bg,
                    contrast_ratio(pal.accent, pal.card_bg)
                );
                assert!(
                    contrast_ratio(pal.accent_text, pal.accent) >= 4.5,
                    "{name}/{mode}: accent_text contrast = {:.2}",
                    contrast_ratio(pal.accent_text, pal.accent)
                );
                assert!(
                    contrast_ratio(pal.text, pal.heat_base) >= 4.5,
                    "{name}/{mode}: text on heat_base contrast = {:.2}",
                    contrast_ratio(pal.text, pal.heat_base)
                );
                assert!(
                    contrast_ratio(pal.text, pal.heat_high) >= 4.5,
                    "{name}/{mode}: text on heat_high contrast = {:.2}",
                    contrast_ratio(pal.text, pal.heat_high)
                );
                // 5% intensity must still stand out clearly above idle.
                let idle = heat_blue(&pal, 0.0);
                let small = heat_blue(&pal, 0.05);
                let delta = (small.r() as i32 - idle.r() as i32).abs()
                    + (small.g() as i32 - idle.g() as i32).abs()
                    + (small.b() as i32 - idle.b() as i32).abs();
                assert!(
                    delta >= 8,
                    "{name}/{mode}: heat step too faint ({idle:?} -> {small:?}, delta={delta})"
                );
            }
            // Chromatic accents must visibly shift the heat hue away from the
            // hardcoded default blue.
            if matches!(
                name,
                "purple" | "red" | "orange" | "yellow" | "green" | "pink"
            ) {
                assert_ne!(dark.heat_high, DARK.heat_high, "{name}/dark");
                assert_ne!(light.heat_high, LIGHT.heat_high, "{name}/light");
            }
        }
    }
}
