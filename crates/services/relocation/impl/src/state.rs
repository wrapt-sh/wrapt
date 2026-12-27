//! The two state machines of the move as pure functions (plan D1): the next state or a refusal,
//! and the instance mode derived from them. The database layer applies a transition only when
//! the function allows it, so the tables below are the one place the rules live.

use wrapt_relocation_api::{AttemptState, Mode, ReceiveState, Step};

/// What happens to a source attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptEvent {
    /// The admin starts the move: the freeze begins.
    Start,
    /// The drain finished: the bundle is exported next.
    Frozen,
    /// The bundle is written.
    Exported,
    /// The bundle is on the target.
    Uploaded,
    /// The target reports `ready`.
    Restored,
    /// The cutover.
    Switch,
    /// A running step failed.
    Fail(Step),
    /// Retry from a failure.
    Retry,
    /// Cancel, or release the target in `draft`.
    Cancel,
}

/// Why a transition is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{what} is not allowed from {from}")]
pub struct Refusal {
    /// The event, as text.
    pub what: &'static str,
    /// The state it was tried in.
    pub from: &'static str,
}

impl AttemptEvent {
    const fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Frozen => "frozen",
            Self::Exported => "exported",
            Self::Uploaded => "uploaded",
            Self::Restored => "restored",
            Self::Switch => "switch",
            Self::Fail(_) => "fail",
            Self::Retry => "retry",
            Self::Cancel => "cancel",
        }
    }
}

/// The step a retry resumes from: the drain again when it was the drain that failed, a fresh
/// bundle from the frozen source otherwise.
#[must_use]
pub const fn retry_target(failed_step: Step) -> AttemptState {
    match failed_step {
        Step::Freezing => AttemptState::Freezing,
        _ => AttemptState::Exporting,
    }
}

/// The next state of an attempt, or a refusal. `failed_step` is the step recorded on a `failed`
/// attempt (needed only by [`AttemptEvent::Retry`]).
///
/// # Errors
/// [`Refusal`] when the event is not allowed in `state`.
pub fn attempt_next(
    state: AttemptState,
    event: AttemptEvent,
    failed_step: Option<Step>,
) -> Result<AttemptState, Refusal> {
    use AttemptState as S;
    let refuse = || Refusal {
        what: event.name(),
        from: state.as_str(),
    };
    Ok(match (state, event) {
        (S::Draft, AttemptEvent::Start) => S::Freezing,
        (S::Freezing, AttemptEvent::Frozen) => S::Exporting,
        (S::Exporting, AttemptEvent::Exported) => S::Uploading,
        (S::Uploading, AttemptEvent::Uploaded) => S::Restoring,
        (S::Restoring, AttemptEvent::Restored) => S::Ready,
        (S::Ready, AttemptEvent::Switch) => S::Moved,
        // A step fails with a step that belongs to it; the target's `verifying` is the tail of
        // the source's `restoring`.
        (S::Freezing, AttemptEvent::Fail(Step::Freezing))
        | (S::Exporting, AttemptEvent::Fail(Step::Exporting))
        | (S::Uploading, AttemptEvent::Fail(Step::Uploading))
        | (S::Restoring, AttemptEvent::Fail(Step::Restoring | Step::Verifying)) => S::Failed,
        (S::Failed, AttemptEvent::Retry) => retry_target(failed_step.ok_or_else(refuse)?),
        // Cancel is allowed everywhere before the cutover; a running step is aborted first.
        (
            S::Draft
            | S::Freezing
            | S::Exporting
            | S::Uploading
            | S::Restoring
            | S::Ready
            | S::Failed,
            AttemptEvent::Cancel,
        ) => S::Cancelled,
        _ => return Err(refuse()),
    })
}

/// What happens to a target receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiveEvent {
    /// The source announced a bundle.
    BundleBegun,
    /// `:finish`: the restore starts.
    Finish,
    /// The database and files are restored.
    Restored,
    /// Keys and tombstones are verified.
    Verified,
    /// A valid commit arrived.
    Commit,
    /// A step failed.
    Fail,
    /// Discard, then go back to `claimed`.
    DiscardRetry,
    /// Discard, then release: a fresh instance again.
    DiscardRelease,
    /// The source reopened.
    Abort,
}

impl ReceiveEvent {
    const fn name(self) -> &'static str {
        match self {
            Self::BundleBegun => "bundle_begun",
            Self::Finish => "finish",
            Self::Restored => "restored",
            Self::Verified => "verified",
            Self::Commit => "commit",
            Self::Fail => "fail",
            Self::DiscardRetry => "discard_retry",
            Self::DiscardRelease => "discard_release",
            Self::Abort => "abort",
        }
    }
}

/// The next state of a receive, or a refusal.
///
/// # Errors
/// [`Refusal`] when the event is not allowed in `state`.
pub fn receive_next(state: ReceiveState, event: ReceiveEvent) -> Result<ReceiveState, Refusal> {
    use ReceiveState as S;
    let refuse = || Refusal {
        what: event.name(),
        from: state.as_str(),
    };
    Ok(match (state, event) {
        (S::Claimed, ReceiveEvent::BundleBegun) => S::Receiving,
        (S::Receiving, ReceiveEvent::Finish) => S::Restoring,
        (S::Restoring, ReceiveEvent::Restored) => S::Verifying,
        (S::Verifying, ReceiveEvent::Verified) => S::Ready,
        (S::Ready, ReceiveEvent::Commit) => S::Committed,
        // Any step can fail, none of the terminal states can.
        (
            S::Claimed | S::Receiving | S::Restoring | S::Verifying | S::Ready,
            ReceiveEvent::Fail,
        ) => S::Failed,
        (
            S::Claimed | S::Receiving | S::Restoring | S::Verifying | S::Ready | S::Failed,
            ReceiveEvent::DiscardRetry,
        ) => S::Claimed,
        (
            S::Claimed | S::Receiving | S::Restoring | S::Verifying | S::Ready | S::Failed,
            ReceiveEvent::DiscardRelease,
        ) => S::Released,
        // A committed receive never aborts; a released or aborted one is already over.
        (
            S::Claimed | S::Receiving | S::Restoring | S::Verifying | S::Ready | S::Failed,
            ReceiveEvent::Abort,
        ) => S::Aborted,
        _ => return Err(refuse()),
    })
}

/// What the instance's mode is derived from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModeInputs {
    /// The state of the one non-terminal attempt, or of the latest attempt, if any.
    pub attempt: Option<AttemptState>,
    /// Whether a cancel is in progress (a running step is being aborted and the freeze undone).
    pub cancelling: bool,
    /// The state of the one non-terminal receive, if any.
    pub receive: Option<ReceiveState>,
    /// Whether the cutover committed on this instance (`moved` survives restarts).
    pub moved: bool,
}

/// The instance mode (plan D1): `moved` once the switch committed; `receiving` for a target that
/// holds a claim; `moving` from `freezing` through `ready`, in `failed` and while a cancel runs;
/// `normal` otherwise (no attempt, a `draft`, or only a `cancelled` attempt).
#[must_use]
pub fn derive_mode(inputs: &ModeInputs) -> Mode {
    if inputs.moved || inputs.attempt == Some(AttemptState::Moved) {
        return Mode::Moved;
    }
    if inputs.receive.is_some_and(|r| !r.is_terminal()) {
        return Mode::Receiving;
    }
    match inputs.attempt {
        Some(
            AttemptState::Freezing
            | AttemptState::Exporting
            | AttemptState::Uploading
            | AttemptState::Restoring
            | AttemptState::Ready
            | AttemptState::Failed,
        ) => Mode::Moving,
        _ if inputs.cancelling => Mode::Moving,
        _ => Mode::Normal,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use AttemptEvent as E;
    use AttemptState as A;

    /// Every event worth trying on an attempt.
    fn attempt_events() -> Vec<AttemptEvent> {
        let mut all = vec![
            E::Start,
            E::Frozen,
            E::Exported,
            E::Uploaded,
            E::Restored,
            E::Switch,
            E::Retry,
            E::Cancel,
        ];
        all.extend(Step::ALL.iter().map(|s| E::Fail(*s)));
        all
    }

    /// The allowed transitions of D1, written out; everything else must be refused.
    fn allowed_attempt() -> Vec<(A, AttemptEvent, Option<Step>, A)> {
        vec![
            (A::Draft, E::Start, None, A::Freezing),
            (A::Freezing, E::Frozen, None, A::Exporting),
            (A::Exporting, E::Exported, None, A::Uploading),
            (A::Uploading, E::Uploaded, None, A::Restoring),
            (A::Restoring, E::Restored, None, A::Ready),
            (A::Ready, E::Switch, None, A::Moved),
            (A::Freezing, E::Fail(Step::Freezing), None, A::Failed),
            (A::Exporting, E::Fail(Step::Exporting), None, A::Failed),
            (A::Uploading, E::Fail(Step::Uploading), None, A::Failed),
            (A::Restoring, E::Fail(Step::Restoring), None, A::Failed),
            (A::Restoring, E::Fail(Step::Verifying), None, A::Failed),
            (A::Failed, E::Retry, Some(Step::Freezing), A::Freezing),
            (A::Failed, E::Retry, Some(Step::Exporting), A::Exporting),
            (A::Failed, E::Retry, Some(Step::Uploading), A::Exporting),
            (A::Failed, E::Retry, Some(Step::Restoring), A::Exporting),
            (A::Failed, E::Retry, Some(Step::Verifying), A::Exporting),
            (A::Draft, E::Cancel, None, A::Cancelled),
            (A::Freezing, E::Cancel, None, A::Cancelled),
            (A::Exporting, E::Cancel, None, A::Cancelled),
            (A::Uploading, E::Cancel, None, A::Cancelled),
            (A::Restoring, E::Cancel, None, A::Cancelled),
            (A::Ready, E::Cancel, None, A::Cancelled),
            (A::Failed, E::Cancel, None, A::Cancelled),
        ]
    }

    #[test]
    fn every_allowed_attempt_transition_is_allowed_and_every_other_is_refused() {
        let allowed = allowed_attempt();
        let mut checked = 0;
        for state in A::ALL {
            for event in attempt_events() {
                // Retry needs the failed step; try every step so a refusal is never a missing one.
                let steps: Vec<Option<Step>> = if event == E::Retry {
                    Step::ALL.iter().map(|s| Some(*s)).collect()
                } else {
                    vec![None]
                };
                for step in steps {
                    let expected = allowed
                        .iter()
                        .find(|(s, e, st, _)| s == state && *e == event && *st == step)
                        .map(|(_, _, _, next)| *next);
                    let got = attempt_next(*state, event, step);
                    match expected {
                        Some(next) => assert_eq!(got, Ok(next), "{state} {event:?} {step:?}"),
                        None => assert!(got.is_err(), "{state} {event:?} {step:?} -> {got:?}"),
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked > 100);
        // Every allowed row was reached by the loops above.
        for (s, e, st, next) in allowed {
            assert_eq!(attempt_next(s, e, st), Ok(next));
        }
    }

    #[test]
    fn terminal_attempts_accept_nothing_and_retry_needs_a_failed_step() {
        for state in [A::Moved, A::Cancelled] {
            assert!(state.is_terminal());
            for event in attempt_events() {
                assert!(attempt_next(state, event, Some(Step::Freezing)).is_err());
            }
        }
        assert!(attempt_next(A::Failed, E::Retry, None).is_err());
        let refusal = attempt_next(A::Ready, E::Start, None).unwrap_err();
        assert_eq!(refusal.to_string(), "start is not allowed from ready");
    }

    #[test]
    fn the_retry_target_is_the_drain_or_a_fresh_export() {
        assert_eq!(retry_target(Step::Freezing), A::Freezing);
        for step in [
            Step::Exporting,
            Step::Uploading,
            Step::Restoring,
            Step::Verifying,
        ] {
            assert_eq!(retry_target(step), A::Exporting);
        }
    }

    use ReceiveEvent as R;
    use ReceiveState as RS;

    fn receive_events() -> [ReceiveEvent; 9] {
        [
            R::BundleBegun,
            R::Finish,
            R::Restored,
            R::Verified,
            R::Commit,
            R::Fail,
            R::DiscardRetry,
            R::DiscardRelease,
            R::Abort,
        ]
    }

    #[test]
    fn every_allowed_receive_transition_is_allowed_and_every_other_is_refused() {
        let live = [
            RS::Claimed,
            RS::Receiving,
            RS::Restoring,
            RS::Verifying,
            RS::Ready,
            RS::Failed,
        ];
        let mut allowed: Vec<(RS, ReceiveEvent, RS)> = vec![
            (RS::Claimed, R::BundleBegun, RS::Receiving),
            (RS::Receiving, R::Finish, RS::Restoring),
            (RS::Restoring, R::Restored, RS::Verifying),
            (RS::Verifying, R::Verified, RS::Ready),
            (RS::Ready, R::Commit, RS::Committed),
        ];
        for s in [
            RS::Claimed,
            RS::Receiving,
            RS::Restoring,
            RS::Verifying,
            RS::Ready,
        ] {
            allowed.push((s, R::Fail, RS::Failed));
        }
        for s in live {
            allowed.push((s, R::DiscardRetry, RS::Claimed));
            allowed.push((s, R::DiscardRelease, RS::Released));
            allowed.push((s, R::Abort, RS::Aborted));
        }
        for state in RS::ALL {
            for event in receive_events() {
                let expected = allowed
                    .iter()
                    .find(|(s, e, _)| s == state && *e == event)
                    .map(|(_, _, n)| *n);
                let got = receive_next(*state, event);
                match expected {
                    Some(next) => assert_eq!(got, Ok(next), "{state} {event:?}"),
                    None => assert!(got.is_err(), "{state} {event:?} -> {got:?}"),
                }
            }
        }
    }

    #[test]
    fn a_committed_receive_cannot_abort_and_an_aborted_one_cannot_commit() {
        assert!(receive_next(RS::Committed, R::Abort).is_err());
        assert!(receive_next(RS::Aborted, R::Commit).is_err());
        assert!(receive_next(RS::Released, R::Commit).is_err());
        assert!(receive_next(RS::Claimed, R::Commit).is_err());
        assert!(receive_next(RS::Failed, R::Commit).is_err());
        for state in [RS::Committed, RS::Released, RS::Aborted] {
            assert!(state.is_terminal());
        }
    }

    #[test]
    fn the_mode_follows_the_attempt_the_receive_and_the_moved_marker() {
        let m = |attempt, cancelling, receive, moved| {
            derive_mode(&ModeInputs {
                attempt,
                cancelling,
                receive,
                moved,
            })
        };
        assert_eq!(m(None, false, None, false), Mode::Normal);
        assert_eq!(m(Some(A::Draft), false, None, false), Mode::Normal);
        assert_eq!(m(Some(A::Cancelled), false, None, false), Mode::Normal);
        for s in [
            A::Freezing,
            A::Exporting,
            A::Uploading,
            A::Restoring,
            A::Ready,
            A::Failed,
        ] {
            assert_eq!(m(Some(s), false, None, false), Mode::Moving, "{s}");
        }
        assert_eq!(m(Some(A::Cancelled), true, None, false), Mode::Moving);
        assert_eq!(m(Some(A::Moved), false, None, false), Mode::Moved);
        assert_eq!(m(None, false, None, true), Mode::Moved);
        // `moved` wins over everything.
        assert_eq!(
            m(Some(A::Freezing), true, Some(RS::Claimed), true),
            Mode::Moved
        );
        for s in [
            RS::Claimed,
            RS::Receiving,
            RS::Restoring,
            RS::Verifying,
            RS::Ready,
            RS::Failed,
        ] {
            assert_eq!(m(None, false, Some(s), false), Mode::Receiving, "{s}");
        }
        for s in [RS::Committed, RS::Released, RS::Aborted] {
            assert_eq!(m(None, false, Some(s), false), Mode::Normal, "{s}");
        }
    }
}
