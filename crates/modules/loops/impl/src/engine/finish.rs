//! Every way a run ends goes through [`end_run`] (AG7 D5): the final status, the run record, the
//! grant, the event, the loop's last-run figures, the durable host cleanup and the next queued
//! run, all in the caller's transaction.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_db::Tx;
use wrapt_graph::EntityMetaPatch;
use wrapt_jobs::JobDraft;
use wrapt_loops_api::{ErrorClass, LoopStatus, LoopsError, PauseCause, RunMode, RunStatus};

use super::admit::promote_queued;
use super::events::{emit_run, ended_event};
use super::store::{self, RunRow};
use crate::repo::{self, LoopRow, Stamp};
use crate::service::{Service, stamp, unavailable};
use crate::{LoopsDeps, STOP_HOST_KIND};

/// The longest stored error message, in characters.
const MAX_MESSAGE: usize = 500;

/// How a run ends.
#[derive(Debug, Clone)]
pub(crate) enum Ending {
    /// The body finished: `succeeded`, `needs_review` or `test` by the run's mode and outputs.
    Completed,
    /// Nothing to do, or no room: `skipped` with a reason.
    Skipped { reason: String },
    /// `failed`, or `timed_out` for the `timeout` class.
    Failed { class: ErrorClass, message: String },
    /// Cancelled by a person (or the pause that cancels).
    Cancelled,
}

impl Ending {
    pub(crate) fn failed(class: ErrorClass, message: impl Into<String>) -> Self {
        Self::Failed {
            class,
            message: message.into(),
        }
    }

    pub(crate) fn skipped(reason: impl Into<String>) -> Self {
        Self::Skipped {
            reason: reason.into(),
        }
    }
}

/// Ends the run `run_id` (a no-op when it already ended) and returns it as it now is.
///
/// Locks the loop, then the run; updates the run, the graph chip and the loop's last-run figures;
/// pauses the loop when the run failed with `permission_revoked`; revokes the run's grant;
/// enqueues `loops.stop_host` for a run with a thread; emits the run event; and starts the next
/// waiting run.
pub(crate) async fn end_run(
    deps: &LoopsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    run_id: Uuid,
    ending: Ending,
) -> Result<Option<RunRow>, LoopsError> {
    let Some(probe) = store::run_by_id(tx, run_id, false)
        .await
        .map_err(unavailable)?
    else {
        return Ok(None);
    };
    // Lock order: the loop, then the run (as admission does).
    let loop_row = repo::lock(tx, cx.principal(), repo::Which::Id(probe.loop_id)).await?;
    let Some(run) = store::run_by_id(tx, run_id, true)
        .await
        .map_err(unavailable)?
    else {
        return Ok(None);
    };
    if run.is_final() {
        return Ok(None);
    }
    let now = cx.now();

    let (status, class, message, skip_reason) = match &ending {
        Ending::Completed => {
            let status = if run.mode() == RunMode::Test {
                RunStatus::Test
            } else if store::has_pending_output(tx, run.id)
                .await
                .map_err(unavailable)?
            {
                RunStatus::NeedsReview
            } else {
                RunStatus::Succeeded
            };
            (status, None, None, None)
        }
        Ending::Skipped { reason } => (RunStatus::Skipped, None, None, Some(reason.clone())),
        Ending::Failed { class, message } => {
            let status = if *class == ErrorClass::Timeout {
                RunStatus::TimedOut
            } else {
                RunStatus::Failed
            };
            let message: String = message.chars().take(MAX_MESSAGE).collect();
            (status, Some(*class), Some(message), None)
        }
        Ending::Cancelled => (RunStatus::Cancelled, None, None, None),
    };
    sqlx::query(
        "UPDATE loops.run
         SET status = $2, finished_at = $3, error_class = $4, error_message = $5,
             skip_reason = coalesce($6, skip_reason)
         WHERE id = $1",
    )
    .bind(run.id)
    .bind(status.as_str())
    .bind(now)
    .bind(class.map(ErrorClass::as_str))
    .bind(&message)
    .bind(&skip_reason)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    let ended = store::run_by_id(tx, run.id, false)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| unavailable("the run vanished"))?;
    store::append_event(
        tx,
        run.id,
        now,
        "status",
        json!({"status": status.as_str(), "error_class": class.map(ErrorClass::as_str)}),
    )
    .await
    .map_err(unavailable)?;

    deps.graph
        .update_entity(
            tx,
            run.id,
            EntityMetaPatch {
                title: None,
                chip_state: Some(Some(status.as_str().to_owned())),
                acl: None,
            },
        )
        .await
        .map_err(unavailable)?;

    // The loop's figures come from normal runs that ran; a skipped run changes nothing.
    if ended.mode() == RunMode::Normal && status != RunStatus::Skipped {
        let failures = match status {
            RunStatus::Succeeded | RunStatus::NeedsReview => Some(0),
            RunStatus::Failed | RunStatus::TimedOut => {
                Some(loop_row.consecutive_failures.saturating_add(1))
            }
            _ => None,
        };
        sqlx::query(
            "UPDATE loops.loop
             SET last_run_id = $2, last_run_status = $3, last_run_at = $4,
                 consecutive_failures = coalesce($5, consecutive_failures)
             WHERE id = $1",
        )
        .bind(loop_row.id)
        .bind(ended.id)
        .bind(status.as_str())
        .bind(now)
        .bind(failures)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }

    emit_run(deps, tx, &loop_row, &ended, ended_event(status)).await?;

    let stamp = stamp(cx)?;
    if class == Some(ErrorClass::PermissionRevoked)
        && ended.mode() == RunMode::Normal
        && loop_row.status == LoopStatus::Active.as_str()
    {
        // The owner lost access (or the grant was cut): the loop stops until someone looks.
        let reason = message
            .clone()
            .unwrap_or_else(|| "The owner lost access to what the loop declares.".to_owned());
        Service::new(deps.clone())
            .apply_pause(
                tx,
                &loop_row,
                PauseCause::PermissionRevoked,
                Some(reason),
                false,
                &stamp,
            )
            .await?;
    }
    let after = repo::reload(tx, loop_row.id).await?;
    after_run_ended(deps, tx, &after, &ended, &stamp).await?;

    if let Some(grant) = run.grant_id {
        revoke_grant(deps, cx, grant).await;
    }
    if let Some(thread) = &run.thread_ref {
        enqueue_stop_host(deps, tx, run.id, StopTarget::Thread(thread)).await?;
    } else if host_start_began(tx, run.id).await? {
        // The host may hold a session whose start was committed there but not here (AG6d D15).
        let run_ref = run.reference(&loop_row.key());
        enqueue_stop_host(deps, tx, run.id, StopTarget::Run(&run_ref)).await?;
    }
    // A finished run frees a slot.
    Box::pin(promote_queued(deps, tx, cx, &after)).await?;
    Ok(Some(ended))
}

/// The failures in a row after which the engine pauses a loop (LOOP-FR-62).
const AUTO_PAUSE_AFTER: i32 = 3;

/// The auto-pause rule (FR-62, the MVP rule only): the loop's third consecutive failed or
/// timed-out **normal** run pauses it with cause `auto_failures`, through the same internals as
/// the service's pause, in the run-ending transaction. The `loops.loop.paused` event raises the
/// Inbox item. `loop_row` is the loop after this run's figures.
async fn after_run_ended(
    deps: &LoopsDeps,
    tx: &mut Tx,
    loop_row: &LoopRow,
    run: &RunRow,
    stamp: &Stamp,
) -> Result<(), LoopsError> {
    let failed = matches!(run.status(), RunStatus::Failed | RunStatus::TimedOut);
    if run.mode() == RunMode::Normal
        && failed
        && loop_row.status == LoopStatus::Active.as_str()
        && loop_row.consecutive_failures >= AUTO_PAUSE_AFTER
    {
        Service::new(deps.clone())
            .apply_pause(
                tx,
                loop_row,
                PauseCause::AutoFailures,
                Some(format!("Paused after {AUTO_PAUSE_AFTER} failed runs")),
                false,
                stamp,
            )
            .await?;
    }
    Ok(())
}

/// Revokes the run's grant; a grant that is gone or already revoked is fine, any other failure is
/// logged and left to the reconciler.
pub(crate) async fn revoke_grant(deps: &LoopsDeps, cx: &Ctx, grant: Uuid) {
    match deps
        .identity
        .agent_grants()
        .revoke(cx, GrantId::from_uuid(grant), "the run ended")
        .await
    {
        Ok(()) | Err(wrapt_identity::IdentityError::NotFound) => {}
        Err(error) => {
            tracing::warn!(%error, "revoking a run's grant failed; the reconciler retries");
        }
    }
}

/// What the stop job addresses: the recorded thread, or the run by reference.
pub(crate) enum StopTarget<'a> {
    Thread(&'a str),
    Run(&'a str),
}

/// Whether the sandbox body began a host start (its `host.starting` marker) that the host did not
/// refuse.
async fn host_start_began(tx: &mut Tx, run_id: Uuid) -> Result<bool, LoopsError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM loops.run_event WHERE run_id = $1 AND kind = 'host.starting')
            AND NOT EXISTS (SELECT 1 FROM loops.run_event
                            WHERE run_id = $1 AND kind = 'host.start_refused')",
    )
    .bind(run_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

/// Enqueues the durable cleanup of the run's host session, one job per run.
pub(crate) async fn enqueue_stop_host(
    deps: &LoopsDeps,
    tx: &mut Tx,
    run_id: Uuid,
    target: StopTarget<'_>,
) -> Result<(), LoopsError> {
    let Some(jobs) = deps.jobs.get() else {
        tracing::warn!("no jobs handle; the host cleanup is left to the reconciler");
        return Ok(());
    };
    let args = match target {
        StopTarget::Thread(thread) => json!({"run_id": run_id, "thread_ref": thread}),
        StopTarget::Run(run_ref) => json!({"run_id": run_id, "run_ref": run_ref}),
    };
    let draft =
        JobDraft::new(STOP_HOST_KIND, &args).unique_key(&format!("{STOP_HOST_KIND}:{run_id}"));
    jobs.enqueue(tx, draft).await.map_err(unavailable)?;
    Ok(())
}
