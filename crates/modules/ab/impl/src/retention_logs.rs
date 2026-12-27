//! Retention of the agent write-call replay ledger (retention plan D1): the job kind
//! `ab.retention_logs` (the plugin's job namespace is `ab`; its schema is `experiments`).
//!
//! `experiments.tool_request` (`experiments_tool_request_days`, 30) lets an agent retry a write
//! call and get the first result back. Nothing references a row, and `tool_request_created_at`
//! already serves the scan. A row goes 30 days after `created_at`.
//!
//! Like the other retention cleanup of A/B Tests, the job does not read the purge fence (see
//! [`crate::fence`]): a disabled or purging plugin still sheds its ledger.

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
pub const KIND: &str = "ab.retention_logs";
const QUEUE: &str = "maintenance";

const TOOL_REQUEST: Rule = Rule::new(SCHEMA, "tool_request", "created_at");

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `experiments.tool_request` rows.
    pub tool_requests: Purged,
}

/// Deletes agent write-call ledger rows past `experiments_tool_request_days`. A horizon of 0 keeps
/// them.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    Ok(Report {
        tool_requests: TOOL_REQUEST
            .purge(db, cx, config.experiments_tool_request_days, None)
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
                .map_err(|_| {
                    JobError::retryable("could not delete old agent write-call records")
                })?;
            tracing::info!(
                tool_requests = report.tool_requests.deleted,
                "deleted old agent write-call records"
            );
            Ok(())
        })
    }
}

/// The `ab.retention_logs` kind and its handler.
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

/// Daily at 02:49 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "49 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
