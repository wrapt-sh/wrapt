//! `loops.reconcile_runs` (every minute) and `loops.stop_host` (AG7 D2, D5): what keeps runs from
//! hanging. The reconciler cancels runs that outlive their wall clock, finalises runs whose
//! workflow ended out of band, revokes grants of finished runs, re-enqueues schedule syncs that
//! lag and carries out a pause that cancels running runs. The stop job tells the host to clean
//! up a run's session until it confirms.

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::{RunState, Workflows};
use wrapt_loops_api::{ErrorClass, LoopsError};

use super::cancel::{cancel_loop_runs, cancel_workflow};
use super::finish::{Ending, end_run};
use super::store::{RUN_COLS, RunRow, run_row_of};
use crate::jobs::enqueue_sync_job;
use crate::service::unavailable;
use crate::{LoopsDeps, SCHEMA};

/// How long after `deadline_at` a run may still be running before it is cancelled.
const OVERDUE_SECS: i64 = 2 * 60;
/// How long a schedule sync may lag before it is enqueued again.
const SYNC_LAG_SECS: i64 = 5 * 60;
/// How far back the reconciler looks for grants of finished runs.
const GRANT_WINDOW_SECS: i64 = 2 * 3_600;
/// Runs handled per pass, so one pass stays short.
const BATCH: i64 = 200;

fn minus(at: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        at.as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(secs))
            .unwrap_or(at.as_jiff()),
    )
}

/// What one pass did, for the logs and the tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Reconciled {
    pub(crate) timed_out: usize,
    pub(crate) finalised: usize,
    pub(crate) grants_revoked: usize,
    pub(crate) syncs: usize,
    pub(crate) pause_cancelled: usize,
}

async fn non_final_runs(deps: &LoopsDeps, cx: &Ctx) -> Result<Vec<RunRow>, LoopsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLS} FROM loops.run r
         WHERE r.status IN ('queued', 'running') AND r.workflow_run_id IS NOT NULL
         ORDER BY r.number LIMIT {BATCH}"
    )))
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(run_row_of)
        .collect::<Result<_, _>>()
        .map_err(unavailable)
}

/// Ends `run_id` in a transaction of its own.
async fn end_in_tx(
    deps: &LoopsDeps,
    cx: &Ctx,
    run_id: Uuid,
    ending: Ending,
) -> Result<(), LoopsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    end_run(deps, &mut tx, cx, run_id, ending).await?;
    tx.commit().await.map_err(unavailable)
}

pub(crate) async fn reconcile(deps: &LoopsDeps, cx: &Ctx) -> Result<Reconciled, LoopsError> {
    let Some(jobs) = deps.jobs.get() else {
        return Err(unavailable("the jobs handle is not bound"));
    };
    let workflows: Workflows<'_> = jobs.workflows();
    let now = cx.now();
    let mut done = Reconciled::default();

    // 1. Runs past their wall clock: mark the cause, then cancel so `abort` runs (D5).
    let overdue_before = minus(now, OVERDUE_SECS);
    for run in non_final_runs(deps, cx).await? {
        let (Some(deadline), Some(workflow)) = (run.deadline_at, run.workflow_run_id) else {
            continue;
        };
        if deadline > overdue_before {
            continue;
        }
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        sqlx::query(
            "UPDATE loops.run SET error_class = 'timeout', error_message = $2
             WHERE id = $1 AND status IN ('queued', 'running')",
        )
        .bind(run.id)
        .bind("The run passed its wall clock.")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        cancel_workflow(deps, cx, workflow, "wall clock exceeded").await?;
        done.timed_out += 1;
    }

    // 2. Workflows that ended without ending their run (attempts exhausted, a crash).
    for run in non_final_runs(deps, cx).await? {
        let Some(workflow) = run.workflow_run_id else {
            continue;
        };
        let state = match workflows
            .get(&deps.db, cx, wrapt_jobs::RunId::from_uuid(workflow))
            .await
        {
            Ok(view) => Some((view.run.state, view.run.finished_at.is_some())),
            Err(wrapt_jobs::JobsError::NotFound) => None,
            Err(error) => return Err(unavailable(error)),
        };
        let ending = match state {
            None | Some((RunState::Failed, _)) => Some(Ending::failed(
                ErrorClass::ExecutorError,
                "The run's workflow failed.",
            )),
            Some((RunState::Completed, _)) => Some(Ending::failed(
                ErrorClass::ExecutorError,
                "The run's workflow ended without finishing the run.",
            )),
            Some((RunState::Cancelled, true)) => {
                Some(if run.error_class() == Some(ErrorClass::Timeout) {
                    Ending::failed(ErrorClass::Timeout, "The run passed its wall clock.")
                } else {
                    Ending::Cancelled
                })
            }
            Some(_) => None,
        };
        if let Some(ending) = ending {
            end_in_tx(deps, cx, run.id, ending).await?;
            done.finalised += 1;
        }
    }

    // 3. Grants of finished runs that are still live (a lost revoke).
    let grants: Vec<Uuid> = {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        sqlx::query_scalar(
            "SELECT grant_id FROM loops.run
             WHERE grant_id IS NOT NULL AND status NOT IN ('queued', 'running')
               AND finished_at >= $1 AND finished_at <= $2
             ORDER BY finished_at DESC LIMIT 200",
        )
        .bind(minus(now, GRANT_WINDOW_SECS))
        .bind(minus(now, 60))
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
    };
    for grant in grants {
        match deps
            .identity
            .agent_grants()
            .get(cx, GrantId::from_uuid(grant))
            .await
        {
            Ok(g) if g.revoked_at.is_none() && g.expires_at > now => {
                super::finish::revoke_grant(deps, cx, grant).await;
                done.grants_revoked += 1;
            }
            Ok(_) | Err(wrapt_identity::IdentityError::NotFound) => {}
            Err(error) => tracing::warn!(%error, "reading a run's grant failed"),
        }
    }

    // 4. Schedule syncs that lag (D2).
    let lagging: Vec<(Uuid, i64)> = {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        let rows = sqlx::query(
            "SELECT id, schedule_generation FROM loops.loop
             WHERE schedule_synced_generation < schedule_generation AND updated_at <= $1
               AND deleted_at IS NULL
             ORDER BY number LIMIT 200",
        )
        .bind(minus(now, SYNC_LAG_SECS))
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        rows.iter()
            .map(|r| Ok((r.try_get("id")?, r.try_get("schedule_generation")?)))
            .collect::<Result<_, sqlx::Error>>()
            .map_err(unavailable)?
    };
    if !lagging.is_empty() {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        for (id, generation) in &lagging {
            enqueue_sync_job(&jobs, &mut tx, *id, *generation)
                .await
                .map_err(unavailable)?;
            done.syncs += 1;
        }
        tx.commit().await.map_err(unavailable)?;
    }

    // 5. A pause that cancels the running runs, when the pause itself did not finish the job.
    let paused: Vec<(Uuid, Timestamp)> = {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
        let rows = sqlx::query(
            "SELECT l.id, l.paused_at FROM loops.loop l
             WHERE l.status = 'paused' AND l.pause_cancel_running AND l.paused_at IS NOT NULL
               AND EXISTS (SELECT 1 FROM loops.run r
                           WHERE r.loop_id = l.id AND r.status IN ('queued', 'running')
                             AND r.queued_at <= l.paused_at)
             ORDER BY l.number LIMIT 200",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        rows.iter()
            .map(|r| Ok((r.try_get("id")?, r.try_get("paused_at")?)))
            .collect::<Result<_, sqlx::Error>>()
            .map_err(unavailable)?
    };
    for (loop_id, paused_at) in paused {
        done.pause_cancelled += cancel_loop_runs(deps, cx, loop_id, paused_at).await?;
    }
    Ok(done)
}

/// Asks the host to stop a run's session, by its thread or (when no thread was recorded) by the
/// run's reference; any failure is retried by the job's backoff. After a successful stop the
/// host's usage is stored on the run when it has none: cancelled and timed-out runs bypass
/// `collect` (AG6d D16).
pub(crate) async fn stop_host(
    deps: &LoopsDeps,
    cx: &Ctx,
    run_id: Uuid,
    thread_ref: Option<&str>,
    run_ref: Option<&str>,
) -> Result<(), String> {
    match (thread_ref, run_ref) {
        (Some(thread), _) => deps.host.stop(cx, thread).await,
        (None, Some(run_ref)) => deps.host.stop_run(cx, run_ref).await,
        (None, None) => return Err("the stop job names neither a thread nor a run".to_owned()),
    }
    .map_err(|error| error.to_string())?;
    // The thread when it is known, else the run reference (the lost-start path).
    if let Some(thread) = thread_ref {
        store_usage(deps, cx, run_id, Asked::Thread(thread)).await;
    } else if let Some(run_ref) = run_ref {
        store_usage(deps, cx, run_id, Asked::Run(run_ref)).await;
    }
    Ok(())
}

/// How the host is asked for a run's usage.
#[derive(Clone, Copy)]
enum Asked<'a> {
    Thread(&'a str),
    Run(&'a str),
}

/// Best effort: a failure only logs, and the run is left without usage.
async fn store_usage(deps: &LoopsDeps, cx: &Ctx, run_id: Uuid, asked: Asked<'_>) {
    // A run that has usage of its own (the outcome carried it, or `collect` asked) keeps it and
    // the host is not asked again.
    let measured = async {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        let usage: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT usage FROM loops.run WHERE id = $1")
                .bind(run_id)
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
            usage.is_some_and(|u| u.as_object().is_some_and(|o| !o.is_empty())),
        )
    }
    .await;
    match measured {
        Ok(true) => return,
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(%error, "reading a run's sandbox usage failed");
            return;
        }
    }
    let answer = match asked {
        Asked::Thread(thread) => deps.host.usage(cx, thread).await,
        Asked::Run(run_ref) => deps.host.usage_for_run(cx, run_ref).await,
    };
    let usage = match answer {
        Ok(Some(usage)) if usage.is_object() => usage,
        Ok(_) => return,
        Err(error) => {
            tracing::warn!(%error, "sandbox host usage failed");
            return;
        }
    };
    let result = async {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        sqlx::query("UPDATE loops.run SET usage = $2 WHERE id = $1 AND usage = '{}'::jsonb")
            .bind(run_id)
            .bind(&usage)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "storing a run's sandbox usage failed");
    }
}
