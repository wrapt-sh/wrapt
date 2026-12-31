//! The project backfill and readiness of the product module (ADR-0112 "Migration of existing
//! data", PJ7 plan decision 1 and scope item 4).
//!
//! `product.project_backfill` sets the first project on every dashboard and saved insight that has
//! none, in batches of [`BATCH`] rows, each in its own short transaction, and then gives the
//! module's graph entities the same project (`Graph::backfill_project`). Only null rows are
//! written, so a finished run updates nothing (idempotent) and a stopped run is continued by
//! calling it again (resumable).
//!
//! The module reports to the rollout gate through [`adoption`]: adopted when no dashboard or
//! insight is left without a project.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_product_api::{MODULE, ProductError};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

use crate::SCHEMA;
use crate::service::{ProductDeps, unavailable};

/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "product.project_backfill";
/// How long a job waits while a plugin purge holds the fence.
const IDLE: Duration = Duration::from_secs(60 * 60);
/// Rows updated per transaction.
pub const BATCH: i64 = 5_000;

/// What a run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProjectBackfillReport {
    /// Dashboards given a project.
    pub dashboards: u64,
    /// Saved insights given a project.
    pub insights: u64,
    /// Graph entities given a project.
    pub entities: u64,
}

async fn batches(deps: &ProductDeps, cx: &Ctx, sql: &'static str) -> Result<u64, ProductError> {
    let mut total = 0_u64;
    loop {
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        // A plugin purge in progress: nothing is written (PL7).
        crate::fence::ensure_open(&mut tx).await?;
        let done = sqlx::query(sql)
            .bind(DEFAULT_PROJECT_ID)
            .bind(BATCH)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        total += done;
        if i64::try_from(done).unwrap_or(i64::MAX) < BATCH {
            return Ok(total);
        }
    }
}

/// Runs the backfill to the end.
///
/// # Errors
/// A store failure; the batches committed before it stay.
pub async fn run_project_backfill(
    deps: &ProductDeps,
    cx: &Ctx,
) -> Result<ProjectBackfillReport, ProductError> {
    let dashboards = batches(
        deps,
        cx,
        "UPDATE product.dashboard SET project_id = $1 WHERE id IN (
             SELECT id FROM product.dashboard WHERE project_id IS NULL
             ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .await?;
    let insights = batches(
        deps,
        cx,
        "UPDATE product.saved_insight SET project_id = $1 WHERE id IN (
             SELECT id FROM product.saved_insight WHERE project_id IS NULL
             ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .await?;
    // The graph write runs inside the purge fence (another store's connection is used).
    let fence = crate::fence::hold(&deps.db, cx)
        .await?
        .ok_or(ProductError::Disabled)?;
    let entities = deps
        .graph
        .backfill_project(
            &deps.db,
            crate::SCHEMA,
            cx,
            DEFAULT_PROJECT_ID,
            &[MODULE.to_owned()],
            0,
        )
        .await;
    fence.release().await?;
    let entities = entities.map_err(unavailable)?;
    Ok(ProjectBackfillReport {
        dashboards,
        insights,
        entities,
    })
}

struct Backfill(ProductDeps);

impl JobHandler for Backfill {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("product.project_backfill", job.cx().clock().clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_project_backfill(&self.0, &cx) => match result {
                    Ok(report) => {
                        tracing::info!(?report, "product project backfill");
                        Ok(())
                    }
                    // A plugin purge holds the fence: the job idles until it is enabled again.
                    Err(ProductError::Disabled) => Err(JobError::Snooze(IDLE)),
                    Err(e) => {
                        tracing::error!(error = %e, "the product project backfill failed");
                        Err(JobError::retryable("the project backfill failed"))
                    }
                },
            }
        })
    }
}

/// `product.project_backfill` on the maintenance queue.
#[must_use]
pub fn project_backfill_job(deps: ProductDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 1,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Backfill(deps)),
    )
}

/// Daily at 03:43 UTC; a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROJECT_BACKFILL_KIND,
        cron: "43 3 * * *",
        timezone: "UTC",
        kind: PROJECT_BACKFILL_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The module's handles, bound after composition: the adoption report is registered before the
/// platform exists, so it reads the database through this slot (the job factory binds it).
/// Unbound, the report answers "not ready".
#[derive(Clone, Default)]
pub struct LateProduct(Arc<OnceLock<(ProductDeps, Arc<dyn Clock>)>>);

impl LateProduct {
    /// An unbound slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the handles; the first binding wins.
    pub fn bind(&self, deps: ProductDeps, clock: Arc<dyn Clock>) {
        let _ = self.0.set((deps, clock));
    }
}

/// The rollout gate's view of the module: adopted when no row is left without a project.
struct Adoption(LateProduct);

impl Adoption {
    async fn unscoped(&self) -> Result<i64, String> {
        let (deps, clock) = self
            .0
            .0
            .get()
            .ok_or_else(|| "the product module is not composed yet".to_owned())?;
        let cx = Ctx::system("product.adoption", clock.clone());
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let count: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM product.dashboard WHERE project_id IS NULL)
                  + (SELECT count(*) FROM product.saved_insight WHERE project_id IS NULL)",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let _ = tx.rollback().await;
        Ok(count)
    }
}

#[async_trait]
impl ModuleAdoption for Adoption {
    fn module(&self) -> &str {
        MODULE
    }

    /// The columns exist (the migration ran) and the backfill left no row without a project.
    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(self.unscoped().await? == 0)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        self.unscoped().await
    }
}

/// The `product` module's report to the rollout gate.
#[must_use]
pub fn adoption(late: LateProduct) -> Arc<dyn ModuleAdoption> {
    Arc::new(Adoption(late))
}
