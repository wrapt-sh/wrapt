//! The lifecycle state machine and its guards: pure functions, no storage (ADR-0104 "Lifecycle").
//!
//! `draft → planned → live ⇄ paused`; `live|paused → stopped`; `live → completed`;
//! `stopped|completed → measuring → closed`; an administrator may reopen `stopped → live`. Time
//! never moves a campaign. Repeating an action whose result state is already reached is a no-op.

use wrapt_campaigns_api::{
    CampaignStatus as S, GuardKind, LifecycleAction as A, StopReason, WindowState,
};
use wrapt_core::Date;

use crate::windows::Window;

/// What an action does in a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The campaign moves to this state.
    Move(S),
    /// The result state is already reached: succeed without writing or emitting.
    Noop,
    /// The action changes a record in place and not the state (`correct_verdict`).
    InPlace,
}

/// The effect of `action` on a campaign in `from`, or `None` when the action is illegal there.
pub(crate) const fn step(from: S, action: A) -> Option<Step> {
    use Step::{InPlace, Move, Noop};
    match (action, from) {
        (A::Plan, S::Draft) => Some(Move(S::Planned)),
        (A::Plan, S::Planned) => Some(Noop),
        (A::Launch, S::Planned) => Some(Move(S::Live)),
        (A::Launch | A::Resume, S::Live) => Some(Noop),
        (A::Pause, S::Live) => Some(Move(S::Paused)),
        (A::Pause, S::Paused) => Some(Noop),
        (A::Resume, S::Paused) | (A::Reopen, S::Stopped) => Some(Move(S::Live)),
        (A::Stop, S::Live | S::Paused) => Some(Move(S::Stopped)),
        (A::Stop, S::Stopped) => Some(Noop),
        (A::Complete, S::Live) => Some(Move(S::Completed)),
        (A::Complete, S::Completed) => Some(Noop),
        (A::Measure, S::Stopped | S::Completed) => Some(Move(S::Measuring)),
        (A::Measure, S::Measuring) => Some(Noop),
        (A::Close, S::Measuring) => Some(Move(S::Closed)),
        (A::Close, S::Closed) => Some(Noop),
        (A::CorrectVerdict, S::Closed) => Some(InPlace),
        _ => None,
    }
}

/// Whether an ordinary mutation (a patch, goals, links, spend, readouts, tasks, a lifecycle
/// action) is refused because the campaign is closed. `correct_verdict` is the one exception.
pub(crate) fn closed_refuses(status: S, action: Option<A>) -> bool {
    status == S::Closed && action != Some(A::CorrectVerdict) && !is_noop_on_closed(action)
}

/// A repeated `close` on a closed campaign is an idempotent no-op, not a mutation.
fn is_noop_on_closed(action: Option<A>) -> bool {
    action == Some(A::Close)
}

/// The facts the planning guard reads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PlanFacts<'a> {
    pub(crate) owner_set: bool,
    pub(crate) start: Option<Date>,
    pub(crate) channels: &'a [String],
}

/// Planning needs an owner, a start date and at least one channel.
pub(crate) fn check_plan(f: &PlanFacts<'_>) -> Result<(), GuardKind> {
    if !f.owner_set {
        return Err(GuardKind::Owner);
    }
    if f.start.is_none() {
        return Err(GuardKind::Dates);
    }
    if f.channels.is_empty() {
        return Err(GuardKind::Channels);
    }
    Ok(())
}

/// The facts the launch guard reads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LaunchFacts<'a> {
    pub(crate) has_goal: bool,
    pub(crate) slug: &'a str,
    pub(crate) has_tracked_link: bool,
    pub(crate) not_trackable_reason: Option<&'a str>,
}

/// Launching needs a goal, a valid slug, and a tracked link or a "not trackable" reason.
pub(crate) fn check_launch(f: &LaunchFacts<'_>) -> Result<(), GuardKind> {
    if !f.has_goal {
        return Err(GuardKind::Goal);
    }
    if !crate::slug::valid(f.slug) {
        return Err(GuardKind::Slug);
    }
    let reason = f.not_trackable_reason.is_some_and(|r| !r.trim().is_empty());
    if !f.has_tracked_link && !reason {
        return Err(GuardKind::Tracking);
    }
    Ok(())
}

/// Stopping needs a reason.
pub(crate) const fn check_stop(reason: Option<StopReason>) -> Result<(), GuardKind> {
    if reason.is_some() {
        Ok(())
    } else {
        Err(GuardKind::Reason)
    }
}

/// Closing needs a verdict, and every readout window taken or waived: a window that is neither
/// must be waived with a reason sent along (A5), which the caller turns into waiver rows. Returns
/// the windows to waive.
pub(crate) fn check_close<'a>(
    has_verdict: bool,
    windows: &'a [Window],
    waive_reason: Option<&str>,
) -> Result<Vec<&'a Window>, GuardKind> {
    if !has_verdict {
        return Err(GuardKind::Verdict);
    }
    let open: Vec<&Window> = windows
        .iter()
        .filter(|w| !matches!(w.state, WindowState::Taken | WindowState::Waived))
        .collect();
    if !open.is_empty() && !waive_reason.is_some_and(|r| !r.trim().is_empty()) {
        return Err(GuardKind::Readouts);
    }
    Ok(open)
}

/// The part a caller plays on one campaign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Admin,
    Owner,
    Team,
    Viewer,
}

impl Role {
    /// Owner, team and admin edit.
    pub(crate) const fn edits(self) -> bool {
        !matches!(self, Self::Viewer)
    }
}

/// The lifecycle actions `role` may take in `status`, guards left aside.
pub(crate) fn allowed(status: S, role: Role) -> Vec<A> {
    if !role.edits() {
        return Vec::new();
    }
    let owner_or_admin = matches!(role, Role::Admin | Role::Owner);
    let mut out: Vec<A> = match status {
        S::Draft => vec![A::Plan],
        S::Planned => vec![A::Launch],
        S::Live => vec![A::Pause, A::Stop, A::Complete],
        S::Paused => vec![A::Resume, A::Stop],
        S::Stopped => vec![A::Measure],
        S::Completed => vec![A::Measure],
        S::Measuring => vec![A::Close],
        S::Closed => vec![A::CorrectVerdict],
    };
    out.retain(|a| owner_or_admin || !matches!(a, A::Measure | A::CorrectVerdict));
    if status == S::Stopped && role == Role::Admin {
        out.push(A::Reopen);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::{Window, WindowFacts, derive};
    use wrapt_campaigns_api::CampaignStatus as S;
    use wrapt_campaigns_api::LifecycleAction as A;

    const STATES: [S; 8] = [
        S::Draft,
        S::Planned,
        S::Live,
        S::Paused,
        S::Stopped,
        S::Completed,
        S::Measuring,
        S::Closed,
    ];

    fn d(s: &str) -> Date {
        s.parse().unwrap()
    }

    #[test]
    fn every_state_and_action_pair_is_decided_by_the_table() {
        use Step::{InPlace, Move, Noop};
        // (action, [(from, step)]): every pair not listed is illegal.
        let table: &[(A, &[(S, Step)])] = &[
            (A::Plan, &[(S::Draft, Move(S::Planned)), (S::Planned, Noop)]),
            (A::Launch, &[(S::Planned, Move(S::Live)), (S::Live, Noop)]),
            (A::Pause, &[(S::Live, Move(S::Paused)), (S::Paused, Noop)]),
            (A::Resume, &[(S::Paused, Move(S::Live)), (S::Live, Noop)]),
            (
                A::Stop,
                &[
                    (S::Live, Move(S::Stopped)),
                    (S::Paused, Move(S::Stopped)),
                    (S::Stopped, Noop),
                ],
            ),
            (
                A::Complete,
                &[(S::Live, Move(S::Completed)), (S::Completed, Noop)],
            ),
            (
                A::Measure,
                &[
                    (S::Stopped, Move(S::Measuring)),
                    (S::Completed, Move(S::Measuring)),
                    (S::Measuring, Noop),
                ],
            ),
            (
                A::Close,
                &[(S::Measuring, Move(S::Closed)), (S::Closed, Noop)],
            ),
            (A::Reopen, &[(S::Stopped, Move(S::Live))]),
            (A::CorrectVerdict, &[(S::Closed, InPlace)]),
        ];
        assert_eq!(table.len(), A::ALL.len());
        for (action, legal) in table {
            for from in STATES {
                let expected = legal.iter().find(|(s, _)| *s == from).map(|(_, st)| *st);
                assert_eq!(step(from, *action), expected, "{action} from {from}");
            }
        }
    }

    #[test]
    fn closed_refuses_everything_but_the_verdict_correction_and_a_repeated_close() {
        for action in A::ALL {
            let refused = closed_refuses(S::Closed, Some(*action));
            assert_eq!(
                refused,
                !matches!(action, A::CorrectVerdict | A::Close),
                "{action}"
            );
        }
        assert!(closed_refuses(S::Closed, None), "a patch is refused");
        for s in STATES.into_iter().filter(|s| *s != S::Closed) {
            assert!(!closed_refuses(s, None));
        }
    }

    #[test]
    fn planning_needs_owner_dates_and_channels_in_that_order() {
        let ch = vec!["linkedin".to_owned()];
        let ok = PlanFacts {
            owner_set: true,
            start: Some(d("2026-11-10")),
            channels: &ch,
        };
        assert_eq!(check_plan(&ok), Ok(()));
        assert_eq!(
            check_plan(&PlanFacts {
                owner_set: false,
                start: None,
                channels: &[]
            }),
            Err(GuardKind::Owner)
        );
        assert_eq!(
            check_plan(&PlanFacts { start: None, ..ok }),
            Err(GuardKind::Dates)
        );
        assert_eq!(
            check_plan(&PlanFacts {
                channels: &[],
                ..ok
            }),
            Err(GuardKind::Channels)
        );
    }

    #[test]
    fn launching_needs_goal_slug_and_tracking_or_a_reason() {
        let ok = LaunchFacts {
            has_goal: true,
            slug: "spring-webinar",
            has_tracked_link: true,
            not_trackable_reason: None,
        };
        assert_eq!(check_launch(&ok), Ok(()));
        assert_eq!(
            check_launch(&LaunchFacts {
                has_goal: false,
                ..ok
            }),
            Err(GuardKind::Goal)
        );
        assert_eq!(
            check_launch(&LaunchFacts { slug: "ab", ..ok }),
            Err(GuardKind::Slug)
        );
        let untracked = LaunchFacts {
            has_tracked_link: false,
            ..ok
        };
        assert_eq!(check_launch(&untracked), Err(GuardKind::Tracking));
        let blank = LaunchFacts {
            not_trackable_reason: Some("  "),
            ..untracked
        };
        assert_eq!(check_launch(&blank), Err(GuardKind::Tracking));
        let reasoned = LaunchFacts {
            not_trackable_reason: Some("Printed flyers"),
            ..untracked
        };
        assert_eq!(check_launch(&reasoned), Ok(()));
    }

    #[test]
    fn stopping_needs_a_reason() {
        assert_eq!(check_stop(None), Err(GuardKind::Reason));
        assert_eq!(check_stop(Some(StopReason::Budget)), Ok(()));
    }

    fn windows_at(today: &str, taken: &[wrapt_campaigns_api::WindowKey]) -> Vec<Window> {
        let facts = WindowFacts {
            start: Some(d("2026-01-01")),
            launched: Some(d("2026-01-01")),
            stopped: Some(d("2026-02-01")),
            completed: None,
        };
        let rows: Vec<_> = taken
            .iter()
            .map(|k| crate::windows::Taken {
                key: *k,
                kind: wrapt_campaigns_api::ReadoutKind::Human,
                at: "2026-03-01T00:00:00Z".parse().unwrap(),
                id: uuid::Uuid::nil(),
                base: if matches!(
                    k,
                    wrapt_campaigns_api::WindowKey::Launch30
                        | wrapt_campaigns_api::WindowKey::Launch90
                ) {
                    d("2026-01-01")
                } else {
                    d("2026-02-01")
                },
            })
            .collect();
        derive(&facts, &rows, d(today))
    }

    #[test]
    fn closing_needs_a_verdict_then_every_window_taken_or_waived() {
        use wrapt_campaigns_api::WindowKey as W;
        let all = windows_at(
            "2026-12-31",
            &[W::Launch30, W::Launch90, W::Stop30, W::Stop90],
        );
        assert_eq!(
            check_close(false, &all, None).unwrap_err(),
            GuardKind::Verdict
        );
        assert!(check_close(true, &all, None).unwrap().is_empty());
        let some = windows_at("2026-12-31", &[W::Launch30]);
        assert_eq!(
            check_close(true, &some, None).unwrap_err(),
            GuardKind::Readouts
        );
        assert_eq!(
            check_close(true, &some, Some("  ")).unwrap_err(),
            GuardKind::Readouts
        );
        let to_waive = check_close(true, &some, Some("Too small")).unwrap();
        assert_eq!(to_waive.len(), 3);
    }

    #[test]
    fn allowed_actions_follow_state_and_role() {
        let a = |s, r| allowed(s, r);
        assert_eq!(a(S::Draft, Role::Owner), vec![A::Plan]);
        assert_eq!(a(S::Planned, Role::Team), vec![A::Launch]);
        assert_eq!(
            a(S::Live, Role::Admin),
            vec![A::Pause, A::Stop, A::Complete]
        );
        assert_eq!(a(S::Paused, Role::Owner), vec![A::Resume, A::Stop]);
        assert_eq!(a(S::Stopped, Role::Team), Vec::<A>::new());
        assert_eq!(a(S::Stopped, Role::Owner), vec![A::Measure]);
        assert_eq!(a(S::Stopped, Role::Admin), vec![A::Measure, A::Reopen]);
        assert_eq!(a(S::Completed, Role::Owner), vec![A::Measure]);
        assert_eq!(a(S::Measuring, Role::Team), vec![A::Close]);
        assert_eq!(a(S::Closed, Role::Team), Vec::<A>::new());
        assert_eq!(a(S::Closed, Role::Owner), vec![A::CorrectVerdict]);
        for s in STATES {
            assert!(a(s, Role::Viewer).is_empty(), "{s}");
        }
    }

    #[test]
    fn every_allowed_action_is_legal_in_its_state() {
        for s in STATES {
            for r in [Role::Admin, Role::Owner, Role::Team] {
                for action in allowed(s, r) {
                    assert!(
                        matches!(step(s, action), Some(Step::Move(_) | Step::InPlace)),
                        "{action} in {s}"
                    );
                }
            }
        }
    }
}
