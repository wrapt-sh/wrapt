//! The CRM plugin purge handler (PL7 CRM, ADR-0115 section 8, plan T3).
//!
//! `CrmPluginPurge` deletes everything the CRM stored when an admin purges the plugin. CRM holds
//! personal data (ADR-0019), so the order protects C15: the erasure keys stay until the last
//! transaction. Every step is idempotent and resumable: a failure returns a [`PurgeFailure`], the
//! plugin stays in `maintenance`, and the admin calls it again.
//!
//! Order:
//!
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. queued CRM jobs are cancelled and running ones counted: while any runs the purge fails
//!    (`crm.complete_task` writes to Tasks outside a CRM transaction, and the fence cannot stop
//!    that);
//! 2. the unpublished outbox rows are deleted, and the Directory's mirror of the CRM with them
//!    (`purge_source`);
//! 3. Graph: every company, deal and person leaves the graph (links and content cleared,
//!    tombstone rows and the reserved keys stay);
//! 4. Analytics: the CRM-derived `dim` rows and the person mappings are deleted by Analytics'
//!    own operation, serialised against `analytics.crm_sync`; the purge fails until it reports
//!    success;
//! 5. the CRM rows are deleted table by table in foreign-key order, in batches, **keeping
//!    `erasure_key` and `erased_identifier`**: a failure at any earlier checkpoint leaves C15
//!    fully operational (an erasure request at a checkpoint finds nothing and succeeds); then
//!    the outbox and the Directory's mirror once more (an erasure that ran between two batches
//!    wrote to both);
//! 6. the search documents are purged after the source rows are gone: the search provider
//!    reads nothing while the fence is set, so a delayed index operation cannot rebuild them;
//! 7. one final transaction deletes the two erasure tables. The `purge_fence` row stays (so do
//!    the retention schedule, which belongs to Jobs, and the settings values, which are
//!    configuration).
//!
//! Every purge transaction that changes rows (the Directory's mirror in steps 2 and 5, and steps
//! 3 and 5) holds the merge/erasure lock shared; the final one holds it exclusive. An erasure is
//! exempt from the fence and takes the lock exclusive, so it never runs beside a purge
//! transaction: one in flight when the purge starts completes first, and one that arrives
//! during the purge waits for the current batch only.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_analytics_api::CrmDimensionsPurge;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_graph::GraphError;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::{CrmDeps, SCHEMA, fence};

/// The plugin this handler purges.
const PLUGIN: &str = "crm";
/// The kind prefix of every CRM job.
const JOBS_PREFIX: &str = "crm.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Entities purged in the graph per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every CRM table except `purge_fence`, children before parents (foreign keys), and with the two
/// erasure tables last: they are deleted in the final transaction ([`FINAL_TABLES`]). A schema
/// test compares this list with the tables of the schema, so a new table cannot be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "deal_stage_entry",
    "deal_price",
    "signal_delivery",
    "signal_fire",
    "timeline_item",
    "linked_task",
    "company_summary",
    "company_account",
    "revenue_customer",
    "company_suggestion",
    "affiliation",
    "person_touch",
    "person_email",
    "company_domain",
    "deal",
    "pipeline_offer",
    "stage",
    "pipeline",
    "person",
    "company",
    "signal_rule",
    "custom_field_def",
    "field_source",
    "domain_rule",
    "match_override",
    "match_decision",
    "meeting_state",
    "apply_ledger",
    "tool_request",
    "processed_event",
    "demo_record",
    "feed_event",
    "product_account",
    "account_usage",
    "merge_record",
    "directory_backfill",
    "directory_adopt_state",
    "directory_merged_state",
    "web_day_asof",
    "erased_identifier",
    "erasure_key",
];

/// The tables deleted last, in the final transaction after Search.
const FINAL_TABLES: &[&str] = &["erased_identifier", "erasure_key"];

/// The CRM purge handler, registered into the plugin purges at the composition root.
pub struct CrmPluginPurge {
    deps: CrmDeps,
    search: Arc<dyn SearchService>,
    analytics: Arc<dyn CrmDimensionsPurge>,
}

impl CrmPluginPurge {
    /// A handler over the CRM dependencies, the search service and Analytics' cleanup port (the
    /// two the dependencies do not carry).
    #[must_use]
    pub fn new(
        deps: CrmDeps,
        search: Arc<dyn SearchService>,
        analytics: Arc<dyn CrmDimensionsPurge>,
    ) -> Self {
        Self {
            deps,
            search,
            analytics,
        }
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Display) -> PurgeFailure {
    tracing::warn!(error = %e, "the crm purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for CrmPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("crm.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        // 1. Jobs: cancel the queued ones; a running one fails the purge.
        self.cancel_jobs(&system).await?;
        // 2. The outbox.
        self.drop_outbox(&system).await?;
        // 2b. The Directory's mirror of the CRM: this plugin's assertions go, and the entities
        // left with no source (only the CRM asserts in this release). The handle is exempt from
        // the Directory's gate and fence, so it works while the Directory is disabled or in
        // maintenance (ADR-0126 section 11).
        self.purge_directory_mirror(ctx.cx).await?;
        // 3. Graph.
        self.purge_graph(ctx.cx).await?;
        // 3b. Analytics' copies of the CRM.
        self.analytics
            .purge_crm_dimensions(&system)
            .await
            .map_err(store)?;
        // 4. Rows, keeping the erasure keys.
        self.delete_rows(ctx.cx).await?;
        // A job or outbox row created after steps 1 and 2 (an unfenced producer): once more.
        // An erasure (exempt from the fence) that ran between two batches re-mirrored its person
        // into the Directory, so the mirror goes once more as well.
        self.drop_outbox(&system).await?;
        self.purge_directory_mirror(ctx.cx).await?;
        // 5. Search, last: the source rows are gone and the provider reads nothing.
        self.search
            .purge_module(&system, PLUGIN)
            .await
            .map_err(store)?;
        // The people and companies the CRM asserted are indexed by the Directory's provider
        // (module `directory`, only records with the `crm` source, ADR-0126 section 12). No such
        // record is left, and the people another plugin kept are not indexed in this release, so
        // none of the Directory's documents is left either.
        self.search
            .purge_module(&system, wrapt_directory_api::MODULE)
            .await
            .map_err(store)?;
        // 6. The erasure keys go with the last transaction.
        self.delete_final_tables(ctx.cx).await?;
        Ok(())
    }
}

impl CrmPluginPurge {
    /// Opens a transaction that changes CRM, graph or Directory rows, holding the merge/erasure
    /// lock shared from its first statement. An erasure is exempt from the purge fence and takes
    /// that lock exclusively, so it never runs beside such a transaction: one in flight when the
    /// purge starts commits before the purge deletes anything, and one that arrives mid-purge
    /// waits for the current batch only (Postgres queues a new shared request behind a waiting
    /// exclusive one) and runs before the next. It also removes the deadlock between the
    /// erasure's Directory mirror and `purge_source`.
    async fn begin(&self, cx: &Ctx) -> Result<Tx, PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(crate::service::MERGE_ERASURE_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        Ok(tx)
    }

    /// Step 1: queued CRM jobs are cancelled; a running one makes the handler fail (the fence
    /// stops its CRM writes, and the admin retries once it has ended).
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
            return Err(failed("crm jobs are still running"));
        }
        Ok(())
    }

    /// Step 2: the unpublished outbox rows.
    async fn drop_outbox(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        self.deps
            .events
            .drop_outbox_for_module(&self.deps.db, system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }

    /// Step 2b: the Directory deletes what this plugin asserted there.
    async fn purge_directory_mirror(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let mut tx = self.begin(cx).await?;
        self.deps
            .directory
            .purge_source(&mut tx)
            .await
            .map_err(store)?;
        tx.commit().await.map_err(store)
    }

    /// Step 3: every company, deal and person leaves the graph, but the people and companies another
    /// plugin still asserts in the Directory; tombstones and keys stay.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        for table in ["company", "deal", "person"] {
            let sql: &'static str = match table {
                "company" => "SELECT id FROM crm.company WHERE id > $1 ORDER BY id LIMIT $2",
                "deal" => "SELECT id FROM crm.deal WHERE id > $1 ORDER BY id LIMIT $2",
                _ => "SELECT id FROM crm.person WHERE id > $1 ORDER BY id LIMIT $2",
            };
            let mut after = Uuid::nil();
            loop {
                let mut tx = self.begin(cx).await?;
                let ids: Vec<Uuid> = sqlx::query_scalar(sql)
                    .bind(after)
                    .bind(GRAPH_PAGE)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(store)?;
                let Some(last) = ids.last().copied() else {
                    tx.rollback().await.map_err(store)?;
                    break;
                };
                // People and companies are the Directory's entities since release R2: the ones
                // another installed plugin still asserts survived `purge_source`, and their
                // graph entities stay (ADR-0126 section 11, OD7). Deals are the CRM's alone.
                let kept: Vec<Uuid> = if table == "deal" {
                    Vec::new()
                } else {
                    self.deps
                        .directory
                        .present_entities(&mut tx, &ids)
                        .await
                        .map_err(store)?
                };
                for id in ids.into_iter().filter(|id| !kept.contains(id)) {
                    // A second call finds them deleted, purged or erased already; an erased or
                    // merged tombstone cannot be purged and keeps its cleared state.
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

    /// Step 4: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        // Merged rows point at their survivor: loosen the self references first. A merged deal
        // cannot lose its pointer (`deal_merged_into_check` ties it to the status), so merged
        // deals are deleted instead, once their children (earlier in the order) are gone; the
        // batched delete of `deal` then meets no pointer.
        let mut tx = self.begin(cx).await?;
        for sql in [
            "UPDATE crm.company SET merged_into_id = NULL WHERE merged_into_id IS NOT NULL",
            "UPDATE crm.person SET merged_into_id = NULL WHERE merged_into_id IS NOT NULL",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.map_err(store)?;
        }
        tx.commit().await.map_err(store)?;
        for table in DELETE_ORDER.iter().filter(|t| !FINAL_TABLES.contains(t)) {
            if *table == "deal" {
                let mut tx = self.begin(cx).await?;
                sqlx::query("DELETE FROM crm.deal WHERE merged_into_id IS NOT NULL")
                    .execute(&mut *tx)
                    .await
                    .map_err(store)?;
                tx.commit().await.map_err(store)?;
            }
            self.delete_table(cx, table).await?;
        }
        Ok(())
    }

    async fn delete_table(&self, cx: &Ctx, table: &str) -> Result<(), PurgeFailure> {
        loop {
            let mut tx = self.begin(cx).await?;
            let sql = format!(
                "DELETE FROM crm.{table} WHERE ctid IN \
                 (SELECT ctid FROM crm.{table} LIMIT {BATCH})"
            );
            let done = sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&mut *tx)
                .await
                .map_err(store)?;
            tx.commit().await.map_err(store)?;
            if done.rows_affected() == 0 {
                return Ok(());
            }
        }
    }

    /// Step 6: the erasure tables, after Search. They are the last rows the CRM holds.
    async fn delete_final_tables(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        // An erasure holds this lock exclusively from before it reads the key to its commit: wait
        // for the one in flight (it may still insert an `erased_identifier`), and a later one
        // finds no key and nothing to erase.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(crate::service::MERGE_ERASURE_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        for table in FINAL_TABLES {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM crm.{table}")))
                .execute(&mut *tx)
                .await
                .map_err(store)?;
        }
        tx.commit().await.map_err(store)?;
        Ok(())
    }
}
