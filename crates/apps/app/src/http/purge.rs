//! `http.idempotency.purge` (plan D5): deletes expired idempotency keys, daily.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

/// The job kind and the schedule's name.
pub(crate) const KIND: &str = "http.idempotency.purge";
/// The queue the purge runs on.
const QUEUE: &str = "maintenance";
/// The most rows one delete removes; a shorter batch ends the run.
const BATCH: u32 = 1000;

struct IdempotencyPurge;

impl JobHandler for IdempotencyPurge {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let mut total: u64 = 0;
            loop {
                let deleted = wrapt_http::idempotency::purge_expired(cx.db(), cx.cx().now(), BATCH)
                    .await
                    .map_err(|_| {
                        JobError::retryable("could not delete expired idempotency keys")
                    })?;
                total += deleted;
                if deleted < u64::from(BATCH) {
                    break;
                }
            }
            tracing::info!(deleted = total, "purged expired idempotency keys");
            Ok(())
        })
    }
}

/// The kind and its handler.
pub(crate) fn idempotency_purge_job() -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(IdempotencyPurge),
    )
}

/// Daily at 03:23 UTC (after `jobs.purge` at 03:17), once after a missed fire, never overlapping.
pub(crate) fn idempotency_purge_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "23 3 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
