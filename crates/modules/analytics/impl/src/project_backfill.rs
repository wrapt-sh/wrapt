//! The project backfill and readiness of the analytics module (ADR-0112 "Migration of existing
//! data", PJ7 plan decision 1 and scope item 4).
//!
//! `analytics.project_backfill` sets the first project on every property and annotation that has
//! none (an annotation takes its namespace's owning project when it has one), in batches of
//! [`BATCH`] rows, each in its own short transaction, and then gives the module's graph entities
//! the same project (`Graph::backfill_project`). Only null rows are written, so a finished run
//! updates nothing (idempotent) and a stopped run is continued by calling it again (resumable).
//!
//! The module reports to the rollout gate through [`adoption`] (`analytics`, counting properties
//! and annotations) and [`property_adoption`] (properties only: Web has no root table and its
//! rows are scoped by property).

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::Ctx;
use wrapt_jobs::{JobHandler, JobSpec, StaticSchedule};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

use crate::SCHEMA;
use crate::dedupe::{job, schedule};
use crate::service::{AnalyticsDeps, unavailable};

/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "analytics.project_backfill";
/// Rows updated per transaction.
pub const BATCH: i64 = 5_000;
/// The graph modules whose entities this module owns: the module id of its graph registrations
/// (`GRAPH_MODULE`, metrics, annotations and event definitions) and its own name.
const GRAPH_MODULES: [&str; 2] = ["analytics", crate::GRAPH_MODULE];

/// What a run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProjectBackfillReport {
    /// Properties given a project.
    pub properties: u64,
    /// Annotations given a project.
    pub annotations: u64,
    /// Graph entities given a project.
    pub entities: u64,
}

async fn batches(deps: &AnalyticsDeps, cx: &Ctx, sql: &'static str) -> Result<u64, AnalyticsError> {
    let mut total = 0_u64;
    loop {
        let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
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
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<ProjectBackfillReport, AnalyticsError> {
    let properties = batches(
        deps,
        cx,
        "UPDATE analytics.property SET project_id = $1 WHERE id IN (
             SELECT id FROM analytics.property WHERE project_id IS NULL
             ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .await?;
    let annotations = batches(
        deps,
        cx,
        "UPDATE analytics.annotation a SET project_id = coalesce(
             (SELECT p.project_id FROM analytics.property p
               WHERE p.namespace = a.namespace AND p.project_id IS NOT NULL
               ORDER BY p.id LIMIT 1), $1)
          WHERE a.id IN (SELECT id FROM analytics.annotation WHERE project_id IS NULL
                          ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .await?;
    let modules: Vec<String> = GRAPH_MODULES.iter().map(|m| (*m).to_owned()).collect();
    let entities = deps
        .graph
        .backfill_project(&deps.db, crate::SCHEMA, cx, DEFAULT_PROJECT_ID, &modules, 0)
        .await
        .map_err(unavailable)?;
    Ok(ProjectBackfillReport {
        properties,
        annotations,
        entities,
    })
}

/// `analytics.project_backfill` on the maintenance queue.
#[must_use]
pub fn project_backfill_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(
        deps,
        PROJECT_BACKFILL_KIND,
        std::time::Duration::from_secs(30 * 60),
        |d, cx| {
            Box::pin(async move {
                let report = run_project_backfill(d, cx).await?;
                tracing::info!(?report, "analytics project backfill");
                Ok(())
            })
        },
    )
}

/// Daily at 03:41 UTC; a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    schedule(PROJECT_BACKFILL_KIND, "41 3 * * *")
}

/// The module's handles, bound after composition: the adoption reports are registered before the
/// platform exists, so they read the database through this slot (the job factory binds it).
/// Unbound, the reports answer "not ready".
#[derive(Clone, Default)]
pub struct LateAnalytics(Arc<std::sync::OnceLock<AnalyticsDeps>>);

impl LateAnalytics {
    /// An unbound slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the handles; the first binding wins.
    pub fn bind(&self, deps: AnalyticsDeps) {
        let _ = self.0.set(deps);
    }
}

/// The rollout gate's view of the module: adopted when no row is left without a project.
struct Adoption {
    late: LateAnalytics,
    module: &'static str,
    annotations: bool,
}

impl Adoption {
    async fn unscoped(&self) -> Result<i64, String> {
        let deps = self
            .late
            .0
            .get()
            .ok_or_else(|| "the analytics module is not composed yet".to_owned())?;
        let cx = Ctx::system("analytics.adoption", deps.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let properties: i64 =
            sqlx::query_scalar("SELECT count(*) FROM analytics.property WHERE project_id IS NULL")
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        let annotations: i64 = if self.annotations {
            sqlx::query_scalar("SELECT count(*) FROM analytics.annotation WHERE project_id IS NULL")
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| e.to_string())?
        } else {
            0
        };
        let _ = tx.rollback().await;
        Ok(properties + annotations)
    }
}

#[async_trait]
impl ModuleAdoption for Adoption {
    fn module(&self) -> &str {
        self.module
    }

    /// The columns exist (the migration ran) and the backfill left no row without a project.
    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(self.unscoped().await? == 0)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        self.unscoped().await
    }
}

/// The `analytics` module's report to the rollout gate: properties and annotations.
#[must_use]
pub fn adoption(late: LateAnalytics) -> Arc<dyn ModuleAdoption> {
    Arc::new(Adoption {
        late,
        module: "analytics",
        annotations: true,
    })
}

/// The report of the properties alone (the anchor of Web Analytics' rows): the `web` module's
/// adoption reports through it.
#[must_use]
pub fn property_adoption(late: LateAnalytics) -> Arc<dyn ModuleAdoption> {
    Arc::new(Adoption {
        late,
        module: "analytics.properties",
        annotations: false,
    })
}
