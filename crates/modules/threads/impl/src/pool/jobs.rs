//! The pool's periodic work (plan D3, D6, D11): the queue dispatcher, the uncool job and the
//! release watchdog. Each function opens short transactions per thread or bucket, so a failure
//! on one never blocks the rest, and each is idempotent (a lease loss or timeout runs it again).

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::{
    BucketStatus, SandboxDesiredState, ThreadStatus, ThreadsError, WaitingReason,
};

use super::ops::active_lease as active_lease_of;
use super::{BucketRow, RELEASE_WATCHDOG_MINUTES, emit_bucket_status};
use crate::lifecycle::Input;
use crate::repo::{self, Which};
use crate::service::transition::Extra;
use crate::service::{Failure, Service, unavailable};
use crate::{SCHEMA, ThreadsDeps};

const BATCH: i64 = 200;
/// Pages one dispatch run reads (`BATCH` threads each), so a run stays bounded.
const MAX_PAGES: usize = 50;

/// Asks for a dispatch run in `tx` (a slot or a seat was just freed), so a queued thread does not
/// wait for the next minute. At most one such job waits at a time (unique key). A process that has
/// no jobs handle (tests, tools) does nothing: the schedule catches up.
///
/// # Errors
/// A database failure of the enqueue.
pub(crate) async fn nudge_dispatch(
    deps: &ThreadsDeps,
    tx: &mut wrapt_db::Tx,
) -> Result<(), Failure> {
    let Some(jobs) = deps.jobs.get() else {
        return Ok(());
    };
    let draft = wrapt_jobs::JobDraft::new("threads.dispatch", &serde_json::json!({}))
        .unique_key("threads.dispatch:nudge");
    match jobs.enqueue(tx, draft).await {
        Ok(_) => Ok(()),
        Err(wrapt_jobs::JobsError::Db(e)) => Err(Failure::Db(e)),
        Err(other) => Err(Failure::Error(unavailable(other))),
    }
}

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.pool", deps.clock.clone())
}

fn minus_minutes(ts: Timestamp, minutes: i64) -> Timestamp {
    Timestamp::from_jiff(ts.as_jiff() - jiff::SignedDuration::from_mins(minutes))
}

/// Admits queued threads that now have a slot and a seat: interactive threads before loop runs,
/// oldest first (`queue_entered_at`). Threads that stay queued get no new event. Returns how many
/// it admitted.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the queue cannot be read.
pub async fn dispatch(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let service = Service::new(deps.clone());
    let cx = system(deps);
    let mut admitted = 0;
    // Page through the queue in scheduling order with a keyset cursor, so threads blocked on
    // one runner (offline or full) never hide an eligible thread behind them. Bounded per run.
    let mut cursor: Option<Cursor> = None;
    for _ in 0..MAX_PAGES {
        let page: Vec<Cursor> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let cursor = cursor.clone();
            Box::pin(async move {
                let rows = sqlx::query(
                    "SELECT id, (kind = 'loop_run') AS late, queue_entered_at, number
                     FROM threads.thread
                     WHERE status = 'queued' AND deleted_at IS NULL
                       AND ($1::bool IS NULL
                            OR ((kind = 'loop_run'), coalesce(queue_entered_at, 'infinity'), number)
                               > ($1::bool, coalesce($2::timestamptz, 'infinity'), $3::bigint))
                     ORDER BY (kind = 'loop_run'), coalesce(queue_entered_at, 'infinity'), number
                     LIMIT $4",
                )
                .bind(cursor.as_ref().map(|c| c.late))
                .bind(cursor.as_ref().and_then(|c| c.entered))
                .bind(cursor.as_ref().map_or(0, |c| c.number))
                .bind(BATCH)
                .fetch_all(&mut **tx)
                .await?;
                rows.iter()
                    .map(|r| {
                        Ok::<_, Failure>(Cursor {
                            id: r.try_get("id")?,
                            late: r.try_get("late")?,
                            entered: r.try_get("queue_entered_at")?,
                            number: r.try_get("number")?,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
        })
        .await
        .map_err(ThreadsError::from)?;
        let full = i64::try_from(page.len()).is_ok_and(|n| n == BATCH);
        let Some(last) = page.last().cloned() else {
            break;
        };
        let ids: Vec<Uuid> = page.iter().map(|c| c.id).collect();
        cursor = Some(last);
        admitted += dispatch_page(deps, &service, &cx, ids).await;
        if !full {
            break;
        }
    }
    if admitted > 0 {
        // Admission opened grant intents; issue them now that the transactions have committed.
        let _ = crate::grants::settle(deps).await;
    }
    Ok(admitted)
}

/// Where a page of the dispatch ended in scheduling order.
#[derive(Debug, Clone)]
struct Cursor {
    id: Uuid,
    late: bool,
    entered: Option<Timestamp>,
    number: i64,
}

/// Tries to admit each queued thread of one page; returns how many were admitted.
async fn dispatch_page(deps: &ThreadsDeps, service: &Service, cx: &Ctx, ids: Vec<Uuid>) -> usize {
    let mut admitted = 0;
    for id in ids {
        let result = retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let mut row = repo::read_system(tx, Which::Id(id), true).await?;
                if row.status != ThreadStatus::Queued {
                    return Ok::<_, Failure>(false);
                }
                match service.admit_row(tx, &cx, &row).await? {
                    crate::admission::Admission::Admitted(_) => {
                        let resume = service.has_workspace(tx, row.id).await?;
                        let extra = Extra::default();
                        service
                            .transition(tx, &cx, &mut row, Input::Admitted { resume }, &extra)
                            .await?;
                        Ok(true)
                    }
                    _ => Ok(false),
                }
            })
        })
        .await;
        match result {
            Ok(true) => admitted += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "dispatching one queued thread failed");
            }
        }
    }
    admitted
}

/// Ends cooling: buckets whose `cooling_until` has passed become `ok` again (emitting
/// `threads.bucket.status_changed`), and every thread that waits for capacity either resumes on
/// its own bucket (`restart_driver`) or rotates to another one. Returns how many threads it
/// unblocked.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the work cannot be read.
pub async fn uncool(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = system(deps);
    let cooled: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let cx = cx.clone();
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(
                    "SELECT id FROM threads.capacity_bucket
                     WHERE status = 'cooling' AND cooling_until <= $1 AND removed_at IS NULL ORDER BY label",
                )
                .bind(cx.now())
                .fetch_all(&mut **tx)
                .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    for id in cooled {
        retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let deps = deps.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let Some(mut b) = BucketRow::lock(tx, id).await? else {
                    return Ok::<_, Failure>(());
                };
                if b.status != BucketStatus::Cooling
                    || b.cooling_until
                        .is_none_or(|t| t.as_microsecond() > cx.now().as_microsecond())
                {
                    return Ok(());
                }
                let from = b.status;
                b.status = BucketStatus::Ok;
                b.cooling_until = None;
                b.version = b.version.next().ok_or_else(|| unavailable("version"))?;
                sqlx::query(
                    "UPDATE threads.capacity_bucket SET status = 'ok', cooling_until = NULL,
                            version = $2, updated_at = $3 WHERE id = $1",
                )
                .bind(id)
                .bind(b.version)
                .bind(cx.now())
                .execute(&mut **tx)
                .await?;
                emit_bucket_status(&deps, tx, &b, from).await?;
                Ok(())
            })
        })
        .await
        .map_err(ThreadsError::from)?;
    }
    let service = Service::new(deps.clone());
    let waiting: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(
                    "SELECT id FROM threads.thread
                     WHERE waiting_reason = $1 AND deleted_at IS NULL ORDER BY number LIMIT $2",
                )
                .bind(WaitingReason::Capacity.as_str())
                .bind(BATCH)
                .fetch_all(&mut **tx)
                .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let mut unblocked = 0;
    for id in waiting {
        let moved = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let mut row = repo::read_system(tx, Which::Id(id), true).await?;
                if row.waiting_reason != Some(WaitingReason::Capacity) {
                    return Ok::<_, Failure>(false);
                }
                let Some(lease) = active_lease_of(tx, row.id).await? else {
                    service.clear_capacity_wait(tx, &cx, &mut row).await?;
                    return Ok(true);
                };
                let usable: bool = sqlx::query_scalar(
                    "SELECT status = 'ok' OR (status = 'cooling' AND cooling_until <= $2)
                     FROM threads.capacity_bucket WHERE id = $1",
                )
                .bind(lease.bucket_id)
                .bind(cx.now())
                .fetch_one(&mut **tx)
                .await?;
                if usable {
                    // The bucket is back: the driver restarts on the same seat.
                    service
                        .enqueue_driver_command(
                            tx,
                            &cx,
                            row.id,
                            wrapt_threads_api::DriverCommandKind::RestartDriver,
                            &serde_json::json!({"reason": "capacity_back"}),
                        )
                        .await?;
                    service.clear_capacity_wait(tx, &cx, &mut row).await?;
                    return Ok(true);
                }
                if service
                    .try_rotate(tx, &cx, &row, &lease, "limit_hit")
                    .await?
                {
                    service.clear_capacity_wait(tx, &cx, &mut row).await?;
                    return Ok(true);
                }
                Ok(false)
            })
        })
        .await;
        match moved {
            Ok(true) => unblocked += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "resuming one waiting thread failed");
            }
        }
    }
    Ok(unblocked)
}

/// Suspends the sandbox of every thread whose seat has been `releasing` for more than ten
/// minutes without confirmation (detaching the machine removes the credential's tmpfs). The
/// lease stays `releasing` until the control plane reports the detach, so a lost acknowledgement
/// delays reuse of the seat but never shares it. Returns how many sandboxes it asked to suspend.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the work cannot be read.
pub async fn release_watchdog(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = system(deps);
    let service = Service::new(deps.clone());
    let overdue = minus_minutes(cx.now(), RELEASE_WATCHDOG_MINUTES);
    let threads: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(
                    "SELECT DISTINCT thread_id FROM threads.pool_lease
                     WHERE state = 'releasing' AND release_requested_at <= $1",
                )
                .bind(overdue)
                .fetch_all(&mut **tx)
                .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let mut asked = 0;
    // Looked up once, only when there is something to alert about.
    let admins = if threads.is_empty() {
        Vec::new()
    } else {
        crate::sweeps::admin_ids(deps).await.unwrap_or_default()
    };
    for id in threads {
        let did = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            let admins = admins.clone();
            Box::pin(async move {
                let row = repo::read_system(tx, Which::Id(id), true).await?;
                let sandbox = sqlx::query(
                    "SELECT desired_state, state FROM threads.sandbox WHERE thread_id = $1 FOR UPDATE",
                )
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?;
                let Some(sandbox) = sandbox else {
                    // No sandbox ever existed: nothing holds the credential.
                    let confirmed = service
                        .deps
                        .leases
                        .confirm_released(tx, wrapt_threads_api::ThreadId::from_uuid(id))
                        .await?;
                    if confirmed > 0 {
                        nudge_dispatch(&service.deps, tx).await?;
                    }
                    return Ok::<_, Failure>(confirmed > 0);
                };
                let desired: String = sandbox.try_get("desired_state")?;
                if matches!(desired.as_str(), "suspended" | "cold" | "purged") {
                    return Ok(false);
                }
                tracing::warn!(thread = %row.key(), "seat release unconfirmed after ten minutes; suspending the sandbox");
                service
                    .set_desired(tx, &row, SandboxDesiredState::Suspended, cx.now(), false)
                    .await?;
                // "Alerts admins" (D6): the Inbox item `threads.release_unconfirmed` is built
                // from this event for each administrator. Once per suspension, because the
                // desired state changed above (a second run returns early).
                service
                    .emit(
                        tx,
                        &row,
                        "threads.thread.suspended",
                        &wrapt_threads_api::ThreadSuspendedV1 {
                            by: None,
                            reason: "release_unconfirmed".into(),
                            admins,
                            title: crate::sweeps::notice_title(&row),
                        },
                    )
                    .await?;
                Ok(true)
            })
        })
        .await;
        match did {
            Ok(true) => asked += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "release watchdog failed for one thread");
            }
        }
    }
    Ok(asked)
}
