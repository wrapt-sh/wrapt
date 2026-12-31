//! The Boards side of adopting platform projects (ADR-0112 "Migration of existing data (k)", PJ5
//! plan T8 with review amendments B2 and B6).
//!
//! One resumable job, [`projects_backfill_job`], runs after migrations and does three things, each
//! safe to run again:
//!
//! 1. `boards.board.project_id` is set to the first project where it is null ([`backfill_boards`],
//!    batches of [`BATCH`], each batch in its own transaction);
//! 2. `boards.folder.project_id` likewise ([`backfill_folders`]);
//! 3. the module's graph entities (the boards) get the first project through the graph's own
//!    batched function ([`backfill_graph`], `Graph::backfill_project`).
//!
//! Only the project columns are written: keys, titles, versions and counts do not change (the
//! board's `version` is not bumped, so no open editor sees a change). Nothing here is read while
//! `projects.isolation` is off: the first project is where every board already belongs, and a
//! null column is read as the first project.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_boards_api::{BoardsError, MODULE};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::service::unavailable;
use crate::{BoardsDeps, SCHEMA};

/// Rows per transaction of the backfills (ADR-0003: a backfill is batched, not migration SQL).
pub const BATCH: i64 = 2_000;
/// The job kind.
pub const BACKFILL_KIND: &str = "boards.projects_backfill";

fn cx_for(deps: &BoardsDeps) -> Ctx {
    Ctx::system(BACKFILL_KIND, deps.clock.clone())
}

fn size_of(batch: i64) -> i64 {
    if batch <= 0 { BATCH } else { batch }
}

fn failed(e: crate::service::Failure) -> BoardsError {
    e.into()
}

/// Sets `project_id` to the first project on the rows of `table` (`board` or `folder`) where it
/// is null, in batches of `batch` rows (0 means [`BATCH`]), each batch in its own transaction.
async fn backfill_table(
    deps: &BoardsDeps,
    table: &'static str,
    batch: i64,
) -> Result<u64, BoardsError> {
    let size = size_of(batch);
    let cx = cx_for(deps);
    let sql = format!(
        "UPDATE boards.{table} SET project_id = $1 WHERE id IN (\
         SELECT id FROM boards.{table} WHERE project_id IS NULL \
         ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)"
    );
    let mut total = 0_u64;
    loop {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(|e| failed(unavailable(e)))?;
        // The plugin purge's fence: nothing is written while it is set (the purge deletes the
        // rows), and the job is not retried for it.
        if crate::fence::is_set(&mut tx)
            .await
            .map_err(|e| failed(unavailable(e)))?
        {
            let _ = tx.rollback().await;
            return Ok(total);
        }
        let done = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(DEFAULT_PROJECT_ID)
            .bind(size)
            .execute(&mut *tx)
            .await
            .map_err(|e| failed(unavailable(e)))?
            .rows_affected();
        tx.commit().await.map_err(|e| failed(unavailable(e)))?;
        total += done;
        if done < size.unsigned_abs() {
            return Ok(total);
        }
    }
}

/// Sets `boards.board.project_id` to the first project on rows where it is null, in batches of
/// `batch` rows (0 means [`BATCH`]). Returns the rows updated by this call.
///
/// # Errors
/// `Unavailable` on a database failure; the batches committed before it stay.
pub async fn backfill_boards(deps: &BoardsDeps, batch: i64) -> Result<u64, BoardsError> {
    backfill_table(deps, "board", batch).await
}

/// As [`backfill_boards`] for `boards.folder.project_id`.
///
/// # Errors
/// `Unavailable` on a database failure; the batches committed before it stay.
pub async fn backfill_folders(deps: &BoardsDeps, batch: i64) -> Result<u64, BoardsError> {
    backfill_table(deps, "folder", batch).await
}

/// Sets `graph.entity.project_id` to the first project on the board entities that have none, in
/// batches of `batch` (0 means the graph's default), through `Graph::backfill_project`.
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn backfill_graph(deps: &BoardsDeps, batch: usize) -> Result<u64, BoardsError> {
    deps.graph
        .backfill_project(
            &deps.db,
            SCHEMA,
            &cx_for(deps),
            DEFAULT_PROJECT_ID,
            &[MODULE.to_owned()],
            batch,
        )
        .await
        .map_err(|e| failed(unavailable(e)))
}

/// The rows Boards still has to backfill: boards and folders with no project plus the module's
/// graph entities with no project. Zero once the backfills are done (the rollout gate's
/// readiness).
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn count_unscoped(deps: &BoardsDeps) -> Result<i64, BoardsError> {
    let cx = cx_for(deps);
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
        .await
        .map_err(|e| failed(unavailable(e)))?;
    let rows: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM boards.board WHERE project_id IS NULL) \
              + (SELECT count(*) FROM boards.folder WHERE project_id IS NULL)",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| failed(unavailable(e)))?;
    tx.rollback().await.map_err(|e| failed(unavailable(e)))?;
    let entities = deps
        .graph
        .count_unscoped_in_modules(&deps.db, SCHEMA, &cx, &[MODULE.to_owned()])
        .await
        .map_err(|e| failed(unavailable(e)))?;
    Ok(rows + entities)
}

/// The whole job body: the three backfills, in order.
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn run(deps: &BoardsDeps) -> Result<(), BoardsError> {
    backfill_boards(deps, BATCH).await?;
    backfill_folders(deps, BATCH).await?;
    backfill_graph(deps, 0).await?;
    Ok(())
}

struct Handler {
    deps: BoardsDeps,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            // Not behind the Boards kill switch: the first project must hold every board whether
            // or not the module is on.
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.deps) => match result {
                    Ok(()) => Ok(()),
                    Err(_) => Err(JobError::retryable("the boards store is unavailable")),
                },
            }
        })
    }
}

/// `boards.projects_backfill`: the backfills. A cheap no-op once they are done (the updates find
/// nothing).
#[must_use]
pub fn projects_backfill_job(deps: BoardsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler { deps }),
    )
}

/// Every minute, so the first run follows a deploy at once and an interrupted run converges.
#[must_use]
pub fn projects_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: BACKFILL_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: BACKFILL_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}
