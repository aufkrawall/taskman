//! CLEARCPU (#21): turn glyph coverage into blend alpha the way `DirectWrite` does.
//!
//! Coverage says how much of a pixel (or of one LCD stripe) a glyph fills. Using it as alpha
//! directly makes light text on a dark surface look thin. `DirectWrite` corrects the alpha for
//! that, and the correction depends only on the *text* colour, never on what is behind it. A GPU
//! can therefore apply it with ordinary blending, without reading the framebuffer.
//!
//! With `alpha = 1` where coverage is 1 and `alpha = 0` where it is 0:
//!
//! ```text
//! k     = contrast * clamp(3 - 4 * luma(text), 0, 1)      # only darker text gets contrast
//! a     = coverage * (k + 1) / (coverage * k + 1)
//! alpha = a + a * (1 - a) * ((g0 * f + g1) * a + (g2 * f + g3))
//! ```
//!
//! `f` is the text colour's own channel for LCD text and its weighted mean for grayscale text.
//! `g0..g3` depend on the gamma. A gamma of 1 makes them zero, so gamma 1 with contrast 0 is
//! plain source-over blending, which is what `FreeType` with cairo draws.
//!
//! The formula and its constants are Microsoft's, from `src/renderer/atlas/dwrite_helpers.cpp`
//! and `dwrite_helpers.hlsl` in <https://github.com/microsoft/terminal>.
//! Copyright (c) Microsoft Corporation, licensed under the MIT license; the terms are those in
//! this repository's `LICENSE-MIT`.

use super::TextOptions;

/// `g0..g3` before normalization, for gamma 1.0, 1.1, ... 2.2.
const GAMMA_RATIOS: [[f32; 4]; 13] = [
    [0.0, 0.0, 0.0, 0.0],
    [0.0166, -0.0807, 0.2227, -0.0751],
    [0.0350, -0.1760, 0.4325, -0.1370],
    [0.0543, -0.2821, 0.6302, -0.1876],
    [0.0739, -0.3963, 0.8167, -0.2287],
    [0.0933, -0.5161, 0.9926, -0.2616],
    [0.1121, -0.6395, 1.1588, -0.2877],
    [0.1300, -0.7649, 1.3159, -0.3080],
    [0.1469, -0.8911, 1.4644, -0.3234],
    [0.1627, -1.0170, 1.6051, -0.3347],
    [0.1773, -1.1420, 1.7385, -0.3426],
    [0.1908, -1.2652, 1.8650, -0.3476],
    [0.2031, -1.3864, 1.9851, -0.3501],
];

/// The coverage-to-alpha correction of one set of [`TextOptions`].
///
/// This is the one definition of the formula. `egui_software` calls it, and the shaders of
/// `egui-wgpu` and `egui_glow` implement the same steps from [`Self::gamma_ratios`],
/// [`Self::contrast`] and [`Self::grayscale_contrast`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphBlend {
    gamma_ratios: [f32; 4],
    contrast: f32,
    grayscale_contrast: f32,
}

impl GlyphBlend {
    /// `gamma` is rounded to one decimal and clamped to `1.0..=2.2`, like `DirectWrite` does.
    ///
    /// The contrasts are clamped to `0.0..=10.0`. A value that is not finite becomes Windows'
    /// default: 1.8, 0.5 and 1.0.
    pub fn new(gamma: f32, contrast: f32, grayscale_contrast: f32) -> Self {
        let or = |value: f32, default: f32| if value.is_finite() { value } else { default };
        let step = (or(gamma, 1.8).clamp(1.0, 2.2) * 10.0).round() as usize;
        let [g0, g1, g2, g3] = GAMMA_RATIOS[(step - 10).min(GAMMA_RATIOS.len() - 1)];
        let odd = 65536.0 / (255.0 * 255.0);
        let even = 256.0 / 255.0;
        Self {
            gamma_ratios: [g0 * odd, g1 * even, g2 * odd, g3 * even],
            contrast: or(contrast, 0.5).clamp(0.0, 10.0),
            grayscale_contrast: or(grayscale_contrast, 1.0).clamp(0.0, 10.0),
        }
    }

    /// `g0..g3` of the formula, for a shader.
    #[inline]
    pub fn gamma_ratios(&self) -> [f32; 4] {
        self.gamma_ratios
    }

    /// Contrast for LCD text.
    #[inline]
    pub fn contrast(&self) -> f32 {
        self.contrast
    }

    /// Contrast for grayscale text.
    #[inline]
    pub fn grayscale_contrast(&self) -> f32 {
        self.grayscale_contrast
    }

    /// Alpha per channel for LCD coverage.
    ///
    /// `text_rgb` is the unmultiplied text colour, gamma-encoded, `0.0..=1.0`.
    #[inline]
    pub fn lcd_alpha(&self, coverage: [f32; 3], text_rgb: [f32; 3]) -> [f32; 3] {
        let k = contrast_for(self.contrast, text_rgb);
        core::array::from_fn(|i| self.correct(coverage[i], k, text_rgb[i]))
    }

    /// Alpha for grayscale coverage.
    ///
    /// `text_rgb` is the unmultiplied text colour, gamma-encoded, `0.0..=1.0`.
    #[inline]
    pub fn grayscale_alpha(&self, coverage: f32, text_rgb: [f32; 3]) -> f32 {
        let k = contrast_for(self.grayscale_contrast, text_rgb);
        let [r, g, b] = text_rgb;
        self.correct(coverage, k, 0.25 * r + 0.5 * g + 0.25 * b)
    }

    #[inline]
    fn correct(&self, coverage: f32, k: f32, f: f32) -> f32 {
        let a = coverage * (k + 1.0) / (coverage * k + 1.0);
        let [g0, g1, g2, g3] = self.gamma_ratios;
        (a + a * (1.0 - a) * ((g0 * f + g1) * a + (g2 * f + g3))).clamp(0.0, 1.0)
    }
}

impl From<&TextOptions> for GlyphBlend {
    fn from(options: &TextOptions) -> Self {
        Self::new(
            options.text_gamma,
            options.text_contrast,
            options.text_grayscale_contrast,
        )
    }
}

/// Light text gets no contrast boost, dark text all of it.
#[inline]
fn contrast_for(contrast: f32, [r, g, b]: [f32; 3]) -> f32 {
    contrast * (3.0 - 4.0 * (0.30 * r + 0.59 * g + 0.11 * b)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::GlyphBlend;

    const WINDOWS: (f32, f32, f32) = (1.8, 0.5, 1.0);

    fn blend((gamma, contrast, grayscale): (f32, f32, f32)) -> GlyphBlend {
        GlyphBlend::new(gamma, contrast, grayscale)
    }

    /// The values Microsoft's source names for the default gamma.
    #[test]
    fn default_gamma_ratios_are_microsofts() {
        let want = [0.148_054_42, -0.894_594_55, 1.475_908, -0.324_668_26];
        for (have, want) in blend(WINDOWS).gamma_ratios().into_iter().zip(want) {
            assert!((have - want).abs() < 1e-5, "{have} != {want}");
        }
    }

    /// Pixels that `Direct2D` drew on Windows 11 with the default parameters, for coverage taken
    /// from `IDWriteGlyphRunAnalysis::CreateAlphaTexture` (Segoe UI Variable Text, 13 px).
    #[test]
    fn pixels_match_direct2d() {
        /// (coverage, pixel) of one channel.
        type Samples = [(u8, u8); 5];
        struct Case {
            page: u8,
            text: [u8; 3],
            channel: usize,
            lcd: Samples,
            gray: Samples,
        }
        let cases = [
            Case {
                page: 0x19,
                text: [0xe6; 3],
                channel: 0,
                lcd: [(5, 32), (35, 74), (72, 115), (150, 173), (225, 213)],
                gray: [(16, 48), (48, 91), (112, 149), (175, 186), (239, 220)],
            },
            Case {
                page: 0xf3,
                text: [0x1a; 3],
                channel: 0,
                lcd: [(5, 238), (35, 213), (72, 188), (150, 132), (225, 60)],
                gray: [(16, 223), (48, 197), (112, 147), (175, 95), (239, 39)],
            },
            Case {
                page: 0x19,
                text: [0x4c, 0xc2, 0xff],
                channel: 0,
                lcd: [(5, 26), (35, 33), (72, 40), (150, 52), (225, 68)],
                gray: [(16, 32), (48, 42), (112, 55), (175, 65), (239, 73)],
            },
        ];
        let blend = blend(WINDOWS);
        for case in cases {
            let text = case.text.map(|c| f32::from(c) / 255.0);
            let lcd = |coverage| blend.lcd_alpha([coverage; 3], text)[case.channel];
            let gray = |coverage| blend.grayscale_alpha(coverage, text);
            let (page, ink) = (f32::from(case.page), f32::from(case.text[case.channel]));
            for (samples, alpha) in [(case.lcd, &lcd as &dyn Fn(f32) -> f32), (case.gray, &gray)] {
                for (coverage, want) in samples {
                    let have = page + (ink - page) * alpha(f32::from(coverage) / 255.0);
                    assert!(
                        (have - f32::from(want)).abs() < 2.5,
                        "text {:?}, coverage {coverage}: {have}, Direct2D draws {want}",
                        case.text
                    );
                }
            }
        }
    }

    #[test]
    fn empty_and_full_coverage_stay_exact() {
        for text in [[0.0; 3], [0.4, 0.1, 0.9], [1.0; 3]] {
            let blend = blend(WINDOWS);
            assert_eq!(blend.lcd_alpha([0.0; 3], text), [0.0; 3]);
            assert_eq!(blend.lcd_alpha([1.0; 3], text), [1.0; 3]);
            assert_eq!(blend.grayscale_alpha(0.0, text), 0.0);
            assert_eq!(blend.grayscale_alpha(1.0, text), 1.0);
        }
    }

    /// More coverage never draws less, or glyph edges show bands.
    #[test]
    fn alpha_rises_with_coverage() {
        for gamma in [1.0, 1.4, 1.8, 2.2] {
            for contrast in [0.0, 0.5, 1.0, 3.0] {
                for text in [[0.0; 3], [0.0, 0.37, 0.72], [0.6; 3], [1.0; 3]] {
                    let blend = GlyphBlend::new(gamma, contrast, contrast);
                    let mut before = ([0.0; 3], 0.0);
                    for c in 1..=255 {
                        let c = c as f32 / 255.0;
                        let now = (
                            blend.lcd_alpha([c; 3], text),
                            blend.grayscale_alpha(c, text),
                        );
                        assert!(
                            now.1 >= before.1 && (0..3).all(|i| now.0[i] >= before.0[i]),
                            "gamma {gamma}, contrast {contrast}, {text:?}: drops at {c}"
                        );
                        before = now;
                    }
                }
            }
        }
    }

    #[test]
    fn gamma_one_without_contrast_is_plain_coverage() {
        let plain = blend((1.0, 0.0, 0.0));
        for c in [0.1, 0.5, 0.9] {
            for text in [[0.0; 3], [1.0; 3]] {
                assert_eq!(plain.lcd_alpha([c; 3], text), [c; 3]);
                assert_eq!(plain.grayscale_alpha(c, text), c);
            }
        }
    }

    #[test]
    fn contrast_only_boosts_darker_text() {
        let (with, without) = (blend((1.8, 1.0, 1.0)), blend((1.8, 0.0, 0.0)));
        assert_eq!(
            with.lcd_alpha([0.5; 3], [1.0; 3]),
            without.lcd_alpha([0.5; 3], [1.0; 3])
        );
        assert!(with.grayscale_alpha(0.5, [0.0; 3]) > without.grayscale_alpha(0.5, [0.0; 3]));
    }

    #[test]
    fn unusable_parameters_become_the_defaults_or_the_nearest_limit() {
        let nan = f32::NAN;
        assert_eq!(blend((nan, nan, nan)), blend(WINDOWS));
        assert_eq!(blend((0.0, -1.0, -1.0)), blend((1.0, 0.0, 0.0)));
        assert_eq!(blend((9.0, 0.5, 1.0)), blend((2.2, 0.5, 1.0)));
    }
}
