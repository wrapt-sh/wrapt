//! Run events: the subject is the run's child ref (`L-3/run-42`) and the facet `loop` names the
//! loop. The payload carries no run content (ADR-0006, D13).

use serde_json::{Map, Value};
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_events::{EventDraft, Subject};
use wrapt_loops_api::{RunEventV2, RunStatus};

use super::store::RunRow;
use crate::LoopsDeps;
use crate::events::{
    RUN_CANCELLED, RUN_FAILED, RUN_NEEDS_REVIEW, RUN_QUEUED, RUN_SKIPPED, RUN_STARTED,
    RUN_SUCCEEDED,
};
use crate::repo::{self, LoopRow};
use crate::service::{acl_snapshot, unavailable};

/// The event type that reports the end of a run in `status`.
pub(crate) fn ended_event(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Succeeded | RunStatus::Test => RUN_SUCCEEDED,
        RunStatus::NeedsReview => RUN_NEEDS_REVIEW,
        RunStatus::Failed | RunStatus::TimedOut => RUN_FAILED,
        RunStatus::Cancelled => RUN_CANCELLED,
        RunStatus::Skipped => RUN_SKIPPED,
        RunStatus::Queued => RUN_QUEUED,
        RunStatus::Running => RUN_STARTED,
    }
}

/// Emits `event_type` about `run` in `tx`.
pub(crate) async fn emit_run(
    deps: &LoopsDeps,
    tx: &mut Tx,
    loop_row: &LoopRow,
    run: &RunRow,
    event_type: &str,
) -> Result<(), wrapt_loops_api::LoopsError> {
    let loop_key = loop_row.key();
    let alert_recipients = repo::version_by_id(tx, run.loop_version_id)
        .await?
        .alert_recipients;
    let run_ref = run.reference(&loop_key);
    let at = |t: Option<wrapt_core::time::Timestamp>| t.map(|t| t.to_string());
    let payload = RunEventV2 {
        run_ref: run_ref.clone(),
        loop_key: loop_key.clone(),
        loop_id: Some(loop_row.id),
        run_number: run.number,
        mode: run.mode(),
        status: run.status(),
        trigger_kind: run.trigger_kind(),
        error_class: run.error_class(),
        queued_at: Some(run.queued_at.to_string()),
        started_at: at(run.started_at),
        finished_at: at(run.finished_at),
        owner_id: Some(loop_row.owner_id),
        alert_recipients,
    };
    let reference: Ref = run_ref.parse().map_err(unavailable)?;
    let subject = Subject {
        reference,
        id: run.id,
        version: None,
    };
    let mut facets = Map::new();
    facets.insert("loop".to_owned(), Value::String(loop_key));
    facets.insert("status".to_owned(), Value::String(run.status.clone()));
    let draft = EventDraft::new(event_type, subject, &payload, acl_snapshot(loop_row)?)
        .map_err(unavailable)?
        .facets(facets);
    deps.events.emit(tx, draft).await.map_err(unavailable)?;
    Ok(())
}
