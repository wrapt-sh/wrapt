//! The project backfill of `shell.inbox_item` (ADR-0112, PJ1b plan decision 16): items created
//! before the column existed take the project of their subject entity, read through the graph
//! (`Graph::projects_of`).
//!
//! Resumable and idempotent: batches of [`BATCH`] subjects ordered by entity id, one short
//! transaction per step (never a shell and a graph connection at once), and only rows whose copy is
//! still null are written, so a rerun changes nothing. An item with no subject, or whose subject has
//! no project, stays null: that is legitimate (workspace-level rows read as Default until contract).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx, TxOptions};
use wrapt_graph::Graph;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;

/// Subjects handled per batch (plan decision 16).
pub const BATCH: i64 = 5_000;
/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "inbox.project_backfill";

const QUEUE: &str = "maintenance";
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// What one batch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackfillBatch {
    /// The last subject id of the batch, to resume after; `None` when no subject was left.
    pub last: Option<Uuid>,
    /// Items written (backfill) or found assignable (count).
    pub items: u64,
}

/// Copies the subject's project into `shell.inbox_item.project_id`. Cheap to clone.
#[derive(Clone)]
pub struct InboxProjectBackfill {
    db: Db,
    graph: Graph,
}

impl std::fmt::Debug for InboxProjectBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxProjectBackfill")
            .finish_non_exhaustive()
    }
}

fn storage(error: impl std::fmt::Display) -> String {
    format!("storage: {error}")
}

impl InboxProjectBackfill {
    /// A backfill over `db`, reading projects through `graph`.
    #[must_use]
    pub const fn new(db: Db, graph: Graph) -> Self {
        Self { db, graph }
    }

    async fn begin(&self, cx: &Ctx, graph: bool) -> Result<Tx, String> {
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
        .map_err(storage)
    }

    /// One batch after `after`: the items with a null project whose subject has one are written
    /// (`write`) or only counted.
    async fn batch(
        &self,
        cx: &Ctx,
        after: Option<Uuid>,
        write: bool,
    ) -> Result<BackfillBatch, String> {
        let mut stx = self.begin(cx, false).await?;
        let ids: Vec<Uuid> = query_scalar(
            "SELECT DISTINCT subject_id FROM shell.inbox_item \
             WHERE project_id IS NULL AND subject_id IS NOT NULL \
               AND ($1::uuid IS NULL OR subject_id > $1) ORDER BY subject_id LIMIT $2",
        )
        .bind(after)
        .bind(BATCH)
        .fetch_all(&mut *stx)
        .await
        .map_err(storage)?;
        let _ = stx.rollback().await;
        let Some(last) = ids.last().copied() else {
            return Ok(BackfillBatch::default());
        };

        let mut gtx = self.begin(cx, true).await?;
        let known = self.graph.projects_of(&mut gtx, &ids).await;
        let _ = gtx.rollback().await;
        let known = known.map_err(storage)?;
        let (subjects, projects): (Vec<Uuid>, Vec<Uuid>) = ids
            .iter()
            .filter_map(|id| known.get(id).copied().flatten().map(|p| (*id, p)))
            .unzip();
        if subjects.is_empty() {
            return Ok(BackfillBatch {
                last: Some(last),
                items: 0,
            });
        }

        let mut tx = self.begin(cx, false).await?;
        let items = if write {
            let done = query(
                "UPDATE shell.inbox_item i SET project_id = v.p \
                 FROM unnest($1::uuid[], $2::uuid[]) AS v(id, p) \
                 WHERE i.subject_id = v.id AND i.project_id IS NULL",
            )
            .bind(&subjects)
            .bind(&projects)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            tx.commit().await.map_err(storage)?;
            done.rows_affected()
        } else {
            let n: i64 = query_scalar(
                "SELECT count(*) FROM shell.inbox_item i WHERE i.project_id IS NULL \
                   AND i.subject_id = ANY($1)",
            )
            .bind(&subjects)
            .fetch_one(&mut *tx)
            .await
            .map_err(storage)?;
            let _ = tx.rollback().await;
            u64::try_from(n).unwrap_or(0)
        };
        Ok(BackfillBatch {
            last: Some(last),
            items,
        })
    }

    /// Copies the project of the batch of subjects after `after` (`None` starts from the
    /// beginning). Resume with the returned [`BackfillBatch::last`]; `None` there means done.
    ///
    /// # Errors
    /// A storage or graph failure, to retry.
    pub async fn backfill_batch(
        &self,
        cx: &Ctx,
        after: Option<Uuid>,
    ) -> Result<BackfillBatch, String> {
        self.batch(cx, after, true).await
    }

    /// Runs [`backfill_batch`](Self::backfill_batch) from `after` to the end; returns the items
    /// written and, when `cancelled` turned true first, where to resume.
    ///
    /// # Errors
    /// As [`backfill_batch`](Self::backfill_batch).
    pub async fn backfill(
        &self,
        cx: &Ctx,
        mut after: Option<Uuid>,
        cancelled: impl Fn() -> bool,
    ) -> Result<(u64, Option<Uuid>), String> {
        let mut written = 0;
        loop {
            if cancelled() {
                return Ok((written, after));
            }
            let batch = self.backfill_batch(cx, after).await?;
            written += batch.items;
            match batch.last {
                Some(last) => after = Some(last),
                None => return Ok((written, None)),
            }
        }
    }

    /// The items still assignable: a null project whose subject has one. The activation gate
    /// refuses while it is above zero.
    ///
    /// # Errors
    /// A storage or graph failure.
    pub async fn remaining(&self, cx: &Ctx) -> Result<u64, String> {
        let (mut after, mut total) = (None, 0u64);
        loop {
            let batch = self.batch(cx, after, false).await?;
            total += batch.items;
            match batch.last {
                Some(last) => after = Some(last),
                None => return Ok(total),
            }
        }
    }
}

struct Handler {
    graph: Graph,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let job = InboxProjectBackfill::new(cx.db().clone(), self.graph.clone());
            match job
                .backfill(cx.cx(), None, || cx.cancelled().is_cancelled())
                .await
            {
                Ok((written, None)) => {
                    tracing::info!(written, "inbox project backfill done");
                    Ok(())
                }
                Ok((_, Some(_))) => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `inbox.project_backfill` kind and its handler (idempotent, so a retry repeats cheap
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

/// Daily at 04:27 UTC, after the search sync (and so after every module backfill); a missed fire runs once, a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROJECT_BACKFILL_KIND,
        cron: "27 4 * * *",
        timezone: "UTC",
        kind: PROJECT_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
