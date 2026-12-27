//! Retention of the Threads bookkeeping tables (retention plan D1, D2): the job kind
//! `threads.retention_logs`.
//!
//! | table | key | horizon | counted from | what stays |
//! |---|---|---|---|---|
//! | `pool_lease` | `threads_pool_lease_days` | 180 | `released_at` | active and releasing leases |
//! | `processed_event` | `threads_processed_event_days` | 180 | `processed_at` | every feed consumer's receipt (the events purger owns those, against the replay bound) |
//! | `pool_credential` | `threads_pool_credential_days` | 30 | the earlier of `revoked_at` and the bucket's `removed_at` | the ciphertext of every live seat |
//!
//! * A released lease is history: nothing reads it (the readers ask for `state = 'active'` or
//!   `'releasing'`), nothing references it, and the fence counter lives in `capacity_quota`. Its
//!   own foreign key to a thread never blocks the delete (the lease is the child).
//! * A marker is a `processed_event` row under one of the synthetic consumers Threads dedupes
//!   its own work with (`sandbox.state` per state report, `threads.provisioned` per generation,
//!   `threads.contain` per window, the sweep notices `threads.waiting` and `threads.ttl`); the
//!   list is spelled out because the Threads role cannot read `events.consumer`, and a consumer
//!   not on it (a feed receipt, or a marker a later change adds) stays. They only stop a retry
//!   of the same report or sweep, which lands within minutes; `threads.contain` is re-claimable
//!   after five minutes anyway. Feed receipts are what [`wrapt_events::retention`] purges against
//!   the replay bound, and they are never touched here.
//! * A removed seat sets only `capacity_bucket.removed_at`; nothing in the module sets
//!   `pool_credential.revoked_at` today. The rule counts from the earlier of the two, so either
//!   mark starts the 30 days. After them the sealed ciphertext is replaced by an empty value
//!   (the column is `NOT NULL`) and the row stays: released leases still point at it. The nonce
//!   and the fingerprint are not secret and stay. A blank row is skipped on the next run, and
//!   every reader that opens a ciphertext already asks for a live credential on a live bucket
//!   (`revoked_at IS NULL`, a lease that cannot exist once the bucket is removed); the move's
//!   key probe skips blank rows.
//!
//! The job reads no purge fence and no plugin gate: a disabled or purging plugin still sheds its
//! bookkeeping.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::AssertSqlSafe;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::retention::{BATCH, MAX_BATCHES, Purged, RetentionError, Rule};
use wrapt_db::{Db, DbError, RetryPolicy, Tx, retry_tx};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;

/// The job kind and the schedule's name.
pub const KIND: &str = "threads.retention_logs";
const QUEUE: &str = "maintenance";

const POOL_LEASE: Rule =
    Rule::new(SCHEMA, "pool_lease", "released_at").only_where("state = 'released'");
/// The consumers Threads writes markers under (`sandbox/state.rs`, `contain.rs`, `sweeps.rs`).
/// Anything else in the ledger is a feed receipt or unknown, and stays.
const MARKERS: Rule = Rule::new(SCHEMA, "processed_event", "processed_at").only_where(
    "consumer IN ('sandbox.state', 'threads.provisioned', 'threads.contain', \
                  'threads.waiting', 'threads.ttl')",
);

/// One batch of the blanking: the oldest due credentials, skipping locked rows. `$1` is the
/// cutoff and `$2` the batch. A row is due when it still holds a ciphertext and either it was
/// revoked or its bucket was removed before the cutoff.
const BLANK_SQL: &str = "UPDATE threads.pool_credential SET ciphertext = ''::bytea \
     WHERE id IN ( \
       SELECT c.id FROM threads.pool_credential c \
       LEFT JOIN threads.capacity_bucket b ON b.id = c.bucket_id \
       WHERE octet_length(c.ciphertext) > 0 \
         AND least(c.revoked_at, b.removed_at) < $1 \
       ORDER BY least(c.revoked_at, b.removed_at) LIMIT $2 \
       FOR UPDATE OF c SKIP LOCKED)";

/// What one run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// Released `threads.pool_lease` rows deleted.
    pub pool_lease: Purged,
    /// Non-feed `threads.processed_event` markers deleted.
    pub processed_event: Purged,
    /// Sealed credentials of removed or revoked seats that were blanked.
    pub pool_credential_blanked: u64,
}

/// Deletes the bookkeeping rows past their horizons and blanks the ciphertext of dead seats. A
/// horizon of 0 keeps a table.
///
/// # Errors
/// A database error. Batches already committed stay.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    Ok(Report {
        pool_lease: POOL_LEASE
            .purge(db, cx, config.threads_pool_lease_days, None)
            .await?,
        processed_event: MARKERS
            .purge(db, cx, config.threads_processed_event_days, None)
            .await?,
        pool_credential_blanked: blank_credentials(db, cx, config.threads_pool_credential_days)
            .await?,
    })
}

/// Blanks the ciphertext of credentials dead for `days`, in batches of [`BATCH`], each in its
/// own transaction as the Threads role.
async fn blank_credentials(db: &Db, cx: &Ctx, days: u32) -> Result<u64, RetentionError> {
    let Some(before) = Rule::cutoff(cx.now(), days)? else {
        return Ok(0);
    };
    let full = u64::try_from(BATCH).unwrap_or(u64::MAX);
    let mut total = 0;
    for _ in 0..MAX_BATCHES {
        let done = retry_tx(
            db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            |tx: &mut Tx| -> BoxFuture<'_, Result<u64, RetentionError>> {
                Box::pin(blank_batch(tx, before))
            },
        )
        .await?;
        total += done;
        if done < full {
            break;
        }
    }
    Ok(total)
}

async fn blank_batch(tx: &mut Tx, before: Timestamp) -> Result<u64, RetentionError> {
    let done = sqlx::query(AssertSqlSafe(BLANK_SQL.to_owned()))
        .bind(before)
        .bind(BATCH)
        .execute(&mut **tx)
        .await
        .map_err(DbError::from)?;
    Ok(done.rows_affected())
}

struct RetentionLogs {
    config: RetentionConfig,
}

impl JobHandler for RetentionLogs {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let report = purge_logs(cx.db(), cx.cx(), &self.config)
                .await
                .map_err(|_| {
                    JobError::retryable("could not delete old bookkeeping rows of Threads")
                })?;
            tracing::info!(
                pool_lease = report.pool_lease.deleted,
                processed_event = report.processed_event.deleted,
                pool_credential_blanked = report.pool_credential_blanked,
                "cleaned old bookkeeping rows of Threads"
            );
            Ok(())
        })
    }
}

/// The `threads.retention_logs` kind and its handler.
#[must_use]
pub fn retention_job(config: RetentionConfig) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(RetentionLogs { config }),
    )
}

/// Daily at 02:31 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "31 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
