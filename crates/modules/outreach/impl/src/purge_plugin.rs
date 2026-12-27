//! The Mail plugin purge handler (PL7, ADR-0115 section 8, plan M3).
//!
//! `MailPluginPurge` deletes everything Mail stored when an admin purges the plugin. Every step is
//! idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays in
//! `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set (it waits for the writers in flight, including a send in the provider
//!    call, see [`crate::fence`]);
//! 0a. legal holds: the handler fails while any send request's source entity (a held CRM company,
//!    person or meeting: send requests have no `MD` entity, so the generic held-entity count does
//!    not see them) or any draft entity is under a legal hold or linked to a held one. Nothing has
//!    been deleted yet;
//! 0b. settle: the handler fails while a CRM or Campaigns mail-log fact is still undelivered (the
//!    `outreach.mail_log` consumer is behind an `integrations.action.executed` email event: it is
//!    held, its destination is not enabled, or it has not run yet), so the log obligation is
//!    settled before the claims it is read from are deleted and no timeline entry is lost;
//! 1. queued `outreach.*` jobs are cancelled and running ones counted: while any runs the purge
//!    fails (the fence stays set, so the running job writes nothing more, and the admin retries
//!    once it has ended);
//! 2. the `MD` draft entities are deleted and purged in the graph (the entity keeps its tombstone
//!    and reserved key, ADR-0008), paged by id;
//! 3. the unpublished outbox rows of module `outreach` are deleted (Mail emits none itself; the
//!    step is the platform's uniform cleanup);
//! 4. the rows are deleted table by table in batches, each batch in its own exempt transaction.
//!    The `purge_fence` row stays (so do the schedule rows, which belong to Jobs, the settings
//!    values, which are configuration, and the schema with its migration history).
//!
//! What is not purged, deliberately: Integrations' rows (Gmail connections, credentials, sync
//! cursors and `integrations.action_receipt`: the receipts are erased by Integrations' own privacy
//! handler); the CRM's and Campaigns' mail facts (their own data, ADR-0110). Mail has no search
//! provider and no Files.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_integrations_api::events::ACTION_EXECUTED;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};

use crate::mail_log::MAIL_LOG_CONSUMER;
use crate::{OutreachDeps, SCHEMA, fence};

/// The plugin this handler purges.
const PLUGIN: &str = "mail";
/// The kind prefix of every Mail job.
const JOBS_PREFIX: &str = "outreach.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Graph entities handled per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every Mail table except `purge_fence`, in the order the purge deletes them (no foreign keys
/// join them). A schema test compares this list with the tables of the schema, so a new table
/// cannot be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &["draft", "send_request", "apply_ledger", "processed_event"];

/// Which of some graph entities a legal hold covers: held themselves or linked to a held entity
/// (ADR-0019). The composition root implements it over the privacy service and the graph.
#[async_trait]
pub trait HeldEntities: Send + Sync {
    /// The ids among `ids` that a legal hold covers.
    ///
    /// # Errors
    /// A text for the log when the privacy side cannot be asked; a purge never proceeds blind.
    async fn held_among(&self, ids: &[Uuid]) -> Result<Vec<Uuid>, String>;
}

/// The Mail purge handler, registered into the plugin purges at the composition root.
pub struct MailPluginPurge {
    deps: OutreachDeps,
    holds: Arc<dyn HeldEntities>,
    batch: i64,
}

impl MailPluginPurge {
    /// A handler over the Mail dependencies and the legal-hold lookup.
    #[must_use]
    pub fn new(deps: OutreachDeps, holds: Arc<dyn HeldEntities>) -> Self {
        Self {
            deps,
            holds,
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
    tracing::warn!(error = %e, "the mail purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for MailPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("outreach.purge", self.deps.clock.clone());
        // 0. Quiesce: waits for the writers in flight, and nothing starts after it.
        fence::set(&self.deps.db, ctx.cx).await.map_err(store)?;
        // 0a. Legal holds, before anything is deleted.
        self.check_holds(ctx.cx).await?;
        // 0b. The mail-log obligation, before the claims it reads are deleted.
        self.check_settled(&system).await?;
        // 1. Jobs: cancel the queued ones; a running one fails the purge.
        self.cancel_jobs(&system).await?;
        // 2. The drafts leave the graph.
        self.purge_graph(ctx.cx).await?;
        // 3. The outbox.
        self.deps
            .events
            .drop_outbox_for_module(&self.deps.db, &system, wrapt_outreach_api::MODULE)
            .await
            .map_err(store)?;
        // 4. Rows.
        self.delete_rows(ctx.cx).await
    }
}

impl MailPluginPurge {
    /// A read transaction of the purge itself (exempt: the fence is set by this very handler).
    async fn begin(&self, cx: &Ctx) -> Result<Tx, PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        fence::exempt(&mut tx).await.map_err(store)?;
        Ok(tx)
    }

    /// Step 0a: no entity the mail data hangs on is under a legal hold.
    async fn check_holds(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            // The entities of both tables, keyset-paged: a draft's own entity and what it and the
            // send requests were written from.
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT e FROM (\
                   SELECT id AS e FROM outreach.draft \
                   UNION SELECT visibility_entity_id FROM outreach.draft \
                   UNION SELECT visibility_entity_id FROM outreach.send_request) t \
                 WHERE e IS NOT NULL AND e > $1 ORDER BY e LIMIT $2",
            )
            .bind(after)
            .bind(GRAPH_PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(store)?;
            tx.rollback().await.map_err(store)?;
            let Some(last) = ids.last().copied() else {
                return Ok(());
            };
            let held = self.holds.held_among(&ids).await.map_err(store)?;
            if !held.is_empty() {
                return Err(failed(
                    "a legal hold covers an entity a mail was written from; release it first",
                ));
            }
            after = last;
        }
    }

    /// Step 0b: no `integrations.action.executed` email event is waiting for the mail-log
    /// consumer while a send request exists.
    async fn check_settled(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let mut tx = self.begin(system).await?;
        let any: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM outreach.send_request)")
            .fetch_one(&mut *tx)
            .await
            .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        if !any {
            return Ok(());
        }
        let pending = self
            .deps
            .events
            .undelivered_to(
                &self.deps.db,
                system,
                MAIL_LOG_CONSUMER,
                ACTION_EXECUTED,
                "kind",
                "email",
            )
            .await
            .map_err(store)?;
        if pending > 0 {
            return Err(failed(
                "sent mail is not logged on the CRM timeline yet; enable Mail and the CRM until \
                 the log is delivered, then purge again",
            ));
        }
        Ok(())
    }

    /// Step 1: queued Mail jobs are cancelled; a running one makes the handler fail.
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
            return Err(failed("mail jobs are still running"));
        }
        Ok(())
    }

    /// Step 2: every Mail entity in the graph (`outreach` module: the drafts' entities, also
    /// those whose draft row retention deleted) is deleted and purged, a page per transaction.
    /// A second call finds none left.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let last = deps
                .graph
                .purge_module_page(&mut tx, crate::MODULE, after, GRAPH_PAGE)
                .await
                .map_err(store)?;
            let Some(last) = last else {
                tx.rollback().await.map_err(store)?;
                return Ok(());
            };
            tx.commit().await.map_err(store)?;
            after = last;
        }
    }

    /// Step 4: the rows, table by table in batches, each batch in its own exempt transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        for table in DELETE_ORDER {
            loop {
                let mut tx = self.begin(cx).await?;
                let sql = format!(
                    "DELETE FROM outreach.{table} WHERE ctid IN \
                     (SELECT ctid FROM outreach.{table} LIMIT $1)"
                );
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
