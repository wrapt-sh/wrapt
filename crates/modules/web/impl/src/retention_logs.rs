//! Retention of the bookkeeping tables of Web (retention plan D1) and of what its creation
//! sources told the Directory (ADR-0126 section 10): the job kind `web.retention_logs`.
//!
//! No foreign key points into these tables and none holds personal data:
//!
//! * `company_visit_day` (`web_company_visit_day_days`, 90) is the ledger of days already emitted
//!   as company-visit events; the job only looks at yesterday. A row goes 90 days after
//!   `emitted_at`.
//! * `session_rebuild` (`web_session_rebuild_days`, 365) is the history of session rebuild
//!   requests. A finished row goes 365 days after `finished_at`; a queued or running one never.
//! * `tracking_alert` (`web_tracking_alert_days`, 180): a resolved alert goes 180 days after
//!   `resolved_at`; an open one stays.
//!
//! Then it ends what the creation sources wrote about addresses that no identity in Analytics has
//! any more. It has no clock of its own for them: they go when Analytics let the identity go,
//! under the retention, the overrides and the legal holds of Analytics.
//!
//! The job reads no purge fence and no plugin gate: a disabled or purging plugin still sheds its
//! bookkeeping.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_db::retention::{Purged, RetentionError, Rule};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::{SCHEMA, VisitorPeople};

/// The job kind and the schedule's name.
pub const KIND: &str = "web.retention_logs";
const QUEUE: &str = "maintenance";

const COMPANY_VISIT_DAY: Rule = Rule::new(SCHEMA, "company_visit_day", "emitted_at");
const SESSION_REBUILD: Rule = Rule::new(SCHEMA, "session_rebuild", "finished_at")
    .only_where("status IN ('done', 'failed', 'cancelled')");
const TRACKING_ALERT: Rule =
    Rule::new(SCHEMA, "tracking_alert", "resolved_at").only_where("resolved_at IS NOT NULL");

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `web.company_visit_day` rows.
    pub company_visit_day: Purged,
    /// `web.session_rebuild` rows.
    pub session_rebuild: Purged,
    /// `web.tracking_alert` rows.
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
    Ok(Report {
        company_visit_day: COMPANY_VISIT_DAY
            .purge(db, cx, config.web_company_visit_day_days, None)
            .await?,
        session_rebuild: SESSION_REBUILD
            .purge(db, cx, config.web_session_rebuild_days, None)
            .await?,
        tracking_alert: TRACKING_ALERT
            .purge(db, cx, config.web_tracking_alert_days, None)
            .await?,
    })
}

struct RetentionLogs {
    config: RetentionConfig,
    people: Arc<dyn VisitorPeople>,
}

impl JobHandler for RetentionLogs {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let report = purge_logs(cx.db(), cx.cx(), &self.config)
                .await
                .map_err(|_| JobError::retryable("could not delete old bookkeeping rows of Web"))?;
            tracing::info!(
                company_visit_day = report.company_visit_day.deleted,
                session_rebuild = report.session_rebuild.deleted,
                tracking_alert = report.tracking_alert.deleted,
                "deleted old bookkeeping rows of Web"
            );
            let ended = self
                .people
                .end_unkept_visitors(cx.cx())
                .await
                .map_err(|_| JobError::retryable("could not end statements about visitors"))?;
            if ended > 0 {
                tracing::info!(ended, "ended statements about visitors Analytics let go");
            }
            Ok(())
        })
    }
}

/// The `web.retention_logs` kind and its handler.
#[must_use]
pub fn retention_job(
    config: RetentionConfig,
    people: Arc<dyn VisitorPeople>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(RetentionLogs { config, people }),
    )
}

/// Daily at 03:05 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "5 3 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
