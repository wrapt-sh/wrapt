//! The Analytics plugin purge handler (PL7, ADR-0115 section 8, plan T4).
//!
//! `AnalyticsPluginPurge` deletes everything Analytics stored when an admin purges the plugin.
//! Every step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays
//! in `maintenance`, and the admin calls it again. Order:
//!
//! 0. the plugin service already refused the purge while a legal hold (direct or inherited) covers
//!    an Analytics-owned graph entity, an open privacy request may touch it or an external
//!    deletion waits (the privacy safeguards); then here: the purge fence is set with the
//!    collector `quiesce` flag (it waits for the writers in flight, see [`crate::fence`]), queued
//!    `analytics.*` jobs are cancelled (a running one fails the purge), every collector instance
//!    seen in the last 24 hours must have reported `quiesced` since, and consent evidence that
//!    only the raw archive holds is replayed into `consent_records` and verified, before any
//!    archive object is deleted (ADR-0019, ADR-0068);
//! 1. graph: every metric, annotation and event-definition entity is deleted and purged, per
//!    entity (never the whole module `product`, whose dashboards are Product's);
//! 2. ClickHouse: the data tables are truncated (the erasure ledger `erased_subjects` and the
//!    consent evidence `consent_records` stay) and the `events_compact_<week>` staging tables the
//!    compaction job leaves are dropped, twice;
//!    Then the Directory deletes what Analytics asserted there (ADR-0126 section 11);
//! 3. the raw and PII archive buckets are emptied; the handler fails while objects remain;
//! 4. the unpublished outbox rows of the modules `analytics` and `product` are deleted (Analytics
//!    emits the `product.*` events, Product none);
//! 5. the Postgres rows, table by table in foreign-key order, in batches; the erasure ledgers
//!    (`erasure_tombstone`, `erasure_request`), `purge_fence`, `collector_seen` and the migration
//!    history stay, `identity_state` is reset to `pushed_seq = 0`;
//! 6. a final check of ClickHouse (including the staging tables) and the buckets;
//! 7. the search documents of the `product` provider (which indexes only metrics) are purged last,
//!    after the rows are gone: the provider reads nothing while the fence is set, so a delayed
//!    index operation cannot rebuild them.
//!
//! Without ClickHouse, or without an archive reader (no object store, or its bucket setup failed in
//! this process), the purge succeeds only when Postgres proves nothing was provisioned: no archive
//! ledger, missing-part, pod or reconcile record exists and no collector instance was ever served
//! a snapshot (`collector_seen` is kept, and written before a collector can write anything). An
//! empty reconciliation ledger alone proves nothing: the collector writes to ClickHouse and the
//! archive directly, before the reconciler runs. The proof runs once the fence is set and the
//! collectors have stopped, and before the first deletion.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, DerivedDataPurge};
use wrapt_analytics_clickhouse::{DICTIONARIES, PURGE_TABLES, STAGING_PREFIX};
use wrapt_analytics_ingest::archive::Record;
use wrapt_analytics_ingest::insert::{INSERT_SETTINGS, TOKEN_SETTING, token};
use wrapt_analytics_ingest::rows::ConsentRecordRow;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::DirectoryWrites;
use wrapt_graph::GraphError;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::SearchService;

use crate::SCHEMA;
use crate::archive::{ArchiveBucket, ArchiveReadError, ArchiveReader, batch_of_key, read_records};
use crate::fence;
use crate::service::AnalyticsDeps;

/// The plugin this handler purges.
const PLUGIN: &str = "analytics";
/// The graph module of the `MET` entities (and the search provider's module).
const SEARCH_MODULE: &str = crate::GRAPH_MODULE;
/// The modules whose unpublished outbox rows are dropped.
const OUTBOX_MODULES: [&str; 2] = [crate::MODULE, crate::GRAPH_MODULE];
/// The kind prefix of every Analytics job.
const JOBS_PREFIX: &str = "analytics.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Graph entities handled per transaction.
const GRAPH_PAGE: i64 = 200;
/// Ids per ClickHouse lookup.
const ID_CHUNK: usize = 500;
/// How often step 2 truncates.
const CLICKHOUSE_PASSES: usize = 2;

/// Every Analytics table except the kept ones, children before parents (foreign keys). A schema
/// test compares this list and [`KEPT_TABLES`] with the tables of the schema, so a new table
/// cannot be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "impact_readout",
    "annotation",
    "metric_certification",
    "metric_version",
    "metric",
    "event_property",
    "event_definition",
    "tracking_plan_version",
    "tracking_alert",
    "tool_request",
    "apply_ledger",
    "usage_summary_day",
    "account_member",
    "account",
    "person_merge",
    "identification",
    "identity_link",
    "identity_push_claim",
    "crm_sync_claim",
    "reconcile_claim",
    "expiry_obligation",
    "session_writer",
    "person",
    "processed_event",
    "job_cursor",
    "archive_missing",
    "archive_ledger",
    "archive_pod",
    "reconcile_state",
    "dedupe_rate",
    "peak_rate",
    "daily_salt",
    "consent_policy",
    "write_key",
    "browser_key",
    "internal_network",
    "property_host",
    "property",
];

/// The Analytics tables a purge keeps: the erasure ledgers (legal obligation, ADR-0019), the
/// `identity_state` row (reset, not deleted), the fence and the collector bookkeeping.
#[doc(hidden)]
pub const KEPT_TABLES: &[&str] = &[
    "erasure_tombstone",
    "erasure_request",
    "identity_state",
    "purge_fence",
    "collector_seen",
];

/// The Analytics purge handler, registered into the plugin purges at the composition root.
pub struct AnalyticsPluginPurge {
    deps: AnalyticsDeps,
    search: Arc<dyn SearchService>,
    derived: Vec<Arc<dyn DerivedDataPurge>>,
    directory: Option<Arc<dyn DirectoryWrites>>,
    expiry_gate: Option<ExpiryGate>,
}

/// A test gate of the expiry step, awaited between the recovery and the final count.
#[doc(hidden)]
pub type ExpiryGate = Arc<dyn Fn() -> futures_core::future::BoxFuture<'static, ()> + Send + Sync>;

impl AnalyticsPluginPurge {
    /// A handler over the Analytics dependencies and the search service (the one port the
    /// dependencies do not carry).
    #[must_use]
    pub fn new(deps: AnalyticsDeps, search: Arc<dyn SearchService>) -> Self {
        Self {
            deps,
            search,
            derived: Vec::new(),
            directory: None,
            expiry_gate: None,
        }
    }

    /// Test seam: awaited in step 0 between the expiry recovery and the final count.
    #[doc(hidden)]
    #[must_use]
    pub fn with_expiry_gate(mut self, gate: ExpiryGate) -> Self {
        self.expiry_gate = Some(gate);
        self
    }

    /// The handler with Analytics' write handle of the Directory, which deletes the product users
    /// and accounts Analytics asserted there.
    #[must_use]
    pub fn with_directory(mut self, directory: Arc<dyn DirectoryWrites>) -> Self {
        self.directory = Some(directory);
        self
    }

    /// The handler with the cleanup ports of the modules that derive data from Analytics rows
    /// (A/B's first exposures): their owners empty them, and the final check waits for it
    /// (ADR-0002, ADR-0115).
    #[must_use]
    pub fn with_derived(mut self, derived: Vec<Arc<dyn DerivedDataPurge>>) -> Self {
        self.derived = derived;
        self
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

/// A store failure. The failure text carries the underlying error (cut to 300 characters; the
/// store errors name neither credentials nor row data), so an operator reading the purge failure
/// sees the cause and not only that "a store did not answer".
fn store(e: impl std::fmt::Debug) -> PurgeFailure {
    tracing::warn!(error = ?e, "the analytics purge could not reach a store");
    let cause: String = format!("{e:?}").chars().take(300).collect();
    PurgeFailure(format!("a store did not answer: {cause}"))
}

fn derived_failure(e: AnalyticsError) -> PurgeFailure {
    store(e)
}

fn id_list(ids: &[Uuid]) -> String {
    ids.iter()
        .map(|id| format!("'{}'", id.hyphenated()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[async_trait]
impl PluginPurge for AnalyticsPluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("analytics.purge", self.deps.clock.clone());
        // 0. Quiesce.
        fence::set(&self.deps, ctx.cx).await.map_err(store)?;
        self.cancel_jobs(&system).await?;
        self.await_identity_push(&system).await?;
        self.await_sessions_write().await?;
        self.await_crm_sync(&system).await?;
        self.await_reconcile_loads(&system).await?;
        self.await_expiry(&system).await?;
        self.await_collectors(&system).await?;
        // Without ClickHouse or an archive reader nothing may have been provisioned: decided
        // before anything is deleted.
        if self.deps.clickhouse.is_none() || self.deps.archive.is_none() {
            self.prove_nothing_provisioned(ctx.cx).await?;
        }
        self.replay_consent().await?;
        // 1. Graph.
        self.purge_graph(ctx.cx).await?;
        // 2. ClickHouse.
        for _ in 0..CLICKHOUSE_PASSES {
            self.purge_clickhouse().await?;
        }
        // 2b. Data other modules derived from the rows just truncated, emptied by their owners.
        for port in &self.derived {
            port.purge_derived().await.map_err(derived_failure)?;
        }
        // 2c. What Analytics asserted in the Directory.
        self.purge_directory_source(&system).await?;
        // 3. The archive buckets.
        self.purge_archive().await?;
        // 4. The outbox.
        for module in OUTBOX_MODULES {
            self.deps
                .events
                .drop_outbox_for_module(&self.deps.db, &system, module)
                .await
                .map_err(store)?;
        }
        // 5. Rows.
        self.delete_rows(ctx.cx).await?;
        // 6. The final check.
        self.final_check().await?;
        // 7. Search, last.
        self.search
            .purge_module(&system, SEARCH_MODULE)
            .await
            .map_err(store)?;
        Ok(())
    }
}

impl AnalyticsPluginPurge {
    /// Step 2c: the Directory deletes what Analytics asserted there (ADR-0126 section 11). The step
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

    /// Step 0: queued Analytics jobs are cancelled; a running one makes the handler fail (the
    /// fence stops its writes, and the admin retries once it has ended).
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
            return Err(failed("analytics jobs are still running"));
        }
        Ok(())
    }

    /// Step 0: no identity push is in flight. A crashed push left a claim: an expired one is
    /// settled and removed here (no query of it runs in ClickHouse, its repair ran); a live one
    /// makes the purge fail, and the admin retries once it ended. Without ClickHouse in this
    /// process an expired claim cannot be settled and does not block: its row is deleted with the
    /// others.
    async fn await_identity_push(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let ch = self.deps.clickhouse.as_ref().and_then(|ch| {
            ch.databases()
                .get("analytics")
                .map(|database| (ch, database))
        });
        let left = crate::identity::push_claim::remaining_after_recovery(&self.deps.db, ch, system)
            .await
            .map_err(store)?;
        if left > 0 {
            return Err(failed("an identity push is in flight"));
        }
        Ok(())
    }

    /// Step 0: no session writer holds a lease (plan `db-external-calls-rest` D2.5). The fence is
    /// set, so no writer can claim a new one; an expired lease is settled and deleted (its queries
    /// killed and ended), a live one fails the purge and the admin retries once it ended. Without
    /// ClickHouse in this process an expired lease cannot be settled and does not block: its row
    /// is deleted with the others.
    async fn await_sessions_write(&self) -> Result<(), PurgeFailure> {
        let ch = self.deps.clickhouse.as_ref();
        if let Some(ch) = ch {
            crate::sessions::lock::recover_expired(&self.deps.db, ch)
                .await
                .map_err(store)?;
        }
        let left = crate::sessions::lock::remaining(&self.deps.db, ch.is_some())
            .await
            .map_err(store)?;
        if left > 0 {
            return Err(failed("a sessions write is in flight"));
        }
        Ok(())
    }

    /// Step 0: no CRM sync writer holds a claim (plan `db-external-calls-analytics` D1.9). The
    /// fence is set, so no run can claim a new one; an expired claim is taken over, settled,
    /// repaired and deleted, a live one fails the purge and the admin retries once it ended.
    /// Without ClickHouse (or its `dim` database) in this process an expired claim cannot be
    /// settled and does not block: its row is deleted with the others.
    async fn await_crm_sync(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let ch = self
            .deps
            .clickhouse
            .as_ref()
            .filter(|ch| ch.databases().get("dim").is_some());
        if let Some(ch) = ch {
            crate::crm_sync::claim::recover_expired(
                &self.deps.db,
                ch,
                system,
                crate::sessions::lock::LeaseTiming::default(),
            )
            .await
            .map_err(store)?;
        }
        let left = crate::crm_sync::claim::remaining(&self.deps.db, system, ch.is_some())
            .await
            .map_err(store)?;
        if left > 0 {
            return Err(failed("a CRM sync is in flight"));
        }
        Ok(())
    }

    /// Step 0: no archive load is in flight. An expired claim is recovered (its holder's queries
    /// settled, the row deleted); a live one, or one that could not be settled, fails the purge.
    /// Without ClickHouse in this process an expired claim cannot be settled and does not block:
    /// its row is deleted with the others.
    async fn await_reconcile_loads(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let ch = self.deps.clickhouse.as_ref();
        if let Some(ch) = ch {
            crate::reconciler::claim::recover_expired(
                &self.deps.db,
                ch,
                system,
                crate::sessions::lock::LeaseTiming::default(),
            )
            .await
            .map_err(store)?;
        }
        let left = crate::reconciler::claim::remaining(&self.deps.db, system, ch.is_some())
            .await
            .map_err(store)?;
        if left > 0 {
            return Err(failed(crate::reconciler::claim::IN_FLIGHT));
        }
        Ok(())
    }

    /// Step 0: no retention expiry is in flight (plan `db-external-calls-analytics` D3.7). The
    /// fence is set, so no expiry page executes its obligation and no parked one is taken over; an
    /// expired obligation is taken over, its old holder's queries settled, and left parked (step 5
    /// deletes it with the rows). A live one, or one whose old holder still has a query running,
    /// fails the purge, and so does one that expired after the recovery looked (only a row the recovery
    /// settled and parked is proven). Without ClickHouse in this process an expired obligation cannot be
    /// settled and does not block: its row is deleted with the others.
    async fn await_expiry(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let mut parked = None;
        if let Some(ch) = self.deps.clickhouse.as_ref() {
            parked = Some(
                crate::expire::obligation::recover_for_purge(
                    &self.deps.db,
                    ch,
                    system,
                    crate::sessions::lock::LeaseTiming::default(),
                )
                .await
                .map_err(store)?,
            );
        }
        if let Some(gate) = &self.expiry_gate {
            gate().await;
        }
        let left = crate::expire::obligation::remaining(&self.deps.db, system, parked.as_deref())
            .await
            .map_err(store)?;
        if left > 0 {
            return Err(failed(crate::expire::obligation::IN_FLIGHT));
        }
        Ok(())
    }

    /// Step 0: every collector instance seen in the last 24 hours has flushed and stopped.
    async fn await_collectors(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        let pending = fence::collectors_pending(&self.deps, system)
            .await
            .map_err(store)?;
        if pending.is_empty() {
            return Ok(());
        }
        tracing::warn!(instances = ?pending, "collector instances have not reported quiesced");
        Err(failed(
            "a collector instance has not stopped accepting events yet; retry in a minute",
        ))
    }

    /// Without ClickHouse or an archive reader: Postgres must prove that no ClickHouse or archive
    /// data was written. A collector instance that was ever served a snapshot may have written
    /// directly before any reconciliation record exists, so `collector_seen` counts as evidence.
    async fn prove_nothing_provisioned(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        let provisioned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM analytics.archive_ledger) \
                 OR EXISTS (SELECT 1 FROM analytics.archive_missing) \
                 OR EXISTS (SELECT 1 FROM analytics.archive_pod) \
                 OR EXISTS (SELECT 1 FROM analytics.reconcile_state \
                            WHERE last_success_started_at IS NOT NULL) \
                 OR EXISTS (SELECT 1 FROM analytics.collector_seen)",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        if provisioned {
            return Err(failed(
                "ClickHouse or the archive buckets are not reachable from this process but \
                 analytics data may have been written to them (archive records exist or a \
                 collector was served a snapshot); configure them and retry",
            ));
        }
        Ok(())
    }

    // ---- consent evidence -------------------------------------------------------------------

    /// Step 0: the consent records that only the raw archive holds are inserted into
    /// `consent_records` and verified, before any object is deleted. An object that cannot be
    /// decoded may hold evidence that cannot be proven safe: the purge fails and keeps it. Without
    /// ClickHouse any batch object fails the purge for the same reason.
    async fn replay_consent(&self) -> Result<(), PurgeFailure> {
        let Some(reader) = &self.deps.archive else {
            return Ok(());
        };
        let keys = list_batches(reader).await?;
        if keys.is_empty() {
            return Ok(());
        }
        let Some(ch) = &self.deps.clickhouse else {
            return Err(failed(
                "archive objects hold consent evidence but ClickHouse is not configured in \
                 this process; configure it and retry",
            ));
        };
        let database = ch
            .databases()
            .get("analytics")
            .ok_or_else(|| failed("no analytics database is registered"))?
            .to_owned();
        for key in keys {
            let records = match read_records(reader, ArchiveBucket::Events, &key).await {
                Ok(records) => records,
                // Deleted since the listing (a retry, or the lifecycle rule).
                Err(ArchiveReadError::NotFound) => continue,
                Err(e) => {
                    tracing::warn!(error = ?e, "an archive object cannot be read for the consent replay");
                    return Err(failed(
                        "an archive object could not be read, so its consent evidence cannot be \
                         proven safe; nothing was deleted",
                    ));
                }
            };
            let consent: Vec<ConsentRecordRow> = records
                .into_iter()
                .filter_map(|r| match r {
                    Record::Consent(c) => Some(c),
                    _ => None,
                })
                .collect();
            if consent.is_empty() {
                continue;
            }
            let batch = batch_of_key(&key).unwrap_or_else(Uuid::nil);
            replay_part(ch, &database, batch, &consent).await?;
        }
        Ok(())
    }

    // ---- graph ------------------------------------------------------------------------------

    /// Step 1: every metric, annotation and event-definition entity is deleted and purged, a page
    /// per transaction. A second call finds them purged already.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        for table in ["metric", "annotation", "event_definition"] {
            let mut after = Uuid::nil();
            loop {
                // fence-ok: the purge itself.
                let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql =
                    format!("SELECT id FROM analytics.{table} WHERE id > $1 ORDER BY id LIMIT $2");
                let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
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

    // ---- ClickHouse -------------------------------------------------------------------------

    /// Step 2: truncate the data tables, drop the compaction staging tables, reload the
    /// dictionaries. Without ClickHouse there is nothing to do (proven at the start).
    async fn purge_clickhouse(&self) -> Result<(), PurgeFailure> {
        let Some(ch) = &self.deps.clickhouse else {
            return Ok(());
        };
        for (placeholder, table) in PURGE_TABLES {
            let Some(db) = ch.databases().get(placeholder) else {
                continue;
            };
            ch.execute(&format!("TRUNCATE TABLE IF EXISTS `{db}`.`{table}`"))
                .await
                .map_err(store)?;
        }
        if let Some(db) = ch.databases().get("analytics") {
            for name in staging_tables(ch, db).await? {
                ch.execute(&format!("DROP TABLE IF EXISTS `{db}`.`{name}` SYNC"))
                    .await
                    .map_err(store)?;
            }
        }
        for (placeholder, dictionary) in DICTIONARIES {
            let Some(db) = ch.databases().get(placeholder) else {
                continue;
            };
            // Best effort: a dictionary that cannot reload is reloaded by its own lifetime.
            if let Err(e) = ch
                .execute(&format!("SYSTEM RELOAD DICTIONARY `{db}`.`{dictionary}`"))
                .await
            {
                tracing::warn!(error = %e, "a dictionary could not be reloaded after the purge");
            }
        }
        Ok(())
    }

    // ---- the archive ------------------------------------------------------------------------

    /// Step 3: every object of both buckets is deleted; the handler fails while any remains.
    async fn purge_archive(&self) -> Result<(), PurgeFailure> {
        let Some(reader) = &self.deps.archive else {
            return Ok(());
        };
        for bucket in [ArchiveBucket::Events, ArchiveBucket::Pii] {
            for key in reader.list(bucket, "").await.map_err(store)? {
                reader.delete(bucket, &key).await.map_err(store)?;
            }
            if !reader.list(bucket, "").await.map_err(store)?.is_empty() {
                return Err(failed("archive objects are still being deleted"));
            }
        }
        Ok(())
    }

    // ---- Postgres ---------------------------------------------------------------------------

    /// Step 5: the rows, table by table in batches, each batch in its own transaction.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        for table in DELETE_ORDER {
            loop {
                // fence-ok: the purge itself.
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM analytics.{table} WHERE ctid IN \
                     (SELECT ctid FROM analytics.{table} LIMIT {BATCH})"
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
        // The identity push restarts from the beginning when the plugin is enabled again.
        // fence-ok: the purge itself.
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
        sqlx::query("UPDATE analytics.identity_state SET pushed_seq = 0")
            .execute(&mut *tx)
            .await
            .map_err(store)?;
        tx.commit().await.map_err(store)
    }

    // ---- the final check --------------------------------------------------------------------

    /// Step 6: nothing was written after the sweep: the purged tables and the staging tables are
    /// empty and the buckets hold no object.
    async fn final_check(&self) -> Result<(), PurgeFailure> {
        if let Some(ch) = &self.deps.clickhouse {
            for (placeholder, table) in PURGE_TABLES {
                let Some(db) = ch.databases().get(placeholder) else {
                    continue;
                };
                let rows: u64 = ch
                    .client()
                    .query_raw(&format!("SELECT count() FROM `{db}`.`{table}`"))
                    .fetch_one::<u64>()
                    .await
                    .map_err(|e| store(ch.map_error(&e)))?;
                if rows > 0 {
                    return Err(failed("ClickHouse still holds analytics rows; retry"));
                }
            }
            if let Some(db) = ch.databases().get("analytics")
                && !staging_tables(ch, db).await?.is_empty()
            {
                return Err(failed("a compaction staging table is still there; retry"));
            }
        }
        for port in &self.derived {
            if port.derived_rows().await.map_err(derived_failure)? > 0 {
                return Err(failed(
                    "derived data of another module is still there; retry",
                ));
            }
        }
        if let Some(reader) = &self.deps.archive {
            for bucket in [ArchiveBucket::Events, ArchiveBucket::Pii] {
                if !reader.list(bucket, "").await.map_err(store)?.is_empty() {
                    return Err(failed(
                        "the archive received objects after the purge; retry",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// The keys of the batch objects (events and consent records) in the raw bucket.
async fn list_batches(reader: &Arc<dyn ArchiveReader>) -> Result<Vec<String>, PurgeFailure> {
    Ok(reader
        .list(ArchiveBucket::Events, "")
        .await
        .map_err(store)?
        .into_iter()
        .filter(|k| k.ends_with(".ndjson.zst"))
        .collect())
}

/// The `events_compact_<week>` staging tables of the compaction job (data tables only: the
/// read-contract views and every other table stay).
async fn staging_tables(ch: &ClickHouse, database: &str) -> Result<Vec<String>, PurgeFailure> {
    let like = STAGING_PREFIX.replace('_', "\\_");
    let names: Vec<String> = ch
        .client()
        .query_raw(&format!(
            "SELECT name FROM system.tables WHERE database = '{database}' \
             AND name LIKE '{like}%' AND engine NOT IN ('View', 'MaterializedView') ORDER BY name"
        ))
        .fetch_all::<String>()
        .await
        .map_err(|e| store(ch.map_error(&e)))?;
    // Only `events_compact_` followed by digits (the week), never a table that merely starts so.
    Ok(names
        .into_iter()
        .filter(|n| {
            n.strip_prefix(STAGING_PREFIX)
                .is_some_and(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()))
        })
        .collect())
}

/// Inserts the consent records of one archive object that `consent_records` does not hold yet,
/// then verifies that every one of them is there.
async fn replay_part(
    ch: &ClickHouse,
    database: &str,
    batch: Uuid,
    rows: &[ConsentRecordRow],
) -> Result<(), PurgeFailure> {
    let held = |uuids: Vec<Uuid>| async move {
        let mut present: BTreeSet<Uuid> = BTreeSet::new();
        for chunk in uuids.chunks(ID_CHUNK) {
            let found: Vec<String> = ch
                .client()
                .query_raw(&format!(
                    "SELECT DISTINCT toString(uuid) FROM `{database}`.consent_records \
                     WHERE uuid IN ({})",
                    id_list(chunk)
                ))
                .fetch_all::<String>()
                .await
                .map_err(|e| store(ch.map_error(&e)))?;
            present.extend(found.iter().filter_map(|s| Uuid::parse_str(s).ok()));
        }
        Ok::<_, PurgeFailure>(present)
    };
    let present = held(rows.iter().map(|r| r.uuid).collect()).await?;
    let missing: Vec<&ConsentRecordRow> =
        rows.iter().filter(|r| !present.contains(&r.uuid)).collect();
    if !missing.is_empty() {
        let mut client = ch.insert_client().with_database(database);
        for (name, value) in INSERT_SETTINGS {
            client = client.with_setting(*name, *value);
        }
        client = client.with_setting(TOKEN_SETTING, token(batch, Some("consent")));
        let work = async {
            let mut insert = client.insert::<ConsentRecordRow>("consent_records").await?;
            for row in missing {
                insert.write(row).await?;
            }
            insert.end().await
        };
        tokio::time::timeout(ch.timeout(), work)
            .await
            .map_err(|_| failed("ClickHouse timed out replaying consent evidence"))?
            .map_err(|e| store(ch.map_error(&e)))?;
    }
    let present = held(rows.iter().map(|r| r.uuid).collect()).await?;
    if rows.iter().any(|r| !present.contains(&r.uuid)) {
        return Err(failed(
            "consent evidence from the archive could not be verified in ClickHouse; nothing was deleted",
        ));
    }
    Ok(())
}
