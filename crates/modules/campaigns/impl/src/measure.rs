//! Evaluation rules of CM3a that need no I/O (plan decisions 4, 11, 13 and 16): which touched
//! persons a model credits, the retraction correction, window bounds, the guardrail test, the
//! impact version rule and the shape of the frozen snapshot. The service (`service/measurement`)
//! fetches the inputs and calls these.

use std::collections::BTreeSet;

use wrapt_campaigns_api::{Basis, Direction, GoalModel, WindowKey};
use wrapt_core::{Date, Timestamp};

use crate::lead_repo::LeadRow;
use crate::leads::{LinkIn, TouchedIn};
use crate::ports::{ImpactFigures, TouchedPerson};

/// Days of baseline before launch for secondary metrics and guardrails.
pub(crate) const BASELINE_DAYS: i64 = 28;

/// Whether the model credits the campaign for this person.
pub(crate) fn credits(model: GoalModel, p: &TouchedPerson) -> bool {
    match model {
        GoalModel::First => p.sourced,
        GoalModel::Influenced => p.influenced,
        GoalModel::LastNonDirect => p.last_non_direct,
        GoalModel::Observational => false,
    }
}

/// The link rows as the totals rules read them; a basis this build does not know is left out.
pub(crate) fn links_in(rows: &[LeadRow]) -> Vec<LinkIn> {
    rows.iter()
        .filter_map(|r| {
            Some(LinkIn {
                person_key: r.person_key.clone(),
                basis: Basis::parse(&r.basis)?,
                retracted: r.retracted_at.is_some(),
            })
        })
        .collect()
}

pub(crate) fn touched_in(people: &[TouchedPerson]) -> Vec<TouchedIn> {
    people
        .iter()
        .map(|p| TouchedIn {
            person_key: p.person_key.clone(),
            sourced: p.sourced,
            influenced: p.influenced,
            last_non_direct: p.last_non_direct,
        })
        .collect()
}

/// People whose automatic touch was retracted and has no active touch row: the suppressed ones.
pub(crate) fn suppressed_people(rows: &[LeadRow]) -> BTreeSet<String> {
    let active: BTreeSet<&str> = rows
        .iter()
        .filter(|r| r.basis == "touch" && r.retracted_at.is_none())
        .map(|r| r.person_key.as_str())
        .collect();
    rows.iter()
        .filter(|r| r.basis == "touch" && r.retracted_at.is_some())
        .map(|r| r.person_key.as_str())
        .filter(|k| !active.contains(k))
        .map(str::to_owned)
        .collect()
}

/// How many of the analytics persons the model counts are suppressed by a retraction: the
/// amount to take off the aggregate value.
pub(crate) fn correction(
    model: GoalModel,
    people: &[TouchedPerson],
    suppressed: &BTreeSet<String>,
) -> i64 {
    let n = people
        .iter()
        .filter(|p| credits(model, p))
        .filter(|p| {
            p.person_key
                .as_ref()
                .is_some_and(|k| suppressed.contains(k))
        })
        .count();
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The count the lead list gives for the model, suppressed people left out.
pub(crate) fn listed(
    model: GoalModel,
    people: &[TouchedPerson],
    suppressed: &BTreeSet<String>,
) -> i64 {
    let n = people
        .iter()
        .filter(|p| credits(model, p))
        .filter(|p| {
            !p.person_key
                .as_ref()
                .is_some_and(|k| suppressed.contains(k))
        })
        .count();
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The UTC day number of a date (days since 1970-01-01).
pub(crate) fn day_number(d: Date) -> i64 {
    jiff::civil::date(1970, 1, 1)
        .until(d.as_jiff())
        .map_or(0, |s| i64::from(s.get_days()))
}

pub(crate) fn plus_days(ts: Timestamp, days: i64) -> Timestamp {
    ts.as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(days.saturating_mul(86_400)))
        .map_or(ts, Timestamp::from_jiff)
}

/// The range a window's goal value counts over: from the launch to the window's end, capped at
/// `now`. A stop never caps it (results keep arriving after it, plan decision 11). `None` when
/// the window's base has not happened.
pub(crate) fn window_bounds(
    launched: Option<Timestamp>,
    stopped_or_completed: Option<Timestamp>,
    key: WindowKey,
    now: Timestamp,
) -> Option<(Timestamp, Timestamp)> {
    let from = launched?;
    let (base, days) = match key {
        WindowKey::Launch30 => (from, 30),
        WindowKey::Launch90 => (from, 90),
        WindowKey::Stop30 => (stopped_or_completed?, 30),
        WindowKey::Stop90 => (stopped_or_completed?, 90),
    };
    Some((from, plus_days(base, days).min(now)))
}

/// Whether a guardrail metric is worse than its baseline by more than the tolerance.
pub(crate) fn guardrail_breached(
    direction: Direction,
    current: Option<f64>,
    baseline: Option<f64>,
    tolerance_pct: f64,
) -> bool {
    let (Some(c), Some(b)) = (current, baseline) else {
        return false;
    };
    if !c.is_finite() || !b.is_finite() {
        return false;
    }
    let slack = b.abs() * tolerance_pct / 100.0;
    match direction {
        Direction::Up => c < b - slack,
        Direction::Down => c > b + slack,
    }
}

/// The analytics estimate as Campaigns reports it: an estimate made for another version of the
/// metric than the goal's pin is never shown as a number.
pub(crate) fn impact_for_pin(mut figures: ImpactFigures, pinned: Option<i32>) -> ImpactFigures {
    if let (Some(used), Some(pin)) = (figures.metric_version, pinned)
        && used != pin
    {
        figures.estimate = None;
        figures.ci_low = None;
        figures.ci_high = None;
        figures.status = "version_mismatch".to_owned();
    }
    figures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(key: Option<&str>, s: bool, i: bool, l: bool) -> TouchedPerson {
        TouchedPerson {
            person_key: key.map(str::to_owned),
            converted_at: "2026-11-10T00:00:00Z".parse().unwrap(),
            first_touch_at: "2026-11-01T00:00:00Z".parse().unwrap(),
            last_touch_at: "2026-11-09T00:00:00Z".parse().unwrap(),
            touch_count: 2,
            sourced: s,
            influenced: i,
            last_non_direct: l,
        }
    }

    #[test]
    fn a_model_credits_only_its_own_flag() {
        let p = person(Some("P-1"), false, true, false);
        assert!(!credits(GoalModel::First, &p));
        assert!(credits(GoalModel::Influenced, &p));
        assert!(!credits(GoalModel::LastNonDirect, &p));
        assert!(!credits(GoalModel::Observational, &p));
    }

    #[test]
    fn a_suppressed_person_is_corrected_out_per_model() {
        let people = vec![
            person(Some("P-1"), true, true, true),
            person(Some("P-2"), false, true, false),
            person(None, true, true, true),
        ];
        let suppressed: BTreeSet<String> = ["P-1".to_owned(), "P-2".to_owned()].into();
        assert_eq!(correction(GoalModel::First, &people, &suppressed), 1);
        assert_eq!(correction(GoalModel::Influenced, &people, &suppressed), 2);
        assert_eq!(listed(GoalModel::Influenced, &people, &suppressed), 1);
        assert_eq!(
            correction(GoalModel::Observational, &people, &suppressed),
            0
        );
    }

    #[test]
    fn windows_count_from_the_launch_and_a_stop_never_caps_them() {
        let l: Timestamp = "2026-11-01T00:00:00Z".parse().unwrap();
        let stop: Timestamp = "2026-11-05T00:00:00Z".parse().unwrap();
        let now: Timestamp = "2026-12-20T00:00:00Z".parse().unwrap();
        let (from, to) = window_bounds(Some(l), Some(stop), WindowKey::Launch30, now).unwrap();
        assert_eq!(from, l);
        assert_eq!(to.to_string(), "2026-12-01T00:00:00Z");
        let (_, to) = window_bounds(Some(l), Some(stop), WindowKey::Launch90, now).unwrap();
        assert_eq!(to, now, "capped at today");
        let (_, to) = window_bounds(Some(l), Some(stop), WindowKey::Stop30, now).unwrap();
        assert_eq!(to.to_string(), "2026-12-05T00:00:00Z");
        assert!(window_bounds(Some(l), None, WindowKey::Stop30, now).is_none());
        assert!(window_bounds(None, None, WindowKey::Launch30, now).is_none());
    }

    #[test]
    fn a_guardrail_breaches_only_past_the_tolerance_in_its_direction() {
        assert!(guardrail_breached(
            Direction::Up,
            Some(85.0),
            Some(100.0),
            10.0
        ));
        assert!(!guardrail_breached(
            Direction::Up,
            Some(90.0),
            Some(100.0),
            10.0
        ));
        assert!(!guardrail_breached(
            Direction::Up,
            Some(150.0),
            Some(100.0),
            10.0
        ));
        assert!(guardrail_breached(
            Direction::Down,
            Some(115.0),
            Some(100.0),
            10.0
        ));
        assert!(!guardrail_breached(
            Direction::Down,
            Some(50.0),
            Some(100.0),
            10.0
        ));
        assert!(!guardrail_breached(Direction::Up, None, Some(100.0), 10.0));
        assert!(!guardrail_breached(Direction::Up, Some(1.0), None, 10.0));
    }

    #[test]
    fn an_estimate_for_another_metric_version_is_never_a_number() {
        let figures = || ImpactFigures {
            metric_version: Some(2),
            estimate: Some(4.0),
            ci_low: Some(1.0),
            ci_high: Some(7.0),
            status: "ok".into(),
            flags: vec![],
        };
        let same = impact_for_pin(figures(), Some(2));
        assert_eq!(same.estimate, Some(4.0));
        let other = impact_for_pin(figures(), Some(1));
        assert_eq!(other.status, "version_mismatch");
        assert!(other.estimate.is_none() && other.ci_low.is_none() && other.ci_high.is_none());
        assert_eq!(impact_for_pin(figures(), None).estimate, Some(4.0));
    }

    #[test]
    fn day_numbers_count_from_the_epoch() {
        assert_eq!(day_number("1970-01-02".parse().unwrap()), 1);
        assert_eq!(
            day_number("2026-11-02".parse().unwrap()) - day_number("2026-11-01".parse().unwrap()),
            1
        );
    }
}
