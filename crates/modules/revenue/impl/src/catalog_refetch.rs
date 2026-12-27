//! The one-time catalog re-fetch (CP0): prices stored before Revenue asked for `currency_options`
//! and their nested tiers lack them. `revenue.catalog_refetch` (hourly) takes each active source
//! whose `catalog_expanded_at` is null, requests a `revenue.fetch` of every stored price of it
//! through the single-flight path (`request_fetch`) and, in the same transaction, sets the marker,
//! so a source is requested once. The same transaction requests a `price` backfill, which also
//! lists the archived prices that were never stored. A paused source is skipped until it is active; a source created
//! after this change is marked at creation.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_integrations_api::stripe::StripeObjectKind;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::RevenueDeps;
use crate::service::{Service, unavailable};
use crate::sources::SourceFull;

/// The job kind.
pub const CATALOG_REFETCH: &str = "revenue.catalog_refetch";
const GATE_RECHECK: Duration = Duration::from_secs(10 * 60);

/// The hourly schedule.
#[must_use]
pub fn catalog_refetch_schedule() -> StaticSchedule {
    StaticSchedule {
        name: CATALOG_REFETCH,
        cron: "17 * * * *",
        timezone: "UTC",
        kind: CATALOG_REFETCH,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The job spec and handler of `revenue.catalog_refetch`.
#[must_use]
pub fn catalog_refetch_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CATALOG_REFETCH,
            queue: "sync",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Refetch {
            service: crate::service(deps),
        }),
    )
}

struct Refetch {
    service: Service,
}

impl JobHandler for Refetch {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_catalog_refetch() => result,
            }
        })
    }
}

fn store(e: &wrapt_revenue_api::RevenueError) -> JobError {
    // The purge fence is set (PL7 Revenue): the job ends, it does not retry.
    if matches!(e, wrapt_revenue_api::RevenueError::Disabled) {
        return JobError::Cancelled;
    }
    JobError::retryable(format!("the revenue store is unavailable ({})", e.reason()))
}

impl Service {
    /// One run: every active source not yet marked is requested and marked.
    pub(crate) async fn run_catalog_refetch(&self) -> Result<(), JobError> {
        let cx = Ctx::system("revenue.catalog_refetch", self.deps.clock.clone());
        if !self.enabled(&cx) {
            return Err(JobError::Snooze(GATE_RECHECK));
        }
        let mut tx = self.begin_w(&cx).await.map_err(|e| store(&e))?;
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM revenue.source
             WHERE status = 'active' AND catalog_expanded_at IS NULL ORDER BY key",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| store(&unavailable(e)))?;
        tx.rollback().await.map_err(|e| store(&unavailable(e)))?;
        for id in due {
            self.refetch_source(&cx, id).await?;
        }
        Ok(())
    }

    async fn refetch_source(&self, cx: &Ctx, id: Uuid) -> Result<(), JobError> {
        let mut tx = self.begin_w(cx).await.map_err(|e| store(&e))?;
        let Some(source) = Self::source_by_id(&mut tx, id, false)
            .await
            .map_err(|e| store(&e))?
            .filter(SourceFull::is_active)
        else {
            return Ok(());
        };
        tx.rollback().await.map_err(|e| store(&unavailable(e)))?;
        let ids = self
            .deps
            .writer()
            .live_price_ids(&source.warehouse_id)
            .await
            .map_err(|e| JobError::retryable(format!("reading the stored prices: {e}")))?;
        let now = self.deps.clock.now();
        let mut tx = self.begin_w(cx).await.map_err(|e| store(&e))?;
        let claimed: Option<Uuid> = sqlx::query_scalar(
            "UPDATE revenue.source SET catalog_expanded_at = $2
             WHERE id = $1 AND status = 'active' AND catalog_expanded_at IS NULL RETURNING id",
        )
        .bind(id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| store(&unavailable(e)))?;
        if claimed.is_none() {
            return Ok(());
        }
        for price in &ids {
            self.request_fetch(
                &mut tx,
                &source,
                StripeObjectKind::Price,
                price,
                "events_pull",
                "",
                None,
                now,
            )
            .await
            .map_err(|e| store(&e))?;
        }
        // Archived prices that were never stored (the earlier backfill listed active prices only)
        // are not among the stored ids: a `price` backfill lists them, in the same transaction.
        self.request_backfill_in(
            &mut tx,
            id,
            &source.warehouse_id,
            Some(vec!["price".to_owned()]),
            None,
            false,
        )
        .await
        .map_err(|e| store(&e))?;
        tx.commit().await.map_err(|e| store(&unavailable(e)))?;
        tracing::info!(source = %source.key, prices = ids.len(), "revenue: catalog re-fetch requested");
        Ok(())
    }
}
