//! Retention (plan D10): the job kind `jobs.purge` and its daily static schedule delete finished
//! jobs, so `jobs.job` stays small. KR10 registers both; this crate does not.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_db::{RetryPolicy, retry_tx};

use crate::SCHEMA;
use crate::error::JobsError;
use crate::handler::{JobCtx, JobError, JobHandler};
use crate::registry::{JobSpec, Misfire, Overlap, StaticSchedule};

/// The job kind and the schedule's name.
pub const KIND: &str = "jobs.purge";
/// The queue the purge runs on.
pub const QUEUE: &str = "maintenance";
/// Completed jobs are kept this long (7 days).
pub const COMPLETED_RETENTION: jiff::SignedDuration = jiff::SignedDuration::from_hours(7 * 24);
/// Discarded and cancelled jobs are kept this long (30 days), for the admin view.
pub const FAILED_RETENTION: jiff::SignedDuration = jiff::SignedDuration::from_hours(30 * 24);
/// The most rows one transaction deletes.
pub const BATCH: i64 = 1000;

struct Purge;

impl JobHandler for Purge {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let mut total: u64 = 0;
            loop {
                let deleted = delete_batch(cx)
                    .await
                    .map_err(|_| JobError::retryable("could not delete old jobs"))?;
                total += deleted;
                if deleted < u64::try_from(BATCH).unwrap_or(u64::MAX) {
                    break;
                }
            }
            let buckets = crate::rate_limit::purge_idle(cx.db(), cx.cx())
                .await
                .map_err(|_| JobError::retryable("could not delete idle rate buckets"))?;
            tracing::info!(deleted = total, buckets, "purged finished jobs");
            Ok(())
        })
    }
}

/// Deletes one batch in its own transaction and returns how many rows went.
async fn delete_batch(cx: &JobCtx) -> Result<u64, JobsError> {
    let now = cx.cx().now();
    let completed_before = jiff::Timestamp::checked_sub(now.as_jiff(), COMPLETED_RETENTION)
        .map(wrapt_core::time::Timestamp::from_jiff)
        .map_err(|_| JobsError::Invalid("the retention is out of range".to_owned()))?;
    let failed_before = jiff::Timestamp::checked_sub(now.as_jiff(), FAILED_RETENTION)
        .map(wrapt_core::time::Timestamp::from_jiff)
        .map_err(|_| JobsError::Invalid("the retention is out of range".to_owned()))?;
    retry_tx(cx.db(), SCHEMA, cx.cx(), &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let deleted = sqlx::query!(
                "DELETE FROM jobs.job WHERE id IN ( \
                   SELECT id FROM jobs.job \
                   WHERE (state = 'completed' AND finished_at < $1) \
                      OR (state IN ('discarded', 'cancelled') AND finished_at < $2) \
                   ORDER BY finished_at LIMIT $3 FOR UPDATE SKIP LOCKED)",
                completed_before,
                failed_before,
                BATCH,
            )
            .execute(&mut **tx)
            .await?
            .rows_affected();
            Ok::<_, JobsError>(deleted)
        })
    })
    .await
}

/// The `jobs.purge` kind and its handler, for `Jobs::builder().job_kind(..)`.
#[must_use]
pub fn purge_job() -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Purge),
    )
}

/// The daily schedule of the purge: 03:17 UTC, run once after a missed fire, never overlapping.
#[must_use]
pub fn purge_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "17 3 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
