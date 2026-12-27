//! Job handlers, their errors and the context an attempt runs with (plan D5).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;
use wrapt_db::Db;

use crate::wake::JobNotifier;
use crate::{JobId, SCHEMA};

/// The longest message a [`JobError`] keeps. Messages must not contain content (ADR-0019).
pub const MAX_MESSAGE_CHARS: usize = 2_000;

fn truncate(mut message: String) -> String {
    if let Some((index, _)) = message.char_indices().nth(MAX_MESSAGE_CHARS) {
        message.truncate(index);
    }
    message
}

/// What a handler returns when an attempt does not succeed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    /// Failed; try again with backoff while attempts remain.
    #[error("retryable: {0}")]
    Retryable(String),
    /// Failed for good: the job is discarded.
    #[error("permanent ({code}): {message}")]
    Permanent {
        /// A short stable code, such as `invalid_args`.
        code: &'static str,
        /// What happened.
        message: String,
    },
    /// Not now (a provider's 429 or 529): run again after this long without using the attempt.
    #[error("snooze for {0:?}")]
    Snooze(Duration),
    /// The handler stopped because its cancellation token fired.
    #[error("cancelled")]
    Cancelled,
}

impl JobError {
    /// A retryable failure; the message is cut to 2,000 characters.
    #[must_use]
    pub fn retryable(message: impl Into<String>) -> Self {
        Self::Retryable(truncate(message.into()))
    }

    /// A permanent failure with a short code; the message is cut to 2,000 characters.
    #[must_use]
    pub fn permanent(code: &'static str, message: impl Into<String>) -> Self {
        Self::Permanent {
            code,
            message: truncate(message.into()),
        }
    }

    /// The job's arguments could not be decoded: permanent, code `invalid_args`.
    #[must_use]
    pub fn invalid_args(message: impl Into<String>) -> Self {
        Self::permanent("invalid_args", message)
    }

    /// Run again after `delay` without using the attempt.
    #[must_use]
    pub const fn snooze(delay: Duration) -> Self {
        Self::Snooze(delay)
    }
}

/// Why a handler's cancellation token fired (plan D6). Only [`Requested`](Self::Requested) can
/// make a job `cancelled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    /// Someone cancelled the job.
    Requested,
    /// The worker is shutting down.
    Shutdown,
    /// The worker lost the lease (or could not prove it still holds it).
    LeaseLost,
    /// The attempt exceeded its timeout.
    Timeout,
}

/// The token of one attempt together with the reason it fired.
#[derive(Debug, Default)]
pub(crate) struct CancelSignal {
    token: CancellationToken,
    reason: Mutex<Option<CancelReason>>,
}

impl CancelSignal {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Fires the token. The first reason wins.
    pub(crate) fn fire(&self, reason: CancelReason) {
        self.reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(reason);
        self.token.cancel();
    }

    pub(crate) fn reason(&self) -> Option<CancelReason> {
        *self.reason.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn token(&self) -> &CancellationToken {
        &self.token
    }
}

/// Runs one kind of job. Object-safe, like the events crate's handlers.
///
/// Handlers must be idempotent (delivery is at-least-once: a lost lease reruns a job) and must
/// stop side effects when [`JobCtx::cancelled`] fires.
pub trait JobHandler: Send + Sync {
    /// Runs one attempt.
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>>;
}

/// What a handler sees of its job.
#[derive(Debug)]
pub struct JobCtx {
    cx: Ctx,
    db: Db,
    job_id: JobId,
    kind: String,
    queue: String,
    attempt: u32,
    max_attempts: u32,
    args: Value,
    worker_id: String,
    signal: Arc<CancelSignal>,
    notifier: JobNotifier,
}

impl JobCtx {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        cx: Ctx,
        db: Db,
        job_id: JobId,
        kind: String,
        queue: String,
        attempt: u32,
        max_attempts: u32,
        args: Value,
        worker_id: String,
        signal: Arc<CancelSignal>,
    ) -> Self {
        Self {
            cx,
            db,
            job_id,
            kind,
            queue,
            attempt,
            max_attempts,
            args,
            worker_id,
            signal,
            notifier: JobNotifier::default(),
        }
    }

    /// The notifier of the worker's [`Jobs`](crate::Jobs) handle, for workflow job inserts.
    #[must_use]
    pub(crate) fn with_notifier(mut self, notifier: JobNotifier) -> Self {
        self.notifier = notifier;
        self
    }

    pub(crate) fn notifier(&self) -> &JobNotifier {
        &self.notifier
    }

    /// The context the actor hook built: the job's actor, its correlation id, the handle's clock
    /// and a deadline of start plus timeout.
    #[must_use]
    pub fn cx(&self) -> &Ctx {
        &self.cx
    }

    /// The worker's database handle; handlers open their own `Tx` in their own schema.
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The job's id.
    #[must_use]
    pub fn job_id(&self) -> JobId {
        self.job_id
    }

    /// The job's kind.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The queue the job runs on.
    #[must_use]
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// This attempt's number, counting from 1.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// How many attempts the job may use.
    #[must_use]
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts
    }

    /// Decodes the job's arguments.
    ///
    /// # Errors
    /// [`JobError::invalid_args`] (permanent) when the payload does not decode. The message
    /// names the kind and the kind of failure, never a value.
    pub fn args<T: DeserializeOwned>(&self) -> Result<T, JobError> {
        serde_json::from_value(self.args.clone()).map_err(|e| {
            JobError::invalid_args(format!(
                "arguments of job kind `{}` do not decode ({:?})",
                self.kind,
                e.classify()
            ))
        })
    }

    /// Fires when the job is cancelled, the worker shuts down, the lease is lost or the attempt
    /// times out.
    #[must_use]
    pub fn cancelled(&self) -> &CancellationToken {
        self.signal.token()
    }

    /// Why [`cancelled`](Self::cancelled) fired, once it has.
    #[must_use]
    pub fn cancel_reason(&self) -> Option<CancelReason> {
        self.signal.reason()
    }

    /// Stores progress (`{"pct": 40, "note": "..."}`) for the admin view. The update is
    /// conditional on this worker still holding the lease; when it does not, nothing is written
    /// (the worker is about to stop the handler).
    ///
    /// # Errors
    /// [`JobError::Retryable`] when the database cannot be reached.
    pub async fn set_progress(&self, progress: Value) -> Result<(), JobError> {
        let write = async {
            let mut tx = wrapt_db::Tx::begin(&self.db, SCHEMA, &self.cx).await?;
            let now = self.cx.now();
            let attempt = i64::from(self.attempt);
            let updated = sqlx::query!(
                "UPDATE jobs.job SET progress = $1, updated_at = $2 \
                 WHERE id = $3 AND worker_id = $4 AND attempt = $5 AND state = 'running'",
                progress,
                now,
                self.job_id.as_uuid(),
                self.worker_id,
                attempt,
            )
            .execute(&mut *tx)
            .await
            .map_err(wrapt_db::DbError::from_sqlx)?
            .rows_affected();
            tx.commit().await?;
            Ok::<u64, wrapt_db::DbError>(updated)
        };
        match write.await {
            Ok(0) => {
                tracing::debug!(job_id = %self.job_id, "progress not stored: the lease is gone");
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(_) => Err(JobError::retryable("could not store progress")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_cut_to_the_limit_on_a_character_boundary() {
        let long = "é".repeat(MAX_MESSAGE_CHARS + 50);
        let JobError::Retryable(m) = JobError::retryable(long.clone()) else {
            unreachable!()
        };
        assert_eq!(m.chars().count(), MAX_MESSAGE_CHARS);
        let JobError::Permanent { code, message } = JobError::permanent("x_y", long) else {
            unreachable!()
        };
        assert_eq!(code, "x_y");
        assert_eq!(message.chars().count(), MAX_MESSAGE_CHARS);
        assert_eq!(
            JobError::invalid_args("bad"),
            JobError::Permanent {
                code: "invalid_args",
                message: "bad".into()
            }
        );
    }

    #[test]
    fn the_first_cancel_reason_wins_and_fires_the_token() {
        let s = CancelSignal::new();
        assert_eq!(s.reason(), None);
        assert!(!s.token().is_cancelled());
        s.fire(CancelReason::Requested);
        s.fire(CancelReason::Shutdown);
        assert_eq!(s.reason(), Some(CancelReason::Requested));
        assert!(s.token().is_cancelled());
    }

    mod db {
        use serde_json::json;
        use wrapt_testkit::{TestDb, manual_clock, user_ctx};

        use super::*;

        async fn running_job(test: &TestDb, id: JobId, worker: &str) {
            sqlx::query(
                "INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ('default', 4, now())",
            )
            .execute(test.admin())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, run_at, worker_id, actor, \
                   correlation_id, created_at, updated_at) \
                 VALUES ($1, 'default', 'fx.ok', '{\"n\": 7}', 'running', 1, now(), $2, '{}', $1, now(), now())",
            )
            .bind(id.as_uuid())
            .bind(worker)
            .execute(test.admin())
            .await
            .unwrap();
        }

        fn job_ctx(test: &TestDb, id: JobId, worker: &str) -> JobCtx {
            let cx = user_ctx(manual_clock());
            JobCtx::new(
                cx,
                test.db().clone(),
                id,
                "fx.ok".to_owned(),
                "default".to_owned(),
                1,
                3,
                json!({"n": 7}),
                worker.to_owned(),
                CancelSignal::new(),
            )
        }

        #[tokio::test]
        async fn progress_is_stored_only_while_the_worker_holds_the_lease() {
            let test = TestDb::new().await.unwrap();
            let id = JobId::new();
            running_job(&test, id, "w1").await;
            let mine = job_ctx(&test, id, "w1");
            mine.set_progress(json!({"pct": 40})).await.unwrap();
            let stored: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT progress FROM jobs.job WHERE id = $1")
                    .bind(id.as_uuid())
                    .fetch_one(test.admin())
                    .await
                    .unwrap();
            assert_eq!(stored, Some(json!({"pct": 40})));
            // A worker that no longer holds the lease writes nothing, without an error.
            let stale = job_ctx(&test, id, "w2");
            stale.set_progress(json!({"pct": 99})).await.unwrap();
            let stored: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT progress FROM jobs.job WHERE id = $1")
                    .bind(id.as_uuid())
                    .fetch_one(test.admin())
                    .await
                    .unwrap();
            assert_eq!(stored, Some(json!({"pct": 40})));
        }

        #[tokio::test]
        async fn accessors_and_args_decoding() {
            #[derive(serde::Deserialize, PartialEq, Debug)]
            struct Args {
                n: u32,
            }
            #[derive(serde::Deserialize, Debug)]
            #[allow(dead_code)]
            struct Wrong {
                n: String,
            }
            let test = TestDb::new().await.unwrap();
            let id = JobId::new();
            let ctx = job_ctx(&test, id, "w1");
            assert_eq!(ctx.job_id(), id);
            assert_eq!((ctx.kind(), ctx.queue()), ("fx.ok", "default"));
            assert_eq!((ctx.attempt(), ctx.max_attempts()), (1, 3));
            assert_eq!(ctx.args::<Args>().unwrap(), Args { n: 7 });
            let JobError::Permanent { code, message } = ctx.args::<Wrong>().unwrap_err() else {
                panic!("expected a permanent error")
            };
            assert_eq!(code, "invalid_args");
            assert!(!message.contains('7'), "{message}");
            assert!(ctx.cancel_reason().is_none());
            assert!(!ctx.cancelled().is_cancelled());
            ctx.signal.fire(CancelReason::Timeout);
            assert!(ctx.cancelled().is_cancelled());
            assert_eq!(ctx.cancel_reason(), Some(CancelReason::Timeout));
            let _ = ctx.cx();
            let _ = ctx.db();
        }
    }
}
