//! The public types of the engine (plan D4, as amended by its review log).

use serde::{Deserialize, Serialize};

/// Default significance level.
pub const DEFAULT_ALPHA: f64 = 0.05;
/// Default minimum number of units per arm before an arm is analysed.
pub const DEFAULT_MIN_UNITS: u64 = 100;
/// Default minimum number of conversions per arm for a conversion metric.
pub const DEFAULT_MIN_CONVERSIONS: u64 = 10;
/// Default statistical power of a plan.
pub const DEFAULT_POWER: f64 = 0.8;
/// Default maximum experiment duration, in days.
pub const DEFAULT_MAX_DURATION_DAYS: u32 = 42;

// ---- inputs: per-arm sufficient statistics ----

/// Sufficient statistics of one arm. The field names are ADR-0072's.
///
/// For a ratio metric `sum` and `sum_sq` are the numerator's (`y`); the denominator's sums are in
/// [`RatioStats`]. For a conversion metric `sum` is the number of converting units and `sum_sq`
/// equals `sum`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmStats {
    /// Number of units in the arm.
    pub n: u64,
    /// Sum of the metric over the units, Σy.
    pub sum: f64,
    /// Sum of squares of the metric, Σy².
    pub sum_sq: f64,
    /// Pre-period covariate data for CUPED, when the metric has it.
    pub cov: Option<CovStats>,
    /// Denominator data, for a ratio metric.
    pub ratio: Option<RatioStats>,
}

/// Denominator statistics of a ratio metric (numerator `y`, denominator `d`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RatioStats {
    /// Σd, the sum of the denominator.
    pub den_sum: f64,
    /// Σd², the sum of squares of the denominator.
    pub den_sum_sq: f64,
    /// Σy·d, the sum of the products of numerator and denominator.
    pub num_den_sum: f64,
}

/// Pre-period covariate statistics of one arm. The covariate `x` is the pre-period metric (for a
/// ratio metric, the pre-period numerator).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CovStats {
    /// Σx, the sum of the covariate.
    pub sum: f64,
    /// Σx², the sum of squares of the covariate.
    pub sum_sq: f64,
    /// Σy·x, the sum of the products of the metric and the covariate.
    pub sum_xy: f64,
    /// The pre-period denominator and the remaining cross products, for a ratio metric.
    pub ratio: Option<RatioCovStats>,
}

/// Pre-period denominator `z` and the cross products a regression-adjusted ratio needs (with
/// numerator `y`, denominator `d` and pre-period numerator `x`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RatioCovStats {
    /// Σz, the sum of the pre-period denominator.
    pub pre_den_sum: f64,
    /// Σz², the sum of squares of the pre-period denominator.
    pub pre_den_sum_sq: f64,
    /// Σx·z, the sum of the products of pre-period numerator and denominator.
    pub pre_num_pre_den_sum: f64,
    /// Σy·z, the sum of the products of numerator and pre-period denominator.
    pub num_pre_den_sum: f64,
    /// Σd·x, the sum of the products of denominator and pre-period numerator.
    pub den_pre_num_sum: f64,
    /// Σd·z, the sum of the products of denominator and pre-period denominator.
    pub den_pre_den_sum: f64,
}

// ---- configuration ----

/// The kind of metric being compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricKind {
    /// Binary per unit; `sum` is the number of converting units.
    Conversion,
    /// A per-unit number (revenue, count, duration).
    Mean,
    /// A ratio of two per-unit sums, analysed with the delta method.
    Ratio,
}

/// How the intervals and p-values are computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisMode {
    /// Fixed horizon: Welch t intervals, valid at one planned look.
    Fixed,
    /// Sequential: confidence sequences, valid under continuous monitoring.
    Sequential {
        /// The total sample size (both arms) at which the sequence is tightest.
        n_star: u64,
    },
}

/// Settings of one comparison.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AnalysisConfig {
    /// The metric kind.
    pub metric: MetricKind,
    /// Apply CUPED regression adjustment (needs [`CovStats`] in both arms).
    pub cuped: bool,
    /// Fixed horizon or sequential.
    pub mode: AnalysisMode,
    /// Significance level, in (0, 1).
    pub alpha: f64,
    /// Minimum units per arm; at least 2.
    pub min_units: u64,
    /// Minimum conversions per arm (conversion metrics only).
    pub min_conversions: u64,
}

impl AnalysisConfig {
    /// The defaults for a metric: no CUPED, fixed horizon, α 0.05, 100 units, 10 conversions.
    #[must_use]
    pub fn new(metric: MetricKind) -> Self {
        Self {
            metric,
            cuped: false,
            mode: AnalysisMode::Fixed,
            alpha: DEFAULT_ALPHA,
            min_units: DEFAULT_MIN_UNITS,
            min_conversions: DEFAULT_MIN_CONVERSIONS,
        }
    }
}

// ---- errors and non-results ----

/// The arm a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arm {
    /// The control arm.
    Control,
    /// The treatment arm.
    Treatment,
}

/// Why an arm has too little data to analyse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InsufficientReason {
    /// Fewer units than `min_units`.
    TooFewUnits {
        /// Units in the arm.
        n: u64,
        /// The configured minimum.
        min: u64,
    },
    /// Fewer conversions than `min_conversions`.
    TooFewConversions {
        /// Conversions in the arm.
        conversions: u64,
        /// The configured minimum.
        min: u64,
    },
}

/// Why an effect cannot be estimated from valid data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotEstimableReason {
    /// A variance is zero or negative.
    ZeroVariance,
    /// The unadjusted control mean is zero, so the relative effect is undefined. A zero
    /// CUPED-adjusted control mean is not an error.
    ZeroControlMean,
}

/// A caller bug: the input is not what the function requires.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum InputError {
    /// An input is NaN or infinite.
    #[error("non-finite input: {field}")]
    NonFiniteInput {
        /// The offending field.
        field: String,
    },
    /// A sum of squares is negative.
    #[error("negative sum of squares: {field}")]
    NegativeSumOfSquares {
        /// The offending field.
        field: String,
    },
    /// A conversion count is outside `[0, n]`.
    #[error("conversion sum out of range: {field}")]
    ConversionSumOutOfRange {
        /// The offending field.
        field: String,
    },
    /// A conversion metric whose `sum_sq` differs from its `sum`.
    #[error("conversion sum_sq must equal sum: {field}")]
    ConversionSumSqMismatch {
        /// The offending field.
        field: String,
    },
    /// CUPED data is missing in an arm.
    #[error("CUPED covariate data missing in the {arm:?} arm")]
    CupedDataMissing {
        /// The arm without it.
        arm: Arm,
    },
    /// CUPED was requested but no arm has covariate data.
    #[error("CUPED requested without covariate data")]
    CupedWithoutCovariates,
    /// A ratio metric without denominator data in an arm.
    #[error("ratio data missing in the {arm:?} arm")]
    RatioDataMissing {
        /// The arm without it.
        arm: Arm,
    },
    /// Denominator data on a metric that is not a ratio.
    #[error("ratio data present for a metric that is not a ratio (the {arm:?} arm)")]
    RatioDataUnexpected {
        /// The arm that carries it.
        arm: Arm,
    },
    /// α is not in (0, 1).
    #[error("alpha must be in (0, 1)")]
    AlphaOutOfRange,
    /// `n_star` is zero.
    #[error("n_star must be positive")]
    NStarZero,
    /// `min_units` is below 2.
    #[error("min_units must be at least 2")]
    MinUnitsTooSmall,
    /// A derived result overflowed or is not a number.
    #[error("a derived quantity is not finite: {field}")]
    NonFinite {
        /// The quantity.
        field: String,
    },
    /// The weights and the observed counts differ in length.
    #[error("weights and observed counts differ in length")]
    LengthMismatch,
    /// Fewer than two arms.
    #[error("at least two arms are required")]
    TooFewArms,
    /// A weight is negative or not finite, or fewer than two weights are positive.
    #[error("invalid weight")]
    InvalidWeight,
    /// A p-value is NaN or outside [0, 1].
    #[error("invalid p-value at index {index}")]
    InvalidPValue {
        /// Position of the offending p-value.
        index: usize,
    },
    /// A guardrail interval or margin is invalid.
    #[error("invalid guardrail input: {message}")]
    InvalidGuardrail {
        /// What is wrong.
        message: String,
    },
    /// A power configuration value is invalid.
    #[error("invalid power configuration: {message}")]
    InvalidPowerConfig {
        /// What is wrong.
        message: String,
    },
}

/// Why a comparison has no estimate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotComparable {
    /// An arm has too little data; the UI shows "insufficient data".
    InsufficientData {
        /// The arm.
        arm: Arm,
        /// What is missing.
        reason: InsufficientReason,
    },
    /// The data is valid but the effect is undefined.
    NotEstimable(NotEstimableReason),
    /// The caller passed invalid input.
    InvalidInput(InputError),
}

/// The result of comparing treatment with control.
pub type Comparison = Result<Estimate, NotComparable>;

// ---- outputs ----

/// Summary of one arm as analysed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ArmSummary {
    /// Units in the arm.
    pub n: u64,
    /// The unadjusted mean (for a ratio, Σy/Σd).
    pub mean: f64,
    /// The CUPED-adjusted mean, ȳ − θ(x̄ⱼ − x̄); equals `mean` without CUPED.
    pub adjusted_mean: f64,
    /// The per-unit variance as analysed.
    pub variance: f64,
}

/// An effect on one scale (absolute or relative).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    /// The point estimate.
    pub estimate: f64,
    /// The standard error.
    pub se: f64,
    /// The two-sided (1 − α) interval; the confidence sequence in sequential mode.
    pub ci: (f64, f64),
    /// The two-sided p-value; the always-valid p-value in sequential mode.
    pub p_value: f64,
    /// Fixed mode only: the lower bound of the one-sided (1 − α) interval and the upper bound of
    /// the other one-sided interval. `None` in sequential mode. Every value is finite.
    pub one_sided: Option<(f64, f64)>,
    /// Probability that the treatment beats control, Φ(Δ/SE).
    pub chance_to_beat_control: f64,
}

/// The estimate of a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    /// Control arm summary.
    pub control: ArmSummary,
    /// Treatment arm summary.
    pub treatment: ArmSummary,
    /// The CUPED coefficient θ; `None` when CUPED is off or its fallback applies.
    pub theta: Option<f64>,
    /// Welch–Satterthwaite degrees of freedom.
    pub dof: f64,
    /// The effect on the metric's own scale.
    pub absolute: Effect,
    /// The effect relative to the control mean.
    pub relative: Effect,
}

// ---- sample ratio mismatch ----

/// Evidence of a sample ratio mismatch (SRM) test.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SrmEvidence {
    /// A sequential Bayes factor against the planned weights.
    BayesFactor {
        /// ln of the Bayes factor; finite.
        log_bayes_factor: f64,
        /// The always-valid p-value, min(1, exp(−log BF)).
        p_value: f64,
        /// `log_bayes_factor ≥ ln(1/α)`.
        alert: bool,
    },
    /// Units in an arm whose planned weight is zero: impossible under the plan, always an alert.
    UnitsInZeroWeightArm {
        /// Index of the arm.
        arm: usize,
    },
}

impl SrmEvidence {
    /// Whether the evidence calls for an alert.
    #[must_use]
    pub fn alert(&self) -> bool {
        match self {
            SrmEvidence::BayesFactor { alert, .. } => *alert,
            SrmEvidence::UnitsInZeroWeightArm { .. } => true,
        }
    }

    /// The p-value; `0.0` for units in a zero-weight arm.
    #[must_use]
    pub fn p_value(&self) -> f64 {
        match self {
            SrmEvidence::BayesFactor { p_value, .. } => *p_value,
            SrmEvidence::UnitsInZeroWeightArm { .. } => 0.0,
        }
    }

    /// The Bayes factor, for display only; never serialised (it overflows for large samples).
    /// `f64::INFINITY` for units in a zero-weight arm.
    #[must_use]
    pub fn bayes_factor(&self) -> f64 {
        match self {
            SrmEvidence::BayesFactor {
                log_bayes_factor, ..
            } => log_bayes_factor.exp(),
            SrmEvidence::UnitsInZeroWeightArm { .. } => f64::INFINITY,
        }
    }
}

/// The result of a sequential SRM test.
pub type SrmDecision = Result<SrmEvidence, InputError>;

// ---- guardrails and verdicts ----

/// Which direction of a metric is good.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// An increase is an improvement.
    HigherIsBetter,
    /// A decrease is an improvement.
    LowerIsBetter,
}

/// The state of a guardrail metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailStatus {
    /// Within the margin.
    Pass,
    /// The interval touches the margin.
    AtRisk,
    /// The interval is beyond the margin.
    Breached,
}

/// What the data says about a goal metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Significantly better than control.
    SignificantPositive,
    /// Significantly worse than control.
    SignificantNegative,
    /// No significant difference yet.
    Inconclusive,
}

// ---- power ----

/// The metric a plan is for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerMetric {
    /// A conversion rate.
    Conversion {
        /// The control conversion rate, in (0, 1).
        baseline: f64,
    },
    /// A continuous metric.
    Continuous {
        /// The control mean.
        mean: f64,
        /// The per-unit variance.
        variance: f64,
    },
}

/// What the plan solves for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerTarget {
    /// The smallest relative lift to detect; the plan finds the sample size.
    Mde(f64),
    /// A total sample size; the plan finds the detectable lift.
    TotalUnits(u64),
}

/// Inputs of a power plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerConfig {
    /// The metric.
    pub metric: PowerMetric,
    /// What to solve for.
    pub target: PowerTarget,
    /// Significance level.
    pub alpha: f64,
    /// Desired power.
    pub power: f64,
    /// Allocation weights, control first, at least two.
    pub weights: Vec<f64>,
    /// CUPED correlation ρ between the metric and its pre-period covariate, if used; any finite
    /// value with |ρ| < 1 (only ρ² matters).
    pub cuped_correlation: Option<f64>,
    /// Eligible units arriving per day.
    pub eligible_units_per_day: f64,
    /// Longest acceptable duration, in days.
    pub max_duration_days: u32,
}

impl PowerConfig {
    /// A plan with the defaults: α 0.05, power 0.8, two equal arms, no CUPED, at most 42 days.
    #[must_use]
    pub fn new(metric: PowerMetric, target: PowerTarget, eligible_units_per_day: f64) -> Self {
        Self {
            metric,
            target,
            alpha: DEFAULT_ALPHA,
            power: DEFAULT_POWER,
            weights: vec![0.5, 0.5],
            cuped_correlation: None,
            eligible_units_per_day,
            max_duration_days: DEFAULT_MAX_DURATION_DAYS,
        }
    }
}

/// The result of a power plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerPlan {
    /// Units per arm, in the order of the weights.
    pub units_per_arm: Vec<u64>,
    /// Total units over all arms.
    pub total_units: u64,
    /// Calendar estimate in days: whole weeks, at least 7.
    pub duration_days: u32,
    /// The detectable relative lift at `units_per_arm`; `None` when no lift is detectable at
    /// these counts.
    pub mde_relative: Option<f64>,
    /// The duration exceeds `max_duration_days`.
    pub exceeds_max_duration: bool,
}

/// The result of planning.
pub type PowerResult = Result<PowerPlan, InputError>;

#[cfg(test)]
mod tests {
    use super::*;

    fn full_arm() -> ArmStats {
        ArmStats {
            n: 1000,
            sum: 5230.5,
            sum_sq: 41_000.25,
            cov: Some(CovStats {
                sum: 4800.0,
                sum_sq: 36_000.5,
                sum_xy: 30_100.75,
                ratio: Some(RatioCovStats {
                    pre_den_sum: 950.0,
                    pre_den_sum_sq: 1200.0,
                    pre_num_pre_den_sum: 4100.0,
                    num_pre_den_sum: 4400.0,
                    den_pre_num_sum: 4300.0,
                    den_pre_den_sum: 1150.0,
                }),
            }),
            ratio: Some(RatioStats {
                den_sum: 980.0,
                den_sum_sq: 1300.0,
                num_den_sum: 5200.5,
            }),
        }
    }

    fn summary(mean: f64) -> ArmSummary {
        ArmSummary {
            n: 1000,
            mean,
            adjusted_mean: mean + 0.01,
            variance: 2.5,
        }
    }

    fn effect(x: f64) -> Effect {
        Effect {
            estimate: x,
            se: 0.1,
            ci: (x - 0.2, x + 0.2),
            p_value: 0.03,
            one_sided: Some((x - 0.16, x + 0.16)),
            chance_to_beat_control: 0.98,
        }
    }

    #[test]
    fn analysis_config_defaults() {
        let c = AnalysisConfig::new(MetricKind::Ratio);
        assert_eq!(c.metric, MetricKind::Ratio);
        assert!(!c.cuped);
        assert_eq!(c.mode, AnalysisMode::Fixed);
        assert!((c.alpha - 0.05).abs() < f64::EPSILON);
        assert_eq!(c.min_units, 100);
        assert_eq!(c.min_conversions, 10);
    }

    #[test]
    fn power_config_defaults() {
        let c = PowerConfig::new(
            PowerMetric::Conversion { baseline: 0.04 },
            PowerTarget::Mde(0.1),
            690.0,
        );
        assert!((c.alpha - 0.05).abs() < f64::EPSILON);
        assert!((c.power - 0.8).abs() < f64::EPSILON);
        assert_eq!(c.weights, vec![0.5, 0.5]);
        assert_eq!(c.cuped_correlation, None);
        assert_eq!(c.max_duration_days, 42);
    }

    #[test]
    fn arm_stats_round_trip_through_json() {
        let a = full_arm();
        let json = serde_json::to_string(&a).expect("serialise");
        let back: ArmStats = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, a);
    }

    #[test]
    fn estimate_round_trips_through_json() {
        let e = Estimate {
            control: summary(1.0),
            treatment: summary(1.2),
            theta: Some(0.42),
            dof: 1998.3,
            absolute: effect(0.2),
            relative: effect(0.2),
        };
        let json = serde_json::to_string(&e).expect("serialise");
        let back: Estimate = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back, e);
    }

    #[test]
    fn srm_evidence_round_trips_through_json() {
        for e in [
            SrmEvidence::BayesFactor {
                log_bayes_factor: 4956.25,
                p_value: 0.0,
                alert: true,
            },
            SrmEvidence::UnitsInZeroWeightArm { arm: 2 },
        ] {
            let json = serde_json::to_string(&e).expect("serialise");
            let back: SrmEvidence = serde_json::from_str(&json).expect("deserialise");
            assert_eq!(back, e);
        }
    }

    #[test]
    fn srm_evidence_methods() {
        let bf = SrmEvidence::BayesFactor {
            log_bayes_factor: 2.0,
            p_value: 0.25,
            alert: false,
        };
        assert!(!bf.alert());
        assert!((bf.p_value() - 0.25).abs() < f64::EPSILON);
        assert!((bf.bayes_factor() - 2.0_f64.exp()).abs() < 1e-12);

        let zero = SrmEvidence::UnitsInZeroWeightArm { arm: 1 };
        assert!(zero.alert());
        assert!(zero.p_value().abs() < f64::EPSILON);
        assert!(zero.bayes_factor().is_infinite());
    }

    #[test]
    fn errors_and_non_results_round_trip_through_json() {
        let n = NotComparable::InsufficientData {
            arm: Arm::Treatment,
            reason: InsufficientReason::TooFewConversions {
                conversions: 3,
                min: 10,
            },
        };
        let json = serde_json::to_string(&n).expect("serialise");
        assert_eq!(serde_json::from_str::<NotComparable>(&json).expect("de"), n);
        let n = NotComparable::InvalidInput(InputError::NonFinite { field: "se".into() });
        let json = serde_json::to_string(&n).expect("serialise");
        assert_eq!(serde_json::from_str::<NotComparable>(&json).expect("de"), n);
    }

    #[test]
    fn engine_version_names_the_crate() {
        assert!(crate::ENGINE_VERSION.starts_with("wrapt-ab-stats/"));
    }
}
