//! The Tasks plugin purge handler (PL7, ADR-0115 section 8, plan T3).
//!
//! `TasksPluginPurge` deletes everything Tasks stored when an admin purges the plugin. Every step
//! is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays in
//! `maintenance`, and the admin calls it again. Same order as the Meetings handler (PL5):
//!
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. queued Tasks jobs are cancelled and running ones counted: while any runs the purge fails
//!    (the fence stops its writes, and the admin retries once it has ended);
//! 2. Files: every object under `tasks/task/` (the attachments) is purged; the handler fails
//!    while bytes remain or a file is held;
//! 3. Graph: every task entity is deleted and purged (links and content cleared, tombstone rows
//!    and the reserved keys stay);
//! 4. the unpublished Tasks outbox rows are deleted;
//! 5. the Tasks rows are deleted table by table in foreign-key order, in batches. The
//!    `purge_fence` row stays (so do the settings values, which are configuration, and the
//!    schedule rows, which belong to Jobs);
//! 6. one more Files check, for an upload that finished after step 2;
//! 7. the search documents are purged last, after the source rows are gone: the search provider
//!    reads nothing while the fence is set, so a delayed index operation cannot rebuild them.
//!
//! Comments on task entities belong to the Shell's comments service, which has no owning API that
//! deletes by entity: their rows stay, attached to the purged tombstones (recorded in ADR-0115).
//! Retention: the privacy sweeper's expiry and the C15 erasure keep running while the plugin is
//! disabled or in maintenance (their transactions are fence-exempt); the gate stops everything
//! once the plugin is `purged`.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_graph::GraphError;
use wrapt_jobs::LateJobs;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::fence;
use crate::{SCHEMA, TasksDeps};

/// The plugin this handler purges.
const PLUGIN: &str = "tasks";
/// The owner prefix of every file Tasks stores (`<module>/<entity_type>/`, ADR-0014): the
/// attachments are owned by the task.
const FILES_PREFIX: &str = "tasks/task/";
/// The kind prefix of every Tasks job.
const JOBS_PREFIX: &str = "tasks.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Entities purged in the graph per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every Tasks table except `purge_fence`, children before parents (foreign keys). A schema test
/// compares this list with the tables of the schema, so a new table cannot be forgotten.
#[doc(hidden)]
pub const PURGE_DELETE_ORDER: &[&str] = &[
    "relation",
    "task_label",
    "subscription",
    "favourite",
    "code_link",
    "description_history",
    "task",
    "label",
    "type_field",
    "task_type",
    "custom_field_def",
    "tool_request",
    "apply_ledger",
    "merge_move",
    "directory_merged_state",
    "processed_event",
    "demo_record",
];

/// The Tasks purge handler, registered into the plugin purges at the composition root.
pub struct TasksPluginPurge {
    deps: TasksDeps,
    search: Arc<dyn SearchService>,
    jobs: LateJobs,
}

impl TasksPluginPurge {
    /// A handler over the Tasks dependencies, the search service and the jobs handle (the two
    /// ports the dependencies do not carry).
    #[must_use]
    pub fn new(deps: TasksDeps, search: Arc<dyn SearchService>, jobs: LateJobs) -> Self {
        Self { deps, search, jobs }
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Debug) -> PurgeFailure {
    tracing::warn!(error = ?e, "the tasks purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for TasksPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("tasks.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        // 1. Jobs.
        self.cancel_jobs(&system).await?;
        // 2. Files.
        self.purge_files(&system).await?;
        // 3. Graph.
        self.purge_graph(ctx.cx).await?;
        // 4. The outbox.
        self.drop_outbox(&system).await?;
        // 5. Rows.
        self.delete_rows(ctx.cx).await?;
        // 6. An upload that finished after step 2.
        self.purge_files(&system).await?;
        // 7. Search, last: the source rows are gone and the provider reads nothing.
        self.search
            .purge_module(&system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }
}

impl TasksPluginPurge {
    /// Steps 2 and 6: the stored objects.
    async fn purge_files(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let progress = self
            .deps
            .files
            .purge_owner_prefix(system, FILES_PREFIX)
            .await
            .map_err(store)?;
        if progress.held > 0 {
            return Err(failed("files under legal hold remain"));
        }
        if progress.remaining > 0 {
            return Err(failed("files are still being deleted"));
        }
        Ok(())
    }

    /// Step 3: every task entity leaves the graph; tombstones and keys stay.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            // fence-ok: the purge itself.
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            let ids: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM tasks.task WHERE id > $1 ORDER BY id LIMIT $2")
                    .bind(after)
                    .bind(GRAPH_PAGE)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(store)?;
            let Some(last) = ids.last().copied() else {
                tx.rollback().await.map_err(store)?;
                return Ok(());
            };
            for id in ids {
                // A second call finds them deleted and purged already.
                match deps.graph.delete(&mut tx, id).await {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                    Err(e) => return Err(store(e)),
                }
                match deps.graph.purge(&mut tx, id).await {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                    Err(e) => return Err(store(e)),
                }
            }
            tx.commit().await.map_err(store)?;
            after = last;
        }
    }

    /// Step 1: queued Tasks jobs are cancelled; a running one makes the handler fail.
    async fn cancel_jobs(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let jobs = self
            .jobs
            .get()
            .ok_or_else(|| failed("jobs are not bound"))?;
        let report = jobs
            .cancel_by_kind_prefix(&self.deps.db, system, JOBS_PREFIX)
            .await
            .map_err(store)?;
        if report.running > 0 {
            return Err(failed("tasks jobs are still running"));
        }
        Ok(())
    }

    /// Step 4: the unpublished outbox rows.
    async fn drop_outbox(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        self.deps
            .events
            .drop_outbox_for_module(&self.deps.db, system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }

    /// Step 5: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        // A sub-task points at its parent: loosen the self reference first.
        // fence-ok: the purge itself.
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
        sqlx::query("UPDATE tasks.task SET parent_id = NULL WHERE parent_id IS NOT NULL")
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        tx.commit().await.map_err(store)?;
        for table in PURGE_DELETE_ORDER {
            loop {
                // fence-ok: the purge itself.
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM tasks.{table} WHERE ctid IN \
                     (SELECT ctid FROM tasks.{table} LIMIT {BATCH})"
                );
                let done = sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut *tx)
                    .await
                    .map_err(store)?;
                tx.commit().await.map_err(store)?;
                if done.rows_affected() == 0 {
                    break;
                }
            }
        }
        Ok(())
    }
}
