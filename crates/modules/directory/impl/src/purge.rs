//! The Directory's plugin purge (ADR-0126 section 11, ADR-0115 PL5 order).
//!
//! `DirectoryPluginPurge` deletes everything the Directory stored when an admin purges the
//! plugin. The plugins service refuses the purge while an installed plugin that requires the
//! Directory still holds data, so by now the dependents' source purges have run. Every step is
//! idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays in
//! `maintenance` and the admin calls it again.
//!
//! Order:
//!
//! 0. the purge fence is set (it waits for the writers in flight);
//! 1. queued `directory.*` jobs are cancelled and running ones fail the purge;
//! 2. the Analytics-owned ClickHouse cleanup ([`DirectoryDimensionsPurge`], ADR-0126 section 14):
//!    the base `dim` rows Analytics copied from the Directory are deleted and its takeover is
//!    undone. A failure fails the purge (the plugin stays in `maintenance`, the admin retries);
//!    without ClickHouse the port succeeds;
//! 3. the graph entities the Directory owns (`P` and `C`, graph module `directory`) are deleted
//!    and purged; their tombstones and reserved numbers stay;
//! 4. the undelivered `directory.*` outbox rows are dropped;
//! 5. the rows are deleted table by table in foreign-key order, in batches, **keeping the
//!    `purge_fence` row**, the migration history and the schema (schema retirement is a contract
//!    step of ADR-0003). The privacy tombstones are another schema's;
//! 6. the search documents of module `directory` go last, so nothing re-indexes a row that is
//!    gone (the provider reads nothing while the fence is set).

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::DirectoryDimensionsPurge;
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphError};
use wrapt_jobs::LateJobs;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::SCHEMA;

/// The plugin this handler purges.
const PLUGIN: &str = wrapt_directory_api::MODULE;
/// The kind prefix of every Directory job.
const JOBS_PREFIX: &str = "directory.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;

/// Every Directory table except `purge_fence`, children before parents (foreign keys). A schema
/// test compares this list with the tables of the schema, so a new table cannot be forgotten.
/// The one `sync_state` row goes too: its readers take a missing row for the seeded one and its
/// writers insert it again (`writes::seed_sync_state`), so a Directory enabled again copies the
/// CRM from the start, as a fresh install does.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "relation_assertion",
    "relation",
    "identifier_assertion",
    "identifier",
    "attribute",
    "merge_record",
    "decision",
    "match_override",
    "domain_rule",
    "creation_source",
    "creation_backfill",
    "sync_state",
    "person",
    "organization",
    "account",
];

/// The Directory purge handler, registered into the plugin purges at the composition root.
pub struct DirectoryPluginPurge {
    db: Db,
    jobs: LateJobs,
    clock: std::sync::Arc<dyn Clock>,
    dimensions: Option<std::sync::Arc<dyn DirectoryDimensionsPurge>>,
    graph: Option<Graph>,
    events: Option<Events>,
    search: Option<std::sync::Arc<dyn SearchService>>,
}

impl std::fmt::Debug for DirectoryPluginPurge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryPluginPurge")
            .finish_non_exhaustive()
    }
}

impl DirectoryPluginPurge {
    /// A handler over the database, the jobs registry (bound late) and the clock.
    #[must_use]
    pub fn new(db: Db, jobs: LateJobs, clock: std::sync::Arc<dyn Clock>) -> Self {
        Self {
            db,
            jobs,
            clock,
            dimensions: None,
            graph: None,
            events: None,
            search: None,
        }
    }

    /// Binds the platform's graph, events and search, which the purge uses to purge the graph
    /// entities the Directory owns, drop its undelivered events and delete its search documents.
    #[must_use]
    pub fn with_platform(
        mut self,
        graph: Graph,
        events: Events,
        search: std::sync::Arc<dyn SearchService>,
    ) -> Self {
        self.graph = Some(graph);
        self.events = Some(events);
        self.search = Some(search);
        self
    }

    /// Binds the Analytics-owned cleanup of the Directory-derived ClickHouse dimensions, which
    /// the purge calls after its fence (step 2). Without it the step has nothing to do.
    #[must_use]
    pub fn with_dimensions(mut self, port: std::sync::Arc<dyn DirectoryDimensionsPurge>) -> Self {
        self.dimensions = Some(port);
        self
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Display) -> PurgeFailure {
    tracing::warn!(error = %e, "the directory purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for DirectoryPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("directory.purge", self.clock.clone());
        // 0. Quiesce.
        self.set_fence(ctx.cx).await?;
        // 1. Jobs: cancel the queued ones; a running one fails the purge.
        let jobs = self
            .jobs
            .get()
            .ok_or_else(|| failed("jobs are not bound"))?;
        let report = jobs
            .cancel_by_kind_prefix(&self.db, &system, JOBS_PREFIX)
            .await
            .map_err(store)?;
        if report.running > 0 {
            return Err(failed("directory jobs are still running"));
        }
        // 2. The Analytics copies (the base dims); no graph entity, outbox event or search
        //    document of the Directory's own exists (see the module note).
        if let Some(port) = &self.dimensions {
            port.purge_directory_dimensions(&system)
                .await
                .map_err(|e| {
                    tracing::warn!(error = %e, "the directory purge could not clean the Analytics dimensions");
                    failed("the Analytics copies could not be removed")
                })?;
        }
        // 3. The graph entities of the people and organizations.
        self.purge_graph(ctx.cx).await?;
        // 4. The undelivered `directory.*` events.
        if let Some(events) = &self.events {
            events
                .drop_outbox_for_module(&self.db, &system, PLUGIN)
                .await
                .map_err(store)?;
        }
        // 5. Rows.
        self.delete_rows(ctx.cx).await?;
        // 6. Search documents, last.
        if let Some(search) = &self.search {
            search.purge_module(&system, PLUGIN).await.map_err(store)?;
        }
        Ok(())
    }
}

impl DirectoryPluginPurge {
    /// Sets the fence, stamped with the database clock. Takes the row `FOR UPDATE` first, so it
    /// waits for the writers that hold it `FOR SHARE`.
    async fn set_fence(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(store)?;
        sqlx::query(
            "INSERT INTO directory.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
             ON CONFLICT (id) DO NOTHING",
        )
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        sqlx::query("SELECT 1 FROM directory.purge_fence WHERE id FOR UPDATE")
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        sqlx::query("UPDATE directory.purge_fence SET purging_since = clock_timestamp() WHERE id")
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        tx.commit().await.map_err(store)
    }

    /// Step 3: the graph entity of every person and organization the Directory still holds and has
    /// not erased is deleted and purged (a merged tombstone is erased); a second call finds nothing
    /// to do.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let Some(graph) = &self.graph else {
            return Ok(());
        };
        let mut after = uuid::Uuid::nil();
        loop {
            let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(store)?;
            // The ids come from the Directory's own rows (graph tables are reached only through
            // the graph's primitives, ADR-0002); an entity the graph already purged answers
            // `NotFound` or `InvalidState`, which the calls below tolerate.
            let rows: Vec<(uuid::Uuid, String)> = sqlx::query_as(
                "SELECT id, status FROM (SELECT id, status FROM directory.person \
                 UNION ALL SELECT id, status FROM directory.organization) e \
                 WHERE id > $1 AND status <> 'erased' ORDER BY id LIMIT $2",
            )
            .bind(after)
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await
            .map_err(store)?;
            let Some((last, _)) = rows.last().cloned() else {
                tx.rollback().await.map_err(store)?;
                return Ok(());
            };
            for (id, state) in rows {
                let tolerated = |r: Result<(), GraphError>| match r {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => Ok(()),
                    Err(e) => Err(store(e)),
                };
                if state == "merged" {
                    tolerated(graph.erase(&mut tx, id).await)?;
                    continue;
                }
                tolerated(graph.delete(&mut tx, id).await)?;
                tolerated(graph.purge(&mut tx, id).await)?;
            }
            tx.commit().await.map_err(store)?;
            after = last;
        }
    }

    /// Step 5: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        // Merged rows point at their survivor: loosen the self references first.
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(store)?;
        for sql in [
            "UPDATE directory.person SET merged_into = NULL WHERE merged_into IS NOT NULL",
            "UPDATE directory.organization SET merged_into = NULL WHERE merged_into IS NOT NULL",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.map_err(store)?;
        }
        tx.commit().await.map_err(store)?;
        for table in DELETE_ORDER {
            loop {
                let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM directory.{table} WHERE ctid IN \
                     (SELECT ctid FROM directory.{table} LIMIT {BATCH})"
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

/// Deletes what a plugin that runs as its own service asserted in the Directory (its fields),
/// with the records nothing else holds: such a plugin has no purge handler that could call
/// `DirectoryWrites::purge_source`, so the plugins service calls this one in its purge.
pub struct DirectoryServicePluginPurge {
    db: Db,
    graph: Graph,
}

impl std::fmt::Debug for DirectoryServicePluginPurge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryServicePluginPurge")
            .finish_non_exhaustive()
    }
}

impl DirectoryServicePluginPurge {
    /// A handler over the database and the graph.
    #[must_use]
    pub const fn new(db: Db, graph: Graph) -> Self {
        Self { db, graph }
    }
}

#[async_trait]
impl PluginPurge for DirectoryServicePluginPurge {
    /// The plugin that holds the data; the purged one is in the context.
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let mut tx = Tx::begin(&self.db, SCHEMA, ctx.cx).await.map_err(store)?;
        // The shared erasure lock first, as `DirectoryWrites::purge_source` takes it.
        sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        let who = crate::writes::Who::new(ctx.plugin, None, false);
        let failed = |e| store(crate::writes::finish(e));
        crate::writes::purge_source(Some(&self.graph), &mut tx, &who)
            .await
            .map_err(failed)?;
        crate::openers::settle(Some(&self.graph), None, &mut tx, &who)
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(store)
    }
}

/// Clears the purge fence when the plugin is enabled again: only a fence set before the enable
/// began, so a delayed enable cannot undo a later purge. Idempotent.
///
/// # Errors
/// A message when the store does not answer.
pub async fn clear_purge_fence_before(
    db: &Db,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    sqlx::query(
        "UPDATE directory.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())
}
