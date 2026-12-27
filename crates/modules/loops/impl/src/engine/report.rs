//! `report_run`: a run's own agent sets its summary and result (AG7 D14, FR-35).

use wrapt_core::Ctx;
use wrapt_loops_api::{LoopClass, LoopsError, ReportRun, RunStatus, SandboxOutcome};

use super::sandbox::signal_in_tx;
use super::store;
use super::writer::report_in_tx;
use crate::repo::{self, Which, parse_key};
use crate::service::{Service, is_run_agent, unavailable};

/// The longest run summary, in characters.
const MAX_SUMMARY: usize = 500;
/// The most bytes of a run's structured result.
const MAX_RESULT_BYTES: usize = 16 * 1024;

fn invalid(pointer: &str, message: &str) -> LoopsError {
    LoopsError::Invalid(vec![wrapt_core::FieldError::new(
        pointer, "invalid", message,
    )])
}

/// `L-3/run-5` as `("L-3", 5)`.
fn split_run_ref(run_ref: &str) -> Option<(&str, i64)> {
    let (loop_key, run) = run_ref.split_once('/')?;
    let number = run.strip_prefix("run-")?.parse().ok()?;
    Some((loop_key, number))
}

/// Allowed for the agent whose credential names the run (`principal.agent.subject`) and for the
/// system; any other caller, including another run's agent, is refused. The run must be
/// running. The write is the run writer's `report`, in a transaction of its own.
pub(crate) async fn report_run(
    svc: &Service,
    cx: &Ctx,
    run_ref: &str,
    input: ReportRun,
) -> Result<(), LoopsError> {
    svc.enabled(cx)?;
    let system = matches!(cx.actor(), wrapt_core::Actor::System { .. });
    let own = is_run_agent(cx)
        && cx
            .principal()
            .agent
            .as_ref()
            .is_some_and(|scope| scope.subject.to_string() == run_ref);
    if !(own || system) {
        return Err(LoopsError::Forbidden);
    }
    if input.summary.chars().count() > MAX_SUMMARY {
        return Err(invalid(
            "/summary",
            "The summary is at most 500 characters.",
        ));
    }
    if input
        .result
        .as_ref()
        .is_some_and(|r| r.to_string().len() > MAX_RESULT_BYTES)
    {
        return Err(invalid("/result", "The result is at most 16 KB."));
    }
    let (loop_key, number) = split_run_ref(run_ref).ok_or(LoopsError::NotFound)?;
    let which = parse_key(loop_key).ok_or(LoopsError::NotFound)?;
    if !matches!(which, Which::Number(_)) {
        return Err(LoopsError::NotFound);
    }
    // The caller is authorized by the run it names; the store work runs as the module.
    let module = Ctx::system("loops", svc.deps.clock.clone());
    let mut tx = svc.begin(&module).await?;
    let loop_row = repo::lock(&mut tx, module.principal(), which).await?;
    let run = store::run_by_number(&mut tx, loop_row.id, number)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    // Lock the run, then look at its state again.
    let run = store::run_by_id(&mut tx, run.id, true)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    if run.status() != RunStatus::Running {
        return Err(LoopsError::Conflict("The run is not running.".to_owned()));
    }
    report_in_tx(
        &mut tx,
        &run,
        loop_row.id,
        run_ref,
        cx.now(),
        &input.summary,
        input.result.as_ref(),
    )
    .await
    .map_err(|_| LoopsError::Unavailable)?;
    // The VM agent of a sandbox run ends its run by reporting (D8): the same signal as the
    // host's, with the report as the outcome.
    let version = repo::version_by_id(&mut tx, run.loop_version_id).await?;
    if version.class()? == LoopClass::Sandbox {
        let outcome = SandboxOutcome {
            succeeded: true,
            summary: Some(input.summary.clone()),
            result: input.result.clone(),
            error_class: None,
            error_message: None,
            usage: None,
        };
        signal_in_tx(svc, &mut tx, &run, cx.now(), &outcome).await?;
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}
