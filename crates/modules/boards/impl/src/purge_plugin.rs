//! The Boards plugin purge handler (PL7, ADR-0115 section 8, plan T4), after the Meetings handler
//! (PL5).
//!
//! `BoardsPluginPurge` deletes everything Boards stored when an admin purges the plugin. Every
//! step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays in
//! `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]); the
//!    plugin is not enabled, so the collaboration authority answers hidden and the actors
//!    unload their documents, and a flush or a server operation is refused while it is set;
//! 1. queued Boards jobs are cancelled and running ones counted: while any runs the purge
//!    fails;
//! 2. Files: every object under `boards/board/` is purged (the Files-owned purge also ends
//!    pending browser uploads); the handler fails while bytes remain or a file is held;
//! 3. Graph: every board entity is deleted and purged (links and content cleared, tombstone rows
//!    and the reserved keys stay);
//! 4. the unpublished outbox rows are deleted;
//! 5. the Boards rows are deleted table by table in foreign-key order, in batches. The
//!    `purge_fence` row and `collab_leader` (the leader's own epoch row, rewritten by every
//!    election) stay, so do the settings values, which are configuration;
//! 6. one more Files check, for an upload that finished after step 2;
//! 7. the search documents are purged last, after the source rows are gone: the search provider
//!    reads nothing while the fence is set, so a delayed index operation cannot rebuild them.
//!
//! Boards holds no obligation in another module, so there is no settle step.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_files_api::FilesService;
use wrapt_graph::GraphError;
use wrapt_jobs::LateJobs;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::fence;
use crate::{BoardsDeps, SCHEMA};

/// The plugin this handler purges.
const PLUGIN: &str = "boards";
/// The owner prefix of every file Boards stores (`<module>/<entity_type>/`, ADR-0014): images,
/// thumbnails and imports are owned by the board.
const FILES_PREFIX: &str = "boards/board/";
/// The kind prefix of every Boards job.
const JOBS_PREFIX: &str = "boards.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Entities purged in the graph per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every Boards table except `purge_fence` and `collab_leader`, children before parents (foreign
/// keys). A schema test compares this list with the tables of the schema, so a new table cannot
/// be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "viewer_sample",
    "user_shortcut",
    "thumbnail_retirement",
    "tool_request",
    "apply_ledger",
    "agent_edit",
    "item_index",
    "version",
    "doc_request",
    "doc_client",
    "doc_snapshot",
    "doc_update",
    "demo_record",
    "board_member",
    "board",
    "folder",
];

/// The Boards purge handler, registered into the plugin purges at the composition root.
pub struct BoardsPluginPurge {
    deps: BoardsDeps,
    search: Arc<dyn SearchService>,
    files: Arc<dyn FilesService>,
    jobs: LateJobs,
}

impl BoardsPluginPurge {
    /// A handler over the Boards dependencies and the ports the dependencies do not carry: the
    /// search service, the files service (for the owner-prefix purge) and the jobs registry.
    #[must_use]
    pub fn new(
        deps: BoardsDeps,
        search: Arc<dyn SearchService>,
        files: Arc<dyn FilesService>,
        jobs: LateJobs,
    ) -> Self {
        Self {
            deps,
            search,
            files,
            jobs,
        }
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Display) -> PurgeFailure {
    tracing::warn!(error = %e, "the boards purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for BoardsPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("boards.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx)
            .await
            .map_err(|e| store(format!("{e:?}")))?;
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

impl BoardsPluginPurge {
    /// Step 1: queued Boards jobs are cancelled; a running one makes the handler fail (the fence
    /// stops its writes, and the admin retries once it has ended).
    async fn cancel_jobs(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let jobs = self
            .jobs
            .get()
            .ok_or_else(|| failed("jobs are not bound"))?;
        let report = jobs
            .cancel_by_kind_prefix(&deps.db, system, JOBS_PREFIX)
            .await
            .map_err(store)?;
        if report.running > 0 {
            return Err(failed("boards jobs are still running"));
        }
        Ok(())
    }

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

    /// Step 3: every board entity leaves the graph; tombstones and keys stay.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM boards.board WHERE id > $1 ORDER BY id LIMIT $2",
            )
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
        for table in DELETE_ORDER {
            loop {
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM boards.{table} WHERE ctid IN \
                     (SELECT ctid FROM boards.{table} LIMIT {BATCH})"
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
