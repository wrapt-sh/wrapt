//! The project backfill and readiness of the Revenue module (ADR-0112 "Migration of existing
//! data", PJ7 plan decisions 1, 6 and 15, scope item 4).
//!
//! `revenue.project_backfill` sets the first project on every source that has none, in batches of
//! [`BATCH`] rows, each in its own short transaction. Only null rows are written, so a finished run
//! updates nothing (idempotent) and a stopped run is continued by calling it again (resumable).
//! It then checks every source against the Stripe account bindings (`ResourceRouter`): a source
//! whose account is bound to another project than the source's own is counted and logged, never
//! moved (a source keeps the project it was backfilled with; an admin resolves the disagreement).
//!
//! The module reports to the rollout gate through [`adoption`]: adopted when no source is left
//! without a project.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};
use wrapt_revenue_api::{MODULE, RevenueError};

use crate::service::unavailable;
use crate::{LateRevenue, RevenueDeps, SCHEMA};

/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "revenue.project_backfill";
/// Rows updated per transaction.
pub const BATCH: i64 = 5_000;

/// What a run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProjectBackfillReport {
    /// Sources given a project.
    pub sources: u64,
    /// Sources whose Stripe account is bound to a different project than the source's.
    pub binding_conflicts: u64,
}

/// Runs the backfill to the end.
///
/// # Errors
/// A store failure or a router failure; the batches committed before it stay.
pub async fn run_project_backfill(
    deps: &RevenueDeps,
    cx: &Ctx,
) -> Result<ProjectBackfillReport, RevenueError> {
    let mut sources = 0_u64;
    loop {
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        // The purge fence (PL7 Revenue): nothing is stamped while it is set.
        crate::fence::ensure_open(&mut tx).await?;
        let done = sqlx::query(
            "UPDATE revenue.source SET project_id = $1 WHERE id IN (
                 SELECT id FROM revenue.source WHERE project_id IS NULL
                 ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(DEFAULT_PROJECT_ID)
        .bind(BATCH)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        if done > 0 {
            crate::dict::enqueue_push_if_bound(
                deps,
                &mut tx,
                crate::dict::DictTable::SourceProject,
            )
            .await?;
        }
        tx.commit().await.map_err(unavailable)?;
        sources += done;
        if i64::try_from(done).unwrap_or(i64::MAX) < BATCH {
            break;
        }
    }
    let mut binding_conflicts = 0_u64;
    if let Some(router) = &deps.router {
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        let rows: Vec<(String, String, Uuid)> = sqlx::query_as(
            "SELECT key, stripe_account_id, project_id FROM revenue.source ORDER BY key",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        for (key, account, project) in rows {
            let bound = router
                .projects_for("stripe_account", &account)
                .await
                .map_err(unavailable)?;
            let own = project;
            if let [only] = bound.as_slice()
                && only.as_uuid() != own
            {
                binding_conflicts += 1;
                tracing::error!(
                    source = %key,
                    "revenue: the Stripe account of a source is bound to another project than the source's"
                );
            }
        }
    }
    Ok(ProjectBackfillReport {
        sources,
        binding_conflicts,
    })
}

struct Backfill(RevenueDeps);

impl JobHandler for Backfill {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("revenue.project_backfill", job.cx().clock().clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_project_backfill(&self.0, &cx) => match result {
                    Ok(report) => {
                        tracing::info!(?report, "revenue project backfill");
                        Ok(())
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "the revenue project backfill failed");
                        Err(JobError::retryable("the project backfill failed"))
                    }
                },
            }
        })
    }
}

/// `revenue.project_backfill` on the maintenance queue.
#[must_use]
pub fn project_backfill_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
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

/// Daily at 03:52 UTC; a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROJECT_BACKFILL_KIND,
        cron: "52 3 * * *",
        timezone: "UTC",
        kind: PROJECT_BACKFILL_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The rollout gate's view of the module: adopted when no source is left without a project. It
/// reads through the late-bound handles (the report is registered before the platform exists);
/// unbound it answers "not ready".
struct Adoption(LateRevenue);

impl Adoption {
    async fn unscoped(&self) -> Result<i64, String> {
        let deps = self
            .0
            .get()
            .ok_or_else(|| "the Revenue module is not composed yet".to_owned())?;
        let cx = Ctx::system("revenue.adoption", deps.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM revenue.source WHERE project_id IS NULL")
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

    /// The column exists (the migration ran) and the backfill left no source without a project.
    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(self.unscoped().await? == 0)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        self.unscoped().await
    }
}

/// The module's report to the rollout gate.
#[must_use]
pub fn adoption(late: LateRevenue) -> Arc<dyn ModuleAdoption> {
    Arc::new(Adoption(late))
}

/// Revenue's guard on `stripe_account` bindings (decision 15): while a source exists on the
/// account, its binding cannot be removed from the source's project and the account cannot be
/// bound to another project.
struct BindingGuard(LateRevenue);

impl BindingGuard {
    async fn project_of_source(&self, account: &str) -> Result<Option<Uuid>, String> {
        let deps = self
            .0
            .get()
            .ok_or_else(|| "the Revenue module is not composed yet".to_owned())?;
        let cx = Ctx::system("revenue.binding_guard", deps.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let project: Option<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM revenue.source WHERE stripe_account_id = $1",
        )
        .bind(account)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let _ = tx.rollback().await;
        Ok(project)
    }
}

#[async_trait]
impl wrapt_projects_api::BindingGuard for BindingGuard {
    fn kind(&self) -> &str {
        "stripe_account"
    }

    async fn blocks_bind(
        &self,
        project: Uuid,
        external_id: &str,
    ) -> Result<Option<String>, String> {
        Ok(self
            .project_of_source(external_id)
            .await?
            .filter(|own| *own != project)
            .map(|_| {
                "a Revenue source of another project exists on this Stripe account".to_owned()
            }))
    }

    async fn blocks_unbind(
        &self,
        project: Uuid,
        external_id: &str,
    ) -> Result<Option<String>, String> {
        Ok(self
            .project_of_source(external_id)
            .await?
            .filter(|own| *own == project)
            .map(|_| "a Revenue source exists on this Stripe account".to_owned()))
    }
}

/// The guard to register with the projects registry (`Projects::binding_guards`).
#[must_use]
pub fn binding_guard(late: LateRevenue) -> Arc<dyn wrapt_projects_api::BindingGuard> {
    Arc::new(BindingGuard(late))
}
