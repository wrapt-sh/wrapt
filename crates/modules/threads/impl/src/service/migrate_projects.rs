//! The Threads side of adopting platform projects (ADR-0112 "Absorbing the Threads projects",
//! "Migration of existing data (k)", PJ5 plan T1 and T2).
//!
//! One resumable job, [`projects_merge_job`], runs after migrations and does three things, in this
//! order, each safe to run again:
//!
//! 1. `threads.thread.platform_project_id` is set to the first project where it is null
//!    ([`backfill_threads`], batches of [`BATCH`]);
//! 2. the module's graph entities get the same project ([`backfill_graph`], through the graph's own
//!    batched function);
//! 3. **once**, the live agent grants of threads and loop runs are bound to their thread's project
//!    ([`crate::grants::bind_live_grants`], resumable).
//!
//! The merge of the legacy Threads projects into the first project that this job used to do after
//! step 3 is gone (PJ8f). It ran every minute from PJ5 until then; the legacy tables are not read
//! any more. The job keeps its historical kind name, [`MERGE_KIND`], so the persisted schedule and
//! queue need no reconcile in either direction. Nothing here is read while `projects.isolation` is
//! off: the first project is where every thread already belongs.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_threads_api::{MODULE, ThreadsError};

use super::unavailable;
use crate::{SCHEMA, ThreadsDeps};

/// Rows per transaction of the backfills (ADR-0003: a backfill is batched, not migration SQL).
pub const BATCH: i64 = 2_000;
/// The job kind. The name is historical (the job once merged the legacy Threads projects); it is
/// kept so the persisted schedule and queue stay valid across the PJ8f deploy and a rollback.
pub const MERGE_KIND: &str = "threads.projects_merge";

fn cx_for(deps: &ThreadsDeps) -> Ctx {
    Ctx::system(MERGE_KIND, deps.clock.clone())
}

/// Sets `threads.thread.platform_project_id` to the first project on rows where it is null, in
/// batches of `batch` rows (0 means [`BATCH`]), each batch in its own transaction. Resumable and
/// idempotent; only that column is written. Returns the rows updated by this call.
///
/// # Errors
/// `Unavailable` on a database failure; the batches committed before it stay.
pub async fn backfill_threads(deps: &ThreadsDeps, batch: i64) -> Result<u64, ThreadsError> {
    let size = if batch <= 0 { BATCH } else { batch };
    let cx = cx_for(deps);
    let mut total = 0_u64;
    loop {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        let done = sqlx::query(
            "UPDATE threads.thread SET platform_project_id = $1 WHERE id IN (\
             SELECT id FROM threads.thread WHERE platform_project_id IS NULL \
             ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(DEFAULT_PROJECT_ID)
        .bind(size)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        total += done;
        if done < size.unsigned_abs() {
            return Ok(total);
        }
    }
}

/// Sets `graph.entity.project_id` to the first project on the thread entities that have none, in
/// batches of `batch` (0 means the graph's default), through `Graph::backfill_project`.
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn backfill_graph(deps: &ThreadsDeps, batch: usize) -> Result<u64, ThreadsError> {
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
        .map_err(unavailable)
}

/// The rows Threads still has to backfill: threads with no platform project plus thread entities of
/// the graph with no project. Zero once the backfills are done (the rollout gate's readiness).
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn count_unscoped(deps: &ThreadsDeps) -> Result<i64, ThreadsError> {
    let cx = cx_for(deps);
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
        .await
        .map_err(unavailable)?;
    let threads: i64 =
        sqlx::query_scalar("SELECT count(*) FROM threads.thread WHERE platform_project_id IS NULL")
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    let entities = deps
        .graph
        .count_unscoped_in_modules(&deps.db, SCHEMA, &cx, &[MODULE.to_owned()])
        .await
        .map_err(unavailable)?;
    Ok(threads + entities)
}

/// The whole job body: the two backfills, then the grants pass. The legacy project merge is gone
/// (PJ8f).
///
/// # Errors
/// `Unavailable` on a database or registry failure.
pub async fn run(deps: &ThreadsDeps) -> Result<(), ThreadsError> {
    backfill_threads(deps, BATCH).await?;
    backfill_graph(deps, 0).await?;
    crate::grants::bind_live_grants(deps).await?;
    Ok(())
}

struct Handler {
    deps: ThreadsDeps,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            // Not behind the Threads kill switch: the first project must hold every thread and
            // every legacy repo whether or not the module is on.
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.deps) => match result {
                    Ok(_) => Ok(()),
                    Err(_) => Err(JobError::retryable("the threads store is unavailable")),
                },
            }
        })
    }
}

/// `threads.projects_merge`: the backfills and the grants pass (the merge the name recalls is gone,
/// PJ8f). A cheap no-op once they are done (the backfills find nothing to update).
#[must_use]
pub fn projects_merge_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: MERGE_KIND,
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
pub fn projects_merge_schedule() -> StaticSchedule {
    StaticSchedule {
        name: MERGE_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: MERGE_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}
