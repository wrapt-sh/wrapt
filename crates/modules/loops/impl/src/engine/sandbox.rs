//! A sandbox run's end (AG7 D8): `sandbox_finished` and the report of the VM agent both become
//! the durable workflow signal `loops.sandbox_finished`, which the waiting run consumes.

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::JobsError;
use wrapt_loops_api::{LoopClass, LoopsError, RunStatus, SandboxOutcome};

use super::store::{self, RunRow};
use crate::bodies::SANDBOX_FINISHED;
use crate::repo::{self, Which, parse_key};
use crate::service::{Service, unavailable};

/// The run-log entry that marks the signal as sent: a second report finds it and does nothing.
const SENT: &str = "sandbox.finished";
const MAX_SUMMARY: usize = 500;
const MAX_RESULT_BYTES: usize = 16 * 1024;

fn invalid(pointer: &str, message: &str) -> LoopsError {
    LoopsError::Invalid(vec![wrapt_core::FieldError::new(
        pointer, "invalid", message,
    )])
}

/// Sends the signal for `run` once. Returns without effect when it was sent before or the run is
/// already over. The run must be locked by the caller's transaction.
///
/// # Errors
/// [`LoopsError::Conflict`] for a run that has not started or has no workflow.
pub(crate) async fn signal_in_tx(
    svc: &Service,
    tx: &mut Tx,
    run: &RunRow,
    at: Timestamp,
    outcome: &SandboxOutcome,
) -> Result<(), LoopsError> {
    if run.is_final() {
        return Ok(());
    }
    if run.status() != RunStatus::Running {
        return Err(LoopsError::Conflict("The run is not running.".to_owned()));
    }
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM loops.run_event WHERE run_id = $1 AND kind = $2)",
    )
    .bind(run.id)
    .bind(SENT)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if already {
        return Ok(());
    }
    let workflow = run
        .workflow_run_id
        .ok_or_else(|| LoopsError::Conflict("The run has no workflow.".to_owned()))?;
    let jobs = svc
        .deps
        .jobs
        .get()
        .ok_or_else(|| unavailable("the jobs handle is not bound"))?;
    jobs.workflows()
        .signal(
            tx,
            wrapt_jobs::RunId::from_uuid(workflow),
            SANDBOX_FINISHED,
            outcome,
        )
        .await
        .map_err(|error| match error {
            JobsError::NotFound => LoopsError::Conflict("The run has no workflow.".to_owned()),
            other => unavailable(other),
        })?;
    store::append_event(
        tx,
        run.id,
        at,
        SENT,
        json!({"succeeded": outcome.succeeded}),
    )
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// `LoopsService::sandbox_finished`: only the system (the host binding) may call it. The run must
/// be a sandbox run; a run that is already over, or already told, answers `Ok` and changes
/// nothing.
pub(crate) async fn sandbox_finished(
    svc: &Service,
    cx: &Ctx,
    run_ref: &str,
    outcome: SandboxOutcome,
) -> Result<(), LoopsError> {
    svc.enabled(cx)?;
    if !matches!(cx.actor(), wrapt_core::Actor::System { .. }) {
        return Err(LoopsError::Forbidden);
    }
    if outcome
        .summary
        .as_ref()
        .is_some_and(|s| s.chars().count() > MAX_SUMMARY)
    {
        return Err(invalid(
            "/summary",
            "The summary is at most 500 characters.",
        ));
    }
    if outcome
        .result
        .as_ref()
        .is_some_and(|r| r.to_string().len() > MAX_RESULT_BYTES)
    {
        return Err(invalid("/result", "The result is at most 16 KB."));
    }
    let (loop_key, run) = run_ref.split_once('/').ok_or(LoopsError::NotFound)?;
    let number: i64 = run
        .strip_prefix("run-")
        .and_then(|n| n.parse().ok())
        .ok_or(LoopsError::NotFound)?;
    let which = parse_key(loop_key).ok_or(LoopsError::NotFound)?;
    if !matches!(which, Which::Number(_)) {
        return Err(LoopsError::NotFound);
    }
    let module = Ctx::system("loops", svc.deps.clock.clone());
    let mut tx = svc.begin(&module).await?;
    let loop_row = repo::lock(&mut tx, module.principal(), which).await?;
    let found = store::run_by_number(&mut tx, loop_row.id, number)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    let row = store::run_by_id(&mut tx, found.id, true)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    let version = repo::version_by_id(&mut tx, row.loop_version_id).await?;
    if version.class()? != LoopClass::Sandbox {
        return Err(LoopsError::Conflict(
            "The run is not a sandbox run.".to_owned(),
        ));
    }
    signal_in_tx(svc, &mut tx, &row, cx.now(), &outcome).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}
