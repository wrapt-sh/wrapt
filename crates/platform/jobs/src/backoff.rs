//! Retry delays and the outcome table of plan D6, as pure functions.
//!
//! [`decide`] maps what happened to an attempt to the transition the worker (or the reaper)
//! records. It never touches the database, so the table is tested row by row and with property
//! tests.

use std::time::Duration;

use wrapt_core::time::Timestamp;

use crate::JobState;
use crate::handler::CancelReason;
use crate::metrics::Outcome;

/// The base of the backoff: `5 s · 2^attempt`.
const BASE: Duration = Duration::from_secs(5);
/// The longest base delay.
const CAP: Duration = Duration::from_secs(6 * 60 * 60);
/// The jitter: the delay is scaled by `1 + 0.2 · jitter`.
const JITTER: f64 = 0.2;
/// How long a job whose kind this binary does not know waits for a binary that does.
pub const UNKNOWN_KIND_DELAY: Duration = Duration::from_secs(60);

/// `min(5 s · 2^attempt, 6 h)` without jitter. Saturating; never panics.
#[must_use]
pub fn base_delay(attempt: u32) -> Duration {
    // 5 s · 2^13 already exceeds 6 h, so larger shifts only need to stay above the cap.
    let shift = attempt.min(20);
    BASE.saturating_mul(1_u32 << shift).min(CAP)
}

/// The delay before the next attempt after attempt number `attempt` failed:
/// `min(5 s · 2^attempt, 6 h) · (1 + 0.2 · jitter)` for `jitter` in `[-1, 1]` (clamped; NaN is
/// zero). Never longer than 7.2 hours.
#[must_use]
pub fn retry_delay(attempt: u32, jitter: f64) -> Duration {
    let jitter = if jitter.is_finite() {
        jitter.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    base_delay(attempt).mul_f64(JITTER.mul_add(jitter, 1.0))
}

/// What happened to an attempt, before the cancellation reason is taken into account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptResult {
    /// The handler returned `Ok`.
    Ok,
    /// A failure to retry (`failed`, `timeout`, `panic` or `actor_unavailable`).
    Retryable {
        /// The error code stored with the attempt.
        code: &'static str,
        /// What happened; never content.
        message: String,
    },
    /// A failure for good (`permanent`, `invalid_args`, `grant_revoked` or `actor_inactive`).
    Permanent {
        /// The error code stored with the attempt.
        code: &'static str,
        /// What happened; never content.
        message: String,
    },
    /// Run again later without using the attempt.
    Snooze(Duration),
    /// The handler returned `JobError::Cancelled`.
    Cancelled,
    /// This binary has no handler for the job's kind.
    UnknownKind,
}

/// The error entry a transition appends to `jobs.job.errors`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorEntry {
    /// A short stable code.
    pub code: &'static str,
    /// What happened; never content.
    pub message: String,
}

/// The new state of a job after an attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    /// The new state.
    pub state: JobState,
    /// The new value of `attempt` (one less than before when the attempt is not consumed).
    pub attempt: u32,
    /// The new `run_at`, when it changes.
    pub run_at: Option<Timestamp>,
    /// Whether `finished_at` is set (a final state).
    pub finished: bool,
    /// The error entry to append.
    pub error: Option<ErrorEntry>,
    /// A discarded job that deserves an alert when its kind is `critical`.
    pub discarded: bool,
    /// The `jobs_attempts_total` label.
    pub metric: Outcome,
}

/// `now` plus `delay`, saturating at `now` when the sum does not fit.
pub(crate) fn after(now: Timestamp, delay: Duration) -> Timestamp {
    jiff::SignedDuration::try_from(delay)
        .ok()
        .and_then(|d| now.as_jiff().checked_add(d).ok())
        .map_or(now, Timestamp::from_jiff)
}

/// `at` minus `delay`, saturating at `at`.
pub(crate) fn before(at: Timestamp, delay: Duration) -> Timestamp {
    jiff::SignedDuration::try_from(delay)
        .ok()
        .and_then(|d| at.as_jiff().checked_sub(d).ok())
        .map_or(at, Timestamp::from_jiff)
}

fn discard(attempt: u32, code: &'static str, message: String, metric: Outcome) -> Transition {
    Transition {
        state: JobState::Discarded,
        attempt,
        run_at: None,
        finished: true,
        error: Some(ErrorEntry { code, message }),
        discarded: true,
        metric,
    }
}

fn retry(attempt: u32, run_at: Timestamp, code: &'static str, message: String) -> Transition {
    Transition {
        state: JobState::Retryable,
        attempt,
        run_at: Some(run_at),
        finished: false,
        error: Some(ErrorEntry { code, message }),
        discarded: false,
        metric: Outcome::Retried,
    }
}

fn release(attempt: u32, run_at: Timestamp, metric: Outcome) -> Transition {
    Transition {
        state: JobState::Available,
        attempt: attempt.saturating_sub(1),
        run_at: Some(run_at),
        finished: false,
        error: None,
        discarded: false,
        metric,
    }
}

/// The transition of a job whose lease ended without its worker recording an outcome: the
/// reaper's (code `lease_expired`) and the worker's own relinquish (code `lease_lost`). `retryable`
/// at once, or `discarded` when the attempts are spent.
#[must_use]
pub fn lapsed(attempt: u32, max_attempts: u32, now: Timestamp, code: &'static str) -> Transition {
    if attempt >= max_attempts {
        let mut t = discard(
            attempt,
            code,
            "the lease ended and no attempts remain".to_owned(),
            Outcome::LeaseLost,
        );
        t.run_at = None;
        t
    } else {
        let mut t = retry(attempt, now, code, "the lease ended".to_owned());
        t.metric = Outcome::LeaseLost;
        t
    }
}

/// The reaper's transition for a `running` job whose lease expired: `cancelled` when cancellation
/// was requested, else [`lapsed`] with the code `lease_expired`.
#[must_use]
pub fn reap(attempt: u32, max_attempts: u32, cancel_requested: bool, now: Timestamp) -> Transition {
    if cancel_requested {
        return decide(
            attempt,
            max_attempts,
            &AttemptResult::Cancelled,
            Some(CancelReason::Requested),
            now,
            0.0,
        );
    }
    lapsed(attempt, max_attempts, now, "lease_expired")
}

/// The transition of plan D6's table.
///
/// `attempt` is the attempt that just ran (1-based); `fired` is why the handler's token fired, if
/// it did. Only [`CancelReason::Requested`] can make a job `cancelled`; a lost lease is
/// relinquished like the reaper would (`retryable`, or `discarded` when the attempts are spent);
/// a shutdown releases the job without using the attempt unless the handler had finished it.
#[must_use]
pub fn decide(
    attempt: u32,
    max_attempts: u32,
    result: &AttemptResult,
    fired: Option<CancelReason>,
    now: Timestamp,
    jitter: f64,
) -> Transition {
    match fired {
        Some(CancelReason::LeaseLost) => {
            return lapsed(attempt, max_attempts, now, "lease_lost");
        }
        Some(CancelReason::Requested) => {
            return Transition {
                state: JobState::Cancelled,
                attempt,
                run_at: None,
                finished: true,
                error: None,
                discarded: false,
                metric: Outcome::Cancelled,
            };
        }
        Some(CancelReason::Shutdown) if *result != AttemptResult::Ok => {
            return release(attempt, now, Outcome::Released);
        }
        Some(CancelReason::Shutdown | CancelReason::Timeout) | None => {}
    }
    match result {
        AttemptResult::Ok => Transition {
            state: JobState::Completed,
            attempt,
            run_at: None,
            finished: true,
            error: None,
            discarded: false,
            metric: Outcome::Completed,
        },
        AttemptResult::Retryable { code, message } => {
            if attempt >= max_attempts {
                discard(
                    attempt,
                    "max_attempts",
                    format!("{code}: {message}"),
                    Outcome::Discarded,
                )
            } else {
                retry(
                    attempt,
                    after(now, retry_delay(attempt, jitter)),
                    code,
                    message.clone(),
                )
            }
        }
        AttemptResult::Permanent { code, message } => {
            discard(attempt, code, message.clone(), Outcome::Discarded)
        }
        AttemptResult::Snooze(delay) => release(attempt, after(now, *delay), Outcome::Snoozed),
        AttemptResult::Cancelled => Transition {
            state: JobState::Cancelled,
            attempt,
            run_at: None,
            finished: true,
            error: None,
            discarded: false,
            metric: Outcome::Cancelled,
        },
        AttemptResult::UnknownKind => {
            release(attempt, after(now, UNKNOWN_KIND_DELAY), Outcome::Released)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use proptest::prelude::*;

    use super::*;

    fn now() -> Timestamp {
        "2026-10-20T13:06:11Z".parse().unwrap()
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn the_base_delay_doubles_from_five_seconds_and_stops_at_six_hours() {
        assert_eq!(base_delay(0), secs(5));
        assert_eq!(base_delay(1), secs(10));
        assert_eq!(base_delay(2), secs(20));
        assert_eq!(base_delay(12), secs(5 * 4096));
        assert_eq!(base_delay(13), secs(6 * 3600));
        assert_eq!(base_delay(u32::MAX), secs(6 * 3600));
    }

    #[test]
    fn jitter_scales_by_twenty_percent_and_bad_values_are_neutral() {
        assert_eq!(retry_delay(1, 0.0), secs(10));
        assert_eq!(retry_delay(1, 1.0), secs(12));
        assert_eq!(retry_delay(1, -1.0), secs(8));
        assert_eq!(retry_delay(1, 7.0), secs(12));
        assert_eq!(retry_delay(1, f64::NAN), secs(10));
        assert_eq!(retry_delay(1, f64::INFINITY), secs(10));
    }

    fn retryable() -> AttemptResult {
        AttemptResult::Retryable {
            code: "failed",
            message: "boom".to_owned(),
        }
    }

    #[test]
    fn ok_completes() {
        let t = decide(1, 3, &AttemptResult::Ok, None, now(), 0.0);
        assert_eq!(t.state, JobState::Completed);
        assert_eq!(t.attempt, 1);
        assert!(t.finished && t.error.is_none() && !t.discarded);
        assert_eq!(t.metric, Outcome::Completed);
    }

    #[test]
    fn retryable_waits_for_its_backoff_while_attempts_remain() {
        let t = decide(2, 3, &retryable(), None, now(), 0.0);
        assert_eq!(t.state, JobState::Retryable);
        assert_eq!(t.attempt, 2);
        assert_eq!(t.run_at, Some(after(now(), secs(20))));
        assert_eq!(t.error.unwrap().code, "failed");
        assert!(!t.finished && !t.discarded);
        assert_eq!(t.metric, Outcome::Retried);
    }

    #[test]
    fn the_codes_timeout_panic_and_actor_unavailable_are_kept() {
        for code in ["timeout", "panic", "actor_unavailable"] {
            let r = AttemptResult::Retryable {
                code,
                message: "x".to_owned(),
            };
            let t = decide(1, 3, &r, None, now(), 0.0);
            assert_eq!(t.state, JobState::Retryable);
            assert_eq!(t.error.unwrap().code, code);
        }
    }

    #[test]
    fn a_retryable_failure_with_no_attempts_left_is_discarded_with_the_last_error() {
        let t = decide(3, 3, &retryable(), None, now(), 0.0);
        assert_eq!(t.state, JobState::Discarded);
        assert_eq!(t.attempt, 3);
        let e = t.error.unwrap();
        assert_eq!(e.code, "max_attempts");
        assert!(e.message.contains("failed") && e.message.contains("boom"));
        assert!(t.finished && t.discarded);
        assert_eq!(t.metric, Outcome::Discarded);
    }

    #[test]
    fn permanent_failures_are_discarded_at_once_with_their_code() {
        for code in [
            "permanent",
            "invalid_args",
            "grant_revoked",
            "actor_inactive",
        ] {
            let r = AttemptResult::Permanent {
                code,
                message: "no".to_owned(),
            };
            let t = decide(1, 5, &r, None, now(), 0.0);
            assert_eq!(t.state, JobState::Discarded);
            assert_eq!(t.error.unwrap().code, code);
            assert!(t.discarded && t.finished);
        }
    }

    #[test]
    fn snooze_returns_the_job_without_using_the_attempt() {
        let t = decide(2, 3, &AttemptResult::Snooze(secs(90)), None, now(), 0.0);
        assert_eq!(t.state, JobState::Available);
        assert_eq!(t.attempt, 1);
        assert_eq!(t.run_at, Some(after(now(), secs(90))));
        assert_eq!(t.metric, Outcome::Snoozed);
        assert!(t.error.is_none());
    }

    #[test]
    fn a_handler_cancellation_without_another_reason_cancels() {
        let t = decide(1, 3, &AttemptResult::Cancelled, None, now(), 0.0);
        assert_eq!(t.state, JobState::Cancelled);
        assert!(t.finished);
        assert_eq!(t.metric, Outcome::Cancelled);
    }

    #[test]
    fn a_requested_cancellation_cancels_whatever_the_handler_returned() {
        for r in [
            AttemptResult::Ok,
            retryable(),
            AttemptResult::Cancelled,
            AttemptResult::Snooze(secs(1)),
        ] {
            let t = decide(1, 3, &r, Some(CancelReason::Requested), now(), 0.0);
            assert_eq!(t.state, JobState::Cancelled);
            assert_eq!(t.attempt, 1);
            assert!(t.finished);
        }
    }

    #[test]
    fn a_shutdown_releases_unfinished_work_without_using_the_attempt() {
        for r in [
            retryable(),
            AttemptResult::Cancelled,
            AttemptResult::Permanent {
                code: "permanent",
                message: "x".to_owned(),
            },
            AttemptResult::Snooze(secs(5)),
        ] {
            let t = decide(2, 3, &r, Some(CancelReason::Shutdown), now(), 0.0);
            assert_eq!(t.state, JobState::Available);
            assert_eq!(t.attempt, 1);
            assert_eq!(t.run_at, Some(now()));
            assert_eq!(t.metric, Outcome::Released);
        }
        let done = decide(
            2,
            3,
            &AttemptResult::Ok,
            Some(CancelReason::Shutdown),
            now(),
            0.0,
        );
        assert_eq!(done.state, JobState::Completed);
    }

    #[test]
    fn a_lost_lease_is_relinquished_like_the_reaper_would_and_never_cancelled() {
        for r in [AttemptResult::Ok, AttemptResult::Cancelled, retryable()] {
            let t = decide(1, 3, &r, Some(CancelReason::LeaseLost), now(), 0.0);
            assert_eq!(t.state, JobState::Retryable);
            assert_eq!(t.attempt, 1);
            assert_eq!(t.run_at, Some(now()));
            assert_eq!(t.error.unwrap().code, "lease_lost");
            assert_eq!(t.metric, Outcome::LeaseLost);
            let spent = decide(3, 3, &r, Some(CancelReason::LeaseLost), now(), 0.0);
            assert_eq!(spent.state, JobState::Discarded);
            assert_eq!(spent.error.unwrap().code, "lease_lost");
            assert!(spent.discarded);
        }
    }

    #[test]
    fn the_reaper_cancels_retries_or_discards_with_lease_expired() {
        let c = reap(1, 3, true, now());
        assert_eq!(c.state, JobState::Cancelled);
        let r = reap(1, 3, false, now());
        assert_eq!(r.state, JobState::Retryable);
        assert_eq!(r.run_at, Some(now()));
        assert_eq!(r.error.unwrap().code, "lease_expired");
        let d = reap(3, 3, false, now());
        assert_eq!(d.state, JobState::Discarded);
        assert!(d.discarded);
        assert_eq!(d.error.unwrap().code, "lease_expired");
    }

    #[test]
    fn a_timeout_is_decided_by_its_retryable_result() {
        let r = AttemptResult::Retryable {
            code: "timeout",
            message: "timed out".to_owned(),
        };
        let t = decide(1, 3, &r, Some(CancelReason::Timeout), now(), 0.0);
        assert_eq!(t.state, JobState::Retryable);
        assert_eq!(t.error.unwrap().code, "timeout");
    }

    #[test]
    fn an_unknown_kind_is_released_for_a_minute() {
        let t = decide(1, 3, &AttemptResult::UnknownKind, None, now(), 0.0);
        assert_eq!(t.state, JobState::Available);
        assert_eq!(t.attempt, 0);
        assert_eq!(t.run_at, Some(after(now(), secs(60))));
        assert_eq!(t.metric, Outcome::Released);
    }

    fn result_strategy() -> impl Strategy<Value = (AttemptResult, Option<CancelReason>)> {
        let result = prop_oneof![
            Just(AttemptResult::Ok),
            Just(retryable()),
            Just(AttemptResult::Permanent {
                code: "permanent",
                message: "x".to_owned()
            }),
            (1_u64..1000).prop_map(|s| AttemptResult::Snooze(secs(s))),
            Just(AttemptResult::Cancelled),
            Just(AttemptResult::UnknownKind),
        ];
        let fired = prop_oneof![
            8 => Just(None),
            1 => Just(Some(CancelReason::Requested)),
            1 => Just(Some(CancelReason::Shutdown)),
            1 => Just(Some(CancelReason::LeaseLost)),
        ];
        (result, fired)
    }

    proptest! {
        #[test]
        fn the_delay_stays_within_twenty_percent_of_the_base(
            attempt in any::<u32>(),
            jitter in -1.0_f64..=1.0,
        ) {
            let base = base_delay(attempt).as_secs_f64();
            let d = retry_delay(attempt, jitter);
            prop_assert!(d.as_secs_f64() >= base * 0.8 - 1e-6);
            prop_assert!(d.as_secs_f64() <= base * 1.2 + 1e-6);
            prop_assert!(d <= Duration::from_secs(7 * 3600 + 1200));
        }

        #[test]
        fn the_base_never_decreases(a in 0_u32..u32::MAX) {
            prop_assert!(base_delay(a) <= base_delay(a + 1));
        }

        #[test]
        fn any_jitter_value_is_safe(attempt in any::<u32>(), jitter in any::<f64>()) {
            let _ = retry_delay(attempt, jitter);
        }

        #[test]
        fn attempts_are_bounded_and_final_states_are_never_left(
            max_attempts in 1_u32..8,
            steps in proptest::collection::vec(result_strategy(), 1..40),
        ) {
            let mut attempt = 0_u32;
            let mut state = JobState::Available;
            for (result, fired) in steps {
                if state.is_final() {
                    break;
                }
                // The worker claims the job: one more attempt.
                attempt += 1;
                prop_assert!(attempt <= max_attempts);
                let t = decide(attempt, max_attempts, &result, fired, now(), 0.0);
                let not_consumed = matches!(
                    (&result, fired),
                    (AttemptResult::Snooze(_) | AttemptResult::UnknownKind, None)
                ) || (fired == Some(CancelReason::Shutdown) && result != AttemptResult::Ok);
                if not_consumed && fired != Some(CancelReason::Requested) && fired != Some(CancelReason::LeaseLost) {
                    prop_assert_eq!(t.attempt, attempt - 1);
                } else if fired != Some(CancelReason::Requested) {
                    prop_assert_eq!(t.attempt, attempt);
                }
                // Discarded exactly on a spent retryable failure, a permanent one, or a lost
                // lease with no attempts left.
                let expect_discard = match (&result, fired) {
                    (_, Some(CancelReason::LeaseLost)) => attempt >= max_attempts,
                    (AttemptResult::Retryable { .. }, None) => attempt >= max_attempts,
                    (AttemptResult::Permanent { .. }, None) => true,
                    _ => false,
                };
                prop_assert_eq!(t.state == JobState::Discarded, expect_discard);
                prop_assert!(t.attempt <= max_attempts);
                attempt = t.attempt;
                state = t.state;
            }
        }
    }
}
