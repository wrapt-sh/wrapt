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

/// How many error entries a job keeps.
pub(crate) const KEPT_ERRORS: i64 = 10;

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
    let finished_at = t.finished.then_some(now);
    let row = sqlx::query!(
        "UPDATE jobs.job SET \
           state = CASE WHEN cancel_requested AND $4::text IN ('retryable', 'available') \
                        THEN 'cancelled' ELSE $4::text END, \
           attempt = CASE WHEN cancel_requested AND $4::text IN ('retryable', 'available') \
                        THEN $3::bigint ELSE $5 END, \
           run_at = COALESCE($6, run_at), \
           lease_until = NULL, worker_id = NULL, \
           finished_at = CASE WHEN cancel_requested AND $4::text IN ('retryable', 'available') \
                        THEN $8::timestamptz ELSE $7 END, \
           updated_at = $8, \
           errors = COALESCE(( \
             SELECT jsonb_agg(s.e ORDER BY s.i) FROM ( \
               SELECT e, i FROM jsonb_array_elements(jobs.job.errors || $9::jsonb) \
                 WITH ORDINALITY AS a(e, i) ORDER BY i DESC LIMIT $10) s), '[]'::jsonb) \
         WHERE id = $1 AND worker_id IS NOT DISTINCT FROM $2 AND attempt = $3 AND state = 'running' \
         RETURNING state, workflow_run_id",
        lease.id.as_uuid(),
        lease.worker_id,
        i64::from(lease.attempt),
        t.state.as_str(),
        i64::from(t.attempt),
        t.run_at,
        finished_at,
        now,
        entries,
        KEPT_ERRORS,
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let state = JobState::parse(&row.state).unwrap_or(t.state);
    if matches!(state, JobState::Discarded | JobState::Cancelled)
        && let Some(run_id) = row.workflow_run_id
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
