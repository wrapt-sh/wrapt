//! The durable claim of a raw write batch (plan `db-revenue-ingest-claim`, ADR-0074 §7).
//!
//! The raw writer commits a `revenue.raw_batch` row (batch id, source, the customers whose personal
//! fields it writes in clear, a lease) in a short transaction, inserts into ClickHouse with no
//! transaction open, and deletes the claim in a second short transaction. A claim is deleted only
//! after ClickHouse confirmed the batch's writes are finished: every insert answered, or
//! [`reconcile_expired`] found none of the batch's queries running, flushed the async insert queue
//! and found no entry of the batch left. Every release first runs the release repair: the batch's
//! rows of a customer erased while the batch was in flight are pseudonymised.
//!
//! The ClickHouse statements here run with no Postgres transaction open.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};

use super::columns::Table;
use super::writer::SourceRef;
use crate::SCHEMA;

/// How long after its last insert may have been sent a claim's lease runs: the writer stops
/// sending this long before the lease ends.
pub(crate) const LEASE_GRACE: Duration = Duration::from_secs(60);

/// The ClickHouse query id of one table's insert of a batch.
pub(crate) fn query_id(batch: Uuid, table: Table) -> String {
    format!("{}{}", query_prefix(batch), table.name())
}

/// The prefix every query id of a batch starts with.
pub(crate) fn query_prefix(batch: Uuid) -> String {
    format!("revenue-raw-{batch}-")
}

/// A claim row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct Claim {
    pub(crate) id: Uuid,
    pub(crate) source_id: Uuid,
    pub(crate) source_key: String,
    pub(crate) clear_customers: Vec<String>,
    /// The newest `_fetched_at` of the batch's rows, epoch milliseconds.
    pub(crate) max_fetched_ms: i64,
}

/// Which expired claims [`reconcile_expired`] takes.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Filter<'a> {
    /// Every expired claim.
    All,
    /// The expired claims of one source that list at least one of the customers (the erasure).
    Source { id: Uuid, customers: &'a [String] },
}

/// Inserts the claim in the caller's (claim) transaction. The lease ends `budget + LEASE_GRACE`
/// after the database clock now.
pub(crate) async fn insert(
    tx: &mut Tx,
    batch: Uuid,
    source: &SourceRef,
    clear_customers: &[String],
    max_fetched_ms: i64,
    budget: Duration,
) -> Result<(), sqlx::Error> {
    let lease = (budget + LEASE_GRACE).as_secs_f64();
    sqlx::query(
        "INSERT INTO revenue.raw_batch (id, source_id, source_key, clear_customers, claimed_at, lease_until, max_fetched_at)
         VALUES ($1, $2, $3, $4, clock_timestamp(), clock_timestamp() + $5::float8 * interval '1 second',
                 timestamptz 'epoch' + $6::bigint * interval '1 millisecond')",
    )
    .bind(batch)
    .bind(source.id)
    .bind(&source.key)
    .bind(clear_customers)
    .bind(lease)
    .bind(max_fetched_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Sets the environment's dirty flag (D11).
pub(crate) async fn mark_dirty(tx: &mut Tx, now: Timestamp) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO revenue.build_state (id, dirty_since) VALUES (1, $1) \
         ON CONFLICT (id) DO UPDATE SET \
           dirty_since = GREATEST(COALESCE(revenue.build_state.dirty_since, $1), $1)",
    )
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Deletes the claim; whether a row was there.
pub(crate) async fn delete(tx: &mut Tx, batch: Uuid) -> Result<bool, sqlx::Error> {
    let n = sqlx::query("DELETE FROM revenue.raw_batch WHERE id = $1")
        .bind(batch)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    Ok(n == 1)
}

/// The release transaction: reads the fence, deletes the claim and sets the dirty flag unless the
/// fence is set (an abandoned or failed batch may have landed rows that no completion announced).
/// The caller has made sure ClickHouse finished the batch's writes and run the release repair.
pub(crate) async fn release(
    db: &Db,
    cx: &Ctx,
    clock: &Arc<dyn Clock>,
    batch: Uuid,
) -> Result<(), String> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let fenced = crate::fence::is_set(&mut tx)
        .await
        .map_err(|e| e.to_string())?;
    delete(&mut tx, batch).await.map_err(|e| e.to_string())?;
    if !fenced {
        mark_dirty(&mut tx, clock.now())
            .await
            .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())
}

/// The release repair (plan D5a): pseudonymises, in ClickHouse, the batch's rows of every clear
/// customer that has a tombstone now. A tombstone that exists at release was written after the
/// claim, and every row of the batch has landed, so the mutation covers them. Reads the
/// tombstones in a short transaction that is rolled back before ClickHouse is called.
///
/// # Errors
/// A message; the caller keeps the claim.
pub(crate) async fn repair(
    db: &Db,
    ch: &ClickHouse,
    cx: &Ctx,
    claim: &Claim,
) -> Result<(), String> {
    if claim.clear_customers.is_empty() {
        return Ok(());
    }
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let found: Result<Vec<(String, Vec<u8>)>, sqlx::Error> = sqlx::query_as(
        "SELECT stripe_customer_id, salt FROM revenue.privacy_tombstone
         WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
    )
    .bind(claim.source_id)
    .bind(&claim.clear_customers)
    .fetch_all(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    let tombstones = found.map_err(|e| e.to_string())?;
    let mut by_salt: BTreeMap<Vec<u8>, std::collections::BTreeSet<String>> = BTreeMap::new();
    for (customer, salt) in tombstones {
        by_salt.entry(salt).or_default().insert(customer);
    }
    for (salt, customers) in by_salt {
        crate::privacy::pseudonymise(ch, &claim.source_key, &salt, &customers)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Whether the claim's source has not been purged. A purge deletes a source row or marks its
/// `stripe_account_id` `purged:`, and nothing else does. A short read transaction, rolled back
/// before any ClickHouse call.
///
/// # Errors
/// A message; the caller keeps the claim.
pub(crate) async fn source_live(db: &Db, cx: &Ctx, claim: &Claim) -> Result<bool, String> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let live: Result<bool, sqlx::Error> = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM revenue.source
                        WHERE id = $1 AND stripe_account_id NOT LIKE 'purged:%')",
    )
    .bind(claim.source_id)
    .fetch_one(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    live.map_err(|e| e.to_string())
}

/// Deletes the rows of a purged source that the batch may have landed after the purge: in every raw
/// table the rows of the claim's warehouse key fetched up to the batch's newest fetch time. A
/// reconnected source has a new source id and its rows are fetched after the purge. No transaction
/// may be open.
///
/// # Errors
/// A message; the caller keeps the claim.
pub(crate) async fn delete_leftovers(ch: &ClickHouse, claim: &Claim) -> Result<(), String> {
    let raw = ch
        .databases()
        .get("revenue_raw")
        .unwrap_or("revenue_raw")
        .to_owned();
    for table in Table::ALL {
        exec(
            ch,
            &format!(
                "ALTER TABLE `{raw}`.{} DELETE WHERE source_id = {} \
                 AND _fetched_at <= fromUnixTimestamp64Milli({})",
                table.name(),
                crate::pii::literal(&claim.source_key),
                claim.max_fetched_ms
            ),
        )
        .await?;
    }
    Ok(())
}

async fn exec(ch: &ClickHouse, sql: &str) -> Result<(), String> {
    ch.client()
        .query_raw(sql)
        .execute()
        .await
        .map_err(|e| ch.map_error(&e).to_string())
}

/// Settles the claims whose lease has ended (plan D5), for each with no transaction open:
/// kills the batch's queries, keeps the claim while any still runs, flushes the async insert queue
/// and keeps the claim while an entry of the batch is left, runs the release repair, then deletes
/// the claim. Any error keeps the claim (logged); a later pass tries again. Returns the number of
/// claims released.
pub(crate) async fn reconcile_expired(
    db: &Db,
    ch: &ClickHouse,
    clock: &Arc<dyn Clock>,
    filter: Filter<'_>,
) -> usize {
    let cx = Ctx::system("revenue.raw_batch", clock.clone());
    let claims = match expired(db, &cx, filter).await {
        Ok(claims) => claims,
        Err(e) => {
            tracing::error!(error = %e, "revenue raw batch: reading the expired claims");
            return 0;
        }
    };
    let mut released = 0;
    for claim in claims {
        match reconcile_one(db, ch, clock, &cx, &claim).await {
            Ok(true) => released += 1,
            Ok(false) => {}
            Err(e) => tracing::error!(
                error = %e,
                batch = %claim.id,
                "revenue raw batch: the claim is kept, reconciliation failed"
            ),
        }
    }
    released
}

async fn expired(db: &Db, cx: &Ctx, filter: Filter<'_>) -> Result<Vec<Claim>, String> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let found = match filter {
        Filter::All => {
            sqlx::query_as::<_, Claim>(
                "SELECT id, source_id, source_key, clear_customers,
                        (extract(epoch FROM max_fetched_at) * 1000)::bigint AS max_fetched_ms
                 FROM revenue.raw_batch
                 WHERE lease_until <= clock_timestamp() ORDER BY claimed_at, id",
            )
            .fetch_all(&mut *tx)
            .await
        }
        Filter::Source { id, customers } => {
            sqlx::query_as::<_, Claim>(
                "SELECT id, source_id, source_key, clear_customers,
                        (extract(epoch FROM max_fetched_at) * 1000)::bigint AS max_fetched_ms
                 FROM revenue.raw_batch
                 WHERE lease_until <= clock_timestamp() AND source_id = $1
                   AND clear_customers && $2 ORDER BY claimed_at, id",
            )
            .bind(id)
            .bind(customers)
            .fetch_all(&mut *tx)
            .await
        }
    };
    let _ = tx.rollback().await;
    found.map_err(|e| e.to_string())
}

/// Whether ClickHouse has finished every write whose query id starts with `prefix` (no transaction
/// may be open): kills the queries of the prefix, then `false` while any still runs, flushes the
/// async insert queue, then `false` while an entry of the prefix is left. Shared with the
/// dictionary push's recovery.
///
/// # Errors
/// A message; the caller keeps its claim.
pub(crate) async fn settled(ch: &ClickHouse, prefix: &str) -> Result<bool, String> {
    wrapt_clickhouse::settle::settled(ch, prefix)
        .await
        .map_err(|e| e.to_string())
}

/// `Ok(true)`: released; `Ok(false)`: ClickHouse still works on the batch.
async fn reconcile_one(
    db: &Db,
    ch: &ClickHouse,
    clock: &Arc<dyn Clock>,
    cx: &Ctx,
    claim: &Claim,
) -> Result<bool, String> {
    if !settled(ch, &query_prefix(claim.id)).await? {
        return Ok(false);
    }
    repair(db, ch, cx, claim).await?;
    if !source_live(db, cx, claim).await? {
        delete_leftovers(ch, claim).await?;
    }
    release(db, cx, clock, claim.id).await?;
    Ok(true)
}
