//! Transactional enqueue (plan D4).

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use wrapt_core::time::Timestamp;
use wrapt_db::{DbError, Tx};

use crate::error::JobsError;
use crate::registry::Jobs;
use crate::{JOBS_ORDERING_NAMESPACE, JobId};

/// The most serialised bytes of a job's arguments.
pub const MAX_ARGS_BYTES: usize = 64 * 1024;
/// The most bytes of a unique key or an ordering key.
pub const MAX_KEY_BYTES: usize = 200;
/// The priority of a draft that sets none.
pub const DEFAULT_PRIORITY: u8 = 2;
/// The lowest priority (the highest number).
pub const LOWEST_PRIORITY: u8 = 4;

/// How many times a dedupe conflict is retried when the holder finishes in between.
const DEDUPE_ATTEMPTS: usize = 3;

#[derive(Debug, Clone, Copy)]
enum When {
    Now,
    At(Timestamp),
    After(Duration),
}

/// What a module hands to [`Jobs::enqueue`].
#[derive(Debug, Clone)]
pub struct JobDraft {
    kind: String,
    args: Result<Value, String>,
    queue: Option<String>,
    priority: Option<u8>,
    when: When,
    unique_key: Option<String>,
    ordering_key: Option<String>,
    max_attempts: Option<u32>,
    pub(crate) schedule_name: Option<String>,
}

/// The result of an enqueue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    /// A new job was inserted.
    New(JobId),
    /// A job with the same `unique_key` is already pending or running; this is its id.
    Existing(JobId),
}

impl Enqueued {
    /// The job's id, new or existing.
    #[must_use]
    pub const fn id(self) -> JobId {
        match self {
            Self::New(id) | Self::Existing(id) => id,
        }
    }
}

impl JobDraft {
    /// A draft of `kind` with `args`, which must serialise to a JSON object of at most 64 KB.
    /// Arguments hold ids and small parameters, never content.
    #[must_use]
    pub fn new(kind: &str, args: &impl Serialize) -> Self {
        Self {
            kind: kind.to_owned(),
            args: serde_json::to_value(args).map_err(|_| "args cannot be serialised".to_owned()),
            queue: None,
            priority: None,
            when: When::Now,
            unique_key: None,
            ordering_key: None,
            max_attempts: None,
            schedule_name: None,
        }
    }

    /// Runs on `queue` instead of the kind's own.
    #[must_use]
    pub fn queue(mut self, queue: &str) -> Self {
        self.queue = Some(queue.to_owned());
        self
    }

    /// Priority 0 (highest) to 4; the default is 2.
    #[must_use]
    pub fn priority(mut self, priority: u8) -> Self {
        self.priority = Some(priority);
        self
    }

    /// Not before this instant.
    #[must_use]
    pub fn run_at(mut self, at: Timestamp) -> Self {
        self.when = When::At(at);
        self
    }

    /// Not before this long after the enqueue (by the handle's clock).
    #[must_use]
    pub fn delay(mut self, delay: Duration) -> Self {
        self.when = When::After(delay);
        self
    }

    /// While a job with this key is pending or running, enqueueing again returns that job.
    #[must_use]
    pub fn unique_key(mut self, key: &str) -> Self {
        self.unique_key = Some(key.to_owned());
        self
    }

    /// Jobs sharing the key run one at a time, in commit order of their enqueues.
    #[must_use]
    pub fn ordering_key(mut self, key: &str) -> Self {
        self.ordering_key = Some(key.to_owned());
        self
    }

    /// Overrides the kind's `max_attempts`.
    #[must_use]
    pub fn max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = Some(max_attempts);
        self
    }
}

fn check_key(what: &str, key: &Option<String>) -> Result<(), JobsError> {
    match key {
        Some(k) if k.is_empty() || k.len() > MAX_KEY_BYTES => Err(JobsError::Invalid(format!(
            "the {what} must be 1 to {MAX_KEY_BYTES} bytes"
        ))),
        _ => Ok(()),
    }
}

impl Jobs {
    /// Inserts a job in the caller's transaction, whatever schema role it runs as. A rolled-back
    /// transaction leaves no job.
    ///
    /// With an `ordering_key` the enqueue first takes a transaction-level advisory lock for the
    /// key, held until the **caller's** transaction ends, and assigns the job the next position
    /// of the key's line: positions follow commit order. Enqueuers of one key therefore serialise
    /// for the rest of their transactions; enqueue ordered jobs late in the transaction.
    ///
    /// # Errors
    /// [`JobsError::UnknownKind`], [`JobsError::UnknownQueue`], [`JobsError::Invalid`] (priority,
    /// args, keys), [`JobsError::NoActor`], or a database error.
    pub async fn enqueue(&self, tx: &mut Tx, draft: JobDraft) -> Result<Enqueued, JobsError> {
        let actor = tx.actor().cloned().ok_or(JobsError::NoActor)?;
        let correlation_id = tx.correlation_id().ok_or(JobsError::NoActor)?;
        let actor = serde_json::to_value(&actor)
            .map_err(|_| JobsError::Invalid("the actor cannot be stored".to_owned()))?;
        self.enqueue_as(tx, draft, actor, correlation_id).await
    }

    /// [`enqueue`](Self::enqueue) with an explicit stored actor and correlation id instead of
    /// the transaction's: the scheduler enqueues as the actor its schedule stores.
    pub(crate) async fn enqueue_as(
        &self,
        tx: &mut Tx,
        draft: JobDraft,
        actor: Value,
        correlation_id: wrapt_core::id::CorrelationId,
    ) -> Result<Enqueued, JobsError> {
        let registered = self.registry.kinds.get(draft.kind.as_str()).map(|k| k.spec);
        let (own_queue, own_attempts, known) = match registered {
            Some(spec) => (spec.queue.to_owned(), spec.max_attempts, false),
            // A schedule of a plugin that runs its own workers.
            None => match self.plugin_kind(&draft.kind) {
                Some(kind) => (kind.queue, kind.max_attempts, true),
                None => return Err(JobsError::UnknownKind(draft.kind.clone())),
            },
        };
        let queue = draft.queue.clone().unwrap_or(own_queue);
        let known = known && self.plugin_kinds().values().any(|k| k.queue == queue);
        if !known && !self.registry.queues.contains_key(queue.as_str()) {
            return Err(JobsError::UnknownQueue(queue));
        }
        let priority = draft.priority.unwrap_or(DEFAULT_PRIORITY);
        if priority > LOWEST_PRIORITY {
            return Err(JobsError::Invalid("priority must be 0 to 4".to_owned()));
        }
        let max_attempts = draft.max_attempts.unwrap_or(own_attempts);
        if max_attempts == 0 {
            return Err(JobsError::Invalid(
                "max_attempts must be at least 1".to_owned(),
            ));
        }
        let args = draft.args.clone().map_err(JobsError::Invalid)?;
        if !args.is_object() {
            return Err(JobsError::Invalid("args must be a JSON object".to_owned()));
        }
        let size = serde_json::to_vec(&args)
            .map_err(|_| JobsError::Invalid("args cannot be serialised".to_owned()))?
            .len();
        if size > MAX_ARGS_BYTES {
            return Err(JobsError::Invalid(format!(
                "args are {size} bytes; the limit is {MAX_ARGS_BYTES}"
            )));
        }
        check_key("unique key", &draft.unique_key)?;
        check_key("ordering key", &draft.ordering_key)?;

        let now = self.clock.now();
        let run_at = match draft.when {
            When::Now => now,
            When::At(at) => at,
            When::After(delay) => {
                let delay = jiff::SignedDuration::try_from(delay)
                    .map_err(|_| JobsError::Invalid("delay is too long".to_owned()))?;
                Timestamp::from_jiff(
                    now.as_jiff()
                        .checked_add(delay)
                        .map_err(|_| JobsError::Invalid("delay is too long".to_owned()))?,
                )
            }
        };

        let ordering_seq = match &draft.ordering_key {
            Some(key) => Some(next_ordering_seq(tx, key).await?),
            None => None,
        };

        let id = JobId::new();
        let attempts = if draft.unique_key.is_some() {
            DEDUPE_ATTEMPTS
        } else {
            1
        };
        for _ in 0..attempts {
            let inserted = sqlx::query_scalar!(
                "INSERT INTO jobs.job (id, queue, kind, args, state, priority, attempt, \
                   max_attempts, run_at, unique_key, ordering_key, ordering_seq, schedule_name, \
                   actor, correlation_id, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, 'available', $5, 0, $6, $7, $8, $9, $10, $11, $12, $13, $14, $14) \
                 ON CONFLICT (unique_key) WHERE unique_key IS NOT NULL \
                   AND state IN ('available', 'retryable', 'running') DO NOTHING \
                 RETURNING id",
                id.as_uuid(),
                queue,
                draft.kind,
                args,
                i16::from(priority),
                i64::from(max_attempts),
                run_at,
                draft.unique_key,
                draft.ordering_key,
                ordering_seq,
                draft.schedule_name,
                actor,
                correlation_id.as_uuid(),
                now,
            )
            .fetch_optional(&mut **tx)
            .await
            .map_err(DbError::from_sqlx)?;
            if inserted.is_some() {
                self.notifier.notify_after_commit(tx, &queue);
                return Ok(Enqueued::New(id));
            }
            let existing = sqlx::query_scalar!(
                "SELECT id FROM jobs.job WHERE unique_key = $1 \
                 AND state IN ('available', 'retryable', 'running')",
                draft.unique_key,
            )
            .fetch_optional(&mut **tx)
            .await
            .map_err(DbError::from_sqlx)?;
            if let Some(existing) = existing {
                return Ok(Enqueued::Existing(JobId::from_uuid(existing)));
            }
            // The other job finished between the conflicting insert and the select: try again.
        }
        Err(JobsError::Contended)
    }
}

/// Takes the key's transaction lock and returns the next position of its line: one more than the
/// highest position of any row with that key, final or not, so purging old rows never lets a new
/// job overtake a pending one.
async fn next_ordering_seq(tx: &mut Tx, key: &str) -> Result<i64, JobsError> {
    // The position read below must see every enqueuer that held the lock before us, which only a
    // fresh snapshot after the lock gives: READ COMMITTED takes one per statement, the stricter
    // levels keep the transaction's first snapshot.
    let level: String = sqlx::query_scalar("SELECT current_setting('transaction_isolation')")
        .fetch_one(&mut **tx)
        .await
        .map_err(DbError::from_sqlx)?;
    if level != "read committed" {
        return Err(JobsError::Invalid(
            "a job with an ordering key must be enqueued in a READ COMMITTED transaction"
                .to_owned(),
        ));
    }
    // Its own statement, so the read below takes its snapshot after any enqueuer that held the
    // lock has committed. Not a checked query: the SQL lint bans advisory locks there.
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
        .bind(JOBS_ORDERING_NAMESPACE)
        .bind(key)
        .execute(&mut **tx)
        .await
        .map_err(DbError::from_sqlx)?;
    let max: Option<i64> = sqlx::query_scalar!(
        "SELECT max(ordering_seq) FROM jobs.job WHERE ordering_key = $1",
        key,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(DbError::from_sqlx)?;
    Ok(max.unwrap_or(0) + 1)
}
