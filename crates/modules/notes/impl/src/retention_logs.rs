//! Retention of the page-creation idempotency ledger (retention plan D1): the job kind
//! `notes.retention_logs`.
//!
//! `notes.create_request` (`notes_create_request_days`, 30) lets a client retry a page creation
//! with the same `idempotency_key` and get the original page back. Nothing references a row (it
//! names the note but has no foreign key), and a retry window of 30 days is generous, so a row
//! goes 30 days after `created_at`.
//!
//! Like the other retention cleanup of Notes ([`crate::housekeeping`]), the job runs while the
//! plugin is disabled, in maintenance, or fenced for its purge: every batch marks its transaction
//! with [`crate::fence::exempt`].

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::retention::{MAX_BATCHES, Purged, RetentionError, Rule};
use wrapt_db::{Db, DbError, RetryPolicy, Tx, retry_tx};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;

/// The job kind and the schedule's name.
pub const KIND: &str = "notes.retention_logs";
const QUEUE: &str = "maintenance";

const CREATE_REQUEST: Rule = Rule::new(SCHEMA, "create_request", "created_at");

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `notes.create_request` rows.
    pub create_requests: Purged,
}

/// Deletes page-creation ledger rows past `notes_create_request_days`. A horizon of 0 keeps them.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    Ok(Report {
        create_requests: purge_exempt(&CREATE_REQUEST, db, cx, config.notes_create_request_days)
            .await?,
    })
}

/// [`Rule::purge`] with every batch exempt from the purge fence.
async fn purge_exempt(rule: &Rule, db: &Db, cx: &Ctx, days: u32) -> Result<Purged, RetentionError> {
    let Some(before) = Rule::cutoff(cx.now(), days)? else {
        return Ok(Purged {
            kept: true,
            ..Purged::default()
        });
    };
    let mut report = Purged::default();
    let full = u64::try_from(rule.batch_size()).unwrap_or(u64::MAX);
    while report.batches < MAX_BATCHES {
        let deleted = retry_tx(
            db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            |tx: &mut Tx| -> BoxFuture<'_, Result<u64, RetentionError>> {
                let rule = rule.clone();
                Box::pin(async move {
                    crate::fence::exempt(tx).await.map_err(DbError::from)?;
                    rule.delete_batch(tx, before, None).await
                })
            },
        )
        .await?;
        report.deleted += deleted;
        report.batches += 1;
        if deleted < full {
            return Ok(report);
        }
    }
    report.more = true;
    Ok(report)
}

struct RetentionLogs {
    config: RetentionConfig,
}

impl JobHandler for RetentionLogs {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let report = purge_logs(cx.db(), cx.cx(), &self.config)
                .await
                .map_err(|_| JobError::retryable("could not delete old page-creation requests"))?;
            tracing::info!(
                create_requests = report.create_requests.deleted,
                "deleted old page-creation requests"
            );
            Ok(())
        })
    }
}

/// The `notes.retention_logs` kind and its handler.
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

/// Daily at 02:43 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "43 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
