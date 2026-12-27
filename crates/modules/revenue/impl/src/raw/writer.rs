//! The raw writer (plan DT7c D8): typed rows into `revenue_raw` with `async_insert` and the
//! 60-second write bound, and the dirty flag of D11.
//!
//! One call writes one batch (a page, a fetched object with what it embeds) and holds no Postgres
//! transaction while it calls ClickHouse (plan `db-revenue-ingest-claim`). A short *claim
//! transaction* runs the [`WriteHooks`] (archive lines, erasure checks), records the batch in
//! `revenue.raw_batch` (see [`super::claim`]) and commits. The inserts then run with no
//! transaction, children before parents, each tagged with a query id derived from the batch. A
//! second short *completion transaction* deletes the claim, sets the dirty flag, reads the price
//! catalog (the one ClickHouse call inside a transaction, bounded, and after the dirty flag's row
//! lock so completions record the catalog in order), records the catalog notifications and runs
//! `after_insert`. An insert that fails leaves the claim: only
//! reconciliation may release it, because ClickHouse may still be working on the batch.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use clickhouse::{Row, RowWrite};
use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_events::Events;

use super::claim::{self, Claim};
use super::columns::{RawRow, Table};
use crate::SCHEMA;

/// A response older than this is discarded and its object requested again (D8): no row with a
/// `_fetched_at` before a build's cutoff can land more than this long after it. Rows with
/// `_fetch_reason = replay` are exempt.
pub const WRITE_BOUND: Duration = Duration::from_secs(60);
/// The longest one insert may take.
pub const INSERT_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest the catalog read may take inside the completion transaction: well under the
/// server's idle-in-transaction limit (30 s).
const CATALOG_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The order of a batch's inserts: children before the parents that embed them (customers,
/// products, prices, subscription items before subscriptions, invoice lines before invoices,
/// refunds and balance transactions before charges), so a partial batch never stores a parent
/// without its children and a retry (the drift sweep skips an unchanged parent) writes both.
const INSERT_ORDER: [Table; 12] = [
    Table::Customers,
    Table::Products,
    Table::Prices,
    Table::SubscriptionItems,
    Table::Subscriptions,
    Table::InvoiceLines,
    Table::Invoices,
    Table::Refunds,
    Table::BalanceTransactions,
    Table::Charges,
    Table::CreditNotes,
    Table::CheckoutSessions,
];

/// The source a batch belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRef {
    /// The row id.
    pub id: Uuid,
    /// The source's warehouse identity (`revenue.source.warehouse_id`, ADR-0112 "PJ8h notes"):
    /// the `source_id` column of every raw row, the archive prefix and the job keys. Not the
    /// public key, which is only unique per project.
    pub key: String,
}

/// Why a batch was not written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    /// A response in the batch is older than [`WRITE_BOUND`]: discard it and fetch again.
    #[error("the response is too old to write")]
    Stale,
    /// ClickHouse or Postgres failed or timed out; the batch may be written again.
    #[error("the raw store is unavailable")]
    Unavailable,
    /// ClickHouse is not configured on this server.
    #[error("ClickHouse is not configured")]
    NotConfigured,
}

/// Hook points of the writer: the privacy-tombstone check of D9 (replace the PII fields of a
/// tombstoned customer's rows with keyed hashes, create no key) and the append of the archive
/// outbox of D8 (one NDJSON line per row, sealing the PII), both in [`crate::ArchiveHooks`].
#[async_trait]
pub trait WriteHooks: Send + Sync {
    /// Runs in the claim transaction, before the batch is claimed and inserted. May rewrite
    /// `rows`. Lines it appends to the archive outbox carry `batch`, which holds them back from
    /// the archive until the batch's claim is released.
    ///
    /// Returns the *clear customers*: the customers of the batch that have no tombstone and at
    /// least one row in a table with personal fields. An erasure of such a customer waits for the
    /// batch's claim.
    ///
    /// # Errors
    /// A failure aborts the batch; nothing is claimed or written.
    async fn before_write(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        batch: Uuid,
        rows: &mut Vec<RawRow>,
    ) -> Result<Vec<String>, WriteError>;

    /// Archives an event body (the archive outbox of D8) in the transaction that records the event.
    /// The default does nothing.
    ///
    /// # Errors
    /// A failure aborts the transaction.
    async fn archive_event(
        &self,
        _tx: &mut Tx,
        _source: &SourceRef,
        _event: &EventRecord<'_>,
    ) -> Result<(), WriteError> {
        Ok(())
    }

    /// Runs after the claim is committed and before the first insert, with no transaction open.
    /// A failure aborts the batch and leaves its claim for reconciliation. The default does
    /// nothing.
    ///
    /// # Errors
    /// A failure aborts the batch.
    async fn before_insert(&self, _source: &SourceRef, _batch: Uuid) -> Result<(), WriteError> {
        Ok(())
    }

    /// Runs once every insert is answered, right before the completion transaction begins, with
    /// no transaction open. A failure releases the claim at once. The default does nothing.
    ///
    /// # Errors
    /// A failure aborts the completion.
    async fn before_complete(&self, _source: &SourceRef, _batch: Uuid) -> Result<(), WriteError> {
        Ok(())
    }

    /// Runs after the batch is inserted, in the completion transaction, once the price
    /// notification is recorded and just before the commit. A failure rolls that transaction back
    /// (the rows stay in ClickHouse; the claim is released at once; the retry writes them again).
    /// The default does nothing.
    ///
    /// # Errors
    /// A failure aborts the transaction.
    async fn after_insert(&self, _tx: &mut Tx, _source: &SourceRef) -> Result<(), WriteError> {
        Ok(())
    }
}

/// An event to archive: the body of a webhook delivery or of an event the gap-fill read (plan D8).
#[derive(Debug, Clone, Copy)]
pub struct EventRecord<'a> {
    /// The event id.
    pub id: &'a str,
    /// The event type.
    pub event_type: &'a str,
    /// When Stripe created the event, epoch seconds.
    pub created_secs: i64,
    /// `data.object`.
    pub object: &'a serde_json::Value,
    /// When Revenue received it, epoch milliseconds.
    pub received_ms: i64,
    /// `webhook` or `events_pull`.
    pub via: &'a str,
    /// The source's pinned `Stripe-Version`.
    pub api_version: &'a str,
}

/// The hooks of part 1: none.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooks;

#[async_trait]
impl WriteHooks for NoHooks {
    async fn before_write(
        &self,
        _tx: &mut Tx,
        _source: &SourceRef,
        _batch: Uuid,
        _rows: &mut Vec<RawRow>,
    ) -> Result<Vec<String>, WriteError> {
        Ok(Vec::new())
    }
}

/// Writes raw rows.
#[derive(Clone)]
pub struct RawWriter {
    db: Db,
    clickhouse: Option<ClickHouse>,
    clock: Arc<dyn Clock>,
    hooks: Arc<dyn WriteHooks>,
    events: Option<Events>,
    insert_timeout: Duration,
}

impl RawWriter {
    /// A writer over the Postgres pool and the ClickHouse handle (whose `revenue_raw` mapping
    /// names the database).
    #[must_use]
    pub fn new(
        db: Db,
        clickhouse: Option<ClickHouse>,
        clock: Arc<dyn Clock>,
        hooks: Arc<dyn WriteHooks>,
    ) -> Self {
        Self {
            db,
            clickhouse,
            clock,
            hooks,
            events: None,
            insert_timeout: INSERT_TIMEOUT,
        }
    }

    /// Replaces the per-table insert bound (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn with_insert_timeout(mut self, d: Duration) -> Self {
        self.insert_timeout = d;
        self
    }

    /// Announces catalog changes (`revenue.price.changed`) in the completion transaction. A writer
    /// without it (the demo seed) records and announces nothing.
    #[must_use]
    pub fn with_events(mut self, events: Events) -> Self {
        self.events = Some(events);
        self
    }

    /// Writes `rows` for `source`, then marks the environment dirty. Returns the rows written.
    ///
    /// # Errors
    /// [`WriteError::Stale`] when any row's `_fetched_at` is more than [`WRITE_BOUND`] before now
    /// (nothing is written), [`WriteError::Unavailable`], [`WriteError::NotConfigured`].
    pub async fn write(
        &self,
        cx: &Ctx,
        source: &SourceRef,
        mut rows: Vec<RawRow>,
    ) -> Result<usize, WriteError> {
        if rows.is_empty() {
            return Ok(0);
        }
        let ch = self.clickhouse.as_ref().ok_or(WriteError::NotConfigured)?;
        let now = self.clock.now();
        // The bound is for live fetches; a replay writes what the archive holds, however old.
        let live = rows.iter().any(|r| r.fetch_reason() != "replay");
        let oldest = rows.iter().map(RawRow::fetched_at_ms).min().unwrap_or(0);
        let age_ms = now.as_jiff().as_millisecond() - oldest;
        if live && u128::try_from(age_ms).is_ok_and(|ms| ms > WRITE_BOUND.as_millis()) {
            return Err(WriteError::Stale);
        }
        let batch = Uuid::now_v7();
        let distinct = u32::try_from(
            INSERT_ORDER
                .iter()
                .filter(|t| rows.iter().any(|r| r.table() == **t))
                .count(),
        )
        .unwrap_or(u32::MAX);
        let budget = self.insert_timeout.saturating_mul(distinct);
        // The claim transaction: fence, hooks, claim. Short; no ClickHouse call inside.
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(|e| {
            tracing::error!(error = %e, "revenue raw write: transaction");
            WriteError::Unavailable
        })?;
        // The purge fence (PL7 Revenue): nothing is archived or inserted while it is set.
        if crate::fence::is_set(&mut tx).await.map_err(|e| {
            tracing::error!(error = %e, "revenue raw write: purge fence");
            WriteError::Unavailable
        })? {
            return Err(WriteError::Unavailable);
        }
        let clear = self
            .hooks
            .before_write(&mut tx, source, batch, &mut rows)
            .await?;
        let started = Instant::now();
        let max_fetched_ms = rows.iter().map(RawRow::fetched_at_ms).max().unwrap_or(0);
        claim::insert(&mut tx, batch, source, &clear, max_fetched_ms, budget)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "revenue raw write: claim");
                WriteError::Unavailable
            })?;
        tx.commit().await.map_err(|e| {
            tracing::error!(error = %e, "revenue raw write: claim commit");
            WriteError::Unavailable
        })?;
        // The writer stops sending `LEASE_GRACE` before the lease ends.
        let deadline = started + budget;
        let count = rows.len();
        // From here no transaction is open. A failure leaves the claim: the server may still be
        // running an insert whose answer was lost, so only reconciliation may release it.
        self.hooks.before_insert(source, batch).await?;
        self.insert(ch, batch, &rows, deadline).await?;
        let claim = Claim {
            id: batch,
            source_id: source.id,
            source_key: source.key.clone(),
            clear_customers: clear,
            max_fetched_ms,
        };
        // Every insert answered. The release repair comes first; its failure keeps the claim, so
        // reconciliation repairs and releases it later.
        claim::repair(&self.db, ch, cx, &claim).await.map_err(|e| {
            tracing::error!(error = %e, %batch, "revenue raw write: release repair; the claim is kept");
            WriteError::Unavailable
        })?;
        // A purge by an older release (it does not know the claim) may have finished while the
        // batch was in flight: then the batch's rows are leftovers of the purge. Any error keeps
        // the claim.
        let live = claim::source_live(&self.db, cx, &claim).await.map_err(|e| {
            tracing::error!(error = %e, %batch, "revenue raw write: source check; the claim is kept");
            WriteError::Unavailable
        })?;
        if !live {
            claim::delete_leftovers(ch, &claim).await.map_err(|e| {
                tracing::error!(error = %e, %batch, "revenue raw write: purge leftovers; the claim is kept");
                WriteError::Unavailable
            })?;
            if let Err(release) = claim::release(&self.db, cx, &self.clock, batch).await {
                tracing::error!(
                    error = %release,
                    %batch,
                    "revenue raw write: releasing the claim; reconciliation will"
                );
            }
            return Err(WriteError::Unavailable);
        }
        // From here a failure releases the claim at once.
        match self.complete(cx, source, &rows, &claim, now).await {
            Ok(()) => Ok(count),
            Err(e) => {
                if let Err(release) = claim::release(&self.db, cx, &self.clock, batch).await {
                    tracing::error!(
                        error = %release,
                        %batch,
                        "revenue raw write: releasing the claim; reconciliation will"
                    );
                }
                Err(e)
            }
        }
    }

    /// Steps after the inserts and the release repair: the completion transaction. Its catalog
    /// read is the one ClickHouse call made inside a transaction, bounded by
    /// [`CATALOG_READ_TIMEOUT`]: it runs right after the dirty flag's row lock (which serializes
    /// the completions) and before the checkpoint, so a later completion never records an older
    /// snapshot. The transaction holds no erasure lock and no archive line.
    async fn complete(
        &self,
        cx: &Ctx,
        source: &SourceRef,
        rows: &[RawRow],
        claim: &Claim,
        now: wrapt_core::Timestamp,
    ) -> Result<(), WriteError> {
        self.hooks.before_complete(source, claim.id).await?;
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(|e| {
            tracing::error!(error = %e, "revenue raw write: completion transaction");
            WriteError::Unavailable
        })?;
        let db = |what: &'static str| {
            move |e: sqlx::Error| {
                tracing::error!(error = %e, "revenue raw write: {what}");
                WriteError::Unavailable
            }
        };
        if crate::fence::is_set(&mut tx)
            .await
            .map_err(db("purge fence"))?
        {
            // A purge is waiting: write nothing else, but release the claim it waits for.
            claim::delete(&mut tx, claim.id)
                .await
                .map_err(db("claim delete"))?;
            tx.commit().await.map_err(|e| {
                tracing::error!(error = %e, "revenue raw write: commit");
                WriteError::Unavailable
            })?;
            return Err(WriteError::Unavailable);
        }
        if !claim::delete(&mut tx, claim.id)
            .await
            .map_err(db("claim delete"))?
        {
            tracing::warn!(batch = %claim.id, "revenue raw write: the claim was reconciled before completion");
        }
        claim::mark_dirty(&mut tx, now)
            .await
            .map_err(db("dirty flag"))?;
        if let Some(events) = &self.events {
            let client = self.read_client()?;
            let current = tokio::time::timeout(
                CATALOG_READ_TIMEOUT,
                crate::catalog::read(&client, source, rows),
            )
            .await
            .map_err(|_| {
                tracing::error!("revenue raw write: the catalog read timed out");
                WriteError::Unavailable
            })??;
            crate::catalog::record(events, &mut tx, source, current, now).await?;
        }
        self.hooks.after_insert(&mut tx, source).await?;
        tx.commit().await.map_err(|e| {
            tracing::error!(error = %e, "revenue raw write: commit");
            WriteError::Unavailable
        })?;
        Ok(())
    }

    fn read_client(&self) -> Result<clickhouse::Client, WriteError> {
        let ch = self.clickhouse.as_ref().ok_or(WriteError::NotConfigured)?;
        let database = ch
            .databases()
            .get("revenue_raw")
            .unwrap_or("revenue_raw")
            .to_owned();
        Ok(ch.client().with_database(&database))
    }

    /// The payload of the newest row of an object (a tombstone's payload is the last known one),
    /// or `None` when the object was never written.
    ///
    /// # Errors
    /// [`WriteError::Unavailable`], [`WriteError::NotConfigured`].
    pub async fn latest_payload(
        &self,
        table: Table,
        source: &str,
        id: &str,
    ) -> Result<Option<String>, WriteError> {
        let client = self.read_client()?;
        client
            .query(&format!(
                "SELECT payload FROM {} WHERE source_id = ? AND id = ? ORDER BY _fetched_at DESC LIMIT 1",
                table.name()
            ))
            .bind(source)
            .bind(id)
            .fetch_optional::<String>()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, table = table.name(), "revenue raw read: latest payload");
                WriteError::Unavailable
            })
    }

    /// The ids of the prices of a source that are stored and whose newest row is not a tombstone.
    ///
    /// # Errors
    /// [`WriteError::Unavailable`], [`WriteError::NotConfigured`].
    pub async fn live_price_ids(&self, source: &str) -> Result<Vec<String>, WriteError> {
        let client = self.read_client()?;
        client
            .query(
                "SELECT id FROM stripe_prices WHERE source_id = ? GROUP BY id
                 HAVING argMax(deleted, _fetched_at) = 0 ORDER BY id",
            )
            .bind(source)
            .fetch_all::<String>()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "revenue raw read: price ids");
                WriteError::Unavailable
            })
    }

    /// The children of one parent that are live at their newest row: `(id, payload, line_order)`
    /// of the invoice lines of an invoice, or of the subscription items of a subscription
    /// (`line_order` is 0 for items). Used to retire the children a complete re-fetch no longer
    /// lists.
    ///
    /// # Errors
    /// [`WriteError::Unavailable`], [`WriteError::NotConfigured`].
    pub async fn live_children(
        &self,
        table: Table,
        source: &str,
        parent_id: &str,
    ) -> Result<Vec<(String, String, u32)>, WriteError> {
        let (parent_column, order) = match table {
            Table::InvoiceLines => ("invoice_id", "argMax(line_order, _fetched_at)"),
            Table::SubscriptionItems => ("subscription_id", "toUInt32(0)"),
            _ => return Ok(Vec::new()),
        };
        let client = self.read_client()?;
        client
            .query(&format!(
                "SELECT id, argMax(payload, _fetched_at), {order} FROM {} \
                 WHERE source_id = ? AND {parent_column} = ? \
                 GROUP BY id HAVING argMax(deleted, _fetched_at) = 0 ORDER BY id",
                table.name()
            ))
            .bind(source)
            .bind(parent_id)
            .fetch_all::<(String, String, u32)>()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, table = table.name(), "revenue raw read: live children");
                WriteError::Unavailable
            })
    }

    /// Whether `cityHash64(payload)` equals that of the object's newest row: `None` when the
    /// object was never written (the drift sweep of D7).
    ///
    /// # Errors
    /// [`WriteError::Unavailable`], [`WriteError::NotConfigured`].
    pub async fn matches_latest(
        &self,
        table: Table,
        source: &str,
        id: &str,
        payload: &str,
    ) -> Result<Option<bool>, WriteError> {
        let client = self.read_client()?;
        client
            .query(&format!(
                "SELECT cityHash64(payload) = cityHash64(?) FROM {} WHERE source_id = ? AND id = ? ORDER BY _fetched_at DESC LIMIT 1",
                table.name()
            ))
            .bind(payload)
            .bind(source)
            .bind(id)
            .fetch_optional::<u8>()
            .await
            .map(|same| same.map(|s| s == 1))
            .map_err(|e| {
                tracing::error!(error = %e, table = table.name(), "revenue raw read: drift hash");
                WriteError::Unavailable
            })
    }

    /// Inserts the batch table by table, children before their parents, each insert tagged with
    /// the batch's query id. No insert starts after `deadline`.
    async fn insert(
        &self,
        ch: &ClickHouse,
        batch: Uuid,
        rows: &[RawRow],
        deadline: Instant,
    ) -> Result<(), WriteError> {
        let database = ch
            .databases()
            .get("revenue_raw")
            .unwrap_or("revenue_raw")
            .to_owned();
        let base = ch
            .client()
            .with_database(&database)
            .with_setting("async_insert", "1")
            .with_setting("wait_for_async_insert", "1");
        macro_rules! group {
            ($variant:ident) => {
                rows.iter()
                    .filter_map(|r| match r {
                        RawRow::$variant(row) => Some(row),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
        }
        for table in INSERT_ORDER {
            if !rows.iter().any(|r| r.table() == table) {
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                tracing::error!(table = table.name(), "revenue raw write: past the deadline");
                return Err(WriteError::Unavailable);
            }
            let bound = self.insert_timeout.min(remaining);
            let client = base
                .clone()
                .with_setting("query_id", claim::query_id(batch, table));
            let done = match table {
                Table::Customers => insert_rows(&client, bound, table, &group!(Customer)).await,
                Table::Products => insert_rows(&client, bound, table, &group!(Product)).await,
                Table::Prices => insert_rows(&client, bound, table, &group!(Price)).await,
                Table::Subscriptions => {
                    insert_rows(&client, bound, table, &group!(Subscription)).await
                }
                Table::SubscriptionItems => {
                    insert_rows(&client, bound, table, &group!(SubscriptionItem)).await
                }
                Table::Invoices => insert_rows(&client, bound, table, &group!(Invoice)).await,
                Table::InvoiceLines => {
                    insert_rows(&client, bound, table, &group!(InvoiceLine)).await
                }
                Table::Charges => insert_rows(&client, bound, table, &group!(Charge)).await,
                Table::Refunds => insert_rows(&client, bound, table, &group!(Refund)).await,
                Table::BalanceTransactions => {
                    insert_rows(&client, bound, table, &group!(BalanceTransaction)).await
                }
                Table::CreditNotes => insert_rows(&client, bound, table, &group!(CreditNote)).await,
                Table::CheckoutSessions => {
                    insert_rows(&client, bound, table, &group!(CheckoutSession)).await
                }
            };
            done.map_err(|e| {
                tracing::error!(error = %e, table = table.name(), "revenue raw write: insert");
                WriteError::Unavailable
            })?;
        }
        Ok(())
    }
}

async fn insert_rows<T>(
    client: &clickhouse::Client,
    insert_timeout: Duration,
    table: Table,
    rows: &[&T],
) -> Result<(), String>
where
    T: for<'a> Row<Value<'a> = T> + RowWrite,
{
    if rows.is_empty() {
        return Ok(());
    }
    let work = async {
        let mut insert = client.insert::<T>(table.name()).await?;
        for row in rows {
            insert.write(row).await?;
        }
        insert.end().await
    };
    match tokio::time::timeout(insert_timeout, work).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_) => Err("the insert timed out".to_owned()),
    }
}
