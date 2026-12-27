//! Property tests of the engine's invariants (plan DT8, D8).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::float_cmp,
    clippy::cast_precision_loss
)]

use proptest::prelude::*;
use wrapt_ab_stats::{
    AnalysisConfig, AnalysisMode, ArmStats, Effect, Estimate, MetricKind, PowerConfig, PowerMetric,
    PowerTarget, benjamini_hochberg, compare, confidence_sequence, holm, plan, srm_chi2,
    srm_sequential, verdict,
};

/// `a` and `b` agree within a relative tolerance (plus a tiny absolute one for values near 0).
fn close(a: f64, b: f64, rtol: f64) -> bool {
    (a - b).abs() <= rtol * a.abs().max(b.abs()) + 1e-14
}

fn conv_arm(n: u64, c: u64) -> ArmStats {
    ArmStats {
        n,
        sum: c as f64,
        sum_sq: c as f64,
        cov: None,
        ratio: None,
    }
}

/// An arm with `n` units, the given mean and (sample) standard deviation.
fn mean_arm(n: u64, mean: f64, sd: f64) -> ArmStats {
    ArmStats {
        n,
        sum: n as f64 * mean,
        sum_sq: (n - 1) as f64 * sd * sd + n as f64 * mean * mean,
        cov: None,
        ratio: None,
    }
}

fn scaled(a: &ArmStats, c: f64) -> ArmStats {
    ArmStats {
        sum: a.sum * c,
        sum_sq: a.sum_sq * c * c,
        ..a.clone()
    }
}

#[derive(Debug, Clone)]
enum Case {
    Conversion(ArmStats, ArmStats),
    Mean(ArmStats, ArmStats),
}

impl Case {
    fn arms(&self) -> (&ArmStats, &ArmStats) {
        match self {
            Case::Conversion(a, b) | Case::Mean(a, b) => (a, b),
        }
    }

    fn kind(&self) -> MetricKind {
        match self {
            Case::Conversion(..) => MetricKind::Conversion,
            Case::Mean(..) => MetricKind::Mean,
        }
    }
}

fn conversion_arm() -> impl Strategy<Value = ArmStats> {
    (100_u64..5000).prop_flat_map(|n| (Just(n), 10..n).prop_map(|(n, c)| conv_arm(n, c)))
}

fn mean_arm_strategy() -> impl Strategy<Value = ArmStats> {
    (100_u64..5000, 0.5_f64..100.0, 0.5_f64..50.0).prop_map(|(n, m, sd)| mean_arm(n, m, sd))
}

fn case() -> impl Strategy<Value = Case> {
    prop_oneof![
        (conversion_arm(), conversion_arm()).prop_map(|(a, b)| Case::Conversion(a, b)),
        (mean_arm_strategy(), mean_arm_strategy()).prop_map(|(a, b)| Case::Mean(a, b)),
    ]
}

fn config(kind: MetricKind, alpha: f64) -> AnalysisConfig {
    let mut cfg = AnalysisConfig::new(kind);
    cfg.alpha = alpha;
    cfg
}

fn est(a: &ArmStats, b: &ArmStats, cfg: &AnalysisConfig) -> Estimate {
    compare(a, b, cfg).expect("valid input gives an estimate")
}

fn effects(e: &Estimate) -> [&Effect; 2] {
    [&e.absolute, &e.relative]
}

proptest! {
    #[test]
    fn swapping_arms_negates_the_absolute_estimate(c in case(), alpha in 0.001_f64..0.2) {
        let cfg = config(c.kind(), alpha);
        let (a, b) = c.arms();
        let fwd = est(a, b, &cfg);
        let rev = est(b, a, &cfg);
        prop_assert!(close(fwd.absolute.estimate, -rev.absolute.estimate, 1e-9));
        prop_assert!(close(fwd.absolute.se, rev.absolute.se, 1e-9));
    }

    #[test]
    fn intervals_contain_the_estimate_and_one_sided_bounds_lie_inside(
        c in case(),
        alpha in 0.001_f64..0.2,
    ) {
        let cfg = config(c.kind(), alpha);
        let (a, b) = c.arms();
        let e = est(a, b, &cfg);
        for ef in effects(&e) {
            prop_assert!(ef.ci.0 <= ef.estimate && ef.estimate <= ef.ci.1);
            let (lo, hi) = ef.one_sided.expect("fixed mode has one-sided bounds");
            let slack = 1e-12 * ef.se.max(ef.estimate.abs());
            prop_assert!(lo >= ef.ci.0 - slack, "{lo} < {}", ef.ci.0);
            prop_assert!(hi <= ef.ci.1 + slack, "{hi} > {}", ef.ci.1);
            prop_assert!(lo <= ef.estimate && ef.estimate <= hi);
        }
    }

    #[test]
    fn p_values_and_chance_to_beat_control_are_probabilities(
        c in case(),
        alpha in 0.001_f64..0.2,
        sequential in any::<bool>(),
        n_star in 200_u64..200_000,
    ) {
        let mut cfg = config(c.kind(), alpha);
        if sequential {
            cfg.mode = AnalysisMode::Sequential { n_star };
        }
        let (a, b) = c.arms();
        let e = est(a, b, &cfg);
        for ef in effects(&e) {
            prop_assert!((0.0..=1.0).contains(&ef.p_value), "p {}", ef.p_value);
            prop_assert!(
                (0.0..=1.0).contains(&ef.chance_to_beat_control),
                "chance {}",
                ef.chance_to_beat_control
            );
        }
    }

    #[test]
    fn positive_rescaling_of_a_mean_metric(
        a in mean_arm_strategy(),
        b in mean_arm_strategy(),
        scale in 0.001_f64..1000.0,
        alpha in 0.001_f64..0.2,
    ) {
        let cfg = config(MetricKind::Mean, alpha);
        let base = est(&a, &b, &cfg);
        let big = est(&scaled(&a, scale), &scaled(&b, scale), &cfg);
        prop_assert!(close(big.absolute.estimate, base.absolute.estimate * scale, 1e-9));
        prop_assert!(close(big.absolute.se, base.absolute.se * scale, 1e-9));
        prop_assert!(close(big.absolute.p_value, base.absolute.p_value, 1e-9));
        prop_assert!(close(big.relative.estimate, base.relative.estimate, 1e-9));
        prop_assert!(close(big.relative.se, base.relative.se, 1e-9));
        prop_assert!(close(big.relative.p_value, base.relative.p_value, 1e-9));
        for (x, y) in effects(&base).into_iter().zip(effects(&big)) {
            prop_assert_eq!(
                verdict(x.estimate, x.p_value, alpha),
                verdict(y.estimate, y.p_value, alpha)
            );
        }
    }

    #[test]
    fn the_sequential_interval_contains_the_fixed_interval(
        c in case(),
        alpha in 0.001_f64..0.2,
        n_star in 200_u64..200_000,
    ) {
        let fixed_cfg = config(c.kind(), alpha);
        let mut seq_cfg = fixed_cfg;
        seq_cfg.mode = AnalysisMode::Sequential { n_star };
        let (a, b) = c.arms();
        let fixed = est(a, b, &fixed_cfg);
        let seq = est(a, b, &seq_cfg);
        for (f, s) in effects(&fixed).into_iter().zip(effects(&seq)) {
            let slack = 1e-12 * f.se.max(f.estimate.abs());
            prop_assert!(s.ci.0 <= f.ci.0 + slack, "{} > {}", s.ci.0, f.ci.0);
            prop_assert!(s.ci.1 >= f.ci.1 - slack, "{} < {}", s.ci.1, f.ci.1);
        }
    }

    #[test]
    fn confidence_sequence_is_symmetric_about_the_estimate(
        center in -1.0e6_f64..1.0e6,
        sd in 0.0_f64..1.0e3,
        t in 1_u64..10_000_000,
        n_star in 1_u64..10_000_000,
        alpha in 0.0005_f64..0.5,
    ) {
        let (lo, hi) = confidence_sequence(center, sd, t, n_star, alpha);
        prop_assert!(lo <= center && center <= hi);
        let (below, above) = (center - lo, hi - center);
        prop_assert!(close(below, above, 1e-9) || (below - above).abs() <= 1e-9 * center.abs());
    }

    #[test]
    fn srm_on_proportional_counts(
        w in prop::collection::vec(1_u64..10, 2..6),
        k in 1_u64..2000,
    ) {
        let weights: Vec<f64> = w.iter().map(|x| *x as f64).collect();
        let observed: Vec<u64> = w.iter().map(|x| x * k).collect();
        let p = srm_chi2(&observed, &weights);
        prop_assert!((p - 1.0).abs() <= 1e-12, "p {p}");
        let ev = srm_sequential(&observed, &weights, 0.001).unwrap();
        prop_assert!(!ev.alert());
    }

    #[test]
    fn srm_chi2_is_a_probability(
        counts in prop::collection::vec(0_u64..100_000, 2..6),
        w in prop::collection::vec(1_u64..10, 5),
    ) {
        let weights: Vec<f64> = w.iter().take(counts.len()).map(|x| *x as f64).collect();
        let p = srm_chi2(&counts, &weights);
        prop_assert!((0.0..=1.0).contains(&p), "p {p}");
    }

    #[test]
    fn multiple_comparison_corrections(ps in prop::collection::vec(0.0_f64..=1.0, 1..30)) {
        let h = holm(&ps).unwrap();
        let bh = benjamini_hochberg(&ps).unwrap();
        for adjusted in [&h, &bh] {
            prop_assert_eq!(adjusted.len(), ps.len());
            for (p, q) in ps.iter().zip(adjusted) {
                // BH computes m·p/rank, which can land one ulp below p when rank = m
                prop_assert!(*q >= *p - 1e-15 && *q <= 1.0, "{p} -> {q}");
            }
        }
        for (a, b) in h.iter().zip(&bh) {
            prop_assert!(*b <= *a + 1e-12, "BH {b} > Holm {a}");
        }
        // monotone in the sorted order of the inputs
        let mut order: Vec<usize> = (0..ps.len()).collect();
        order.sort_by(|i, j| ps[*i].total_cmp(&ps[*j]));
        for pair in order.windows(2) {
            prop_assert!(h[pair[0]] <= h[pair[1]] + 1e-12);
            prop_assert!(bh[pair[0]] <= bh[pair[1]] + 1e-12);
        }
        // permutation-equivariant: reversing the input reverses the output
        let rev: Vec<f64> = ps.iter().rev().copied().collect();
        for (adjusted, f) in [(&h, holm as fn(&[f64]) -> _), (&bh, benjamini_hochberg)] {
            let r = f(&rev).unwrap();
            for (x, y) in adjusted.iter().rev().zip(&r) {
                prop_assert!((x - y).abs() <= 1e-12, "{x} vs {y}");
            }
        }
    }
}

// ---- plan ----

fn plan_metric() -> impl Strategy<Value = PowerMetric> {
    prop_oneof![
        (0.01_f64..0.5).prop_map(|baseline| PowerMetric::Conversion { baseline }),
        (1.0_f64..100.0, 1.0_f64..1000.0)
            .prop_map(|(mean, variance)| PowerMetric::Continuous { mean, variance }),
    ]
}

fn plan_config(
    metric: PowerMetric,
    target: PowerTarget,
    weights: Vec<f64>,
    per_day: f64,
) -> PowerConfig {
    let mut cfg = PowerConfig::new(metric, target, per_day);
    cfg.weights = weights;
    cfg
}

fn weights() -> impl Strategy<Value = Vec<f64>> {
    prop::collection::vec(0.1_f64..5.0, 2..5)
}

proptest! {
    #[test]
    fn plan_total_units_never_grow_with_the_mde(
        metric in plan_metric(),
        w in weights(),
        m1 in 0.02_f64..0.5,
        m2 in 0.02_f64..0.5,
        per_day in 10.0_f64..100_000.0,
    ) {
        let (small, large) = if m1 <= m2 { (m1, m2) } else { (m2, m1) };
        let a = plan(&plan_config(metric, PowerTarget::Mde(small), w.clone(), per_day)).unwrap();
        let b = plan(&plan_config(metric, PowerTarget::Mde(large), w, per_day)).unwrap();
        prop_assert!(b.total_units <= a.total_units, "{} > {}", b.total_units, a.total_units);
    }

    #[test]
    fn plan_duration_and_achievable_mde(
        metric in plan_metric(),
        w in weights(),
        m in 0.02_f64..0.5,
        total in 1_000_u64..10_000_000,
        per_day in 10.0_f64..100_000.0,
    ) {
        let for_mde = plan(&plan_config(metric, PowerTarget::Mde(m), w.clone(), per_day)).unwrap();
        prop_assert!(for_mde.duration_days >= 7 && for_mde.duration_days.is_multiple_of(7));
        if let Some(achievable) = for_mde.mde_relative {
            prop_assert!(achievable <= m + 1e-12, "achievable {achievable} > target {m}");
        }
        let for_total = plan(&plan_config(metric, PowerTarget::TotalUnits(total), w, per_day))
            .unwrap();
        prop_assert!(for_total.duration_days >= 7 && for_total.duration_days.is_multiple_of(7));
    }
}
