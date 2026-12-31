//! The project backfill and readiness of the A/B tests module (ADR-0112 "Migration of existing
//! data", PJ7 plan decision 1 and scope item 4).
//!
//! `ab.project_backfill` sets the first project on every experiment, flag and layer that has
//! none, in batches of [`BATCH`] rows, each in its own short transaction, and then gives the
//! module's graph entities the same project (`Graph::backfill_project`). Only null rows are
//! written, so a finished run updates nothing (idempotent) and a stopped run is continued by
//! calling it again (resumable).
//!
//! The module reports to the rollout gate through [`adoption`]: adopted when no experiment, flag or
//! layer is left without a project (deleted rows included: they keep a project too).

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_ab_api::{AbError, MODULE};
use wrapt_core::Ctx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

use crate::service::unavailable;
use crate::{AbDeps, SCHEMA};

/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "ab.project_backfill";
/// Rows updated per transaction.
pub const BATCH: i64 = 5_000;

/// What a run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProjectBackfillReport {
    /// Experiments given a project.
    pub experiments: u64,
    /// Flags given a project.
    pub flags: u64,
    /// Layers given a project.
    pub layers: u64,
    /// Graph entities (`AB-` and `FF-`) given a project.
    pub entities: u64,
}

async fn batches(deps: &AbDeps, cx: &Ctx, sql: &'static str) -> Result<u64, AbError> {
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
    deps: &AbDeps,
    cx: &Ctx,
) -> Result<ProjectBackfillReport, AbError> {
    let experiments = batches(
        deps,
        cx,
        "UPDATE experiments.experiment SET project_id = $1 WHERE id IN (
             SELECT id FROM experiments.experiment WHERE project_id IS NULL
             ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .await?;
    let flags = batches(
        deps,
        cx,
        "UPDATE experiments.flag SET project_id = $1 WHERE id IN (
             SELECT id FROM experiments.flag WHERE project_id IS NULL
             ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .await?;
    let layers = batches(
        deps,
        cx,
        "UPDATE experiments.layer SET project_id = $1 WHERE id IN (
             SELECT id FROM experiments.layer WHERE project_id IS NULL
             ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .await?;
    // The graph write runs inside the purge fence (another store's connection is used).
    let fence = crate::fence::hold(&deps.db, cx)
        .await?
        .ok_or(AbError::Disabled)?;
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
        experiments,
        flags,
        layers,
        entities,
    })
}

/// How long the back-fill waits while the purge fence is set.
const IDLE: Duration = Duration::from_secs(60 * 60);

struct Backfill(AbDeps);

impl JobHandler for Backfill {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("ab.project_backfill", job.cx().clock().clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_project_backfill(&self.0, &cx) => match result {
                    Ok(report) => {
                        tracing::info!(?report, "product project backfill");
                        Ok(())
                    }
                    // A plugin purge holds the fence: the job idles until it is enabled again.
                    Err(AbError::Disabled) => Err(JobError::snooze(IDLE)),
                    Err(e) => {
                        tracing::error!(error = %e, "the A/B tests project backfill failed");
                        Err(JobError::retryable("the project backfill failed"))
                    }
                },
            }
        })
    }
}

/// `ab.project_backfill` on the maintenance queue.
#[must_use]
pub fn project_backfill_job(deps: AbDeps) -> (JobSpec, Arc<dyn JobHandler>) {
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

/// Daily at 03:47 UTC; a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROJECT_BACKFILL_KIND,
        cron: "47 3 * * *",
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
pub struct LateAbAdoption(Arc<OnceLock<AbDeps>>);

impl LateAbAdoption {
    /// An unbound slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the handles; the first binding wins.
    pub fn bind(&self, deps: AbDeps) {
        let _ = self.0.set(deps);
    }
}

/// The rollout gate's view of the module: adopted when no row is left without a project.
struct Adoption(LateAbAdoption);

impl Adoption {
    async fn unscoped(&self) -> Result<i64, String> {
        let deps = self
            .0
            .0
            .get()
            .ok_or_else(|| "the A/B tests module is not composed yet".to_owned())?;
        let cx = Ctx::system("ab.adoption", deps.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let count: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM experiments.experiment WHERE project_id IS NULL)
                  + (SELECT count(*) FROM experiments.flag WHERE project_id IS NULL)
                  + (SELECT count(*) FROM experiments.layer WHERE project_id IS NULL)",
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
pub fn adoption(late: LateAbAdoption) -> Arc<dyn ModuleAdoption> {
    Arc::new(Adoption(late))
}
