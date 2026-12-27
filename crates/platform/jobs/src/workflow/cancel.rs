//! Workflow cancellation (SV9 D7).

use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, RetryPolicy, Tx, retry_tx};

use super::transition::{
    ResolvedJob, Run, apply, cancel_jobs, fence, insert_step_job, lock_run, record,
};
use super::{RunId, Workflows};
use crate::wake::JobNotifier;
use crate::{JobsError, SCHEMA};

impl Workflows<'_> {
    /// Cancels a durable run and schedules its optional compensation.
    ///
    /// # Errors
    /// A missing or finished run, invalid stored compensation, or a database error.
    pub async fn cancel(
        &self,
        db: &Db,
        cx: &Ctx,
        run_id: RunId,
        reason: &str,
    ) -> Result<(), JobsError> {
        let clock = self.jobs.clock.clone();
        let notifier = self.jobs.notifier.clone();
        let result = retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (clock, reason, notifier) = (clock.clone(), reason.to_owned(), notifier.clone());
            Box::pin(async move {
                let run = lock_run(tx, run_id).await?.ok_or(JobsError::NotFound)?;
                cancel_locked(tx, &notifier, run, &reason, clock.now()).await
            })
        })
        .await?;
        match result {
            WorkflowCancel::Cancelled => Ok(()),
            WorkflowCancel::Finished => Err(JobsError::RunFinished),
        }
    }
    /// Cancels in the caller's jobs transaction for atomic administration auditing.
    ///
    /// Commit either outcome: applying a committed step or compensation record may
    /// finish the run before cancellation can take effect. Audit a cancellation only
    /// for [`WorkflowCancel::Cancelled`].
    ///
    /// # Errors
    /// A missing run, invalid compensation or a database failure.
    pub async fn cancel_in(
        &self,
        tx: &mut Tx,
        run_id: RunId,
        reason: &str,
    ) -> Result<WorkflowCancel, JobsError> {
        let run = lock_run(tx, run_id).await?.ok_or(JobsError::NotFound)?;
        cancel_locked(tx, &self.jobs.notifier, run, reason, self.jobs.clock.now()).await
    }
}

/// The cancellation outcome; commit the transaction even when cancellation does not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowCancel {
    /// The run was cancelled and its optional compensation was scheduled.
    Cancelled,
    /// The run is finished or already cancelling; recovery may have applied a committed outcome.
    Finished,
}

/// Cancels under the caller's run lock, shared by the explicit API and terminal job hook.
/// Committed outcomes precede cancellation; fencing still guards the compensation (D7).
pub(crate) async fn cancel_locked(
    tx: &mut Tx,
    notifier: &JobNotifier,
    mut run: Run,
    reason: &str,
    now: Timestamp,
) -> Result<WorkflowCancel, JobsError> {
    let run_id = RunId::from_uuid(run.id);
    loop {
        if run.finished_at.is_some() || matches!(run.state.as_str(), "completed" | "failed") {
            return Ok(WorkflowCancel::Finished);
        }
        let committed = |record: super::transition::Record| {
            record.state == "committed"
                && record.applied_at.is_none()
                && Some(record.job_id) == run.current_job_id
        };
        let pending = record(tx, run_id, run.seq).await?.is_some_and(committed);
        if !pending {
            if run.state == "cancelled" {
                return Ok(WorkflowCancel::Finished);
            }
            fence(tx, &run, "cancelled", reason, now).await?;
        }
        // A concurrent module commit may have won the fence after the first read.
        if pending || record(tx, run_id, run.seq).await?.is_some_and(committed) {
            apply(tx, notifier, run_id, run.seq, now).await?;
            run = lock_run(tx, run_id).await?.ok_or(JobsError::NotFound)?;
        } else {
            break;
        }
    }
    let compensate = run
        .compensate
        .clone()
        .map(serde_json::from_value::<ResolvedJob>)
        .transpose()
        .map_err(|_| JobsError::Invalid("workflow compensation cannot be decoded".into()))?;
    cancel_jobs(tx, &run, true, now).await?;
    let (seq, step, current, finished_at) = if let Some(job) = compensate {
        let seq = run
            .seq
            .checked_add(1)
            .ok_or_else(|| JobsError::Invalid("workflow sequence is exhausted".into()))?;
        let id = insert_step_job(tx, notifier, &run, seq, &job, now, now).await?;
        (seq, job.step, Some(id.as_uuid()), None)
    } else {
        (run.seq, run.step.clone(), None, Some(now))
    };
    sqlx::query!(
        "UPDATE jobs.workflow_run SET state='cancelled', error=$2, seq=$3, step=$4, \
         current_job_id=$5, finished_at=$6, updated_at=$7, waiting_for=NULL, timeout_step=NULL, \
         wake_at=NULL, resume=NULL WHERE id=$1",
        run.id,
        reason,
        seq,
        step,
        current,
        finished_at,
        now,
    )
    .execute(&mut **tx)
    .await?;
    Ok(WorkflowCancel::Cancelled)
}
