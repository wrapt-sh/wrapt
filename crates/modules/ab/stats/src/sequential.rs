//! Confidence sequences (ADR-0072 §3): the normal-mixture sequence of Waudby-Smith et al., as
//! GrowthBook's `gbstats` uses it, valid under continuous monitoring.

/// The squared mixture parameter ρ² for a level `alpha` and tuning sample size `n_star`.
pub(crate) fn rho_sq(n_star: u64, alpha: f64) -> f64 {
    let a = -2.0 * alpha.ln();
    #[allow(clippy::cast_precision_loss)]
    let n = n_star as f64;
    (a + (a + 1.0).ln()) / n
}

/// The two-sided (1 − α) confidence sequence around `est` after `t` observations in total.
///
/// `sd` is the standard deviation of one observation, so the standard error of `est` is
/// `sd / sqrt(t)`; `n_star` is the total sample size at which the sequence is tightest. The
/// half-width is `sd · sqrt(2 (tρ² + 1) / (t² ρ²) · ln(sqrt(tρ² + 1) / α))`.
///
/// With `t = 0` the sequence is the whole line, `(-inf, +inf)`. With an invalid parameter (`sd`
/// negative or not finite, `est` not finite, `n_star = 0`, α outside (0, 1)) the result is
/// `(NaN, NaN)`.
#[must_use]
pub fn confidence_sequence(est: f64, sd: f64, t: u64, n_star: u64, alpha: f64) -> (f64, f64) {
    let invalid = !(sd.is_finite() && sd >= 0.0)
        || !est.is_finite()
        || n_star == 0
        || !(alpha > 0.0 && alpha < 1.0);
    if invalid {
        return (f64::NAN, f64::NAN);
    }
    if t == 0 {
        return (f64::NEG_INFINITY, f64::INFINITY);
    }
    #[allow(clippy::cast_precision_loss)]
    let tf = t as f64;
    let r2 = rho_sq(n_star, alpha);
    let u = tf * r2 + 1.0;
    let log_term = 0.5 * u.ln() - alpha.ln();
    let hw = sd * (2.0 * u / (tf * tf * r2) * log_term).sqrt();
    (est - hw, est + hw)
}

/// ln of the mixture likelihood ratio for the always-valid p-value of a test of "effect = 0".
/// `est` is the estimate, `se` its standard error after `t` observations in total.
pub(crate) fn log_e_value(est: f64, se: f64, t: u64, n_star: u64, alpha: f64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let tf = t as f64;
    let r2 = rho_sq(n_star, alpha);
    let u = tf * r2 + 1.0;
    let st2 = est * est * tf / (se * se);
    r2 * st2 / (2.0 * u) - 0.5 * u.ln()
}

/// The always-valid p-value, `min(1, exp(-ln e))`.
pub(crate) fn always_valid_p(est: f64, se: f64, t: u64, n_star: u64, alpha: f64) -> f64 {
    (-log_e_value(est, se, t, n_star, alpha)).exp().min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_a_hand_computed_half_width() {
        // t = n_star = 10000, alpha 0.05, sd 1: half-width 0.030352089903762522 (gbstats).
        let (lo, hi) = confidence_sequence(0.0, 1.0, 10_000, 10_000, 0.05);
        assert!((hi - 0.030_352_089_903_762_522).abs() < 1e-12);
        assert!((lo + hi).abs() < 1e-15);
    }

    #[test]
    fn zero_observations_give_the_whole_line() {
        let (lo, hi) = confidence_sequence(1.0, 2.0, 0, 100, 0.05);
        assert_eq!(lo, f64::NEG_INFINITY);
        assert_eq!(hi, f64::INFINITY);
    }

    #[test]
    fn invalid_parameters_give_nan() {
        for (e, s, n, a) in [
            (0.0, -1.0, 100, 0.05),
            (0.0, f64::NAN, 100, 0.05),
            (0.0, f64::INFINITY, 100, 0.05),
            (f64::NAN, 1.0, 100, 0.05),
            (f64::INFINITY, 1.0, 100, 0.05),
            (0.0, 1.0, 0, 0.05),
            (0.0, 1.0, 100, 0.0),
            (0.0, 1.0, 100, 1.0),
            (0.0, 1.0, 100, f64::NAN),
        ] {
            let (lo, hi) = confidence_sequence(e, s, 50, n, a);
            assert!(lo.is_nan() && hi.is_nan(), "{e} {s} {n} {a}");
        }
    }

    #[test]
    fn zero_sd_collapses_to_the_point() {
        assert_eq!(confidence_sequence(3.0, 0.0, 1000, 1000, 0.05), (3.0, 3.0));
    }

    #[test]
    fn p_value_is_one_at_zero_estimate_and_small_far_away() {
        assert!((always_valid_p(0.0, 1.0, 100, 100, 0.05) - 1.0).abs() < 1e-15);
        assert!(always_valid_p(10.0, 1.0, 100, 100, 0.05) < 1e-10);
        // no overflow for an absurd statistic
        assert!(always_valid_p(1e150, 1.0, 100, 100, 0.05).abs() < 1e-300);
    }
}
