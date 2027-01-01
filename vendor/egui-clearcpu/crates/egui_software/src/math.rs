//! Inline rounding helpers without libm calls.
//!
//! Baseline x86-64 has no scalar rounding instruction (`roundss` is SSE4.1), so
//! `f32::round`, `f32::floor` and `f32::ceil` each dispatch to libm. Every hot path in
//! `egui_software` (clip conversion, glyph alignment checks, fast-rect snapping, damage
//! bounds, texture sampling, triangle setup) calls them repeatedly; these helpers match
//! std bit-for-bit on all normal inputs without leaving the current function.

/// `x.round().clamp(0.0, 255.0) as u32`, bit-for-bit, without a libm call.
///
/// For `0 < x < 255` truncation is exact and so is `x - i` (Sterbenz), so comparing the
/// fraction against `0.5` reproduces round-half-away-from-zero exactly. `NaN` and values
/// at or below zero map to `0`, matching `.clamp(0.0, 255.0)`.
#[inline(always)]
pub(crate) fn round_to_u8(x: f32) -> u32 {
    if x >= 255.0 {
        255
    } else if x > 0.0 {
        let i = x as u32;
        i + u32::from(x - i as f32 >= 0.5)
    } else {
        0
    }
}

/// `x.round()` without a libm call (identical except `-0.0` may become `+0.0`).
#[inline(always)]
pub(crate) fn round_exact(x: f32) -> f32 {
    if x.abs() < 8_388_608.0 {
        let t = x as i32 as f32;
        let f = x - t;
        if f >= 0.5 {
            t + 1.0
        } else if f <= -0.5 {
            t - 1.0
        } else {
            t
        }
    } else {
        x.round()
    }
}

/// `x.floor()` without a libm call (identical except `-0.0` may become `+0.0`).
#[inline(always)]
pub(crate) fn floor_exact(x: f32) -> f32 {
    if x.abs() < 8_388_608.0 {
        let t = x as i32 as f32;
        if t > x { t - 1.0 } else { t }
    } else {
        x.floor()
    }
}

/// `x.ceil()` without a libm call (identical except `-0.0` may become `+0.0`).
#[inline(always)]
pub(crate) fn ceil_exact(x: f32) -> f32 {
    if x.abs() < 8_388_608.0 {
        let t = x as i32 as f32;
        if t < x { t + 1.0 } else { t }
    } else {
        x.ceil()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<f32> {
        let mut out = vec![
            0.0,
            -0.0,
            0.25,
            -0.25,
            0.499_999_97,
            -0.499_999_97,
            0.5,
            -0.5,
            0.500_000_06,
            -0.500_000_06,
            1.0,
            -1.0,
            1.5,
            -1.5,
            2.5,
            -2.5,
            254.5,
            255.0,
            255.5,
            8_388_607.0,
            8_388_607.5,
            -8_388_607.5,
            8_388_608.0,
            -8_388_608.0,
            1.0e10,
            -1.0e10,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        for i in -200..=200 {
            out.push(i as f32 * 0.125);
            out.push(i as f32 * 0.1);
        }
        out
    }

    #[test]
    fn rounding_helpers_match_std() {
        for x in samples() {
            if x.is_nan() {
                assert!(round_exact(x).is_nan(), "round_exact(NaN)");
                assert!(floor_exact(x).is_nan(), "floor_exact(NaN)");
                assert!(ceil_exact(x).is_nan(), "ceil_exact(NaN)");
                assert_eq!(round_to_u8(x), 0, "round_to_u8(NaN)");
                continue;
            }
            assert_eq!(round_exact(x), x.round(), "round_exact({x})");
            assert_eq!(floor_exact(x), x.floor(), "floor_exact({x})");
            assert_eq!(ceil_exact(x), x.ceil(), "ceil_exact({x})");
            assert_eq!(
                round_to_u8(x),
                x.round().clamp(0.0, 255.0) as u32,
                "round_to_u8({x})"
            );
        }
    }
}
