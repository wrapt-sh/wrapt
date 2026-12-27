//! The `events.partitions` maintenance job (plan D14): creates the weekly outbox partitions and
//! the monthly audit partitions ahead of time and drops outbox partitions past retention.
//!
//! Only the owner of a partitioned table may create or drop its partitions, so the job takes a
//! separate pool whose login role can `SET ROLE harness_migrator` (the Compose superuser in
//! development, the migration credentials in production). Every statement runs in its own
//! transaction with `SET LOCAL ROLE harness_migrator` and `SET LOCAL lock_timeout = '5s'`.
//!
//! Rules (ADR-0006):
//! - a range is created only when it starts **strictly after** the newest row of the default
//!   partition, because PostgreSQL refuses a partition whose range already has rows in the
//!   default (the range is skipped, not an error);
//! - outbox retention keeps five weekly partitions, this week's and the four before it: with
//!   `cutoff = this Monday - 28 days` a partition whose range **starts** before `cutoff` is
//!   dropped, unless it still holds a row with `feed_seq is null` or above the lowest cursor in
//!   `events.consumer`; such a partition is kept and logged at `error`. Rows in the default
//!   partition older than `cutoff` are deleted under the same guard;
//! - **no audit partition is ever dropped** here: the S3 export that makes it safe does not
//!   exist yet (ADR-0018 follow-up).
//!
//! Existing partitions are found in the catalog (`pg_inherits`) and their range start is parsed
//! from the bound expression, read with the session time zone set to UTC, so the job does not
//! depend on a partition's name.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_core::future::BoxFuture;
use jiff::Span;
use regex::Regex;
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};
use wrapt_core::time::Date;
use wrapt_db::{ProcessKind, begin_bounded};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::partitions::{PartitionError, monthly_audit, weekly_outbox};
use crate::registry::Events;

/// The job kind and the schedule's name.
pub const KIND: &str = "events.partitions";
/// The queue the job runs on.
pub const QUEUE: &str = "maintenance";

const OUTBOX: &str = "events.outbox";
const OUTBOX_DEFAULT: &str = "events.outbox_default";
const AUDIT_TABLES: [(&str, &str); 2] = [
    ("audit.entry", "audit.entry_default"),
    ("audit.agent_call", "audit.agent_call_default"),
];
const DELETE_BATCH: i64 = 5_000;
/// The parent index of `events.outbox (causation_id)`, built `ONLY` on the parent by a migration.
const CAUSATION_PARENT_INDEX: &str = "events.outbox_causation_id_idx";

/// What the job creates and keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartitionsConfig {
    /// Weekly outbox partitions created ahead of this week's (2).
    pub weeks_ahead: u32,
    /// Monthly audit partitions created ahead of this month's (2).
    pub months_ahead: u32,
    /// Weekly outbox partitions kept before this week's (4): the cutoff is this Monday minus this
    /// many weeks.
    pub retention_weeks: u32,
}

impl Default for PartitionsConfig {
    fn default() -> Self {
        Self {
            weeks_ahead: 2,
            months_ahead: 2,
            retention_weeks: 4,
        }
    }
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartitionsReport {
    /// Partitions created, qualified (`events.outbox_p20261019`).
    pub created: Vec<String>,
    /// Consumer rows in `events.consumer` whose name is not registered (a removed or renamed
    /// consumer). They do not count towards retention; remove them or reset them by hand.
    pub unregistered_consumers: Vec<String>,
    /// Ranges not created because the default partition holds rows at or after their start.
    pub skipped: Vec<String>,
    /// Outbox partitions dropped.
    pub dropped: Vec<String>,
    /// Old outbox partitions kept because they hold unpublished or unconsumed rows.
    pub kept_unconsumed: Vec<String>,
    /// Rows deleted from the default outbox partition.
    pub default_rows_deleted: u64,
    /// Old rows left in the default outbox partition because they are unpublished or unconsumed.
    pub default_rows_kept: u64,
    /// Registered consumers whose gate was closed: they did not count towards the retention floor.
    pub held_consumers: Vec<String>,
    /// Consumers whose `events.consumer_gap` row was written or widened by this run: retention
    /// trimmed events past their cursor.
    pub gaps_recorded: Vec<String>,
    /// Outbox partitions that got their causation index (and the attach to the parent's) in this
    /// run, qualified.
    pub indexed: Vec<String>,
    /// Existing partitions without storage options that got the autovacuum profile in this run,
    /// qualified (partitions created bare by an older version of this job).
    pub tuned: Vec<String>,
}

/// Why the job failed.
#[derive(Debug, thiserror::Error)]
pub enum PartitionsError {
    /// The DDL pool's login role is not allowed to `SET ROLE harness_migrator`.
    #[error(
        "the DDL pool's login role cannot SET ROLE harness_migrator; partition maintenance \
         needs a pool whose role is a member of harness_migrator"
    )]
    NotMigrator,
    /// A date is outside what a partition range can hold.
    #[error("partition range: {0}")]
    Range(#[from] PartitionError),
    /// A statement failed.
    #[error("partition maintenance statement failed: {0}")]
    Database(#[from] sqlx::Error),
}

impl PartitionsError {
    fn into_job_error(self) -> JobError {
        match self {
            Self::NotMigrator => JobError::permanent("ddl_role", self.to_string()),
            Self::Range(e) => JobError::permanent("partition_range", e.to_string()),
            Self::Database(e) => {
                let code = e
                    .as_database_error()
                    .and_then(|d| d.code().map(|c| c.to_string()))
                    .unwrap_or_else(|| "none".to_owned());
                JobError::retryable(format!("a partition statement failed (sqlstate {code})"))
            }
        }
    }
}

struct Partitions {
    ddl: PgPool,
    config: PartitionsConfig,
    consumers: Option<Vec<String>>,
    /// When set, the consumers that count are read from the gate at every run.
    events: Option<Events>,
}

impl JobHandler for Partitions {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let today = cx
                .cx()
                .now()
                .as_jiff()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date();
            let today = Date::from_jiff(today)
                .map_err(|_| JobError::permanent("clock", "the clock is out of range"))?;
            let report = match &self.events {
                Some(events) => {
                    let (counting, gated) = events.consumer_partition();
                    maintain_for_gated(&self.ddl, &self.config, today, &counting, &gated).await
                }
                None => {
                    maintain_for(&self.ddl, &self.config, today, self.consumers.as_deref()).await
                }
            }
            .map_err(PartitionsError::into_job_error)?;
            tracing::info!(
                created = report.created.len(),
                skipped = report.skipped.len(),
                dropped = report.dropped.len(),
                kept_unconsumed = report.kept_unconsumed.len(),
                default_rows_deleted = report.default_rows_deleted,
                held_consumers = report.held_consumers.len(),
                gaps_recorded = report.gaps_recorded.len(),
                indexed = report.indexed.len(),
                "events partitions maintained"
            );
            Ok(())
        })
    }
}

/// The `events.partitions` kind and its handler, for `Jobs::builder().job_kind(..)`. `ddl` is a
/// pool whose login role can `SET ROLE harness_migrator`.
#[must_use]
pub fn partitions_job(ddl: PgPool, config: PartitionsConfig) -> (JobSpec, Arc<dyn JobHandler>) {
    partitions_job_with(ddl, config, None, None)
}

/// Like [`partitions_job`], but only the cursors of `consumers` (the registered consumer names)
/// hold retention back; a row of any other name is logged and ignored (ADR-0006 "Retention").
#[must_use]
pub fn partitions_job_for(
    ddl: PgPool,
    config: PartitionsConfig,
    consumers: Vec<String>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    partitions_job_with(ddl, config, Some(consumers), None)
}

/// Like [`partitions_job_for`], but the consumers that hold retention back are decided at every
/// run: the registered consumers whose gate is open ([`Events::retaining_consumer_names`]). A
/// consumer of a plugin that is not enabled does not hold the outbox (ADR-0006 "Retention", D8).
#[must_use]
pub fn partitions_job_for_events(
    ddl: PgPool,
    config: PartitionsConfig,
    events: Events,
) -> (JobSpec, Arc<dyn JobHandler>) {
    partitions_job_with(ddl, config, None, Some(events))
}

fn partitions_job_with(
    ddl: PgPool,
    config: PartitionsConfig,
    consumers: Option<Vec<String>>,
    events: Option<Events>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(5 * 60),
            critical: true,
        },
        Arc::new(Partitions {
            ddl,
            config,
            consumers,
            events,
        }),
    )
}

/// The daily schedule: 02:07 UTC, run once after a missed fire, never overlapping.
#[must_use]
pub fn partitions_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "7 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Runs one maintenance pass for `today` (a UTC date) and reports what it did. The job calls
/// this; tests may too.
///
/// # Errors
/// [`PartitionsError::NotMigrator`] when the pool cannot `SET ROLE harness_migrator`, or a
/// database error.
pub async fn maintain(
    ddl: &PgPool,
    config: &PartitionsConfig,
    today: Date,
) -> Result<PartitionsReport, PartitionsError> {
    maintain_for(ddl, config, today, None).await
}

/// Like [`maintain`], with `consumers` the registered consumer names: the retention floor is the
/// lowest cursor among them only, and the names of other rows are listed in the report. `None`
/// counts every row.
///
/// # Errors
/// As [`maintain`].
pub async fn maintain_for(
    ddl: &PgPool,
    config: &PartitionsConfig,
    today: Date,
    consumers: Option<&[String]>,
) -> Result<PartitionsReport, PartitionsError> {
    maintain_with(ddl, config, today, consumers, &[]).await
}

/// Like [`maintain_for`] for a deployment with a consumer gate (D8): `counting` are the consumers
/// that hold retention back (the registered ones whose gate is open) and `gated` are the
/// registered consumers whose gate is closed. Events the run deletes past the cursor of a gated
/// consumer are recorded in `events.consumer_gap`, in the deleting transaction.
///
/// # Errors
/// As [`maintain`].
pub async fn maintain_for_gated(
    ddl: &PgPool,
    config: &PartitionsConfig,
    today: Date,
    counting: &[String],
    gated: &[String],
) -> Result<PartitionsReport, PartitionsError> {
    maintain_with(ddl, config, today, Some(counting), gated).await
}

async fn maintain_with(
    ddl: &PgPool,
    config: &PartitionsConfig,
    today: Date,
    consumers: Option<&[String]>,
    gated: &[String],
) -> Result<PartitionsReport, PartitionsError> {
    let mut report = PartitionsReport {
        held_consumers: gated.to_vec(),
        ..PartitionsReport::default()
    };
    // Fails first, and clearly, when the pool has the wrong role.
    begin(ddl).await?.rollback().await?;

    let monday = add(
        today,
        Span::new().days(i64::from(today.as_jiff().weekday().to_monday_zero_offset())),
        true,
    )?;
    let cutoff = add(
        monday,
        Span::new().weeks(i64::from(config.retention_weeks)),
        true,
    )?;

    retain_outbox(ddl, cutoff, consumers, gated, &mut report).await?;
    create_outbox(ddl, monday, config, &mut report).await?;
    create_audit(ddl, today, config, &mut report).await?;
    // Last, so a failure here never keeps the steps above from running.
    index_outbox_partitions(ddl, &mut report).await?;
    tune_existing_partitions(ddl, &mut report).await?;
    Ok(report)
}

/// `d + span` (or `d - span`).
fn add(d: Date, span: Span, subtract: bool) -> Result<Date, PartitionError> {
    let span = if subtract { span.negate() } else { span };
    d.as_jiff()
        .checked_add(span)
        .ok()
        .and_then(|d| Date::from_jiff(d).ok())
        .ok_or(PartitionError::OutOfRange(d))
}

/// A transaction acting as `harness_migrator`, with a lock timeout and UTC for bound expressions.
async fn begin(ddl: &PgPool) -> Result<Transaction<'static, Postgres>, PartitionsError> {
    // A job: the worker's statement timeout (60 s, ADR-0003).
    let mut tx = begin_bounded(ddl, ProcessKind::Worker.default_statement_timeout()).await?;
    if let Err(e) = sqlx::query("SET LOCAL ROLE harness_migrator")
        .execute(&mut *tx)
        .await
    {
        // 42501: insufficient_privilege (not a member of the role).
        return Err(
            if e.as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref()
                == Some("42501")
            {
                PartitionsError::NotMigrator
            } else {
                e.into()
            },
        );
    }
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL TimeZone = 'UTC'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// A partition of a parent table.
struct Existing {
    /// The quoted, schema-qualified name.
    name: String,
    /// The first day of its range; `None` for the default partition and for bounds this job does
    /// not understand.
    start: Option<Date>,
}

#[allow(clippy::expect_used)] // the pattern is a literal
static BOUND_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^FOR VALUES FROM \('(\d{4}-\d{2}-\d{2}) 00:00:00\+00'\) TO ")
        .expect("the bound pattern is valid")
});

async fn partitions_of(ddl: &PgPool, parent: &str) -> Result<Vec<Existing>, PartitionsError> {
    let mut tx = begin(ddl).await?;
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname), \
                pg_get_expr(c.relpartbound, c.oid) \
         FROM pg_inherits i \
         JOIN pg_class c ON c.oid = i.inhrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE i.inhparent = $1::text::regclass ORDER BY 1",
    )
    .bind(parent)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .map(|(name, bound)| Existing {
            start: bound
                .and_then(|b| BOUND_START.captures(&b).map(|c| c[1].to_owned()))
                .and_then(|s| s.parse().ok()),
            name,
        })
        .collect())
}

fn timestamp_literal(d: Date) -> String {
    format!("{d} 00:00:00+00")
}

/// Drops outbox partitions that start before `cutoff` and deletes old default rows, under the
/// guard of unpublished and unconsumed rows.
async fn retain_outbox(
    ddl: &PgPool,
    cutoff: Date,
    consumers: Option<&[String]>,
    gated: &[String],
    report: &mut PartitionsReport,
) -> Result<(), PartitionsError> {
    if let Some(names) = consumers {
        // A gated consumer is registered too: only rows of neither list are unregistered.
        let registered: Vec<String> = names.iter().chain(gated).cloned().collect();
        let mut tx = begin(ddl).await?;
        let stale: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM events.consumer WHERE name <> ALL($1) ORDER BY name",
        )
        .bind(&registered)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        if !stale.is_empty() {
            tracing::warn!(
                consumers = ?stale,
                "events.consumer rows of unregistered consumers are ignored by outbox retention"
            );
        }
        report.unregistered_consumers = stale;
    }
    for p in partitions_of(ddl, OUTBOX).await? {
        let Some(start) = p.start else { continue };
        if start >= cutoff {
            continue;
        }
        let mut tx = begin(ddl).await?;
        sqlx::query(AssertSqlSafe(format!(
            "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
            p.name
        )))
        .execute(&mut *tx)
        .await?;
        let floor = lowest_cursor(&mut tx, consumers).await?;
        let blocked: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM {} WHERE feed_seq IS NULL OR feed_seq > $1)",
            p.name
        )))
        .bind(floor)
        .fetch_one(&mut *tx)
        .await?;
        if blocked {
            tx.rollback().await?;
            tracing::error!(
                partition = %p.name,
                "an outbox partition past retention holds unpublished or unconsumed events and is kept"
            );
            report.kept_unconsumed.push(p.name);
        } else {
            let through: Option<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT max(feed_seq) FROM {}",
                p.name
            )))
            .fetch_one(&mut *tx)
            .await?;
            record_gaps(&mut tx, gated, through, report).await?;
            sqlx::query(AssertSqlSafe(format!("DROP TABLE {}", p.name)))
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            report.dropped.push(p.name);
        }
    }

    let cutoff_ts = timestamp_literal(cutoff);
    loop {
        let mut tx = begin(ddl).await?;
        let floor = lowest_cursor(&mut tx, consumers).await?;
        let (deleted, through): (i64, Option<i64>) = sqlx::query_as(AssertSqlSafe(format!(
            "WITH old AS ( \
               SELECT ctid FROM {OUTBOX_DEFAULT} \
               WHERE occurred_at < $1::text::timestamptz \
                 AND feed_seq IS NOT NULL AND feed_seq <= $2 \
               LIMIT {DELETE_BATCH} FOR UPDATE), \
             del AS (DELETE FROM {OUTBOX_DEFAULT} d USING old WHERE d.ctid = old.ctid \
                     RETURNING d.feed_seq) \
             SELECT count(*), max(feed_seq) FROM del"
        )))
        .bind(&cutoff_ts)
        .bind(floor)
        .fetch_one(&mut *tx)
        .await?;
        record_gaps(&mut tx, gated, through, report).await?;
        tx.commit().await?;
        let deleted = u64::try_from(deleted).unwrap_or(0);
        report.default_rows_deleted += deleted;
        if i64::try_from(deleted).unwrap_or(i64::MAX) < DELETE_BATCH {
            break;
        }
    }
    prune_reported_gaps(ddl, &cutoff_ts).await?;
    let mut tx = begin(ddl).await?;
    let left: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM {OUTBOX_DEFAULT} WHERE occurred_at < $1::text::timestamptz"
    )))
    .bind(&cutoff_ts)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    if left > 0 {
        report.default_rows_kept = u64::try_from(left).unwrap_or(0);
        tracing::error!(
            rows = left,
            "old rows in the default outbox partition are unpublished or unconsumed and are kept"
        );
    }
    Ok(())
}

/// Records, in the transaction that deletes events up to `through`, the loss of every gated
/// consumer whose cursor lies below it: its `events.consumer_gap` row is created or widened and
/// marked unreported. A consumer without a cursor row has nothing to lose.
async fn record_gaps(
    tx: &mut Transaction<'static, Postgres>,
    gated: &[String],
    through: Option<i64>,
    report: &mut PartitionsReport,
) -> Result<(), sqlx::Error> {
    let Some(through) = through else {
        return Ok(());
    };
    if gated.is_empty() {
        return Ok(());
    }
    let recorded: Vec<String> = sqlx::query_scalar(
        "INSERT INTO events.consumer_gap (consumer, from_feed_seq, through_feed_seq) \
         SELECT name, last_feed_seq + 1, $2 FROM events.consumer \
         WHERE name = ANY($1) AND last_feed_seq < $2 \
         ON CONFLICT (consumer) DO UPDATE SET \
           from_feed_seq = least(events.consumer_gap.from_feed_seq, excluded.from_feed_seq), \
           through_feed_seq = greatest(events.consumer_gap.through_feed_seq, excluded.through_feed_seq), \
           recorded_at = now(), reported_at = NULL \
         RETURNING consumer",
    )
    .bind(gated)
    .bind(through)
    .fetch_all(&mut **tx)
    .await?;
    for name in recorded {
        tracing::warn!(
            consumer = %name,
            through_feed_seq = through,
            "retention trimmed events past the cursor of a consumer whose plugin is not enabled"
        );
        if !report.gaps_recorded.contains(&name) {
            report.gaps_recorded.push(name);
        }
    }
    Ok(())
}

/// Deletes gap rows that were reported before `cutoff`, except those of a consumer that is still
/// blocked: its row is the guard that keeps it blocked until an admin unblocks it.
async fn prune_reported_gaps(ddl: &PgPool, cutoff_ts: &str) -> Result<(), PartitionsError> {
    let mut tx = begin(ddl).await?;
    sqlx::query(
        "DELETE FROM events.consumer_gap WHERE reported_at IS NOT NULL \
         AND reported_at < $1::text::timestamptz \
         AND NOT EXISTS (SELECT 1 FROM events.consumer c \
                         WHERE c.name = events.consumer_gap.consumer AND c.state = 'blocked')",
    )
    .bind(cutoff_ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The lowest `last_feed_seq` of any (registered) consumer; with no consumer, only unpublished rows count.
async fn lowest_cursor(
    tx: &mut Transaction<'static, Postgres>,
    consumers: Option<&[String]>,
) -> Result<i64, sqlx::Error> {
    let lowest: Option<i64> = match consumers {
        Some(names) => {
            sqlx::query_scalar(
                "SELECT min(last_feed_seq) FROM events.consumer WHERE name = ANY($1)",
            )
            .bind(names)
            .fetch_one(&mut **tx)
            .await?
        }
        None => {
            sqlx::query_scalar("SELECT min(last_feed_seq) FROM events.consumer")
                .fetch_one(&mut **tx)
                .await?
        }
    };
    Ok(lowest.unwrap_or(i64::MAX))
}

/// An outbox partition without a valid causation index attached to the parent's.
struct Unindexed {
    /// The quoted, schema-qualified partition name.
    table: String,
    /// The quoted schema.
    schema: String,
    /// The quoted index name, `<partition>_causation_id_idx`.
    index: String,
    /// The same name, unquoted.
    raw_index: String,
}

/// Finds the outbox partitions that lack a valid causation index attached to the parent index.
/// Empty while the parent index does not exist (the migration has not run yet).
async fn unindexed_outbox_partitions(ddl: &PgPool) -> Result<Vec<Unindexed>, PartitionsError> {
    let mut tx = begin(ddl).await?;
    let parent_exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(CAUSATION_PARENT_INDEX)
        .fetch_one(&mut *tx)
        .await?;
    let rows: Vec<(String, String, String, String)> = if parent_exists {
        sqlx::query_as(
            "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname), \
                    quote_ident(n.nspname), \
                    quote_ident(c.relname || '_causation_id_idx'), \
                    c.relname || '_causation_id_idx' \
             FROM pg_inherits i \
             JOIN pg_class c ON c.oid = i.inhrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE i.inhparent = $1::text::regclass \
               AND NOT EXISTS ( \
                 SELECT 1 FROM pg_index x \
                 JOIN pg_inherits h ON h.inhrelid = x.indexrelid \
                 WHERE x.indrelid = c.oid AND x.indisvalid \
                   AND h.inhparent = $2::text::regclass) \
             ORDER BY 1",
        )
        .bind(OUTBOX)
        .bind(CAUSATION_PARENT_INDEX)
        .fetch_all(&mut *tx)
        .await?
    } else {
        Vec::new()
    };
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .map(|(table, schema, index, raw_index)| Unindexed {
            table,
            schema,
            index,
            raw_index,
        })
        .collect())
}

/// Builds the causation index of every outbox partition that lacks one (database audit P18) and
/// attaches it to the parent index, so the parent becomes valid. Weekly partitions created by this
/// job after the migration get their index from `CREATE TABLE ... PARTITION OF`; this finds the
/// ones that existed before it. Idempotent: an invalid leftover of an interrupted run is dropped
/// and rebuilt, a valid but unattached index is only attached.
async fn index_outbox_partitions(
    ddl: &PgPool,
    report: &mut PartitionsReport,
) -> Result<(), PartitionsError> {
    for p in unindexed_outbox_partitions(ddl).await? {
        build_causation_index(ddl, &p).await?;
        let mut tx = begin(ddl).await?;
        sqlx::query(AssertSqlSafe(format!(
            "ALTER INDEX {CAUSATION_PARENT_INDEX} ATTACH PARTITION {}.{}",
            p.schema, p.index
        )))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        report.indexed.push(p.table);
    }
    Ok(())
}

/// Sets the autovacuum profile (retention plan D7) on the outbox and audit partitions that have no
/// storage options at all: the ones an older version of this job created bare. A migration cannot
/// do it (it cannot loop over partitions), and a partition that already has options, perhaps set
/// by hand, is left alone. Metadata only: a brief `SHARE UPDATE EXCLUSIVE` lock per partition.
async fn tune_existing_partitions(
    ddl: &PgPool,
    report: &mut PartitionsReport,
) -> Result<(), PartitionsError> {
    let mut tx = begin(ddl).await?;
    let bare: Vec<(String, String)> = sqlx::query_as(
        "SELECT quote_ident(n.nspname) || '.' || quote_ident(c.relname), p.relname::text \
         FROM pg_inherits i \
         JOIN pg_class c ON c.oid = i.inhrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_class p ON p.oid = i.inhparent \
         WHERE i.inhparent = ANY(ARRAY['events.outbox'::regclass, 'audit.entry'::regclass, \
                                       'audit.agent_call'::regclass]) \
           AND c.relname !~ '_default$' AND c.reloptions IS NULL \
         ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    for (table, parent) in bare {
        let fillfactor = if parent == "outbox" { 80 } else { 90 };
        let mut tx = begin(ddl).await?;
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {table} SET ({})",
            crate::partitions::storage_options(fillfactor)
        )))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        report.tuned.push(table);
    }
    Ok(())
}

/// `CREATE INDEX CONCURRENTLY` cannot run in a transaction, so it runs on a connection of its own
/// with `SET ROLE harness_migrator` at session level. That connection is detached from the pool
/// and closed whatever happens (also when the job is cancelled mid-statement), so the role and the
/// lock timeout never reach another user of the pool.
async fn build_causation_index(ddl: &PgPool, p: &Unindexed) -> Result<(), PartitionsError> {
    let mut conn = ddl.acquire().await?.detach();
    let result = build_causation_index_on(&mut conn, p).await;
    let _ = sqlx::Connection::close(conn).await;
    result
}

async fn build_causation_index_on(
    conn: &mut sqlx::PgConnection,
    p: &Unindexed,
) -> Result<(), PartitionsError> {
    if let Err(e) = sqlx::query("SET ROLE harness_migrator")
        .execute(&mut *conn)
        .await
    {
        return Err(
            if e.as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref()
                == Some("42501")
            {
                PartitionsError::NotMigrator
            } else {
                e.into()
            },
        );
    }
    sqlx::query("SET lock_timeout = '5s'")
        .execute(&mut *conn)
        .await?;
    let existing: Option<bool> = sqlx::query_scalar(
        "SELECT x.indisvalid FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid \
         WHERE x.indrelid = $1::text::regclass AND c.relname = $2",
    )
    .bind(&p.table)
    .bind(&p.raw_index)
    .fetch_optional(&mut *conn)
    .await?;
    if existing == Some(false) {
        sqlx::query(AssertSqlSafe(format!(
            "DROP INDEX CONCURRENTLY IF EXISTS {}.{}",
            p.schema, p.index
        )))
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(AssertSqlSafe(format!(
        "CREATE INDEX CONCURRENTLY IF NOT EXISTS {} ON {} (causation_id) \
         WHERE causation_id IS NOT NULL",
        p.index, p.table
    )))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Creates `ddl` unless the default partition `default_table` holds a row at or after `from`.
async fn create_if_clear(
    ddl: &PgPool,
    default_table: &str,
    from: Date,
    name: &str,
    sql: &str,
    report: &mut PartitionsReport,
) -> Result<(), PartitionsError> {
    let mut tx = begin(ddl).await?;
    let clear: bool = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT $1::text::timestamptz > \
           coalesce((SELECT max(occurred_at) FROM {default_table}), '-infinity'::timestamptz)"
    )))
    .bind(timestamp_literal(from))
    .fetch_one(&mut *tx)
    .await?;
    if !clear {
        tx.rollback().await?;
        report.skipped.push(name.to_owned());
        return Ok(());
    }
    sqlx::query(AssertSqlSafe(sql.to_owned()))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    report.created.push(name.to_owned());
    Ok(())
}

async fn create_outbox(
    ddl: &PgPool,
    monday: Date,
    config: &PartitionsConfig,
    report: &mut PartitionsReport,
) -> Result<(), PartitionsError> {
    let have: BTreeSet<Date> = partitions_of(ddl, OUTBOX)
        .await?
        .into_iter()
        .filter_map(|p| p.start)
        .collect();
    for k in 0..=i64::from(config.weeks_ahead) {
        let week = add(monday, Span::new().weeks(k), false)?;
        if have.contains(&week) {
            continue;
        }
        let stmt = weekly_outbox(week)?;
        create_if_clear(ddl, OUTBOX_DEFAULT, week, &stmt.name, &stmt.sql, report).await?;
    }
    Ok(())
}

async fn create_audit(
    ddl: &PgPool,
    today: Date,
    config: &PartitionsConfig,
    report: &mut PartitionsReport,
) -> Result<(), PartitionsError> {
    let this_month = Date::from_jiff(today.as_jiff().first_of_month())
        .map_err(|_| PartitionError::OutOfRange(today))?;
    for (index, (parent, default_table)) in AUDIT_TABLES.into_iter().enumerate() {
        let have: BTreeSet<Date> = partitions_of(ddl, parent)
            .await?
            .into_iter()
            .filter_map(|p| p.start)
            .collect();
        for k in 0..=i64::from(config.months_ahead) {
            let month = add(this_month, Span::new().months(k), false)?;
            if have.contains(&month) {
                continue;
            }
            // `monthly_audit` lists `audit.entry` first, then `audit.agent_call`.
            let stmt = monthly_audit(month)?.swap_remove(index);
            create_if_clear(ddl, default_table, month, &stmt.name, &stmt.sql, report).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod bounded_tests {
    use super::*;

    #[tokio::test]
    async fn the_ddl_transaction_carries_the_job_statement_timeout() {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        let mut tx = begin(test.admin()).await.unwrap();
        let seen: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(seen, "1min");
    }
}
