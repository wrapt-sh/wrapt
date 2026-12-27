//! The Notes plugin purge handler (PL7, ADR-0115 section 8, plan T2).
//!
//! `NotesPluginPurge` deletes everything Notes stored when an admin purges the plugin. Every
//! step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays in
//! `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. queued Notes jobs are cancelled and running ones counted: while any runs the purge fails;
//! 2. Files: every object under `notes/` is purged; the handler fails while bytes remain or a
//!    file is held;
//! 3. Graph: every note and space entity is deleted and purged (links and content cleared,
//!    tombstone rows and the reserved keys stay);
//! 4. the unpublished outbox rows are deleted;
//! 5. the Notes rows are deleted table by table in foreign-key order, in batches, each batch in
//!    its own exempt transaction. Pages go leaf first (`note.parent_id` has no cascade). The
//!    `purge_fence` row stays (so do the settings values, which are configuration);
//! 6. one more Files check, for an upload that finished after step 2;
//! 7. the search documents are purged last, after the source rows are gone: the search provider
//!    reads nothing while the fence is set and the per-module index lock makes the purge wait
//!    for an indexer that read the rows before it.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_files_api::FilesService;
use wrapt_graph::GraphError;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::fence;
use crate::{NotesDeps, SCHEMA};

/// The plugin this handler purges.
const PLUGIN: &str = "notes";
/// The owner prefix of every file Notes stores (`<module>/<entity_type>/`, ADR-0014): the
/// attachments of pages. The module segment alone covers the page files and any other owner.
const FILES_PREFIX: &str = "notes/";
/// The kind prefix of every Notes job.
const JOBS_PREFIX: &str = "notes.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Entities purged in the graph per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every Notes table except `purge_fence`, children before parents (foreign keys). A schema test
/// compares this list with the tables of the schema, so a new table cannot be forgotten. `note`
/// is deleted leaf first, as its own step.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "doc_update",
    "doc_snapshot",
    "doc_client",
    "doc_request",
    "collab_leader",
    "projection_history",
    "projection",
    "version",
    "agent_edit",
    "tool_request",
    "create_request",
    "apply_ledger",
    "processed_event",
    "demo_record",
    "space_member",
    "page_share",
    "note",
    "space",
];

/// The Notes purge handler, registered into the plugin purges at the composition root.
pub struct NotesPluginPurge {
    deps: NotesDeps,
    search: Arc<dyn SearchService>,
    files: Arc<dyn FilesService>,
    batch: i64,
}

impl NotesPluginPurge {
    /// A handler over the Notes dependencies, the search service and the files service (the
    /// ports the dependencies do not carry).
    #[must_use]
    pub fn new(
        deps: NotesDeps,
        search: Arc<dyn SearchService>,
        files: Arc<dyn FilesService>,
    ) -> Self {
        Self {
            deps,
            search,
            files,
            batch: BATCH,
        }
    }

    /// The rows deleted per statement (tests use a small batch to cross several).
    #[doc(hidden)]
    #[must_use]
    pub fn with_batch(mut self, rows: i64) -> Self {
        self.batch = rows.max(1);
        self
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Display) -> PurgeFailure {
    tracing::warn!(error = %e, "the notes purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for NotesPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("notes.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        // 1. Jobs: cancel the queued ones; a running one fails the purge.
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
        // 8. Done: no collaboration leader takes over again.
        fence::mark_purged(&self.deps, ctx.cx)
            .await
            .map_err(store)?;
        Ok(())
    }
}

impl NotesPluginPurge {
    /// Steps 2 and 6: the stored objects.
    async fn purge_files(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let progress = self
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

    /// Step 1: queued Notes jobs are cancelled; a running one makes the handler fail (the fence
    /// stops its writes, and the admin retries once it has ended).
    async fn cancel_jobs(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let jobs = deps
            .jobs
            .get()
            .ok_or_else(|| failed("jobs are not bound"))?;
        let report = jobs
            .cancel_by_kind_prefix(&deps.db, system, JOBS_PREFIX)
            .await
            .map_err(store)?;
        if report.running > 0 {
            return Err(failed("notes jobs are still running"));
        }
        Ok(())
    }

    /// Step 3: every note and space entity leaves the graph; tombstones and keys stay.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        for table in ["note", "space"] {
            let mut after = Uuid::nil();
            loop {
                let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
                let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT id FROM notes.{table} WHERE id > $1 ORDER BY id LIMIT $2"
                )))
                .bind(after)
                .bind(GRAPH_PAGE)
                .fetch_all(&mut *tx)
                .await
                .map_err(store)?;
                let Some(last) = ids.last().copied() else {
                    tx.rollback().await.map_err(store)?;
                    break;
                };
                for id in ids {
                    // A second call finds them deleted and purged already.
                    match self.deps.graph.delete(&mut tx, id).await {
                        Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                        Err(e) => return Err(store(e)),
                    }
                    match self.deps.graph.purge(&mut tx, id).await {
                        Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                        Err(e) => return Err(store(e)),
                    }
                }
                tx.commit().await.map_err(store)?;
                after = last;
            }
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

    /// Step 5: the rows, table by table in batches, each batch in its own exempt transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        for table in DELETE_ORDER {
            loop {
                let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
                fence::exempt(&mut tx).await.map_err(store)?;
                let sql = if *table == "note" {
                    // Leaf first: `note.parent_id` has no cascade and the sibling rank forbids
                    // clearing it, so a batch holds only pages no other page points at.
                    "DELETE FROM notes.note WHERE id IN \
                       (SELECT n.id FROM notes.note n \
                         WHERE NOT EXISTS (SELECT 1 FROM notes.note c WHERE c.parent_id = n.id) \
                         LIMIT $1)"
                        .to_owned()
                } else {
                    format!(
                        "DELETE FROM notes.{table} WHERE ctid IN \
                         (SELECT ctid FROM notes.{table} LIMIT $1)"
                    )
                };
                let done = sqlx::query(sqlx::AssertSqlSafe(sql))
                    .bind(self.batch)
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
