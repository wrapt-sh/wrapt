//! Retention of the Stripe bookkeeping tables of Revenue (retention plan D1): the job kind
//! `revenue.retention_logs`.
//!
//! * `stripe_event` (`revenue_stripe_event_days`, 90) is the dedupe ledger of Stripe events. Stripe
//!   redelivers for days, not months, and the events API keeps 30 days, so a row goes 90 days
//!   after `received_at`. Nothing references it.
//! * `fetch_request` (`revenue_fetch_request_days`, 90) says which Stripe objects a webhook asked
//!   to fetch again. A row goes 90 days after `requested_at`, and only when it is served
//!   (`served_gen >= requested_gen`): an unserved request is still owed to the fetch job and
//!   feeds the failing-webhook alert, however old it is.
//!
//! The Revenue ledger (movements, customer state, builds, ADR-0074) is not touched, and no ledger
//! row references either table. The job reads no purge fence and no plugin gate.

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
pub const KIND: &str = "revenue.retention_logs";
const QUEUE: &str = "maintenance";

const STRIPE_EVENT: Rule = Rule::new(SCHEMA, "stripe_event", "received_at");
/// Served only (the partial index `fetch_request_requested_served_idx` carries the same text).
const FETCH_REQUEST: Rule =
    Rule::new(SCHEMA, "fetch_request", "requested_at").only_where("served_gen >= requested_gen");

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `revenue.stripe_event` rows.
    pub stripe_event: Purged,
    /// `revenue.fetch_request` rows.
    pub fetch_request: Purged,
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
        stripe_event: STRIPE_EVENT
            .purge(db, cx, config.revenue_stripe_event_days, None)
            .await?,
        fetch_request: FETCH_REQUEST
            .purge(db, cx, config.revenue_fetch_request_days, None)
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
                .map_err(|_| JobError::retryable("could not delete old Stripe bookkeeping rows"))?;
            tracing::info!(
                stripe_event = report.stripe_event.deleted,
                fetch_request = report.fetch_request.deleted,
                "deleted old Stripe bookkeeping rows"
            );
            Ok(())
        })
    }
}

/// The `revenue.retention_logs` kind and its handler.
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

/// Daily at 03:09 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "9 3 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
