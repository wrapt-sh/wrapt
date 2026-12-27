//! Definition-independent application of committed transitions and terminal job outcomes.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wrapt_core::id::CorrelationId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::cancel::cancel_locked;
use super::start::{WorkflowJob, insert_job};
use super::{Next, RunId, SignalId};
use crate::backoff::after;
use crate::wake::JobNotifier;
use crate::{JobId, JobState, JobsError};

/// The run values shared by Begin, Apply, cancellation and terminal job propagation.
pub(crate) struct Run {
    pub(crate) id: uuid::Uuid,
    pub(crate) kind: String,
    pub(crate) version: i64,
    pub(crate) subject_ref: String,
    pub(crate) state: String,
    pub(crate) step: String,
    pub(crate) seq: i64,
    pub(crate) data: Value,
    pub(crate) waiting_for: Option<String>,
    pub(crate) resume: Option<Value>,
    pub(crate) compensate: Option<Value>,
    pub(crate) deadline: Option<Timestamp>,
    pub(crate) current_job_id: Option<uuid::Uuid>,
    pub(crate) actor: Value,
    pub(crate) correlation_id: uuid::Uuid,
    pub(crate) error: Option<String>,
    pub(crate) finished_at: Option<Timestamp>,
}

/// Locks the single point of currency for all workflow operations (D4).
pub(crate) async fn lock_run(tx: &mut Tx, id: RunId) -> Result<Option<Run>, JobsError> {
    Ok(sqlx::query_as!(
        Run,
        "SELECT id, kind, version, subject_ref, state, step, seq, data, waiting_for, resume, deadline, \
                current_job_id, actor, correlation_id, error, finished_at, compensate \
         FROM jobs.workflow_run WHERE id = $1 FOR UPDATE",
        id.as_uuid(),
    )
    .fetch_optional(&mut **tx)
    .await?)
}

/// A committed record carries owned step names so an older binary can replay new transitions.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum StoredNext {
    Goto(String),
    Sleep {
        until: Timestamp,
        then: String,
    },
    Await {
        signal: String,
        timeout: Duration,
        then: String,
        on_timeout: String,
    },
    Complete,
    Fail(String),
}

impl From<Next> for StoredNext {
    fn from(next: Next) -> Self {
        match next {
            Next::Goto(step) => Self::Goto(step.into()),
            Next::Sleep { until, then } => Self::Sleep {
                until,
                then: then.into(),
            },
            Next::Await {
                signal,
                timeout,
                then,
                on_timeout,
            } => Self::Await {
                signal: signal.into(),
                timeout,
                then: then.into(),
                on_timeout: on_timeout.into(),
            },
            Next::Complete => Self::Complete,
            Next::Fail(error) => Self::Fail(error),
        }
    }
}

/// A route resolved by the committing binary, also stored in an Await's `resume` column.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ResolvedJob {
    pub(crate) step: String,
    pub(crate) queue: String,
    pub(crate) max_attempts: u32,
}

/// The complete, definition-independent commit point (D3).
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub(crate) next: StoredNext,
    pub(crate) data: Value,
    pub(crate) jobs: Vec<ResolvedJob>,
}

impl Outcome {
    fn job(&self, step: &str) -> Result<&ResolvedJob, JobsError> {
        self.jobs
            .iter()
            .find(|job| job.step == step)
            .ok_or_else(|| JobsError::Invalid("workflow outcome is missing a resolved job".into()))
    }
}

pub(crate) struct Record {
    pub(crate) state: String,
    pub(crate) outcome: Option<Value>,
    pub(crate) job_id: uuid::Uuid,
    pub(crate) applied_at: Option<Timestamp>,
}

/// Reads the commit point after taking the run lock.
pub(crate) async fn record(
    tx: &mut Tx,
    run_id: RunId,
    seq: i64,
) -> Result<Option<Record>, JobsError> {
    Ok(sqlx::query_as!(
        Record,
        "SELECT state, outcome, job_id, applied_at FROM jobs.workflow_step WHERE run_id=$1 AND seq=$2",
        run_id.as_uuid(), seq,
    ).fetch_optional(&mut **tx).await?)
}

/// Inserts a resolved job with the run's actor and correlation id, without a registry lookup.
pub(crate) async fn insert_step_job(
    tx: &mut Tx,
    notifier: &JobNotifier,
    run: &Run,
    seq: i64,
    job: &ResolvedJob,
    run_at: Timestamp,
    now: Timestamp,
) -> Result<JobId, JobsError> {
    let id = JobId::new();
    let run_id = RunId::from_uuid(run.id);
    insert_job(
        tx,
        notifier,
        WorkflowJob {
            id,
            kind: &run.kind,
            queue: &job.queue,
            max_attempts: job.max_attempts,
            run_at,
            run_id: Some(run_id),
            step: Some(&job.step),
            args: json!({"run_id": run_id, "seq": seq}),
            actor: run.actor.clone(),
            correlation_id: CorrelationId::from_uuid(run.correlation_id),
        },
        now,
    )
    .await?;
    Ok(id)
}

/// Cancels queued jobs, optionally requesting cancellation of running jobs. Call before
/// inserting compensation so that the compensation itself remains runnable.
pub(crate) async fn cancel_jobs(
    tx: &mut Tx,
    run: &Run,
    request_running: bool,
    now: Timestamp,
) -> Result<(), JobsError> {
    sqlx::query!(
        "UPDATE jobs.job SET state='cancelled', finished_at=$2, updated_at=$2 \
         WHERE workflow_run_id=$1 AND state IN ('available','retryable')",
        run.id,
        now,
    )
    .execute(&mut **tx)
    .await?;
    if request_running {
        sqlx::query!(
            "UPDATE jobs.job SET cancel_requested=true, updated_at=$2 \
             WHERE workflow_run_id=$1 AND state='running'",
            run.id,
            now,
        )
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Ends a run, clears its current job and cancels any remaining timers.
pub(crate) async fn finish(
    tx: &mut Tx,
    run: &Run,
    state: &str,
    error: Option<&str>,
    data: &Value,
    now: Timestamp,
) -> Result<(), JobsError> {
    sqlx::query!(
        "UPDATE jobs.workflow_run SET state=$2, error=$3, data=$4, finished_at=$5, updated_at=$5, \
         current_job_id=NULL, waiting_for=NULL, timeout_step=NULL, wake_at=NULL, resume=NULL WHERE id=$1",
        run.id, state, error, data, now,
    ).execute(&mut **tx).await?;
    cancel_jobs(tx, run, false, now).await
}

/// The fence races on the same primary key as the module's last statement. A conflict waits
/// for an in-flight record to commit, then leaves that record intact (D6, D7).
pub(crate) async fn fence(
    tx: &mut Tx,
    run: &Run,
    state: &str,
    error: &str,
    now: Timestamp,
) -> Result<(), JobsError> {
    let job_id = run
        .current_job_id
        .ok_or_else(|| JobsError::Invalid("workflow has no current job to fence".into()))?;
    sqlx::query!(
        "INSERT INTO jobs.workflow_step \
         (run_id,seq,step,attempt,state,error,job_id,started_at,finished_at) \
         VALUES ($1,$2,$3,0,$4,$5,$6,$7,$7) ON CONFLICT (run_id,seq) DO NOTHING",
        run.id,
        run.seq,
        run.step,
        state,
        error,
        job_id,
        now,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Applies a committed outcome before fencing and failing the remaining live step.
pub(crate) async fn fail_run(
    tx: &mut Tx,
    notifier: &JobNotifier,
    run: &Run,
    error: &str,
    now: Timestamp,
) -> Result<(), JobsError> {
    fence(tx, run, "failed", error, now).await?;
    let refreshed;
    let run_id = RunId::from_uuid(run.id);
    let run = if record(tx, run_id, run.seq).await?.is_some_and(|record| {
        record.state == "committed"
            && record.applied_at.is_none()
            && Some(record.job_id) == run.current_job_id
    }) {
        apply(tx, notifier, run_id, run.seq, now).await?;
        refreshed = lock_run(tx, run_id).await?.ok_or(JobsError::NotFound)?;
        if refreshed.finished_at.is_some() {
            return Ok(());
        }
        fence(tx, &refreshed, "failed", error, now).await?;
        &refreshed
    } else {
        run
    };
    cancel_jobs(tx, run, true, now).await?;
    if run.state == "cancelled" {
        finish(
            tx,
            run,
            "cancelled",
            Some(&format!("compensation failed: {error}")),
            &run.data,
            now,
        )
        .await
    } else {
        finish(tx, run, "failed", Some(error), &run.data, now).await
    }
}

/// Applies exactly the committed record's decision in the caller's jobs transaction. This
/// takes no workflow definition and serves both handler recovery and the failure hook (D3).
pub(crate) async fn apply(
    tx: &mut Tx,
    notifier: &JobNotifier,
    run_id: RunId,
    seq: i64,
    now: Timestamp,
) -> Result<(), JobsError> {
    let Some(run) = lock_run(tx, run_id).await? else {
        return Ok(());
    };
    let Some(record) = record(tx, run_id, seq).await? else {
        return Ok(());
    };
    if record.state != "committed"
        || record.applied_at.is_some()
        || run.seq != seq
        || run.current_job_id != Some(record.job_id)
        || run.finished_at.is_some()
    {
        return Ok(());
    }
    let outcome: Outcome = serde_json::from_value(
        record
            .outcome
            .ok_or_else(|| JobsError::Invalid("workflow record has no outcome".into()))?,
    )
    .map_err(|_| JobsError::Invalid("workflow outcome cannot be decoded".into()))?;
    if run.state == "cancelled" {
        let error = match &outcome.next {
            StoredNext::Complete => run.error.as_deref(),
            StoredNext::Fail(error) => Some(error.as_str()),
            _ => Some("compensate_must_finish"),
        };
        finish(tx, &run, "cancelled", error, &outcome.data, now).await?;
    } else {
        match &outcome.next {
            StoredNext::Complete => finish(tx, &run, "completed", None, &outcome.data, now).await?,
            StoredNext::Fail(error) => {
                finish(tx, &run, "failed", Some(error), &outcome.data, now).await?;
            }
            next => advance(tx, notifier, &run, &outcome, next, now).await?,
        }
    }
    sqlx::query!(
        "UPDATE jobs.workflow_step SET applied_at=$3 WHERE run_id=$1 AND seq=$2",
        run.id,
        seq,
        now,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn advance(
    tx: &mut Tx,
    notifier: &JobNotifier,
    run: &Run,
    outcome: &Outcome,
    next: &StoredNext,
    now: Timestamp,
) -> Result<(), JobsError> {
    let seq = run
        .seq
        .checked_add(1)
        .ok_or_else(|| JobsError::Invalid("workflow sequence is exhausted".into()))?;
    let mut state = "running";
    let mut waiting_for = None;
    let mut timeout_step = None;
    let mut wake_at = None;
    let mut resume = None;
    let (step, job, at) = match next {
        StoredNext::Goto(step) => (step, outcome.job(step)?, now),
        StoredNext::Sleep { until, then } => {
            state = "waiting";
            wake_at = Some(*until);
            (then, outcome.job(then)?, *until)
        }
        StoredNext::Await {
            signal,
            timeout,
            then,
            on_timeout,
        } => {
            if consume_signal(tx, run, signal, seq, now).await? {
                (then, outcome.job(then)?, now)
            } else {
                let at = after(now, *timeout);
                state = "waiting";
                waiting_for = Some(signal.as_str());
                timeout_step = Some(on_timeout.as_str());
                wake_at = Some(at);
                resume =
                    Some(serde_json::to_value(outcome.job(then)?).map_err(|_| {
                        JobsError::Invalid("workflow resume cannot be encoded".into())
                    })?);
                (then, outcome.job(on_timeout)?, at)
            }
        }
        StoredNext::Complete | StoredNext::Fail(_) => {
            unreachable!("terminal outcomes do not advance")
        }
    };
    let id = insert_step_job(tx, notifier, run, seq, job, at, now).await?;
    sqlx::query!(
        "UPDATE jobs.workflow_run SET state=$2, step=$3, seq=$4, data=$5, \
         waiting_for=$6, timeout_step=$7, wake_at=$8, resume=$9, current_job_id=$10, updated_at=$11 WHERE id=$1",
        run.id, state, step, seq, outcome.data, waiting_for, timeout_step, wake_at, resume, id.as_uuid(), now,
    ).execute(&mut **tx).await?;
    Ok(())
}

/// Consumes the oldest pending signal under the run lock, for both early signals and delivery.
async fn consume_signal(
    tx: &mut Tx,
    run: &Run,
    name: &str,
    seq: i64,
    now: Timestamp,
) -> Result<bool, JobsError> {
    let id = sqlx::query_scalar!(
        "SELECT id FROM jobs.workflow_signal \
         WHERE run_id=$1 AND name=$2 AND consumed_at IS NULL \
         ORDER BY received_at,id LIMIT 1 FOR UPDATE",
        run.id,
        name,
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(id) = id else {
        return Ok(false);
    };
    sqlx::query!(
        "UPDATE jobs.workflow_signal SET consumed_at=$2, consumed_seq=$3 WHERE id=$1",
        id,
        now,
        seq,
    )
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

/// Delivers without consulting a workflow definition, including during a rolling deploy (D5).
pub(crate) async fn deliver_signal(
    tx: &mut Tx,
    notifier: &JobNotifier,
    run_id: RunId,
    signal_id: SignalId,
    now: Timestamp,
) -> Result<(), JobsError> {
    let Some(run) = lock_run(tx, run_id).await? else {
        return Ok(());
    };
    if run.state != "waiting" || run.finished_at.is_some() {
        return Ok(());
    }
    let name = sqlx::query_scalar!(
        "SELECT name FROM jobs.workflow_signal WHERE id=$1 AND run_id=$2",
        signal_id.as_uuid(),
        run.id,
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(name) = name else {
        return Ok(());
    };
    if run.waiting_for.as_deref() != Some(name.as_str()) {
        return Ok(());
    }
    let job: ResolvedJob = serde_json::from_value(
        run.resume
            .clone()
            .ok_or_else(|| JobsError::Invalid("workflow resume is missing".into()))?,
    )
    .map_err(|_| JobsError::Invalid("workflow resume cannot be decoded".into()))?;
    if !consume_signal(tx, &run, &name, run.seq, now).await? {
        return Ok(());
    }
    // A claimed timer is left running: its Begin will see the new current job and do nothing.
    sqlx::query!(
        "UPDATE jobs.job SET state='cancelled', finished_at=$2, updated_at=$2 \
         WHERE id=$1 AND state IN ('available','retryable')",
        run.current_job_id,
        now,
    )
    .execute(&mut **tx)
    .await?;
    let id = insert_step_job(tx, notifier, &run, run.seq, &job, now, now).await?;
    sqlx::query!(
        "UPDATE jobs.workflow_run SET state='running', step=$2, current_job_id=$3, \
         waiting_for=NULL, timeout_step=NULL, wake_at=NULL, resume=NULL, updated_at=$4 WHERE id=$1",
        run.id,
        job.step,
        id.as_uuid(),
        now,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Propagates a final non-success job state atomically with that state. The fence first waits
/// for a concurrent step commit; an unapplied committed outcome always wins.
pub(crate) async fn job_ended(
    tx: &mut Tx,
    notifier: &JobNotifier,
    run_id: RunId,
    job_id: JobId,
    state: JobState,
    error: &str,
    now: Timestamp,
) -> Result<(), JobsError> {
    let Some(run) = lock_run(tx, run_id).await? else {
        return Ok(());
    };
    if run.current_job_id != Some(job_id.as_uuid()) || run.finished_at.is_some() {
        return Ok(());
    }
    fence(
        tx,
        &run,
        if state == JobState::Cancelled {
            "cancelled"
        } else {
            "failed"
        },
        error,
        now,
    )
    .await?;
    if record(tx, run_id, run.seq).await?.is_some_and(|record| {
        record.state == "committed"
            && record.applied_at.is_none()
            && record.job_id == job_id.as_uuid()
    }) {
        return apply(tx, notifier, run_id, run.seq, now).await;
    }
    if run.state == "cancelled" {
        finish(
            tx,
            &run,
            "cancelled",
            Some(&format!("compensation failed: {error}")),
            &run.data,
            now,
        )
        .await
    } else if state == JobState::Discarded {
        finish(tx, &run, "failed", Some(error), &run.data, now).await
    } else {
        cancel_locked(tx, notifier, run, error, now).await?;
        Ok(())
    }
}
