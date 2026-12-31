//! The project sync (ADR-0112, PJ1b plan decision 16): copies `graph.entity.project_id` into the
//! documents of `search.document` that were indexed before the column existed (or before a
//! module's own graph backfill), and counts the documents whose copy differs from the graph.
//!
//! Both walk the documents by entity id in batches of [`BATCH`], one short transaction per step,
//! and never hold a search and a graph connection at once. The copy is idempotent (a row that
//! already matches is not written) and resumable: [`ProjectSync::sync_batch`] takes the last
//! entity id of the previous batch. The activation gate calls [`ProjectSync::mismatches`]: a
//! search copy made before a module's graph rows had their project is caught by it.
//!
//! An entity the graph does not know (its documents wait for the backfill's cleanup) is skipped:
//! there is no project to copy and no truth to disagree with.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::{query, query_scalar};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx, TxOptions};
use wrapt_graph::Graph;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;
use crate::backfill::QUEUE;
use crate::indexer::IndexError;

/// Entities handled per batch (plan decision 16).
pub const BATCH: i64 = 5_000;
/// The job kind.
pub const PROJECT_SYNC_JOB_KIND: &str = "search.project_sync";

const STATEMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// What one batch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncBatch {
    /// The last entity id of the batch, to resume after; `None` when no entity was left.
    pub last: Option<Uuid>,
    /// Entities of the batch the graph knows.
    pub entities: u64,
    /// Documents whose copy was written (sync) or found different (count).
    pub documents: u64,
}

/// The totals of a full run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// Entities seen.
    pub entities: u64,
    /// Documents whose copy was written.
    pub updated: u64,
}

/// Copies and checks `search.document.project_id` and `shared_project_ids` against the graph. Cheap to clone.
#[derive(Clone)]
pub struct ProjectSync {
    db: Db,
    graph: Graph,
}

impl std::fmt::Debug for ProjectSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectSync").finish_non_exhaustive()
    }
}

impl ProjectSync {
    /// A sync over `db`, reading projects through `graph`.
    #[must_use]
    pub const fn new(db: Db, graph: Graph) -> Self {
        Self { db, graph }
    }

    async fn begin(&self, cx: &Ctx, graph: bool) -> Result<Tx, IndexError> {
        let schema = if graph { wrapt_graph::SCHEMA } else { SCHEMA };
        Tx::begin_with(
            &self.db,
            schema,
            cx,
            TxOptions {
                statement_timeout: Some(STATEMENT_TIMEOUT),
            },
        )
        .await
        .map_err(|e| IndexError::from_db(&e))
    }

    /// One batch after `after`: copies the graph's project into the documents of up to
    /// [`BATCH`] entities (`write`), or only counts the documents that differ.
    async fn batch(
        &self,
        cx: &Ctx,
        after: Option<Uuid>,
        write: bool,
    ) -> Result<SyncBatch, IndexError> {
        let mut stx = self.begin(cx, false).await?;
        let ids: Vec<Uuid> = query_scalar(
            "SELECT DISTINCT entity_id FROM search.document \
             WHERE ($1::uuid IS NULL OR entity_id > $1) ORDER BY entity_id LIMIT $2",
        )
        .bind(after)
        .bind(BATCH)
        .fetch_all(&mut *stx)
        .await
        .map_err(IndexError::from_sqlx)?;
        let _ = stx.rollback().await;
        let Some(last) = ids.last().copied() else {
            return Ok(SyncBatch::default());
        };

        let mut gtx = self.begin(cx, true).await?;
        let known = self.graph.projects_of(&mut gtx, &ids).await;
        let shared = match &known {
            Ok(_) => self.graph.shared_projects_of_many(&mut gtx, &ids).await,
            Err(_) => Ok(Default::default()),
        };
        let _ = gtx.rollback().await;
        let known = known.map_err(|e| IndexError::Retryable(format!("graph: {e}")))?;
        let shared = shared.map_err(|e| IndexError::Retryable(format!("graph: {e}")))?;
        let (entity_ids, projects): (Vec<Uuid>, Vec<Option<Uuid>>) = ids
            .iter()
            .filter_map(|id| known.get(id).map(|p| (*id, *p)))
            .unzip();
        // the shared lists as (entity, project) pairs: ragged arrays do not unnest
        let (pair_ids, pair_projects): (Vec<Uuid>, Vec<Uuid>) = entity_ids
            .iter()
            .flat_map(|id| shared.get(id).into_iter().flatten().map(move |p| (*id, *p)))
            .unzip();
        let entities = entity_ids.len() as u64;
        if entity_ids.is_empty() {
            return Ok(SyncBatch {
                last: Some(last),
                entities,
                documents: 0,
            });
        }

        let mut tx = self.begin(cx, false).await?;
        let documents = if write {
            let done = query(
                "WITH v AS (SELECT id, p FROM unnest($1::uuid[], $2::uuid[]) AS t(id, p)), \
                      s AS (SELECT id, array_agg(sp ORDER BY sp) AS arr \
                            FROM unnest($3::uuid[], $4::uuid[]) AS t(id, sp) GROUP BY id) \
                 UPDATE search.document d SET project_id = v.p, \
                        shared_project_ids = coalesce(s.arr, '{}') \
                 FROM v LEFT JOIN s ON s.id = v.id \
                 WHERE d.entity_id = v.id AND (d.project_id IS DISTINCT FROM v.p \
                        OR d.shared_project_ids IS DISTINCT FROM coalesce(s.arr, '{}'))",
            )
            .bind(&entity_ids)
            .bind(&projects)
            .bind(&pair_ids)
            .bind(&pair_projects)
            .execute(&mut *tx)
            .await
            .map_err(IndexError::from_sqlx)?;
            tx.commit().await.map_err(|e| IndexError::from_db(&e))?;
            done.rows_affected()
        } else {
            let n: i64 = query_scalar(
                "WITH v AS (SELECT id, p FROM unnest($1::uuid[], $2::uuid[]) AS t(id, p)), \
                      s AS (SELECT id, array_agg(sp ORDER BY sp) AS arr \
                            FROM unnest($3::uuid[], $4::uuid[]) AS t(id, sp) GROUP BY id) \
                 SELECT count(*) FROM search.document d \
                 JOIN v ON d.entity_id = v.id LEFT JOIN s ON s.id = v.id \
                 WHERE d.project_id IS DISTINCT FROM v.p \
                    OR d.shared_project_ids IS DISTINCT FROM coalesce(s.arr, '{}')",
            )
            .bind(&entity_ids)
            .bind(&projects)
            .bind(&pair_ids)
            .bind(&pair_projects)
            .fetch_one(&mut *tx)
            .await
            .map_err(IndexError::from_sqlx)?;
            let _ = tx.rollback().await;
            u64::try_from(n).unwrap_or(0)
        };
        Ok(SyncBatch {
            last: Some(last),
            entities,
            documents,
        })
    }

    /// Copies the project of the batch of entities after `after` (`None` starts from the
    /// beginning). Resume with the returned [`SyncBatch::last`]; `None` there means done.
    ///
    /// # Errors
    /// [`IndexError::Retryable`] for a database or graph failure.
    pub async fn sync_batch(&self, cx: &Ctx, after: Option<Uuid>) -> Result<SyncBatch, IndexError> {
        self.batch(cx, after, true).await
    }

    /// Runs [`sync_batch`](Self::sync_batch) from `after` to the end, stopping early (and
    /// returning where to resume) when `cancel` fires.
    ///
    /// # Errors
    /// As [`sync_batch`](Self::sync_batch).
    pub async fn sync(
        &self,
        cx: &Ctx,
        mut after: Option<Uuid>,
        cancel: &CancellationToken,
    ) -> Result<(SyncReport, Option<Uuid>), IndexError> {
        let mut report = SyncReport::default();
        loop {
            if cancel.is_cancelled() {
                return Ok((report, after));
            }
            let batch = self.sync_batch(cx, after).await?;
            report.entities += batch.entities;
            report.updated += batch.documents;
            match batch.last {
                Some(last) => after = Some(last),
                None => return Ok((report, None)),
            }
        }
    }

    /// How many documents carry a project that differs from their graph entity's (null against a
    /// project counts). The activation gate refuses while it is above zero, so a search copy
    /// made before a module's graph backfill is caught.
    ///
    /// # Errors
    /// [`IndexError::Retryable`] for a database or graph failure.
    pub async fn mismatches(&self, cx: &Ctx) -> Result<u64, IndexError> {
        let (mut after, mut total) = (None, 0u64);
        loop {
            let batch = self.batch(cx, after, false).await?;
            total += batch.documents;
            match batch.last {
                Some(last) => after = Some(last),
                None => return Ok(total),
            }
        }
    }
}

struct ProjectSyncHandler {
    graph: Graph,
}

impl JobHandler for ProjectSyncHandler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let sync = ProjectSync::new(cx.db().clone(), self.graph.clone());
            match sync.sync(cx.cx(), None, cx.cancelled()).await {
                Ok((report, None)) => {
                    tracing::info!(?report, "search project sync done");
                    Ok(())
                }
                Ok((_, Some(_))) => Err(JobError::Cancelled),
                Err(IndexError::Retryable(m) | IndexError::Away(m)) => Err(JobError::retryable(m)),
                Err(IndexError::Permanent(m)) => Err(JobError::permanent("search_project_sync", m)),
            }
        })
    }
}

/// The job kind and its handler: [`ProjectSync::sync`] from the start (idempotent, so a retry
/// repeats cheap batches).
#[must_use]
pub fn project_sync_job(graph: Graph) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_SYNC_JOB_KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(ProjectSyncHandler { graph }),
    )
}

/// `search.project_sync`: daily at 04:23 UTC, after the nightly reconciler and after every
/// module's project backfill (03:19 to 03:57) and the Meetings shares sync (04:07): the copy reads
/// the graph's project, so it must run once the graph rows have theirs, or the gate waits a
/// night more (2026-11-16: activation stayed blocked on exactly this).
#[must_use]
pub fn project_sync_schedule() -> StaticSchedule {
    StaticSchedule {
        name: "search.project_sync",
        cron: "23 4 * * *",
        timezone: "UTC",
        kind: PROJECT_SYNC_JOB_KIND,
        args: serde_json::json!({}),
        queue: Some(QUEUE),
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
