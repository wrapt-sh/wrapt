//! The approval timeout (plan D10): an approval nobody answers for 30 minutes leaves its thread
//! `idle` with `waiting_reason = approval`. The approval stays pending, so it can still be
//! answered and its Inbox item stays.

use jiff::SignedDuration;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::ThreadsError;

use crate::lifecycle::Input;
use crate::repo::{self, Which};
use crate::service::transition::Extra;
use crate::service::{Failure, Service};
use crate::{SCHEMA, ThreadsDeps};

/// How long an approval may wait before the thread stops looking busy.
pub const TIMEOUT_MINUTES: i64 = 30;

fn cutoff(now: Timestamp) -> Timestamp {
    Timestamp::from_jiff(now.as_jiff() - SignedDuration::from_mins(TIMEOUT_MINUTES))
}

/// Moves every thread whose current-generation approval has waited 30 minutes to
/// `idle`/`approval`. Returns how many threads changed; running it again changes none.
///
/// # Errors
/// `Unavailable`.
pub async fn timeout(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = Ctx::system("threads.approval_timeout", deps.clock.clone());
    let before = cutoff(cx.now());
    let threads: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT DISTINCT a.thread_id FROM threads.approval a
                 JOIN threads.thread t ON t.id = a.thread_id
                 JOIN threads.sandbox s ON s.thread_id = a.thread_id AND s.generation = a.generation
                 WHERE a.status = 'pending' AND a.requested_at <= $1
                   AND t.status IN ('running', 'idle') AND t.deleted_at IS NULL
                   AND t.waiting_reason IS DISTINCT FROM 'approval'
                 LIMIT 200",
            )
            .bind(before)
            .fetch_all(&mut **tx)
            .await?;
            rows.iter()
                .map(|r| r.try_get("thread_id").map_err(Failure::from))
                .collect::<Result<Vec<Uuid>, Failure>>()
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let service = Service::new(deps.clone());
    let mut changed = 0;
    for id in threads {
        let done = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let mut row = repo::read_system(tx, Which::Id(id), true).await?;
                // The thread may have moved on since the scan.
                if row.waiting_reason == Some(wrapt_threads_api::WaitingReason::Approval) {
                    return Ok::<_, Failure>(false);
                }
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM threads.approval a
                     JOIN threads.sandbox s ON s.thread_id = a.thread_id AND s.generation = a.generation
                     WHERE a.thread_id = $1 AND a.status = 'pending' AND a.requested_at <= $2)",
                )
                .bind(id)
                .bind(before)
                .fetch_one(&mut **tx)
                .await?;
                if !waiting {
                    return Ok(false);
                }
                let extra = Extra {
                    reason: "approval_timeout",
                    ..Extra::default()
                };
                match service
                    .transition(tx, &cx, &mut row, Input::ApprovalTimedOut, &extra)
                    .await
                {
                    Ok(applied) => Ok(applied.changed),
                    Err(Failure::Error(ThreadsError::Conflict(_))) => Ok(false),
                    Err(e) => Err(e),
                }
            })
        })
        .await
        .map_err(ThreadsError::from)?;
        if done {
            changed += 1;
        }
    }
    Ok(changed)
}
