//! The `revenue_dict` push (plan DT7c D10, ADR-0073 section 2, ADR-0075 section 1).
//!
//! The settings, overrides, exclusions and customer links live in Postgres; the dbt models read
//! them from ClickHouse dictionaries over `revenue_dict.*` tables. A service that changes one of
//! them calls [`enqueue_push`] in the same transaction: it enqueues `revenue.dict_push` (unique
//! per table, so a burst coalesces) and, for the four tables the models read for MRR, marks the
//! environment dirty so a build follows.
//!
//! **How a table is pushed.** The tables are small (settings and manual corrections; the links
//! are the largest), so each push reads the table's current rows and compares them with
//! `revenue.dict_pushed`, the record of what was pushed last. A new or changed row is written
//! with `version = max(Postgres row version, last pushed version + 1)`; a row that is gone (soft
//! deleted, closed or removed) is written with `is_deleted = 1` at `last pushed version + 1`. So
//! a change never needs the writing service to bump anything, and a removal that Postgres forgets
//! (a hard delete, the privacy erasure of a link) still reaches the dictionary.
//!
//! **No transaction is open while ClickHouse is called** (database audit P4, ADR-0003). A push
//! commits a claim (`revenue.dict_push_claim`, one row per table) in a short transaction under
//! the table's advisory lock: the rows it will send as a manifest, each with the version, hash,
//! removal mark and the ledger version it saw. It then inserts with no transaction open, under
//! the query id `revenue-dict-<claim>-<table>` and a 30 s deadline, and completes in a second
//! short transaction: it records, in one statement, the manifest rows whose ledger row did not
//! move since the claim, and deletes the claim. A push that meets a live claim is busy: its job
//! snoozes. With the purge fence set at completion the table is emptied again (the purge may have
//! run before the insert landed) and the push is disabled.
//!
//! **One repair path: supersede.** A key whose ledger row moved (only an older release's push can
//! move it) is a conflict. The completion records the other keys, keeps the claim with only the
//! conflicted entries and expires its lease, so the repair is durable. A claim whose lease has
//! ended, left by a crash, a failed insert or a conflict, is recovered by the next claim attempt:
//! ClickHouse is asked to finish the claim's writes, and the claim is taken over in a short
//! transaction (advisory lock, fence check) that reads the current rows and the ledger and stores
//! a new manifest under a new id and lease. For every key of the old manifest it holds the key's
//! current state, or a removal when the key is gone from Postgres, at a version above both the
//! attempted version and the ledger's (and at least the Postgres row version). That manifest is
//! inserted and completed like any other, so a lost acknowledgement is always recorded before a
//! removal is computed, and a repair never writes below what it must supersede
//! (ReplacingMergeTree keeps the newest version). A push whose passes end with a repair claim
//! left answers busy, never done.
//!
//! **The insert survives a cancelled job.** After the claim commits, the insert and everything
//! after it (the completion and the failure handling) run in a spawned task the push awaits, so
//! dropping the push does not stop them and an older release's purge cannot finish before the
//! insert is fenced and cleaned up. A failed insert (an error or the deadline) asks ClickHouse to
//! settle the claim's queries at once: settled with the fence set, the table is emptied and the
//! claim deleted; settled without it, the claim is expired so the next attempt supersedes it; not
//! settled, the claim keeps its lease and recovery settles it later.
//!
//! The static schedule `revenue.dict_push` (every 6 hours, `full`) writes every recorded row of
//! every table again at the same versions; ReplacingMergeTree keeps the latest, so a repeat
//! changes nothing and a lost or truncated ClickHouse table is repaired.
//!
//! A change that commits while a push of its table is running is coalesced into that run; the run
//! looks again before it ends, and the full push repairs the remaining window.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use clickhouse::Row;
use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};
use wrapt_revenue_api::RevenueError;

use crate::RevenueDeps;
use crate::raw::claim::LEASE_GRACE;
use crate::raw::writer::INSERT_TIMEOUT;
use crate::service::unavailable;

/// The job kind.
pub const DICT_PUSH: &str = "revenue.dict_push";
/// A push looks again at most this many times for changes that landed while it ran.
const PASSES: usize = 3;
/// How long a claim's lease runs: the insert's budget and the grace after its last possible send.
const LEASE: Duration = Duration::from_secs(INSERT_TIMEOUT.as_secs() + LEASE_GRACE.as_secs());
/// How long a job waits when another push holds the table, without using an attempt.
const BUSY_SNOOZE: Duration = Duration::from_secs(15);

/// A table of `revenue_dict` that Revenue pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictTable {
    /// `seat_settings`.
    SeatSettings,
    /// `price_overrides`.
    PriceOverrides,
    /// `subscription_mrr_overrides`.
    MrrOverrides,
    /// `exclusions`.
    Exclusions,
    /// `customer_links`.
    CustomerLinks,
    /// `source_project` (ADR-0112): the project of each source, for ClickHouse-side joins.
    SourceProject,
}

impl DictTable {
    /// Every table.
    pub const ALL: [Self; 6] = [
        Self::SeatSettings,
        Self::PriceOverrides,
        Self::MrrOverrides,
        Self::Exclusions,
        Self::CustomerLinks,
        Self::SourceProject,
    ];

    /// The ClickHouse table, also the name in `revenue.dict_pushed`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SeatSettings => "seat_settings",
            Self::PriceOverrides => "price_overrides",
            Self::MrrOverrides => "subscription_mrr_overrides",
            Self::Exclusions => "exclusions",
            Self::CustomerLinks => "customer_links",
            Self::SourceProject => "source_project",
        }
    }

    /// Whether a change to the table needs a new build (customer links and the source's project
    /// are read through a dictionary at query time, not by the models).
    #[must_use]
    pub const fn marks_dirty(self) -> bool {
        !matches!(self, Self::CustomerLinks | Self::SourceProject)
    }

    /// The current rows: `(key, hash, row, Postgres version)`. A row of `revenue_dict` is
    /// identified by its key columns; `version` is 0 for a table without one.
    const fn current_sql(self) -> &'static str {
        match self {
            Self::SeatSettings => {
                "SELECT s.warehouse_id AS key, jsonb_build_object('source_id', s.warehouse_id,
                    'seat_metadata_key', t.seat_metadata_key,
                    'unlimited_free_threshold', t.unlimited_free_threshold) AS row, t.version AS version
                 FROM revenue.seat_setting t JOIN revenue.source s ON s.id = t.source_id"
            }
            Self::PriceOverrides => {
                "SELECT s.warehouse_id || E'\\t' || t.price_id AS key, jsonb_build_object('source_id', s.warehouse_id,
                    'price_id', t.price_id, 'override_category', t.override_category,
                    'override_kind', t.override_kind,
                    'override_unlimited', CASE t.override_unlimited WHEN true THEN 1 WHEN false THEN 0 ELSE -1 END) AS row,
                    t.version AS version
                 FROM revenue.price_override t JOIN revenue.source s ON s.id = t.source_id
                 WHERE t.deleted_at IS NULL"
            }
            Self::MrrOverrides => {
                "SELECT t.id::text AS key, jsonb_build_object('source_id', s.warehouse_id, 'id', t.id::text,
                    'stripe_subscription_id', t.stripe_subscription_id,
                    'stripe_customer_id', t.stripe_customer_id, 'mrr_cents', t.mrr_cents,
                    'currency', t.currency,
                    'effective_from', (extract(epoch FROM t.effective_from) * 1000)::bigint,
                    'effective_to', (extract(epoch FROM t.effective_to) * 1000)::bigint) AS row,
                    t.version AS version
                 FROM revenue.mrr_override t JOIN revenue.source s ON s.id = t.source_id
                 WHERE t.deleted_at IS NULL"
            }
            Self::Exclusions => {
                "SELECT s.warehouse_id || E'\\t' || t.pattern AS key, jsonb_build_object('source_id', s.warehouse_id,
                    'pattern', t.pattern) AS row, t.version AS version
                 FROM revenue.exclusion t JOIN revenue.source s ON s.id = t.source_id
                 WHERE t.deleted_at IS NULL"
            }
            Self::CustomerLinks => {
                "SELECT s.warehouse_id || E'\\t' || t.stripe_customer_id AS key, jsonb_build_object(
                    'source_id', s.warehouse_id, 'stripe_customer_id', t.stripe_customer_id,
                    'account_ref', COALESCE(t.account_ref, ''),
                    'company_id', COALESCE(t.company_id::text, ''),
                    'company_key', COALESCE(t.company_key, ''),
                    'account_method', COALESCE(t.account_method, ''),
                    'company_method', COALESCE(t.company_method, ''),
                    'account_confidence', COALESCE(t.account_confidence, 0)::float8,
                    'company_confidence', COALESCE(t.company_confidence, 0)::float8,
                    'valid_from', (extract(epoch FROM t.valid_from) * 1000)::bigint) AS row,
                    0::bigint AS version
                 FROM revenue.customer_link t JOIN revenue.source s ON s.id = t.source_id
                 WHERE t.valid_to IS NULL"
            }
            Self::SourceProject => {
                "SELECT s.warehouse_id AS key, jsonb_build_object('source_id', s.warehouse_id,
                    'project_id', s.project_id::text) AS row,
                    0::bigint AS version
                 FROM revenue.source s"
            }
        }
    }
}

/// Enqueues the push of `table` in the caller's transaction and, for a table the models read,
/// marks the environment dirty. Call it in the transaction that changes the table.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the jobs registry is not bound or the database fails.
pub async fn enqueue_push(
    deps: &RevenueDeps,
    tx: &mut Tx,
    table: DictTable,
) -> Result<(), RevenueError> {
    let jobs = deps.jobs.get().ok_or_else(|| {
        tracing::error!("revenue dict push: the jobs registry is not bound yet");
        RevenueError::Unavailable
    })?;
    jobs.enqueue(
        tx,
        JobDraft::new(
            DICT_PUSH,
            &PushArgs {
                table: Some(table),
                full: false,
            },
        )
        .unique_key(&format!("dict_push:{}", table.name())),
    )
    .await
    .map_err(unavailable)?;
    if table.marks_dirty() {
        sqlx::query(
            "INSERT INTO revenue.build_state (id, dirty_since) VALUES (1, $1) \
             ON CONFLICT (id) DO UPDATE SET \
               dirty_since = GREATEST(COALESCE(revenue.build_state.dirty_since, $1), $1)",
        )
        .bind(deps.clock.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

/// [`enqueue_push`] for the paths that never needed the jobs registry (source creation and the
/// project backfill): without it nothing is enqueued, and the six-hourly full push writes the rows.
///
/// # Errors
/// As [`enqueue_push`].
pub async fn enqueue_push_if_bound(
    deps: &RevenueDeps,
    tx: &mut Tx,
    table: DictTable,
) -> Result<(), RevenueError> {
    if deps.jobs.get().is_none() {
        return Ok(());
    }
    enqueue_push(deps, tx, table).await
}

/// The arguments of `revenue.dict_push`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PushArgs {
    /// The table; absent pushes every table.
    #[serde(default)]
    pub table: Option<DictTable>,
    /// Write every recorded row again, not only what changed.
    #[serde(default)]
    pub full: bool,
}

/// The schedule of the full push: every 6 hours.
#[must_use]
pub fn dict_push_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DICT_PUSH,
        cron: "17 */6 * * *",
        timezone: "UTC",
        kind: DICT_PUSH,
        args: json!({"full": true}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The job spec and handler of `revenue.dict_push`.
#[must_use]
pub fn dict_push_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DICT_PUSH,
            queue: "sync",
            max_attempts: 5,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Push { deps }),
    )
}

struct Push {
    deps: RevenueDeps,
}

impl JobHandler for Push {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: PushArgs = job.args()?;
            let cx = Ctx::system("revenue.dict_push", self.deps.clock.clone());
            if !self.deps.settings.is_on(&crate::ENABLED, cx.principal()) {
                return Ok(());
            }
            let tables = args
                .table
                .map_or_else(|| DictTable::ALL.to_vec(), |t| vec![t]);
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = push_tables(&self.deps, &tables, args.full) => job_outcome(result),
            }
        })
    }
}

/// Pushes every table in full (what the schedule does).
///
/// # Errors
/// [`RevenueError::Unavailable`] when Postgres or ClickHouse fails.
pub async fn push_all(deps: &RevenueDeps) -> Result<(), RevenueError> {
    push_tables(deps, &DictTable::ALL, true)
        .await
        .map_err(|e| match e {
            PushError::Disabled => RevenueError::Disabled,
            PushError::Busy | PushError::Failed(_) => RevenueError::Unavailable,
        })
}

async fn push_tables(
    deps: &RevenueDeps,
    tables: &[DictTable],
    full: bool,
) -> Result<(), PushError> {
    let probe: Arc<dyn PushProbe> = Arc::new(NoProbe);
    for table in tables {
        push_one(deps, *table, full, &probe, true).await?;
    }
    Ok(())
}

// ---- the rows of the ClickHouse tables --------------------------------------------------------

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
struct SeatRow {
    source_id: String,
    seat_metadata_key: String,
    unlimited_free_threshold: u64,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    is_deleted: u8,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
struct PriceRow {
    source_id: String,
    price_id: String,
    override_category: String,
    override_kind: String,
    override_unlimited: i8,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    is_deleted: u8,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
struct MrrRow {
    source_id: String,
    id: String,
    stripe_subscription_id: String,
    stripe_customer_id: String,
    mrr_cents: i64,
    currency: String,
    effective_from: i64,
    effective_to: Option<i64>,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    is_deleted: u8,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
struct ExclusionRow {
    source_id: String,
    pattern: String,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    is_deleted: u8,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
struct LinkRow {
    source_id: String,
    stripe_customer_id: String,
    account_ref: String,
    company_id: String,
    company_key: String,
    account_method: String,
    company_method: String,
    account_confidence: f64,
    company_confidence: f64,
    valid_from: i64,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    is_deleted: u8,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Debug, Clone, Row, Serialize, Deserialize)]
struct SourceProjectRow {
    source_id: String,
    // Read from the stored JSON as text, written to ClickHouse as a UUID.
    #[serde(serialize_with = "clickhouse::serde::uuid::serialize")]
    project_id: uuid::Uuid,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    is_deleted: u8,
    #[serde(default)]
    updated_at: i64,
}

/// One row to write: the stored row with its version and deletion mark.
struct Out {
    row: Value,
    version: u64,
    deleted: bool,
}

macro_rules! write_rows {
    ($client:expr, $table:expr, $ty:ty, $rows:expr, $now:expr) => {{
        let mut insert = $client.insert::<$ty>($table).await?;
        for out in $rows {
            let mut row: $ty = serde_json::from_value(out.row.clone())
                .map_err(|e| clickhouse::error::Error::Custom(e.to_string()))?;
            row.version = out.version;
            row.is_deleted = u8::from(out.deleted);
            row.updated_at = $now;
            insert.write(&row).await?;
        }
        insert.end().await
    }};
}

/// Inserts `rows` into the table's ClickHouse table. No Postgres transaction may be open. The
/// insert does not start after `deadline` and is bounded by what remains of it; it carries the
/// query id `revenue-dict-<claim>-<table>`, which [`prefix`] finds again.
async fn insert(
    deps: &RevenueDeps,
    table: DictTable,
    rows: &[Out],
    claim: Uuid,
    deadline: Instant,
) -> Result<(), PushError> {
    if rows.is_empty() {
        return Ok(());
    }
    let ch = deps
        .clickhouse
        .as_ref()
        .ok_or_else(|| failed("ClickHouse is not configured"))?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(failed("the dictionary insert is past its deadline"));
    }
    let database = ch
        .databases()
        .get("revenue_dict")
        .unwrap_or("revenue_dict")
        .to_owned();
    let client = ch
        .client()
        .with_database(&database)
        .with_setting("async_insert", "1")
        .with_setting("wait_for_async_insert", "1")
        .with_setting("query_id", format!("{}{}", prefix(claim), table.name()));
    let now = deps.clock.now().as_jiff().as_millisecond();
    let name = table.name();
    let work = async {
        match table {
            DictTable::SeatSettings => write_rows!(client, name, SeatRow, rows, now),
            DictTable::PriceOverrides => write_rows!(client, name, PriceRow, rows, now),
            DictTable::MrrOverrides => write_rows!(client, name, MrrRow, rows, now),
            DictTable::Exclusions => write_rows!(client, name, ExclusionRow, rows, now),
            DictTable::CustomerLinks => write_rows!(client, name, LinkRow, rows, now),
            DictTable::SourceProject => write_rows!(client, name, SourceProjectRow, rows, now),
        }
    };
    match tokio::time::timeout(INSERT_TIMEOUT.min(remaining), work).await {
        Ok(result) => result.map_err(|e| failed(ch.map_error(&e))),
        Err(_) => Err(failed("the dictionary insert timed out")),
    }
}

/// The prefix of the ClickHouse query ids of one claim.
pub(crate) fn prefix(claim: Uuid) -> String {
    format!("revenue-dict-{claim}-")
}

#[derive(FromRow)]
struct Current {
    key: String,
    row: Value,
    version: i64,
}

#[derive(FromRow)]
struct Pushed {
    key: String,
    version: i64,
    hash: String,
    deleted: bool,
    row: Value,
}

fn hash_of(row: &Value) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(row.to_string().as_bytes());
    crate::pii::hex(&digest)
}

/// One row of a claim's manifest: what is sent, and the ledger version it was computed from.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    key: String,
    version: u64,
    hash: String,
    deleted: bool,
    row: Value,
    /// The version the ledger had for the key when the claim was made (`None`: no row).
    prev: Option<i64>,
}

impl Entry {
    fn out(&self) -> Out {
        Out {
            row: self.row.clone(),
            version: self.version,
            deleted: self.deleted,
        }
    }
}

/// What one pass did.
struct Pass {
    /// The rows written.
    sent: usize,
    /// A claim was left, expired, for the entries whose ledger row moved under it: the next claim
    /// attempt supersedes them.
    repair: bool,
}

/// Why a push did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PushError {
    /// Another push of the table holds a live claim.
    Busy,
    /// The purge fence is set.
    Disabled,
    /// A store failed.
    Failed(String),
}

impl std::fmt::Display for PushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("busy"),
            Self::Disabled => f.write_str("disabled"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}

fn failed(e: impl std::fmt::Display) -> PushError {
    tracing::error!(error = %e, "revenue dict push");
    PushError::Failed(e.to_string())
}

/// What the job answers: a busy table is tried again soon without using an attempt, a set fence
/// means the purge owns the data.
fn job_outcome(r: Result<(), PushError>) -> Result<(), JobError> {
    match r {
        Ok(()) | Err(PushError::Disabled) => Ok(()),
        Err(PushError::Busy) => Err(JobError::Snooze(BUSY_SNOOZE)),
        Err(PushError::Failed(e)) => Err(JobError::retryable(format!(
            "the dictionary push failed ({e})"
        ))),
    }
}

fn system(deps: &RevenueDeps) -> Ctx {
    Ctx::system("revenue.dict_push", deps.clock.clone())
}

/// A short transaction; the callers that write check the fence through [`fenced`].
async fn short(deps: &RevenueDeps) -> Result<Tx, PushError> {
    Tx::begin(&deps.db, crate::SCHEMA, &system(deps))
        .await
        .map_err(failed)
}

/// One push of a table at a time, ordered against an older release's push (which holds the lock
/// across its whole cycle): taken only inside short transactions.
async fn lock(tx: &mut Tx, table: DictTable) -> Result<(), PushError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("revenue.dict_push:{}", table.name()))
        .execute(&mut **tx)
        .await
        .map_err(failed)?;
    Ok(())
}

/// Rolls the transaction back when the fence is set and answers `Disabled`.
async fn fenced(tx: &mut Tx) -> Result<(), PushError> {
    if crate::fence::is_set(tx).await.map_err(failed)? {
        return Err(PushError::Disabled);
    }
    Ok(())
}

/// The state of the table's claim row when a new claim was refused.
enum Held {
    Live,
    Expired,
}

/// The outcome of the claim transaction.
enum Claimed {
    Taken {
        id: Uuid,
        manifest: Vec<Entry>,
        to_send: Vec<Out>,
    },
    Held(Held),
}

/// The changes to push: `(changed entries, rows to send)`.
fn plan(
    current: Vec<Current>,
    recorded: &BTreeMap<String, Pushed>,
    full: bool,
) -> (Vec<Entry>, Vec<Out>) {
    let mut changed: Vec<Entry> = Vec::new();
    let mut live: BTreeMap<String, Current> = BTreeMap::new();
    for c in current {
        let hash = hash_of(&c.row);
        let previous = recorded.get(&c.key);
        let same = previous.is_some_and(|p| !p.deleted && p.hash == hash);
        if !same {
            let next = previous.map_or(1, |p| p.version + 1);
            changed.push(Entry {
                key: c.key.clone(),
                version: u64::try_from(c.version.max(next).max(1)).unwrap_or(1),
                hash,
                deleted: false,
                row: c.row.clone(),
                prev: previous.map(|p| p.version),
            });
        }
        live.insert(c.key.clone(), c);
    }
    for (key, p) in recorded {
        if !p.deleted && !live.contains_key(key) {
            changed.push(Entry {
                key: key.clone(),
                version: u64::try_from(p.version + 1).unwrap_or(1),
                hash: p.hash.clone(),
                deleted: true,
                row: p.row.clone(),
                prev: Some(p.version),
            });
        }
    }
    let mut to_send: Vec<Out> = Vec::new();
    if full {
        // Every recorded row at its recorded version, with the changes on top.
        let changed_keys: std::collections::BTreeSet<&str> =
            changed.iter().map(|e| e.key.as_str()).collect();
        for (key, p) in recorded {
            if !changed_keys.contains(key.as_str()) {
                to_send.push(Out {
                    row: p.row.clone(),
                    version: u64::try_from(p.version).unwrap_or(1),
                    deleted: p.deleted,
                });
            }
        }
    }
    to_send.extend(changed.iter().map(Entry::out));
    (changed, to_send)
}

/// The repair of a claim's entries (D3.4): for every key of the `old` manifest, its current state
/// when it is live in Postgres, else a removal (the ledger's row, else the manifest's), at a
/// version above the attempted one and the ledger's (and at least the Postgres row version), with
/// the ledger version read now as `prev`. ReplacingMergeTree then keeps the repair whatever of
/// the attempt or of an older release's push reached ClickHouse.
fn supersede(
    current: Vec<Current>,
    recorded: &BTreeMap<String, Pushed>,
    old: &[Entry],
) -> Vec<Entry> {
    let live: BTreeMap<String, Current> = current.into_iter().map(|c| (c.key.clone(), c)).collect();
    old.iter()
        .map(|e| {
            let ledger = recorded.get(&e.key);
            let prev = ledger.map(|p| p.version);
            let above = e.version.max(u64::try_from(prev.unwrap_or(0)).unwrap_or(0)) + 1;
            if let Some(c) = live.get(&e.key) {
                Entry {
                    key: e.key.clone(),
                    version: above.max(u64::try_from(c.version).unwrap_or(0)),
                    hash: hash_of(&c.row),
                    deleted: false,
                    row: c.row.clone(),
                    prev,
                }
            } else {
                let (row, hash) = ledger.map_or_else(
                    || (e.row.clone(), e.hash.clone()),
                    |p| (p.row.clone(), p.hash.clone()),
                );
                Entry {
                    key: e.key.clone(),
                    version: above,
                    hash,
                    deleted: true,
                    row,
                    prev,
                }
            }
        })
        .collect()
}

/// The claim transaction (D3.1): takes the table's claim, reads the rows and the ledger, stores
/// the manifest and commits. A live or expired claim of another push is reported, not touched.
async fn claim(deps: &RevenueDeps, table: DictTable, full: bool) -> Result<Claimed, PushError> {
    let mut tx = short(deps).await?;
    if let Err(e) = fenced(&mut tx).await {
        let _ = tx.rollback().await;
        return Err(e);
    }
    lock(&mut tx, table).await?;
    let id = Uuid::now_v7();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO revenue.dict_push_claim (table_name, id, claimed_at, lease_until)
         VALUES ($1, $2, clock_timestamp(), clock_timestamp() + $3::float8 * interval '1 second')
         ON CONFLICT (table_name) DO NOTHING RETURNING id",
    )
    .bind(table.name())
    .bind(id)
    .bind(LEASE.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await
    .map_err(failed)?;
    if inserted.is_none() {
        let expired: Option<bool> = sqlx::query_scalar(
            "SELECT lease_until <= clock_timestamp() FROM revenue.dict_push_claim
             WHERE table_name = $1",
        )
        .bind(table.name())
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        let _ = tx.rollback().await;
        return Ok(Claimed::Held(if expired == Some(false) {
            Held::Live
        } else {
            Held::Expired
        }));
    }
    let current: Vec<Current> = sqlx::query_as(table.current_sql())
        .fetch_all(&mut *tx)
        .await
        .map_err(failed)?;
    let pushed: Vec<Pushed> = sqlx::query_as(
        "SELECT key, version, hash, deleted, row FROM revenue.dict_pushed WHERE table_name = $1",
    )
    .bind(table.name())
    .fetch_all(&mut *tx)
    .await
    .map_err(failed)?;
    let recorded: BTreeMap<String, Pushed> =
        pushed.into_iter().map(|p| (p.key.clone(), p)).collect();
    let (manifest, to_send) = plan(current, &recorded, full);
    if to_send.is_empty() {
        // Nothing to write: no claim is left behind.
        sqlx::query("DELETE FROM revenue.dict_push_claim WHERE table_name = $1 AND id = $2")
            .bind(table.name())
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
    } else {
        sqlx::query(
            "UPDATE revenue.dict_push_claim SET manifest = $3 WHERE table_name = $1 AND id = $2",
        )
        .bind(table.name())
        .bind(id)
        .bind(serde_json::to_value(&manifest).map_err(failed)?)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    }
    tx.commit().await.map_err(failed)?;
    Ok(Claimed::Taken {
        id,
        manifest,
        to_send,
    })
}

/// Deletes the claim in a short transaction. Not fenced on purpose (`fence::` may be set when
/// this runs after a truncation: the claim has to go for the purge to pass).
async fn delete_claim(deps: &RevenueDeps, table: DictTable, id: Uuid) -> Result<(), PushError> {
    let mut tx = short(deps).await?;
    sqlx::query("DELETE FROM revenue.dict_push_claim WHERE table_name = $1 AND id = $2")
        .bind(table.name())
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    tx.commit().await.map_err(failed)
}

/// Truncates the dictionary's ClickHouse table (no transaction may be open).
async fn truncate(deps: &RevenueDeps, table: DictTable) -> Result<(), PushError> {
    let ch = deps
        .clickhouse
        .as_ref()
        .ok_or_else(|| failed("ClickHouse is not configured"))?;
    let database = ch
        .databases()
        .get("revenue_dict")
        .unwrap_or("revenue_dict")
        .to_owned();
    ch.client()
        .query_raw(&format!(
            "TRUNCATE TABLE IF EXISTS `{database}`.`{}`",
            table.name()
        ))
        .execute()
        .await
        .map_err(|e| failed(ch.map_error(&e)))
}

/// The completion (D3.3): records the manifest's rows whose ledger row is unchanged since the
/// claim, in one statement. When every row was recorded the claim is deleted. Otherwise the claim
/// stays, expired, with only the conflicted entries (their attempted versions kept), so the repair
/// survives a crash: the next claim attempt supersedes them. With the fence set, empties the
/// ClickHouse table instead (a purge started during the insert) and answers `Disabled`. Returns
/// whether a claim was left to repair.
async fn complete(
    deps: &RevenueDeps,
    table: DictTable,
    id: Uuid,
    manifest: &[Entry],
) -> Result<bool, PushError> {
    let mut tx = short(deps).await?;
    lock(&mut tx, table).await?;
    if let Err(e) = fenced(&mut tx).await {
        let _ = tx.rollback().await;
        if e == PushError::Disabled {
            // The insert has answered; a purge of an older release may have emptied the table
            // before it landed. The claim goes only after the table is empty.
            truncate(deps, table).await?;
            delete_claim(deps, table, id).await?;
        }
        return Err(e);
    }
    let held: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM revenue.dict_push_claim WHERE table_name = $1 AND id = $2 FOR UPDATE",
    )
    .bind(table.name())
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(failed)?;
    if held.is_none() {
        let _ = tx.rollback().await;
        return Err(failed("the claim was recovered by another push"));
    }
    let mut conflicted: Vec<&Entry> = Vec::new();
    if !manifest.is_empty() {
        let recorded: Vec<String> = sqlx::query_scalar(
            "INSERT INTO revenue.dict_pushed (table_name, key, version, hash, deleted, row, pushed_at)
             SELECT $1::text, m.key, m.version, m.hash, m.deleted, m.row, $8
             FROM unnest($2::text[], $3::bigint[], $4::text[], $5::bool[], $6::jsonb[], $7::bigint[])
                  AS m(key, version, hash, deleted, row, prev)
             LEFT JOIN revenue.dict_pushed p ON p.table_name = $1 AND p.key = m.key
             WHERE p.version IS NOT DISTINCT FROM m.prev
             ON CONFLICT (table_name, key) DO UPDATE
             SET version = EXCLUDED.version, hash = EXCLUDED.hash, deleted = EXCLUDED.deleted,
                 row = EXCLUDED.row, pushed_at = EXCLUDED.pushed_at
             RETURNING key",
        )
        .bind(table.name())
        .bind(manifest.iter().map(|e| e.key.clone()).collect::<Vec<_>>())
        .bind(
            manifest
                .iter()
                .map(|e| i64::try_from(e.version).unwrap_or(i64::MAX))
                .collect::<Vec<_>>(),
        )
        .bind(manifest.iter().map(|e| e.hash.clone()).collect::<Vec<_>>())
        .bind(manifest.iter().map(|e| e.deleted).collect::<Vec<_>>())
        .bind(manifest.iter().map(|e| e.row.clone()).collect::<Vec<_>>())
        .bind(manifest.iter().map(|e| e.prev).collect::<Vec<_>>())
        .bind(deps.clock.now())
        .fetch_all(&mut *tx)
        .await
        .map_err(failed)?;
        conflicted.extend(manifest.iter().filter(|e| !recorded.contains(&e.key)));
    }
    if conflicted.is_empty() {
        sqlx::query("DELETE FROM revenue.dict_push_claim WHERE table_name = $1 AND id = $2")
            .bind(table.name())
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
    } else {
        sqlx::query(
            "UPDATE revenue.dict_push_claim SET manifest = $3, lease_until = clock_timestamp()
             WHERE table_name = $1 AND id = $2",
        )
        .bind(table.name())
        .bind(id)
        .bind(serde_json::to_value(&conflicted).map_err(failed)?)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    }
    tx.commit().await.map_err(failed)?;
    Ok(!conflicted.is_empty())
}

/// What recovering the table's claim did.
enum Recovered {
    /// There was no claim to recover.
    Nothing,
    /// The claim was taken over with a superseding manifest, not yet sent.
    Taken {
        id: Uuid,
        manifest: Vec<Entry>,
        started: Instant,
    },
}

/// Recovers the table's expired claim (D3.4): settles its ClickHouse writes, then takes it over in
/// a short transaction (advisory lock, fence check) that reads the current rows and the ledger
/// and stores a superseding manifest ([`supersede`]) under a new id and lease. The caller sends
/// that manifest and completes it. `Busy` while the claim is live, ClickHouse still works on it,
/// or someone else took it over.
async fn recover(deps: &RevenueDeps, table: DictTable) -> Result<Recovered, PushError> {
    let mut tx = short(deps).await?;
    let old: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, lease_until <= clock_timestamp() FROM revenue.dict_push_claim
         WHERE table_name = $1",
    )
    .bind(table.name())
    .fetch_optional(&mut *tx)
    .await
    .map_err(failed)?;
    let _ = tx.rollback().await;
    let Some((old, expired)) = old else {
        return Ok(Recovered::Nothing);
    };
    if !expired {
        return Err(PushError::Busy);
    }
    let ch = deps
        .clickhouse
        .as_ref()
        .ok_or_else(|| failed("ClickHouse is not configured"))?;
    match crate::raw::claim::settled(ch, &prefix(old)).await {
        Ok(true) => {}
        Ok(false) => return Err(PushError::Busy),
        Err(e) => {
            tracing::error!(error = %e, claim = %old, "revenue dict push: settling the claim");
            return Err(PushError::Busy);
        }
    }
    // Take over: the new id is the holder's identity.
    let started = Instant::now();
    let id = Uuid::now_v7();
    let mut tx = short(deps).await?;
    lock(&mut tx, table).await?;
    if let Err(e) = fenced(&mut tx).await {
        let _ = tx.rollback().await;
        return Err(e);
    }
    let taken: Option<Value> = sqlx::query_scalar(
        "UPDATE revenue.dict_push_claim
         SET id = $3, claimed_at = clock_timestamp(),
             lease_until = clock_timestamp() + $4::float8 * interval '1 second'
         WHERE table_name = $1 AND id = $2 AND lease_until <= clock_timestamp()
         RETURNING manifest",
    )
    .bind(table.name())
    .bind(old)
    .bind(id)
    .bind(LEASE.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await
    .map_err(failed)?;
    let Some(old_manifest) = taken else {
        let _ = tx.rollback().await;
        return Err(PushError::Busy);
    };
    let old_manifest: Vec<Entry> = serde_json::from_value(old_manifest).map_err(failed)?;
    let current: Vec<Current> = sqlx::query_as(table.current_sql())
        .fetch_all(&mut *tx)
        .await
        .map_err(failed)?;
    let pushed: Vec<Pushed> = sqlx::query_as(
        "SELECT key, version, hash, deleted, row FROM revenue.dict_pushed WHERE table_name = $1",
    )
    .bind(table.name())
    .fetch_all(&mut *tx)
    .await
    .map_err(failed)?;
    let recorded: BTreeMap<String, Pushed> =
        pushed.into_iter().map(|p| (p.key.clone(), p)).collect();
    let manifest = supersede(current, &recorded, &old_manifest);
    if manifest.is_empty() {
        sqlx::query("DELETE FROM revenue.dict_push_claim WHERE table_name = $1 AND id = $2")
            .bind(table.name())
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        return Ok(Recovered::Nothing);
    }
    sqlx::query(
        "UPDATE revenue.dict_push_claim SET manifest = $3 WHERE table_name = $1 AND id = $2",
    )
    .bind(table.name())
    .bind(id)
    .bind(serde_json::to_value(&manifest).map_err(failed)?)
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    tx.commit().await.map_err(failed)?;
    Ok(Recovered::Taken {
        id,
        manifest,
        started,
    })
}

/// How often and how long a failed insert's queries are waited for before the claim is left to
/// recovery.
const SETTLE_TRIES: usize = 10;
const SETTLE_WAIT: Duration = Duration::from_millis(500);

/// The failure handling of an insert that did not answer (B2): ClickHouse is asked to finish the
/// claim's queries at once. When they are finished, a set fence means the table is emptied and
/// the claim deleted (`Disabled`); otherwise the claim is expired so the next attempt supersedes
/// it. When they are not finished the claim stays as it is, its lease running, for recovery.
/// Answers the error to report.
async fn abandon(deps: &RevenueDeps, table: DictTable, id: Uuid, error: PushError) -> PushError {
    let Some(ch) = deps.clickhouse.as_ref() else {
        return error;
    };
    let mut done = false;
    for attempt in 0..SETTLE_TRIES {
        match crate::raw::claim::settled(ch, &prefix(id)).await {
            Ok(true) => {
                done = true;
                break;
            }
            Ok(false) => {}
            Err(e) => {
                tracing::error!(
                    error = %e, claim = %id,
                    "revenue dict push: settling the failed insert"
                );
            }
        }
        if attempt + 1 < SETTLE_TRIES {
            tokio::time::sleep(SETTLE_WAIT).await;
        }
    }
    if !done {
        return error;
    }
    let Ok(mut tx) = short(deps).await else {
        return error;
    };
    if lock(&mut tx, table).await.is_err() {
        return error;
    }
    match fenced(&mut tx).await {
        Err(PushError::Disabled) => {
            let _ = tx.rollback().await;
            if truncate(deps, table).await.is_ok() && delete_claim(deps, table, id).await.is_ok() {
                return PushError::Disabled;
            }
            error
        }
        Err(_) => error,
        Ok(()) => {
            let expired = sqlx::query(
                "UPDATE revenue.dict_push_claim SET lease_until = clock_timestamp()
                 WHERE table_name = $1 AND id = $2",
            )
            .bind(table.name())
            .bind(id)
            .execute(&mut *tx)
            .await;
            if expired.is_ok() {
                let _ = tx.commit().await;
            }
            error
        }
    }
}

/// The insert and everything after it, for a committed claim: the probe points, the insert, the
/// failure handling ([`abandon`]) and the completion (`to_send` can hold more than the manifest:
/// the full push's recorded rows). Returns whether a claim was left to repair. Detached, it runs
/// in a task the push awaits, so dropping the push (a cancelled job) does not stop the insert or
/// its clean-up.
async fn finish(
    deps: &RevenueDeps,
    table: DictTable,
    claimed: Sent,
    probe: &Arc<dyn PushProbe>,
    detach: bool,
) -> Result<bool, PushError> {
    let Sent {
        id,
        manifest,
        to_send,
        started,
    } = claimed;
    let run = move |deps: RevenueDeps, probe: Arc<dyn PushProbe>| async move {
        probe.before_insert(id).await;
        if let Err(e) = insert(&deps, table, &to_send, id, started + INSERT_TIMEOUT).await {
            return Err(abandon(&deps, table, id, e).await);
        }
        probe.before_complete(id).await;
        complete(&deps, table, id, &manifest).await
    };
    if !detach {
        return run(deps.clone(), probe.clone()).await;
    }
    tokio::spawn(run(deps.clone(), probe.clone()))
        .await
        .map_err(|e| failed(format!("the push task ended: {e}")))?
}

/// One pass: claim (recovering an expired claim first), insert, complete.
async fn push_pass(
    deps: &RevenueDeps,
    table: DictTable,
    full: bool,
    probe: &Arc<dyn PushProbe>,
    detach: bool,
) -> Result<Pass, PushError> {
    let mut recovered = false;
    let mut sent = 0;
    loop {
        let started = Instant::now();
        match claim(deps, table, full).await? {
            Claimed::Taken {
                id,
                manifest,
                to_send,
            } => {
                if to_send.is_empty() {
                    return Ok(Pass {
                        sent,
                        repair: false,
                    });
                }
                let n = manifest.len();
                let claimed = Sent {
                    id,
                    manifest,
                    to_send,
                    started,
                };
                let repair = finish(deps, table, claimed, probe, detach).await?;
                return Ok(Pass {
                    sent: sent + n,
                    repair,
                });
            }
            Claimed::Held(Held::Expired) if !recovered => {
                recovered = true;
                match recover(deps, table).await? {
                    Recovered::Nothing => {}
                    Recovered::Taken {
                        id,
                        manifest,
                        started,
                    } => {
                        let n = manifest.len();
                        let to_send = manifest.iter().map(Entry::out).collect();
                        let claimed = Sent {
                            id,
                            manifest,
                            to_send,
                            started,
                        };
                        let repair = finish(deps, table, claimed, probe, detach).await?;
                        sent += n;
                        if repair {
                            return Ok(Pass { sent, repair });
                        }
                    }
                }
            }
            Claimed::Held(_) => return Err(PushError::Busy),
        }
    }
}

/// A claim whose rows are ready to be sent.
struct Sent {
    id: Uuid,
    manifest: Vec<Entry>,
    to_send: Vec<Out>,
    started: Instant,
}

/// Pushes one table, looking again (within [`PASSES`]) for changes that landed while it ran and
/// for keys whose ledger row an older release moved. A claim still left to repair when the passes
/// run out answers `Busy`: the next run repairs it. Returns the number of rows written.
async fn push_one(
    deps: &RevenueDeps,
    table: DictTable,
    full: bool,
    probe: &Arc<dyn PushProbe>,
    detach: bool,
) -> Result<usize, PushError> {
    // Without ClickHouse nothing is claimed: a claim whose insert can never run would stay until
    // a recovery that needs ClickHouse too, and would fail the purge.
    if deps.clickhouse.is_none() {
        return Err(failed("ClickHouse is not configured"));
    }
    let mut total = 0;
    let mut repair = false;
    for pass in 0..PASSES {
        // The full write happens once; later passes only look for newer changes.
        let done = push_pass(deps, table, full && pass == 0, probe, detach).await?;
        total += done.sent;
        repair = done.repair;
        if !repair && (done.sent == 0 || full) {
            break;
        }
    }
    if repair {
        return Err(PushError::Busy);
    }
    Ok(total)
}

// ---- the test seam ----------------------------------------------------------------------------

/// Hooks a test uses to hold a push at the two points where no transaction is open.
#[doc(hidden)]
#[async_trait]
pub trait PushProbe: Send + Sync {
    /// Awaited right before the ClickHouse insert, after the claim committed.
    async fn before_insert(&self, _claim: Uuid) {}
    /// Awaited right after the insert answered, before the completion transaction.
    async fn before_complete(&self, _claim: Uuid) {}
}

/// The probe that holds nothing.
#[doc(hidden)]
pub struct NoProbe;

#[async_trait]
impl PushProbe for NoProbe {}

/// How a test runs a push.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct PushOptions {
    /// Run the insert and what follows in a task the push awaits (what the job does), so that
    /// dropping the push does not stop them. `false` runs them inline: aborting the push then
    /// stops everything, which a test uses to simulate a crash.
    pub detach: bool,
}

impl Default for PushOptions {
    fn default() -> Self {
        Self { detach: true }
    }
}

/// Pushes one table with a probe, inline (a test's crash simulation stops everything). The error
/// is `busy` while another push holds the table, `disabled` while the purge fence is set, else
/// the failure.
///
/// # Errors
/// As described.
#[doc(hidden)]
pub async fn push_table_probed(
    deps: &RevenueDeps,
    table: DictTable,
    full: bool,
    probe: Arc<dyn PushProbe>,
) -> Result<usize, String> {
    push_table_probed_with(deps, table, full, probe, PushOptions { detach: false }).await
}

/// [`push_table_probed`] with options.
///
/// # Errors
/// As [`push_table_probed`].
#[doc(hidden)]
pub async fn push_table_probed_with(
    deps: &RevenueDeps,
    table: DictTable,
    full: bool,
    probe: Arc<dyn PushProbe>,
    options: PushOptions,
) -> Result<usize, String> {
    push_one(deps, table, full, &probe, options.detach)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_push_snoozes_its_job() {
        match job_outcome(Err(PushError::Busy)) {
            Err(JobError::Snooze(d)) => assert_eq!(d, Duration::from_secs(15)),
            other => panic!("busy answered {other:?}"),
        }
        assert!(job_outcome(Err(PushError::Disabled)).is_ok());
        assert!(job_outcome(Ok(())).is_ok());
        match job_outcome(Err(PushError::Failed("boom".to_owned()))) {
            Err(JobError::Retryable(m)) => assert_eq!(m, "the dictionary push failed (boom)"),
            other => panic!("a failure answered {other:?}"),
        }
    }
}
