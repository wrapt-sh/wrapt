//! The Product Analytics plugin purge handler (PL7, ADR-0115 section 8, plan T3).
//!
//! `ProductPluginPurge` deletes everything the product layer stored when an admin purges the
//! plugin. Every step is idempotent and resumable: a failure returns a [`PurgeFailure`], the
//! plugin stays in `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. queued `product.*` jobs are cancelled and running ones counted: while any runs the purge
//!    fails (the fence stays set, so the running job writes nothing more, and the admin retries
//!    once it has ended);
//! 2. the `dashboard:` graph entities are deleted and purged (the entity keeps its tombstone and
//!    reserved key, ADR-0008), paged by dashboard id;
//! 3. the rows are deleted table by table in foreign-key order, in batches. The `purge_fence`
//!    row stays (so do the schedule rows, which belong to Jobs, the settings values, which are
//!    configuration, and the schema with its migration history).
//!
//! What is not purged, deliberately (plan findings 2 and 3): the `product` outbox rows (the
//! `product.account.*` and `product.event_definition.*` events belong to Analytics and feed
//! Revenue and the CRM), the search documents of the `product` provider (they index Analytics'
//! metrics; dashboards and insights have no search documents), ClickHouse and the Analytics
//! catalog. Product has no Files.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_graph::GraphError;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};

use crate::SCHEMA;
use crate::fence;
use crate::service::ProductDeps;

/// The plugin this handler purges.
const PLUGIN: &str = "product-analytics";
/// The kind prefix of every Product job.
const JOBS_PREFIX: &str = "product.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Graph entities handled per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every Product table except `purge_fence`, children before parents (foreign keys). A schema
/// test compares this list with the tables of the schema, so a new table cannot be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &["dashboard_card", "dashboard", "saved_insight"];

/// The Product purge handler, registered into the plugin purges at the composition root.
pub struct ProductPluginPurge {
    deps: ProductDeps,
}

impl ProductPluginPurge {
    /// A handler over the Product dependencies.
    #[must_use]
    pub fn new(deps: ProductDeps) -> Self {
        Self { deps }
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Display) -> PurgeFailure {
    tracing::warn!(error = %e, "the product purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for ProductPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system(
            "product.purge",
            std::sync::Arc::new(wrapt_core::time::SystemClock),
        );
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        // 1. Jobs: cancel the queued ones; a running one fails the purge.
        self.cancel_jobs(&system).await?;
        // 2. The dashboards leave the graph.
        self.purge_graph(ctx.cx).await?;
        // 3. Rows.
        self.delete_rows(ctx.cx).await
    }
}

impl ProductPluginPurge {
    /// Step 1: queued Product jobs are cancelled; a running one makes the handler fail. The
    /// outbound writes of a job sit inside the fence, so one that passed it before it was set
    /// finishes first (step 0 waited for it) and a later one writes nothing.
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
            return Err(failed("product jobs are still running"));
        }
        Ok(())
    }

    /// Step 2: every dashboard entity is deleted and purged, a page per transaction. A second
    /// call finds them deleted and purged already.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM product.dashboard WHERE id > $1 ORDER BY id LIMIT $2",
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

    /// Step 3: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        for table in DELETE_ORDER {
            loop {
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM product.{table} WHERE ctid IN \
                     (SELECT ctid FROM product.{table} LIMIT {BATCH})"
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
