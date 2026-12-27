//! Cancelling runs: one run (`:cancel`), or every running and queued run of a paused loop
//! (*Pause and cancel current run*, LOOP-FR-60). A run with a workflow is cancelled through the
//! workflow, whose compensation `abort` ends it; a run that waits without a workflow ends
//! directly.

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::JobsError;
use wrapt_loops_api::{LoopsError, Run};

use super::finish::{Ending, end_run};
use super::read::{content_visible, run_dto};
use super::store::{self, RUN_COLS, run_row_of};
use crate::repo::{self, parse_key};
use crate::service::{Service, is_run_agent, require_row, unavailable};
use crate::{LoopsDeps, SCHEMA};

/// Cancels the workflow of a run; a workflow that already ended is not an error.
pub(crate) async fn cancel_workflow(
    deps: &LoopsDeps,
    cx: &Ctx,
    workflow_run_id: Uuid,
    reason: &str,
) -> Result<(), LoopsError> {
    let Some(jobs) = deps.jobs.get() else {
        return Err(unavailable("the jobs handle is not bound"));
    };
    match jobs
        .workflows()
        .cancel(
            &deps.db,
            cx,
            wrapt_jobs::RunId::from_uuid(workflow_run_id),
            reason,
        )
        .await
    {
        Ok(()) | Err(JobsError::RunFinished | JobsError::NotFound) => Ok(()),
        Err(error) => Err(unavailable(error)),
    }
}

pub(crate) async fn cancel_run(
    svc: &Service,
    cx: &Ctx,
    key: &str,
    number: i64,
) -> Result<Run, LoopsError> {
    svc.enabled(cx)?;
    let which = parse_key(key).ok_or(LoopsError::NotFound)?;
    let system = Ctx::system("loops", svc.deps.clock.clone());
    let mut tx = Tx::begin(&svc.deps.db, SCHEMA, &system)
        .await
        .map_err(unavailable)?;
    let row = repo::lock(&mut tx, cx.principal(), which).await?;
    require_row(cx.principal(), Action::Read, &row)?;
    if is_run_agent(cx) {
        return Err(LoopsError::Forbidden);
    }
    require_row(cx.principal(), Action::Write, &row)?;
    Service::require_owner_or_admin(cx, &row)?;
    let run = store::run_by_number(&mut tx, row.id, number)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    if run.is_final() {
        return Err(LoopsError::Conflict("the run has already ended".to_owned()));
    }
    let workflow = run.workflow_run_id;
    if workflow.is_none() {
        end_run(&svc.deps, &mut tx, &system, run.id, Ending::Cancelled).await?;
    }
    tx.commit().await.map_err(unavailable)?;
    if let Some(workflow) = workflow {
        cancel_workflow(&svc.deps, &system, workflow, "cancelled").await?;
    }
    // The run as it is now: `cancelled`, or still ending while the compensation is queued.
    let mut tx = svc.begin(cx).await?;
    let run = store::run_by_id(&mut tx, run.id, false)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    Ok(run_dto(
        &run,
        &row.key(),
        content_visible(cx.principal(), &run),
    ))
}

/// Cancels every running and queued run of `loop_id` queued at or before `queued_before`; returns
/// how many it cancelled or asked to cancel.
pub(crate) async fn cancel_loop_runs(
    deps: &LoopsDeps,
    cx: &Ctx,
    loop_id: Uuid,
    queued_before: Timestamp,
) -> Result<usize, LoopsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    // The loop first, as every path that ends runs.
    repo::lock(&mut tx, cx.principal(), repo::Which::Id(loop_id)).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLS} FROM loops.run r
         WHERE r.loop_id = $1 AND r.status IN ('queued', 'running') AND r.queued_at <= $2
         ORDER BY r.number"
    )))
    .bind(loop_id)
    .bind(queued_before)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let runs = rows
        .iter()
        .map(run_row_of)
        .collect::<Result<Vec<_>, _>>()
        .map_err(unavailable)?;
    let mut workflows = Vec::new();
    for run in &runs {
        match run.workflow_run_id {
            None => {
                end_run(deps, &mut tx, cx, run.id, Ending::Cancelled).await?;
            }
            Some(workflow) => workflows.push(workflow),
        }
    }
    tx.commit().await.map_err(unavailable)?;
    for workflow in &workflows {
        cancel_workflow(deps, cx, *workflow, "cancelled with the pause").await?;
    }
    Ok(runs.len())
}
