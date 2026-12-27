//! Retention of resolved dead letters and of the audit dedupe ledger (retention plan D1): the job
//! kind `events.retention_logs`.
//!
//! * `events.dead_letter` (`events_dead_letter_days`, 90): only resolved rows, counted from
//!   `resolved_at` (a row parked long ago and resolved yesterday stays; an unresolved row stays
//!   however old). The events role deletes it, like its other tables.
//! * `audit.processed_event` (`audit_processed_event_days`, 90): the dedupe ledger of the audit
//!   consumer. A row goes only when it is older than the horizon **and** below the replay bound
//!   ([`crate::retention::purgeable_before`]), because a row whose event can still replay is what
//!   stops a duplicate audit entry. The audit schema is append-only for its own role, so this
//!   one delete runs on the `ddl` pool as `harness_migrator`, like `events.partitions` (ADR-0006,
//!   amendment 2026-12-03). `audit.entry` and `audit.agent_call` are never touched here.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool};
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Db;
use wrapt_db::retention::{MAX_BATCHES, Purged, RetentionError, Rule};

use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::error::EventsError;
use crate::{AUDIT_SCHEMA, SCHEMA};

const DEAD_LETTER: Rule = Rule::new(SCHEMA, "dead_letter", "resolved_at");

/// `$3` is the replay bound; only the feed consumers' rows are receipts of outbox events.
const AUDIT_LEDGER: Rule = Rule::new(AUDIT_SCHEMA, "processed_event", "processed_at")
    .only_where("processed_at < $3 AND consumer IN (SELECT name FROM events.consumer)");

/// Why a retention run failed.
#[derive(Debug, thiserror::Error)]
pub enum LogsError {
    /// A retention rule or its database call failed.
    #[error(transparent)]
    Retention(#[from] RetentionError),
    /// Finding the replay bound failed.
    #[error(transparent)]
    Events(#[from] EventsError),
    /// The migrator transaction failed.
    #[error("the audit ledger delete failed: {0}")]
    Audit(#[from] sqlx::Error),
}

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// Resolved `events.dead_letter` rows.
    pub dead_letters: Purged,
    /// `audit.processed_event` rows.
    pub audit_processed: u64,
    /// The audit ledger was left alone: the replay bound is unknown.
    pub audit_skipped: bool,
}

/// Deletes resolved dead letters and audit dedupe rows past their horizons. `ddl` is the pool of
/// the migrator role (the audit delete). A horizon of 0 keeps that table.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    ddl: &PgPool,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, LogsError> {
    let mut report = Report {
        dead_letters: DEAD_LETTER
            .purge(db, cx, config.events_dead_letter_days, None)
            .await?,
        ..Report::default()
    };
    let Some(before) = Rule::cutoff(cx.now(), config.audit_processed_event_days)? else {
        return Ok(report);
    };
    // The bound is read on every run: a blocked consumer can hold partitions past 35 days.
    let Some(bound) = crate::retention::purgeable_before(db, cx).await? else {
        tracing::warn!("audit dedupe purge skipped: the retained outbox range is unknown");
        report.audit_skipped = true;
        return Ok(report);
    };
    report.audit_processed = purge_audit_ledger(ddl, before, bound).await?;
    Ok(report)
}

/// Batches of the audit ledger delete, each in its own transaction as `harness_migrator`.
async fn purge_audit_ledger(
    ddl: &PgPool,
    before: Timestamp,
    bound: Timestamp,
) -> Result<u64, LogsError> {
    let sql = AUDIT_LEDGER.delete_sql();
    let full = u64::try_from(AUDIT_LEDGER.batch_size()).unwrap_or(u64::MAX);
    let mut total = 0;
    for _ in 0..MAX_BATCHES {
        let mut tx = wrapt_db::begin_bounded(ddl, Duration::from_secs(60)).await?;
        sqlx::query("SET LOCAL ROLE harness_migrator")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL lock_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        let deleted = sqlx::query(AssertSqlSafe(sql.clone()))
            .bind(before)
            .bind(AUDIT_LEDGER.batch_size())
            .bind(bound)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        total += deleted;
        if deleted < full {
            break;
        }
    }
    Ok(total)
}

/// The job kind and the schedule's name.
pub const KIND: &str = "events.retention_logs";
/// The queue the job runs on.
pub const QUEUE: &str = "maintenance";

struct RetentionLogs {
    ddl: PgPool,
    config: RetentionConfig,
}

impl JobHandler for RetentionLogs {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let report = purge_logs(cx.db(), &self.ddl, cx.cx(), &self.config)
                .await
                .map_err(|_| JobError::retryable("could not delete old event bookkeeping"))?;
            tracing::info!(
                dead_letters = report.dead_letters.deleted,
                audit_processed = report.audit_processed,
                audit_skipped = report.audit_skipped,
                "purged resolved dead letters and the audit dedupe ledger"
            );
            Ok(())
        })
    }
}

/// The `events.retention_logs` kind and its handler. `ddl` is the migrator pool (as for
/// `events.partitions`).
#[must_use]
pub fn retention_job(ddl: PgPool, config: RetentionConfig) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(RetentionLogs { ddl, config }),
    )
}

/// Daily at 02:53 UTC (after `events.processed_event.purge` at 02:41), once after a missed fire,
/// never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "53 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
