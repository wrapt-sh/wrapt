//! The Revenue plugin purge handler (PL7, ADR-0115 section 8, plan T4), modelled on Meetings'.
//!
//! `RevenuePluginPurge` deletes everything Revenue stored when an admin purges the plugin. Every
//! step is idempotent and resumable: a failure returns a [`PurgeFailure`], the plugin stays in
//! `maintenance`, and the admin calls it again.
//!
//! Order:
//! 0. the purge fence is set first (it waits for the claim and completion transactions in flight
//!    and stops every later fenced write); expired raw batch claims are reconciled, and the purge
//!    fails while a claim remains (`a raw write is in flight`: a ClickHouse insert may still be
//!    running) or while an archive flush claim has a live lease (`an archive flush is in flight`:
//!    its holder renews the lease until every put it started has answered; an expired claim does
//!    not block, its holder has died) or while a dictionary push claim remains (`a dictionary
//!    push is in flight`; an expired one is first settled through ClickHouse and deleted, the
//!    purge truncates the tables and deletes the ledger); then queued `revenue.*` jobs are
//!    cancelled; while one still runs the purge fails;
//! 1. dbt builds: the runner is asked to stop the invocation of every build that is not
//!    `published` (a failed or cancelled build may still own a container whose cleanup failed)
//!    and to confirm; a non-final build is marked cancelled. A build that cannot be stopped, or a
//!    runner that cannot check (`runner = "none"`, or an incomplete Docker configuration after a
//!    restart) while such a build row exists, fails the purge;
//! 2. ClickHouse: the `revenue_api` views are replaced by zero-row definitions, the build
//!    databases are dropped, every table of [`PURGE_TABLES`](wrapt_revenue_clickhouse::PURGE_TABLES)
//!    is truncated. A missing `[clickhouse]` configuration is a failure unless Postgres proves no
//!    warehouse was ever provisioned;
//! 3. the raw archive bucket is emptied, every key with all its versions;
//! 4. the Stripe customer entities leave the graph (links and content cleared, tombstones and the
//!    reserved keys stay), and what Revenue asserted in the Directory goes, with the records
//!    nothing else holds;
//! 5. the unpublished outbox rows are deleted;
//! 6. the Revenue rows are deleted table by table in foreign-key order, in batches
//!    ([`DELETE_ORDER`]); the sealing keys go last, after the archive objects. Kept: the
//!    `purge_fence` row and the erasure ledger of ADR-0019 (`privacy_tombstone`) with the minimal
//!    `source` rows its foreign key needs, sanitized and moved to a `purged_<hex>` key so the
//!    original key can be connected again (the sources without a tombstone are deleted first);
//! 7. a final check of steps 2 and 3 for a write that landed after them;
//! 8. the search documents are purged last (Revenue has no search provider: a check).

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_revenue_clickhouse::{PURGE_TABLES, SCHEMA as CLICKHOUSE_SCHEMA};
use wrapt_search_api::SearchService;

use crate::archive::ArchiveError;
use crate::fence;
use crate::pii::literal;
use crate::runner::RunnerError;
use crate::{RevenueDeps, SCHEMA};

/// The plugin this handler purges.
const PLUGIN: &str = "revenue";
/// The kind prefix of every Revenue job.
const JOBS_PREFIX: &str = "revenue.";
/// Rows deleted per statement.
const BATCH: i64 = 1_000;
/// Entities purged in the graph per transaction.
const GRAPH_PAGE: i64 = 200;
/// Whether the key of `source` is one of the candidates this purge allocates for its own id, so a
/// source is "already moved" only by that proof and never by the shape of a key a user could
/// have chosen. SQL fragment over the table `revenue.source`.
const MOVED: &str = "EXISTS (SELECT 1 FROM generate_series(0, 7) AS n \
     WHERE revenue.source.key = 'purged_' || substr(md5(revenue.source.id::text || ':' || n::text), 1, 24))";
/// Candidate keys tried per retained source.
const KEY_ATTEMPTS: i32 = 8;
/// The value that marks a sanitized (kept) source row.
const PURGED_MARK: &str = "purged:";

/// Every Revenue table the handler deletes row by row, children before parents (foreign keys),
/// the sealing keys last. Not listed: `purge_fence` (kept), `privacy_tombstone` and `source`
/// (kept, the source rows sanitized). A schema test compares the list with the tables of the
/// schema, so a new table cannot be forgotten.
#[doc(hidden)]
pub const DELETE_ORDER: &[&str] = &[
    "customer_state",
    "movement_ledger",
    "build",
    "build_state",
    "ingestion_job",
    "stripe_event",
    "fetch_request",
    "archive_outbox",
    "archive_flush",
    "raw_batch",
    "seat_setting",
    "price_override",
    "mrr_override",
    "exclusion",
    "customer_link",
    "link_suggestion",
    "price_notified",
    "dict_pushed",
    "dict_push_claim",
    "account_trait",
    "account_company",
    "segment",
    "methodology_change",
    "merge_move",
    "directory_merged_state",
    "processed_event",
    "pii_key",
];

/// The tables the purge keeps (the erasure ledger of ADR-0019, the fence and the sources the
/// ledger needs).
#[doc(hidden)]
pub const KEPT_TABLES: &[&str] = &["purge_fence", "privacy_tombstone", "source"];

/// The Revenue purge handler, registered into the plugin purges at the composition root.
pub struct RevenuePluginPurge {
    deps: RevenueDeps,
    search: Arc<dyn SearchService>,
}

impl RevenuePluginPurge {
    /// Settles the expired dictionary push claims: a claim whose lease has ended and whose
    /// ClickHouse writes have finished is deleted, nothing is replayed (the purge truncates the
    /// tables and deletes the ledger). A claim that cannot be settled stays and fails the check.
    async fn settle_dict_claims(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let Some(ch) = &self.deps.clickhouse else {
            return Ok(());
        };
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        let expired: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT table_name, id FROM revenue.dict_push_claim WHERE lease_until <= clock_timestamp()",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(store)?;
        drop(tx);
        for (table, id) in expired {
            match crate::raw::claim::settled(ch, &crate::dict::prefix(id)).await {
                Ok(true) => {
                    let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
                    sqlx::query(
                        "DELETE FROM revenue.dict_push_claim WHERE table_name = $1 AND id = $2",
                    )
                    .bind(&table)
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .map_err(store)?;
                    tx.commit().await.map_err(store)?;
                }
                Ok(false) => {}
                Err(e) => tracing::error!(
                    error = %e, %table, claim = %id,
                    "revenue purge: a dictionary push claim could not be settled"
                ),
            }
        }
        Ok(())
    }

    /// A raw writer's claim that still stands means a ClickHouse write may be in flight; an
    /// archive flush claim with a live lease means an upload may be in flight (its holder renews
    /// the lease until every put it started has answered); a dictionary push claim means an
    /// insert may be in flight.
    async fn check_no_claims(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM revenue.raw_batch")
            .fetch_one(&mut *tx)
            .await
            .map_err(store)?;
        drop(tx);
        if n > 0 {
            return Err(failed("a raw write is in flight"));
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        let (live,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM revenue.archive_flush WHERE lease_until > clock_timestamp()",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
        drop(tx);
        if live > 0 {
            return Err(failed("an archive flush is in flight"));
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        let (pushes,): (i64,) = sqlx::query_as("SELECT count(*) FROM revenue.dict_push_claim")
            .fetch_one(&mut *tx)
            .await
            .map_err(store)?;
        drop(tx);
        if pushes > 0 {
            return Err(failed("a dictionary push is in flight"));
        }
        Ok(())
    }

    /// A handler over the Revenue dependencies and the search service (the one port the
    /// dependencies do not carry).
    #[must_use]
    pub fn new(deps: RevenueDeps, search: Arc<dyn SearchService>) -> Self {
        Self { deps, search }
    }
}

fn failed(why: &str) -> PurgeFailure {
    PurgeFailure(why.to_owned())
}

fn store(e: impl std::fmt::Display) -> PurgeFailure {
    tracing::warn!(error = %e, "the revenue purge could not reach a store");
    PurgeFailure("a store did not answer".to_owned())
}

#[async_trait]
impl PluginPurge for RevenuePluginPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        let system = Ctx::system("revenue.purge", self.deps.clock.clone());
        // 0. Quiesce: fence first, then drain.
        fence::set_purge_fence(&self.deps, ctx.cx)
            .await
            .map_err(store)?;
        // Raw batch claims: expired ones are settled, any that remains fails the purge.
        if let Some(ch) = &self.deps.clickhouse {
            crate::raw::claim::reconcile_expired(
                &self.deps.db,
                ch,
                &self.deps.clock,
                crate::raw::claim::Filter::All,
            )
            .await;
        }
        self.settle_dict_claims(ctx.cx).await?;
        self.check_no_claims(ctx.cx).await?;
        self.cancel_jobs(&system).await?;
        // 1. Running dbt builds.
        self.stop_builds(ctx.cx).await?;
        // 2. ClickHouse.
        self.purge_clickhouse(ctx.cx).await?;
        // 3. The raw archive bucket.
        self.purge_archive().await?;
        // 4. Graph.
        self.purge_graph(ctx.cx).await?;
        self.purge_directory_source(ctx.cx).await?;
        // 5. The outbox.
        self.drop_outbox(&system).await?;
        // 6. Rows.
        self.delete_rows(ctx.cx).await?;
        // 7. A write that landed after steps 2 and 3.
        self.purge_clickhouse(ctx.cx).await?;
        self.purge_archive().await?;
        // 8. Search, last.
        self.search
            .purge_module(&system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }
}

impl RevenuePluginPurge {
    /// Step 0: queued, scheduled and retrying `revenue.*` jobs are cancelled; a running one makes
    /// the handler fail (the fence stops its writes, and the admin retries once it has ended).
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
            return Err(failed("revenue jobs are still running"));
        }
        Ok(())
    }

    /// Step 1: every build that is not `published` has its dbt invocation stopped (and confirmed
    /// by the runner), a failed build included: the workflow clears its handle after a cleanup
    /// that may have failed, and nothing records that the container is gone. A build not in a final
    /// status is then marked cancelled. A runner that cannot check (no runner configured, for
    /// instance after a restart that lost the Docker configuration) fails the purge while such a
    /// row exists, because a detached container may have survived; with no such row it has
    /// nothing to check. The build database name stays on the row, so a retry finds the
    /// invocation again.
    async fn stop_builds(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
        let open: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, database FROM revenue.build \
             WHERE status <> 'published' ORDER BY number",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        for (id, database) in open {
            match deps.runner.stop(&database).await {
                Ok(()) => {}
                Err(RunnerError::Unavailable) => {
                    tracing::warn!(%database, "no dbt runner can check the invocation of a build");
                    return Err(failed("cannot check running builds"));
                }
                Err(e) => {
                    tracing::warn!(error = %e, %database, "a dbt invocation could not be stopped");
                    return Err(failed("a build is still running"));
                }
            }
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            sqlx::query(
                "UPDATE revenue.build SET status = 'cancelled', finished_at = $2, \
                   error_code = 'plugin_purged', is_current = false \
                 WHERE id = $1 AND status IN ('queued', 'running', 'testing', 'publishing')",
            )
            .bind(id)
            .bind(cx.now())
            .execute(&mut *tx)
            .await
            .map_err(store)?;
            tx.commit().await.map_err(store)?;
        }
        Ok(())
    }

    /// Whether Postgres proves that no warehouse was ever provisioned: no build row and no source
    /// that is not a sanitized leftover of an earlier purge.
    async fn no_warehouse_was_provisioned(&self, cx: &Ctx) -> Result<bool, PurgeFailure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(store)?;
        let any: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.build) \
                 OR EXISTS (SELECT 1 FROM revenue.source WHERE warehouse_id NOT LIKE $1)",
        )
        .bind(format!("{PURGED_MARK}%"))
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        Ok(!any)
    }

    /// Step 2 (and 7): the warehouse. Replace the views, drop the build databases, truncate the
    /// tables. Idempotent.
    async fn purge_clickhouse(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let Some(ch) = self.deps.clickhouse.as_ref() else {
            // A missing configuration is not a deletion.
            return if self.no_warehouse_was_provisioned(cx).await? {
                Ok(())
            } else {
                Err(failed("clickhouse not configured"))
            };
        };
        let db = |logical: &str| ch.databases().get(logical).unwrap_or(logical).to_owned();
        let exec = |sql: String| async move {
            ch.client()
                .query_raw(&sql)
                .execute()
                .await
                .map_err(|e| store(ch.map_error(&e)))
        };
        // The views first: zero rows, no reference to a build database.
        let api = db("revenue_api");
        for (name, body) in zero_row_views() {
            exec(format!("CREATE OR REPLACE VIEW `{api}`.`{name}` AS {body}")).await?;
        }
        // Every build database (`${stem}_b<number>`, the pattern of the publication step).
        let raw = db("revenue_raw");
        let stem = raw.strip_suffix("_raw").unwrap_or(&raw).to_owned();
        let builds: Vec<String> = ch
            .client()
            .query_raw(&format!(
                "SELECT name FROM system.databases WHERE match(name, {}) ORDER BY name",
                literal(&format!("^{stem}_b[0-9]+$"))
            ))
            .fetch_all::<String>()
            .await
            .map_err(|e| store(ch.map_error(&e)))?;
        for name in builds {
            exec(format!("DROP DATABASE IF EXISTS `{name}` SYNC")).await?;
        }
        // The tables (the migration ledger stays).
        for (logical, table) in PURGE_TABLES {
            exec(format!(
                "TRUNCATE TABLE IF EXISTS `{}`.`{table}`",
                db(logical)
            ))
            .await?;
        }
        Ok(())
    }

    /// Steps 3 and 7: every object of the raw archive bucket, with all its versions. Fails while a
    /// listing is not empty after the pass.
    async fn purge_archive(&self) -> Result<(), PurgeFailure> {
        let archive = &self.deps.archive;
        let keys = match archive.list("").await {
            Ok(keys) => keys,
            // A bucket that was never created holds nothing.
            Err(ArchiveError::NotFound) => return Ok(()),
            Err(e) => return Err(store(e)),
        };
        for key in keys {
            archive.delete(&key).await.map_err(store)?;
        }
        match archive.list("").await {
            Ok(rest) if rest.is_empty() => Ok(()),
            Ok(_) => Err(failed("archive objects remain")),
            Err(ArchiveError::NotFound) => Ok(()),
            Err(e) => Err(store(e)),
        }
    }

    /// Step 4: every Revenue entity (the Stripe customers) leaves the graph; tombstones and keys
    /// stay.
    async fn purge_graph(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut after = Uuid::nil();
        loop {
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
            let last = deps
                .graph
                .purge_module_page(&mut tx, PLUGIN, after, GRAPH_PAGE)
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

    /// Step 4: the Directory deletes what Revenue asserted there (ADR-0126 section 11). The step
    /// waits for a running C15 erasure through the shared lock `purge_source` takes first
    /// (`wrapt_directory_api::MERGE_ERASURE_LOCK`), and runs again on a transient conflict.
    async fn purge_directory_source(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let Some(directory) = &self.deps.directory else {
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

    /// Step 5: the unpublished outbox rows.
    async fn drop_outbox(&self, system: &Ctx) -> Result<(), PurgeFailure> {
        self.deps
            .events
            .drop_outbox_for_module(&self.deps.db, system, PLUGIN)
            .await
            .map_err(store)?;
        Ok(())
    }

    /// Step 6: the rows, table by table in batches, each batch in its own transaction, then the
    /// sources.
    async fn delete_rows(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        for table in DELETE_ORDER {
            loop {
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let sql = format!(
                    "DELETE FROM revenue.{table} WHERE ctid IN \
                     (SELECT ctid FROM revenue.{table} LIMIT {BATCH})"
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
        // The sources. Every source without an erasure tombstone goes first, so a live source that
        // squatted on a tombstone key candidate is gone before the retained ones move.
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
        sqlx::query(
            "DELETE FROM revenue.source \
             WHERE id NOT IN (SELECT source_id FROM revenue.privacy_tombstone)",
        )
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        // The ones an erasure tombstone needs stay with neutral values (the id, key and project
        // are all that remain).
        sqlx::query(
            "UPDATE revenue.source SET \
               label = 'Purged', connection_id = gen_random_uuid(), \
               stripe_account_id = $1 || id::text, api_version = '', currency = 'XXX', \
               reporting_timezone = 'UTC', seat_metadata_key = 'product_name', \
               workspace_metadata_key = NULL, status = 'paused', pause_reason = NULL, \
               consecutive_failures = 0, last_webhook_at = NULL, last_event_at = NULL, \
               last_pull_at = NULL, last_backfill_at = NULL, backfill_started_at = NULL, \
               backfill_not_before = NULL, backfill_replan = '{}', backfill_since = NULL, \
               webhook_alerted_at = NULL, catalog_expanded_at = NULL, created_by = NULL, \
               warehouse_id = $1 || id::text, version = 1, updated_at = $2 \
             WHERE id IN (SELECT source_id FROM revenue.privacy_tombstone) \
               AND stripe_account_id NOT LIKE $3",
        )
        .bind(PURGED_MARK)
        .bind(cx.now())
        .bind(format!("{PURGED_MARK}%"))
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        tx.commit().await.map_err(store)?;
        self.release_tombstone_keys(cx).await
    }

    /// Moves each retained source whose key is not yet a tombstone key to
    /// `purged_<24 hex of md5(id:n)>`, so the original key can be connected again. Each source is
    /// moved in its own transaction; a unique violation of the per-project key index (another
    /// retained tombstone holds the candidate) tries the next attempt. A source already at a
    /// tombstone key is left alone, so a retry never moves it twice.
    async fn release_tombstone_keys(&self, cx: &Ctx) -> Result<(), PurgeFailure> {
        let deps = &self.deps;
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
        let pending: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM revenue.source WHERE NOT {MOVED} ORDER BY id"
        )))
        .fetch_all(&mut *tx)
        .await
        .map_err(store)?;
        tx.rollback().await.map_err(store)?;
        for id in pending {
            let mut moved = false;
            for attempt in 0..KEY_ATTEMPTS {
                let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(store)?;
                let done = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE revenue.source SET \
                       key = 'purged_' || substr(md5(id::text || ':' || $2::text), 1, 24), \
                       updated_at = $3 \
                     WHERE id = $1 AND NOT {MOVED}"
                )))
                .bind(id)
                .bind(attempt)
                .bind(cx.now())
                .execute(&mut *tx)
                .await;
                match done {
                    Ok(_) => {
                        tx.commit().await.map_err(store)?;
                        moved = true;
                        break;
                    }
                    Err(e)
                        if e.as_database_error()
                            .is_some_and(sqlx::error::DatabaseError::is_unique_violation) =>
                    {
                        tx.rollback().await.map_err(store)?;
                    }
                    Err(e) => return Err(store(e)),
                }
            }
            if !moved {
                return Err(failed("a source key could not be released"));
            }
        }
        Ok(())
    }
}

/// The zero-row definition of every `revenue_api` view, read from the migration that creates it
/// (the typed `WHERE 0` placeholders): `(view name, SELECT body)`.
fn zero_row_views() -> Vec<(String, String)> {
    const HEAD: &str = "CREATE VIEW IF NOT EXISTS ${revenue_api}.";
    let mut out = Vec::new();
    for m in CLICKHOUSE_SCHEMA.migrations {
        let mut rest = m.sql;
        while let Some(i) = rest.find(HEAD) {
            rest = &rest[i + HEAD.len()..];
            let Some((name, tail)) = rest.split_once(" AS") else {
                break;
            };
            let end = tail.find(';').unwrap_or(tail.len());
            let body = tail[..end].trim().to_owned();
            // Only the migration of the stable `revenue_api` views creates placeholders.
            if body.contains("WHERE 0") {
                out.push((name.trim().to_owned(), body));
            }
            rest = &tail[end..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_zero_row_views_are_the_two_api_placeholders() {
        let views = zero_row_views();
        let names: Vec<&str> = views.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["account_revenue_facts", "account_revenue_summary"]);
        for (name, body) in &views {
            assert!(body.starts_with("SELECT"), "{name}: {body}");
            assert!(body.ends_with("WHERE 0"), "{name}");
            assert!(!body.contains("${"), "{name}");
        }
    }

    #[test]
    fn the_delete_order_has_no_duplicate_and_no_keeper() {
        let mut seen = std::collections::BTreeSet::new();
        for table in DELETE_ORDER {
            assert!(seen.insert(*table), "{table} twice");
            assert!(!KEPT_TABLES.contains(table), "{table} is kept");
        }
    }

    #[test]
    fn the_sealing_keys_go_last() {
        assert_eq!(DELETE_ORDER.last(), Some(&"pii_key"));
    }
}
