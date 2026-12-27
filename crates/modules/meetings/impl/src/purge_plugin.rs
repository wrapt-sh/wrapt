//! The Meetings plugin purge handler (PL5, ADR-0115 section 8, plan T3).
//!
//! `MeetingsPluginPurge` deletes everything Meetings stored when an admin purges the plugin.
//! Every step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays
//! in `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set (it waits for the writers in flight, see [`crate::fence`]);
//! 1. queued Meetings jobs are cancelled and running ones counted: while any runs the purge
//!    fails (a running job may still create a task; the fence makes it record the task as
//!    owed instead of leaving it unowned);
//! 2. Tasks obligations are settled: suggested tasks are withdrawn, accepted tasks lose their
//!    source excerpt (`action_item.c1_pending`); with Tasks unavailable and obligations pending
//!    the purge fails;
//! 3. Files: every object under `meetings/meeting/` is purged; the handler fails while bytes
//!    remain or a file is held;
//! 4. Graph: every Meetings entity is deleted and purged (links and content cleared, tombstone
//!    rows and the reserved keys stay);
//! 5. the unpublished outbox rows are deleted;
//! 6. the Meetings rows are deleted table by table in foreign-key order, in batches. The
//!    `purge_fence` row stays (so does the retention schedule, which belongs to Jobs, and the
//!    settings values, which are configuration);
//! 7. one more Files check, for a download that finished after step 3;
//! 8. the search documents are purged last, after the source rows are gone: the search provider
//!    reads nothing while the fence is set, so a delayed index operation cannot rebuild them.
//!
//! The handler needs from the composition root: the [`MeetingsDeps`] (graph, events, files,
//! jobs, db, clock) and the search service.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::DirectoryWrites;
use wrapt_graph::GraphError;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;
use wrapt_tasks_api::{CancelReason, DismissSuggestion, TasksError};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::fence;
use crate::process::suggest::skippable;

/// The plugin this handler purges.
const PLUGIN: &str = "meetings";
/// The owner prefix of every file Meetings stores (`<module>/<entity_type>/`, ADR-0014): the
/// recording originals and packages are owned by the meeting.
const FILES_PREFIX: &str = "meetings/meeting/";
/// The kind prefix of every Meetings job.
const JOBS_PREFIX: &str = "meetings.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Entities purged in the graph per transaction.
const GRAPH_PAGE: i64 = 200;

/// Every Meetings table except `purge_fence`, children before parents (foreign keys). A schema
/// test compares this list with the tables of the schema, so a new table cannot be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "transcript_segment",
    "chapter",
    "transcript_speaker",
    "action_item_followup",
    "action_item",
    "decision",
    "mention",
    "meeting_topic",
    "process_run",
    "insight_run",
    "transcript",
    "capture_event",
    "capture",
    "recording_ingest",
    "recording_source",
    "recording",
    "calendar_event_link",
    "calendar_event",
    "feedback",
    "meeting_company",
    "meeting_draft",
    "meeting_project",
    "participant",
    "merge_move",
    "directory_merged_state",
    "topic",
    "meeting",
    "series",
    "apply_ledger",
    "demo_record",
    "note_sync",
    "processed_event",
    "user_pref",
];

/// The Meetings purge handler, registered into the plugin purges at the composition root.
pub struct MeetingsPluginPurge {
    deps: MeetingsDeps,
    search: Arc<dyn SearchService>,
    directory: Option<Arc<dyn DirectoryWrites>>,
}

impl MeetingsPluginPurge {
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

    /// A handler over the Meetings dependencies and the search service (the one port the
    /// dependencies do not carry).
    #[must_use]
    pub fn new(deps: MeetingsDeps, search: Arc<dyn SearchService>) -> Self {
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
    tracing::warn!(error = %e, "the meetings purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for MeetingsPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("meetings.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        // 1. Jobs: cancel the queued ones; a running one fails the purge (it may create a task).
        self.cancel_jobs(&system).await?;
        // 2. Tasks.
        self.settle_tasks(&system).await?;
        // 3. Files.
        self.purge_files(&system).await?;
        // 3b. The Directory's mirror of what Meetings asserted.
        self.purge_directory_source(ctx.cx).await?;
        // 4. Graph.
        self.purge_graph(ctx.cx).await?;
        // 5. The outbox.
        self.drop_outbox(&system).await?;
        // 6. Rows.
        self.delete_rows(ctx.cx).await?;
        // 7. A download that finished after step 3.
        self.purge_files(&system).await?;
        // 8. Search, last: the source rows are gone and the provider reads nothing.
        self.search
            .purge_module(&system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }
}

impl MeetingsPluginPurge {
    /// Step 2: withdraw suggested tasks and clear the excerpts of accepted ones.
    async fn settle_tasks(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        // Mark what is owed. An unlinked suggestion owes nothing: it is superseded so the
        // Tasks step of a late run can never create a task for it.
        let mut tx = Tx::begin(&deps.db, SCHEMA, system).await.map_err(store)?;
        sqlx::query(
            "UPDATE meetings.action_item SET \
               c1_pending = CASE WHEN state = 'accepted' THEN 'clear' ELSE 'dismiss' END, \
               updated_at = $1 \
             WHERE task_ref IS NOT NULL AND text <> '' AND state IN ('suggested', 'accepted') \
               AND (c1_pending IS NULL OR c1_pending = 'update')",
        )
        .bind(system.now())
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        sqlx::query(
            "UPDATE meetings.action_item SET state = 'superseded', updated_at = $1 \
             WHERE task_ref IS NULL AND state = 'suggested'",
        )
        .bind(system.now())
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        tx.commit().await.map_err(store)?;

        let owed = self.owed_tasks(system).await?;
        if owed.is_empty() {
            return Ok(());
        }
        let Some(tasks) = deps.tasks_service() else {
            if deps.availability.tasks_purged() {
                // Tasks was purged: its rows are gone and only tombstones remain, so there is
                // nothing to withdraw or clear there. Every obligation is settled against them.
                tracing::info!("Tasks is purged; the purge settles its obligations at once");
                loop {
                    let owed = self.owed_tasks(system).await?;
                    if owed.is_empty() {
                        return Ok(());
                    }
                    for (item, _, _) in owed {
                        self.mark_settled(system, item).await?;
                    }
                }
            }
            // Disabled or in maintenance: the data is intact, so the obligations are owed and
            // the purge waits (the admin retries after enabling Tasks or purging it).
            tracing::info!("Tasks is unavailable; the purge waits for its obligations");
            return Err(failed("tasks obligations pending"));
        };
        for (item, task, pending) in owed {
            let done = if pending == "dismiss" {
                let input = DismissSuggestion {
                    reason: CancelReason::Superseded,
                    merged_into: None,
                };
                match tasks.dismiss(system, &task, input, None).await {
                    Ok(_) => Ok(()),
                    // A person accepted or edited it meanwhile: it keeps the excerpt, so the
                    // excerpt is cleared instead.
                    Err(TasksError::SuggestionEdited | TasksError::Invalid(_)) => tasks
                        .clear_source_excerpt(system, &task, None)
                        .await
                        .map(|_| ()),
                    Err(e) => Err(e),
                }
            } else {
                tasks
                    .clear_source_excerpt(system, &task, None)
                    .await
                    .map(|_| ())
            };
            match done {
                Ok(()) => {}
                Err(e) if skippable(&e) => {
                    tracing::warn!(error = %e, "Tasks refused a purge obligation; it is dropped");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Tasks did not settle a purge obligation");
                    return Err(failed("tasks obligations pending"));
                }
            }
            self.mark_settled(system, item).await?;
        }
        if self.owed_tasks(system).await?.is_empty() {
            Ok(())
        } else {
            Err(failed("tasks obligations pending"))
        }
    }

    /// An emptied text marks the item as settled: a retry does not owe it again.
    async fn mark_settled(&self, system: &Ctx, item: Uuid) -> Result<(), PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, system)
            .await
            .map_err(store)?;
        sqlx::query(
            "UPDATE meetings.action_item SET c1_pending = NULL, text = '', updated_at = $2, \
               state = CASE WHEN state = 'suggested' THEN 'superseded' ELSE state END \
             WHERE id = $1",
        )
        .bind(item)
        .bind(system.now())
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        tx.commit().await.map_err(store)
    }

    async fn owed_tasks(&self, system: &Ctx) -> Result<Vec<(Uuid, String, String)>, PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, system)
            .await
            .map_err(store)?;
        let rows = sqlx::query_as(
            "SELECT id, task_ref, c1_pending FROM meetings.action_item \
             WHERE task_ref IS NOT NULL AND c1_pending IN ('dismiss', 'clear') \
             ORDER BY id LIMIT 5000",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        Ok(rows)
    }

    /// Steps 3 and 7: the stored objects.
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

    /// Step 4: every Meetings entity leaves the graph; tombstones and keys stay.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM meetings.meeting WHERE id > $1 ORDER BY id LIMIT $2",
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

    /// Step 1: queued Meetings jobs are cancelled; a running one makes the handler fail (the
    /// fence stops its writes, and the admin retries once it has ended).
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
            return Err(failed("meetings jobs are still running"));
        }
        Ok(())
    }

    /// Step 5: the unpublished outbox rows.
    async fn drop_outbox(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        self.deps
            .events
            .drop_outbox_for_module(&self.deps.db, system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }

    /// Step 6: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        // A merged meeting points at the survivor: loosen the self reference first.
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
        sqlx::query("UPDATE meetings.meeting SET merged_into = NULL WHERE merged_into IS NOT NULL")
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        tx.commit().await.map_err(store)?;
        for table in DELETE_ORDER {
            loop {
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM meetings.{table} WHERE ctid IN \
                     (SELECT ctid FROM meetings.{table} LIMIT {BATCH})"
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
