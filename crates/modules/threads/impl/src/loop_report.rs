//! Reporting a loop-run thread's ending to Loops, durably (AG6d plan D8): the job
//! `threads.loop_run.report` and the late handle [`LoopsLink`].
//!
//! Every ending of a `loop_run` thread that Loops did not cause is reported once, with the
//! machine seconds of the thread, through `LoopsService::sandbox_finished`:
//!
//! | Ending | Outcome |
//! |---|---|
//! | `turn.completed` `done` | success; the summary is the turn's last agent message |
//! | `turn.completed` `failed` or `interrupted` | `executor_error` |
//! | the thread failed | `executor_error` with the failure class and detail |
//! | suspended by a stop, a freeze, containment or idleness | `executor_error` ("stopped") |
//! | suspended because the owner was deactivated or the grant revoked | `permission_revoked` |
//! | finished by a person | `executor_error` |
//! | the run's time was up ([`crate::loop_expire`]) | `timeout` |
//!
//! The host's own stop (`loop_run_ended`) is the one ending that is not reported: Loops caused it.
//! The request is made in the ending's transaction ([`request_report`]): a marker in
//! `thread.loop_run` keeps it to one per thread, the job's unique key `threads.loop_run.report:
//! <thread id>` keeps it to one at a time. The job retries while Loops is not bound and on a
//! transient error, and completes on `Ok`, `NotFound` and `Conflict`.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};
use wrapt_loops_api::{ErrorClass, LoopsError, LoopsService, SandboxOutcome};
use wrapt_threads_api::{FailureClass, ThreadStatus};

use crate::ThreadsDeps;
use crate::loop_expire::LOOP_RUN_ENDED;
use crate::repo::ThreadRow;
use crate::service::{Failure, unavailable};

/// The kind of the report job.
pub const LOOP_RUN_REPORT_KIND: &str = "threads.loop_run.report";

/// The longest summary or error message Loops takes.
const MAX_TEXT: usize = 500;
/// What a finished turn says when the agent never wrote a message.
const NO_REPORT: &str = "The session finished its turn without a report.";

/// The handle to Loops that the report job calls (`LoopsService::sandbox_finished`). The
/// composition root binds it once, where it builds the Loops service; until then the job retries.
#[derive(Clone, Default)]
pub struct LoopsLink(Arc<OnceLock<Arc<dyn LoopsService>>>);

impl LoopsLink {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the Loops service once. Returns whether this value was bound.
    pub fn bind(&self, loops: Arc<dyn LoopsService>) -> bool {
        self.0.set(loops).is_ok()
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn LoopsService>> {
        self.0.get()
    }

    /// The bound Loops service, once bound (the composition root's move freeze pauses loops
    /// through it, OV4f).
    #[must_use]
    pub fn service(&self) -> Option<Arc<dyn LoopsService>> {
        self.0.get().cloned()
    }
}

impl std::fmt::Debug for LoopsLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopsLink")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// How a loop-run thread ended, before it is given the thread's machine seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReportOutcome {
    /// The run's time was up.
    Timeout,
    /// A turn ended `done`; the summary is the last agent message.
    TurnDone,
    /// A turn ended `failed`.
    TurnFailed,
    /// A turn ended `interrupted`.
    TurnInterrupted,
    /// The thread failed with this class and, when it has one, this detail.
    Failed(FailureClass, Option<String>),
    /// The thread was stopped for this reason (`stopped`, `frozen`, `contained`, `idle`, ...).
    Stopped(String),
    /// The owner was deactivated or the run's grant was revoked.
    PermissionRevoked,
    /// A person finished the thread before the run reported.
    Finished,
}

impl ReportOutcome {
    /// The outcome of a status change, or `None` when it is not an ending (or is the host's own
    /// stop).
    pub(crate) fn for_status(
        to: ThreadStatus,
        reason: &str,
        failure: Option<FailureClass>,
        detail: Option<&str>,
    ) -> Option<Self> {
        if reason == LOOP_RUN_ENDED {
            return None;
        }
        match to {
            ThreadStatus::Failed => Some(Self::Failed(
                failure.unwrap_or(FailureClass::Other),
                detail.filter(|d| !d.is_empty()).map(str::to_owned),
            )),
            ThreadStatus::Suspended => Some(match reason {
                "owner_deactivated" | "grant_revoked" => Self::PermissionRevoked,
                other => Self::Stopped(other.to_owned()),
            }),
            ThreadStatus::Done => Some(Self::Finished),
            _ => None,
        }
    }

    /// The outcome of a `turn.completed` event with this `status`, or `None` for an unknown one.
    pub(crate) fn for_turn(status: &str) -> Option<Self> {
        match status {
            "done" => Some(Self::TurnDone),
            "failed" => Some(Self::TurnFailed),
            "interrupted" => Some(Self::TurnInterrupted),
            _ => None,
        }
    }

    fn into_outcome(self, summary: Option<&str>, seconds: i64) -> SandboxOutcome {
        let usage = Some(json!({"sandbox_seconds": seconds}));
        let failed = |class: ErrorClass, message: String| SandboxOutcome {
            succeeded: false,
            summary: None,
            result: None,
            error_class: Some(class),
            error_message: Some(clip(&message)),
            usage: usage.clone(),
        };
        match self {
            Self::TurnDone => SandboxOutcome {
                succeeded: true,
                summary: Some(clip(summary.unwrap_or(NO_REPORT))),
                result: None,
                error_class: None,
                error_message: None,
                usage,
            },
            Self::TurnFailed => failed(
                ErrorClass::ExecutorError,
                "The agent's turn failed before the run reported.".to_owned(),
            ),
            Self::TurnInterrupted => failed(
                ErrorClass::ExecutorError,
                "The agent's turn was interrupted before the run reported.".to_owned(),
            ),
            Self::Failed(class, detail) => failed(
                ErrorClass::ExecutorError,
                match detail {
                    Some(detail) => format!("The thread failed: {}. {detail}", class.as_str()),
                    None => format!("The thread failed: {}.", class.as_str()),
                },
            ),
            Self::Stopped(reason) => failed(
                ErrorClass::ExecutorError,
                format!("The thread was stopped: {reason}"),
            ),
            Self::PermissionRevoked => failed(
                ErrorClass::PermissionRevoked,
                "The run lost its permission: the owner or the grant is no longer valid."
                    .to_owned(),
            ),
            Self::Finished => failed(
                ErrorClass::ExecutorError,
                "The thread was finished before the run reported.".to_owned(),
            ),
            Self::Timeout => failed(ErrorClass::Timeout, "The run's time was up.".to_owned()),
        }
    }
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

/// The arguments of the report job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReportArgs {
    /// The run, `L-6/run-42`.
    pub(crate) run_ref: String,
    /// What to tell Loops.
    pub(crate) outcome: SandboxOutcome,
}

/// The machine seconds of a thread so far (THR-FR-110); 0 when it has no sandbox yet.
pub(crate) async fn machine_seconds(
    tx: &mut Tx,
    thread: Uuid,
    now: Timestamp,
) -> Result<i64, Failure> {
    let seconds: Option<i64> = sqlx::query_scalar(
        "SELECT running_seconds + CASE WHEN running_since IS NULL THEN 0
                ELSE GREATEST(0, floor(extract(epoch FROM ($2::timestamptz - running_since))))::bigint
            END
         FROM threads.sandbox WHERE thread_id = $1",
    )
    .bind(thread)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(seconds.unwrap_or(0))
}

/// The last thing the agent said, for a finished turn's summary. `up_to` bounds it to the events
/// stored at or before that `seq`: the ingest path reacts to a batch after storing all of it, so
/// a message that came after the turn's end must not become its summary.
async fn last_agent_message(
    tx: &mut Tx,
    thread: Uuid,
    up_to: Option<i64>,
) -> Result<Option<String>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT payload ->> 'text' FROM threads.event
         WHERE thread_id = $1 AND kind = 'message.agent' AND parent IS NULL AND payload ->> 'text' <> ''
           AND ($2::bigint IS NULL OR seq <= $2)
         ORDER BY seq DESC LIMIT 1",
    )
    .bind(thread)
    .bind(up_to)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Requests, in the ending's transaction, that `outcome` be reported to Loops for this thread:
/// enqueues `threads.loop_run.report`. Only the first request of a thread is kept, so a thread
/// reports once; a thread that is not a loop run, or has no run reference, reports nothing.
/// `summary_up_to` is the `seq` of the event that ends the turn, when the caller reacts to a
/// stored event (see `last_agent_message`); the other callers pass `None`.
///
/// # Errors
/// A database or jobs failure, which rolls the ending back.
pub(crate) async fn request_report(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    thread: &ThreadRow,
    outcome: ReportOutcome,
    at: Timestamp,
    summary_up_to: Option<i64>,
) -> Result<(), Failure> {
    let Some(run_ref) = thread.loop_run_ref.as_deref() else {
        return Ok(());
    };
    let Some(jobs) = deps.jobs.get() else {
        tracing::warn!("a loop-run thread ended before the jobs were wired; no report");
        return Ok(());
    };
    // The marker makes it once, whatever the jobs queue does with a finished job's key.
    let marked = sqlx::query(
        "UPDATE threads.thread
         SET loop_run = loop_run || jsonb_build_object('report_requested', $2::text)
         WHERE id = $1 AND loop_run IS NOT NULL AND NOT jsonb_exists(loop_run, 'report_requested')",
    )
    .bind(thread.id)
    .bind(at.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if marked == 0 {
        return Ok(());
    }
    let summary = if outcome == ReportOutcome::TurnDone {
        last_agent_message(tx, thread.id, summary_up_to).await?
    } else {
        None
    };
    let seconds = machine_seconds(tx, thread.id, at).await?;
    let args = ReportArgs {
        run_ref: run_ref.to_owned(),
        outcome: outcome.into_outcome(summary.as_deref(), seconds),
    };
    let draft = JobDraft::new(LOOP_RUN_REPORT_KIND, &args)
        .unique_key(&format!("{LOOP_RUN_REPORT_KIND}:{}", thread.id))
        .priority(0);
    jobs.enqueue(tx, draft).await.map_err(|e| match e {
        wrapt_jobs::JobsError::Db(e) => Failure::Db(e),
        other => Failure::Error(unavailable(other)),
    })?;
    Ok(())
}

struct Handler {
    deps: ThreadsDeps,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ReportArgs = job.args()?;
            // Reporting is not switched off with the module: the run is waiting for it.
            let Some(loops) = self.deps.loops.get() else {
                return Err(JobError::retryable("Loops is not wired yet"));
            };
            let cx = Ctx::system("threads", self.deps.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = loops.sandbox_finished(&cx, &args.run_ref, args.outcome) => match result {
                    Ok(()) => Ok(()),
                    Err(LoopsError::NotFound | LoopsError::Conflict(_)) => {
                        tracing::info!("Loops had no open sandbox run to finish; nothing to report");
                        Ok(())
                    }
                    Err(_) => Err(JobError::retryable("Loops could not take the report")),
                },
            }
        })
    }
}

/// `threads.loop_run.report`: tells Loops how a loop-run thread ended (D8). Critical, up to 20
/// attempts with backoff.
#[must_use]
pub fn loop_run_report_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: LOOP_RUN_REPORT_KIND,
            queue: "default",
            max_attempts: 20,
            timeout: Duration::from_secs(60),
            critical: true,
        },
        Arc::new(Handler { deps }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(to: ThreadStatus, reason: &str) -> Option<ReportOutcome> {
        ReportOutcome::for_status(to, reason, Some(FailureClass::Boot), None)
    }

    #[test]
    fn a_failure_detail_follows_the_class_and_none_leaves_the_text_as_it_was() {
        let message = |detail: Option<&str>| {
            ReportOutcome::for_status(
                ThreadStatus::Failed,
                "x",
                Some(FailureClass::DriverFailed),
                detail,
            )
            .unwrap()
            .into_outcome(None, 0)
            .error_message
            .unwrap()
        };
        assert_eq!(message(None), "The thread failed: driver_failed.");
        assert_eq!(message(Some("")), "The thread failed: driver_failed.");
        assert_eq!(
            message(Some("unknown skill \"x\"")),
            "The thread failed: driver_failed. unknown skill \"x\""
        );
        assert_eq!(message(Some(&"d".repeat(900))).chars().count(), 500);
    }

    #[test]
    fn every_ending_of_d8_has_its_outcome() {
        assert_eq!(
            outcome(ThreadStatus::Failed, "x"),
            Some(ReportOutcome::Failed(FailureClass::Boot, None))
        );
        for reason in ["stopped", "frozen", "contained", "idle", "suspended", "ttl"] {
            assert_eq!(
                outcome(ThreadStatus::Suspended, reason),
                Some(ReportOutcome::Stopped(reason.to_owned())),
                "{reason}"
            );
        }
        for reason in ["owner_deactivated", "grant_revoked"] {
            assert_eq!(
                outcome(ThreadStatus::Suspended, reason),
                Some(ReportOutcome::PermissionRevoked),
                "{reason}"
            );
        }
        assert_eq!(
            outcome(ThreadStatus::Done, "finished"),
            Some(ReportOutcome::Finished)
        );
        assert_eq!(
            ReportOutcome::for_turn("done"),
            Some(ReportOutcome::TurnDone)
        );
        assert_eq!(
            ReportOutcome::for_turn("failed"),
            Some(ReportOutcome::TurnFailed)
        );
        assert_eq!(
            ReportOutcome::for_turn("interrupted"),
            Some(ReportOutcome::TurnInterrupted)
        );
        assert_eq!(ReportOutcome::for_turn("other"), None);
    }

    #[test]
    fn the_hosts_own_stop_and_ordinary_changes_are_not_endings() {
        for to in [
            ThreadStatus::Suspended,
            ThreadStatus::Done,
            ThreadStatus::Failed,
        ] {
            assert_eq!(outcome(to, LOOP_RUN_ENDED), None);
        }
        for to in [
            ThreadStatus::Queued,
            ThreadStatus::Provisioning,
            ThreadStatus::Idle,
            ThreadStatus::Running,
        ] {
            assert_eq!(outcome(to, "stopped"), None);
        }
    }

    #[test]
    fn outcomes_carry_the_error_class_and_the_machine_seconds() {
        let o = ReportOutcome::PermissionRevoked.into_outcome(None, 7);
        assert!(!o.succeeded);
        assert_eq!(o.error_class, Some(ErrorClass::PermissionRevoked));
        assert_eq!(o.usage, Some(json!({"sandbox_seconds": 7})));
        let o = ReportOutcome::Timeout.into_outcome(None, 0);
        assert_eq!(o.error_class, Some(ErrorClass::Timeout));
        let o = ReportOutcome::TurnDone.into_outcome(Some(&"y".repeat(900)), 1);
        assert!(o.succeeded);
        assert_eq!(o.summary.unwrap().chars().count(), 500);
        let o = ReportOutcome::TurnDone.into_outcome(None, 1);
        assert_eq!(o.summary.as_deref(), Some(NO_REPORT));
    }
}
