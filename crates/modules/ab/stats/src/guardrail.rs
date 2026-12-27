//! Guardrail status and verdict labels (ADR-0072 section 7).

use crate::types::{Direction, GuardrailStatus, InputError, Verdict};

fn invalid(message: &str) -> InputError {
    InputError::InvalidGuardrail {
        message: message.into(),
    }
}

/// Status of a guardrail metric from the interval of its RELATIVE effect and the tolerated
/// harm `margin` (a positive fraction, e.g. 0.02 for 2%).
///
/// The interval is the sequential confidence sequence in sequential mode, or the fixed-mode
/// `one_sided` pair at the decision-grade snapshot. It is oriented so that negative means harm:
/// `LowerIsBetter` metrics are mirrored. With oriented bounds (L, U):
/// `Breached` when U < −margin (the whole interval is beyond the margin), `AtRisk` when
/// L < −margin (the interval reaches it), otherwise `Pass`. Infinite bounds are allowed.
///
/// # Errors
///
/// [`InputError::InvalidGuardrail`] for NaN bounds, a lower bound above the upper, or a negative
/// or non-finite margin.
pub fn guardrail_status(
    interval: (f64, f64),
    direction: Direction,
    margin: f64,
) -> Result<GuardrailStatus, InputError> {
    let (lo, hi) = interval;
    if lo.is_nan() || hi.is_nan() {
        return Err(invalid("interval bound is NaN"));
    }
    if lo > hi {
        return Err(invalid("interval lower bound exceeds the upper bound"));
    }
    if !margin.is_finite() || margin < 0.0 {
        return Err(invalid("margin must be finite and not negative"));
    }
    let (l, u) = match direction {
        Direction::HigherIsBetter => (lo, hi),
        Direction::LowerIsBetter => (-hi, -lo),
    };
    Ok(if u < -margin {
        GuardrailStatus::Breached
    } else if l < -margin {
        GuardrailStatus::AtRisk
    } else {
        GuardrailStatus::Pass
    })
}

/// The label of a goal metric: `SignificantPositive` when `p_value < alpha` and the estimate is
/// positive, `SignificantNegative` when significant and negative, otherwise `Inconclusive`
/// (also for NaN input).
///
/// This is the raw sign of the effect, as ABT-FR-19's labels. The caller maps it to good or bad
/// with the metric's direction, and for an A/B/n test passes the Holm-adjusted p-value.
#[must_use]
pub fn verdict(estimate: f64, p_value: f64, alpha: f64) -> Verdict {
    if p_value < alpha {
        if estimate > 0.0 {
            return Verdict::SignificantPositive;
        }
        if estimate < 0.0 {
            return Verdict::SignificantNegative;
        }
    }
    Verdict::Inconclusive
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)]
mod tests {
    use super::*;
    use Direction::{HigherIsBetter as Hi, LowerIsBetter as Lo};
    use GuardrailStatus::{AtRisk, Breached, Pass};

    fn s(i: (f64, f64), d: Direction) -> GuardrailStatus {
        guardrail_status(i, d, 0.05).unwrap()
    }

    #[test]
    fn higher_is_better_table() {
        assert_eq!(s((-0.20, -0.10), Hi), Breached);
        assert_eq!(s((-0.20, 0.10), Hi), AtRisk);
        assert_eq!(s((-0.04, 0.10), Hi), Pass);
        assert_eq!(s((0.01, 0.10), Hi), Pass);
    }

    #[test]
    fn lower_is_better_mirrors() {
        assert_eq!(s((0.10, 0.20), Lo), Breached);
        assert_eq!(s((-0.10, 0.20), Lo), AtRisk);
        assert_eq!(s((-0.10, 0.04), Lo), Pass);
        assert_eq!(s((-0.20, -0.10), Lo), Pass);
    }

    #[test]
    fn exact_boundaries() {
        // U = -m is not breached; L = -m passes
        assert_eq!(s((-0.20, -0.05), Hi), AtRisk);
        assert_eq!(s((-0.05, 0.10), Hi), Pass);
        assert_eq!(s((0.05, 0.20), Lo), AtRisk);
        assert_eq!(s((-0.10, 0.05), Lo), Pass);
        // just beyond
        assert_eq!(s((-0.20, -0.050_001), Hi), Breached);
        assert_eq!(s((-0.050_001, 0.1), Hi), AtRisk);
    }

    #[test]
    fn infinite_bounds() {
        assert_eq!(s((f64::NEG_INFINITY, f64::INFINITY), Hi), AtRisk);
        assert_eq!(s((f64::NEG_INFINITY, f64::INFINITY), Lo), AtRisk);
        assert_eq!(s((-0.01, f64::INFINITY), Hi), Pass);
        assert_eq!(s((f64::NEG_INFINITY, -0.5), Hi), Breached);
        assert_eq!(s((-f64::INFINITY, 0.0), Lo), Pass);
    }

    #[test]
    fn zero_margin() {
        assert_eq!(guardrail_status((0.0, 1.0), Hi, 0.0).unwrap(), Pass);
        assert_eq!(guardrail_status((-1.0, 1.0), Hi, 0.0).unwrap(), AtRisk);
    }

    #[test]
    fn invalid_inputs() {
        assert!(guardrail_status((f64::NAN, 0.0), Hi, 0.05).is_err());
        assert!(guardrail_status((0.0, f64::NAN), Hi, 0.05).is_err());
        assert!(guardrail_status((0.1, 0.0), Hi, 0.05).is_err());
        assert!(guardrail_status((0.0, 0.1), Hi, -0.01).is_err());
        assert!(guardrail_status((0.0, 0.1), Hi, f64::NAN).is_err());
        assert!(guardrail_status((0.0, 0.1), Hi, f64::INFINITY).is_err());
    }

    #[test]
    fn verdict_cases() {
        assert_eq!(verdict(0.1, 0.01, 0.05), Verdict::SignificantPositive);
        assert_eq!(verdict(-0.1, 0.01, 0.05), Verdict::SignificantNegative);
        assert_eq!(verdict(0.1, 0.05, 0.05), Verdict::Inconclusive);
        assert_eq!(verdict(0.1, 0.5, 0.05), Verdict::Inconclusive);
        assert_eq!(verdict(0.0, 0.01, 0.05), Verdict::Inconclusive);
        assert_eq!(verdict(f64::NAN, 0.01, 0.05), Verdict::Inconclusive);
        assert_eq!(verdict(0.1, f64::NAN, 0.05), Verdict::Inconclusive);
    }
}
