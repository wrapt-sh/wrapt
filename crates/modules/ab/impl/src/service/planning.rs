//! The power calculator (plan D12, ABT-FR-17): `wrapt_ab_stats::plan` over explicit inputs, or
//! over the baseline, variance and eligible traffic of a catalog metric (C3, last 28 days).

use wrapt_ab_api::{
    AbError, PlanBaseline, PlanMetricType, PlanResult, PlanSample, UpdateExperiment,
};
use wrapt_ab_stats::MetricKind;
use wrapt_ab_stats::{PowerConfig, PowerMetric, PowerTarget};
use wrapt_authz::Action;
use wrapt_core::{Ctx, FieldError, Timestamp, Version};

use super::{Service, unavailable};
use crate::settings::DEFAULTS;

const DAY_MICROS: i64 = 86_400_000_000;
/// How far back the catalog baseline looks (ADR-0072 section 9).
const BASELINE_DAYS: u32 = 28;

fn bad(pointer: &str, message: &str) -> FieldError {
    FieldError::new(pointer, "invalid_value", message)
}

/// The inputs after checking.
struct Checked {
    config: PowerConfig,
    mde_target: Option<f64>,
}

fn conversion_or_mean(input: &PlanSample, errors: &mut Vec<FieldError>) -> Option<PowerMetric> {
    match (input.metric_type, input.baseline) {
        (None, _) => {
            errors.push(bad(
                "/metric_type",
                "Say whether the metric is a conversion or a mean.",
            ));
            None
        }
        (Some(_), None) => {
            errors.push(bad("/baseline", "Give the control's baseline."));
            None
        }
        (Some(PlanMetricType::Conversion), Some(b)) => {
            if b > 0.0 && b < 1.0 {
                Some(PowerMetric::Conversion { baseline: b })
            } else {
                errors.push(bad(
                    "/baseline",
                    "A conversion baseline is above 0 and below 1.",
                ));
                None
            }
        }
        (Some(PlanMetricType::Mean), Some(mean)) => match input.variance {
            Some(variance)
                if variance > 0.0 && variance.is_finite() && mean.is_finite() && mean != 0.0 =>
            {
                Some(PowerMetric::Continuous { mean, variance })
            }
            Some(_) => {
                errors.push(bad(
                    "/variance",
                    "The mean must not be 0 and the variance must be above 0.",
                ));
                None
            }
            None => {
                errors.push(bad(
                    "/variance",
                    "A mean metric needs its per-unit variance.",
                ));
                None
            }
        },
    }
}

/// Checks every input, collecting all problems.
fn check_plan(
    input: &PlanSample,
    alpha: f64,
    power: f64,
    max_duration_days: u32,
) -> Result<Checked, Vec<FieldError>> {
    let mut errors = Vec::new();
    let weights: Vec<f64> = match (&input.weights, input.arms) {
        (Some(w), arms) => {
            if arms.is_some_and(|a| usize::from(a) != w.len()) {
                errors.push(bad("/arms", "The number of arms must match the weights."));
            }
            w.clone()
        }
        (None, arms) => vec![1.0; usize::from(arms.unwrap_or(2))],
    };
    if !(2..=4).contains(&weights.len()) {
        errors.push(bad("/arms", "A test has 2 to 4 arms."));
    }
    if weights.iter().any(|w| !w.is_finite() || *w <= 0.0) {
        errors.push(bad("/weights", "Weights must be positive numbers."));
    }
    if !(alpha > 0.0 && alpha < 1.0) {
        errors.push(bad("/alpha", "Alpha is above 0 and below 1."));
    }
    if !(power > 0.0 && power < 1.0) {
        errors.push(bad("/power", "Power is above 0 and below 1."));
    }
    let metric = conversion_or_mean(input, &mut errors);
    let wsum: f64 = weights.iter().sum();
    let target = match (input.mde_rel, input.units_per_arm) {
        (Some(mde), None) => {
            if mde > 0.0 && mde.is_finite() {
                Some(PowerTarget::Mde(mde))
            } else {
                errors.push(bad("/mde_rel", "The effect to detect is above 0."));
                None
            }
        }
        (None, Some(n)) => {
            if n == 0 || !(wsum > 0.0 && wsum.is_finite()) {
                errors.push(bad(
                    "/units_per_arm",
                    "The budget is at least 1 unit per arm.",
                ));
                None
            } else {
                // The control's share fixes the total; one spare unit keeps every arm's
                // rounded-down share at its budget.
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_sign_loss,
                    clippy::cast_possible_truncation
                )]
                let total = (n as f64 / (weights[0] / wsum)).ceil() as u64 + 1;
                Some(PowerTarget::TotalUnits(total))
            }
        }
        _ => {
            errors.push(bad(
                "/mde_rel",
                "Give either the effect to detect (mde_rel) or a units-per-arm budget, not both and not neither.",
            ));
            None
        }
    };
    // Without traffic the sizes and the detectable lift are still exact; the duration is not.
    let per_day = match input.eligible_units_per_day {
        Some(v) if v > 0.0 && v.is_finite() => v,
        Some(_) => {
            errors.push(bad(
                "/eligible_units_per_day",
                "The eligible units per day are above 0.",
            ));
            1.0
        }
        None => 1.0,
    };
    let (Some(metric), Some(target), true) = (metric, target, errors.is_empty()) else {
        return Err(errors);
    };
    let mut config = PowerConfig::new(metric, target, per_day);
    config.alpha = alpha;
    config.power = power;
    config.weights = weights;
    config.cuped_correlation = input.cuped_correlation;
    config.max_duration_days = max_duration_days;
    Ok(Checked {
        config,
        mde_target: input.mde_rel,
    })
}

impl Service {
    /// With a catalog `metric`, fills the baseline, the variance and the eligible units per day
    /// the caller did not give from C3 (last 28 days). An explicit value wins.
    async fn fill_from_catalog(
        &self,
        cx: &Ctx,
        input: &mut PlanSample,
    ) -> Result<Option<PlanBaseline>, AbError> {
        let Some(m) = input.metric.clone() else {
            if input.audience.is_some() {
                return Err(AbError::Invalid(vec![bad(
                    "/audience",
                    "An audience needs a catalog metric to take the traffic from.",
                )]));
            }
            return Ok(None);
        };
        let info = self.deps.metrics.metric(cx, &m.key, m.version).await?;
        if let Some(name) = input.audience.as_deref() {
            let mut tx = self.begin(cx).await?;
            let known: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM experiments.audience WHERE lower(name) = lower($1) LIMIT 1",
            )
            .bind(name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            if known.is_none() {
                return Err(AbError::Invalid(vec![bad(
                    "/audience",
                    "No saved audience has this name.",
                )]));
            }
        }
        let b = self
            .deps
            .metrics
            .baseline(cx, &info, input.audience.as_deref(), BASELINE_DAYS)
            .await?;
        let kind = super::snapshots::kind_of(&info.metric_type);
        input
            .metric_type
            .get_or_insert(if kind == MetricKind::Conversion {
                PlanMetricType::Conversion
            } else {
                PlanMetricType::Mean
            });
        input.baseline.get_or_insert(b.mean);
        input.variance.get_or_insert(b.variance);
        input
            .eligible_units_per_day
            .get_or_insert(b.eligible_units_per_day);
        Ok(Some(PlanBaseline {
            mean: b.mean,
            variance: b.variance,
            units: b.units,
            eligible_units_per_day: b.eligible_units_per_day,
            days: BASELINE_DAYS,
            audience_applied: b.audience_applied,
        }))
    }

    pub(crate) async fn plan_sample(
        &self,
        cx: &Ctx,
        input: PlanSample,
        expected: Option<Version>,
    ) -> Result<PlanResult, AbError> {
        self.module_access(cx, Action::Read)?;
        let mut input = input;
        let from_catalog = self.fill_from_catalog(cx, &mut input).await?;
        let defaults = self.deps.settings.get(&DEFAULTS);
        let mut max_duration = defaults.max_duration_days;
        let mut applied = None;
        if let Some(key) = input.experiment.as_deref() {
            self.module_access(cx, Action::Write)?;
            let e = self.get_experiment(cx, key).await?;
            max_duration = u32::try_from(e.max_duration_days).unwrap_or(max_duration);
            applied = Some(e);
        }
        let alpha = input.alpha.unwrap_or(defaults.alpha);
        let power = input.power.unwrap_or(defaults.power);
        let checked = check_plan(&input, alpha, power, max_duration).map_err(AbError::Invalid)?;
        let arms = checked.config.weights.len();
        let plan = wrapt_ab_stats::plan(&checked.config)
            .map_err(|e| AbError::Invalid(vec![bad("/", &e.to_string())]))?;
        #[allow(clippy::cast_precision_loss)]
        let alpha_adjusted = alpha / (arms - 1) as f64;
        let timed = input.eligible_units_per_day.is_some();
        let weeks = timed.then_some(plan.duration_days / 7);
        let exceeds = timed && plan.exceeds_max_duration;
        let warning = if timed {
            exceeds.then(|| {
                format!(
                    "This plan needs about {} weeks, longer than the {max_duration}-day limit. \
                     Aim for a larger effect, fewer arms or more traffic.",
                    plan.duration_days / 7
                )
            })
        } else {
            Some(
                "The duration needs the eligible units per day; give eligible_units_per_day \
                 (or a catalog metric) to get it."
                    .to_owned(),
            )
        };
        let mut result = PlanResult {
            units_per_arm: plan.units_per_arm.clone(),
            total_units: plan.total_units,
            duration_days: timed.then_some(plan.duration_days),
            weeks,
            mde_relative: plan.mde_relative,
            exceeds_max_duration: exceeds,
            max_duration_days: max_duration,
            alpha,
            alpha_adjusted,
            power,
            warning,
            applied_to: None,
            baseline: from_catalog,
        };
        if let Some(e) = applied {
            if !timed {
                return Err(AbError::Invalid(vec![bad(
                    "/eligible_units_per_day",
                    "Writing a plan to a draft needs the eligible units per day for the end date.",
                )]));
            }
            let longest = plan.units_per_arm.iter().copied().max().unwrap_or(0);
            let planned = i64::try_from(longest).map_err(unavailable)?;
            let begins = e.start_at.map_or(cx.now(), |s| s.max(cx.now()));
            let end = Timestamp::from_microsecond(
                begins.as_microsecond() + i64::from(plan.duration_days) * DAY_MICROS,
            )
            .map_err(unavailable)?;
            let patch = UpdateExperiment {
                planned_units_per_arm: Some(Some(planned)),
                mde_rel: Some(checked.mde_target.or(plan.mde_relative)),
                alpha: Some(alpha),
                power: Some(power),
                end_at: Some(Some(end)),
                ..Default::default()
            };
            self.update_experiment(cx, &e.key, patch, expected).await?;
            result.applied_to = Some(e.key);
        }
        Ok(result)
    }
}
