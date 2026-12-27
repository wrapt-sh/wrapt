//! The thread status machine as one pure function (plan D2).
//!
//! `next(status, input)` decides the new status and the effects the caller must apply in the
//! same transaction; it does no IO. The sandbox side never sets a thread status directly: the
//! service turns requests, reports and events into [`Input`]s and applies the [`Decision`].
//!
//! Rules worth knowing:
//!
//! * **Idempotent where the target already holds**: suspending a suspended thread, resuming a
//!   running one or finishing a done one is `Ok` with no change. A contradictory input (resume
//!   a failed thread, admit a running one) is a [`TransitionError`]; callers that process
//!   reports from the sandbox treat that error as "stale, ignore" after the generation check.
//! * **Suspend and stop move the status at once** (`suspended`), set the desired state, start the
//!   seat release (`release_lease`) and revoke the grant. The slot stays occupied until the
//!   sandbox reports `suspended_*` (that accounting is the pool's, not this function's).
//! * **`setup_failed` is a warning, not a failure** (THR-FR-12): the status is unchanged and the
//!   decision carries the `setup.failed` system event code.
//! * `turn_started` / `turn_completed` are only ever fed for the **live generation**; the caller
//!   drops events of older generations before calling.

use wrapt_threads_api::{FailureClass, SandboxDesiredState, ThreadStatus, WaitingReason};

/// What can happen to a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The dispatcher found capacity for a queued thread. `resume` is true when a workspace
    /// already exists (a retry or resume that had queued), so the thread resumes instead of
    /// provisioning.
    Admitted {
        /// Whether a workspace exists.
        resume: bool,
    },
    /// A new thread found no capacity and waits in the queue.
    Queued,
    /// The provider reported `CapacityExhausted`: back to the queue.
    CapacityExhausted,
    /// The sandbox reported `claiming`, `attaching`, `booting`, `ready`, `suspending` or
    /// `resuming`: progress, no thread change.
    SandboxProgress,
    /// The sandbox reported `suspended_hot` or `suspended_cold`.
    SandboxSuspended,
    /// The sandbox reported `terminated`.
    SandboxTerminated,
    /// The driver started (the `start_agent` step is done).
    DriverStarted,
    /// A `turn.started` event of the live generation.
    TurnStarted,
    /// A `turn.completed` event of the live generation.
    TurnCompleted,
    /// Repo setup failed: a warning card, not a failure.
    SetupFailed,
    /// A fatal failure class was reported.
    Fatal(FailureClass),
    /// A person or a rule asks to suspend.
    SuspendRequested,
    /// A person asks to resume.
    ResumeRequested,
    /// A person (or the 14-day rule) finishes the thread.
    FinishRequested,
    /// A person retries a failed thread (same key, new attempt).
    RetryRequested,
    /// The kill switch or containment stops the thread.
    StopRequested,
    /// An approval stayed unanswered for 30 minutes.
    ApprovalTimedOut,
    /// Every eligible seat is cooling: wait for capacity.
    CapacityWait,
    /// A seat is available again.
    CapacityAvailable,
    /// A person resumes a suspended thread, but there is no slot or seat: it queues and the
    /// dispatcher resumes it (`Admitted { resume: true }`).
    ResumeQueued,
}

impl Input {
    /// One representative of every input, for exhaustive tests. `Fatal` stands for all classes.
    pub const ALL: &'static [Input] = &[
        Input::Admitted { resume: false },
        Input::Admitted { resume: true },
        Input::Queued,
        Input::CapacityExhausted,
        Input::SandboxProgress,
        Input::SandboxSuspended,
        Input::SandboxTerminated,
        Input::DriverStarted,
        Input::TurnStarted,
        Input::TurnCompleted,
        Input::SetupFailed,
        Input::Fatal(FailureClass::Boot),
        Input::SuspendRequested,
        Input::ResumeRequested,
        Input::FinishRequested,
        Input::RetryRequested,
        Input::StopRequested,
        Input::ApprovalTimedOut,
        Input::CapacityWait,
        Input::CapacityAvailable,
        Input::ResumeQueued,
    ];

    /// A stable name for logs and errors.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Admitted { resume: false } => "admitted",
            Self::Admitted { resume: true } => "admitted_resume",
            Self::Queued => "queued",
            Self::CapacityExhausted => "capacity_exhausted",
            Self::SandboxProgress => "sandbox_progress",
            Self::SandboxSuspended => "sandbox_suspended",
            Self::SandboxTerminated => "sandbox_terminated",
            Self::DriverStarted => "driver_started",
            Self::TurnStarted => "turn_started",
            Self::TurnCompleted => "turn_completed",
            Self::SetupFailed => "setup_failed",
            Self::Fatal(_) => "fatal",
            Self::SuspendRequested => "suspend_requested",
            Self::ResumeRequested => "resume_requested",
            Self::FinishRequested => "finish_requested",
            Self::RetryRequested => "retry_requested",
            Self::StopRequested => "stop_requested",
            Self::ApprovalTimedOut => "approval_timed_out",
            Self::CapacityWait => "capacity_wait",
            Self::CapacityAvailable => "capacity_available",
            Self::ResumeQueued => "resume_queued",
        }
    }
}

/// What to do with `waiting_reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// Leave it as it is.
    Keep,
    /// Clear it.
    Clear,
    /// Set it.
    Set(WaitingReason),
}

/// The outcome of [`next`]: the new status and the effects to apply with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// The status after the input (equal to the old one when nothing changes).
    pub status: ThreadStatus,
    /// The desired sandbox state to set (bumping the generation), if it changes.
    pub desired: Option<SandboxDesiredState>,
    /// Start releasing the seat lease (`active -> releasing`).
    pub release_lease: bool,
    /// Revoke the agent grant of the sandbox if one is live.
    pub revoke_grant: bool,
    /// Issue an agent grant (with admission and resume).
    pub issue_grant: bool,
    /// The change to `waiting_reason`.
    pub waiting: Waiting,
    /// Set `failure_class` (with `failure_detail` from the report).
    pub failure: Option<FailureClass>,
    /// Clear `failure_class` and `failure_detail` (retry).
    pub clear_failure: bool,
    /// A system event code to append to the chat, such as `setup.failed`.
    pub warning: Option<&'static str>,
    /// Set `finished_at`.
    pub finished: bool,
    /// The input was a stop (kill switch): audited as such by the caller.
    pub stopped: bool,
}

impl Decision {
    const fn stay(status: ThreadStatus) -> Self {
        Self {
            status,
            desired: None,
            release_lease: false,
            revoke_grant: false,
            issue_grant: false,
            waiting: Waiting::Keep,
            failure: None,
            clear_failure: false,
            warning: None,
            finished: false,
            stopped: false,
        }
    }

    const fn to(status: ThreadStatus) -> Self {
        Self::stay(status)
    }

    const fn desired(mut self, desired: SandboxDesiredState) -> Self {
        self.desired = Some(desired);
        self
    }

    const fn teardown(mut self) -> Self {
        self.release_lease = true;
        self.revoke_grant = true;
        self
    }

    const fn waiting(mut self, waiting: Waiting) -> Self {
        self.waiting = waiting;
        self
    }

    /// Whether the status differs from `from`.
    #[must_use]
    pub fn changed_from(&self, from: ThreadStatus) -> bool {
        self.status != from
    }
}

/// What reopening a finished thread does (OS4a): the status machine has no input for it, because
/// only the sandbox knows whether the finished thread kept its workspace. The caller checks that,
/// then applies this: back to `resuming` on the same workspace, with a grant, and not finished.
#[must_use]
pub const fn reopen() -> Decision {
    let mut d = Decision::to(ThreadStatus::Resuming).desired(SandboxDesiredState::Running);
    d.issue_grant = true;
    // `finished_at` goes with the failure fields.
    d.clear_failure = true;
    d
}

/// The input is not allowed in the thread's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("input {input} is not allowed while the thread is {status}")]
pub struct TransitionError {
    /// The status the thread has.
    pub status: ThreadStatus,
    /// The input's name.
    pub input: &'static str,
}

/// Decides what `input` does to a thread in `status`.
///
/// # Errors
/// [`TransitionError`] when the pair is contradictory or stale (see the module docs).
pub fn next(status: ThreadStatus, input: Input) -> Result<Decision, TransitionError> {
    use SandboxDesiredState as D;
    use ThreadStatus as S;

    let stay = Decision::stay(status);
    let deny = || {
        Err(TransitionError {
            status,
            input: input.name(),
        })
    };
    let active = matches!(status, S::Provisioning | S::Resuming | S::Idle | S::Running);

    match input {
        Input::Admitted { resume } => match status {
            S::Queued => {
                let mut d = Decision::to(if resume { S::Resuming } else { S::Provisioning })
                    .desired(D::Running);
                d.issue_grant = true;
                Ok(d)
            }
            _ => deny(),
        },
        Input::Queued => match status {
            S::Queued => Ok(stay),
            _ => deny(),
        },
        Input::CapacityExhausted => match status {
            S::Provisioning | S::Resuming => {
                // The seat and the grant go back with the slot.
                Ok(Decision::to(S::Queued).teardown())
            }
            S::Queued => Ok(stay),
            _ => deny(),
        },
        Input::SandboxProgress => match status {
            S::Queued => deny(),
            _ => Ok(stay),
        },
        Input::SandboxSuspended => match status {
            S::Provisioning | S::Resuming | S::Idle | S::Running => {
                Ok(Decision::to(S::Suspended).desired(D::Suspended).teardown())
            }
            S::Suspended | S::Done | S::Failed => Ok(stay),
            S::Queued => deny(),
        },
        Input::SandboxTerminated => match status {
            S::Provisioning | S::Resuming | S::Idle | S::Running => {
                // The machine vanished under an active thread.
                let mut d = Decision::to(S::Failed).desired(D::Suspended).teardown();
                d.failure = Some(FailureClass::Other);
                Ok(d)
            }
            S::Suspended | S::Done | S::Failed => Ok(stay),
            S::Queued => deny(),
        },
        Input::DriverStarted => match status {
            S::Provisioning | S::Resuming => Ok(Decision::to(S::Idle).waiting(Waiting::Clear)),
            S::Idle | S::Running => Ok(stay),
            _ => deny(),
        },
        Input::TurnStarted => match status {
            S::Provisioning | S::Resuming | S::Idle => {
                Ok(Decision::to(S::Running).waiting(Waiting::Clear))
            }
            S::Running => Ok(stay.waiting(Waiting::Clear)),
            _ => deny(),
        },
        Input::TurnCompleted => match status {
            S::Provisioning | S::Resuming | S::Running => {
                Ok(Decision::to(S::Idle).waiting(Waiting::Set(WaitingReason::Reply)))
            }
            S::Idle => Ok(stay),
            _ => deny(),
        },
        Input::SetupFailed => {
            if active {
                let mut d = stay;
                d.warning = Some("setup.failed");
                Ok(d)
            } else {
                deny()
            }
        }
        Input::Fatal(class) => match status {
            S::Provisioning | S::Resuming | S::Idle | S::Running | S::Suspended => {
                let mut d = Decision::to(S::Failed).desired(D::Suspended).teardown();
                d.failure = Some(class);
                d.finished = true;
                Ok(d)
            }
            S::Failed | S::Done => Ok(stay),
            S::Queued => deny(),
        },
        Input::SuspendRequested => match status {
            S::Queued => Ok(Decision::to(S::Suspended)),
            S::Provisioning | S::Resuming | S::Idle | S::Running => {
                Ok(Decision::to(S::Suspended).desired(D::Suspended).teardown())
            }
            S::Suspended => Ok(stay),
            S::Done | S::Failed => deny(),
        },
        Input::ResumeRequested => match status {
            S::Suspended => {
                let mut d = Decision::to(S::Resuming).desired(D::Running);
                d.issue_grant = true;
                Ok(d)
            }
            S::Queued | S::Provisioning | S::Resuming | S::Idle | S::Running => Ok(stay),
            S::Done | S::Failed => deny(),
        },
        Input::FinishRequested => match status {
            S::Queued => {
                let mut d = Decision::to(S::Done);
                d.finished = true;
                Ok(d)
            }
            S::Provisioning | S::Resuming | S::Idle | S::Running | S::Suspended | S::Failed => {
                let mut d = Decision::to(S::Done)
                    .desired(D::Finished)
                    .teardown()
                    .waiting(Waiting::Clear);
                d.finished = true;
                Ok(d)
            }
            S::Done => Ok(stay),
        },
        Input::RetryRequested => match status {
            S::Failed => {
                let mut d = Decision::to(S::Queued).waiting(Waiting::Clear);
                d.clear_failure = true;
                Ok(d)
            }
            _ => deny(),
        },
        Input::StopRequested => {
            let mut d = match status {
                S::Queued => Decision::to(S::Suspended),
                S::Provisioning | S::Resuming | S::Idle | S::Running => {
                    Decision::to(S::Suspended).desired(D::Suspended).teardown()
                }
                // Nothing to stop, but whatever grant is live must still go.
                S::Suspended | S::Done | S::Failed => {
                    let mut d = stay;
                    d.revoke_grant = true;
                    d
                }
            };
            d.stopped = true;
            Ok(d)
        }
        Input::ApprovalTimedOut => match status {
            S::Idle | S::Running => {
                Ok(Decision::to(S::Idle).waiting(Waiting::Set(WaitingReason::Approval)))
            }
            _ => deny(),
        },
        Input::CapacityWait => match status {
            S::Idle | S::Running => Ok(stay.waiting(Waiting::Set(WaitingReason::Capacity))),
            _ => deny(),
        },
        Input::CapacityAvailable => match status {
            S::Idle | S::Running => Ok(stay.waiting(Waiting::Clear)),
            _ => deny(),
        },
        Input::ResumeQueued => match status {
            S::Suspended => Ok(Decision::to(S::Queued).waiting(Waiting::Clear)),
            S::Queued => Ok(stay),
            _ => deny(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    const STATUSES: [ThreadStatus; 8] = [
        ThreadStatus::Queued,
        ThreadStatus::Provisioning,
        ThreadStatus::Idle,
        ThreadStatus::Running,
        ThreadStatus::Suspended,
        ThreadStatus::Resuming,
        ThreadStatus::Done,
        ThreadStatus::Failed,
    ];

    /// Row per input, columns in `STATUSES` order: `=` stays, `x` is an error, a name moves.
    const TABLE: &[(&str, [&str; 8])] = &[
        //                         queued        provisioning  idle        running     suspended  resuming    done  failed
        (
            "admitted",
            ["provisioning", "x", "x", "x", "x", "x", "x", "x"],
        ),
        (
            "admitted_resume",
            ["resuming", "x", "x", "x", "x", "x", "x", "x"],
        ),
        ("queued", ["=", "x", "x", "x", "x", "x", "x", "x"]),
        (
            "capacity_exhausted",
            ["=", "queued", "x", "x", "x", "queued", "x", "x"],
        ),
        ("sandbox_progress", ["x", "=", "=", "=", "=", "=", "=", "="]),
        (
            "sandbox_suspended",
            [
                "x",
                "suspended",
                "suspended",
                "suspended",
                "=",
                "suspended",
                "=",
                "=",
            ],
        ),
        (
            "sandbox_terminated",
            ["x", "failed", "failed", "failed", "=", "failed", "=", "="],
        ),
        (
            "driver_started",
            ["x", "idle", "=", "=", "x", "idle", "x", "x"],
        ),
        (
            "turn_started",
            ["x", "running", "running", "=", "x", "running", "x", "x"],
        ),
        (
            "turn_completed",
            ["x", "idle", "=", "idle", "x", "idle", "x", "x"],
        ),
        ("setup_failed", ["x", "=", "=", "=", "x", "=", "x", "x"]),
        (
            "fatal",
            [
                "x", "failed", "failed", "failed", "failed", "failed", "=", "=",
            ],
        ),
        (
            "suspend_requested",
            [
                "suspended",
                "suspended",
                "suspended",
                "suspended",
                "=",
                "suspended",
                "x",
                "x",
            ],
        ),
        (
            "resume_requested",
            ["=", "=", "=", "=", "resuming", "=", "x", "x"],
        ),
        (
            "finish_requested",
            ["done", "done", "done", "done", "done", "done", "=", "done"],
        ),
        (
            "retry_requested",
            ["x", "x", "x", "x", "x", "x", "x", "queued"],
        ),
        (
            "stop_requested",
            [
                "suspended",
                "suspended",
                "suspended",
                "suspended",
                "=",
                "suspended",
                "=",
                "=",
            ],
        ),
        (
            "approval_timed_out",
            ["x", "x", "idle", "idle", "x", "x", "x", "x"],
        ),
        ("capacity_wait", ["x", "x", "=", "=", "x", "x", "x", "x"]),
        (
            "capacity_available",
            ["x", "x", "=", "=", "x", "x", "x", "x"],
        ),
        (
            "resume_queued",
            ["=", "x", "x", "x", "queued", "x", "x", "x"],
        ),
    ];

    #[test]
    fn every_status_and_input_pair_is_pinned() {
        assert_eq!(TABLE.len(), Input::ALL.len(), "a row per input");
        for (row, input) in TABLE.iter().zip(Input::ALL) {
            assert_eq!(row.0, input.name(), "rows follow Input::ALL order");
            for (status, expected) in STATUSES.iter().zip(row.1.iter().copied()) {
                let got = next(*status, *input);
                match (expected, got) {
                    ("x", Err(e)) => {
                        assert_eq!((e.status, e.input), (*status, input.name()));
                    }
                    ("=", Ok(d)) => assert_eq!(d.status, *status, "{status} + {}", row.0),
                    ("x" | "=", other) => {
                        panic!("{status} + {}: expected {expected}, got {other:?}", row.0)
                    }
                    (target, Ok(d)) => assert_eq!(
                        d.status,
                        ThreadStatus::from_str(target).unwrap(),
                        "{status} + {}",
                        row.0
                    ),
                    (target, Err(e)) => panic!("{status} + {}: expected {target}, got {e}", row.0),
                }
            }
        }
    }

    fn d(status: ThreadStatus, input: Input) -> Decision {
        next(status, input).unwrap()
    }

    #[test]
    fn admission_issues_a_grant_and_wants_a_running_sandbox() {
        let x = d(ThreadStatus::Queued, Input::Admitted { resume: false });
        assert_eq!(x.desired, Some(SandboxDesiredState::Running));
        assert!(x.issue_grant && !x.revoke_grant && !x.release_lease);
    }

    #[test]
    fn suspend_stop_and_failure_release_the_seat_and_revoke_the_grant() {
        for status in [
            ThreadStatus::Provisioning,
            ThreadStatus::Idle,
            ThreadStatus::Running,
            ThreadStatus::Resuming,
        ] {
            for input in [
                Input::SuspendRequested,
                Input::StopRequested,
                Input::Fatal(FailureClass::Timeout),
                Input::FinishRequested,
            ] {
                let x = d(status, input);
                assert!(
                    x.release_lease && x.revoke_grant,
                    "{status} + {}",
                    input.name()
                );
                assert!(x.desired.is_some());
            }
        }
        // Stop revokes a leftover grant even when there is nothing to suspend.
        for status in [
            ThreadStatus::Suspended,
            ThreadStatus::Done,
            ThreadStatus::Failed,
        ] {
            let x = d(status, Input::StopRequested);
            assert!(x.revoke_grant && x.stopped && x.status == status);
        }
    }

    #[test]
    fn setup_failure_is_a_warning_and_not_a_failure() {
        for status in [
            ThreadStatus::Provisioning,
            ThreadStatus::Resuming,
            ThreadStatus::Idle,
            ThreadStatus::Running,
        ] {
            let x = d(status, Input::SetupFailed);
            assert_eq!(x.status, status);
            assert_eq!(x.failure, None);
            assert_eq!(x.warning, Some("setup.failed"));
        }
    }

    #[test]
    fn fatal_classes_are_carried_through() {
        for class in FailureClass::ALL {
            let x = d(ThreadStatus::Provisioning, Input::Fatal(*class));
            assert_eq!((x.status, x.failure), (ThreadStatus::Failed, Some(*class)));
        }
    }

    #[test]
    fn turns_set_and_clear_the_waiting_reason() {
        assert_eq!(
            d(ThreadStatus::Running, Input::TurnCompleted).waiting,
            Waiting::Set(WaitingReason::Reply)
        );
        assert_eq!(
            d(ThreadStatus::Idle, Input::TurnStarted).waiting,
            Waiting::Clear
        );
        assert_eq!(
            d(ThreadStatus::Idle, Input::ApprovalTimedOut).waiting,
            Waiting::Set(WaitingReason::Approval)
        );
    }

    #[test]
    fn reopen_resumes_a_finished_thread_with_a_grant_and_clears_finished_at() {
        let d = reopen();
        assert_eq!(d.status, ThreadStatus::Resuming);
        assert_eq!(d.desired, Some(SandboxDesiredState::Running));
        assert!(d.issue_grant && d.clear_failure && !d.finished && !d.release_lease);
        // The status machine itself still refuses a resume from done.
        assert!(next(ThreadStatus::Done, Input::ResumeRequested).is_err());
    }

    #[test]
    fn resume_and_retry_effects() {
        let r = d(ThreadStatus::Suspended, Input::ResumeRequested);
        assert!(r.issue_grant && r.desired == Some(SandboxDesiredState::Running));
        let t = d(ThreadStatus::Failed, Input::RetryRequested);
        assert!(t.clear_failure);
        let q = d(ThreadStatus::Provisioning, Input::CapacityExhausted);
        assert!(q.release_lease && q.revoke_grant);
    }
}
