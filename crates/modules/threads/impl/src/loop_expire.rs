//! The durable backstop for loop-run threads (AG6d plan D15): the job `threads.loop_run.expire`.
//!
//! Loops stops a run's thread itself when the run ends. This job covers the case where it cannot:
//! a start whose commit raced the run's end, a lost stop. Ten minutes after a run's deadline (the
//! moment its grant expires) every loop-run thread that is still queued or active is ended:
//!
//! * a **queued** one leaves the queue without ever holding a seat or slot (`done`, with the
//!   result "The run ended before a machine was free");
//! * an **active** one is suspended with the reason `loop_run_ended`, which releases its lease,
//!   frees the slot, revokes the grant and keeps the workspace.
//!
//! Each ending requests a `timeout` report to Loops, once ([`request_report`]). The job is
//! idempotent: an ended thread is no longer a candidate.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::{ThreadFinishedV1, ThreadStatus, ThreadSuspendedV1, ThreadsError};

use crate::grants::RUN_GRACE_SECS;
use crate::lifecycle::Input;
use crate::loop_report::{ReportOutcome, request_report};
use crate::repo::{self, ThreadRow, Which};
use crate::service::transition::Extra;
use crate::service::{Failure, Service};
use crate::{SCHEMA, ThreadsDeps};

/// The `suspended` reason (and the seat and grant release reason) of a run's ending.
pub const LOOP_RUN_ENDED: &str = "loop_run_ended";
/// The result line of a queued run thread that never got a machine.
pub const QUEUED_RESULT: &str = "The run ended before a machine was free";

const BATCH: i64 = 200;

/// Loop-run threads past `deadline_at + 10 minutes` that are still queued or active; `$2`
/// narrows to one thread, `$3` is the batch.
const CANDIDATES: &str = "SELECT t.id FROM threads.thread t
    WHERE t.kind = 'loop_run' AND t.deleted_at IS NULL
      AND t.status IN ('queued', 'provisioning', 'resuming', 'idle', 'running')
      AND (t.loop_run ->> 'deadline_at')::timestamptz + $4::bigint * interval '1 second' <= $1
      AND ($2::uuid IS NULL OR t.id = $2)
    ORDER BY t.number LIMIT $3";

/// Ends every loop-run thread that is still queued or active ten minutes after its run's
/// deadline, and records a `timeout` report for each. Returns how many threads it ended.
///
/// # Errors
/// `Unavailable` when the candidates cannot be read.
pub async fn loop_run_expire(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = Ctx::system("threads.loop_run.expire", deps.clock.clone());
    let now = cx.now();
    let ids: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(CANDIDATES)
                    .bind(now)
                    .bind(None::<Uuid>)
                    .bind(BATCH)
                    .bind(RUN_GRACE_SECS)
                    .fetch_all(&mut **tx)
                    .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let service = Service::new(deps.clone());
    let mut ended = 0;
    for id in ids {
        let done = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            let deps = deps.clone();
            Box::pin(async move {
                let mut row = repo::read_system(tx, Which::Id(id), true).await?;
                // The thread may have moved on since the scan: check again under the lock.
                let still: Option<Uuid> = sqlx::query_scalar(CANDIDATES)
                    .bind(now)
                    .bind(Some(id))
                    .bind(1_i64)
                    .bind(RUN_GRACE_SECS)
                    .fetch_optional(&mut **tx)
                    .await?;
                if still.is_none() {
                    return Ok::<_, Failure>(None);
                }
                let note = end_one(
                    &service,
                    tx,
                    &cx,
                    &mut row,
                    "The run's time was up; the machine was stopped.",
                )
                .await?;
                request_report(&deps, tx, &row, ReportOutcome::Timeout, cx.now(), None).await?;
                Ok(Some(note))
            })
        })
        .await;
        match done {
            Ok(Some(note)) => {
                if let Some(note) = note {
                    crate::chat::publish(deps, std::slice::from_ref(&note)).await;
                }
                ended += 1;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "ending one loop-run thread failed");
            }
        }
    }
    Ok(ended)
}

/// Ends one thread: a queued one is finished, an active one suspended (reason `loop_run_ended`,
/// which the generic ending hook does not report). Shared with the host's stop. `note` is the
/// line the owner sees in the transcript.
pub(crate) async fn end_one(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    row: &mut ThreadRow,
    note: &str,
) -> Result<Option<crate::chat::Appended>, Failure> {
    if row.status == ThreadStatus::Queued {
        let extra = Extra {
            reason: LOOP_RUN_ENDED,
            result: Some(QUEUED_RESULT.to_owned()),
            ..Extra::default()
        };
        let applied = service
            .transition(tx, cx, row, Input::FinishRequested, &extra)
            .await?;
        if applied.changed {
            service
                .emit(
                    tx,
                    row,
                    "threads.thread.finished",
                    &ThreadFinishedV1 {
                        by: None,
                        has_result: true,
                        forced: false,
                    },
                )
                .await?;
        }
        return Ok(None);
    }
    let extra = Extra {
        reason: LOOP_RUN_ENDED,
        ..Extra::default()
    };
    let applied = service
        .transition(tx, cx, row, Input::SuspendRequested, &extra)
        .await?;
    if !applied.changed {
        return Ok(None);
    }
    service
        .emit(
            tx,
            row,
            "threads.thread.suspended",
            &ThreadSuspendedV1 {
                by: None,
                reason: LOOP_RUN_ENDED.into(),
                admins: Vec::new(),
                title: None,
            },
        )
        .await?;
    let note = service
        .append_note(tx, row, cx.now(), "loop_run.ended", note)
        .await?;
    Ok(Some(note))
}
