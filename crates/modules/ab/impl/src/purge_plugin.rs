//! The A/B Tests plugin purge handler (PL7, ADR-0115 section 8, plan T3).
//!
//! `AbPluginPurge` deletes everything the A/B layer stored when an admin purges the plugin. Every
//! step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays in
//! `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. queued `ab.*` jobs are cancelled and running ones counted: while any runs the purge fails
//!    (the fence stops its writes, and the admin retries once it has ended);
//! 2. ClickHouse, first among the data steps: the first-exposure view is dropped and its table
//!    truncated through the [`AbExternalPurge`] port. Without a ClickHouse configuration the step
//!    fails, unless no experiment ever existed (so nothing can have been written there);
//! 3. the published payload objects are deleted through the same port;
//! 4. the `AB` and `FF` graph entities are deleted and purged (tombstones and reserved keys stay,
//!    ADR-0008), paged by id;
//! 5. the rows are deleted table by table in foreign-key order ([`DELETE_ORDER`]), in batches,
//!    `processed_event` included. The `purge_fence` row stays (so do the settings values, which
//!    are configuration, the schedule rows, which belong to Jobs, and the schema with its
//!    migration history);
//! 6. the unpublished `ab` outbox rows are deleted;
//! 7. the search documents are purged last, after the source rows are gone: the search provider
//!    reads nothing while the fence is set, so a delayed index operation cannot rebuild them.
//!
//! Privacy erasure, export and retention do not read the fence and keep running while the plugin
//! is disabled or in maintenance; the gate stops everything once it is `purged`.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_ab_api::MODULE;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_graph::GraphError;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::fence;
use crate::flags::publish::QUARANTINE;
use crate::{AbDeps, SCHEMA};

/// The plugin this handler purges.
const PLUGIN: &str = "ab-tests";
/// The kind prefix of every A/B job.
const JOBS_PREFIX: &str = "ab.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Graph entities handled per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every `experiments` table except `purge_fence`, children before parents (foreign keys). A
/// schema test compares this list with the tables of the schema, so a new table cannot be
/// forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "publish_claim",
    "payload",
    "sdk_client",
    "flag_rule",
    "flag_change",
    "flag_environment",
    "decision",
    "result_snapshot",
    "alert",
    "phase",
    "replan",
    "dependency",
    "layer_allocation",
    "variant",
    "experiment_metric",
    "property_aa",
    "experiment",
    "flag",
    "layer",
    "audience",
    "attribute",
    "apply_ledger",
    "tool_request",
    "processed_event",
];

/// What the purge deletes outside Postgres, implemented at the composition root (the A/B crate
/// holds no ClickHouse or object-store client of its own).
#[async_trait]
pub trait AbExternalPurge: Send + Sync {
    /// Whether ClickHouse is configured in this process. Not configured: the ClickHouse step
    /// fails when an experiment ever existed, and is skipped otherwise.
    fn clickhouse_configured(&self) -> bool;

    /// Drops the first-exposure materialized view (`IF EXISTS`) and truncates its table.
    /// Idempotent.
    ///
    /// # Errors
    /// A failure message when ClickHouse does not answer.
    async fn purge_clickhouse(&self) -> Result<(), PurgeFailure>;

    /// Deletes every object under the flag payloads' bucket prefix, page by page. Idempotent.
    ///
    /// # Errors
    /// A failure message when the object store does not answer.
    async fn purge_payload_objects(&self) -> Result<(), PurgeFailure>;
}

/// The A/B purge handler, registered into the plugin purges at the composition root.
pub struct AbPluginPurge {
    deps: AbDeps,
    search: Arc<dyn SearchService>,
    external: Arc<dyn AbExternalPurge>,
}

impl AbPluginPurge {
    /// A handler over the A/B dependencies, the search service and the external purge port
    /// (ClickHouse and the payload objects).
    #[must_use]
    pub fn new(
        deps: AbDeps,
        search: Arc<dyn SearchService>,
        external: Arc<dyn AbExternalPurge>,
    ) -> Self {
        Self {
            deps,
            search,
            external,
        }
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Debug) -> PurgeFailure {
    tracing::warn!(error = ?e, "the A/B purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for AbPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("ab.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        // 0b. Publications in flight: a claim long expired is deleted, any other fails the purge.
        self.check_publish_claims(&system).await?;
        // 1. Jobs.
        self.cancel_jobs(&system).await?;
        // 2. ClickHouse.
        self.purge_clickhouse(ctx.cx).await?;
        // 3. Payload objects.
        self.external.purge_payload_objects().await?;
        // 4. Graph.
        self.purge_graph(ctx.cx).await?;
        // 5. Rows.
        self.delete_rows(ctx.cx).await?;
        // 6. The outbox.
        self.deps
            .events
            .drop_outbox_for_module(&self.deps.db, &system, MODULE)
            .await
            .map_err(store)?;
        // 7. Search, last: the source rows are gone and the provider reads nothing.
        self.search
            .purge_module(&system, MODULE)
            .await
            .map_err(store)?;
        Ok(())
    }
}

impl AbPluginPurge {
    /// Step 0b: a flag payload publication writes objects with no transaction open, so the fence
    /// cannot wait for it. A claim expired for longer than the quarantine (its holder's puts
    /// have long ended) is deleted; a live claim, or one that expired a moment ago (its holder
    /// may still have a put in flight), fails the purge, and the admin retries later.
    async fn check_publish_claims(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        // fence-ok: the purge itself.
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, system)
            .await
            .map_err(store)?;
        sqlx::query(
            "DELETE FROM experiments.publish_claim
             WHERE lease_until + make_interval(secs => $1) <= clock_timestamp()",
        )
        .bind(QUARANTINE.as_secs_f64())
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM experiments.publish_claim")
            .fetch_one(&mut *tx)
            .await
            .map_err(store)?;
        tx.commit().await.map_err(store)?;
        if remaining > 0 {
            return Err(failed("a flag payload publication is in flight"));
        }
        Ok(())
    }

    /// Step 1: queued A/B jobs are cancelled; a running one makes the handler fail.
    async fn cancel_jobs(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| failed("jobs are not bound"))?;
        let report = jobs
            .cancel_by_kind_prefix(&self.deps.db, system, JOBS_PREFIX)
            .await
            .map_err(store)?;
        if report.running > 0 {
            return Err(failed("A/B jobs are still running"));
        }
        Ok(())
    }

    /// Step 2: the ClickHouse exposures. Without a ClickHouse configuration the purge always
    /// fails: the exposure view aggregates Analytics events on its own, so an empty experiment
    /// table proves nothing about ClickHouse. Configure ClickHouse, then purge.
    async fn purge_clickhouse(&self, _cx: &Ctx) -> Result<(), PurgeFailure> {
        if self.external.clickhouse_configured() {
            return self.external.purge_clickhouse().await;
        }
        Err(failed(
            "ClickHouse is not configured; the exposures cannot be deleted (configure ClickHouse, then purge)",
        ))
    }

    /// Step 4: every experiment and flag entity is deleted and purged, a page per transaction.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        for table in ["experiment", "flag"] {
            self.purge_graph_of(cx, table).await?;
        }
        Ok(())
    }

    async fn purge_graph_of(&self, cx: &Ctx, table: &str) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            // fence-ok: the purge itself.
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            let sql =
                format!("SELECT id FROM experiments.{table} WHERE id > $1 ORDER BY id LIMIT $2");
            let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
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

    /// Step 5: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        for table in DELETE_ORDER {
            loop {
                // fence-ok: the purge itself.
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM experiments.{table} WHERE ctid IN \
                     (SELECT ctid FROM experiments.{table} LIMIT {BATCH})"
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
