//! Power planning (ADR-0072 section 9): sample size for a minimum detectable effect, or the
//! detectable effect for a sample size, with a Bonferroni-adjusted α for several treatments and an
//! optional CUPED variance reduction (1 − ρ²).

use crate::dist::norm_inv;
use crate::types::{InputError, PowerConfig, PowerMetric, PowerPlan, PowerResult, PowerTarget};

fn bad(message: &str) -> InputError {
    InputError::InvalidPowerConfig {
        message: message.into(),
    }
}

/// Largest unit count accepted; keeps every conversion exact and the calendar arithmetic finite.
const MAX_UNITS: f64 = 1e18;

/// Plan an experiment: units per arm, calendar duration and the detectable relative lift.
///
/// The test is two-sided with `alpha / (k − 1)` for `k` arms (Bonferroni) and
/// `z = Φ⁻¹(1 − α'/2) + Φ⁻¹(power)`. For an [`PowerTarget::Mde`] target the unit count of each
/// treatment `j` is `z²(σ_A²/w_A + σ_B²/w_j)/δ²` and the plan takes the largest, rounding every
/// arm up. For [`PowerTarget::TotalUnits`] arms are rounded down. `mde_relative` is the lift
/// detectable at the resulting `units_per_arm`, for the worst treatment, so a plan always
/// agrees with itself. `duration_days` rounds the eligible traffic needed up to whole weeks, at
/// least one.
///
/// # Errors
///
/// [`InputError::InvalidPowerConfig`] for any invalid value (see the checks in the source), an arm
/// with no units under `TotalUnits`, a duration beyond `u32`, or a non-finite result. Never panics.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)] // floats are range-checked before each cast
pub fn plan(cfg: &PowerConfig) -> PowerResult {
    let k = cfg.weights.len();
    if k < 2 {
        return Err(bad("at least two weights are required"));
    }
    if cfg.weights.iter().any(|w| !w.is_finite() || *w <= 0.0) {
        return Err(bad("weights must be positive and finite"));
    }
    let wsum: f64 = cfg.weights.iter().sum();
    if !wsum.is_finite() {
        return Err(bad("weights overflow"));
    }
    let w: Vec<f64> = cfg.weights.iter().map(|x| x / wsum).collect();
    if !(cfg.alpha > 0.0 && cfg.alpha < 1.0) {
        return Err(bad("alpha must be in (0, 1)"));
    }
    if !(cfg.power > 0.0 && cfg.power < 1.0) {
        return Err(bad("power must be in (0, 1)"));
    }
    let shrink = match cfg.cuped_correlation {
        None => 1.0,
        Some(r) if r.is_finite() && r.abs() < 1.0 => 1.0 - r * r,
        Some(_) => return Err(bad("cuped_correlation must be finite with |rho| < 1")),
    };
    if !(cfg.eligible_units_per_day.is_finite() && cfg.eligible_units_per_day > 0.0) {
        return Err(bad("eligible_units_per_day must be positive and finite"));
    }
    match cfg.metric {
        PowerMetric::Conversion { baseline } => {
            if !(baseline > 0.0 && baseline < 1.0) {
                return Err(bad("baseline must be in (0, 1)"));
            }
        }
        PowerMetric::Continuous { mean, variance } => {
            if !mean.is_finite() || mean == 0.0 {
                return Err(bad("mean must be finite and not zero"));
            }
            if !variance.is_finite() || variance <= 0.0 {
                return Err(bad("variance must be positive and finite"));
            }
        }
    }

    let alpha_adj = cfg.alpha / (k - 1) as f64;
    let z = norm_inv(1.0 - alpha_adj / 2.0) + norm_inv(cfg.power);
    if !z.is_finite() {
        return Err(bad("the critical value is not finite"));
    }

    let units: Vec<u64> = match cfg.target {
        PowerTarget::Mde(m) => {
            if !m.is_finite() || m <= 0.0 {
                return Err(bad("the MDE must be positive and finite"));
            }
            let (sa, sb, delta) = match cfg.metric {
                PowerMetric::Conversion { baseline: p1 } => {
                    let p2 = p1 * (1.0 + m);
                    if p2 >= 1.0 {
                        return Err(bad("baseline × (1 + MDE) must stay below 1"));
                    }
                    (p1 * (1.0 - p1) * shrink, p2 * (1.0 - p2) * shrink, m * p1)
                }
                PowerMetric::Continuous { mean, variance } => {
                    (variance * shrink, variance * shrink, m * mean.abs())
                }
            };
            let n = (1..k)
                .map(|j| z * z * (sa / w[0] + sb / w[j]) / (delta * delta))
                .fold(0.0_f64, f64::max);
            if !n.is_finite() || n * w.iter().copied().fold(0.0, f64::max) > MAX_UNITS {
                return Err(bad("the required sample size is not representable"));
            }
            w.iter().map(|wi| (n * wi).ceil() as u64).collect()
        }
        PowerTarget::TotalUnits(total) => {
            let n = total as f64;
            let units: Vec<u64> = w.iter().map(|wi| (n * wi).floor() as u64).collect();
            if units.contains(&0) {
                return Err(bad("an arm would get no units"));
            }
            units
        }
    };
    if units.contains(&0) {
        return Err(bad("an arm would get no units"));
    }
    let total_units: u64 = units
        .iter()
        .try_fold(0_u64, |a, b| a.checked_add(*b))
        .ok_or_else(|| bad("the total number of units overflows"))?;

    // MDE at the planned counts, worst treatment
    let mut mde = Some(0.0_f64);
    for j in 1..k {
        let (na, nj) = (units[0] as f64, units[j] as f64);
        let one = match cfg.metric {
            PowerMetric::Continuous { mean, variance } => {
                Some(z * (variance * shrink * (1.0 / na + 1.0 / nj)).sqrt() / mean.abs())
            }
            PowerMetric::Conversion { baseline: p1 } => conversion_mde(z, p1, shrink, na, nj),
        };
        mde = match (mde, one) {
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        };
    }
    if mde.is_some_and(|v| !v.is_finite()) {
        return Err(bad("the detectable effect is not finite"));
    }

    let days_needed = (total_units as f64 / cfg.eligible_units_per_day).ceil();
    let weeks = (days_needed / 7.0).ceil().max(1.0);
    let days = weeks * 7.0;
    if !days.is_finite() || days > f64::from(u32::MAX) {
        return Err(bad("the duration overflows"));
    }
    let duration_days = days as u32;
    Ok(PowerPlan {
        units_per_arm: units,
        total_units,
        duration_days,
        mde_relative: mde,
        exceeds_max_duration: duration_days > cfg.max_duration_days,
    })
}

/// The relative lift r solving `z·√((p₁q₁/n_A + p₂q₂/n_B)·shrink) = p₁·r` with `p₂ = p₁(1 + r)`,
/// on (0, 1/p₁ − 1); `None` when the unit counts are too small for any lift to be detectable.
fn conversion_mde(z: f64, p1: f64, shrink: f64, na: f64, nb: f64) -> Option<f64> {
    let g = |r: f64| {
        let p2 = p1 * (1.0 + r);
        z * ((p1 * (1.0 - p1) / na + p2 * (1.0 - p2) / nb) * shrink).sqrt() - p1 * r
    };
    let mut hi = 1.0 / p1 - 1.0;
    let mut lo = 0.0_f64;
    if g(hi) > 0.0 {
        return None;
    }
    // g(lo) > 0 and g(hi) <= 0: bisect to machine precision
    for _ in 0..200 {
        let mid = 0.5 * (lo + hi);
        if mid <= lo || mid >= hi {
            break;
        }
        if g(mid) > 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(0.5 * (lo + hi))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::float_cmp)]
mod tests {
    use super::*;

    fn conv(base: f64, target: PowerTarget, elig: f64) -> PowerConfig {
        PowerConfig::new(PowerMetric::Conversion { baseline: base }, target, elig)
    }
    fn cont(mean: f64, var: f64, target: PowerTarget, elig: f64) -> PowerConfig {
        PowerConfig::new(
            PowerMetric::Continuous {
                mean,
                variance: var,
            },
            target,
            elig,
        )
    }

    #[test]
    fn prd_ab14_example() {
        let p = plan(&conv(0.0407, PowerTarget::Mde(0.13), 690.0)).unwrap();
        assert!(
            p.units_per_arm.iter().all(|n| (23_000..23_500).contains(n)),
            "{:?}",
            p.units_per_arm
        );
        assert_eq!(p.duration_days, 70);
        assert!(p.exceeds_max_duration);
        let p = plan(&conv(0.0407, PowerTarget::TotalUnits(14_400), 690.0)).unwrap();
        let m = p.mde_relative.unwrap();
        assert!((m - 0.24).abs() < 0.01, "{m}");
        assert_eq!(p.units_per_arm, vec![7200, 7200]);
    }

    #[test]
    fn duration_whole_weeks_and_minimum() {
        let p = plan(&cont(10.0, 100.0, PowerTarget::TotalUnits(2000), 1000.0)).unwrap();
        assert_eq!(p.duration_days, 7); // 2 days of traffic -> one week
        let p = plan(&cont(10.0, 100.0, PowerTarget::TotalUnits(7000), 1000.0)).unwrap();
        assert_eq!(p.duration_days, 7);
        let p = plan(&cont(10.0, 100.0, PowerTarget::TotalUnits(7002), 1000.0)).unwrap();
        assert_eq!(p.duration_days, 14);
        let p = plan(&cont(10.0, 100.0, PowerTarget::TotalUnits(42_000), 1000.0)).unwrap();
        assert_eq!(p.duration_days, 42);
        assert!(!p.exceeds_max_duration);
    }

    #[test]
    fn mde_is_computed_at_the_planned_counts() {
        let p = plan(&cont(10.0, 100.0, PowerTarget::TotalUnits(2000), 1000.0)).unwrap();
        assert_eq!(p.units_per_arm, vec![1000, 1000]);
        let m = p.mde_relative.unwrap();
        assert!((m - 0.1253).abs() < 0.0005, "{m}");
    }

    #[test]
    fn mde_round_trips() {
        for cfg in [
            conv(0.05, PowerTarget::Mde(0.10), 2000.0),
            cont(10.0, 100.0, PowerTarget::Mde(0.05), 1000.0),
        ] {
            let m = match cfg.target {
                PowerTarget::Mde(m) => m,
                PowerTarget::TotalUnits(_) => unreachable!(),
            };
            let p = plan(&cfg).unwrap();
            let mut back = cfg.clone();
            back.target = PowerTarget::TotalUnits(p.total_units);
            let q = plan(&back).unwrap();
            let got = q.mde_relative.unwrap();
            assert!(got <= m * (1.0 + 1e-9), "{got} > {m}");
            assert_eq!(q.units_per_arm, p.units_per_arm);
            assert_eq!(Some(got), p.mde_relative);
        }
    }

    #[test]
    fn three_arms_use_bonferroni() {
        let two = plan(&conv(0.05, PowerTarget::Mde(0.12), 4000.0)).unwrap();
        let mut c = conv(0.05, PowerTarget::Mde(0.12), 4000.0);
        c.weights = vec![1.0, 1.0, 1.0];
        let three = plan(&c).unwrap();
        assert_eq!(three.units_per_arm.len(), 3);
        assert!(three.units_per_arm[0] > two.units_per_arm[0]);
        // the same z as two arms at alpha / 2
        let mut half = conv(0.05, PowerTarget::Mde(0.12), 4000.0);
        half.alpha = 0.025;
        assert_eq!(
            plan(&half).unwrap().units_per_arm[0],
            three.units_per_arm[0]
        );
    }

    #[test]
    fn cuped_correlation_sign_does_not_matter() {
        let bases = [
            conv(0.05, PowerTarget::Mde(0.10), 2000.0),
            conv(0.05, PowerTarget::TotalUnits(30_000), 2000.0),
            cont(50.0, 900.0, PowerTarget::Mde(0.05), 1200.0),
        ];
        for base in bases {
            for rho in [0.5, 0.3, 0.9] {
                let mut pos = base.clone();
                pos.cuped_correlation = Some(rho);
                let mut neg = base.clone();
                neg.cuped_correlation = Some(-rho);
                assert_eq!(plan(&neg).unwrap(), plan(&pos).unwrap(), "rho {rho}");
            }
        }
    }

    #[test]
    fn cuped_reduces_units_by_one_minus_rho_squared() {
        let base = plan(&cont(50.0, 900.0, PowerTarget::Mde(0.05), 1200.0)).unwrap();
        let mut c = cont(50.0, 900.0, PowerTarget::Mde(0.05), 1200.0);
        c.cuped_correlation = Some(0.5);
        let cu = plan(&c).unwrap();
        let ratio = cu.units_per_arm[0] as f64 / base.units_per_arm[0] as f64;
        assert!((ratio - 0.75).abs() < 1e-3, "{ratio}");
    }

    #[test]
    fn conversion_without_root_is_none() {
        let p = plan(&conv(0.50, PowerTarget::TotalUnits(4), 500.0)).unwrap();
        assert_eq!(p.mde_relative, None);
    }

    #[test]
    fn invalid_configs() {
        let ok = || conv(0.05, PowerTarget::Mde(0.1), 1000.0);
        let mut cases: Vec<PowerConfig> = Vec::new();
        for b in [0.0, 1.0, -0.1, f64::NAN] {
            cases.push(conv(b, PowerTarget::Mde(0.1), 1000.0));
        }
        cases.push(conv(0.5, PowerTarget::Mde(1.0), 1000.0)); // p2 = 1
        for m in [0.0, -0.1, f64::NAN, f64::INFINITY] {
            cases.push(conv(0.05, PowerTarget::Mde(m), 1000.0));
        }
        cases.push(cont(0.0, 1.0, PowerTarget::Mde(0.1), 1000.0));
        cases.push(cont(f64::NAN, 1.0, PowerTarget::Mde(0.1), 1000.0));
        cases.push(cont(1.0, 0.0, PowerTarget::Mde(0.1), 1000.0));
        cases.push(cont(1.0, f64::INFINITY, PowerTarget::Mde(0.1), 1000.0));
        for a in [0.0, 1.0, f64::NAN] {
            let mut c = ok();
            c.alpha = a;
            cases.push(c);
            let mut c = ok();
            c.power = a;
            cases.push(c);
        }
        for w in [
            vec![1.0],
            vec![],
            vec![1.0, 0.0],
            vec![1.0, -1.0],
            vec![1.0, f64::NAN],
        ] {
            let mut c = ok();
            c.weights = w;
            cases.push(c);
        }
        for r in [1.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut c = ok();
            c.cuped_correlation = Some(r);
            cases.push(c);
        }
        for e in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            cases.push(conv(0.05, PowerTarget::Mde(0.1), e));
        }
        cases.push(conv(0.05, PowerTarget::TotalUnits(1), 1000.0)); // arm with 0 units
        cases.push(conv(0.05, PowerTarget::TotalUnits(0), 1000.0));
        // duration overflows u32
        cases.push(conv(0.05, PowerTarget::TotalUnits(u64::MAX / 4), 1e-3));
        // absurd sample size
        cases.push(cont(1.0, 1e300, PowerTarget::Mde(1e-300), 1000.0));
        for (i, c) in cases.iter().enumerate() {
            assert!(
                matches!(plan(c), Err(InputError::InvalidPowerConfig { .. })),
                "case {i}: {c:?} -> {:?}",
                plan(c)
            );
        }
        assert!(plan(&ok()).is_ok());
    }

    #[test]
    fn plan_round_trips_through_json() {
        let p = plan(&conv(0.0407, PowerTarget::Mde(0.13), 690.0)).unwrap();
        let back: PowerPlan = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        let none = plan(&conv(0.50, PowerTarget::TotalUnits(4), 500.0)).unwrap();
        let back: PowerPlan = serde_json::from_str(&serde_json::to_string(&none).unwrap()).unwrap();
        assert_eq!(back, none);
    }
}
