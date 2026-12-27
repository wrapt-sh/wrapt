//! Retention of finished ingest attempts (retention plan D1): the job kind `files.retention_logs`.
//!
//! `files.ingest_attempt` (`files_ingest_attempt_days`, 30) tracks a server-side media ingest. A
//! row in state `published` or `aborted` is history 30 days after its `updated_at`; an `open`
//! attempt is never touched however old, because the `files.sweep` job still has to abort it and
//! retire its multipart upload. Nothing references an attempt (its `object_id` points the other
//! way), and the object it belongs to is not touched.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_db::retention::{Purged, RetentionError, Rule};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;

/// The job kind and the schedule's name.
pub const KIND: &str = "files.retention_logs";
const QUEUE: &str = "maintenance";

const INGEST_ATTEMPT: Rule = Rule::new(SCHEMA, "ingest_attempt", "updated_at")
    .only_where("state IN ('published', 'aborted')");

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `files.ingest_attempt` rows.
    pub ingest_attempts: Purged,
}

/// Deletes finished ingest attempts past `files_ingest_attempt_days`. A horizon of 0 keeps them.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    Ok(Report {
        ingest_attempts: INGEST_ATTEMPT
            .purge(db, cx, config.files_ingest_attempt_days, None)
            .await?,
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
                .map_err(|_| JobError::retryable("could not delete old ingest attempts"))?;
            tracing::info!(
                ingest_attempts = report.ingest_attempts.deleted,
                "deleted finished ingest attempts"
            );
            Ok(())
        })
    }
}

/// The `files.retention_logs` kind and its handler.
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

/// Daily at 02:11 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "11 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
