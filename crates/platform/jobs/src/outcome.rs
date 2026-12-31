//! Recording a [`Transition`] on a `running` job: one conditional update, shared by the worker's
//! outcome recording and relinquish and by the reaper (plan D6, D9).

use serde_json::{Value, json};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::backoff::Transition;
use crate::error::JobsError;
use crate::wake::JobNotifier;
use crate::workflow::transition;
use crate::{JobId, JobState, RunId};

/// The job and the lease the update is conditional on.
#[derive(Debug, Clone)]
pub(crate) struct Lease {
    pub(crate) id: JobId,
    /// `None` for a row whose worker id is null (the reaper reads it from the row).
    pub(crate) worker_id: Option<String>,
    /// The attempt that was running.
    pub(crate) attempt: u32,
}

/// Applies `t` to the job if it is still `running` under `lease`: sets the state, the attempt,
/// `run_at`, `finished_at`, clears the lease and appends the error entry (keeping the last
/// ten). When cancellation was requested and `t` would put the job back in the queue
/// (`retryable` or `available`), the job becomes `cancelled` instead, in the same statement
/// (plan D8). Returns the state the row has now, or `None` when somebody else owns the job.
pub(crate) async fn apply(
    tx: &mut Tx,
    notifier: &JobNotifier,
    lease: &Lease,
    t: &Transition,
    now: Timestamp,
) -> Result<Option<JobState>, JobsError> {
    let entries: Value = t.error.as_ref().map_or_else(
        || json!([]),
        |e| json!([{"attempt": lease.attempt, "at": now, "code": e.code, "message": e.message}]),
    );
    let row: Option<(String, Option<uuid::Uuid>)> = sqlx::query_as(
        "SELECT state, workflow_run_id \
         FROM wrapt_api_v1.job_finish($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(lease.id.as_uuid())
    .bind(&lease.worker_id)
    .bind(i64::from(lease.attempt))
    .bind(t.state.as_str())
    .bind(i64::from(t.attempt))
    .bind(t.run_at)
    .bind(t.finished)
    .bind(entries)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((state, workflow_run)) = row else {
        return Ok(None);
    };
    let state = JobState::parse(&state).unwrap_or(t.state);
    if matches!(state, JobState::Discarded | JobState::Cancelled)
        && let Some(run_id) = workflow_run
    {
        let error = t.error.as_ref().map_or_else(
            || "cancelled: the job was cancelled".to_owned(),
            |error| format!("{}: {}", error.code, error.message),
        );
        transition::job_ended(
            tx,
            notifier,
            RunId::from_uuid(run_id),
            lease.id,
            state,
            &error,
            now,
        )
        .await?;
    }
    Ok(Some(state))
}
