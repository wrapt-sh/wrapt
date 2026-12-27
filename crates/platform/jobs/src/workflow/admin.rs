//! Workflow inspection for the admin library and startup version diagnostics (SV9 G4).

use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_core::id::CorrelationId;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, RetryPolicy, retry_tx};

use super::{RunId, RunState, SignalId, Workflows};
use crate::{JobId, JobRow, JobsError, MAX_LIST_LIMIT, SCHEMA};

/// A stored workflow run, including its current wait and terminal error.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRow {
    /// The run's id.
    pub id: RunId,
    /// The workflow kind.
    pub kind: String,
    /// The version recorded when the run started.
    pub version: i64,
    /// The module's subject reference.
    pub subject_ref: String,
    /// Its durable state; cancellation may still be compensating.
    pub state: RunState,
    /// The current step, or the signal branch's step while awaiting a signal.
    pub step: String,
    /// The current step sequence, counting from one.
    pub seq: i64,
    /// The small durable state committed by the last applied step.
    pub data: Value,
    /// The signal name currently awaited.
    pub waiting_for: Option<String>,
    /// The timeout branch of an `Await`.
    pub timeout_step: Option<String>,
    /// The time a sleep or signal wait ends.
    pub wake_at: Option<Timestamp>,
    /// The stored, resolved signal-branch job of an `Await`.
    pub resume: Option<Value>,
    /// The compensation job resolved when the run started, absent when none was defined.
    pub compensate: Option<Value>,
    /// The run's optional wall-clock deadline.
    pub deadline: Option<Timestamp>,
    /// The only step job permitted to advance the run.
    pub current_job_id: Option<JobId>,
    /// The starting actor, as stored.
    pub actor: Value,
    /// The starting transaction's correlation id.
    pub correlation_id: CorrelationId,
    /// The terminal error or cancellation reason, when present.
    pub error: Option<String>,
    /// When the run started.
    pub started_at: Timestamp,
    /// When its durable state last changed.
    pub updated_at: Timestamp,
    /// When the run ended, including completion of any compensation.
    pub finished_at: Option<Timestamp>,
}

/// A workflow step's commit point or failure/cancellation fence.
#[derive(Debug, Clone, PartialEq)]
pub struct StepRow {
    /// The run this record belongs to.
    pub run_id: RunId,
    /// The step sequence, counting from one.
    pub seq: i64,
    /// The stable step name.
    pub step: String,
    /// The committing attempt, or zero for a fence.
    pub attempt: i64,
    /// `committed`, `failed` or `cancelled`.
    pub state: String,
    /// The resolved transition and data, absent for a fence.
    pub outcome: Option<Value>,
    /// The content-free fence error, when present.
    pub error: Option<String>,
    /// The step job whose attempt or terminal outcome produced the record.
    pub job_id: JobId,
    /// When the attempt or fence began.
    pub started_at: Timestamp,
    /// When the record committed.
    pub finished_at: Timestamp,
    /// When the committed transition was applied, if it has been.
    pub applied_at: Option<Timestamp>,
}

/// A stored signal, including its consumption history.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalRow {
    /// The signal's id.
    pub id: SignalId,
    /// The run it targets.
    pub run_id: RunId,
    /// The signal name.
    pub name: String,
    /// The small JSON payload.
    pub payload: Value,
    /// The signalling actor, as stored.
    pub actor: Value,
    /// When it was received, from the injected clock.
    pub received_at: Timestamp,
    /// When it was consumed, if it has been.
    pub consumed_at: Option<Timestamp>,
    /// The step sequence that consumed it.
    pub consumed_seq: Option<i64>,
}

/// A run and its step, signal and job histories, read in one jobs-role transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct RunView {
    /// The run's stored columns.
    pub run: RunRow,
    /// Step records ordered by sequence.
    pub steps: Vec<StepRow>,
    /// Signals ordered by receipt time, then id.
    pub signals: Vec<SignalRow>,
    /// Jobs linked by `workflow_run_id`, including their errors, ordered by creation time and id.
    pub jobs: Vec<JobRow>,
}

/// What [`Workflows::list`] narrows to; absent filters match everything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFilter {
    /// Only this workflow kind.
    pub kind: Option<String>,
    /// Only this durable state.
    pub state: Option<RunState>,
    /// Only this exact subject reference.
    pub subject_ref: Option<String>,
    /// The row limit, clamped to one through [`MAX_LIST_LIMIT`].
    pub limit: u32,
}

impl Default for RunFilter {
    fn default() -> Self {
        Self {
            kind: None,
            state: None,
            subject_ref: None,
            limit: MAX_LIST_LIMIT,
        }
    }
}

/// One kind/version still running, waiting or finishing cancellation compensation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowVersion {
    /// The stored workflow kind, including kinds this binary does not register.
    pub kind: String,
    /// The stored workflow version.
    pub version: i64,
    /// The number of live runs at that version.
    pub live_runs: i64,
    /// Whether this binary registers the kind and supports its version.
    pub supported: bool,
}

struct RawRun {
    id: uuid::Uuid,
    kind: String,
    version: i64,
    subject_ref: String,
    state: String,
    step: String,
    seq: i64,
    data: Value,
    waiting_for: Option<String>,
    timeout_step: Option<String>,
    wake_at: Option<Timestamp>,
    resume: Option<Value>,
    compensate: Option<Value>,
    deadline: Option<Timestamp>,
    current_job_id: Option<uuid::Uuid>,
    actor: Value,
    correlation_id: uuid::Uuid,
    error: Option<String>,
    started_at: Timestamp,
    updated_at: Timestamp,
    finished_at: Option<Timestamp>,
}

impl RawRun {
    fn into_row(self) -> Result<RunRow, JobsError> {
        Ok(RunRow {
            id: RunId::from_uuid(self.id),
            kind: self.kind,
            version: self.version,
            subject_ref: self.subject_ref,
            state: RunState::parse(&self.state)
                .ok_or_else(|| JobsError::Invalid("a workflow run has an unknown state".into()))?,
            step: self.step,
            seq: self.seq,
            data: self.data,
            waiting_for: self.waiting_for,
            timeout_step: self.timeout_step,
            wake_at: self.wake_at,
            resume: self.resume,
            compensate: self.compensate,
            deadline: self.deadline,
            current_job_id: self.current_job_id.map(JobId::from_uuid),
            actor: self.actor,
            correlation_id: CorrelationId::from_uuid(self.correlation_id),
            error: self.error,
            started_at: self.started_at,
            updated_at: self.updated_at,
            finished_at: self.finished_at,
        })
    }
}

impl Workflows<'_> {
    /// Reads a run with all its step records, signals and linked jobs, including job errors.
    /// Runs as `harness_jobs` in its own transaction with the caller's context.
    ///
    /// # Errors
    /// [`JobsError::NotFound`] for an unknown run; a database error.
    pub async fn get(&self, db: &Db, cx: &Ctx, run_id: RunId) -> Result<RunView, JobsError> {
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            Box::pin(async move {
                let run = sqlx::query_as!(
                    RawRun,
                    "SELECT id, kind, version, subject_ref, state, step, seq, data, waiting_for, \
                       timeout_step, wake_at, resume, compensate, deadline, current_job_id, actor, \
                       correlation_id, error, started_at, updated_at, finished_at \
                     FROM jobs.workflow_run WHERE id = $1",
                    run_id.as_uuid(),
                )
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(JobsError::NotFound)?
                .into_row()?;
                let steps = sqlx::query_as!(
                    StepRow,
                    "SELECT run_id AS \"run_id: RunId\", seq, step, attempt, state, outcome, error, \
                       job_id AS \"job_id: JobId\", started_at, finished_at, applied_at \
                     FROM jobs.workflow_step WHERE run_id = $1 ORDER BY seq",
                    run_id.as_uuid(),
                )
                .fetch_all(&mut **tx)
                .await?;
                let signals = sqlx::query_as!(
                    SignalRow,
                    "SELECT id AS \"id: SignalId\", run_id AS \"run_id: RunId\", name, payload, actor, \
                       received_at, consumed_at, consumed_seq \
                     FROM jobs.workflow_signal WHERE run_id = $1 ORDER BY received_at, id",
                    run_id.as_uuid(),
                )
                .fetch_all(&mut **tx)
                .await?;
                let jobs = crate::admin::for_workflow(tx, run_id).await?;
                Ok(RunView { run, steps, signals, jobs })
            })
        })
        .await
    }

    /// Lists matching runs newest first by id, with a limit clamped to one through
    /// [`MAX_LIST_LIMIT`]. Runs as `harness_jobs` in its own transaction.
    ///
    /// # Errors
    /// A database error.
    pub async fn list(
        &self,
        db: &Db,
        cx: &Ctx,
        filter: RunFilter,
    ) -> Result<Vec<RunRow>, JobsError> {
        let limit = i64::from(filter.limit.clamp(1, MAX_LIST_LIMIT));
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let filter = filter.clone();
            Box::pin(async move {
                sqlx::query_as!(
                    RawRun,
                    "SELECT id, kind, version, subject_ref, state, step, seq, data, waiting_for, \
                       timeout_step, wake_at, resume, compensate, deadline, current_job_id, actor, \
                       correlation_id, error, started_at, updated_at, finished_at \
                     FROM jobs.workflow_run \
                     WHERE ($1::text IS NULL OR kind = $1) \
                       AND ($2::text IS NULL OR state = $2) \
                       AND ($3::text IS NULL OR subject_ref = $3) \
                     ORDER BY id DESC LIMIT $4",
                    filter.kind,
                    filter.state.map(RunState::as_str),
                    filter.subject_ref,
                    limit,
                )
                .fetch_all(&mut **tx)
                .await?
                .into_iter()
                .map(RawRun::into_row)
                .collect()
            })
        })
        .await
    }
}
