//! Pacing (plan CM3a decision 13, ADR-0105): where the goal stands against a curve from launch to
//! the due date. Pure: days are whole numbers (days since any fixed epoch), paused days are
//! excluded from the curve, the thresholds are parameters (settings `campaigns.pacing.*`).

use wrapt_campaigns_api::{Direction, PacingLabel as Label};

/// The shape of the expected value over the active days.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Curve {
    /// An even share every active day.
    Linear,
    /// One weight per week of active days (week 1 first); weights are normalised over the weeks
    /// the period has, weeks without a weight count zero. All-zero weights fall back to linear.
    Weekly(Vec<f64>),
}

/// The label thresholds, in percent of the expected value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Thresholds {
    /// Above this the campaign is ahead.
    pub(crate) ahead_pct: f64,
    /// Below this the campaign is behind.
    pub(crate) behind_pct: f64,
}

/// What pacing needs.
#[derive(Debug, Clone)]
pub(crate) struct PacingInput<'a> {
    /// The launch day.
    pub(crate) launched: i64,
    /// The due day, counted in the period.
    pub(crate) due: i64,
    /// Today.
    pub(crate) today: i64,
    /// Pauses as `(first paused day, resumed day)`; the resumed day is active again, `None` is
    /// still paused.
    pub(crate) paused: &'a [(i64, Option<i64>)],
    /// The goal target.
    pub(crate) target: f64,
    /// The measured value, `None` before the first attributed event.
    pub(crate) current: Option<f64>,
    /// Which way the metric must move.
    pub(crate) direction: Direction,
    /// The curve.
    pub(crate) curve: &'a Curve,
    /// The label thresholds.
    pub(crate) thresholds: Thresholds,
}

/// The pacing figures.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PacingResult {
    pub(crate) label: Label,
    /// The target times the curve today.
    pub(crate) expected_today: f64,
    pub(crate) current: f64,
    /// Current over expected (expected over current for `down`); `None` when undefined.
    pub(crate) ratio: Option<f64>,
    /// The current rate extended to the due day, a projection.
    pub(crate) forecast: Option<f64>,
    /// Paused days between launch and today (capped at the due day).
    pub(crate) paused_days: i64,
}

fn is_paused(day: i64, paused: &[(i64, Option<i64>)], today: i64) -> bool {
    paused
        .iter()
        .any(|&(from, to)| day >= from && day < to.unwrap_or(today.saturating_add(1)))
}

/// The share of the target that is due after `elapsed` of `total` active days.
fn share(curve: &Curve, elapsed: i64, total: i64) -> f64 {
    if total <= 0 {
        return 1.0;
    }
    let elapsed = elapsed.clamp(0, total);
    if let Curve::Weekly(weights) = curve {
        let weeks = usize::try_from((total + 6) / 7).unwrap_or(0);
        let used: Vec<f64> = (0..weeks)
            .map(|w| weights.get(w).copied().unwrap_or(0.0).max(0.0))
            .collect();
        let sum: f64 = used.iter().sum();
        if sum > 0.0 {
            let mut acc = 0.0;
            for (w, weight) in used.iter().enumerate() {
                let start = (w as i64) * 7;
                let len = (total - start).min(7);
                let done = (elapsed - start).clamp(0, len);
                acc += weight / sum * (done as f64 / len as f64);
            }
            return acc;
        }
    }
    elapsed as f64 / total as f64
}

/// Computes pacing.
pub(crate) fn pace(input: &PacingInput<'_>) -> PacingResult {
    let (launched, due, today) = (input.launched, input.due.max(input.launched), input.today);
    let active_in = |to: i64| {
        (launched..=to)
            .filter(|&d| !is_paused(d, input.paused, today))
            .count() as i64
    };
    // The period length does not shrink while a pause is open: an open pause counts as its first
    // day only, so the curve stands still until the resume (CMP-FR-07).
    let total = (launched..=due)
        .filter(|&d| {
            !input
                .paused
                .iter()
                .any(|&(from, to)| d >= from && d < to.unwrap_or(from.saturating_add(1)))
        })
        .count() as i64;
    let upto = today.min(due);
    let elapsed = if today < launched { 0 } else { active_in(upto) };
    let paused_days = if today < launched {
        0
    } else {
        (upto - launched + 1) - elapsed
    };
    let fraction = if today > due {
        1.0
    } else {
        share(input.curve, elapsed, total)
    };
    let expected_today = input.target * fraction;
    let Some(current) = input.current else {
        return PacingResult {
            label: Label::NoData,
            expected_today,
            current: 0.0,
            ratio: None,
            forecast: None,
            paused_days,
        };
    };
    let up = input.direction == Direction::Up;
    // Percent first, so a value exactly on a threshold is not pushed over it by rounding.
    let percent = if up {
        (expected_today > 0.0).then(|| current * 100.0 / expected_today)
    } else {
        (current > 0.0).then(|| expected_today * 100.0 / current)
    };
    let ratio = percent.map(|p| p / 100.0);
    let label = match percent {
        Some(pct) => {
            if pct > input.thresholds.ahead_pct {
                Label::Ahead
            } else if pct < input.thresholds.behind_pct {
                Label::Behind
            } else {
                Label::OnPace
            }
        }
        // Nothing expected yet (up), or nothing measured at all (down): the best possible side.
        None if up => {
            if current > 0.0 {
                Label::Ahead
            } else {
                Label::OnPace
            }
        }
        None => Label::Ahead,
    };
    let forecast = if today >= due {
        Some(current)
    } else if fraction > 0.0 {
        Some(current / fraction)
    } else {
        None
    };
    PacingResult {
        label,
        expected_today,
        current,
        ratio,
        forecast,
        paused_days,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Thresholds = Thresholds {
        ahead_pct: 110.0,
        behind_pct: 90.0,
    };

    fn run(
        today: i64,
        paused: &[(i64, Option<i64>)],
        current: Option<f64>,
        direction: Direction,
        curve: &Curve,
    ) -> PacingResult {
        // Launch on day 0, due on day 9: ten active days, target 100.
        pace(&PacingInput {
            launched: 0,
            due: 9,
            today,
            paused,
            target: 100.0,
            current,
            direction,
            curve,
            thresholds: T,
        })
    }

    #[test]
    fn linear_expected_grows_evenly_and_ends_at_target() {
        let up = Direction::Up;
        assert_eq!(
            run(0, &[], Some(10.0), up, &Curve::Linear).expected_today,
            10.0
        );
        assert_eq!(
            run(4, &[], Some(50.0), up, &Curve::Linear).expected_today,
            50.0
        );
        assert_eq!(
            run(9, &[], Some(100.0), up, &Curve::Linear).expected_today,
            100.0
        );
        assert_eq!(
            run(30, &[], Some(100.0), up, &Curve::Linear).expected_today,
            100.0
        );
        assert_eq!(
            run(-3, &[], Some(0.0), up, &Curve::Linear).expected_today,
            0.0
        );
    }

    #[test]
    fn boundaries_at_ninety_and_one_ten_are_on_pace() {
        let up = Direction::Up;
        // Expected 50 on day 4: 55 is exactly 110 %, 45 is exactly 90 %.
        assert_eq!(
            run(4, &[], Some(55.0), up, &Curve::Linear).label,
            Label::OnPace
        );
        assert_eq!(
            run(4, &[], Some(45.0), up, &Curve::Linear).label,
            Label::OnPace
        );
        assert_eq!(
            run(4, &[], Some(55.5), up, &Curve::Linear).label,
            Label::Ahead
        );
        assert_eq!(
            run(4, &[], Some(44.5), up, &Curve::Linear).label,
            Label::Behind
        );
        assert_eq!(
            run(4, &[], Some(50.0), up, &Curve::Linear).label,
            Label::OnPace
        );
    }

    #[test]
    fn thresholds_are_parameters() {
        let r = pace(&PacingInput {
            launched: 0,
            due: 9,
            today: 4,
            paused: &[],
            target: 100.0,
            current: Some(52.0),
            direction: Direction::Up,
            curve: &Curve::Linear,
            thresholds: Thresholds {
                ahead_pct: 102.0,
                behind_pct: 98.0,
            },
        });
        assert_eq!(r.label, Label::Ahead);
    }

    #[test]
    fn no_data_before_the_first_attributed_event() {
        let r = run(4, &[], None, Direction::Up, &Curve::Linear);
        assert_eq!(r.label, Label::NoData);
        assert_eq!(r.ratio, None);
        assert_eq!(r.forecast, None);
        assert_eq!(r.expected_today, 50.0);
        // A measured zero is data.
        assert_eq!(
            run(4, &[], Some(0.0), Direction::Up, &Curve::Linear).label,
            Label::Behind
        );
    }

    #[test]
    fn paused_days_are_excluded_from_the_curve() {
        // Days 2..4 paused (resumed on day 4): eight active days; on day 5 four active days are
        // done (0, 1, 4, 5) so expected is 4/8 of the target.
        let paused = [(2, Some(4))];
        let r = run(5, &paused, Some(50.0), Direction::Up, &Curve::Linear);
        assert_eq!(r.expected_today, 50.0);
        assert_eq!(r.paused_days, 2);
        assert_eq!(r.label, Label::OnPace);
        // Still paused today: the clock stands still.
        let open = [(3, None)];
        let r = run(6, &open, Some(30.0), Direction::Up, &Curve::Linear);
        assert_eq!(r.paused_days, 4);
        // The curve is frozen while paused: the same figure on every paused day (3 of 9 active
        // days, counting the first paused day only), not a rising one.
        let at = |today| run(today, &open, Some(30.0), Direction::Up, &Curve::Linear);
        let first = at(3).expected_today;
        assert!((first - 100.0 / 3.0).abs() < 1e-9);
        for day in 4..=9 {
            assert_eq!(at(day).expected_today, first, "day {day}");
        }
        // A closed pause, then the same day count after it resumes.
        let closed = [(3, Some(6))];
        let r = run(6, &closed, Some(30.0), Direction::Up, &Curve::Linear);
        assert!((r.expected_today - 400.0 / 7.0).abs() < 1e-9);
    }

    #[test]
    fn weekly_weights_shape_the_curve() {
        // Fourteen days (0..=13), two weeks, weights 1 and 3: a quarter is due after week one.
        let curve = Curve::Weekly(vec![1.0, 3.0]);
        let at = |today| {
            pace(&PacingInput {
                launched: 0,
                due: 13,
                today,
                paused: &[],
                target: 100.0,
                current: Some(0.0),
                direction: Direction::Up,
                curve: &curve,
                thresholds: T,
            })
            .expected_today
        };
        assert!((at(6) - 25.0).abs() < 1e-9);
        assert!((at(13) - 100.0).abs() < 1e-9);
        assert!((at(9) - (25.0 + 75.0 * 3.0 / 7.0)).abs() < 1e-9);
        // Missing weeks count zero; all-zero falls back to linear.
        let all_zero = Curve::Weekly(vec![0.0]);
        let r = run(4, &[], Some(50.0), Direction::Up, &all_zero);
        assert_eq!(r.expected_today, 50.0);
    }

    #[test]
    fn direction_down_inverts_the_comparison() {
        // Target 100 for a metric that must come down: a lower value than expected is ahead.
        let down = Direction::Down;
        assert_eq!(
            run(4, &[], Some(40.0), down, &Curve::Linear).label,
            Label::Ahead
        );
        assert_eq!(
            run(4, &[], Some(50.0), down, &Curve::Linear).label,
            Label::OnPace
        );
        assert_eq!(
            run(4, &[], Some(60.0), down, &Curve::Linear).label,
            Label::Behind
        );
        assert_eq!(
            run(4, &[], Some(0.0), down, &Curve::Linear).label,
            Label::Ahead
        );
    }

    #[test]
    fn forecast_extends_the_rate_to_the_due_day() {
        // Half the period gone with 20 done projects 40; paused days do not count as time.
        let r = run(4, &[], Some(20.0), Direction::Up, &Curve::Linear);
        assert_eq!(r.forecast, Some(40.0));
        let r = run(9, &[], Some(77.0), Direction::Up, &Curve::Linear);
        assert_eq!(r.forecast, Some(77.0));
        let r = run(-1, &[], Some(0.0), Direction::Up, &Curve::Linear);
        assert_eq!(r.forecast, None);
    }
}
