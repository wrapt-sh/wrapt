//! Retention of the bookkeeping tables of Analytics (retention plan D1): the job kind
//! `analytics.retention_logs`.
//!
//! Nothing here is personal data and no foreign key points into these tables:
//!
//! | table | key | horizon | counted from | what stays |
//! |---|---|---|---|---|
//! | `collector_seen` | `analytics_collector_seen_days` | 30 | `seen_at` | rows seen recently (the purge quiesce reads the last 24 hours) |
//! | `archive_ledger` | `analytics_archive_ledger_days` | 90 | `hour` | open and repairing hours, and the latest hour (the reconciler resumes from it) |
//! | `archive_missing` | `analytics_archive_missing_days` | 90 | `found_at` | parts not loaded yet |
//! | `archive_pod` | `analytics_archive_pod_days` | 90 | `closed_at`, or `repaired_at` of a pod never closed | live pods, and a pod whose other date is still young |
//! | `dedupe_rate` | `analytics_dedupe_rate_days` | 365 | `computed_at` | |
//! | `usage_summary_day` | `analytics_usage_summary_day_days` | 365 | `emitted_at` | |
//! | `tracking_alert` | `analytics_tracking_alert_days` | 180 | `resolved_at` | open alerts |
//!
//! The job reads no purge fence and no plugin gate: a disabled or purging plugin still sheds its
//! bookkeeping (deleting is what a purge wants anyway).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_db::retention::{Bound, Purged, RetentionError, Rule};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;

/// The job kind and the schedule's name.
pub const KIND: &str = "analytics.retention_logs";
const QUEUE: &str = "maintenance";

const COLLECTOR_SEEN: Rule = Rule::new(SCHEMA, "collector_seen", "seen_at");
/// The latest hour is the reconciler's resume point (`max(hour)`), so it never goes.
const ARCHIVE_LEDGER: Rule = Rule::new(SCHEMA, "archive_ledger", "hour")
    .only_where("status = 'confirmed' AND hour < (SELECT max(hour) FROM analytics.archive_ledger)");
const ARCHIVE_MISSING: Rule =
    Rule::new(SCHEMA, "archive_missing", "found_at").only_where("loaded_at IS NOT NULL");
/// A closed pod goes once both its dates are past the horizon (`$3` is the cutoff).
const ARCHIVE_POD_CLOSED: Rule = Rule::new(SCHEMA, "archive_pod", "closed_at")
    .only_where("repaired_at IS NULL OR repaired_at < $3");
/// A pod that was repaired but never closed.
const ARCHIVE_POD_REPAIRED: Rule =
    Rule::new(SCHEMA, "archive_pod", "repaired_at").only_where("closed_at IS NULL");
const DEDUPE_RATE: Rule = Rule::new(SCHEMA, "dedupe_rate", "computed_at");
const USAGE_SUMMARY_DAY: Rule = Rule::new(SCHEMA, "usage_summary_day", "emitted_at");
const TRACKING_ALERT: Rule =
    Rule::new(SCHEMA, "tracking_alert", "resolved_at").only_where("resolved_at IS NOT NULL");

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `analytics.collector_seen` rows.
    pub collector_seen: Purged,
    /// `analytics.archive_ledger` rows.
    pub archive_ledger: Purged,
    /// `analytics.archive_missing` rows.
    pub archive_missing: Purged,
    /// `analytics.archive_pod` rows.
    pub archive_pod: Purged,
    /// `analytics.dedupe_rate` rows.
    pub dedupe_rate: Purged,
    /// `analytics.usage_summary_day` rows.
    pub usage_summary_day: Purged,
    /// `analytics.tracking_alert` rows.
    pub tracking_alert: Purged,
}

/// Deletes the bookkeeping rows past their horizons. A horizon of 0 keeps a table.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    let archive_pod = purge_pods(db, cx, config.analytics_archive_pod_days).await?;
    Ok(Report {
        collector_seen: COLLECTOR_SEEN
            .purge(db, cx, config.analytics_collector_seen_days, None)
            .await?,
        archive_ledger: ARCHIVE_LEDGER
            .purge(db, cx, config.analytics_archive_ledger_days, None)
            .await?,
        archive_missing: ARCHIVE_MISSING
            .purge(db, cx, config.analytics_archive_missing_days, None)
            .await?,
        archive_pod,
        dedupe_rate: DEDUPE_RATE
            .purge(db, cx, config.analytics_dedupe_rate_days, None)
            .await?,
        usage_summary_day: USAGE_SUMMARY_DAY
            .purge(db, cx, config.analytics_usage_summary_day_days, None)
            .await?,
        tracking_alert: TRACKING_ALERT
            .purge(db, cx, config.analytics_tracking_alert_days, None)
            .await?,
    })
}

/// The two rules of `archive_pod`, one report.
async fn purge_pods(db: &Db, cx: &Ctx, days: u32) -> Result<Purged, RetentionError> {
    let Some(cutoff) = Rule::cutoff(cx.now(), days)? else {
        return Ok(Purged {
            kept: true,
            ..Purged::default()
        });
    };
    let closed = ARCHIVE_POD_CLOSED
        .purge(db, cx, days, Some(Bound::Timestamp(cutoff)))
        .await?;
    let repaired = ARCHIVE_POD_REPAIRED.purge(db, cx, days, None).await?;
    Ok(Purged {
        deleted: closed.deleted + repaired.deleted,
        batches: closed.batches + repaired.batches,
        kept: false,
        more: closed.more || repaired.more,
    })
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
                    JobError::retryable("could not delete old bookkeeping rows of Analytics")
                })?;
            tracing::info!(
                collector_seen = report.collector_seen.deleted,
                archive_ledger = report.archive_ledger.deleted,
                archive_missing = report.archive_missing.deleted,
                archive_pod = report.archive_pod.deleted,
                dedupe_rate = report.dedupe_rate.deleted,
                usage_summary_day = report.usage_summary_day.deleted,
                tracking_alert = report.tracking_alert.deleted,
                "deleted old bookkeeping rows of Analytics"
            );
            Ok(())
        })
    }
}

/// The `analytics.retention_logs` kind and its handler.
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

/// Daily at 02:03 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "3 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
