//! Sample ratio mismatch tests (ADR-0072 section 5): the fixed-sample χ² p-value and the
//! sequential Dirichlet-multinomial Bayes factor of Lindon and Malek.

use crate::dist::{chi2_sf, ln_gamma};
use crate::types::{InputError, SrmDecision, SrmEvidence};

/// Concentration of the Dirichlet prior, centred on the planned weights: `α_j = 10,000·w_j`
/// (the default of `ssrm-test`).
pub const SRM_DIRICHLET_CONCENTRATION: f64 = 10_000.0;

/// Checks shared by both tests. Returns the number of positive weights.
fn validate(observed: &[u64], weights: &[f64]) -> Result<usize, InputError> {
    if observed.len() != weights.len() {
        return Err(InputError::LengthMismatch);
    }
    if observed.len() < 2 {
        return Err(InputError::TooFewArms);
    }
    if weights.iter().any(|w| !w.is_finite() || *w < 0.0) {
        return Err(InputError::InvalidWeight);
    }
    let positive = weights.iter().filter(|w| **w > 0.0).count();
    if positive < 2 {
        return Err(InputError::InvalidWeight);
    }
    Ok(positive)
}

/// Fixed-sample SRM test: the p-value of Pearson's χ² statistic of the observed counts against
/// the counts expected from `weights` (`gbstats.utils.check_srm`).
///
/// Weights need not sum to one. Departure from gbstats: any unit in an arm whose weight is zero
/// gives `0.0`; otherwise zero-weight arms are dropped from the statistic and from the degrees of
/// freedom. `1.0` when there are no units. `NaN` for invalid input (lengths differ, fewer than two
/// arms, a negative or non-finite weight, fewer than two positive weights).
#[must_use]
pub fn srm_chi2(observed: &[u64], weights: &[f64]) -> f64 {
    let Ok(positive) = validate(observed, weights) else {
        return f64::NAN;
    };
    if observed
        .iter()
        .zip(weights)
        .any(|(o, w)| *w == 0.0 && *o > 0)
    {
        return 0.0;
    }
    let total: u64 = observed.iter().sum();
    if total == 0 {
        return 1.0;
    }
    let wsum: f64 = weights.iter().sum();
    let n = total as f64;
    let stat: f64 = observed
        .iter()
        .zip(weights)
        .filter(|(_, w)| **w > 0.0)
        .map(|(o, w)| {
            let e = w / wsum * n;
            let d = *o as f64 - e;
            d * d / e
        })
        .sum();
    chi2_sf(stat, (positive - 1) as f64)
}

/// Sequential SRM test on cumulative counts: the Bayes factor of a Dirichlet-multinomial model
/// centred on the planned weights against the planned weights themselves. The evidence is valid at
/// every look, so it may be recomputed as units arrive. The alert fires at `log BF ≥ ln(1/alpha)`
/// and the always-valid p-value is `min(1, exp(−log BF))`.
///
/// Zero-weight arms without units are dropped; a unit in a zero-weight arm is evidence on its own
/// ([`SrmEvidence::UnitsInZeroWeightArm`], the first such arm).
///
/// # Errors
///
/// [`InputError`] for a length mismatch, fewer than two arms, an invalid weight, fewer than two
/// positive weights, or `alpha` outside (0, 1).
pub fn srm_sequential(observed: &[u64], weights: &[f64], alpha: f64) -> SrmDecision {
    validate(observed, weights)?;
    if !(alpha > 0.0 && alpha < 1.0) {
        return Err(InputError::AlphaOutOfRange);
    }
    if let Some(arm) = observed
        .iter()
        .zip(weights)
        .position(|(o, w)| *w == 0.0 && *o > 0)
    {
        return Ok(SrmEvidence::UnitsInZeroWeightArm { arm });
    }
    let wsum: f64 = weights.iter().sum();
    let total: u64 = observed.iter().sum();
    let c = SRM_DIRICHLET_CONCENTRATION;
    let mut log_bf = ln_gamma(c) - ln_gamma(c + total as f64);
    for (o, w) in observed.iter().zip(weights) {
        if *w > 0.0 {
            let wn = w / wsum;
            let a = c * wn;
            let x = *o as f64;
            log_bf += ln_gamma(a + x) - ln_gamma(a) - x * wn.ln();
        }
    }
    if !log_bf.is_finite() {
        return Err(InputError::NonFinite {
            field: "log_bayes_factor".into(),
        });
    }
    Ok(SrmEvidence::BayesFactor {
        log_bayes_factor: log_bf,
        p_value: (-log_bf).exp().min(1.0),
        alert: log_bf >= (1.0 / alpha).ln(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn chi2_zero_weight_arm_with_units_is_zero() {
        assert_eq!(srm_chi2(&[500, 500, 1], &[0.5, 0.5, 0.0]), 0.0);
    }

    #[test]
    fn chi2_empty_zero_weight_arm_is_dropped() {
        let a = srm_chi2(&[500, 500, 0], &[0.5, 0.5, 0.0]);
        let b = srm_chi2(&[500, 500], &[0.5, 0.5]);
        assert_eq!(a, b);
        assert!((a - 1.0).abs() < 1e-12);
        // degrees of freedom follow the positive arms
        let c = srm_chi2(&[600, 400, 0], &[1.0, 1.0, 0.0]);
        assert_eq!(c, srm_chi2(&[600, 400], &[1.0, 1.0]));
    }

    #[test]
    fn chi2_zero_total_is_one() {
        assert_eq!(srm_chi2(&[0, 0], &[1.0, 1.0]), 1.0);
    }

    #[test]
    fn chi2_invalid_is_nan() {
        assert!(srm_chi2(&[1, 2], &[1.0]).is_nan());
        assert!(srm_chi2(&[1], &[1.0]).is_nan());
        assert!(srm_chi2(&[], &[]).is_nan());
        assert!(srm_chi2(&[1, 2], &[1.0, -1.0]).is_nan());
        assert!(srm_chi2(&[1, 2], &[1.0, f64::NAN]).is_nan());
        assert!(srm_chi2(&[1, 2], &[1.0, f64::INFINITY]).is_nan());
        assert!(srm_chi2(&[1, 2, 3], &[1.0, 0.0, 0.0]).is_nan());
        assert!(srm_chi2(&[0, 0], &[0.0, 0.0]).is_nan());
    }

    fn evidence(obs: &[u64], w: &[f64], alpha: f64) -> SrmEvidence {
        srm_sequential(obs, w, alpha).unwrap()
    }

    #[test]
    fn sequential_proportional_counts_never_alert() {
        for n in [0_u64, 2, 100, 10_000, 1_000_000] {
            let e = evidence(&[n, n], &[1.0, 1.0], 0.001);
            assert!(!e.alert(), "n={n}");
            assert_eq!(e.p_value(), 1.0);
        }
        assert!(!evidence(&[500_000, 300_000, 200_000], &[5.0, 3.0, 2.0], 0.001).alert());
    }

    #[test]
    fn sequential_mild_mismatch_at_a_million_alerts() {
        let e = evidence(&[505_000, 495_000], &[1.0, 1.0], 0.001);
        assert!(e.alert());
    }

    #[test]
    fn sequential_strong_mismatch_is_finite_and_round_trips() {
        let e = evidence(&[550_000, 450_000], &[1.0, 1.0], 0.001);
        let SrmEvidence::BayesFactor {
            log_bayes_factor,
            p_value,
            alert,
        } = e
        else {
            panic!("expected a Bayes factor");
        };
        assert!(
            log_bayes_factor.is_finite() && (log_bayes_factor - 4956.0).abs() < 5.0,
            "{log_bayes_factor}"
        );
        assert!(alert);
        assert!(p_value.is_finite() && (0.0..1e-300).contains(&p_value));
        let json = serde_json::to_string(&e).unwrap();
        let back: SrmEvidence = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn sequential_zero_weight_arm() {
        let e = evidence(&[10, 10, 1, 3], &[1.0, 1.0, 0.0, 0.0], 0.001);
        assert_eq!(e, SrmEvidence::UnitsInZeroWeightArm { arm: 2 });
        assert!(e.alert());
        // an empty zero-weight arm is dropped
        let a = evidence(&[600, 400, 0], &[1.0, 1.0, 0.0], 0.001);
        let b = evidence(&[600, 400], &[1.0, 1.0], 0.001);
        assert_eq!(a, b);
    }

    #[test]
    fn sequential_invalid_inputs() {
        let w = [1.0, 1.0];
        assert_eq!(
            srm_sequential(&[1, 2, 3], &w, 0.001),
            Err(InputError::LengthMismatch)
        );
        assert_eq!(
            srm_sequential(&[1], &[1.0], 0.001),
            Err(InputError::TooFewArms)
        );
        assert_eq!(
            srm_sequential(&[1, 2], &[1.0, -1.0], 0.001),
            Err(InputError::InvalidWeight)
        );
        assert_eq!(
            srm_sequential(&[1, 2], &[1.0, f64::NAN], 0.001),
            Err(InputError::InvalidWeight)
        );
        assert_eq!(
            srm_sequential(&[1, 2, 3], &[1.0, 0.0, 0.0], 0.001),
            Err(InputError::InvalidWeight)
        );
        for a in [0.0, 1.0, -0.1, 1.5, f64::NAN] {
            assert_eq!(
                srm_sequential(&[1, 2], &w, a),
                Err(InputError::AlphaOutOfRange)
            );
        }
    }
}
