//! The backfill of `crm.deal_price.source_id` (PJ8h T4, ADR-0112 "PJ8h notes"): a snapshot written
//! before the column existed (or by the previous binary) carries the source key only. The key is
//! unique per project, so each row resolves it through its deal's project and stores the source row
//! id the catalog answers with.
//!
//! A batched, resumable, idempotent job (ADR-0003): a batch reads up to [`BATCH`] rows whose id is
//! still null after the last one it saw, resolves them against the catalog outside any transaction,
//! and writes the ids in one short transaction guarded by the row still having no id and the same
//! key and price. A row the catalog cannot resolve (the price is gone, the key is not in the deal's
//! project) keeps no id and is passed over; the refresh by key still serves it. A rerun after an
//! interrupt continues; a finished run writes nothing.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::{CrmDeps, SCHEMA, service::Service};

/// Rows resolved per transaction.
pub const BATCH: usize = 500;
/// The job kind and the schedule's name.
pub const DEAL_PRICE_SOURCE_BACKFILL_KIND: &str = "crm.deal_price_source_backfill";

fn storage(error: impl std::fmt::Debug) -> String {
    format!("storage: {error:?}")
}

/// What a backfill run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DealPriceSourceProgress {
    /// Rows that took a source id in this call.
    pub rows: u64,
    /// Whether the run reached the end; false when it was cancelled first.
    pub done: bool,
}

/// Fills `deal_price.source_id` from the key through each deal's project.
#[derive(Clone)]
pub struct DealPriceSourceBackfill {
    service: Service,
}

impl std::fmt::Debug for DealPriceSourceBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DealPriceSourceBackfill")
            .finish_non_exhaustive()
    }
}

struct Pending {
    deal_id: Uuid,
    source_key: String,
    price_id: String,
    currency: String,
    project: Uuid,
}

impl DealPriceSourceBackfill {
    /// A backfill over the module's dependencies.
    #[must_use]
    pub fn new(deps: CrmDeps) -> Self {
        Self {
            service: Service::new(deps),
        }
    }

    /// Resolves every old snapshot, `batch` rows at a time (0 means [`BATCH`]). `cancelled` is
    /// asked before each batch; when it turns true the run stops with `done` false and a later
    /// call continues.
    ///
    /// # Errors
    /// A storage or catalog failure (the catalog down), to retry; the batches committed before it
    /// stay.
    pub async fn run(
        &self,
        cx: &Ctx,
        batch: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<DealPriceSourceProgress, String> {
        let size = if batch == 0 { BATCH } else { batch };
        let limit = i64::try_from(size).map_err(storage)?;
        let mut progress = DealPriceSourceProgress::default();
        let mut after = Uuid::nil();
        loop {
            if cancelled() {
                return Ok(progress);
            }
            let pending = self.pending(cx, after, limit).await?;
            let Some(last) = pending.last().map(|p| p.deal_id) else {
                progress.done = true;
                return Ok(progress);
            };
            after = last;
            let fetched = pending.len();
            let mut resolved = Vec::new();
            for row in pending {
                match self
                    .service
                    .read_price_in_project(
                        cx,
                        row.project,
                        &row.source_key,
                        &row.price_id,
                        &row.currency,
                    )
                    .await
                {
                    Ok(price) => {
                        if let Some(id) = price.source_id {
                            resolved.push((row, id));
                        }
                    }
                    // Gone, ambiguous or not reachable: passed over, the key refresh serves it.
                    Err(wrapt_crm_api::CrmError::Unavailable) => {
                        return Err("the price catalog is unavailable".to_owned());
                    }
                    Err(_) => {}
                }
            }
            progress.rows += self.write(cx, &resolved).await?;
            if fetched < size {
                progress.done = true;
                return Ok(progress);
            }
        }
    }

    async fn pending(&self, cx: &Ctx, after: Uuid, limit: i64) -> Result<Vec<Pending>, String> {
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, cx)
            .await
            .map_err(storage)?;
        let rows = sqlx::query(
            "SELECT p.deal_id, p.source_key, p.stripe_price_id, p.currency, pl.project_id \
             FROM crm.deal_price p JOIN crm.deal d ON d.id = p.deal_id \
             JOIN crm.pipeline pl ON pl.id = d.pipeline_id \
             WHERE p.source_id IS NULL AND p.deal_id > $1 ORDER BY p.deal_id LIMIT $2",
        )
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        let _ = tx.rollback().await;
        rows.iter()
            .map(|r| {
                Ok(Pending {
                    deal_id: r.try_get("deal_id")?,
                    source_key: r.try_get("source_key")?,
                    price_id: r.try_get("stripe_price_id")?,
                    currency: r.try_get("currency")?,
                    project: r
                        .try_get::<Option<Uuid>, _>("project_id")?
                        .unwrap_or(DEFAULT_PROJECT_ID),
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(storage)
    }

    async fn write(&self, cx: &Ctx, resolved: &[(Pending, Uuid)]) -> Result<u64, String> {
        if resolved.is_empty() {
            return Ok(0);
        }
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, cx)
            .await
            .map_err(storage)?;
        if crate::fence::is_set(&mut tx).await.map_err(storage)? {
            return Err("the crm purge fence is set".to_owned());
        }
        let mut written = 0;
        for (row, id) in resolved {
            written += sqlx::query(
                "UPDATE crm.deal_price SET source_id = $2 WHERE deal_id = $1 AND source_id IS NULL \
                 AND source_key = $3 AND stripe_price_id = $4",
            )
            .bind(row.deal_id)
            .bind(id)
            .bind(&row.source_key)
            .bind(&row.price_id)
            .execute(&mut *tx)
            .await
            .map_err(storage)?
            .rows_affected();
        }
        tx.commit().await.map_err(storage)?;
        Ok(written)
    }
}

struct Handler {
    job: DealPriceSourceBackfill,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            // Bookkeeping like the project backfill: it runs while the module is off.
            let system = Ctx::system(
                DEAL_PRICE_SOURCE_BACKFILL_KIND,
                self.job.service.deps.clock.clone(),
            );
            match self
                .job
                .run(&system, 0, || cx.cancelled().is_cancelled())
                .await
            {
                Ok(p) if p.done => {
                    tracing::info!(rows = p.rows, "crm deal price source backfill done");
                    Ok(())
                }
                Ok(_) => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `crm.deal_price_source_backfill` kind and its handler (idempotent, so a retry repeats cheap
/// batches).
#[must_use]
pub fn deal_price_source_backfill_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DEAL_PRICE_SOURCE_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler {
            job: DealPriceSourceBackfill::new(deps),
        }),
    )
}

/// Daily at 3:47 UTC, after the project backfills; a missed fire runs once, a running job is not
/// doubled.
#[must_use]
pub fn deal_price_source_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DEAL_PRICE_SOURCE_BACKFILL_KIND,
        cron: "47 3 * * *",
        timezone: "UTC",
        kind: DEAL_PRICE_SOURCE_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
