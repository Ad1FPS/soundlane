//! Perceptual volume taper for per-application session volumes.
//!
//! Windows session volumes are linear amplitude scalars. Mapping the level
//! cubically makes equal UI steps feel even: level `0.5` becomes scalar
//! `0.125`, level `0.8` becomes scalar `0.512`.

/// Converts a perceptual level in `0.0..=1.0` to a Windows session scalar.
///
/// The curve is `level^3`. Out-of-range values are clamped, and `NaN` becomes
/// `0.0`.
pub fn level_to_scalar(level: f32) -> f32 {
    if level.is_nan() {
        0.0
    } else {
        level.clamp(0.0, 1.0).powi(3)
    }
}

/// Converts a Windows session scalar in `0.0..=1.0` back to a perceptual level.
///
/// This is the inverse of [`level_to_scalar`]. Out-of-range values are
/// clamped, and `NaN` becomes `0.0`.
pub fn scalar_to_level(scalar: f32) -> f32 {
    if scalar.is_nan() {
        0.0
    } else {
        scalar.clamp(0.0, 1.0).cbrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPSILON: f32 = 1e-5;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= EPSILON,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn endpoints_map_exactly() {
        assert_eq!(level_to_scalar(0.0), 0.0);
        assert_eq!(level_to_scalar(1.0), 1.0);
        assert_eq!(scalar_to_level(0.0), 0.0);
        assert_eq!(scalar_to_level(1.0), 1.0);
    }

    #[test]
    fn half_level_is_an_eighth_scalar() {
        assert_close(level_to_scalar(0.5), 0.125);
    }

    #[test]
    fn measured_reference_points_match() {
        assert_close(level_to_scalar(0.8), 0.512);
        assert_close(scalar_to_level(0.512), 0.8);
    }

    #[test]
    fn round_trip_is_stable_for_101_levels() {
        for step in 0..=100 {
            let level = step as f32 / 100.0;
            assert_close(scalar_to_level(level_to_scalar(level)), level);
        }
    }

    #[test]
    fn conversions_are_monotonic() {
        let mut previous_level = 0.0;
        let mut previous_scalar = 0.0;
        for step in 0..=100 {
            let level = step as f32 / 100.0;
            let scalar = level_to_scalar(level);
            assert!(scalar >= previous_scalar);
            previous_scalar = scalar;

            let round_trip = scalar_to_level(scalar);
            assert!(round_trip >= previous_level);
            previous_level = round_trip;
        }
    }

    #[test]
    fn out_of_range_values_clamp() {
        assert_eq!(level_to_scalar(-1.0), 0.0);
        assert_eq!(level_to_scalar(2.0), 1.0);
        assert_eq!(level_to_scalar(f32::NEG_INFINITY), 0.0);
        assert_eq!(level_to_scalar(f32::INFINITY), 1.0);
        assert_eq!(scalar_to_level(-1.0), 0.0);
        assert_eq!(scalar_to_level(2.0), 1.0);
        assert_eq!(scalar_to_level(f32::NEG_INFINITY), 0.0);
        assert_eq!(scalar_to_level(f32::INFINITY), 1.0);
    }

    #[test]
    fn nan_becomes_zero() {
        assert_eq!(level_to_scalar(f32::NAN), 0.0);
        assert_eq!(scalar_to_level(f32::NAN), 0.0);
    }
}
