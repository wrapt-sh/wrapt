//! Pure task workflow and timestamp rules (ADR-0030, plan D3).

use wrapt_core::{FieldError, Timestamp};
use wrapt_tasks_api::{CancelReason, TaskStatus};

/// The workflow projection, independent of storage and authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct State {
    pub(crate) status: TaskStatus,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) completed_at: Option<Timestamp>,
    pub(crate) canceled_at: Option<Timestamp>,
    pub(crate) cancel_reason: Option<CancelReason>,
}

fn refused_status() -> FieldError {
    FieldError::new(
        "/status",
        "invalid_transition",
        "Suggestions can only be created, accepted, dismissed or restored.",
    )
}

fn reason_error() -> FieldError {
    FieldError::new(
        "/cancel_reason",
        "invalid_reason",
        "Cancellation requires a reason valid for this task's origin; other statuses cannot have one.",
    )
}

impl State {
    pub(crate) fn create(
        status: TaskStatus,
        reason: Option<CancelReason>,
        suggestion: bool,
        now: Timestamp,
    ) -> Result<Self, FieldError> {
        if (status == TaskStatus::Suggested) != suggestion {
            return Err(refused_status());
        }
        Self {
            status,
            started_at: None,
            completed_at: None,
            canceled_at: None,
            cancel_reason: None,
        }
        .enter(status, reason, suggestion, now)
    }

    fn enter(
        &self,
        status: TaskStatus,
        reason: Option<CancelReason>,
        suggestion: bool,
        now: Timestamp,
    ) -> Result<Self, FieldError> {
        if status == TaskStatus::Canceled {
            let valid = reason.is_some_and(|r| {
                if suggestion {
                    matches!(
                        r,
                        CancelReason::Dismissed
                            | CancelReason::Superseded
                            | CancelReason::Stale
                            | CancelReason::Duplicate
                    )
                } else {
                    matches!(
                        r,
                        CancelReason::WontDo | CancelReason::Duplicate | CancelReason::Obsolete
                    )
                }
            });
            if !valid {
                return Err(reason_error());
            }
        } else if reason.is_some() {
            return Err(reason_error());
        }
        Ok(Self {
            status,
            started_at: self.started_at.or_else(|| {
                matches!(status, TaskStatus::InProgress | TaskStatus::InReview).then_some(now)
            }),
            completed_at: if status == TaskStatus::Done {
                self.completed_at.or(Some(now))
            } else {
                None
            },
            canceled_at: if status == TaskStatus::Canceled {
                self.canceled_at.or(Some(now))
            } else {
                None
            },
            cancel_reason: reason,
        })
    }

    pub(crate) fn change(
        &self,
        status: TaskStatus,
        reason: Option<CancelReason>,
        suggestion: bool,
        now: Timestamp,
    ) -> Result<Self, FieldError> {
        if self.status == TaskStatus::Suggested || status == TaskStatus::Suggested {
            return Err(refused_status());
        }
        self.enter(status, reason, suggestion, now)
    }

    pub(crate) fn accept(&self, status: TaskStatus, now: Timestamp) -> Result<Self, FieldError> {
        if self.status != TaskStatus::Suggested
            || !matches!(status, TaskStatus::Todo | TaskStatus::Backlog)
        {
            return Err(refused_status());
        }
        self.enter(status, None, true, now)
    }

    pub(crate) fn dismiss(&self, reason: CancelReason, now: Timestamp) -> Result<Self, FieldError> {
        if self.status != TaskStatus::Suggested {
            return Err(refused_status());
        }
        self.enter(TaskStatus::Canceled, Some(reason), true, now)
    }

    pub(crate) fn restore_suggestion(
        &self,
        suggestion: bool,
        now: Timestamp,
    ) -> Result<Self, FieldError> {
        if !suggestion
            || self.status != TaskStatus::Canceled
            || !matches!(
                self.cancel_reason,
                Some(
                    CancelReason::Dismissed
                        | CancelReason::Superseded
                        | CancelReason::Stale
                        | CancelReason::Duplicate
                )
            )
        {
            return Err(refused_status());
        }
        self.enter(TaskStatus::Suggested, None, true, now)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use proptest::prelude::*;

    fn at(n: i64) -> Timestamp {
        Timestamp::from_jiff(
            "2026-10-24T12:00:00Z".parse::<jiff::Timestamp>().unwrap()
                + jiff::SignedDuration::from_secs(n),
        )
    }

    #[test]
    fn create_initializes_timestamps_for_every_status() {
        for &status in TaskStatus::ALL {
            let suggestion = status == TaskStatus::Suggested;
            let reason = (status == TaskStatus::Canceled).then_some(CancelReason::WontDo);
            let state = State::create(status, reason, suggestion, at(0)).unwrap();
            assert_eq!(state.completed_at.is_some(), status == TaskStatus::Done);
            assert_eq!(state.canceled_at.is_some(), status == TaskStatus::Canceled);
            assert_eq!(state.cancel_reason, reason);
            assert_eq!(
                state.started_at.is_some(),
                matches!(status, TaskStatus::InProgress | TaskStatus::InReview)
            );
        }
    }

    #[test]
    fn people_can_move_between_regular_statuses_and_started_is_sticky() {
        let mut state = State::create(TaskStatus::Todo, None, false, at(0)).unwrap();
        state = state
            .change(TaskStatus::InReview, None, false, at(1))
            .unwrap();
        for &status in &TaskStatus::ALL[1..] {
            let reason = (status == TaskStatus::Canceled).then_some(CancelReason::Obsolete);
            state = state.change(status, reason, false, at(2)).unwrap();
            assert_eq!(state.started_at, Some(at(1)));
            assert_eq!(state.completed_at.is_some(), status == TaskStatus::Done);
            assert_eq!(state.canceled_at.is_some(), status == TaskStatus::Canceled);
            assert_eq!(
                state.cancel_reason.is_some(),
                status == TaskStatus::Canceled
            );
        }
    }

    #[test]
    fn suggested_only_enters_at_creation_or_restore_and_leaves_by_triage() {
        assert_eq!(
            State::create(TaskStatus::Suggested, None, false, at(0))
                .unwrap_err()
                .pointer,
            "/status"
        );
        let regular = State::create(TaskStatus::Todo, None, false, at(0)).unwrap();
        assert_eq!(
            regular
                .change(TaskStatus::Suggested, None, false, at(1))
                .unwrap_err()
                .pointer,
            "/status"
        );
        let suggested = State::create(TaskStatus::Suggested, None, true, at(0)).unwrap();
        for &status in TaskStatus::ALL {
            assert_eq!(
                suggested
                    .change(status, None, true, at(1))
                    .unwrap_err()
                    .pointer,
                "/status"
            );
        }
        for &status in TaskStatus::ALL {
            assert_eq!(
                suggested.accept(status, at(1)).is_ok(),
                matches!(status, TaskStatus::Todo | TaskStatus::Backlog)
            );
        }
        assert!(regular.accept(TaskStatus::Todo, at(1)).is_err());
        assert!(regular.dismiss(CancelReason::Dismissed, at(1)).is_err());
        assert!(regular.restore_suggestion(false, at(1)).is_err());
        let dismissed = suggested.dismiss(CancelReason::Dismissed, at(1)).unwrap();
        assert_eq!(
            dismissed.restore_suggestion(true, at(2)).unwrap().status,
            TaskStatus::Suggested
        );
    }

    #[test]
    fn cancellation_reasons_match_origin_and_are_cleared_on_exit() {
        for &reason in CancelReason::ALL {
            let normal = matches!(
                reason,
                CancelReason::WontDo | CancelReason::Duplicate | CancelReason::Obsolete
            );
            assert_eq!(
                State::create(TaskStatus::Canceled, Some(reason), false, at(0)).is_ok(),
                normal
            );
            let s = State::create(TaskStatus::Suggested, None, true, at(0)).unwrap();
            assert_eq!(
                s.dismiss(reason, at(1)).is_ok(),
                !matches!(reason, CancelReason::WontDo | CancelReason::Obsolete)
            );
        }
        assert_eq!(
            State::create(TaskStatus::Canceled, None, false, at(0))
                .unwrap_err()
                .pointer,
            "/cancel_reason"
        );
        assert_eq!(
            State::create(TaskStatus::Todo, Some(CancelReason::WontDo), false, at(0))
                .unwrap_err()
                .pointer,
            "/cancel_reason"
        );
        let canceled = State::create(
            TaskStatus::Canceled,
            Some(CancelReason::Duplicate),
            false,
            at(0),
        )
        .unwrap();
        let open = canceled
            .change(TaskStatus::Todo, None, false, at(1))
            .unwrap();
        assert_eq!(open.canceled_at, None);
        assert_eq!(open.cancel_reason, None);
    }

    #[test]
    fn same_status_keeps_entry_timestamps() {
        let done = State::create(TaskStatus::Done, None, false, at(0)).unwrap();
        assert_eq!(
            done.change(TaskStatus::Done, None, false, at(1)).unwrap(),
            done
        );
        let canceled = State::create(
            TaskStatus::Canceled,
            Some(CancelReason::Duplicate),
            false,
            at(0),
        )
        .unwrap();
        assert_eq!(
            canceled
                .change(
                    TaskStatus::Canceled,
                    Some(CancelReason::Duplicate),
                    false,
                    at(1)
                )
                .unwrap(),
            canceled
        );
    }

    proptest! {
        #[test]
        fn random_sequences_preserve_workflow_invariants(ops in prop::collection::vec((0u8..7, 0usize..7, prop::option::of(0usize..6)), 1..200)) {
            let mut state = State::create(TaskStatus::Todo, None, false, at(0)).unwrap();
            let mut suggestion = false;
            for (i, (op, status, reason)) in ops.into_iter().enumerate() {
                let status = TaskStatus::ALL[status];
                let reason = reason.map(|r| CancelReason::ALL[r]);
                let now = at(i64::try_from(i + 1).unwrap());
                let old = state;
                let result = match op {
                    0 => State::create(status, reason, false, now),
                    1 => State::create(TaskStatus::Suggested, None, true, now),
                    2 => state.accept(status, now),
                    3 => state.dismiss(reason.unwrap_or(CancelReason::Dismissed), now),
                    4 => state.restore_suggestion(suggestion, now),
                    _ => state.change(status, reason, suggestion, now),
                };
                if let Ok(next) = result {
                    if op == 0 { suggestion = false; }
                    if op == 1 { suggestion = true; }
                    prop_assert_eq!(next.status == TaskStatus::Done, next.completed_at.is_some());
                    prop_assert_eq!(next.status == TaskStatus::Canceled, next.cancel_reason.is_some());
                    prop_assert_eq!(next.status == TaskStatus::Canceled, next.canceled_at.is_some());
                    if op > 1 && old.started_at.is_some() { prop_assert_eq!(next.started_at, old.started_at); }
                    if next.status == TaskStatus::Suggested { prop_assert!(op == 1 || op == 4); }
                    if matches!(next.cancel_reason, Some(CancelReason::Dismissed | CancelReason::Superseded | CancelReason::Stale)) { prop_assert!(suggestion); }
                    state = next;
                } else { prop_assert_eq!(&state, &old); }
            }
        }
    }
}
