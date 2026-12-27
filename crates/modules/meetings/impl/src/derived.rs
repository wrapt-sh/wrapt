//! What Meetings does to the tasks it created when a meeting becomes private (plan D11,
//! MTG-FR-49): every derived task, suggested or accepted, is narrowed to the meeting's internal
//! participants, gets the private data class and loses its source excerpt. The action items keep
//! their state. Called as the Meetings system actor, so the producer path of C1 applies.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};
use wrapt_meetings_api::MeetingsError;
use wrapt_tasks_api::{SetVisibility, TaskVisibility, TasksError};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting::effective_private;
use crate::process::suggest;

/// The data class of private recordings (ADR-0044).
const PRIVATE_CLASS: &str = "recordings.private";

/// Restricts every task Meetings created from `meeting_id`; returns how many it restricted.
/// Repeating it is harmless.
///
/// # Errors
/// [`MeetingsError::Unavailable`] when Tasks or the store does not answer; the caller may retry.
pub async fn restrict_derived_tasks(
    deps: &MeetingsDeps,
    meeting_id: Uuid,
) -> Result<u32, MeetingsError> {
    let Some(tasks_api) = deps.tasks_service() else {
        // Tasks is not enabled (PL5): the obligation stays set (`tasks_restrict_due_at`) and the
        // retention sweep queues it again once Tasks is back.
        tracing::info!("Tasks is unavailable; derived tasks are not restricted now");
        return Ok(0);
    };
    let system = Ctx::system("meetings", deps.clock.clone());
    let unavailable = |_: crate::failure::Failure| MeetingsError::Unavailable;
    let principals = suggest::participants(deps, &system, meeting_id)
        .await
        .map_err(unavailable)?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system)
        .await
        .map_err(|_| MeetingsError::Unavailable)?;
    let tasks: Result<Vec<String>, _> = sqlx::query_scalar(
        "SELECT DISTINCT task_ref FROM meetings.action_item WHERE meeting_id = $1 \
         AND task_ref IS NOT NULL ORDER BY task_ref",
    )
    .bind(meeting_id)
    .fetch_all(&mut *tx)
    .await;
    tx.rollback()
        .await
        .map_err(|_| MeetingsError::Unavailable)?;
    let tasks = tasks.map_err(|_| MeetingsError::Unavailable)?;
    let mut done = 0;
    for task in tasks {
        let narrow = SetVisibility {
            visibility: TaskVisibility::Restricted,
            principals: principals.clone(),
            data_class: Some(PRIVATE_CLASS.to_owned()),
        };
        match tasks_api.set_visibility(&system, &task, narrow, None).await {
            Ok(_) => {}
            // A deleted task has nothing left to hide.
            Err(TasksError::NotFound) => continue,
            Err(e) => {
                tracing::warn!(error = %e, "Tasks did not restrict a derived task");
                return Err(MeetingsError::Unavailable);
            }
        }
        match tasks_api.clear_source_excerpt(&system, &task, None).await {
            Ok(_) | Err(TasksError::NotFound) => {}
            Err(e) => {
                tracing::warn!(error = %e, "Tasks did not clear a source excerpt");
                return Err(MeetingsError::Unavailable);
            }
        }
        done += 1;
    }
    Ok(done)
}

/// The job kind that narrows the derived tasks of a meeting that became private.
pub const RESTRICT_KIND: &str = "meetings.restrict_tasks";

/// Records that the derived tasks of `meeting` owe a restriction and queues the job, in the
/// caller's transaction (the transition to private and the obligation commit together). The
/// value stored is strictly newer than any earlier one, so the job can tell a newer transition
/// from the one it served. Returns the value.
pub(crate) async fn owe_restriction(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
) -> Result<Timestamp, Failure> {
    let due: Timestamp = sqlx::query_scalar(
        "UPDATE meetings.meeting SET tasks_restrict_due_at = \
           GREATEST($2, COALESCE(tasks_restrict_due_at + interval '1 microsecond', $2)) \
         WHERE id = $1 RETURNING tasks_restrict_due_at",
    )
    .bind(meeting)
    .bind(cx.now())
    .fetch_one(&mut **tx)
    .await?;
    enqueue_restriction(deps, tx, meeting, due).await?;
    Ok(due)
}

/// Queues the restriction job for the obligation `due`; a job for the same value that is still
/// pending or running is reused.
pub(crate) async fn enqueue_restriction(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    meeting: Uuid,
    due: Timestamp,
) -> Result<(), Failure> {
    let jobs = deps
        .jobs
        .get()
        .ok_or(Failure::Invalid("the jobs handle is not bound"))?;
    jobs.enqueue(
        tx,
        JobDraft::new(RESTRICT_KIND, &serde_json::json!({"meeting_id": meeting})).unique_key(
            &format!("restrict:{meeting}:{}", due.as_jiff().as_microsecond()),
        ),
    )
    .await?;
    Ok(())
}

/// Serves the obligation of one meeting: restricts its tasks when it is still private, then
/// clears the obligation if it still holds the value read. A failure leaves it set.
pub(crate) async fn serve_restriction(deps: &MeetingsDeps, meeting: Uuid) -> Result<(), Failure> {
    let system = Ctx::system(RESTRICT_KIND, deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system).await?;
    type Owed = (Option<Timestamp>, String, bool, String, Option<Uuid>);
    let row: Option<Owed> = sqlx::query_as(
        "SELECT tasks_restrict_due_at, privacy, privacy_manual, record_decision, merged_into \
         FROM meetings.meeting WHERE id = $1",
    )
    .bind(meeting)
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some((Some(due), privacy, manual, decision, merged)) = row else {
        return Ok(());
    };
    // A meeting that is no longer private (or was merged away: its tasks moved) owes nothing.
    if merged.is_none() && effective_private(&privacy, manual, &decision) {
        if deps.tasks_service().is_none() {
            // Tasks is not enabled (PL5): keep the obligation; the sweep queues it again.
            tracing::info!("Tasks is unavailable; the restriction stays owed");
            return Ok(());
        }
        restrict_derived_tasks(deps, meeting).await?;
    }
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system).await?;
    crate::fence::ensure_open(&mut tx).await?;
    sqlx::query(
        "UPDATE meetings.meeting SET tasks_restrict_due_at = NULL \
         WHERE id = $1 AND tasks_restrict_due_at = $2",
    )
    .bind(meeting)
    .bind(due)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize)]
struct RestrictArgs {
    meeting_id: Uuid,
}

struct RestrictJob(MeetingsDeps);

impl JobHandler for RestrictJob {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: RestrictArgs = job.args()?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = serve_restriction(&self.0, args.meeting_id) => {
                    result.map_err(|e| e.job_error())
                }
            }
        })
    }
}

/// `meetings.restrict_tasks {meeting_id}`: narrows the derived tasks of a meeting that became
/// private. Retried with backoff while Tasks does not answer; the daily retention run queues it
/// again while the obligation is still set.
#[must_use]
pub fn restrict_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: RESTRICT_KIND,
            queue: "default",
            max_attempts: 8,
            timeout: Duration::from_secs(2 * 60),
            critical: false,
        },
        Arc::new(RestrictJob(deps)),
    )
}
