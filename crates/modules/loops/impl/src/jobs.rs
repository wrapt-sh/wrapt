//! The Loops jobs: `loops.sync_schedules` converges a loop's cron triggers into `jobs.schedule`
//! rows (AG7 D2), `loops.fire` turns a schedule occurrence into a run (D4), `loops.reconcile_runs`
//! keeps runs from hanging (D5) and `loops.stop_host` cleans up a run's host session.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Jobs, JobsError, Misfire, ModuleSchedule,
    Overlap, StaticSchedule,
};
use wrapt_loops_api::{CatchUp, PREFIX};

use crate::engine::{self, FireArgs};
use crate::{ENABLED, FIRE_KIND, LoopsDeps, RECONCILE_KIND, SCHEMA, STOP_HOST_KIND, SYNC_KIND};

/// The prefix of the schedule rows Loops owns; one row per cron trigger.
pub(crate) const SCHEDULE_PREFIX: &str = "loop-trigger:";

#[derive(Debug, Deserialize)]
struct SyncArgs {
    loop_id: Uuid,
    // The generation that caused the job; the handler converges to the loop's current state.
    #[allow(dead_code)]
    generation: i64,
}

/// What `loops.sync_schedules` does with one loop; also run by the reconciler.
///
/// Reads the loop's state and generation, upserts a schedule per cron trigger of an active
/// loop's current version, deletes the rows of other triggers (and all rows of loops that are
/// not active), then records the generation it read as synced.
///
/// # Errors
/// A message for the job's error: any failure is retried.
pub(crate) async fn sync_loop(
    db: &Db,
    jobs: &Jobs,
    cx: &Ctx,
    loop_id: Uuid,
    after_read: Option<crate::SyncHook>,
) -> Result<(), String> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let row = sqlx::query(
        "SELECT number, status, schedule_generation, current_version_id
         FROM loops.loop WHERE id = $1",
    )
    .bind(loop_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let Some(row) = row else {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(());
    };
    let number: i64 = row.try_get("number").map_err(|e| e.to_string())?;
    let status: String = row.try_get("status").map_err(|e| e.to_string())?;
    let generation: i64 = row
        .try_get("schedule_generation")
        .map_err(|e| e.to_string())?;
    let current: Option<Uuid> = row
        .try_get("current_version_id")
        .map_err(|e| e.to_string())?;
    let owner_ref = format!("{PREFIX}-{number}");

    let mut desired = Vec::new();
    if let (true, Some(version)) = (status == "active", current) {
        let triggers = sqlx::query(
            "SELECT id, cron, timezone, catch_up FROM loops.trigger
             WHERE loop_version_id = $1 AND kind = 'cron' ORDER BY id",
        )
        .bind(version)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        for t in triggers {
            let id: Uuid = t.try_get("id").map_err(|e| e.to_string())?;
            let cron: Option<String> = t.try_get("cron").map_err(|e| e.to_string())?;
            let timezone: Option<String> = t.try_get("timezone").map_err(|e| e.to_string())?;
            let catch_up: String = t.try_get("catch_up").map_err(|e| e.to_string())?;
            let Some(cron) = cron else { continue };
            desired.push(ModuleSchedule {
                name: format!("{SCHEDULE_PREFIX}{id}"),
                owner_module: "loops".to_owned(),
                owner_ref: owner_ref.clone(),
                cron,
                timezone: timezone.unwrap_or_else(|| "UTC".to_owned()),
                kind: FIRE_KIND.to_owned(),
                args: json!({"trigger_id": id, "loop_id": loop_id}),
                queue: None,
                misfire: if CatchUp::parse(&catch_up) == Some(CatchUp::LastOnly) {
                    Misfire::RunOnce
                } else {
                    Misfire::Skip
                },
                overlap: Overlap::Queue,
                enabled: true,
            });
        }
    }
    tx.rollback().await.map_err(|e| e.to_string())?;
    if let Some(hook) = after_read {
        hook(loop_id).await;
    }

    let schedules = jobs.module_schedules();
    let keep: BTreeSet<String> = desired.iter().map(|s| s.name.clone()).collect();
    for s in desired {
        schedules
            .upsert(db, cx, s)
            .await
            .map_err(|e| e.to_string())?;
    }
    for existing in schedules
        .list_for_owner(db, cx, &owner_ref)
        .await
        .map_err(|e| e.to_string())?
    {
        if !keep.contains(&existing.name) {
            schedules
                .delete(db, cx, &existing.name)
                .await
                .map_err(|e| e.to_string())?;
        }
    }

    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    sqlx::query(
        "UPDATE loops.loop
         SET schedule_synced_generation = greatest(schedule_synced_generation, $2)
         WHERE id = $1",
    )
    .bind(loop_id)
    .bind(generation)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(())
}

struct SyncSchedules {
    deps: LoopsDeps,
}

impl JobHandler for SyncSchedules {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: SyncArgs = job.args()?;
            let cx = Ctx::system("loops", self.deps.clock.clone());
            // A disabled module does nothing; the next sync catches up from state (guide §11).
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            let Some(jobs) = self.deps.jobs.get() else {
                return Err(JobError::retryable("the jobs handle is not bound"));
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = sync_loop(
                    job.db(),
                    &jobs,
                    &cx,
                    args.loop_id,
                    self.deps.hooks.after_sync_read.clone(),
                ) => {
                    result.map_err(|e| {
                        tracing::error!(error = %e, "loops schedule sync failed");
                        JobError::retryable("the schedule sync failed")
                    })
                }
            }
        })
    }
}

/// `loops.sync_schedules`: one job per schedule generation of a loop, one at a time per loop.
#[must_use]
pub fn sync_job(deps: LoopsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SYNC_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(SyncSchedules { deps }),
    )
}

/// Enqueues the sync job for `generation` of `loop_id` in `tx`: a new generation always gets a
/// new job (even while an older one runs), and the ordering key runs one at a time per loop.
pub(crate) async fn enqueue_sync_job(
    jobs: &Jobs,
    tx: &mut Tx,
    loop_id: Uuid,
    generation: i64,
) -> Result<(), JobsError> {
    let draft = JobDraft::new(
        SYNC_KIND,
        &json!({"loop_id": loop_id, "generation": generation}),
    )
    .unique_key(&format!("{SYNC_KIND}:{loop_id}:{generation}"))
    .ordering_key(&format!("loops.sync:{loop_id}"));
    let db = |e: sqlx::Error| JobsError::Db(wrapt_db::DbError::from(e));
    sqlx::query("SAVEPOINT loops_sync")
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    match jobs.enqueue(tx, draft).await {
        Ok(_) => {}
        // The job infrastructure is not set up (a seed before the deploy's reconcile): the
        // generation stays unsynced and `loops.reconcile_runs` enqueues the sync later (D2).
        Err(error) if is_missing_infrastructure(&error) => {
            tracing::warn!(%loop_id, %error, "no job infrastructure; the schedule sync is left to the reconciler");
            sqlx::query("ROLLBACK TO SAVEPOINT loops_sync")
                .execute(&mut **tx)
                .await
                .map_err(db)?;
        }
        Err(error) => return Err(error),
    }
    sqlx::query("RELEASE SAVEPOINT loops_sync")
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    Ok(())
}

/// Whether the queue or the kind has no row yet: not reconciled, unknown, or the foreign-key
/// violation of a job whose kind row is missing.
fn is_missing_infrastructure(error: &JobsError) -> bool {
    match error {
        JobsError::NotReconciled { .. }
        | JobsError::UnknownKind(_)
        | JobsError::UnknownQueue(_) => true,
        JobsError::Db(db) => db.sqlstate() == Some("23503"),
        _ => false,
    }
}

struct Fire {
    deps: LoopsDeps,
}

impl JobHandler for Fire {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: FireArgs = job.args()?;
            let cx = Ctx::system("loops", self.deps.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = engine::fire(&self.deps, &cx, args) => result.map_err(|e| {
                    tracing::error!(error = %e, "loops fire failed");
                    JobError::retryable("the fire failed")
                }),
            }
        })
    }
}

/// `loops.fire`: one occurrence of a cron trigger becomes a run, or nothing when it is stale.
#[must_use]
pub fn fire_job(deps: LoopsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: FIRE_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Fire { deps }),
    )
}

struct Reconcile {
    deps: LoopsDeps,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("loops", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = engine::reconcile(&self.deps, &cx) => result.map(|done| {
                    tracing::debug!(?done, "loops reconcile pass");
                }).map_err(|e| {
                    tracing::error!(error = %e, "loops reconcile failed");
                    JobError::retryable("the reconcile pass failed")
                }),
            }
        })
    }
}

/// `loops.reconcile_runs`: cancels overdue runs, finalises runs whose workflow ended, revokes
/// stray grants and re-enqueues lagging schedule syncs.
#[must_use]
pub fn reconcile_job(deps: LoopsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: RECONCILE_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Reconcile { deps }),
    )
}

/// Every minute; a pass skipped because the previous one still runs is harmless.
#[must_use]
pub fn reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: RECONCILE_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: RECONCILE_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

#[derive(Debug, Deserialize)]
struct StopArgs {
    run_id: Uuid,
    #[serde(default)]
    thread_ref: Option<String>,
    /// Set when no thread was recorded (AG6d D15).
    #[serde(default)]
    run_ref: Option<String>,
}

struct StopHost {
    deps: LoopsDeps,
}

impl JobHandler for StopHost {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: StopArgs = job.args()?;
            let cx = Ctx::system("loops", self.deps.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = engine::stop_host(
                    &self.deps,
                    &cx,
                    args.run_id,
                    args.thread_ref.as_deref(),
                    args.run_ref.as_deref(),
                ) => {
                    result.map_err(|e| {
                        tracing::warn!(error = %e, "stopping a run's host session failed; retrying");
                        JobError::retryable("the host did not confirm the stop")
                    })
                }
            }
        })
    }
}

/// `loops.stop_host`: tells the host to stop a finished run's session, one job per run, retried
/// with backoff until the host confirms (or reports the session gone).
#[must_use]
pub fn stop_host_job(deps: LoopsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: STOP_HOST_KIND,
            queue: "default",
            max_attempts: 20,
            timeout: Duration::from_secs(60),
            critical: true,
        },
        Arc::new(StopHost { deps }),
    )
}
