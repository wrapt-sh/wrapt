//! Retention of the ad import runs of Campaigns (retention plan D1): the job kind
//! `campaigns.retention_logs`.
//!
//! `campaigns.import_run` (`campaigns_import_run_days`, 180) records each run of the importer
//! (counts and an error code only). A finished (`completed` or `failed`) run goes 180 days after
//! `finished_at`; a requested or running one never. The latest completed run of each ad account
//! stays however old it is: the campaign read model shows how far an account was imported
//! (`max(window_to)` of its completed runs), and an idle account keeps that fact.
//!
//! Foreign keys into `import_run`: `ad_stage_day` cascades (staged days are deleted with their
//! run, and are gone long before), and `ad_spend_day` and `ad_reach_window` are `ON DELETE SET NULL`:
//! the imported spend and reach rows stay and only lose the pointer to their run. The job reads no
//! purge fence and no plugin gate.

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
pub const KIND: &str = "campaigns.retention_logs";
const QUEUE: &str = "maintenance";

const IMPORT_RUN: Rule = Rule::new(SCHEMA, "import_run", "finished_at").only_where(
    "status IN ('completed', 'failed') \
     AND NOT (status = 'completed' AND window_to = (SELECT max(r.window_to) \
        FROM campaigns.import_run r \
        WHERE r.ad_account_id = import_run.ad_account_id AND r.status = 'completed'))",
);

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `campaigns.import_run` rows.
    pub import_run: Purged,
}

/// Deletes finished import runs past `campaigns_import_run_days`. A horizon of 0 keeps them.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    Ok(Report {
        import_run: IMPORT_RUN
            .purge(db, cx, config.campaigns_import_run_days, None)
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
                .map_err(|_| JobError::retryable("could not delete old ad import runs"))?;
            tracing::info!(
                import_run = report.import_run.deleted,
                "deleted old ad import runs"
            );
            Ok(())
        })
    }
}

/// The `campaigns.retention_logs` kind and its handler.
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

/// Daily at 02:21 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "21 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
