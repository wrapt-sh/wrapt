//! Retention of the consumer dedupe ledgers (`<schema>.processed_event`), performance plan PF-25.
//!
//! A dedupe row is what stops a redelivered event from repeating a committed effect (ADR-0006,
//! [`crate::dedupe`]). It may therefore go only when its event can no longer be delivered, that
//! is, when the event is confirmed removed from the replayable feed. [`purgeable_before`] tells
//! the bound; [`purge_processed_events`] and the `events.processed_event.purge` job delete only
//! below it, never by the age of a row alone. `events.activity` is not touched (ADR-0006: it is
//! the permanent change history).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, Schema, Tx};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;
use crate::error::EventsError;

/// The job kind and the schedule's name.
pub const KIND: &str = "events.processed_event.purge";
/// The queue the job runs on.
pub const QUEUE: &str = "maintenance";
/// Rows deleted per statement.
pub const BATCH: i64 = 5_000;

/// What one purge did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgeReport {
    /// The bound used, or `None` when nothing may be purged.
    pub before: Option<Timestamp>,
    /// Rows deleted over every schema.
    pub deleted: u64,
    /// Schemas whose purge failed.
    pub failed: Vec<String>,
}

// The partition bounds are read as text (`FOR VALUES FROM ('2026-10-26 00:00:00+00') TO (...)`)
// with the session time zone UTC. A non-default partition without a `FROM (` bound is "unknown".
// The margin (one day) covers clock steps: `processed_at` is the database clock at handling time
// and `occurred_at` its clock at emit time.
const BOUND_SQL: &str = r"
WITH parts AS (
    SELECT pg_get_expr(c.relpartbound, c.oid) AS b
    FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
    WHERE i.inhparent = 'events.outbox'::regclass)
SELECT count(*) FILTER (WHERE b <> 'DEFAULT' AND b !~ 'FROM \(''') AS unknown,
       least(
         min((regexp_match(b, 'FROM \(''([^'']+)''\)'))[1]::timestamptz) FILTER (WHERE b <> 'DEFAULT'),
         (SELECT min(occurred_at) FROM events.outbox_default),
         $1::timestamptz) - interval '1 day' AS bound
FROM parts";

/// The bound below which an event is confirmed removed from the replayable feed, or `None` when
/// that cannot be told (a partition bound this code does not understand).
///
/// An event leaves the feed only when its outbox row is deleted: by dropping a weekly partition
/// or by deleting old consumed rows of the default partition (`crate::maintenance`). Both are
/// done only for rows at or below the lowest consumer cursor, and a partition holding an
/// unpublished or unconsumed row is kept whole, so whatever a lagging consumer can still be
/// delivered, or a cursor reset can replay, is still in the outbox. Therefore every event that is
/// not in the outbox occurred before
///
/// `least(start of the oldest partition, oldest row of the default partition, now)`
///
/// (a partition's start is never later than any of its rows; the default partition has no range
/// and is read by its rows). That value minus one day of margin is the bound.
///
/// A dedupe row is keyed by `(consumer, event_id)` and stores only `processed_at`, the time the
/// consumer handled the event. An event cannot be handled before it occurred, so
/// `processed_at >= occurred_at` of its event, and a row with `processed_at < bound` belongs to
/// an event that occurred before the bound: it is out of the feed and can never be delivered
/// again. A row at or after the bound stays, whether or not its event is still there. A retained
/// event older than the usual 35 days (a lagging consumer keeps its partition) keeps its row,
/// because the oldest retained partition lowers the bound.
///
/// # Errors
/// A database error.
pub async fn purgeable_before(db: &Db, cx: &Ctx) -> Result<Option<Timestamp>, EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    sqlx::query("SET LOCAL TimeZone = 'UTC'")
        .execute(&mut *tx)
        .await?;
    let (unknown, bound): (i64, Option<Timestamp>) = sqlx::query_as(BOUND_SQL)
        .bind(cx.now())
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(if unknown > 0 { None } else { bound })
}

/// One batch of the purge of `schema` for `processed_at < $1` and `consumer = ANY($2)`; the inner
/// select is what `processed_event_at_idx` serves.
///
/// `$2` is the names of the registered feed consumers (`events.consumer`). Only their rows are
/// receipts of outbox events. Other rows in a ledger are synthetic markers a module keeps for its
/// own idempotency (Threads: `sandbox.state`, `threads.provisioned`, `threads.contain`, the sweep
/// consumers), keyed by a hash of a string, never by an event id; they are not ledger entries of
/// the feed, so purging them could repeat an effect and they stay under their owner's lifecycle.
#[must_use]
pub fn purge_batch_sql(schema: &Schema) -> String {
    let s = schema.name();
    format!(
        "DELETE FROM {s}.processed_event WHERE (consumer, event_id) IN ( \
             SELECT consumer, event_id FROM {s}.processed_event \
             WHERE processed_at < $1 AND consumer = ANY($2) ORDER BY processed_at LIMIT {BATCH})"
    )
}

/// The schemas with a `processed_event` table that has a `processed_at` column, from the
/// catalog, whose own role may delete from it. `audit.processed_event` is append-only (its role
/// cannot delete), so it is left out.
async fn ledger_schemas(db: &Db, cx: &Ctx) -> Result<Vec<Schema>, EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let names: Vec<(String, i64)> = sqlx::query_as(
        "SELECT n.nspname::text, c.oid::int8 FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attname = 'processed_at' \
              AND NOT a.attisdropped \
         WHERE c.relname = 'processed_event' AND c.relkind IN ('r', 'p') \
           AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut schemas = Vec::new();
    for (name, oid) in names {
        let Ok(schema) = Schema::parse(&name) else {
            continue;
        };
        let may: bool = sqlx::query_scalar(
            "SELECT to_regrole($1) IS NOT NULL AND CASE WHEN to_regrole($1) IS NULL THEN false \
             ELSE has_table_privilege($1, $2::oid, 'DELETE') END",
        )
        .bind(schema.role())
        .bind(oid)
        .fetch_one(&mut *tx)
        .await?;
        if may {
            schemas.push(schema);
        }
    }
    tx.rollback().await?;
    Ok(schemas)
}

/// The names of the registered feed consumers, read in the events schema because a module's own
/// role cannot read `events.consumer`.
async fn feed_consumers(db: &Db, cx: &Ctx) -> Result<Vec<String>, EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let names = sqlx::query_scalar("SELECT name FROM events.consumer ORDER BY name")
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(names)
}

/// Deletes, in each schema's own transaction and role, the dedupe rows of feed consumers whose events are out of
/// the feed ([`purgeable_before`]), in batches of [`BATCH`]. Safe to repeat. A schema that fails
/// is listed in [`PurgeReport::failed`] and does not stop the others.
///
/// # Errors
/// A database error while finding the bound or the schemas.
pub async fn purge_processed_events(db: &Db, cx: &Ctx) -> Result<PurgeReport, EventsError> {
    let mut report = PurgeReport::default();
    let Some(before) = purgeable_before(db, cx).await? else {
        tracing::warn!("processed_event purge skipped: the retained outbox range is unknown");
        return Ok(report);
    };
    report.before = Some(before);
    let consumers = feed_consumers(db, cx).await?;
    for schema in ledger_schemas(db, cx).await? {
        let name = schema.name().to_owned();
        match purge_schema(db, cx, schema, before, &consumers).await {
            Ok(n) => report.deleted += n,
            Err(e) => {
                tracing::error!(schema = %name, error = %e, "processed_event purge failed");
                report.failed.push(name);
            }
        }
    }
    Ok(report)
}

async fn purge_schema(
    db: &Db,
    cx: &Ctx,
    schema: Schema,
    before: Timestamp,
    consumers: &[String],
) -> Result<u64, String> {
    let sql = purge_batch_sql(&schema);
    let mut total = 0;
    loop {
        let mut tx = Tx::begin(db, schema.clone(), cx)
            .await
            .map_err(|e| e.to_string())?;
        let n = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(before)
            .bind(consumers)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?
            .rows_affected();
        tx.commit().await.map_err(|e| e.to_string())?;
        total += n;
        if i64::try_from(n).unwrap_or(i64::MAX) < BATCH {
            return Ok(total);
        }
    }
}

struct Purge;

impl JobHandler for Purge {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let report = purge_processed_events(cx.db(), cx.cx())
                .await
                .map_err(|_| JobError::retryable("could not purge the dedupe ledgers"))?;
            tracing::info!(
                deleted = report.deleted,
                failed = report.failed.len(),
                "processed_event purged"
            );
            if report.failed.is_empty() {
                Ok(())
            } else {
                Err(JobError::retryable("a dedupe ledger could not be purged"))
            }
        })
    }
}

/// The kind and its handler, for `Jobs::builder().job_kind(..)`.
#[must_use]
pub fn processed_event_purge_job() -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Purge),
    )
}

/// Daily at 02:41 UTC (after `events.partitions` at 02:07), once after a missed fire, never
/// overlapping.
#[must_use]
pub fn processed_event_purge_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "41 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
