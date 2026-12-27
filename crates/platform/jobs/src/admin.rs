//! Admin functions (plan D10): the library calls behind KR10's routes. Each runs in one `jobs`
//! transaction with the caller's context; every time comes from the handle's clock.

use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_core::id::CorrelationId;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, RetryPolicy, Tx, retry_tx};

use crate::error::JobsError;
use crate::registry::Jobs;
use crate::{JOBS_ORDERING_NAMESPACE, JobId, JobState, SCHEMA};

/// The most rows a job or workflow admin list returns.
pub const MAX_LIST_LIMIT: u32 = 100;

/// What [`Jobs::cancel_by_kind_prefix`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelReport {
    /// Queued, scheduled and retrying jobs cancelled by this call.
    pub cancelled: u64,
    /// Jobs with the prefix that are still running (not cancelled).
    pub running: u64,
}

/// A row of `jobs.job`, for the admin view.
#[derive(Debug, Clone, PartialEq)]
pub struct JobRow {
    /// The job's id.
    pub id: JobId,
    /// Its kind.
    pub kind: String,
    /// Its queue.
    pub queue: String,
    /// Its state.
    pub state: JobState,
    /// 0 (highest) to 4.
    pub priority: i16,
    /// Attempts started so far.
    pub attempt: i64,
    /// Attempts allowed.
    pub max_attempts: i64,
    /// When it may next be claimed.
    pub run_at: Timestamp,
    /// Its arguments.
    pub args: Value,
    /// Its dedupe key.
    pub unique_key: Option<String>,
    /// Its ordering key.
    pub ordering_key: Option<String>,
    /// The enqueuing actor, as stored.
    pub actor: Value,
    /// The correlation id of the enqueuing request.
    pub correlation_id: CorrelationId,
    /// The last ten error entries.
    pub errors: Value,
    /// The handler's progress.
    pub progress: Option<Value>,
    /// The schedule that fired it.
    pub schedule_name: Option<String>,
    /// Whether cancellation was requested while it ran.
    pub cancel_requested: bool,
    /// When it was enqueued.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// When it reached a final state.
    pub finished_at: Option<Timestamp>,
    /// The worker that holds it.
    pub worker_id: Option<String>,
    /// When the worker's lease ends.
    pub lease_until: Option<Timestamp>,
}

/// What [`Jobs::list`] narrows to; `None` matches everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobFilter {
    /// Only this queue.
    pub queue: Option<String>,
    /// Only this state.
    pub state: Option<JobState>,
    /// Only this kind.
    pub kind: Option<String>,
}

/// The columns [`JobRow`] holds, as the database returns them.
struct Raw {
    id: uuid::Uuid,
    kind: String,
    queue: String,
    state: String,
    priority: i16,
    attempt: i64,
    max_attempts: i64,
    run_at: Timestamp,
    args: Value,
    unique_key: Option<String>,
    ordering_key: Option<String>,
    actor: Value,
    correlation_id: uuid::Uuid,
    errors: Value,
    progress: Option<Value>,
    schedule_name: Option<String>,
    cancel_requested: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
    finished_at: Option<Timestamp>,
    worker_id: Option<String>,
    lease_until: Option<Timestamp>,
}

/// The per-queue live counts behind [`Jobs::queue_statuses`]. The predicate is written as two arms
/// so Postgres plans a `BitmapOr` over `job_fetch_idx` (`available`, `retryable`) and
/// `job_running_idx` (`running`); one `IN` over all three states implies neither partial index.
#[doc(hidden)]
pub const QUEUE_COUNTS_SQL: &str = "SELECT count(*) FILTER(WHERE state='available'),count(*) FILTER(WHERE state='running'),count(*) FILTER(WHERE state='retryable'),min(run_at) FILTER(WHERE state='available') FROM jobs.job WHERE queue=$1 AND (state IN ('available','retryable') OR state='running')";

impl Raw {
    fn into_row(self) -> Result<JobRow, JobsError> {
        Ok(JobRow {
            id: JobId::from_uuid(self.id),
            kind: self.kind,
            queue: self.queue,
            state: state_of(&self.state)?,
            priority: self.priority,
            attempt: self.attempt,
            max_attempts: self.max_attempts,
            run_at: self.run_at,
            args: self.args,
            unique_key: self.unique_key,
            ordering_key: self.ordering_key,
            actor: self.actor,
            correlation_id: CorrelationId::from_uuid(self.correlation_id),
            errors: self.errors,
            progress: self.progress,
            schedule_name: self.schedule_name,
            cancel_requested: self.cancel_requested,
            created_at: self.created_at,
            updated_at: self.updated_at,
            finished_at: self.finished_at,
            worker_id: self.worker_id,
            lease_until: self.lease_until,
        })
    }
}

fn state_of(s: &str) -> Result<JobState, JobsError> {
    JobState::parse(s).ok_or_else(|| JobsError::Invalid("a job has an unknown state".to_owned()))
}

/// Reads linked jobs in the workflow admin operation's transaction using the same projection
/// and conversion as the ordinary job admin view.
pub(crate) async fn for_workflow(
    tx: &mut wrapt_db::Tx,
    run_id: crate::RunId,
) -> Result<Vec<JobRow>, JobsError> {
    sqlx::query_as!(
        Raw,
        "SELECT id, kind, queue, state, priority, attempt, max_attempts, run_at, \
           args, unique_key, ordering_key, actor, correlation_id, errors, progress, \
           schedule_name, cancel_requested, created_at, updated_at, finished_at, \
           worker_id, lease_until \
         FROM jobs.job WHERE workflow_run_id = $1 ORDER BY created_at, id",
        run_id.as_uuid(),
    )
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(Raw::into_row)
    .collect()
}

impl Jobs {
    /// Cancels a job. An `available` or `retryable` one becomes `cancelled` at once; a `running`
    /// one gets `cancel_requested`, its worker sees it at the next heartbeat and records
    /// `cancelled` (the state returned is then `Running`).
    ///
    /// # Errors
    /// [`JobsError::NotFound`]; [`JobsError::InvalidState`] for a job that is already final; a
    /// database error.
    pub async fn cancel(&self, db: &Db, cx: &Ctx, id: JobId) -> Result<JobState, JobsError> {
        let jobs = self.clone();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let jobs = jobs.clone();
            Box::pin(async move { jobs.cancel_in(tx, id).await })
        })
        .await
    }

    /// Cancels every `available` (queued or scheduled) and `retryable` job whose kind starts with
    /// `prefix`, and reports how many `running` jobs with that prefix remain. A running job is
    /// left alone: its worker finishes it, so the caller re-checks `running` until it is 0.
    /// Idempotent: a second call cancels nothing and reports the running count again. `%` and `_`
    /// in the prefix are literal.
    ///
    /// # Errors
    /// [`JobsError::Invalid`] for an empty prefix; a database error.
    pub async fn cancel_by_kind_prefix(
        &self,
        db: &Db,
        cx: &Ctx,
        prefix: &str,
    ) -> Result<CancelReport, JobsError> {
        if prefix.is_empty() {
            return Err(JobsError::Invalid("the kind prefix is empty".to_owned()));
        }
        let pattern = format!(
            "{}%",
            prefix
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let jobs = self.clone();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let jobs = jobs.clone();
            let pattern = pattern.clone();
            Box::pin(async move {
                // One locked read of every unfinished matching job: a running job that
                // snoozes while we wait is re-checked by Postgres and returns as `available`.
                let rows: Vec<(uuid::Uuid, String)> = sqlx::query_as(
                    "SELECT id, state FROM jobs.job WHERE kind LIKE $1 \
                       AND state IN ('available', 'retryable', 'running') ORDER BY id FOR UPDATE",
                )
                .bind(&pattern)
                .fetch_all(&mut **tx)
                .await?;
                let mut cancelled = 0;
                let mut running: i64 = 0;
                for (id, state) in rows {
                    if state == "running" {
                        running += 1;
                    } else if jobs.cancel_in(tx, JobId::from_uuid(id)).await? == JobState::Cancelled
                    {
                        cancelled += 1;
                    }
                }
                Ok::<_, JobsError>(CancelReport {
                    cancelled,
                    running: u64::try_from(running).unwrap_or(0),
                })
            })
        })
        .await
    }

    /// Performs `cancel` in the caller's jobs transaction, allowing an atomic audit insert.
    /// # Errors
    /// A missing job, invalid state or database failure.
    pub async fn cancel_in(&self, tx: &mut Tx, id: JobId) -> Result<JobState, JobsError> {
        let row = sqlx::query!(
            "SELECT state, workflow_run_id FROM jobs.job WHERE id = $1 FOR UPDATE",
            id.as_uuid()
        )
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(JobsError::NotFound)?;
        let state = state_of(&row.state)?;
        let now = self.clock.now();
        match state {
            JobState::Available | JobState::Retryable => {
                sqlx::query!(
                    "UPDATE jobs.job SET state = 'cancelled', finished_at = $2, \
                               updated_at = $2 WHERE id = $1",
                    id.as_uuid(),
                    now,
                )
                .execute(&mut **tx)
                .await?;
                if let Some(run_id) = row.workflow_run_id {
                    crate::workflow::transition::job_ended(
                        tx,
                        &self.notifier,
                        crate::RunId::from_uuid(run_id),
                        id,
                        JobState::Cancelled,
                        "cancelled: the job was cancelled",
                        now,
                    )
                    .await?;
                }
                Ok(JobState::Cancelled)
            }
            JobState::Running => {
                sqlx::query!(
                    "UPDATE jobs.job SET cancel_requested = true, updated_at = $2 \
                             WHERE id = $1",
                    id.as_uuid(),
                    now,
                )
                .execute(&mut **tx)
                .await?;
                Ok(JobState::Running)
            }
            state => Err(JobsError::InvalidState { state }),
        }
    }

    /// Puts a `retryable`, `discarded` or `cancelled` job back in the queue, to run now. A
    /// discarded job gets one more attempt than it had used; a job with an ordering key goes to
    /// the back of its key's line.
    ///
    /// # Errors
    /// [`JobsError::NotFound`]; [`JobsError::InvalidState`] for a `completed`, `available` or
    /// `running` job; a database error.
    pub async fn retry(&self, db: &Db, cx: &Ctx, id: JobId) -> Result<(), JobsError> {
        let jobs = self.clone();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let jobs = jobs.clone();
            Box::pin(async move { jobs.retry_in(tx, id).await })
        })
        .await
    }

    /// Performs `retry` in the caller's jobs transaction, allowing an atomic audit insert.
    /// # Errors
    /// A missing job, invalid state or database failure.
    pub async fn retry_in(&self, tx: &mut Tx, id: JobId) -> Result<(), JobsError> {
        let row = sqlx::query!(
            "SELECT state, ordering_key FROM jobs.job WHERE id = $1 FOR UPDATE",
            id.as_uuid()
        )
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(JobsError::NotFound)?;
        let state = state_of(&row.state)?;
        if !matches!(
            state,
            JobState::Retryable | JobState::Discarded | JobState::Cancelled
        ) {
            return Err(JobsError::InvalidState { state });
        }
        let seq = match &row.ordering_key {
            Some(key) => {
                // The lock enqueue takes (plan D8), so the new position follows every
                // enqueuer that committed before us and none overtakes it.
                sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
                    .bind(JOBS_ORDERING_NAMESPACE)
                    .bind(key)
                    .execute(&mut **tx)
                    .await?;
                let max: Option<i64> = sqlx::query_scalar!(
                    "SELECT max(ordering_seq) FROM jobs.job WHERE ordering_key = $1",
                    key,
                )
                .fetch_one(&mut **tx)
                .await?;
                Some(max.unwrap_or(0) + 1)
            }
            None => None,
        };
        let now = self.clock.now();
        sqlx::query!(
            "UPDATE jobs.job SET state = 'available', run_at = $2, \
                       cancel_requested = false, finished_at = NULL, \
                       max_attempts = greatest(max_attempts, attempt + 1), \
                       ordering_seq = COALESCE($3, ordering_seq), updated_at = $2 \
                     WHERE id = $1",
            id.as_uuid(),
            now,
            seq,
        )
        .execute(&mut **tx)
        .await?;
        let queue: String = sqlx::query_scalar("SELECT queue FROM jobs.job WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(&mut **tx)
            .await?;
        self.notifier.notify_after_commit(tx, &queue);
        Ok(())
    }

    /// Stops the workers claiming from `queue`; running jobs finish.
    ///
    /// # Errors
    /// [`JobsError::UnknownQueue`]; a database error.
    pub async fn pause_queue(&self, db: &Db, cx: &Ctx, queue: &str) -> Result<(), JobsError> {
        self.set_paused(db, cx, queue, true).await
    }

    /// Lets the workers claim from `queue` again.
    ///
    /// # Errors
    /// [`JobsError::UnknownQueue`]; a database error.
    pub async fn resume_queue(&self, db: &Db, cx: &Ctx, queue: &str) -> Result<(), JobsError> {
        self.set_paused(db, cx, queue, false).await
    }

    async fn set_paused(
        &self,
        db: &Db,
        cx: &Ctx,
        queue: &str,
        paused: bool,
    ) -> Result<(), JobsError> {
        let jobs = self.clone();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (jobs, queue) = (jobs.clone(), queue.to_owned());
            Box::pin(async move { jobs.set_paused_in(tx, &queue, paused).await.map(|_| ()) })
        })
        .await
    }
    /// Pauses a registered queue in the caller's transaction; false means it was already paused.
    /// # Errors
    /// Unknown queue or a database failure.
    pub async fn pause_queue_in(&self, tx: &mut Tx, queue: &str) -> Result<bool, JobsError> {
        self.set_paused_in(tx, queue, true).await
    }
    /// Resumes a registered queue in the caller's transaction; false means it was already active.
    /// # Errors
    /// Unknown queue or a database failure.
    pub async fn resume_queue_in(&self, tx: &mut Tx, queue: &str) -> Result<bool, JobsError> {
        self.set_paused_in(tx, queue, false).await
    }
    async fn set_paused_in(
        &self,
        tx: &mut Tx,
        queue: &str,
        paused: bool,
    ) -> Result<bool, JobsError> {
        let spec = self
            .queues()
            .into_iter()
            .find(|q| q.name == queue)
            .ok_or_else(|| JobsError::UnknownQueue(queue.into()))?;
        // Registrations are also represented before a worker's first startup.
        sqlx::query("INSERT INTO jobs.queue(name,max_concurrency,paused,updated_at) VALUES($1,$2,false,$3) ON CONFLICT DO NOTHING").bind(queue).bind(i64::from(spec.max_concurrency)).bind(self.clock.now()).execute(&mut **tx).await?;
        let changed = sqlx::query(
            "UPDATE jobs.queue SET paused=$2,updated_at=$3 WHERE name=$1 AND paused<>$2",
        )
        .bind(queue)
        .bind(paused)
        .bind(self.clock.now())
        .execute(&mut **tx)
        .await?
        .rows_affected()
            > 0;
        if changed && !paused {
            self.notifier.notify_after_commit(tx, queue);
        }
        Ok(changed)
    }

    /// How many jobs are `running` right now, in any queue (the move's drain, OV4f D2 step 5).
    ///
    /// # Errors
    /// A database failure.
    pub async fn running_count(&self, db: &Db, cx: &Ctx) -> Result<i64, JobsError> {
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let (count,): (i64,) =
            sqlx::query_as("SELECT count(*) FROM jobs.job WHERE state = 'running'")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(count)
    }

    /// The distinct kinds of the jobs that are `running`, sorted (names only, for a drain report).
    ///
    /// # Errors
    /// A database failure.
    pub async fn running_kinds(&self, db: &Db, cx: &Ctx) -> Result<Vec<String>, JobsError> {
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let kinds: Vec<(String,)> = sqlx::query_as(
            "SELECT DISTINCT kind FROM jobs.job WHERE state = 'running' ORDER BY kind",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(kinds.into_iter().map(|(k,)| k).collect())
    }

    /// Registered queue specs joined to their pause flag and current job counts.
    /// # Errors
    /// A database failure.
    pub async fn queue_statuses(&self, db: &Db, cx: &Ctx) -> Result<Vec<QueueStatus>, JobsError> {
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let mut result = Vec::new();
        for spec in self.queues() {
            let (paused,): (bool,) = sqlx::query_as(
                "SELECT coalesce((SELECT paused FROM jobs.queue WHERE name=$1),false)",
            )
            .bind(spec.name)
            .fetch_one(&mut *tx)
            .await?;
            let (available, running, retryable, oldest_available_at): (
                i64,
                i64,
                i64,
                Option<Timestamp>,
            ) = sqlx::query_as(QUEUE_COUNTS_SQL)
                .bind(spec.name)
                .fetch_one(&mut *tx)
                .await?;
            result.push(QueueStatus {
                name: spec.name.into(),
                max_concurrency: spec.max_concurrency,
                paused,
                available,
                running,
                retryable,
                oldest_available_at,
            });
        }
        tx.commit().await?;
        Ok(result)
    }

    /// One job.
    ///
    /// # Errors
    /// [`JobsError::NotFound`]; a database error.
    pub async fn get(&self, db: &Db, cx: &Ctx, id: JobId) -> Result<JobRow, JobsError> {
        let raw = retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            Box::pin(async move {
                sqlx::query_as!(
                    Raw,
                    "SELECT id, kind, queue, state, priority, attempt, max_attempts, run_at, \
                       args, unique_key, ordering_key, actor, correlation_id, errors, progress, \
                       schedule_name, cancel_requested, created_at, updated_at, finished_at, \
                       worker_id, lease_until \
                     FROM jobs.job WHERE id = $1",
                    id.as_uuid()
                )
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(JobsError::NotFound)
            })
        })
        .await?;
        raw.into_row()
    }

    /// Whether any job of one of `kinds` is in one of `states`, read in ONE statement, so one
    /// snapshot: a job that changes state while the call runs is seen in exactly one state,
    /// never in none. Empty `kinds` or `states` match nothing.
    ///
    /// # Errors
    /// A database error.
    pub async fn any_outstanding(
        &self,
        db: &Db,
        cx: &Ctx,
        kinds: &[&str],
        states: &[JobState],
    ) -> Result<bool, JobsError> {
        if kinds.is_empty() || states.is_empty() {
            return Ok(false);
        }
        let kinds: Vec<String> = kinds.iter().map(|k| (*k).to_owned()).collect();
        let states: Vec<String> = states.iter().map(|s| s.as_str().to_owned()).collect();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (kinds, states) = (kinds.clone(), states.clone());
            Box::pin(async move {
                let found: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM jobs.job \
                     WHERE kind = ANY($1) AND state = ANY($2))",
                )
                .bind(kinds)
                .bind(states)
                .fetch_one(&mut **tx)
                .await?;
                Ok::<_, JobsError>(found)
            })
        })
        .await
    }

    /// Jobs matching `filter`, newest first (by id), the ones after `after` in that order;
    /// `limit` is clamped to 1 to [`MAX_LIST_LIMIT`].
    ///
    /// # Errors
    /// A database error.
    pub async fn list(
        &self,
        db: &Db,
        cx: &Ctx,
        filter: JobFilter,
        after: Option<JobId>,
        limit: u32,
    ) -> Result<Vec<JobRow>, JobsError> {
        let limit = i64::from(limit.clamp(1, MAX_LIST_LIMIT));
        let raws = retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let filter = filter.clone();
            Box::pin(async move {
                let rows = sqlx::query_as!(
                    Raw,
                    "SELECT id, kind, queue, state, priority, attempt, max_attempts, run_at, \
                       args, unique_key, ordering_key, actor, correlation_id, errors, progress, \
                       schedule_name, cancel_requested, created_at, updated_at, finished_at, \
                       worker_id, lease_until \
                     FROM jobs.job \
                     WHERE ($1::text IS NULL OR queue = $1) \
                       AND ($2::text IS NULL OR state = $2) \
                       AND ($3::text IS NULL OR kind = $3) \
                       AND ($4::uuid IS NULL OR id < $4) \
                     ORDER BY id DESC LIMIT $5",
                    filter.queue,
                    filter.state.map(JobState::as_str),
                    filter.kind,
                    after.map(|a| a.as_uuid()),
                    limit,
                )
                .fetch_all(&mut **tx)
                .await?;
                Ok::<_, JobsError>(rows)
            })
        })
        .await?;
        raws.into_iter().map(Raw::into_row).collect()
    }
}

/// Registered queue status, including queues without a persisted pause row.
#[derive(Debug, Clone)]
pub struct QueueStatus {
    /// Registered name.
    pub name: String,
    /// Cluster-wide concurrency ceiling.
    pub max_concurrency: u32,
    /// Whether claims are paused.
    pub paused: bool,
    /// Jobs ready or scheduled.
    pub available: i64,
    /// Jobs holding a lease.
    pub running: i64,
    /// Jobs waiting to retry.
    pub retryable: i64,
    /// Earliest scheduled time among available jobs.
    pub oldest_available_at: Option<Timestamp>,
}
impl Jobs {
    /// Locks and reads a job inside the caller's transaction.
    /// # Errors
    /// A missing job or database failure.
    pub async fn get_in(&self, tx: &mut Tx, id: JobId) -> Result<JobRow, JobsError> {
        let raw = sqlx::query_as!(
            Raw,
            "SELECT id, kind, queue, state, priority, attempt, max_attempts, run_at, \
                       args, unique_key, ordering_key, actor, correlation_id, errors, progress, \
                       schedule_name, cancel_requested, created_at, updated_at, finished_at, \
                       worker_id, lease_until \
                     FROM jobs.job WHERE id = $1 FOR UPDATE",
            id.as_uuid()
        )
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(JobsError::NotFound)?;
        raw.into_row()
    }
}
