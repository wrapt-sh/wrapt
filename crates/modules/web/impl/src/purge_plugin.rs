//! The Web Analytics plugin purge handler (PL7, ADR-0115 section 8, plan T3).
//!
//! `WebPluginPurge` deletes everything the web layer stored when an admin purges the plugin.
//! Every step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays
//! in `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. queued `web.*` jobs are cancelled and running ones counted: while any runs the purge fails
//!    (the fence stays set, so the running job writes nothing more, and the admin retries once it
//!    has ended);
//! 2. the unpublished outbox rows are deleted;
//! 3. the Web rows are deleted table by table in foreign-key order, in batches. The
//!    `purge_fence` row stays (so do the schedule rows, which belong to Jobs, the settings
//!    values, which are configuration, and the schema with its migration history);
//! 4. the search documents are purged last (Web has none: a no-op that keeps the contract
//!    uniform).
//!
//! Web has no Files, graph or ClickHouse state of its own: the events, sessions and properties
//! belong to Analytics and stay (plan finding 2). The CRM's `crm.web_intake` data and
//! `crm.web_day_asof` are CRM's derived data and are not purged here.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::DirectoryWrites;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::SCHEMA;
use crate::fence;
use crate::service::WebDeps;

/// The plugin this handler purges.
const PLUGIN: &str = "web-analytics";
/// The module namespace (outbox rows and search documents).
const MODULE: &str = "web";
/// The kind prefix of every Web job.
const JOBS_PREFIX: &str = "web.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;

/// Every Web table except `purge_fence`, children before parents (foreign keys). A schema test
/// compares this list with the tables of the schema, so a new table cannot be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "goal_metric",
    "goal",
    "virtual_event",
    "channel_rules_active",
    "channel_rule_set",
    "session_rebuild",
    "tracking_alert",
    "tool_request",
    "company_signal_state",
    "company_visit_day",
    "handoff_cursor",
];

/// The Web purge handler, registered into the plugin purges at the composition root.
pub struct WebPluginPurge {
    deps: WebDeps,
    search: Arc<dyn SearchService>,
    directory: Option<Arc<dyn DirectoryWrites>>,
}

impl WebPluginPurge {
    /// A handler over the Web dependencies and the search service (the one port the dependencies
    /// do not carry).
    #[must_use]
    pub fn new(deps: WebDeps, search: Arc<dyn SearchService>) -> Self {
        Self {
            deps,
            search,
            directory: None,
        }
    }

    /// Gives the handler this plugin's own Directory write handle, so a purge retracts what the
    /// plugin asserted there (ADR-0126 section 11): its assertions and attributes go, an entity
    /// no other plugin asserts is deleted with its graph entity, and one another plugin still
    /// asserts survives. The composition root always sets it.
    #[must_use]
    pub fn with_directory(mut self, directory: Arc<dyn DirectoryWrites>) -> Self {
        self.directory = Some(directory);
        self
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Display) -> PurgeFailure {
    tracing::warn!(error = %e, "the web purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for WebPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("web.purge", Arc::new(wrapt_core::time::SystemClock));
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        // 1. Jobs: cancel the queued ones; a running one fails the purge.
        self.cancel_jobs(&system).await?;
        // 1b. The Directory's mirror of what Web asserted.
        self.purge_directory_source(ctx.cx).await?;
        // 2. The outbox.
        self.deps
            .events
            .drop_outbox_for_module(&self.deps.db, &system, MODULE)
            .await
            .map_err(store)?;
        // 3. Rows.
        self.delete_rows(ctx.cx).await?;
        // 4. Search, last.
        self.search
            .purge_module(&system, MODULE)
            .await
            .map_err(store)?;
        Ok(())
    }
}

impl WebPluginPurge {
    /// The Directory deletes what this plugin asserted there (ADR-0126 section 11). The step
    /// waits for a running C15 erasure through the shared lock `purge_source` takes first
    /// (`wrapt_directory_api::MERGE_ERASURE_LOCK`), and runs again on a transient conflict.
    async fn purge_directory_source(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let Some(directory) = &self.directory else {
            return Ok(());
        };
        // A deadlock or serialization failure (`Transient`) aborts the transaction; it runs again
        // whole, a bounded number of times. `purge_source` is idempotent.
        let policy = wrapt_db::RetryPolicy::default();
        let mut attempt = 1_u32;
        loop {
            // fence-ok: the purge itself.
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
            match directory.purge_source(&mut tx).await {
                Ok(()) => match tx.commit().await {
                    Ok(()) => return Ok(()),
                    Err(e)
                        if attempt < policy.max_attempts
                            && wrapt_db::Transient::is_transient_conflict(&e) => {}
                    Err(e) => return Err(store(e)),
                },
                Err(e) if attempt < policy.max_attempts && e.is_transient() => {
                    let _ = tx.rollback().await;
                }
                Err(e) => return Err(store(e)),
            }
            let nanos = cx.now().as_jiff().subsec_nanosecond().unsigned_abs();
            let jitter = f64::from(nanos % 2000) / 1000.0 - 1.0;
            tokio::time::sleep(policy.delay(attempt, jitter)).await;
            attempt += 1;
        }
    }

    /// Step 1: queued Web jobs are cancelled; a running one makes the handler fail. The outbound
    /// writes of a job sit inside the fence, so one that passed it before it was set finishes
    /// first (step 0 waited for it) and a later one writes nothing.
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
            return Err(failed("web jobs are still running"));
        }
        Ok(())
    }

    /// Step 3: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        for table in DELETE_ORDER {
            loop {
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM web.{table} WHERE ctid IN \
                     (SELECT ctid FROM web.{table} LIMIT {BATCH})"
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
