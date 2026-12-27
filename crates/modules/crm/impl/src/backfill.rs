//! The project backfill of the crm roots (ADR-0112, PJ6 T2): rows written before `project_id`
//! existed take the first project (Default), and so do the module's graph entities
//! (`Graph::backfill_project`).
//!
//! A batched, resumable, idempotent job rather than migration SQL (ADR-0003): each batch is one short
//! transaction over [`BATCH`] rows whose column is still null (`FOR UPDATE SKIP LOCKED`), so a rerun
//! after an interrupt continues where it stopped and a finished run writes nothing. Only
//! `project_id` is written: keys, titles, states and counts do not change. Nothing reads the column
//! yet, so the backfill changes no behaviour.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::{AssertSqlSafe, query_scalar};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx, TxOptions};
use wrapt_graph::Graph;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::SCHEMA;

/// Rows updated per transaction (ADR-0112).
pub const BATCH: usize = 5_000;
/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "crm.project_backfill";

/// The tables that carry their own `project_id` (see `project_tables.toml`).
pub(crate) const ROOTS: &[&str] = &[
    "pipeline",
    "company",
    "company_domain",
    "person",
    "person_email",
    "custom_field_def",
    "web_day_asof",
    "signal_rule",
];
/// The tables whose rows are graph entities with the same id.
const ENTITY_TABLES: &[&str] = &["company", "person", "deal"];

const QUEUE: &str = "maintenance";
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(60);

fn storage(error: impl std::fmt::Display) -> String {
    format!("storage: {error}")
}

/// What a backfill run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// Rows of the module's own tables written by this call.
    pub rows: u64,
    /// Graph entities written by this call.
    pub entities: u64,
    /// Whether the run reached the end; false when it was cancelled first.
    pub done: bool,
}

/// Sets the first project on the module's null rows. Cheap to clone.
#[derive(Clone)]
pub struct CrmProjectBackfill {
    db: Db,
    graph: Graph,
}

impl std::fmt::Debug for CrmProjectBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmProjectBackfill").finish_non_exhaustive()
    }
}

impl CrmProjectBackfill {
    /// A backfill over `db`, writing entity projects through `graph`.
    #[must_use]
    pub const fn new(db: Db, graph: Graph) -> Self {
        Self { db, graph }
    }

    async fn begin(&self, cx: &Ctx, graph: bool) -> Result<Tx, String> {
        let schema = if graph { wrapt_graph::SCHEMA } else { SCHEMA };
        let mut tx = Tx::begin_with(
            &self.db,
            schema,
            cx,
            TxOptions {
                statement_timeout: Some(STATEMENT_TIMEOUT),
            },
        )
        .await
        .map_err(storage)?;
        // A plugin purge in progress deletes the rows this would update (ADR-0115): stop.
        if !graph && crate::fence::is_set(&mut tx).await.map_err(storage)? {
            return Err("the crm purge fence is set".to_owned());
        }
        Ok(tx)
    }

    /// Sets the first project on every null row, `batch` rows per transaction (0 means [`BATCH`]),
    /// tables first, then the graph entities. `cancelled` is asked before each batch of the module's
    /// own tables; when it turns true the run stops with `done` false and a later call continues.
    ///
    /// # Errors
    /// A storage failure, to retry; the batches committed before it stay.
    pub async fn backfill(
        &self,
        cx: &Ctx,
        batch: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Progress, String> {
        let size = if batch == 0 { BATCH } else { batch };
        let limit = i64::try_from(size).map_err(storage)?;
        let mut progress = Progress::default();
        for table in ROOTS {
            loop {
                if cancelled() {
                    return Ok(progress);
                }
                let mut tx = self.begin(cx, false).await?;
                let done = sqlx::query(AssertSqlSafe(format!(
                    "UPDATE crm.{table} SET project_id = $1 WHERE ctid IN (\
                     SELECT ctid FROM crm.{table} WHERE project_id IS NULL \
                     LIMIT $2 FOR UPDATE SKIP LOCKED)"
                )))
                .bind(DEFAULT_PROJECT_ID)
                .bind(limit)
                .execute(&mut *tx)
                .await
                .map_err(storage)?
                .rows_affected();
                tx.commit().await.map_err(storage)?;
                progress.rows += done;
                if done < limit.unsigned_abs() {
                    break;
                }
            }
        }
        if cancelled() {
            return Ok(progress);
        }
        progress.entities = self
            .graph
            .backfill_project(
                &self.db,
                cx,
                DEFAULT_PROJECT_ID,
                // People and companies belong to the Directory since release R2 (DR5b) but are
                // still counted through the CRM's tables, so their graph rows are filled here too.
                &[crate::MODULE.to_owned(), "directory".to_owned()],
                size,
            )
            .await
            .map_err(storage)?;
        progress.done = true;
        Ok(progress)
    }

    /// How many of the module's own rows still have no project.
    ///
    /// # Errors
    /// A storage failure.
    pub async fn count_rows(&self, cx: &Ctx) -> Result<i64, String> {
        let mut tx = self.begin(cx, false).await?;
        let mut total = 0;
        for table in ROOTS {
            let n: i64 = query_scalar(AssertSqlSafe(format!(
                "SELECT count(*) FROM crm.{table} WHERE project_id IS NULL"
            )))
            .fetch_one(&mut *tx)
            .await
            .map_err(storage)?;
            total += n;
        }
        let _ = tx.rollback().await;
        Ok(total)
    }

    /// How many of the module's graph entities still have no project. The module reads its own ids
    /// and asks the graph (`Graph::projects_of`), one short transaction each, never both at once.
    ///
    /// # Errors
    /// A storage or graph failure.
    pub async fn count_entities(&self, cx: &Ctx) -> Result<i64, String> {
        let limit = i64::try_from(BATCH).map_err(storage)?;
        let mut total = 0;
        for table in ENTITY_TABLES {
            let mut after: Option<Uuid> = None;
            loop {
                let mut tx = self.begin(cx, false).await?;
                let ids: Vec<Uuid> = query_scalar(AssertSqlSafe(format!(
                    "SELECT id FROM crm.{table} WHERE ($1::uuid IS NULL OR id > $1) \
                     ORDER BY id LIMIT $2"
                )))
                .bind(after)
                .bind(limit)
                .fetch_all(&mut *tx)
                .await
                .map_err(storage)?;
                let _ = tx.rollback().await;
                let Some(last) = ids.last().copied() else {
                    break;
                };
                let mut gtx = self.begin(cx, true).await?;
                let known = self.graph.projects_of(&mut gtx, &ids).await;
                let _ = gtx.rollback().await;
                total += i64::try_from(
                    known
                        .map_err(storage)?
                        .values()
                        .filter(|p| p.is_none())
                        .count(),
                )
                .map_err(storage)?;
                after = Some(last);
            }
        }
        Ok(total)
    }
}

struct Handler {
    graph: Graph,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let job = CrmProjectBackfill::new(cx.db().clone(), self.graph.clone());
            match job
                .backfill(cx.cx(), 0, || cx.cancelled().is_cancelled())
                .await
            {
                Ok(p) if p.done => {
                    tracing::info!(
                        rows = p.rows,
                        entities = p.entities,
                        "crm project backfill done"
                    );
                    Ok(())
                }
                Ok(_) => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `crm.project_backfill` kind and its handler (idempotent, so a retry repeats cheap
/// batches).
#[must_use]
pub fn project_backfill_job(graph: Graph) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_BACKFILL_KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler { graph }),
    )
}

/// Daily at 3:37 UTC after the platform backfills; a missed fire runs once, a running job is
/// not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROJECT_BACKFILL_KIND,
        cron: "37 3 * * *",
        timezone: "UTC",
        kind: PROJECT_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
