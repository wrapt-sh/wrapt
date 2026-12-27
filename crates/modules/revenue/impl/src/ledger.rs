//! The movement ledger and customer state after a publish (plan DT7c D14, task G1).
//!
//! `after_publish` reads the published build's customer-level movements (`movements.sql`, the
//! same rows as the facts view) and the customers' current state (`customers.sql`) and diffs them
//! with `revenue.movement_ledger` and `revenue.customer_state`:
//!
//! - **Identity.** A movement's id hashes what caused it (source, customer, subscription and the
//!   mart's event key), never its label, time or amounts, so a relabel keeps the id.
//! - **Complete diff.** A new id effective inside `revenue.recorded_window_days` is `recorded`; a
//!   new id older than that is `restated {added}`; a known id whose content changed is
//!   `restated {corrected}`; a live id missing from the build is `restated {retracted}` and the
//!   row becomes `retracted`; a retracted id that returns is `corrected`. Restatements never alert
//!   (REV-FR-29). A source's first build, with nothing in its ledger from an earlier build, records
//!   all of it as `restated {added}`: a fresh install sends no alerts.
//! - **Revisions.** Every change of a ledger row or a customer's state sets its `revision_at` to
//!   `greatest(now, previous + 1 µs)` in the changing transaction and carries it in the event, the
//!   `as_of` of the CRM facts (D15).
//! - **Transactions and repeats.** At most [`LEDGER_CHUNK`] rows per transaction. A run computes
//!   its work from the stored rows, so a repeat or a resume after a crash emits nothing twice.
//!   `last_build` is the last build that changed the row.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use clickhouse::Row;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_revenue_api::{
    BillingInterval, CustomerMrrChangedV1, MovementRecordedV1, MovementRestatedV1, MovementType,
    RestatementChange, RevenueError,
};

use crate::RevenueDeps;
use crate::events::{Pending, emit_many};
use crate::publish::{PublishTarget, code};
use crate::service::unavailable;
use crate::settings::{L8_THRESHOLD_CENTS, RECORDED_WINDOW_DAYS};
use crate::workflow::AfterPublish;

/// Rows per transaction (D14).
pub const LEDGER_CHUNK: usize = 500;

/// Keys per lookup statement and rows per page of a keyset scan when the diff reads the ledger.
const LOAD_CHUNK: usize = 5_000;

const MOVEMENTS: &str = include_str!("../sql/publish/movements.sql");
const CUSTOMERS: &str = include_str!("../sql/publish/customers.sql");

/// The [`AfterPublish`] of D14: diffs the published build against the ledger.
#[derive(Debug, Clone, Copy)]
pub struct LedgerDiff {
    chunk: usize,
    read_page: usize,
}

impl Default for LedgerDiff {
    fn default() -> Self {
        Self {
            chunk: LEDGER_CHUNK,
            read_page: LOAD_CHUNK,
        }
    }
}

impl LedgerDiff {
    /// A diff with at most `chunk` rows per transaction (tests use small chunks).
    #[must_use]
    pub fn with_chunk(chunk: usize) -> Self {
        Self {
            chunk: chunk.max(1),
            ..Self::default()
        }
    }

    /// Reads the ledger with at most `n` keys per lookup and `n` rows per scan page (tests use
    /// small pages to prove the scans continue; the default is 5000).
    #[doc(hidden)]
    #[must_use]
    pub fn with_read_page(mut self, n: usize) -> Self {
        self.read_page = n.max(1);
        self
    }
}

/// One customer-level movement of a build (`movements.sql`); public so tests can feed a diff
/// without ClickHouse.
#[doc(hidden)]
#[derive(Debug, Clone, Row, Deserialize)]
pub struct MovementRow {
    pub source_key: String,
    pub stripe_customer_id: String,
    pub subscription_id: String,
    pub origin: String,
    pub effective_epoch: i64,
    pub kind: String,
    pub mrr_delta_cents: i64,
    pub mrr_before_cents: i64,
    pub mrr_after_cents: i64,
    pub billing_interval: String,
    pub plan_key: String,
    pub currency: String,
    pub inferred: u8,
}

/// One customer's current state in a build (`customers.sql`); public for the same reason.
#[doc(hidden)]
#[derive(Debug, Clone, Row, Deserialize)]
pub struct CustomerRow {
    pub source_key: String,
    pub stripe_customer_id: String,
    pub mrr_cents: i64,
    pub status: String,
    pub seats: i64,
    pub currency: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The stable id of a movement: a hash of what caused it (D14).
#[must_use]
pub fn movement_id(source_key: &str, customer: &str, subscription: &str, origin: &str) -> String {
    let digest = Sha256::digest(format!(
        "{source_key}\u{1f}{customer}\u{1f}{subscription}\u{1f}{origin}"
    ));
    format!("mv_{}", &hex(&digest)[..40])
}

pub(crate) fn stable_uuid(text: &str) -> Uuid {
    let digest = Sha256::digest(text.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

/// One movement as the build has it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Built {
    source: Uuid,
    source_key: String,
    customer: String,
    id: String,
    kind: String,
    delta: i64,
    before: i64,
    after: i64,
    currency: String,
    effective: Timestamp,
    interval: Option<String>,
    inferred: bool,
    plan: String,
    hash: String,
}

fn content_hash(b: &Built) -> String {
    let text = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        b.kind,
        b.effective.as_jiff().as_second(),
        b.delta,
        b.before,
        b.after,
        b.currency,
        b.interval.as_deref().unwrap_or(""),
        b.inferred
    );
    hex(&Sha256::digest(text.as_bytes()))
}

fn timestamp(epoch: i64) -> Result<Timestamp, RevenueError> {
    jiff::Timestamp::from_second(epoch)
        .map(Timestamp::from_jiff)
        .map_err(unavailable)
}

/// The built movements with their ids: events of the same cause get `#2`, `#3` and so on in the
/// build's order (an override has two points).
fn built_movements(
    rows: Vec<MovementRow>,
    sources: &HashMap<String, Uuid>,
) -> Result<Vec<Built>, RevenueError> {
    let mut seen: HashMap<(String, String, String, String), usize> = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(source) = sources.get(&row.source_key).copied() else {
            tracing::warn!("revenue ledger: the build has a source with no row; skipped");
            continue;
        };
        let key = (
            row.source_key.clone(),
            row.stripe_customer_id.clone(),
            row.subscription_id.clone(),
            row.origin.clone(),
        );
        let n = seen.entry(key).or_default();
        *n += 1;
        let basis = if *n == 1 {
            row.origin.clone()
        } else {
            format!("{}#{}", row.origin, *n)
        };
        let mut built = Built {
            source,
            id: movement_id(
                &row.source_key,
                &row.stripe_customer_id,
                &row.subscription_id,
                &basis,
            ),
            source_key: row.source_key,
            customer: row.stripe_customer_id,
            kind: row.kind,
            delta: row.mrr_delta_cents,
            before: row.mrr_before_cents,
            after: row.mrr_after_cents,
            currency: row.currency.to_ascii_lowercase(),
            effective: timestamp(row.effective_epoch)?,
            interval: (!row.billing_interval.is_empty()).then_some(row.billing_interval),
            inferred: row.inferred != 0,
            plan: row.plan_key,
            hash: String::new(),
        };
        if built.currency.chars().count() != 3 {
            tracing::warn!("revenue ledger: a movement without a currency; skipped");
            continue;
        }
        built.hash = content_hash(&built);
        out.push(built);
    }
    Ok(out)
}

/// A ledger row as stored.
#[derive(Debug, Clone)]
struct Stored {
    customer: String,
    kind: String,
    before: i64,
    currency: String,
    effective: Timestamp,
    interval: Option<String>,
    inferred: bool,
    hash: String,
    live: bool,
    revision: Timestamp,
    /// Only the unit tests build a baseline from rows; the statement does it in production.
    #[cfg_attr(not(test), allow(dead_code))]
    first_build: Uuid,
}

/// What a ledger row announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Notice {
    Recorded,
    Restated(RestatementChange),
}

/// One ledger write and its event.
#[derive(Debug, Clone)]
struct MovementOp {
    source: Uuid,
    customer: String,
    id: String,
    kind: String,
    /// The amounts the event carries (zero delta for a retraction).
    delta: i64,
    before: i64,
    after: i64,
    currency: String,
    effective: Timestamp,
    interval: Option<String>,
    inferred: bool,
    /// The stored hash after the write.
    hash: String,
    retract: bool,
    notice: Notice,
    previous_revision: Option<Timestamp>,
}

/// The ledger work for one build (the pure part of D14). `stored` holds the ledger rows of the
/// built keys and the live rows the build no longer has; `baseline` says per source whether it is
/// on its first build (a source with no ledger row is: `baseline` has no entry for it). A source
/// is on its first build when no row of its ledger comes from an earlier build.
fn diff_movements(
    built: &[Built],
    stored: &HashMap<(Uuid, String), Stored>,
    baseline: &BTreeMap<Uuid, bool>,
    now: Timestamp,
    window_days: i64,
) -> Vec<MovementOp> {
    let recent_from = now.as_jiff() - jiff::SignedDuration::from_hours(24 * window_days);
    let mut ops = Vec::new();
    let mut present: BTreeSet<(Uuid, &str)> = BTreeSet::new();
    for b in built {
        present.insert((b.source, b.id.as_str()));
        let op = |notice: Notice, previous: Option<Timestamp>| MovementOp {
            source: b.source,
            customer: b.customer.clone(),
            id: b.id.clone(),
            kind: b.kind.clone(),
            delta: b.delta,
            before: b.before,
            after: b.after,
            currency: b.currency.clone(),
            effective: b.effective,
            interval: b.interval.clone(),
            inferred: b.inferred,
            hash: b.hash.clone(),
            retract: false,
            notice,
            previous_revision: previous,
        };
        match stored.get(&(b.source, b.id.clone())) {
            None => {
                let first_build = baseline.get(&b.source).copied().unwrap_or(true);
                let notice = if !first_build && b.effective.as_jiff() >= recent_from {
                    Notice::Recorded
                } else {
                    Notice::Restated(RestatementChange::Added)
                };
                ops.push(op(notice, None));
            }
            Some(s) if !s.live => ops.push(op(
                Notice::Restated(RestatementChange::Corrected),
                Some(s.revision),
            )),
            Some(s) if s.hash != b.hash => ops.push(op(
                Notice::Restated(RestatementChange::Corrected),
                Some(s.revision),
            )),
            Some(_) => {}
        }
    }
    for ((source, id), s) in stored {
        if s.live && !present.contains(&(*source, id.as_str())) {
            ops.push(MovementOp {
                source: *source,
                customer: s.customer.clone(),
                id: id.clone(),
                kind: s.kind.clone(),
                delta: 0,
                before: s.before,
                after: s.before,
                currency: s.currency.clone(),
                effective: s.effective,
                interval: s.interval.clone(),
                inferred: s.inferred,
                hash: s.hash.clone(),
                retract: true,
                notice: Notice::Restated(RestatementChange::Retracted),
                previous_revision: Some(s.revision),
            });
        }
    }
    ops.sort_by(|a, b| (a.source, &a.id).cmp(&(b.source, &b.id)));
    ops
}

/// A customer's state as the build has it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct State {
    source: Uuid,
    customer: String,
    mrr: i64,
    status: String,
    plan: Option<String>,
    interval: Option<String>,
    seats: Option<i64>,
    paying_since: Option<Timestamp>,
    currency: String,
}

/// A customer state write.
#[derive(Debug, Clone)]
struct StateOp {
    state: State,
    mrr_before: i64,
    previous_revision: Option<Timestamp>,
}

fn built_states(
    rows: Vec<CustomerRow>,
    movements: &[Built],
    sources: &HashMap<String, Uuid>,
) -> Result<Vec<State>, RevenueError> {
    // The plan and interval of the latest movement, the first paid instant of the earliest `new`.
    let mut by_customer: HashMap<(Uuid, &str), Vec<&Built>> = HashMap::new();
    for m in movements {
        by_customer
            .entry((m.source, m.customer.as_str()))
            .or_default()
            .push(m);
    }
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(source) = sources.get(&row.source_key).copied() else {
            continue;
        };
        let history = by_customer
            .get(&(source, row.stripe_customer_id.as_str()))
            .cloned()
            .unwrap_or_default();
        let latest = history
            .iter()
            .max_by_key(|m| m.effective.as_jiff().as_second());
        let paying_since = history
            .iter()
            .filter(|m| m.kind == "new")
            .map(|m| m.effective)
            .min_by_key(|t| t.as_jiff().as_second())
            .or_else(|| {
                history
                    .iter()
                    .map(|m| m.effective)
                    .min_by_key(|t| t.as_jiff().as_second())
            });
        let currency = if row.currency.chars().count() == 3 {
            row.currency.to_ascii_lowercase()
        } else {
            latest.map(|m| m.currency.clone()).unwrap_or_default()
        };
        if currency.chars().count() != 3 {
            continue;
        }
        out.push(State {
            source,
            customer: row.stripe_customer_id,
            mrr: row.mrr_cents,
            status: row.status,
            plan: latest.and_then(|m| (!m.plan.is_empty()).then(|| m.plan.clone())),
            interval: latest.and_then(|m| m.interval.clone()),
            seats: (row.seats > 0).then_some(row.seats),
            paying_since,
            currency,
        });
    }
    Ok(out)
}

/// A stored customer state.
#[derive(Debug, Clone)]
struct StoredState {
    state: State,
    revision: Timestamp,
}

fn diff_states(built: Vec<State>, stored: &HashMap<(Uuid, String), StoredState>) -> Vec<StateOp> {
    // Customers the build no longer has (excluded, for example) keep no revenue: a cleared state
    // with a newer revision lets the CRM drop their MRR. A cleared state is not repeated.
    let present: std::collections::HashSet<(Uuid, &str)> = built
        .iter()
        .map(|s| (s.source, s.customer.as_str()))
        .collect();
    let mut cleared: Vec<StateOp> = stored
        .iter()
        .filter(|((source, customer), s)| {
            s.state.mrr != 0 && !present.contains(&(*source, customer.as_str()))
        })
        .map(|(_, s)| StateOp {
            mrr_before: s.state.mrr,
            previous_revision: Some(s.revision),
            state: State {
                mrr: 0,
                status: "churned".to_owned(),
                ..s.state.clone()
            },
        })
        .collect();
    cleared.sort_by(|a, b| {
        (a.state.source, &a.state.customer).cmp(&(b.state.source, &b.state.customer))
    });
    built
        .into_iter()
        .filter_map(
            |state| match stored.get(&(state.source, state.customer.clone())) {
                Some(s) if s.state == state => None,
                Some(s) => Some(StateOp {
                    mrr_before: s.state.mrr,
                    previous_revision: Some(s.revision),
                    state,
                }),
                None => Some(StateOp {
                    mrr_before: 0,
                    previous_revision: None,
                    state,
                }),
            },
        )
        .chain(cleared)
        .collect()
}

/// `greatest(now, previous + 1 µs)`.
fn next_revision(now: Timestamp, previous: Option<Timestamp>) -> Timestamp {
    match previous {
        Some(p) => {
            let floor = p.as_jiff() + jiff::SignedDuration::from_micros(1);
            if floor > now.as_jiff() {
                Timestamp::from_jiff(floor)
            } else {
                now
            }
        }
        None => now,
    }
}

fn interval_of(text: &Option<String>) -> Option<BillingInterval> {
    match text.as_deref() {
        Some("month") => Some(BillingInterval::Month),
        Some("quarter") => Some(BillingInterval::Quarter),
        Some("year") => Some(BillingInterval::Year),
        _ => None,
    }
}

fn movement_type(kind: &str) -> Option<MovementType> {
    match kind {
        "new" => Some(MovementType::New),
        "expansion" => Some(MovementType::Expansion),
        "contraction" => Some(MovementType::Contraction),
        "churn" => Some(MovementType::Churn),
        "reactivation" => Some(MovementType::Reactivation),
        _ => None,
    }
}

/// The account and company a customer is linked to now.
type Links = HashMap<(Uuid, String), (Option<String>, Option<String>)>;

fn link_of(links: &Links, source: Uuid, customer: &str) -> (Option<String>, Option<String>) {
    links
        .get(&(source, customer.to_owned()))
        .cloned()
        .unwrap_or((None, None))
}

struct Run<'a> {
    deps: &'a RevenueDeps,
    cx: Ctx,
    chunk: usize,
    read_page: usize,
}

impl Run<'_> {
    async fn begin(&self) -> Result<Tx, RevenueError> {
        crate::service(self.deps.clone()).begin_w(&self.cx).await
    }

    async fn sources(&self) -> Result<HashMap<String, Uuid>, RevenueError> {
        let mut tx = self.begin().await?;
        let rows = sqlx::query("SELECT warehouse_id, id FROM revenue.source")
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(rows
            .iter()
            .map(|r| (r.get::<String, _>(0), r.get::<Uuid, _>(1)))
            .collect())
    }

    /// The stored movements the diff needs, in one short read transaction: the rows of the built
    /// keys, the live rows the build lacks (a keyset-paged scan) and the per-source baseline.
    async fn load_movements(
        &self,
        built: &[Built],
        build: Uuid,
    ) -> Result<(HashMap<(Uuid, String), Stored>, BTreeMap<Uuid, bool>), RevenueError> {
        let mut tx = self.begin().await?;
        let read = read_movements(&mut tx, built, build, self.read_page).await;
        tx.rollback().await.map_err(unavailable)?;
        read
    }

    /// The stored customer states the diff needs: those of the built customers and those with
    /// revenue the build no longer has (cleared by the diff).
    async fn load_states(
        &self,
        built: &[State],
    ) -> Result<HashMap<(Uuid, String), StoredState>, RevenueError> {
        let mut tx = self.begin().await?;
        let read = read_states(&mut tx, built, self.read_page).await;
        tx.rollback().await.map_err(unavailable)?;
        read
    }

    /// The open links of the customers the ops touch.
    async fn load_links(
        &self,
        ops: &[MovementOp],
        state_ops: &[StateOp],
    ) -> Result<Links, RevenueError> {
        let customers: BTreeSet<(Uuid, &str)> = ops
            .iter()
            .map(|o| (o.source, o.customer.as_str()))
            .chain(
                state_ops
                    .iter()
                    .map(|o| (o.state.source, o.state.customer.as_str())),
            )
            .collect();
        let mut links = Links::new();
        if customers.is_empty() {
            return Ok(links);
        }
        let customers: Vec<_> = customers.into_iter().collect();
        let mut tx = self.begin().await?;
        for part in customers.chunks(self.read_page) {
            let rows = sqlx::query(
                "SELECT l.source_id, l.stripe_customer_id, l.account_ref, l.company_id::text
                 FROM revenue.customer_link l
                 JOIN UNNEST($1::uuid[], $2::text[]) AS k(source_id, stripe_customer_id)
                   ON l.source_id = k.source_id AND l.stripe_customer_id = k.stripe_customer_id
                 WHERE l.valid_to IS NULL",
            )
            .bind(part.iter().map(|(s, _)| *s).collect::<Vec<_>>())
            .bind(
                part.iter()
                    .map(|(_, c)| (*c).to_owned())
                    .collect::<Vec<_>>(),
            )
            .fetch_all(&mut *tx)
            .await;
            let rows = match rows {
                Ok(rows) => rows,
                Err(e) => {
                    let _ = tx.rollback().await;
                    return Err(unavailable(e));
                }
            };
            links.extend(rows.iter().map(|r| {
                (
                    (r.get::<Uuid, _>(0), r.get::<String, _>(1)),
                    (r.get::<Option<String>, _>(2), r.get::<Option<String>, _>(3)),
                )
            }));
        }
        tx.rollback().await.map_err(unavailable)?;
        Ok(links)
    }

    /// Writes `ops` (one chunk per transaction, the ledger lock first): one upsert for the live
    /// movements, one update for the retractions, one outbox insert for the events.
    async fn write_movements(
        &self,
        ops: &[MovementOp],
        build: &PublishTarget,
        links: &Links,
    ) -> Result<(), RevenueError> {
        let l8 = self.deps.settings.get(&L8_THRESHOLD_CENTS);
        for chunk in ops.chunks(self.chunk) {
            let mut tx = self.begin().await?;
            lock(&mut tx).await?;
            let now = self.deps.clock.now();
            let revisions: Vec<Timestamp> = chunk
                .iter()
                .map(|op| next_revision(now, op.previous_revision))
                .collect();
            let live: Vec<(&MovementOp, Timestamp)> = chunk
                .iter()
                .zip(&revisions)
                .filter(|(op, _)| !op.retract)
                .map(|(op, r)| (op, *r))
                .collect();
            let retracted: Vec<(&MovementOp, Timestamp)> = chunk
                .iter()
                .zip(&revisions)
                .filter(|(op, _)| op.retract)
                .map(|(op, r)| (op, *r))
                .collect();
            if !live.is_empty() {
                let col = |f: fn(&MovementOp) -> String| -> Vec<String> {
                    live.iter().map(|(op, _)| f(op)).collect()
                };
                let num = |f: fn(&MovementOp) -> i64| -> Vec<i64> {
                    live.iter().map(|(op, _)| f(op)).collect()
                };
                sqlx::query(
                    "INSERT INTO revenue.movement_ledger (source_id, movement_id, stripe_customer_id, kind,
                        mrr_delta_cents, mrr_before_cents, mrr_after_cents, currency, effective_at,
                        billing_interval, inferred, content_hash, state, revision_at, first_build, last_build)
                     SELECT t.src, t.mid, t.cust, t.knd, t.dlt, t.bef, t.aft, t.cur, t.eff, t.ivl, t.inf,
                        t.hsh, 'live', t.rev, $14, $14
                     FROM UNNEST($1::uuid[], $2::text[], $3::text[], $4::text[], $5::int8[], $6::int8[],
                        $7::int8[], $8::text[], $9::timestamptz[], $10::text[], $11::bool[], $12::text[],
                        $13::timestamptz[])
                        AS t(src, mid, cust, knd, dlt, bef, aft, cur, eff, ivl, inf, hsh, rev)
                     ON CONFLICT (source_id, movement_id) DO UPDATE SET kind = EXCLUDED.kind,
                        mrr_delta_cents = EXCLUDED.mrr_delta_cents, mrr_before_cents = EXCLUDED.mrr_before_cents,
                        mrr_after_cents = EXCLUDED.mrr_after_cents, currency = EXCLUDED.currency,
                        effective_at = EXCLUDED.effective_at, billing_interval = EXCLUDED.billing_interval,
                        inferred = EXCLUDED.inferred, content_hash = EXCLUDED.content_hash, state = 'live',
                        revision_at = EXCLUDED.revision_at, last_build = EXCLUDED.last_build",
                )
                .bind(live.iter().map(|(op, _)| op.source).collect::<Vec<_>>())
                .bind(col(|op| op.id.clone()))
                .bind(col(|op| op.customer.clone()))
                .bind(col(|op| op.kind.clone()))
                .bind(num(|op| op.delta))
                .bind(num(|op| op.before))
                .bind(num(|op| op.after))
                .bind(col(|op| op.currency.clone()))
                .bind(live.iter().map(|(op, _)| op.effective).collect::<Vec<_>>())
                .bind(
                    live.iter()
                        .map(|(op, _)| op.interval.clone())
                        .collect::<Vec<_>>(),
                )
                .bind(live.iter().map(|(op, _)| op.inferred).collect::<Vec<_>>())
                .bind(col(|op| op.hash.clone()))
                .bind(live.iter().map(|(_, r)| *r).collect::<Vec<_>>())
                .bind(build.id)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
            if !retracted.is_empty() {
                sqlx::query(
                    "UPDATE revenue.movement_ledger l SET state = 'retracted', revision_at = t.rev, last_build = $4
                     FROM UNNEST($1::uuid[], $2::text[], $3::timestamptz[]) AS t(src, mid, rev)
                     WHERE l.source_id = t.src AND l.movement_id = t.mid",
                )
                .bind(retracted.iter().map(|(op, _)| op.source).collect::<Vec<_>>())
                .bind(
                    retracted
                        .iter()
                        .map(|(op, _)| op.id.clone())
                        .collect::<Vec<_>>(),
                )
                .bind(retracted.iter().map(|(_, r)| *r).collect::<Vec<_>>())
                .bind(build.id)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
            let mut pending = Vec::with_capacity(chunk.len());
            for (op, revision) in chunk.iter().zip(revisions.iter().copied()) {
                let Some(movement_type) = movement_type(&op.kind) else {
                    continue;
                };
                let (account_ref, company_ref) = link_of(links, op.source, &op.customer);
                let subject_id = stable_uuid(&format!("{}|{}", op.source, op.id));
                pending.push(match op.notice {
                    Notice::Recorded => Pending::new(
                        "revenue.movement.recorded",
                        "movement",
                        &op.id,
                        subject_id,
                        &MovementRecordedV1 {
                            source_id: op.source,
                            stripe_customer_id: op.customer.clone(),
                            account_ref,
                            company_ref,
                            movement_id: op.id.clone(),
                            movement_type,
                            mrr_delta_cents: op.delta,
                            mrr_before_cents: op.before,
                            mrr_after_cents: op.after,
                            currency: op.currency.clone(),
                            effective_at: op.effective,
                            billing_interval: interval_of(&op.interval),
                            inferred: op.inferred,
                            revision_at: revision,
                            l8_threshold_cents: Some(l8),
                        },
                    )?,
                    Notice::Restated(change) => Pending::new(
                        "revenue.movement.restated",
                        "movement",
                        &op.id,
                        subject_id,
                        &MovementRestatedV1 {
                            change,
                            source_id: op.source,
                            stripe_customer_id: op.customer.clone(),
                            account_ref,
                            company_ref,
                            movement_id: op.id.clone(),
                            movement_type,
                            mrr_delta_cents: op.delta,
                            mrr_before_cents: op.before,
                            mrr_after_cents: op.after,
                            currency: op.currency.clone(),
                            effective_at: op.effective,
                            billing_interval: interval_of(&op.interval),
                            inferred: op.inferred,
                            revision_at: revision,
                        },
                    )?,
                });
            }
            emit_many(&self.deps.events, &mut tx, pending).await?;
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(())
    }

    /// Writes the customer states (one chunk per transaction, the ledger lock first): one upsert
    /// and one outbox insert per chunk.
    async fn write_states(
        &self,
        ops: &[StateOp],
        build: &PublishTarget,
        links: &Links,
    ) -> Result<(), RevenueError> {
        for chunk in ops.chunks(self.chunk) {
            let mut tx = self.begin().await?;
            lock(&mut tx).await?;
            let now = self.deps.clock.now();
            let revisions: Vec<Timestamp> = chunk
                .iter()
                .map(|op| next_revision(now, op.previous_revision))
                .collect();
            let text = |f: fn(&State) -> String| -> Vec<String> {
                chunk.iter().map(|op| f(&op.state)).collect()
            };
            sqlx::query(
                "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, plan,
                    billing_interval, seats, paying_since, currency, revision_at, last_build)
                 SELECT t.src, t.cust, t.mrr, t.sts, t.pln, t.ivl, t.seats, t.since, t.cur, t.rev, $11
                 FROM UNNEST($1::uuid[], $2::text[], $3::int8[], $4::text[], $5::text[], $6::text[],
                    $7::int8[], $8::timestamptz[], $9::text[], $10::timestamptz[])
                    AS t(src, cust, mrr, sts, pln, ivl, seats, since, cur, rev)
                 ON CONFLICT (source_id, stripe_customer_id) DO UPDATE SET mrr_cents = EXCLUDED.mrr_cents,
                    status = EXCLUDED.status, plan = EXCLUDED.plan, billing_interval = EXCLUDED.billing_interval,
                    seats = EXCLUDED.seats, paying_since = EXCLUDED.paying_since, currency = EXCLUDED.currency,
                    revision_at = EXCLUDED.revision_at, last_build = EXCLUDED.last_build",
            )
            .bind(chunk.iter().map(|op| op.state.source).collect::<Vec<_>>())
            .bind(text(|s| s.customer.clone()))
            .bind(chunk.iter().map(|op| op.state.mrr).collect::<Vec<_>>())
            .bind(text(|s| s.status.clone()))
            .bind(chunk.iter().map(|op| op.state.plan.clone()).collect::<Vec<_>>())
            .bind(
                chunk
                    .iter()
                    .map(|op| op.state.interval.clone())
                    .collect::<Vec<_>>(),
            )
            .bind(chunk.iter().map(|op| op.state.seats).collect::<Vec<_>>())
            .bind(
                chunk
                    .iter()
                    .map(|op| op.state.paying_since)
                    .collect::<Vec<_>>(),
            )
            .bind(text(|s| s.currency.clone()))
            .bind(revisions.clone())
            .bind(build.id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            let mut pending = Vec::with_capacity(chunk.len());
            for (op, revision) in chunk.iter().zip(revisions.iter().copied()) {
                let s = &op.state;
                let (account_ref, company_ref) = link_of(links, s.source, &s.customer);
                pending.push(Pending::new(
                    "revenue.customer.mrr_changed",
                    "customer",
                    &s.customer,
                    stable_uuid(&format!("{}|{}", s.source, s.customer)),
                    &CustomerMrrChangedV1 {
                        source_id: s.source,
                        stripe_customer_id: s.customer.clone(),
                        account_ref,
                        company_ref,
                        mrr_before_cents: op.mrr_before,
                        mrr_after_cents: s.mrr,
                        currency: s.currency.clone(),
                        status: s.status.clone(),
                        plan: s.plan.clone(),
                        billing_interval: interval_of(&s.interval),
                        seats: s.seats,
                        paying_since: s.paying_since,
                        revision_at: revision,
                    },
                )?);
            }
            emit_many(&self.deps.events, &mut tx, pending).await?;
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(())
    }
}

/// Columns of a ledger row the diff reads, then the clause that selects them.
macro_rules! movement_select {
    ($tail:literal) => {
        concat!(
            "SELECT l.source_id, l.movement_id, l.stripe_customer_id, l.kind, l.mrr_delta_cents,
                    l.mrr_before_cents, l.mrr_after_cents, l.currency, l.effective_at, l.billing_interval,
                    l.inferred, l.content_hash, l.state, l.revision_at, l.first_build
             FROM revenue.movement_ledger l ",
            $tail
        )
    };
}

fn stored_movement(r: &sqlx::postgres::PgRow) -> ((Uuid, String), Stored) {
    (
        (r.get::<Uuid, _>(0), r.get::<String, _>(1)),
        Stored {
            customer: r.get(2),
            kind: r.get(3),
            before: r.get(5),
            currency: r.get(7),
            effective: r.get(8),
            interval: r.get(9),
            inferred: r.get(10),
            hash: r.get(11),
            live: r.get::<String, _>(12) == "live",
            revision: r.get(13),
            first_build: r.get(14),
        },
    )
}

async fn read_movements(
    tx: &mut Tx,
    built: &[Built],
    build: Uuid,
    page: usize,
) -> Result<(HashMap<(Uuid, String), Stored>, BTreeMap<Uuid, bool>), RevenueError> {
    // A source is on its first build when none of its rows comes from another build. One grouped
    // statement; a source with no rows has no entry (and is on its first build).
    let rows = sqlx::query(
        "SELECT source_id, bool_and(first_build = $1) FROM revenue.movement_ledger GROUP BY source_id",
    )
    .bind(build)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let baseline: BTreeMap<Uuid, bool> = rows
        .iter()
        .map(|r| (r.get::<Uuid, _>(0), r.get::<bool, _>(1)))
        .collect();
    let mut stored = HashMap::new();
    // The rows of the built keys.
    for part in built.chunks(page) {
        let rows = sqlx::query(movement_select!(
            "JOIN UNNEST($1::uuid[], $2::text[]) AS k(source_id, movement_id)
               ON l.source_id = k.source_id AND l.movement_id = k.movement_id"
        ))
        .bind(part.iter().map(|b| b.source).collect::<Vec<_>>())
        .bind(part.iter().map(|b| b.id.clone()).collect::<Vec<_>>())
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        stored.extend(rows.iter().map(stored_movement));
    }
    // The live rows the build no longer has (to retract), a page at a time over the primary key.
    let present: HashSet<(Uuid, &str)> = built.iter().map(|b| (b.source, b.id.as_str())).collect();
    let page_limit = i64::try_from(page).unwrap_or(i64::MAX);
    let mut after: Option<(Uuid, String)> = None;
    loop {
        let rows = sqlx::query(movement_select!(
            "WHERE l.state = 'live' AND ($1::uuid IS NULL OR (l.source_id, l.movement_id) > ($1, $2))
             ORDER BY l.source_id, l.movement_id LIMIT $3"
        ))
        .bind(after.as_ref().map(|k| k.0))
        .bind(after.as_ref().map(|k| k.1.clone()))
        .bind(page_limit)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let (key, row) = stored_movement(r);
            if !present.contains(&(key.0, key.1.as_str())) {
                stored.insert(key, row);
            }
        }
        match rows.last() {
            Some(last) if rows.len() as i64 == page_limit => {
                after = Some((last.get::<Uuid, _>(0), last.get::<String, _>(1)));
            }
            _ => break,
        }
    }
    Ok((stored, baseline))
}

macro_rules! state_select {
    ($tail:literal) => {
        concat!(
            "SELECT l.source_id, l.stripe_customer_id, l.mrr_cents, l.status, l.plan, l.billing_interval,
                    l.seats, l.paying_since, l.currency, l.revision_at
             FROM revenue.customer_state l ",
            $tail
        )
    };
}

fn stored_state(r: &sqlx::postgres::PgRow) -> ((Uuid, String), StoredState) {
    let source: Uuid = r.get(0);
    let customer: String = r.get(1);
    (
        (source, customer.clone()),
        StoredState {
            state: State {
                source,
                customer,
                mrr: r.get(2),
                status: r.get(3),
                plan: r.get(4),
                interval: r.get(5),
                seats: r.get(6),
                paying_since: r.get(7),
                currency: r.get(8),
            },
            revision: r.get(9),
        },
    )
}

async fn read_states(
    tx: &mut Tx,
    built: &[State],
    page: usize,
) -> Result<HashMap<(Uuid, String), StoredState>, RevenueError> {
    let mut stored = HashMap::new();
    for part in built.chunks(page) {
        let rows = sqlx::query(state_select!(
            "JOIN UNNEST($1::uuid[], $2::text[]) AS k(source_id, stripe_customer_id)
               ON l.source_id = k.source_id AND l.stripe_customer_id = k.stripe_customer_id"
        ))
        .bind(part.iter().map(|s| s.source).collect::<Vec<_>>())
        .bind(part.iter().map(|s| s.customer.clone()).collect::<Vec<_>>())
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        stored.extend(rows.iter().map(stored_state));
    }
    // Customers with revenue the build no longer has are cleared (ADR-0075): a keyset-paged scan
    // of the states with MRR, keeping those the build lacks.
    let present: HashSet<(Uuid, &str)> = built
        .iter()
        .map(|s| (s.source, s.customer.as_str()))
        .collect();
    let page_limit = i64::try_from(page).unwrap_or(i64::MAX);
    let mut after: Option<(Uuid, String)> = None;
    loop {
        let rows = sqlx::query(state_select!(
            "WHERE l.mrr_cents <> 0
               AND ($1::uuid IS NULL OR (l.source_id, l.stripe_customer_id) > ($1, $2))
             ORDER BY l.source_id, l.stripe_customer_id LIMIT $3"
        ))
        .bind(after.as_ref().map(|k| k.0))
        .bind(after.as_ref().map(|k| k.1.clone()))
        .bind(page_limit)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        for r in &rows {
            let (key, row) = stored_state(r);
            if !present.contains(&(key.0, key.1.as_str())) {
                stored.insert(key, row);
            }
        }
        match rows.last() {
            Some(last) if rows.len() as i64 == page_limit => {
                after = Some((last.get::<Uuid, _>(0), last.get::<String, _>(1)));
            }
            _ => break,
        }
    }
    Ok(stored)
}

/// Advances a customer's `revision_at` for a change of its mapping and returns the new value
/// (`greatest(now, previous + 1 µs)`, D15). Call it in the transaction that writes the link and
/// carry the result as the `revision_at` of `revenue.customer.mapped`, so the CRM applies a remap
/// or an unlink that follows a publish and keeps a late older event `Stale`. A customer with no
/// state yet has no revision to advance: it gets `now`.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the database fails.
pub async fn bump_customer_revision(
    tx: &mut Tx,
    source_id: Uuid,
    customer: &str,
    now: Timestamp,
) -> Result<Timestamp, RevenueError> {
    let revision: Option<Timestamp> = sqlx::query_scalar(
        "UPDATE revenue.customer_state
         SET revision_at = GREATEST($3, revision_at + interval '1 microsecond')
         WHERE source_id = $1 AND stripe_customer_id = $2
         RETURNING revision_at",
    )
    .bind(source_id)
    .bind(customer)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(revision.unwrap_or(now))
}

/// One writer at a time (a repeated or overlapping run waits).
async fn lock(tx: &mut Tx) -> Result<(), RevenueError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('revenue.ledger'))")
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

#[async_trait]
impl AfterPublish for LedgerDiff {
    async fn run(&self, deps: &RevenueDeps, build: &PublishTarget) -> Result<(), RevenueError> {
        let ch = deps.clickhouse.as_ref().ok_or_else(|| {
            tracing::error!("the revenue ledger needs [clickhouse]");
            RevenueError::Unavailable
        })?;
        let database = format!("`{}`", build.database);
        let movement_rows = ch
            .client()
            .query_raw(&code(MOVEMENTS).replace("${build}", &database))
            .fetch_all::<MovementRow>()
            .await
            .map_err(|e| unavailable(ch.map_error(&e)))?;
        let customer_rows = ch
            .client()
            .query_raw(&code(CUSTOMERS).replace("${build}", &database))
            .fetch_all::<CustomerRow>()
            .await
            .map_err(|e| unavailable(ch.map_error(&e)))?;
        self.apply(deps, build, movement_rows, customer_rows).await
    }
}

impl LedgerDiff {
    /// Diffs the build's rows (already read from the marts) with the ledger and writes the
    /// difference. [`AfterPublish::run`] reads the marts and calls this; tests call it directly.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the database fails.
    #[doc(hidden)]
    pub async fn apply(
        &self,
        deps: &RevenueDeps,
        build: &PublishTarget,
        movement_rows: Vec<MovementRow>,
        customer_rows: Vec<CustomerRow>,
    ) -> Result<(), RevenueError> {
        let run = Run {
            deps,
            cx: Ctx::system("revenue.ledger", deps.clock.clone()),
            chunk: self.chunk,
            read_page: self.read_page,
        };
        let sources = run.sources().await?;
        let built = built_movements(movement_rows, &sources)?;
        let states = built_states(customer_rows, &built, &sources)?;
        // Short read transactions, all rolled back before any write or event work.
        let (stored, baseline) = run.load_movements(&built, build.id).await?;
        let window = i64::from(deps.settings.get(&RECORDED_WINDOW_DAYS));
        let ops = diff_movements(&built, &stored, &baseline, deps.clock.now(), window);
        let stored_states = run.load_states(&states).await?;
        let state_ops = diff_states(states, &stored_states);
        let links = run.load_links(&ops, &state_ops).await?;
        run.write_movements(&ops, build, &links).await?;
        run.write_states(&state_ops, build, &links).await?;
        tracing::info!(
            build = build.number,
            movements = ops.len(),
            customers = state_ops.len(),
            "revenue ledger updated"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(epoch: i64) -> Timestamp {
        timestamp(epoch).unwrap()
    }

    fn built(id: &str, kind: &str, delta: i64, effective: i64) -> Built {
        let mut b = Built {
            source: Uuid::from_u128(1),
            source_key: "demo".into(),
            customer: "cus_DT7cUnit".into(),
            id: id.into(),
            kind: kind.into(),
            delta,
            before: 0,
            after: delta,
            currency: "usd".into(),
            effective: at(effective),
            interval: Some("month".into()),
            inferred: false,
            plan: String::new(),
            hash: String::new(),
        };
        b.hash = content_hash(&b);
        b
    }

    fn stored(b: &Built, build: Uuid, live: bool) -> Stored {
        Stored {
            customer: b.customer.clone(),
            kind: b.kind.clone(),
            before: b.before,
            currency: b.currency.clone(),
            effective: b.effective,
            interval: b.interval.clone(),
            inferred: b.inferred,
            hash: b.hash.clone(),
            live,
            revision: at(1_000),
            first_build: build,
        }
    }

    /// The per-source first-build baseline the grouped statement computes, from rows in memory.
    fn baseline_of(rows: &HashMap<(Uuid, String), Stored>, build: Uuid) -> BTreeMap<Uuid, bool> {
        let mut baseline = BTreeMap::new();
        for ((source, _), row) in rows {
            let first = baseline.entry(*source).or_insert(true);
            if row.first_build != build {
                *first = false;
            }
        }
        baseline
    }

    const DAY: i64 = 86_400;

    #[test]
    fn the_movement_id_follows_the_cause_and_ignores_label_time_and_amounts() {
        let a = movement_id(
            "demo",
            "cus_DT7cUnit",
            "sub_DT7cUnit",
            "line:in_1:il_1::cycle_state",
        );
        assert_eq!(
            a,
            movement_id(
                "demo",
                "cus_DT7cUnit",
                "sub_DT7cUnit",
                "line:in_1:il_1::cycle_state"
            )
        );
        assert_ne!(
            a,
            movement_id(
                "demo",
                "cus_DT7cUnit",
                "sub_DT7cUnit",
                "line:in_1:il_2::cycle_state"
            )
        );
        assert_ne!(
            a,
            movement_id(
                "demo",
                "cus_DT7cOther",
                "sub_DT7cUnit",
                "line:in_1:il_1::cycle_state"
            )
        );
        assert!(a.starts_with("mv_") && a.len() == 43);
    }

    #[test]
    fn two_events_of_one_cause_get_distinct_ids_in_a_stable_order() {
        let row = |ts: i64| MovementRow {
            source_key: "demo".into(),
            stripe_customer_id: "cus_DT7cUnit".into(),
            subscription_id: "sub_DT7cUnit".into(),
            origin: "override:ovr_DT7c1".into(),
            effective_epoch: ts,
            kind: "contraction".into(),
            mrr_delta_cents: -100,
            mrr_before_cents: 500,
            mrr_after_cents: 400,
            billing_interval: "month".into(),
            plan_key: String::new(),
            currency: "usd".into(),
            inferred: 0,
        };
        let sources = HashMap::from([("demo".to_owned(), Uuid::from_u128(1))]);
        let out = built_movements(vec![row(10), row(20)], &sources).unwrap();
        assert_eq!(out.len(), 2);
        assert_ne!(out[0].id, out[1].id);
        assert_eq!(
            out[0].id,
            movement_id("demo", "cus_DT7cUnit", "sub_DT7cUnit", "override:ovr_DT7c1")
        );
        assert_eq!(
            out[1].id,
            movement_id(
                "demo",
                "cus_DT7cUnit",
                "sub_DT7cUnit",
                "override:ovr_DT7c1#2"
            )
        );
    }

    #[test]
    fn the_diff_classifies_every_case_and_never_alerts_on_history() {
        let now = at(100 * DAY);
        let (old_build, this_build) = (Uuid::from_u128(10), Uuid::from_u128(11));
        let known = built("mv_known", "expansion", 100, 50 * DAY);
        let amended = built("mv_amended", "expansion", 100, 50 * DAY);
        let gone = built("mv_gone", "churn", -500, 60 * DAY);
        let back = built("mv_back", "new", 300, 61 * DAY);
        let rows = HashMap::from([
            (
                (known.source, known.id.clone()),
                stored(&known, old_build, true),
            ),
            (
                (amended.source, amended.id.clone()),
                stored(&amended, old_build, true),
            ),
            (
                (gone.source, gone.id.clone()),
                stored(&gone, old_build, true),
            ),
            (
                (back.source, back.id.clone()),
                stored(&back, old_build, false),
            ),
        ]);
        let mut amended_now = amended.clone();
        amended_now.delta = 150;
        amended_now.hash = content_hash(&amended_now);
        let fresh_recent = built("mv_recent", "new", 900, 99 * DAY);
        let fresh_old = built("mv_old", "new", 900, 10 * DAY);
        let current = vec![
            known.clone(),
            amended_now,
            back.clone(),
            fresh_recent,
            fresh_old,
        ];
        let ops = diff_movements(&current, &rows, &baseline_of(&rows, this_build), now, 7);
        let notice = |id: &str| ops.iter().find(|o| o.id == id).map(|o| o.notice);
        assert_eq!(notice("mv_known"), None);
        assert_eq!(
            notice("mv_amended"),
            Some(Notice::Restated(RestatementChange::Corrected))
        );
        assert_eq!(
            notice("mv_gone"),
            Some(Notice::Restated(RestatementChange::Retracted))
        );
        assert_eq!(
            notice("mv_back"),
            Some(Notice::Restated(RestatementChange::Corrected))
        );
        assert_eq!(notice("mv_recent"), Some(Notice::Recorded));
        assert_eq!(
            notice("mv_old"),
            Some(Notice::Restated(RestatementChange::Added))
        );
        let retraction = ops.iter().find(|o| o.id == "mv_gone").unwrap();
        assert_eq!((retraction.delta, retraction.after), (0, retraction.before));
        assert!(retraction.retract);
    }

    #[test]
    fn a_ledger_holding_only_this_build_is_still_the_first_build() {
        let now = at(100 * DAY);
        let this_build = Uuid::from_u128(11);
        let done = built("mv_done", "new", 100, 99 * DAY);
        let rows = HashMap::from([(
            (done.source, done.id.clone()),
            stored(&done, this_build, true),
        )]);
        let late = built("mv_late", "new", 100, 99 * DAY);
        let ops = diff_movements(
            &[done, late],
            &rows,
            &baseline_of(&rows, this_build),
            now,
            7,
        );
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].notice, Notice::Restated(RestatementChange::Added));
    }

    #[test]
    fn revisions_never_stand_still() {
        let now = at(1_000);
        assert_eq!(next_revision(now, None), now);
        assert_eq!(next_revision(now, Some(at(10))), now);
        let ahead = next_revision(now, Some(now));
        assert_eq!(
            ahead.as_jiff(),
            now.as_jiff() + jiff::SignedDuration::from_micros(1)
        );
    }
}
