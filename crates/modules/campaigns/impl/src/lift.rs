//! The lift of a linked A/B test (plan CM7a 2.5): the primary metric's one treatment
//! against control, from the latest decision-grade snapshot, else the latest interim one. A
//! sample ratio mismatch, several treatments, no results or no primary metric withhold the figure
//! and say why. Pure.

use wrapt_campaigns_api::{CampaignLift, CampaignLiftUnavailable};

use crate::ports::{ResultsFacts, SnapshotFacts};

/// The lift to show, or why there is none.
pub(crate) fn lift_of(r: &ResultsFacts) -> Result<CampaignLift, CampaignLiftUnavailable> {
    use CampaignLiftUnavailable::{MultipleTreatments, NoPrimaryMetric, NoResults, Srm};
    if !r.has_primary {
        return Err(NoPrimaryMetric);
    }
    if r.snapshots.is_empty() {
        return Err(NoResults);
    }
    if r.srm {
        return Err(Srm);
    }
    let newest = |grade: bool| -> Option<&SnapshotFacts> {
        r.snapshots
            .iter()
            .filter(|s| s.decision_grade == grade)
            .max_by_key(|s| s.computed_at)
    };
    let (snapshot, interim) = match newest(true) {
        Some(s) => (s, false),
        None => (newest(false).ok_or(NoResults)?, true),
    };
    let metric = snapshot.primary_metric.clone().ok_or(NoResults)?;
    if snapshot.treatments.len() > 1 {
        return Err(MultipleTreatments);
    }
    let t = snapshot.treatments.first().ok_or(NoResults)?;
    let (Some(lift), Some(ci_low), Some(ci_high)) = (t.lift, t.ci_low, t.ci_high) else {
        return Err(NoResults);
    };
    Ok(CampaignLift {
        metric,
        variant: t.variant.clone(),
        relative_lift: lift,
        ci_low,
        ci_high,
        level: r.level,
        interim,
        label: "causal".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::TreatmentFacts;

    fn snap(grade: bool, at: &str, lifts: &[f64]) -> SnapshotFacts {
        SnapshotFacts {
            decision_grade: grade,
            computed_at: at.parse().unwrap(),
            primary_metric: Some("Signup rate".into()),
            treatments: lifts
                .iter()
                .enumerate()
                .map(|(i, l)| TreatmentFacts {
                    variant: char::from(b'B' + u8::try_from(i).unwrap()).to_string(),
                    lift: Some(*l),
                    ci_low: Some(l - 0.05),
                    ci_high: Some(l + 0.05),
                })
                .collect(),
        }
    }

    fn facts(snapshots: Vec<SnapshotFacts>) -> ResultsFacts {
        ResultsFacts {
            has_primary: true,
            srm: false,
            level: 0.95,
            snapshots,
        }
    }

    #[test]
    fn the_decision_grade_snapshot_wins_over_a_later_interim_one() {
        let r = facts(vec![
            snap(true, "2026-10-20T00:00:00Z", &[0.10]),
            snap(false, "2026-10-25T00:00:00Z", &[0.30]),
        ]);
        let l = lift_of(&r).unwrap();
        assert!((l.relative_lift - 0.10).abs() < 1e-9);
        assert!(!l.interim);
        assert_eq!((l.variant.as_str(), l.level), ("B", 0.95));
    }

    /// The app's adapter adds the decision's frozen snapshot (`decision_snapshot`) to
    /// the list, so a decided test keeps its decision-grade figure after a refresh. Without
    /// one, what is left is shown as interim, never as the frozen result.
    #[test]
    fn a_refresh_after_the_decision_leaves_an_interim_figure_labelled_interim() {
        let r = facts(vec![snap(false, "2026-10-26T00:00:00Z", &[0.12])]);
        assert!(lift_of(&r).unwrap().interim);
    }

    #[test]
    fn the_level_is_the_experiments_not_a_constant() {
        let mut r = facts(vec![snap(true, "2026-10-20T00:00:00Z", &[0.10])]);
        r.level = 0.90;
        assert!((lift_of(&r).unwrap().level - 0.90).abs() < 1e-12);
    }

    #[test]
    fn without_a_decision_grade_snapshot_the_latest_interim_is_flagged() {
        let r = facts(vec![
            snap(false, "2026-10-20T00:00:00Z", &[0.10]),
            snap(false, "2026-10-25T00:00:00Z", &[0.30]),
        ]);
        let l = lift_of(&r).unwrap();
        assert!((l.relative_lift - 0.30).abs() < 1e-9);
        assert!(l.interim);
    }

    #[test]
    fn the_figure_is_withheld_and_says_why() {
        use CampaignLiftUnavailable::{MultipleTreatments, NoPrimaryMetric, NoResults, Srm};
        let good = snap(true, "2026-10-20T00:00:00Z", &[0.1]);
        assert_eq!(lift_of(&facts(vec![])), Err(NoResults));
        let mut r = facts(vec![good.clone()]);
        r.srm = true;
        assert_eq!(lift_of(&r), Err(Srm));
        let r = facts(vec![snap(true, "2026-10-20T00:00:00Z", &[0.1, 0.2])]);
        assert_eq!(lift_of(&r), Err(MultipleTreatments));
        let mut r = facts(vec![good]);
        r.has_primary = false;
        assert_eq!(lift_of(&r), Err(NoPrimaryMetric));
        let mut s = snap(true, "2026-10-20T00:00:00Z", &[0.1]);
        s.treatments[0].lift = None;
        assert_eq!(lift_of(&facts(vec![s])), Err(NoResults));
    }
}
