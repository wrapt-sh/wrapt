//! The Loops side of adopting platform projects (ADR-0112 "Migration of existing data (k)", PJ5
//! plan T7 with review amendments B2 and B6).
//!
//! One resumable job, [`projects_backfill_job`], runs after migrations and does four things, each
//! safe to run again:
//!
//! 1. `loops.loop.project_id` is set to the first project where it is null ([`backfill_loops`],
//!    batches of [`BATCH`], each batch in its own transaction);
//! 2. `loops.run.project_id` is set to the project of the run's loop (the first project for a loop
//!    that has none) where it is null ([`backfill_runs`]);
//! 3. the module's graph entities (the loops and their runs) get the first project through the
//!    graph's own batched function ([`backfill_graph`], `Graph::backfill_project`).
//!
//! 4. the grants held by the runs of `workflow` and `agent` loops (`loops.run.grant_id`) are bound to
//!    the run's project through identity ([`bind_run_grants`], marker `run_grants_bound_v1`).
//!
//! Only the project columns are written: keys, names, states and counts do not change. Nothing here
//! is read while `projects.isolation` is off: the first project is where every loop already
//! belongs, and a null column is read as the first project.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_db::Tx;
use wrapt_identity::IdentityError;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_loops_api::{LoopsError, MODULE};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::service::unavailable;
use crate::{LoopsDeps, SCHEMA};

/// Rows per transaction of the backfills (ADR-0003: a backfill is batched, not migration SQL).
pub const BATCH: i64 = 2_000;
/// The marker of the grant pass in `loops.migration_state`.
pub const RUN_GRANTS_MARKER: &str = "run_grants_bound_v1";
/// The job kind.
pub const BACKFILL_KIND: &str = "loops.projects_backfill";

fn cx_for(deps: &LoopsDeps) -> Ctx {
    Ctx::system(BACKFILL_KIND, deps.clock.clone())
}

fn size_of(batch: i64) -> i64 {
    if batch <= 0 { BATCH } else { batch }
}

/// Sets `loops.loop.project_id` to the first project on rows where it is null, in batches of
/// `batch` rows (0 means [`BATCH`]). Returns the rows updated by this call.
///
/// # Errors
/// `Unavailable` on a database failure; the batches committed before it stay.
pub async fn backfill_loops(deps: &LoopsDeps, batch: i64) -> Result<u64, LoopsError> {
    let size = size_of(batch);
    let cx = cx_for(deps);
    let mut total = 0_u64;
    loop {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        let done = sqlx::query(
            "UPDATE loops.loop SET project_id = $1 WHERE id IN (\
             SELECT id FROM loops.loop WHERE project_id IS NULL \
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

/// Sets `loops.run.project_id` to the project of the run's loop (the first project when the loop
/// has none yet) on rows where it is null, in batches of `batch` rows (0 means [`BATCH`]). Run it
/// after [`backfill_loops`]. Returns the rows updated by this call.
///
/// # Errors
/// `Unavailable` on a database failure; the batches committed before it stay.
pub async fn backfill_runs(deps: &LoopsDeps, batch: i64) -> Result<u64, LoopsError> {
    let size = size_of(batch);
    let cx = cx_for(deps);
    let mut total = 0_u64;
    loop {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        let done = sqlx::query(
            "UPDATE loops.run r SET project_id = COALESCE(l.project_id, $1) \
             FROM loops.loop l WHERE l.id = r.loop_id AND r.id IN (\
             SELECT id FROM loops.run WHERE project_id IS NULL \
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

/// Binds the grants that `workflow` and `agent` runs hold (`loops.run.grant_id`) to the project of
/// their run, once (ADR-0112 "Agents and tokens"). A grant issued before projects has
/// no project and would keep the owner's reach into every project once isolation is on. The pass
/// walks the runs in id order in batches of `batch` (0 means [`BATCH`]) and binds through
/// identity's `bind_project` (a bound, revoked or expired grant is left as it is, so the pass is
/// safe to run again); the marker is written when the walk ends. Run it after [`backfill_runs`].
/// Returns the grants bound by this call. Personal grants belong to no run and stay as they are.
///
/// # Errors
/// `Unavailable` on a database or identity failure; the next run converges.
pub async fn bind_run_grants(deps: &LoopsDeps, batch: i64) -> Result<u64, LoopsError> {
    if run_grants_bound(deps).await? {
        return Ok(0);
    }
    let size = size_of(batch);
    let cx = cx_for(deps);
    let mut bound = 0_u64;
    let mut after = Uuid::nil();
    loop {
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        let rows: Vec<(Uuid, Option<Uuid>, Uuid)> = sqlx::query_as(
            "SELECT r.id, r.project_id, r.grant_id FROM loops.run r \
             WHERE r.grant_id IS NOT NULL AND r.id > $1 ORDER BY r.id LIMIT $2",
        )
        .bind(after)
        .bind(size)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        for (run, project, grant) in &rows {
            after = *run;
            let project = project.unwrap_or(DEFAULT_PROJECT_ID);
            match deps
                .identity
                .agent_grants()
                .bind_project(&cx, GrantId::from_uuid(*grant), project)
                .await
            {
                Ok(true) => bound += 1,
                Ok(false) | Err(IdentityError::NotFound) => {}
                Err(_) => return Err(unavailable("identity is unavailable")),
            }
        }
        if i64::try_from(rows.len()).is_ok_and(|n| n < size) {
            break;
        }
    }
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO loops.migration_state (key, state) VALUES ($1, 'done') \
         ON CONFLICT (key) DO UPDATE SET state = 'done', updated_at = now()",
    )
    .bind(RUN_GRANTS_MARKER)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(bound)
}

/// Whether the grant pass of [`bind_run_grants`] has finished.
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn run_grants_bound(deps: &LoopsDeps) -> Result<bool, LoopsError> {
    let cx = cx_for(deps);
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
        .await
        .map_err(unavailable)?;
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM loops.migration_state WHERE key = $1")
            .bind(RUN_GRANTS_MARKER)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(state.as_deref() == Some("done"))
}

/// Sets `graph.entity.project_id` to the first project on the loop entities (loops and runs) that
/// have none, in batches of `batch` (0 means the graph's default), through
/// `Graph::backfill_project`.
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn backfill_graph(deps: &LoopsDeps, batch: usize) -> Result<u64, LoopsError> {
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

/// The rows Loops still has to backfill: loops and runs with no project plus the module's graph
/// entities with no project. Zero once the backfills are done (the rollout gate's readiness).
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn count_unscoped(deps: &LoopsDeps) -> Result<i64, LoopsError> {
    let cx = cx_for(deps);
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
        .await
        .map_err(unavailable)?;
    let rows: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM loops.loop WHERE project_id IS NULL) \
              + (SELECT count(*) FROM loops.run WHERE project_id IS NULL)",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    // The runs whose grant the pass has not bound yet (zero once the marker is written).
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM loops.run r WHERE r.grant_id IS NOT NULL AND NOT EXISTS (\
         SELECT 1 FROM loops.migration_state m WHERE m.key = $1 AND m.state = 'done')",
    )
    .bind(RUN_GRANTS_MARKER)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    let rows = rows + grants;
    let entities = deps
        .graph
        .count_unscoped_in_modules(&deps.db, SCHEMA, &cx, &[MODULE.to_owned()])
        .await
        .map_err(unavailable)?;
    Ok(rows + entities)
}

/// The whole job body: the four backfills, in order.
///
/// # Errors
/// `Unavailable` on a database failure.
pub async fn run(deps: &LoopsDeps) -> Result<(), LoopsError> {
    backfill_loops(deps, BATCH).await?;
    backfill_runs(deps, BATCH).await?;
    bind_run_grants(deps, BATCH).await?;
    backfill_graph(deps, 0).await?;
    Ok(())
}

struct Handler {
    deps: LoopsDeps,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            // Not behind the Loops kill switch: the first project must hold every loop whether or
            // not the module is on.
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.deps) => match result {
                    Ok(()) => Ok(()),
                    Err(_) => Err(JobError::retryable("the loops store is unavailable")),
                },
            }
        })
    }
}

/// `loops.projects_backfill`: the backfills. A cheap no-op once they are done (the updates find
/// nothing).
#[must_use]
pub fn projects_backfill_job(deps: LoopsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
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
