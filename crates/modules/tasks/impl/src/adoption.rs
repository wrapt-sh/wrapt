//! PJ3 (ADR-0112, plan decisions 10 and 12): the project backfill of Tasks and its report to the
//! rollout gate.
//!
//! Rows written before the project columns existed take the first project. The job works in
//! resumable, idempotent batches (`FOR UPDATE SKIP LOCKED`, only rows whose column is still null),
//! one short transaction per batch, then sets the graph project of the module's entities. It does
//! not run `VALIDATE CONSTRAINT`: module roles hold DML only and the foreign keys stay `NOT VALID`
//! until the contract migration (plan decision 12).

use crate::{SCHEMA, TasksDeps};
use async_trait::async_trait;
use futures_core::future::BoxFuture;
use std::{sync::Arc, time::Duration};
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_graph::Graph;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "tasks.project_backfill";
/// Rows updated per batch.
pub const BATCH: usize = 5_000;

/// Per table: the batched update and the null count (`ctid` addresses the rows: two of the
/// tables have a text key).
const TABLES: [(&str, &str); 4] = [
    (
        "UPDATE tasks.task SET platform_project_id = $1 WHERE ctid IN (SELECT ctid FROM \
         tasks.task WHERE platform_project_id IS NULL LIMIT $2 FOR UPDATE SKIP LOCKED)",
        "SELECT count(*) FROM tasks.task WHERE platform_project_id IS NULL",
    ),
    (
        "UPDATE tasks.label SET project_id = $1 WHERE ctid IN (SELECT ctid FROM tasks.label \
         WHERE project_id IS NULL LIMIT $2 FOR UPDATE SKIP LOCKED)",
        "SELECT count(*) FROM tasks.label WHERE project_id IS NULL",
    ),
    (
        "UPDATE tasks.task_type SET project_id = $1 WHERE ctid IN (SELECT ctid FROM \
         tasks.task_type WHERE project_id IS NULL LIMIT $2 FOR UPDATE SKIP LOCKED)",
        "SELECT count(*) FROM tasks.task_type WHERE project_id IS NULL",
    ),
    (
        "UPDATE tasks.custom_field_def SET project_id = $1 WHERE ctid IN (SELECT ctid FROM \
         tasks.custom_field_def WHERE project_id IS NULL LIMIT $2 FOR UPDATE SKIP LOCKED)",
        "SELECT count(*) FROM tasks.custom_field_def WHERE project_id IS NULL",
    ),
];

fn storage(error: impl std::fmt::Display) -> String {
    format!("storage: {error}")
}

/// The error text of a backfill that stopped at the purge fence; the job ends cancelled.
const FENCED: &str = "the tasks purge fence is set";

fn fenced_or_storage(error: &crate::service::Failure) -> String {
    if error.is_fenced() {
        FENCED.to_owned()
    } else {
        storage(format!("{error:?}"))
    }
}

/// Sets the first project on Tasks rows that have none. Cheap to clone.
#[derive(Clone)]
pub struct TasksProjectBackfill {
    db: Db,
    graph: Graph,
    batch: usize,
}

impl std::fmt::Debug for TasksProjectBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TasksProjectBackfill")
            .finish_non_exhaustive()
    }
}

impl TasksProjectBackfill {
    /// A backfill over `db` and `graph` with the default batch size.
    #[must_use]
    pub const fn new(db: Db, graph: Graph) -> Self {
        Self {
            db,
            graph,
            batch: BATCH,
        }
    }

    /// The same with `batch` rows per transaction (tests use a small one).
    #[must_use]
    pub const fn with_batch(mut self, batch: usize) -> Self {
        self.batch = if batch == 0 { BATCH } else { batch };
        self
    }

    /// Runs every table and the graph to the end; returns the rows written. Safe to repeat and to
    /// resume after a failure: rows already set are never rewritten.
    ///
    /// # Errors
    /// A storage or graph failure; the batches committed before it stay.
    pub async fn backfill(&self, cx: &Ctx, cancelled: impl Fn() -> bool) -> Result<u64, String> {
        let size = i64::try_from(self.batch).map_err(storage)?;
        let mut total = 0_u64;
        for (sql, _) in TABLES {
            loop {
                if cancelled() {
                    return Ok(total);
                }
                let mut tx = crate::fence::begin(&self.db, cx)
                    .await
                    .map_err(|e| fenced_or_storage(&e))?;
                let done = sqlx::query(sql)
                    .bind(DEFAULT_PROJECT_ID)
                    .bind(size)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?
                    .rows_affected();
                tx.commit().await.map_err(storage)?;
                total += done;
                if done < size.unsigned_abs() {
                    break;
                }
            }
        }
        // The projects that hold tasks but no task type get their default catalog, from Tasks'
        // own rows (no creation event needed): the reconciliation PJ8c release 3 relies on.
        total += self.seed_unseeded(cx).await?;
        if crate::fence::is_set_now(&self.db, cx)
            .await
            .map_err(|e| fenced_or_storage(&e))?
        {
            return Err(FENCED.to_owned());
        }
        total += self
            .graph
            .backfill_project(
                &self.db,
                SCHEMA,
                cx,
                DEFAULT_PROJECT_ID,
                &[wrapt_tasks_api::MODULE.to_owned()],
                self.batch,
            )
            .await
            .map_err(storage)?;
        Ok(total)
    }

    /// Seeds the default catalog of every project that holds tasks but has no task type; returns
    /// the projects seeded. Safe to repeat.
    ///
    /// # Errors
    /// A storage failure; the projects committed before it stay seeded.
    pub async fn seed_unseeded(&self, cx: &Ctx) -> Result<u64, String> {
        // fence-ok: a read; the writes below begin through the fence.
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(storage)?;
        let projects = crate::catalog_seed::unseeded_projects(&mut tx)
            .await
            .map_err(storage)?;
        tx.rollback().await.map_err(storage)?;
        let mut seeded = 0_u64;
        for project in projects {
            let mut tx = crate::fence::begin(&self.db, cx)
                .await
                .map_err(|e| fenced_or_storage(&e))?;
            if crate::catalog_seed::seed_project(&mut tx, project)
                .await
                .map_err(storage)?
            {
                seeded += 1;
            }
            tx.commit().await.map_err(storage)?;
        }
        Ok(seeded)
    }

    /// The projects that hold tasks but no task type (zero once the catalogs are seeded, which
    /// the composite key of PJ8c release 3 needs).
    ///
    /// # Errors
    /// A storage failure.
    pub async fn count_unseeded(&self, cx: &Ctx) -> Result<usize, String> {
        // fence-ok: a read; the writes below begin through the fence.
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(storage)?;
        let projects = crate::catalog_seed::unseeded_projects(&mut tx)
            .await
            .map_err(storage)?;
        tx.rollback().await.map_err(storage)?;
        Ok(projects.len())
    }

    /// The rows of Tasks still without a project: nulls in the four tables plus the module's
    /// graph entities.
    ///
    /// # Errors
    /// A storage or graph failure.
    pub async fn count_unscoped(&self, cx: &Ctx) -> Result<i64, String> {
        // fence-ok: a count.
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(storage)?;
        let mut total = 0_i64;
        for (_, count) in TABLES {
            let n: i64 = sqlx::query_scalar(count)
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?;
            total += n;
        }
        tx.rollback().await.map_err(storage)?;
        total += self
            .graph
            .count_unscoped_in(&self.db, SCHEMA, cx, wrapt_tasks_api::MODULE)
            .await
            .map_err(storage)?;
        Ok(total)
    }
}

/// Tasks' report to the rollout gate. It is registered before the platform handles exist (the
/// composition root registers modules first), so it is created empty and [`bind`](Self::bind)
/// gets the handles when the platform is built; until then it reports an error (not ready).
#[derive(Default)]
pub struct TasksAdoption {
    bound: std::sync::OnceLock<(TasksProjectBackfill, Arc<dyn wrapt_core::time::Clock>)>,
    /// Whether the Tasks plugin is enabled right now (ADR-0115, PL7); unset where the module is
    /// always on.
    probe: std::sync::OnceLock<Arc<dyn wrapt_plugins_api::ModuleProbe>>,
}

impl TasksAdoption {
    /// A report not yet bound to the module's handles.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A report already bound (tests, and the composition root's late binding).
    #[must_use]
    pub fn bound(deps: &TasksDeps) -> Self {
        let this = Self::new();
        this.bind(deps);
        this
    }

    /// Gives the report the plugin probe: while Tasks is not enabled it counts as ready (its rows
    /// are not served, and a purge removes them), so the rollout does not wait for it.
    pub fn set_probe(&self, probe: Arc<dyn wrapt_plugins_api::ModuleProbe>) {
        let _ = self.probe.set(probe);
    }

    fn off(&self) -> bool {
        self.probe
            .get()
            .is_some_and(|p| !p.enabled(wrapt_tasks_api::MODULE))
    }

    /// Binds the module's handles once; later calls change nothing.
    pub fn bind(&self, deps: &TasksDeps) {
        let _ = self.bound.set((
            TasksProjectBackfill::new(deps.db.clone(), deps.graph.clone()),
            deps.clock.clone(),
        ));
    }
}

#[async_trait]
impl ModuleAdoption for TasksAdoption {
    fn module(&self) -> &str {
        wrapt_tasks_api::MODULE
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        if self.off() {
            return Ok(true);
        }
        Ok(self.count_unscoped().await? == 0)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        if self.off() {
            return Ok(0);
        }
        let (backfill, clock) = self
            .bound
            .get()
            .ok_or_else(|| "tasks is not wired yet".to_owned())?;
        backfill
            .count_unscoped(&Ctx::system("tasks.project_adoption", clock.clone()))
            .await
    }
}

struct Handler {
    backfill: TasksProjectBackfill,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match self
                .backfill
                .backfill(cx.cx(), || cx.cancelled().is_cancelled())
                .await
            {
                Ok(written) => {
                    if cx.cancelled().is_cancelled() {
                        return Err(JobError::Cancelled);
                    }
                    tracing::info!(written, "tasks project backfill done");
                    Ok(())
                }
                // A purge is running: the work ends without a write and without a retry.
                Err(message) if message == FENCED => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `tasks.project_backfill` kind and its handler (idempotent, so a retry repeats cheap
/// batches).
#[must_use]
pub fn project_backfill_job(deps: &TasksDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler {
            backfill: TasksProjectBackfill::new(deps.db.clone(), deps.graph.clone()),
        }),
    )
}

/// Daily at 03:19 UTC; a missed fire runs once, a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROJECT_BACKFILL_KIND,
        cron: "19 3 * * *",
        timezone: "UTC",
        kind: PROJECT_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
