//! Bounded retention and abandoned-message recovery, with no delivery side effects.

use futures_core::future::BoxFuture;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use wrapt_core::{Ctx, time::Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_mail_api::{EmailError, codes};

use crate::{
    MailCore, SCHEMA, repo,
    service::{authorize, system_ctx},
};

const BATCH: u64 = 1_000;

/// Counts from a retention and stale-message sweep.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PurgeReport {
    /// Final records older than the supplied retention cutoff.
    pub deleted: u64,
    /// Unfinished records idle for more than 24 hours.
    pub abandoned: u64,
}

pub(crate) fn before(now: Timestamp, seconds: i64) -> Result<Timestamp, EmailError> {
    now.as_jiff()
        .checked_sub(jiff::SignedDuration::from_secs(seconds))
        .map(Timestamp::from_jiff)
        .map_err(|_| EmailError::Unavailable("clock"))
}

/// One batch, reusable inside privacy's single transaction.
pub(crate) async fn delete_batch(tx: &mut Tx, cutoff: Timestamp) -> Result<u64, EmailError> {
    sqlx::query("DELETE FROM mail.message WHERE id IN (SELECT id FROM mail.message WHERE finished_at < $1 ORDER BY finished_at, id LIMIT 1000 FOR UPDATE SKIP LOCKED)")
        .bind(cutoff).execute(&mut **tx).await.map(|result| result.rows_affected()).map_err(repo::database)
}

pub(crate) async fn expire_in(tx: &mut Tx, cutoff: Timestamp) -> Result<u64, EmailError> {
    let mut total = 0;
    loop {
        let deleted = delete_batch(tx, cutoff).await?;
        total += deleted;
        if deleted < BATCH {
            return Ok(total);
        }
    }
}

async fn abandon_batch(tx: &mut Tx, cutoff: Timestamp, now: Timestamp) -> Result<u64, EmailError> {
    sqlx::query("UPDATE mail.message SET status = 'failed', last_error_code = $3, failed_at = $2, finished_at = $2, updated_at = $2, lease_until = NULL, subject = NULL, body_text = NULL, body_html = NULL \
         WHERE finished_at IS NULL AND updated_at < $1 AND id IN (SELECT id FROM mail.message WHERE finished_at IS NULL AND updated_at < $1 ORDER BY updated_at, id LIMIT 1000 FOR UPDATE SKIP LOCKED)")
        .bind(cutoff).bind(now).bind(codes::ABANDONED).execute(&mut **tx).await.map(|result| result.rows_affected()).map_err(repo::database)
}

impl MailCore {
    /// Run retention with an explicit final-record cutoff, and abandon rows idle for 24 hours.
    /// Each batch commits separately, as it does in the maintenance job.
    ///
    /// # Errors
    /// Agent actors are forbidden; dependency failures carry no database error text.
    pub async fn sweep(&self, cx: &Ctx, cutoff: Timestamp) -> Result<PurgeReport, EmailError> {
        authorize(cx)?;
        sweep(self, cx, cutoff, &CancellationToken::new()).await
    }
}

async fn sweep(
    core: &MailCore,
    cx: &Ctx,
    cutoff: Timestamp,
    cancelled: &CancellationToken,
) -> Result<PurgeReport, EmailError> {
    let system = system_ctx(core.0.clock.clone(), cx);
    let now = core.0.clock.now();
    let stale_cutoff = before(now, 24 * 3600)?;
    let mut report = PurgeReport::default();
    while !cancelled.is_cancelled() {
        let mut tx = Tx::begin(&core.0.db, SCHEMA, &system)
            .await
            .map_err(repo::database)?;
        let deleted = delete_batch(&mut tx, cutoff).await?;
        tx.commit().await.map_err(repo::database)?;
        report.deleted += deleted;
        if deleted < BATCH {
            break;
        }
    }
    while !cancelled.is_cancelled() {
        let mut tx = Tx::begin(&core.0.db, SCHEMA, &system)
            .await
            .map_err(repo::database)?;
        let abandoned = abandon_batch(&mut tx, stale_cutoff, now).await?;
        tx.commit().await.map_err(repo::database)?;
        report.abandoned += abandoned;
        if abandoned < BATCH {
            break;
        }
    }
    tracing::info!(
        deleted = report.deleted,
        abandoned = report.abandoned,
        "mail purge finished"
    );
    Ok(report)
}

struct Purge {
    core: MailCore,
}

impl JobHandler for Purge {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.core.refresh_if_stale().await;
            let cutoff = before(
                self.core.0.clock.now(),
                i64::from(self.core.snapshot().config().retention_days) * 86400,
            )
            .map_err(|_| JobError::retryable("clock"))?;
            sweep(&self.core, cx.cx(), cutoff, cx.cancelled())
                .await
                .map_err(|_| JobError::retryable("database"))?;
            if cx.cancelled().is_cancelled() {
                Err(JobError::Cancelled)
            } else {
                Ok(())
            }
        })
    }
}

/// Retention and stale-message recovery on the maintenance queue, with a five-minute timeout.
#[must_use]
pub fn purge_job(core: MailCore) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: "mail.purge",
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Purge { core }),
    )
}

/// Daily 03:41 UTC; catch up once after a missed fire and skip overlapping runs.
#[must_use]
pub fn purge_schedule() -> StaticSchedule {
    StaticSchedule {
        name: "mail.purge",
        kind: "mail.purge",
        cron: "41 3 * * *",
        timezone: "UTC",
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
