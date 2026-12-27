//! Thin wrappers over `statrs` for the distributions the engine needs. Every function returns
//! NaN instead of panicking when a parameter is invalid.
//!
//! The χ² survival function and `ln_gamma` are used by the SRM and power modules.

use statrs::distribution::{ChiSquared, Continuous, ContinuousCDF, Normal, StudentsT};

/// Standard normal cdf, Φ(x).
pub(crate) fn norm_cdf(x: f64) -> f64 {
    Normal::new(0.0, 1.0).map_or(f64::NAN, |n| n.cdf(x))
}

/// Standard normal quantile, Φ⁻¹(p).
pub(crate) fn norm_inv(p: f64) -> f64 {
    if !(0.0..=1.0).contains(&p) {
        return f64::NAN; // statrs panics outside [0, 1]
    }
    Normal::new(0.0, 1.0).map_or(f64::NAN, |n| n.inverse_cdf(p))
}

/// Student-t cdf at fractional degrees of freedom (used by tests only).
#[cfg(test)]
pub(crate) fn t_cdf(x: f64, dof: f64) -> f64 {
    StudentsT::new(0.0, 1.0, dof).map_or(f64::NAN, |t| t.cdf(x))
}

/// Student-t upper tail, P(T > x), computed directly (not as `1 - cdf`).
pub(crate) fn t_sf(x: f64, dof: f64) -> f64 {
    StudentsT::new(0.0, 1.0, dof).map_or(f64::NAN, |t| t.sf(x))
}

/// Student-t quantile. `statrs`' own inverse is accurate to about 1e-5 at large degrees of
/// freedom, so its answer is refined with Newton steps on the cdf (upper tail through `sf`).
pub(crate) fn t_inv(p: f64, dof: f64) -> f64 {
    let Ok(t) = StudentsT::new(0.0, 1.0, dof) else {
        return f64::NAN;
    };
    if !(0.0..=1.0).contains(&p) {
        return f64::NAN; // statrs panics outside [0, 1]
    }
    let mut x = t.inverse_cdf(p);
    if !x.is_finite() || !(p > 0.0 && p < 1.0) {
        return x;
    }
    let upper_tail = 1.0 - p;
    for _ in 0..20 {
        let diff = if p > 0.5 {
            upper_tail - t.sf(x)
        } else {
            t.cdf(x) - p
        };
        let pdf = t.pdf(x);
        if pdf.is_nan() || pdf <= 0.0 {
            break;
        }
        let step = diff / pdf;
        x -= step;
        if step.abs() <= 1e-15 * x.abs() {
            break;
        }
    }
    x
}

/// ln Γ(x).
pub(crate) fn ln_gamma(x: f64) -> f64 {
    statrs::function::gamma::ln_gamma(x)
}

/// χ² survival function, P(X > x) with `k` degrees of freedom.
pub(crate) fn chi2_sf(x: f64, k: f64) -> f64 {
    ChiSquared::new(k).map_or(f64::NAN, |c| c.sf(x))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_known_values() {
        assert!((norm_cdf(0.0) - 0.5).abs() < 1e-15);
        let d = (norm_cdf(1.959_963_984_540_054) - 0.975).abs();
        assert!(d < 1e-11, "{d:e}");
        assert!((norm_inv(0.975) - 1.959_963_984_540_054).abs() < 1e-9);
        assert!(norm_inv(1.5).is_nan());
    }

    #[test]
    fn student_t_known_values() {
        // t(10) 0.975 quantile is 2.228138851986274.
        assert!((t_inv(0.975, 10.0) - 2.228_138_851_986_274).abs() < 1e-9);
        assert!((t_cdf(0.0, 3.5) - 0.5).abs() < 1e-15);
        assert!((t_sf(2.228_138_851_986_274, 10.0) - 0.025).abs() < 1e-10);
        assert!(t_cdf(1.0, -1.0).is_nan());
        assert!(t_inv(1.5, 10.0).is_nan());
        assert!(t_inv(f64::NAN, 10.0).is_nan());
        assert!(t_sf(1.0, f64::NAN).is_nan());
    }

    #[test]
    fn chi2_and_ln_gamma() {
        // chi2(1) sf(3.841458820694124) = 0.05
        assert!((chi2_sf(3.841_458_820_694_124, 1.0) - 0.05).abs() < 1e-10);
        assert!((ln_gamma(5.0) - 24.0_f64.ln()).abs() < 1e-12);
        assert!(chi2_sf(1.0, 0.0).is_nan());
    }
}
