//! Maintenance jobs of the graph (plan D15): the nightly consistency check and the placeholder
//! for the mention re-derivation (F-25). KR10 registers them; this crate does not.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::{Graph, GraphError, RegistrySource};

/// The consistency job's kind and its schedule's name.
pub const CONSISTENCY_KIND: &str = "graph.consistency";
/// The placeholder job's kind.
pub const MENTIONS_REDERIVE_KIND: &str = "graph.mentions.rederive";
/// The queue both run on.
pub const QUEUE: &str = "maintenance";

struct Consistency {
    graph: Graph,
    sources: Box<dyn Fn() -> Vec<Arc<dyn RegistrySource>> + Send + Sync>,
}

impl JobHandler for Consistency {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let report = self
                .graph
                .check_consistency(cx.db(), cx.cx(), &(self.sources)())
                .await
                .map_err(|_| {
                    JobError::retryable("the consistency check could not read the registry")
                })?;
            let sum = |f: fn(&crate::ModuleConsistency) -> usize| {
                report.modules.iter().map(f).sum::<usize>()
            };
            tracing::info!(
                modules = report.modules.len(),
                checked = report.checked(),
                missing = sum(|m| m.missing.len()),
                mismatched = sum(|m| m.mismatched.len()),
                orphaned = sum(|m| m.orphaned.len()),
                "graph consistency check finished"
            );
            Ok(())
        })
    }
}

/// The `graph.consistency` kind and its handler, which checks `sources` with
/// [`Graph::check_consistency`]. It asks for them at every run, because plugins come and go. For `Jobs::builder().job_kind(..)`. Differences are logged, not
/// failures: the job completes unless the check itself fails.
#[must_use]
pub fn consistency_job(
    graph: Graph,
    sources: impl Fn() -> Vec<Arc<dyn RegistrySource>> + Send + Sync + 'static,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CONSISTENCY_KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Consistency {
            graph,
            sources: Box::new(sources),
        }),
    )
}

/// The nightly schedule of the check: 03:41 UTC, run once after a missed fire, never overlapping.
#[must_use]
pub fn consistency_schedule() -> StaticSchedule {
    StaticSchedule {
        name: CONSISTENCY_KIND,
        cron: "41 3 * * *",
        timezone: "UTC",
        kind: CONSISTENCY_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

struct MentionsRederive;

impl JobHandler for MentionsRederive {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            tracing::debug!("graph.mentions.rederive is a placeholder (F-25); nothing to do");
            Ok(())
        })
    }
}

/// The placeholder for F-25 (ADR-0008): the job kind `graph.mentions.rederive` is registered so
/// the kind exists and can be enqueued, but it does nothing yet and has no schedule.
///
/// The real re-derivation (after an auto-detect prefix is added, `mention:*` links must be
/// re-derived from the text of existing entities) must run **asynchronously**, in batches from
/// this job, and under [`Access::System`](crate::Access::System): it derives links the system
/// owns, so it must not apply a viewer's read check, and it must never run inside a request.
#[must_use]
pub fn mentions_rederive_job() -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: MENTIONS_REDERIVE_KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(MentionsRederive),
    )
}

/// The default number of rows [`Graph::backfill_project`] updates per transaction.
pub const BACKFILL_BATCH: usize = 5_000;

impl Graph {
    /// How many entities still have no project: the rollout gate's readiness of `graph.entity`
    /// (ADR-0112 "Rollout gate": done when it is zero).
    ///
    /// # Errors
    /// A database failure.
    pub async fn count_unscoped(
        &self,
        db: &wrapt_db::Db,
        cx: &wrapt_core::Ctx,
    ) -> Result<i64, GraphError> {
        let mut tx = wrapt_db::Tx::begin(db, crate::SCHEMA, cx).await?;
        let n = sqlx::query_scalar!("SELECT count(*) FROM graph.entity WHERE project_id IS NULL")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n.unwrap_or(0))
    }

    /// As [`count_unscoped`](Self::count_unscoped), for the entities of one module: a module's
    /// readiness report to the rollout gate (ADR-0112). It runs as the role of `schema`, the
    /// caller's own.
    ///
    /// # Errors
    /// A database failure.
    pub async fn count_unscoped_in(
        &self,
        db: &wrapt_db::Db,
        schema: wrapt_db::Schema,
        cx: &wrapt_core::Ctx,
        module: &str,
    ) -> Result<i64, GraphError> {
        let mut tx = wrapt_db::Tx::begin(db, schema, cx).await?;
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM graph.entity WHERE project_id IS NULL AND module = $1",
        )
        .bind(module)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// How many entities of `modules` still have no project (empty: every module): a module's
    /// own share of the rollout gate (ADR-0112 "Rollout gate"). It runs as the role of `schema`,
    /// the caller's own.
    ///
    /// # Errors
    /// A database failure.
    pub async fn count_unscoped_in_modules(
        &self,
        db: &wrapt_db::Db,
        schema: wrapt_db::Schema,
        cx: &wrapt_core::Ctx,
        modules: &[String],
    ) -> Result<i64, GraphError> {
        let mut tx = wrapt_db::Tx::begin(db, schema, cx).await?;
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM graph.entity WHERE project_id IS NULL \
             AND (cardinality($1::text[]) = 0 OR module = ANY($1))",
        )
        .bind(modules)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// Gives the entities of retired modules the project `project_id` (ADR-0003 "Retiring a
    /// schema", ADR-0112 "Rollout gate"). A retired module (Samples) left its `graph.entity`
    /// rows behind and no backfill job of any live module will ever stamp them, so the gate would
    /// wait for them forever. A module is retired when the registry of this process no longer
    /// holds it and no installed plugin brings it; workspace-level modules ([`WORKSPACE_LEVEL_MODULES`](crate::sql::WORKSPACE_LEVEL_MODULES))
    /// keep their null project. Rows are updated in batches of [`BACKFILL_BATCH`], each in its own
    /// short transaction, so a stopped run is resumed by calling it again. Only `project_id` is
    /// written, rows already set are never rewritten, and a second run updates nothing. Returns the number of rows updated.
    ///
    /// # Errors
    /// A database failure.
    pub async fn backfill_retired_project(
        &self,
        db: &wrapt_db::Db,
        cx: &wrapt_core::Ctx,
        project_id: uuid::Uuid,
    ) -> Result<u64, GraphError> {
        let mut keep: Vec<String> = self
            .registry()
            .modules()
            .iter()
            .chain(self.registry().plugins())
            .map(|m| m.module.to_owned())
            .collect();
        keep.extend(
            crate::sql::WORKSPACE_LEVEL_MODULES
                .iter()
                .map(|m| (*m).to_owned()),
        );
        let size = i64::try_from(BACKFILL_BATCH)
            .map_err(|_| GraphError::Invalid("batch size out of range".into()))?;
        let mut total = 0_u64;
        loop {
            let mut tx = wrapt_db::Tx::begin(db, crate::SCHEMA, cx).await?;
            let done = sqlx::query(
                "UPDATE graph.entity SET project_id = $1 WHERE id IN (\
                 SELECT id FROM graph.entity WHERE project_id IS NULL \
                 AND NOT (module = ANY($2)) ORDER BY id LIMIT $3 FOR UPDATE SKIP LOCKED)",
            )
            .bind(project_id)
            .bind(&keep)
            .bind(size)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
            total += done;
            if done < size.unsigned_abs() {
                return Ok(total);
            }
        }
    }

    /// Sets `graph.entity.project_id` to `project_id` on rows where it is still null, in
    /// batches of `batch` rows (0 means [`BACKFILL_BATCH`]), each batch in its own short
    /// transaction (ADR-0003, ADR-0112: a backfill is a batched function, not migration SQL).
    /// `modules` limits the rows to those module ids (empty: every module). The transactions run as
    /// the role of `schema`, the caller's own.
    ///
    /// Only `project_id` is written: keys, titles, states and counts do not change. The function
    /// is idempotent (a finished backfill updates nothing) and resumable (a failed or stopped
    /// run is continued by calling it again; rows already set are never rewritten). Returns the
    /// number of rows updated by this call.
    ///
    /// # Errors
    /// A database failure; the batches committed before it stay.
    #[tracing::instrument(skip_all, fields(project = %project_id, batch))]
    pub async fn backfill_project(
        &self,
        db: &wrapt_db::Db,
        schema: wrapt_db::Schema,
        cx: &wrapt_core::Ctx,
        project_id: uuid::Uuid,
        modules: &[String],
        batch: usize,
    ) -> Result<u64, GraphError> {
        let size = i64::try_from(if batch == 0 { BACKFILL_BATCH } else { batch })
            .map_err(|_| GraphError::Invalid("batch size out of range".into()))?;
        let mut total = 0_u64;
        loop {
            let mut tx = wrapt_db::Tx::begin(db, schema.clone(), cx).await?;
            let done = sqlx::query!(
                "UPDATE graph.entity SET project_id = $1 WHERE id IN (\
                 SELECT id FROM graph.entity WHERE project_id IS NULL \
                 AND (cardinality($2::text[]) = 0 OR module = ANY($2)) \
                 ORDER BY id LIMIT $3 FOR UPDATE SKIP LOCKED)",
                project_id,
                modules,
                size,
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
            total += done;
            if done < size.unsigned_abs() {
                return Ok(total);
            }
        }
    }
}
