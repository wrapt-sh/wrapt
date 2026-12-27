//! Experiment health (plan D15, PRD-08 ABT-FR-24 to 27) as pure functions: progress against the
//! plan, the forecast, the sample ratio check, crossover and the exposure gap, and the alert
//! conditions they imply. Every statistic comes from `wrapt-ab-stats`.

use serde::{Deserialize, Serialize};
use wrapt_ab_api::{
    ArmExposedUnits, ExperimentHealth, ExposureAvailability, ExposurePoint, ExposureSeries,
    SrmHealth,
};
use wrapt_ab_stats::{srm_chi2, srm_sequential};
use wrapt_core::Timestamp;

use crate::ports::{DailyUnits, ExposureCounts};

const DAY_MICROS: i64 = 86_400_000_000;
const HOUR_MICROS: i64 = 3_600_000_000;

/// The sequential SRM alert level (ADR-0072 section 5).
pub(crate) const SRM_ALPHA: f64 = 0.001;
/// Crossover above this share of exposed units alerts (ABT-FR-24).
pub(crate) const CROSSOVER_LIMIT: f64 = 0.01;
/// The days of daily units the forecast looks at.
const FORECAST_DAYS: i64 = 7;

/// What a health run needs to know about the experiment.
pub(crate) struct Subject<'a> {
    /// The cutoff: now, or `stopped_at` for the final run.
    pub(crate) as_of: Timestamp,
    pub(crate) is_final: bool,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) planned_end_at: Option<Timestamp>,
    pub(crate) planned_units_per_arm: Option<i64>,
    /// Variant keys with their planned weights, control first.
    pub(crate) arms: &'a [(String, f64)],
    /// The smallest SRM p of earlier runs.
    pub(crate) previous_p_min: Option<f64>,
}

/// Which alerts the numbers call for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Conditions {
    pub(crate) srm: bool,
    pub(crate) crossover: bool,
    pub(crate) exposure_gap: bool,
    /// The end date passed before the plan was reached.
    pub(crate) end_date: bool,
    /// The plan was reached.
    pub(crate) sample_reached: bool,
}

/// A health run's outcome.
pub(crate) struct Computed {
    pub(crate) health: ExperimentHealth,
    pub(crate) conditions: Conditions,
}

/// The stored form: the health and the daily units its series is drawn from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub(crate) health: ExperimentHealth,
    #[serde(default)]
    pub(crate) daily: Vec<StoredDay>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredDay {
    pub(crate) day: i64,
    pub(crate) variant_key: String,
    pub(crate) units: u64,
}

impl From<&DailyUnits> for StoredDay {
    fn from(d: &DailyUnits) -> Self {
        Self {
            day: d.day,
            variant_key: d.variant_key.clone(),
            units: d.units,
        }
    }
}

fn micros(t: Timestamp) -> i64 {
    t.as_microsecond()
}

fn at(micros: i64) -> Option<Timestamp> {
    Timestamp::from_microsecond(micros).ok()
}

/// Days since 1970-01-01 (UTC) of an instant.
pub(crate) fn day_of(t: Timestamp) -> i64 {
    micros(t).div_euclid(DAY_MICROS)
}

/// `YYYY-MM-DD` of a day number.
pub(crate) fn date_of(day: i64) -> String {
    at(day.saturating_mul(DAY_MICROS))
        .map(|t| t.to_string().chars().take(10).collect())
        .unwrap_or_default()
}

/// The chart series: daily units per arm, oldest first, arms in the experiment's order.
pub(crate) fn series(arms: &[ArmExposedUnits], daily: &[StoredDay]) -> Vec<ExposureSeries> {
    arms.iter()
        .map(|a| {
            let mut days: Vec<&StoredDay> = daily
                .iter()
                .filter(|d| d.variant_key == a.variant_key)
                .collect();
            days.sort_by_key(|d| d.day);
            ExposureSeries {
                variant_key: a.variant_key.clone(),
                points: days
                    .into_iter()
                    .map(|d| ExposurePoint {
                        date: date_of(d.day),
                        units: d.units,
                    })
                    .collect(),
            }
        })
        .collect()
}

/// Computes the health and the alert conditions. `counts` is `None` when the exposure store is
/// unavailable: then only the date-based checks run.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(crate) fn compute(s: &Subject<'_>, counts: Option<&ExposureCounts>) -> Computed {
    let planned = s.planned_units_per_arm.filter(|p| *p > 0);
    let end_date_passed = s.planned_end_at.is_some_and(|e| s.as_of >= e);
    let mut health = ExperimentHealth {
        as_of: s.as_of,
        is_final: s.is_final,
        exposures: ExposureAvailability::Unavailable,
        arms: Vec::new(),
        crossover_units: 0,
        crossover_rate: None,
        planned_units_per_arm: planned,
        progress: None,
        plan_reached: false,
        forecast_at: None,
        end_at: s.planned_end_at,
        end_date_passed,
        first_exposure_at: None,
        last_exposure_at: None,
        exposure_gap: false,
        srm: None,
    };
    let mut conditions = Conditions::default();
    let Some(c) = counts else {
        // Dates only: the end date passed, and the plan is unknown.
        conditions.end_date = end_date_passed && !s.is_final;
        return Computed { health, conditions };
    };
    health.exposures = ExposureAvailability::Ok;
    health.arms = s
        .arms
        .iter()
        .map(|(k, _)| ArmExposedUnits {
            variant_key: k.clone(),
            units: c.units_per_arm.get(k).copied().unwrap_or(0),
        })
        .collect();
    health.crossover_units = c.crossover_units;
    health.first_exposure_at = c.first_exposure_at;
    health.last_exposure_at = c.last_exposure_at;
    let total: u64 = health.arms.iter().map(|a| a.units).sum();
    let seen = total + c.crossover_units;
    if seen > 0 {
        let rate = c.crossover_units as f64 / seen as f64;
        health.crossover_rate = Some(rate);
        conditions.crossover = rate > CROSSOVER_LIMIT;
    }

    // Progress against the plan: the smallest arm that gets traffic decides. A zero-weight arm
    // never receives units, so it neither holds back the plan nor the forecast (it stays in the
    // SRM check below); this matches the snapshot's eligibility (ADR-0072).
    if let Some(p) = planned {
        let p = p.cast_unsigned();
        let active: Vec<ArmExposedUnits> = health
            .arms
            .iter()
            .zip(s.arms)
            .filter(|(_, (_, w))| *w > 0.0)
            .map(|(a, _)| a.clone())
            .collect();
        let min = active.iter().map(|a| a.units).min().unwrap_or(0);
        health.progress = Some((min as f64 / p as f64).min(1.0));
        health.plan_reached = !active.is_empty() && min >= p;
        if !health.plan_reached {
            health.forecast_at = forecast(s, &active, p, &c.daily);
        }
    }

    // Sample ratio mismatch: χ² for display, the sequential test for the alert.
    if total > 0 {
        let observed: Vec<u64> = health.arms.iter().map(|a| a.units).collect();
        let weights: Vec<f64> = s.arms.iter().map(|(_, w)| *w).collect();
        let p = srm_chi2(&observed, &weights);
        if p.is_finite() {
            let alert = srm_sequential(&observed, &weights, SRM_ALPHA).is_ok_and(|e| e.alert());
            health.srm = Some(SrmHealth {
                p,
                p_min: s.previous_p_min.map_or(p, |m| m.min(p)),
                alert,
            });
            conditions.srm = alert;
        }
    }

    if !s.is_final {
        // No exposure in the day before the cutoff, although the test ran that long.
        health.exposure_gap = s.started_at.is_some_and(|st| {
            micros(s.as_of) >= micros(st) + 24 * HOUR_MICROS
                && c.last_exposure_at
                    .is_none_or(|l| micros(l) < micros(s.as_of) - 24 * HOUR_MICROS)
        });
        conditions.exposure_gap = health.exposure_gap;
        conditions.end_date = end_date_passed && !health.plan_reached;
        conditions.sample_reached = health.plan_reached;
    }
    Computed { health, conditions }
}

/// When the slowest arm reaches `planned` at its average rate over the last seven days.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn forecast(
    s: &Subject<'_>,
    arms: &[ArmExposedUnits],
    planned: u64,
    daily: &[DailyUnits],
) -> Option<Timestamp> {
    let today = day_of(s.as_of);
    let first = s.started_at.map_or(today - (FORECAST_DAYS - 1), day_of);
    let from = first.max(today - (FORECAST_DAYS - 1));
    let days = (today - from + 1).max(1) as f64;
    let mut latest = 0.0_f64;
    for a in arms {
        let remaining = planned.saturating_sub(a.units);
        if remaining == 0 {
            continue;
        }
        let in_window: u64 = daily
            .iter()
            .filter(|d| d.variant_key == a.variant_key && d.day >= from && d.day <= today)
            .map(|d| d.units)
            .sum();
        if in_window == 0 {
            return None;
        }
        let rate = in_window as f64 / days;
        latest = latest.max(remaining as f64 / rate);
    }
    let micros_left = (latest * DAY_MICROS as f64).ceil();
    if !micros_left.is_finite() || micros_left > 3.0e17 {
        return None;
    }
    at(micros(s.as_of) + micros_left as i64)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ts(m: i64) -> Timestamp {
        Timestamp::from_microsecond(m).unwrap()
    }

    fn arms() -> Vec<(String, f64)> {
        vec![("A".into(), 0.5), ("B".into(), 0.5)]
    }

    fn counts(a: u64, b: u64, cross: u64, last: Option<Timestamp>) -> ExposureCounts {
        ExposureCounts {
            units_per_arm: [("A".to_owned(), a), ("B".to_owned(), b)].into(),
            crossover_units: cross,
            daily: Vec::new(),
            first_exposure_at: last,
            last_exposure_at: last,
        }
    }

    fn subject(arms: &[(String, f64)], as_of: i64) -> Subject<'_> {
        Subject {
            as_of: ts(as_of),
            is_final: false,
            started_at: Some(ts(0)),
            planned_end_at: Some(ts(14 * DAY_MICROS)),
            planned_units_per_arm: Some(10_000),
            arms,
            previous_p_min: None,
        }
    }

    #[test]
    fn dates_are_rendered_from_day_numbers() {
        assert_eq!(date_of(0), "1970-01-01");
        assert_eq!(date_of(1), "1970-01-02");
        assert_eq!(day_of(ts(DAY_MICROS * 3 + 5)), 3);
    }

    #[test]
    fn a_balanced_split_raises_nothing_and_a_skewed_one_raises_srm() {
        let arms = arms();
        let mut s = subject(&arms, DAY_MICROS);
        s.planned_units_per_arm = Some(1_000_000);
        let ok = compute(&s, Some(&counts(50_050, 49_950, 0, Some(ts(DAY_MICROS)))));
        assert_eq!(ok.conditions, Conditions::default());
        let bad = compute(&s, Some(&counts(52_000, 48_000, 0, Some(ts(DAY_MICROS)))));
        assert!(bad.conditions.srm);
        assert!(bad.health.srm.unwrap().p < 1e-10);
    }

    #[test]
    fn the_p_value_minimum_never_rises() {
        let arms = arms();
        let mut s = subject(&arms, DAY_MICROS);
        s.previous_p_min = Some(1e-6);
        let c = compute(&s, Some(&counts(5_000, 5_000, 0, Some(ts(DAY_MICROS)))));
        let srm = c.health.srm.unwrap();
        assert!(srm.p > 0.9);
        assert!((srm.p_min - 1e-6).abs() < 1e-18);
    }

    #[test]
    fn crossover_alerts_above_one_percent_only() {
        let arms = arms();
        let s = subject(&arms, DAY_MICROS);
        assert!(
            !compute(&s, Some(&counts(500, 500, 10, Some(ts(1)))))
                .conditions
                .crossover
        );
        assert!(
            compute(&s, Some(&counts(500, 500, 11, Some(ts(1)))))
                .conditions
                .crossover
        );
    }

    #[test]
    fn no_exposure_in_the_last_day_is_a_gap_only_after_a_day_of_running() {
        let arms = arms();
        let s = subject(&arms, 23 * HOUR_MICROS);
        assert!(
            !compute(&s, Some(&counts(0, 0, 0, None)))
                .conditions
                .exposure_gap
        );
        let s = subject(&arms, 25 * HOUR_MICROS);
        assert!(
            compute(&s, Some(&counts(0, 0, 0, None)))
                .conditions
                .exposure_gap
        );
        assert!(
            !compute(&s, Some(&counts(1, 1, 0, Some(ts(24 * HOUR_MICROS)))))
                .conditions
                .exposure_gap
        );
    }

    #[test]
    fn the_forecast_is_none_without_recent_traffic_and_the_slowest_arm_decides() {
        let arms = arms();
        let s = subject(&arms, 7 * DAY_MICROS);
        let mut c = counts(8_000, 8_000, 0, Some(s.as_of));
        assert_eq!(compute(&s, Some(&c)).health.forecast_at, None);
        c.daily = vec![
            DailyUnits {
                day: 7,
                variant_key: "A".into(),
                units: 7_000,
            },
            DailyUnits {
                day: 7,
                variant_key: "B".into(),
                units: 3_500,
            },
        ];
        // B needs 2,000 at 500 a day: four days.
        let f = compute(&s, Some(&c)).health.forecast_at.unwrap();
        assert_eq!(f, ts(11 * DAY_MICROS));
    }

    #[test]
    fn without_exposures_only_the_end_date_is_checked() {
        let arms = arms();
        let s = subject(&arms, 15 * DAY_MICROS);
        let c = compute(&s, None);
        assert_eq!(c.health.exposures, ExposureAvailability::Unavailable);
        assert!(c.conditions.end_date && !c.conditions.srm && !c.conditions.exposure_gap);
    }

    #[test]
    fn a_final_run_raises_no_decision_or_gap_conditions() {
        let arms = arms();
        let mut s = subject(&arms, 15 * DAY_MICROS);
        s.is_final = true;
        let c = compute(&s, Some(&counts(10_000, 10_000, 0, None)));
        assert!(c.health.plan_reached);
        assert_eq!(c.conditions, Conditions::default());
    }

    fn three_arms() -> Vec<(String, f64)> {
        vec![("A".into(), 0.5), ("B".into(), 0.5), ("C".into(), 0.0)]
    }

    fn counts3(a: u64, b: u64, c: u64) -> ExposureCounts {
        ExposureCounts {
            units_per_arm: [
                ("A".to_owned(), a),
                ("B".to_owned(), b),
                ("C".to_owned(), c),
            ]
            .into(),
            crossover_units: 0,
            daily: Vec::new(),
            first_exposure_at: Some(ts(15 * DAY_MICROS)),
            last_exposure_at: Some(ts(15 * DAY_MICROS)),
        }
    }

    /// A2-7: a zero-weight arm never gets traffic and must not hold back the plan.
    #[test]
    fn a_zero_weight_arm_does_not_block_progress_or_the_plan() {
        let arms = three_arms();
        let mut s = subject(&arms, 15 * DAY_MICROS);
        s.planned_units_per_arm = Some(1_000);
        let c = compute(&s, Some(&counts3(1_200, 1_200, 0)));
        assert_eq!(c.health.progress, Some(1.0));
        assert!(c.health.plan_reached);
        assert!(
            !c.conditions.end_date,
            "the plan was reached before the end"
        );
        assert!(c.conditions.sample_reached);
    }

    #[test]
    fn the_forecast_ignores_a_zero_weight_arm() {
        let arms = three_arms();
        let s = subject(&arms, 7 * DAY_MICROS);
        let mut c = counts3(8_000, 8_000, 0);
        c.daily = vec![
            DailyUnits {
                day: 7,
                variant_key: "A".into(),
                units: 7_000,
            },
            DailyUnits {
                day: 7,
                variant_key: "B".into(),
                units: 3_500,
            },
        ];
        let f = compute(&s, Some(&c)).health.forecast_at;
        assert_eq!(f, Some(ts(11 * DAY_MICROS)));
    }

    #[test]
    fn exposures_in_a_zero_weight_arm_still_raise_srm() {
        let arms = three_arms();
        let s = subject(&arms, DAY_MICROS);
        let c = compute(&s, Some(&counts3(500, 500, 40)));
        assert!(c.conditions.srm);
        assert_eq!(c.health.arms.len(), 3);
    }
}
