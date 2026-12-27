//! Retention of finished workflow runs (retention plan D1): the job kind `jobs.retention_logs`.
//!
//! `jobs.purge` deletes finished `jobs.job` rows only. A workflow run that is `completed`,
//! `failed` or `cancelled` is history after `[retention] jobs_workflow_run_days` (30), counted
//! from the run's `finished_at`. A live run (`running`, `waiting`) is never touched.
//!
//! Children go first (`workflow_step.run_id` and `workflow_signal.run_id` are foreign keys with no
//! cascade). A child goes only when its run is finished and past the horizon. A run goes only when
//! no child is left, so a signal that reached a finished run later than the horizon keeps the run
//! until it has aged out too.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_db::retention::{Purged, RetentionError, Rule};

use crate::SCHEMA;
use crate::handler::{JobCtx, JobError, JobHandler};
use crate::registry::{JobSpec, Misfire, Overlap, StaticSchedule};

/// The job kind and the schedule's name.
pub const KIND: &str = "jobs.retention_logs";
/// The queue the job runs on.
pub const QUEUE: &str = "maintenance";

const SIGNALS: Rule = Rule::new(SCHEMA, "workflow_signal", "received_at").only_where(
    "EXISTS (SELECT 1 FROM jobs.workflow_run r WHERE r.id = run_id \
       AND r.state IN ('completed', 'failed', 'cancelled') AND r.finished_at < $1)",
);
const STEPS: Rule = Rule::new(SCHEMA, "workflow_step", "finished_at").only_where(
    "EXISTS (SELECT 1 FROM jobs.workflow_run r WHERE r.id = run_id \
       AND r.state IN ('completed', 'failed', 'cancelled') AND r.finished_at < $1)",
);
const RUNS: Rule = Rule::new(SCHEMA, "workflow_run", "finished_at").only_where(
    "state IN ('completed', 'failed', 'cancelled') \
     AND NOT EXISTS (SELECT 1 FROM jobs.workflow_step s WHERE s.run_id = workflow_run.id) \
     AND NOT EXISTS (SELECT 1 FROM jobs.workflow_signal g WHERE g.run_id = workflow_run.id)",
);

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `jobs.workflow_signal` rows.
    pub signals: Purged,
    /// `jobs.workflow_step` rows.
    pub steps: Purged,
    /// `jobs.workflow_run` rows.
    pub runs: Purged,
}

/// Deletes finished workflow runs past `jobs_workflow_run_days` with their steps and signals,
/// children first. A horizon of 0 keeps everything.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    let days = config.jobs_workflow_run_days;
    Ok(Report {
        signals: SIGNALS.purge(db, cx, days, None).await?,
        steps: STEPS.purge(db, cx, days, None).await?,
        runs: RUNS.purge(db, cx, days, None).await?,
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
                .map_err(|_| JobError::retryable("could not delete old workflow runs"))?;
            tracing::info!(
                runs = report.runs.deleted,
                steps = report.steps.deleted,
                signals = report.signals.deleted,
                "purged finished workflow runs"
            );
            Ok(())
        })
    }
}

/// The `jobs.retention_logs` kind and its handler, for `Jobs::builder().job_kind(..)`.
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

/// Daily at 03:47 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "47 3 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
