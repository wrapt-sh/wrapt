//! Registered jobs. `outreach.sweep` runs every five minutes, as the platform, even while the
//! module is switched off (a committed claim is owed its outcome). It only **recovers**: a send
//! claim stuck in `sending` for over two minutes becomes `sent` when a committed receipt proves
//! it and `failed`/`unknown_outcome` otherwise, and is never retried (review answer M2). A draft
//! still `pending_submit` after an hour expires and loses its body.
//! Retention and purges are the privacy handler's `expire`, not this job's.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use jiff::SignedDuration;
use wrapt_core::Ctx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::OutreachDeps;
use crate::fence;
use crate::repo;
use crate::service::{IN_FLIGHT_SECONDS, Service, unavailable};

/// Recovers stale `sending` claims.
pub const SWEEP: &str = "outreach.sweep";

/// Claims recovered per run; the next run takes the rest.
const BATCH: i64 = 100;

/// How long a draft may stay `pending_submit` before it expires.
const DRAFT_PENDING_SECONDS: i64 = 3600;

impl Service {
    /// One recovery pass; returns how many claims it settled.
    pub(crate) async fn sweep(&self) -> Result<u32, wrapt_outreach_api::OutreachError> {
        let system = Ctx::system(SWEEP, self.deps.clock.clone());
        // The purge fence is set: nothing is written (the claims and drafts are about to go).
        if fence::is_set_now(&self.deps.db, &system).await? {
            return Ok(0);
        }
        let before = wrapt_core::Timestamp::from_jiff(
            self.deps
                .clock
                .now()
                .as_jiff()
                .checked_sub(SignedDuration::from_secs(IN_FLIGHT_SECONDS))
                .map_err(unavailable)?,
        );
        let mut tx = self.begin_read(&system).await?;
        let stale = repo::stale_sending(&mut tx, before, BATCH)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut settled = 0;
        for row in stale {
            match self.recover(row).await {
                Ok(_) => settled += 1,
                // One claim failing to settle (the receipt lookup is down) leaves it for the next run.
                Err(error) => {
                    tracing::warn!(%error, "outreach.sweep: a claim could not be settled");
                }
            }
        }
        // A draft that never reached review within the hour will not be filed by anyone's retry.
        let hour = wrapt_core::Timestamp::from_jiff(
            self.deps
                .clock
                .now()
                .as_jiff()
                .checked_sub(SignedDuration::from_secs(DRAFT_PENDING_SECONDS))
                .map_err(unavailable)?,
        );
        settled += self.expire_pending(hour).await?;
        Ok(settled)
    }
}

struct Sweep {
    service: Service,
}

impl JobHandler for Sweep {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.sweep() => result
                    .map(|_| ())
                    .map_err(|_| JobError::retryable("the stale sends could not be settled")),
            }
        })
    }
}

/// `outreach.sweep`.
#[must_use]
pub fn sweep_job(deps: OutreachDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SWEEP,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Sweep {
            service: Service::new(deps),
        }),
    )
}

/// Every five minutes, UTC.
#[must_use]
pub fn sweep_schedule() -> StaticSchedule {
    StaticSchedule {
        name: SWEEP,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: SWEEP,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
