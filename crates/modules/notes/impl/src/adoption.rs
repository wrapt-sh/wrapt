//! PJ3 (ADR-0112, plan decisions 10 and 12): the project backfill of Notes and its report to the
//! rollout gate.
//!
//! Rows written before the project columns existed take the first project. The job works in
//! resumable, idempotent batches (`FOR UPDATE SKIP LOCKED`, only rows whose column is still null),
//! one short transaction per batch, then sets the graph project of the module's entities. It does
//! not run `VALIDATE CONSTRAINT`: module roles hold DML only and the foreign keys stay `NOT VALID`
//! until the contract migration (plan decision 12).

use crate::{NotesDeps, SCHEMA};
use async_trait::async_trait;
use futures_core::future::BoxFuture;
use std::{sync::Arc, time::Duration};
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_graph::Graph;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "notes.project_backfill";
/// Rows updated per batch.
pub const BATCH: usize = 5_000;

/// Per table: the batched update and the null count. Spaces go first so that a page can copy its
/// space's project; a page whose space still has none takes the first project.
const TABLES: [(&str, &str); 2] = [
    (
        "UPDATE notes.space SET project_id = $1 WHERE ctid IN (SELECT ctid FROM notes.space \
         WHERE project_id IS NULL LIMIT $2 FOR UPDATE SKIP LOCKED)",
        "SELECT count(*) FROM notes.space WHERE project_id IS NULL",
    ),
    (
        "UPDATE notes.note n SET project_id = COALESCE((SELECT s.project_id FROM notes.space s \
         WHERE s.id = n.space_id), $1) WHERE n.ctid IN (SELECT ctid FROM notes.note \
         WHERE project_id IS NULL LIMIT $2 FOR UPDATE SKIP LOCKED)",
        "SELECT count(*) FROM notes.note WHERE project_id IS NULL",
    ),
];

fn storage(error: impl std::fmt::Display) -> String {
    format!("storage: {error}")
}

/// Sets the first project on Notes rows that have none. Cheap to clone.
#[derive(Clone)]
pub struct NotesProjectBackfill {
    db: Db,
    graph: Graph,
    batch: usize,
}

impl std::fmt::Debug for NotesProjectBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotesProjectBackfill")
            .finish_non_exhaustive()
    }
}

impl NotesProjectBackfill {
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
                let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(storage)?;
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
        total += self
            .graph
            .backfill_project(
                &self.db,
                SCHEMA,
                cx,
                DEFAULT_PROJECT_ID,
                &[wrapt_notes_api::MODULE.to_owned()],
                self.batch,
            )
            .await
            .map_err(storage)?;
        Ok(total)
    }

    /// The rows of Notes still without a project: nulls in the two tables plus the module's
    /// graph entities.
    ///
    /// # Errors
    /// A storage or graph failure.
    pub async fn count_unscoped(&self, cx: &Ctx) -> Result<i64, String> {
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
            .count_unscoped_in(&self.db, SCHEMA, cx, wrapt_notes_api::MODULE)
            .await
            .map_err(storage)?;
        Ok(total)
    }
}

/// Notes' report to the rollout gate. It is registered before the platform handles exist (the
/// composition root registers modules first), so it is created empty and [`bind`](Self::bind)
/// gets the handles when the platform is built; until then it reports an error (not ready).
#[derive(Default)]
pub struct NotesAdoption {
    bound: std::sync::OnceLock<(NotesProjectBackfill, Arc<dyn wrapt_core::time::Clock>)>,
}

impl NotesAdoption {
    /// A report not yet bound to the module's handles.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A report already bound (tests, and the composition root's late binding).
    #[must_use]
    pub fn bound(deps: &NotesDeps) -> Self {
        let this = Self::new();
        this.bind(deps);
        this
    }

    /// Binds the module's handles once; later calls change nothing.
    pub fn bind(&self, deps: &NotesDeps) {
        let _ = self.bound.set((
            NotesProjectBackfill::new(deps.db.clone(), deps.graph.clone()),
            deps.clock.clone(),
        ));
    }
}

#[async_trait]
impl ModuleAdoption for NotesAdoption {
    fn module(&self) -> &str {
        wrapt_notes_api::MODULE
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(self.count_unscoped().await? == 0)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        let (backfill, clock) = self
            .bound
            .get()
            .ok_or_else(|| "notes is not wired yet".to_owned())?;
        backfill
            .count_unscoped(&Ctx::system("notes.project_adoption", clock.clone()))
            .await
    }
}

struct Handler {
    backfill: NotesProjectBackfill,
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
                    tracing::info!(written, "notes project backfill done");
                    Ok(())
                }
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `notes.project_backfill` kind and its handler (idempotent, so a retry repeats cheap
/// batches).
#[must_use]
pub fn project_backfill_job(deps: &NotesDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler {
            backfill: NotesProjectBackfill::new(deps.db.clone(), deps.graph.clone()),
        }),
    )
}

/// Daily at 03:19 UTC; a missed fire runs once, a running job is not doubled.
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
