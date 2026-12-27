//! The project backfill of `events.activity` (ADR-0112, PJ1b plan decision 16): rows written before
//! the column existed take the project of their subject entity.
//!
//! The events crate cannot read the graph (the graph depends on it), so the caller hands in a
//! [`ProjectLookup`]: for a set of entity ids, each existing entity's project. The walk is the same
//! as the other backfills: batches of [`BATCH`] subjects ordered by entity id, one short transaction
//! per step (never an events and a lookup connection at once), only rows whose copy is still null
//! written, so it is idempotent and resumable. A subject with no project (or one the graph does not
//! know) leaves its rows null, which is legitimate: workspace-level activity reads as Default until
//! the contract step. The activity read is not changed by this.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx, TxOptions};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;

/// Subjects handled per batch (plan decision 16).
pub const BATCH: i64 = 5_000;
/// The job kind and the schedule's name.
pub const ACTIVITY_PROJECT_BACKFILL_KIND: &str = "events.activity_project_backfill";

const QUEUE: &str = "maintenance";
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// The project of each entity of `ids` that exists (`None` when it has none); unknown ids are
/// absent. The app implements it over `Graph::projects_of`.
pub type ProjectLookup = Arc<
    dyn for<'a> Fn(
            &'a Ctx,
            &'a [Uuid],
        ) -> BoxFuture<'a, Result<HashMap<Uuid, Option<Uuid>>, String>>
        + Send
        + Sync,
>;

/// What one batch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackfillBatch {
    /// The last subject id of the batch, to resume after; `None` when no subject was left.
    pub last: Option<Uuid>,
    /// Rows written (backfill) or found assignable (count).
    pub rows: u64,
}

/// Copies the subject's project into `events.activity.project_id`. Cheap to clone.
#[derive(Clone)]
pub struct ActivityProjectBackfill {
    db: Db,
    lookup: ProjectLookup,
}

impl std::fmt::Debug for ActivityProjectBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivityProjectBackfill")
            .finish_non_exhaustive()
    }
}

fn storage(error: impl std::fmt::Display) -> String {
    format!("storage: {error}")
}

impl ActivityProjectBackfill {
    /// A backfill over `db`, reading entity projects through `lookup`.
    #[must_use]
    pub fn new(db: Db, lookup: ProjectLookup) -> Self {
        Self { db, lookup }
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, String> {
        Tx::begin_with(
            &self.db,
            SCHEMA,
            cx,
            TxOptions {
                statement_timeout: Some(STATEMENT_TIMEOUT),
            },
        )
        .await
        .map_err(storage)
    }

    async fn batch(
        &self,
        cx: &Ctx,
        after: Option<Uuid>,
        write: bool,
    ) -> Result<BackfillBatch, String> {
        let mut rtx = self.begin(cx).await?;
        let ids: Vec<Uuid> = query_scalar(
            "SELECT DISTINCT subject_id FROM events.activity \
             WHERE project_id IS NULL AND ($1::uuid IS NULL OR subject_id > $1) \
             ORDER BY subject_id LIMIT $2",
        )
        .bind(after)
        .bind(BATCH)
        .fetch_all(&mut *rtx)
        .await
        .map_err(storage)?;
        let _ = rtx.rollback().await;
        let Some(last) = ids.last().copied() else {
            return Ok(BackfillBatch::default());
        };

        let known = (self.lookup)(cx, &ids).await?;
        let (subjects, projects): (Vec<Uuid>, Vec<Uuid>) = ids
            .iter()
            .filter_map(|id| known.get(id).copied().flatten().map(|p| (*id, p)))
            .unzip();
        if subjects.is_empty() {
            return Ok(BackfillBatch {
                last: Some(last),
                rows: 0,
            });
        }

        let mut tx = self.begin(cx).await?;
        let rows = if write {
            let done = query(
                "UPDATE events.activity a SET project_id = v.p \
                 FROM unnest($1::uuid[], $2::uuid[]) AS v(id, p) \
                 WHERE a.subject_id = v.id AND a.project_id IS NULL",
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
                "SELECT count(*) FROM events.activity a WHERE a.project_id IS NULL \
                   AND a.subject_id = ANY($1)",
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
            rows,
        })
    }

    /// Copies the project of the batch of subjects after `after` (`None` starts from the
    /// beginning). Resume with the returned [`BackfillBatch::last`]; `None` there means done.
    ///
    /// # Errors
    /// A storage or lookup failure, to retry.
    pub async fn backfill_batch(
        &self,
        cx: &Ctx,
        after: Option<Uuid>,
    ) -> Result<BackfillBatch, String> {
        self.batch(cx, after, true).await
    }

    /// Runs [`backfill_batch`](Self::backfill_batch) from `after` to the end; returns the rows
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
            written += batch.rows;
            match batch.last {
                Some(last) => after = Some(last),
                None => return Ok((written, None)),
            }
        }
    }

    /// The rows still assignable: a null project whose subject has one. The activation gate
    /// refuses while it is above zero.
    ///
    /// # Errors
    /// A storage or lookup failure.
    pub async fn remaining(&self, cx: &Ctx) -> Result<u64, String> {
        let (mut after, mut total) = (None, 0u64);
        loop {
            let batch = self.batch(cx, after, false).await?;
            total += batch.rows;
            match batch.last {
                Some(last) => after = Some(last),
                None => return Ok(total),
            }
        }
    }
}

struct Handler {
    lookup: ProjectLookup,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let job = ActivityProjectBackfill::new(cx.db().clone(), self.lookup.clone());
            match job
                .backfill(cx.cx(), None, || cx.cancelled().is_cancelled())
                .await
            {
                Ok((written, None)) => {
                    tracing::info!(written, "activity project backfill done");
                    Ok(())
                }
                Ok((_, Some(_))) => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `events.activity_project_backfill` kind and its handler (idempotent, so a retry repeats
/// cheap batches).
#[must_use]
pub fn activity_project_backfill_job(lookup: ProjectLookup) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ACTIVITY_PROJECT_BACKFILL_KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler { lookup }),
    )
}

/// Daily at 04:37 UTC, after the inbox backfill and every module backfill; a missed fire runs once, a running job is not
/// doubled.
#[must_use]
pub fn activity_project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: ACTIVITY_PROJECT_BACKFILL_KIND,
        cron: "37 4 * * *",
        timezone: "UTC",
        kind: ACTIVITY_PROJECT_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
