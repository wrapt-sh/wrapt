//! The Campaigns plugin purge handler (PL7, ADR-0115 section 8, plan T3).
//!
//! `CampaignsPluginPurge` deletes everything Campaigns stored when an admin purges the plugin.
//! Every step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays
//! in `maintenance`, and the admin calls it again. One sequence:
//!
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. the Tasks obligations Campaigns holds are settled before the rows that record them are
//!    deleted: a pending access change (`acl_generation` above `acl_propagated_generation`) is
//!    copied onto the campaign's tasks and a pending cancel of a stopped campaign
//!    (`stop_cancel_pending`) is carried out, both through the Tasks API as the platform. While
//!    Tasks is only disabled or in maintenance its data is intact, so the obligations are owed
//!    and the purge fails retryably; once Tasks is `purged` there is nothing left to settle. This
//!    comes before the jobs are cancelled: the queued `propagate_acl`, `cancel_tasks` and
//!    `annotate_launch` jobs carry those obligations, so a purge that fails here leaves them
//!    queued (they snooze under the fence) and enabling Campaigns again still carries them out;
//! 2. queued `campaigns.*` jobs are cancelled and running ones counted: while any runs the purge
//!    fails (the fence stops its writes, and the admin retries once it has ended);
//! 3. Graph: every campaign entity is deleted and purged (links, such as `sourced_from` and
//!    `partner_of`, and content cleared; tombstone rows and the reserved keys stay);
//! 4. the unpublished Campaigns outbox rows are deleted;
//! 5. the rows are deleted table by table in foreign-key order, in batches. The `purge_fence`
//!    row stays (so do the settings values, which are configuration, the schedule rows, which
//!    belong to Jobs, the built-in templates, which the migrations seed and which hold no
//!    personal data, and the schema with its migration history);
//! 6. the search documents are purged last, after the source rows are gone: the search provider
//!    reads nothing while the fence is set and the indexer holds the module's advisory lock
//!    shared while `purge_module` takes it exclusive, so a delayed index operation cannot rebuild
//!    them.
//!
//! Campaigns stores no files (no owner prefix), so there is no Files step. Comments on campaign
//! entities belong to the Shell's comments service, which has no owning API that deletes by
//! entity: their rows stay, attached to the purged tombstones (recorded in ADR-0115). Retention:
//! the privacy sweeper's expiry and the C15 erasure keep running while the plugin is disabled or
//! in maintenance (their transactions are fence-exempt); the gate stops everything once the
//! plugin is `purged`.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, id::UserId};
use wrapt_db::Tx;
use wrapt_directory_api::DirectoryWrites;
use wrapt_graph::GraphError;
use wrapt_jobs::LateJobs;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;
use wrapt_tasks_api::{SourceAcl, TaskVisibility, TasksError};

use crate::fence;
use crate::{CampaignsDeps, SCHEMA};

/// The plugin this handler purges.
const PLUGIN: &str = "campaigns";
/// The kind prefix of every Campaigns job.
const JOBS_PREFIX: &str = "campaigns.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Entities purged in the graph per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every Campaigns table except `purge_fence`, children before parents (foreign keys). A schema
/// test compares this list with the tables of the schema, so a new table cannot be forgotten.
/// `template` is listed last; its built-in rows are kept (see the module documentation).
#[doc(hidden)]
pub const PURGE_DELETE_ORDER: &[&str] = &[
    "partner_feedback",
    "partner_event",
    "partner",
    "self_report_alias",
    "self_report_unmapped",
    "lead_link",
    "tracked_link",
    // The ad-spend import (CM6a), children first: staged and versioned days and reach point at runs,
    // objects and spend entries; mappings point at campaigns.
    "ad_stage_day",
    "ad_spend_day",
    "ad_reach_window",
    "ad_mapping",
    "import_run",
    "platform_object",
    "ad_account",
    "spend_entry",
    "readout",
    "goal",
    "task_index",
    "pause_period",
    "pacing_state",
    "campaign_member",
    "agent_first_write",
    "agent_request",
    "agent_action",
    "apply_ledger",
    "merge_move",
    "directory_merged_state",
    "processed_event",
    "erased_person",
    "person_redirect",
    "campaign",
    "template",
];

/// Whether the Tasks plugin is `purged`: its data is gone and only tombstones remain, so the
/// purge settles its Tasks obligations against them. A disabled or maintenance Tasks is not
/// purged: the obligations still wait. The composition root implements it over the plugin gate.
pub trait TasksState: Send + Sync {
    /// Whether the Tasks plugin is `purged`.
    fn purged(&self) -> bool;
}

/// The Campaigns purge handler, registered into the plugin purges at the composition root.
pub struct CampaignsPluginPurge {
    deps: CampaignsDeps,
    search: Arc<dyn SearchService>,
    jobs: LateJobs,
    tasks: Arc<dyn TasksState>,
    directory: Option<Arc<dyn DirectoryWrites>>,
}

impl CampaignsPluginPurge {
    /// A handler over the Campaigns dependencies, the search service, the jobs handle and the
    /// Tasks plugin's state (the ports the dependencies do not carry).
    #[must_use]
    pub fn new(
        deps: CampaignsDeps,
        search: Arc<dyn SearchService>,
        jobs: LateJobs,
        tasks: Arc<dyn TasksState>,
    ) -> Self {
        Self {
            deps,
            search,
            jobs,
            tasks,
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

fn store(e: impl std::fmt::Debug) -> PurgeFailure {
    tracing::warn!(error = ?e, "the campaigns purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for CampaignsPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("campaigns.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps.db, ctx.cx).await.map_err(store)?;
        // 1. Tasks obligations, while the jobs that carry them are still queued: a failure here
        // must leave them for the next enable.
        self.settle_tasks(&system).await?;
        // 2. Jobs.
        self.cancel_jobs(&system).await?;
        // 2b. The Directory's mirror of what Campaigns asserted.
        self.purge_directory_source(ctx.cx).await?;
        // 3. Graph.
        self.purge_graph(ctx.cx).await?;
        // 4. The outbox.
        self.drop_outbox(&system).await?;
        // 5. Rows.
        self.delete_rows(ctx.cx).await?;
        // 6. Search, last: the source rows are gone and the provider reads nothing.
        self.search
            .purge_module(&system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }
}

/// A campaign with work still owed to Tasks.
struct Owed {
    key: String,
    acl: Option<SourceAcl>,
    cancel_by: Option<Uuid>,
    id: Uuid,
    generation: i64,
}

impl CampaignsPluginPurge {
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

    /// Step 2: queued Campaigns jobs are cancelled; a running one makes the handler fail.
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
            return Err(failed("campaigns jobs are still running"));
        }
        Ok(())
    }

    /// The campaigns that still owe Tasks an access change or a cancel.
    async fn owed(&self, cx: &Ctx) -> Result<Vec<Owed>, PurgeFailure> {
        // fence-ok: the purge itself.
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        let rows = sqlx::query(
            "SELECT id, number, visibility, acl_principals, acl_generation, acl_propagated_generation, \
                    stop_by, stop_cancel_pending \
             FROM campaigns.campaign \
             WHERE acl_generation > acl_propagated_generation \
                OR (stop_cancel_pending AND stop_by IS NOT NULL) \
             ORDER BY number",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        let mut owed = Vec::new();
        for row in rows {
            let number: i64 = row.try_get("number").map_err(store)?;
            let visibility: String = row.try_get("visibility").map_err(store)?;
            let mut principals: Vec<Uuid> = row.try_get("acl_principals").map_err(store)?;
            let generation: i64 = row.try_get("acl_generation").map_err(store)?;
            let propagated: i64 = row.try_get("acl_propagated_generation").map_err(store)?;
            let cancel: bool = row.try_get("stop_cancel_pending").map_err(store)?;
            let restricted = visibility == "restricted";
            principals.sort_unstable();
            principals.dedup();
            owed.push(Owed {
                key: format!("{}-{number}", wrapt_campaigns_api::PREFIX.as_str()),
                id: row.try_get("id").map_err(store)?,
                generation,
                acl: (generation > propagated).then(|| SourceAcl {
                    visibility: if restricted {
                        TaskVisibility::Restricted
                    } else {
                        TaskVisibility::Org
                    },
                    principals: if restricted { principals } else { Vec::new() },
                }),
                cancel_by: if cancel {
                    row.try_get("stop_by").map_err(store)?
                } else {
                    None
                },
            });
        }
        Ok(owed)
    }

    /// Step 1: copy the pending access changes onto the tasks and carry out the pending cancels,
    /// then record them as done. A repeat finds nothing owed.
    async fn settle_tasks(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let owed = self.owed(system).await?;
        if owed.is_empty() {
            return Ok(());
        }
        let Some(tasks) = self.deps.tasks.get() else {
            if self.tasks.purged() {
                // Tasks was purged: its rows are gone and only tombstones remain, so there is
                // nothing to narrow or cancel. The obligations are settled against them.
                tracing::info!("Tasks is purged; the campaigns purge settles its obligations");
                return Ok(());
            }
            // Disabled or in maintenance: the data is intact, so the obligations are owed and
            // the purge waits (the admin retries after enabling Tasks or purging it).
            tracing::info!("Tasks is unavailable; the campaigns purge waits for its obligations");
            return Err(failed("tasks obligations pending"));
        };
        for o in owed {
            if let Some(acl) = &o.acl {
                let keys = tasks
                    .source_task_keys(system, &o.key)
                    .await
                    .map_err(|e| self.not_settled(&e))?;
                for task in keys {
                    match tasks
                        .set_source_acl(system, &task, &o.key, acl.clone())
                        .await
                    {
                        Ok(_) | Err(TasksError::NotFound) => {}
                        // Moved to another source: nothing of this campaign's to narrow.
                        Err(TasksError::Invalid(problems))
                            if !problems.is_empty()
                                && problems.iter().all(|p| p.pointer == "/source") => {}
                        Err(e) => return Err(self.not_settled(&e)),
                    }
                }
                // fence-ok: the purge itself.
                let mut tx = Tx::begin(&self.deps.db, SCHEMA, system)
                    .await
                    .map_err(store)?;
                sqlx::query(
                    "UPDATE campaigns.campaign SET acl_propagated_generation = \
                     GREATEST(acl_propagated_generation, $2) WHERE id = $1",
                )
                .bind(o.id)
                .bind(o.generation)
                .execute(&mut *tx)
                .await
                .map_err(store)?;
                tx.commit().await.map_err(store)?;
            }
            if let Some(by) = o.cancel_by {
                let outcome = tasks
                    .cancel_by_source(system, &o.key, UserId::from_uuid(by))
                    .await
                    .map_err(|e| self.not_settled(&e))?;
                if outcome.open > 0 {
                    return Err(failed("tasks obligations pending"));
                }
                // fence-ok: the purge itself.
                let mut tx = Tx::begin(&self.deps.db, SCHEMA, system)
                    .await
                    .map_err(store)?;
                sqlx::query(
                    "UPDATE campaigns.campaign SET stop_cancel_pending = false WHERE id = $1",
                )
                .bind(o.id)
                .execute(&mut *tx)
                .await
                .map_err(store)?;
                tx.commit().await.map_err(store)?;
            }
        }
        if self.owed(system).await?.is_empty() {
            Ok(())
        } else {
            Err(failed("tasks obligations pending"))
        }
    }

    fn not_settled(&self, e: &TasksError) -> PurgeFailure {
        tracing::warn!(error = %e, "Tasks did not settle a campaigns purge obligation");
        failed("tasks obligations pending")
    }

    /// Step 3: every campaign entity leaves the graph; tombstones and keys stay.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            // fence-ok: the purge itself.
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM campaigns.campaign WHERE id > $1 ORDER BY id LIMIT $2",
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
        for table in PURGE_DELETE_ORDER {
            // The built-in templates are configuration the migrations seed: they stay.
            let keep = if *table == "template" {
                " AND NOT built_in"
            } else {
                ""
            };
            loop {
                // fence-ok: the purge itself.
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM campaigns.{table} WHERE ctid IN \
                     (SELECT ctid FROM campaigns.{table} WHERE true{keep} LIMIT {BATCH})"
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
