//! The ledger publish writes a chunk with a constant number of statements and reads no table
//! whole (audit P13). Needs no ClickHouse: the diff is fed the build's rows directly. Results equal
//! the earlier per-row writer, kept below as literal SQL, and the outbox rows equal what per-event
//! `emit` wrote.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_revenue::raw::SourceRef;
use wrapt_revenue::{
    CustomerRow, L8_THRESHOLD_CENTS, LedgerDiff, MovementRow, PublishTarget, movement_id,
};
use wrapt_revenue_api::{
    BillingInterval, CustomerMrrChangedV1, MovementRecordedV1, MovementRestatedV1, MovementType,
    RestatementChange,
};
use wrapt_testkit::statements::capture;

use crate::support::World;

const DAY: i64 = 86_400;
const NOW: &str = "2026-10-20T12:00:00Z";
const PROJECT: &str = "01930000-0000-7000-8000-00000000de01";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn now_epoch() -> i64 {
    at(NOW).as_jiff().as_second()
}

/// A source with a fixed id, so two worlds are comparable row for row.
async fn fixed_source(w: &World, n: u128, key: &str) -> SourceRef {
    let id = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0000 + n);
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
         VALUES ($1, $2, $2, $3, $4, '2024-11-20.acacia', 'usd', 'UTC', $5)",
    )
    .bind(id)
    .bind(key)
    .bind(Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0001_0000 + n))
    .bind(format!("acct_DT7cStmt{key}"))
    .bind(PROJECT.parse::<Uuid>().unwrap())
    .execute(w.test.admin())
    .await
    .unwrap();
    SourceRef {
        id,
        key: key.to_owned(),
    }
}

async fn make_build(w: &World, number: i64) -> PublishTarget {
    let db = format!("stmt_build_{number}");
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, data_through, started_at, models_ok, tests_passed, tests_warned)
         VALUES ($1, $2, $3, 'incremental', 'published', 'dirty', $4, $4, 40, 18, 0)",
    )
    .bind(Uuid::from_u128(0x0190_0000_0000_7000_8000_00b1_0000_0000 + u128::try_from(number).unwrap()))
    .bind(number)
    .bind(&db)
    .bind(at(NOW))
    .execute(w.test.admin())
    .await
    .unwrap();
    wrapt_revenue::Publisher::new(w.deps.clone())
        .target(number)
        .await
        .unwrap()
}

/// The warehouse id of a source (the key the build rows carry).
async fn warehouse_id(w: &World, s: &SourceRef) -> String {
    sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
        .bind(s.id)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

/// What an item does at the compared build.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cat {
    /// In every build, unchanged.
    Unchanged,
    /// Changes in build 3.
    Corrected,
    /// In builds 1 and 2, gone in build 3.
    Retracted,
    /// In build 1, gone in build 2, back in build 3.
    Reactivated,
    /// First seen in build 3.
    New,
}

#[derive(Clone)]
struct Item {
    i: usize,
    cat: Cat,
    source: usize,
}

fn items(n: usize) -> Vec<Item> {
    (0..n)
        .map(|i| Item {
            i,
            cat: match i % 5 {
                0 => Cat::Unchanged,
                1 => Cat::Corrected,
                2 => Cat::Retracted,
                3 => Cat::Reactivated,
                _ => Cat::New,
            },
            source: i % 2,
        })
        .collect()
}

fn customer(item: &Item) -> String {
    format!("cus_DT7cStmt{:03}", item.i)
}

fn origin(item: &Item) -> String {
    format!("line:in_{:03}:il_1::cycle_state", item.i)
}

fn subscription(item: &Item) -> String {
    format!("sub_DT7cStmt{:03}", item.i)
}

fn amount(item: &Item, build: u8) -> i64 {
    100 + 10 * item.i as i64 + i64::from(item.cat == Cat::Corrected && build == 3)
}

fn effective(item: &Item) -> i64 {
    match item.cat {
        // A new movement inside the recorded window (7 days) and one outside it.
        Cat::New if item.i.is_multiple_of(2) => now_epoch() - DAY,
        Cat::New => now_epoch() - 30 * DAY,
        _ => now_epoch() - 20 * DAY,
    }
}

fn in_build(item: &Item, build: u8) -> bool {
    matches!(
        (item.cat, build),
        (Cat::New, 3)
            | (Cat::Unchanged | Cat::Corrected, _)
            | (Cat::Retracted, 1 | 2)
            | (Cat::Reactivated, 1 | 3)
    )
}

fn keys(w_keys: &[String; 2], item: &Item) -> String {
    w_keys[item.source].clone()
}

fn movement_rows(w_keys: &[String; 2], all: &[Item], build: u8) -> Vec<MovementRow> {
    all.iter()
        .filter(|it| in_build(it, build))
        .map(|it| MovementRow {
            source_key: keys(w_keys, it),
            stripe_customer_id: customer(it),
            subscription_id: subscription(it),
            origin: origin(it),
            effective_epoch: effective(it),
            kind: "new".into(),
            mrr_delta_cents: amount(it, build),
            mrr_before_cents: 0,
            mrr_after_cents: amount(it, build),
            billing_interval: "month".into(),
            plan_key: String::new(),
            currency: "usd".into(),
            inferred: 0,
        })
        .collect()
}

fn customer_rows(w_keys: &[String; 2], all: &[Item], build: u8) -> Vec<CustomerRow> {
    all.iter()
        .filter(|it| in_build(it, build))
        .map(|it| CustomerRow {
            source_key: keys(w_keys, it),
            stripe_customer_id: customer(it),
            mrr_cents: amount(it, build),
            status: "paying".into(),
            seats: it.i as i64 + 1,
            currency: "usd".into(),
        })
        .collect()
}

struct Fixture {
    w: World,
    sources: [SourceRef; 2],
    wh: [String; 2],
    all: Vec<Item>,
}

async fn fixture(n: usize) -> Fixture {
    let w = World::new().await;
    let sources = [
        fixed_source(&w, 1, "stmta").await,
        fixed_source(&w, 2, "stmtb").await,
    ];
    let wh = [
        warehouse_id(&w, &sources[0]).await,
        warehouse_id(&w, &sources[1]).await,
    ];
    // One linked customer, so events carry refs.
    let all = items(n);
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, company_id, company_key, company_method)
         VALUES ($1, $2, $3, 'A-1', 'manual', $4, 'C-9', 'manual')",
    )
    .bind(Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0002_0001))
    .bind(sources[1].id)
    .bind(customer(&all[1]))
    .bind(Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0003_0001))
    .execute(w.test.admin())
    .await
    .unwrap();
    Fixture {
        w,
        sources,
        wh,
        all,
    }
}

impl Fixture {
    fn rows(&self, build: u8) -> (Vec<MovementRow>, Vec<CustomerRow>) {
        (
            movement_rows(&self.wh, &self.all, build),
            customer_rows(&self.wh, &self.all, build),
        )
    }

    async fn apply(&self, diff: LedgerDiff, build: u8) {
        let target = make_build_once(&self.w, i64::from(build)).await;
        let (m, c) = self.rows(build);
        diff.apply(&self.w.deps, &target, m, c).await.unwrap();
    }

    /// Builds 1 and 2 with the real code; build 3 is the one compared.
    async fn history(&self) {
        self.apply(LedgerDiff::with_chunk(100_000), 1).await;
        self.apply(LedgerDiff::with_chunk(100_000), 2).await;
    }
}

async fn make_build_once(w: &World, number: i64) -> PublishTarget {
    make_build(w, number).await
}

fn is_write(s: &str) -> bool {
    let t = s.trim_start().to_ascii_uppercase();
    t.starts_with("INSERT") || t.starts_with("UPDATE") || t.starts_with("DELETE")
}

fn is_control(s: &str) -> bool {
    let t = s.trim().trim_end_matches(';').trim();
    t.eq_ignore_ascii_case("COMMIT")
        || t.eq_ignore_ascii_case("ROLLBACK")
        || t.eq_ignore_ascii_case("BEGIN")
}

async fn statements(f: &Fixture, diff: LedgerDiff, build: u8) -> Vec<String> {
    let target = make_build_once(&f.w, i64::from(build)).await;
    let (m, c) = f.rows(build);
    let cap = capture();
    diff.apply(&f.w.deps, &target, m, c).await.unwrap();
    cap.finish()
        .into_iter()
        .filter(|s| !is_control(s))
        .collect()
}

#[tokio::test]
async fn a_chunk_costs_the_same_statements_for_5_and_for_50_rows() {
    let small = fixture(5).await;
    small.history().await;
    let small_statements = statements(&small, LedgerDiff::with_chunk(100_000), 3).await;
    let large = fixture(50).await;
    large.history().await;
    let large_statements = statements(&large, LedgerDiff::with_chunk(100_000), 3).await;
    assert_eq!(
        small_statements.len(),
        large_statements.len(),
        "5 rows:\n{}\n\n50 rows:\n{}",
        small_statements.join("\n--\n"),
        large_statements.join("\n--\n")
    );
    assert!(
        large_statements.iter().any(|s| is_write(s)),
        "the compared build writes"
    );
}

#[tokio::test]
async fn a_second_publish_of_the_same_input_writes_nothing() {
    for n in [5, 50] {
        let f = fixture(n).await;
        f.history().await;
        f.apply(LedgerDiff::with_chunk(100_000), 3).await;
        // The same rows again, under the same build.
        let target = make_build_once(&f.w, 4).await;
        let (m, c) = f.rows(3);
        let cap = capture();
        LedgerDiff::with_chunk(100_000)
            .apply(&f.w.deps, &target, m, c)
            .await
            .unwrap();
        let all = cap.finish();
        let writes: Vec<_> = all.iter().filter(|s| is_write(s)).collect();
        assert!(writes.is_empty(), "n = {n}: {writes:?}");
        assert!(
            !all.iter().any(|s| s.contains("pg_advisory_xact_lock")),
            "n = {n}: no chunk, no lock"
        );
    }
}

#[tokio::test]
async fn no_read_of_the_ledger_tables_is_unbounded_and_the_lock_comes_first() {
    for chunk in [100_000, 7] {
        let f = fixture(50).await;
        f.history().await;
        let all = statements_with_control(&f, LedgerDiff::with_chunk(chunk), 3).await;
        for s in &all {
            let up = s.to_ascii_uppercase();
            let touches = ["MOVEMENT_LEDGER", "CUSTOMER_STATE", "CUSTOMER_LINK"]
                .iter()
                .any(|t| up.contains(t));
            if touches && up.trim_start().starts_with("SELECT") {
                let bounded = up.contains("UNNEST")
                    || up.contains("ANY(")
                    || up.contains("ANY (")
                    || up.contains("LIMIT");
                let baseline = up.contains("GROUP BY");
                assert!(bounded || baseline, "unbounded read: {s}");
            }
        }
        // In every write chunk (a transaction), the advisory lock precedes the first mutation.
        let mut segment: Vec<&String> = Vec::new();
        let mut chunks = 0;
        for s in &all {
            if is_control(s) {
                if segment.iter().any(|s| mutates_ledger(s)) {
                    chunks += 1;
                    let lock = segment
                        .iter()
                        .position(|s| s.contains("pg_advisory_xact_lock"))
                        .expect("a lock in a write chunk");
                    let first = segment.iter().position(|s| mutates_ledger(s)).unwrap();
                    assert!(lock < first, "lock after mutation: {segment:?}");
                }
                segment.clear();
            } else {
                segment.push(s);
            }
        }
        assert!(
            chunks >= 2,
            "chunk {chunk}: movements and states each write"
        );
    }
}

fn mutates_ledger(s: &str) -> bool {
    let up = s.trim_start().to_ascii_uppercase();
    up.starts_with("INSERT INTO REVENUE.MOVEMENT_LEDGER")
        || up.starts_with("UPDATE REVENUE.MOVEMENT_LEDGER")
        || up.starts_with("INSERT INTO REVENUE.CUSTOMER_STATE")
        || up.starts_with("UPDATE REVENUE.CUSTOMER_STATE")
}

/// As [`statements`], keeping COMMIT and ROLLBACK to split chunks.
async fn statements_with_control(f: &Fixture, diff: LedgerDiff, build: u8) -> Vec<String> {
    let target = make_build_once(&f.w, i64::from(build)).await;
    let (m, c) = f.rows(build);
    let cap = capture();
    diff.apply(&f.w.deps, &target, m, c).await.unwrap();
    cap.finish()
}

// ---- the earlier writer, kept literally -------------------------------------------------------

struct OldOp {
    source: Uuid,
    customer: String,
    id: String,
    amount: i64,
    before: i64,
    effective: Timestamp,
    retract: bool,
    notice: Option<RestatementChange>,
    hash: String,
}

async fn revision(tx: &mut Tx, sql: &'static str, a: Uuid, b: &str, now: Timestamp) -> Timestamp {
    let previous: Option<Timestamp> = sqlx::query_scalar(sql)
        .bind(a)
        .bind(b)
        .fetch_optional(&mut **tx)
        .await
        .unwrap();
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

#[allow(clippy::too_many_arguments)]
async fn old_emit(
    w: &World,
    tx: &mut Tx,
    event_type: &str,
    kind: &str,
    key: &str,
    id: Uuid,
    source: Uuid,
    payload: &impl serde::Serialize,
) {
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM revenue.source WHERE id = $1")
            .bind(source)
            .fetch_one(&mut **tx)
            .await
            .unwrap();
    let acl = AclSnapshot::org()
        .with_classes(DataClassSet::from_iter([DataClass::Revenue]))
        .in_project(project);
    let subject = Subject {
        reference: Ref::External(ExternalRef::new("revenue", &format!("{kind}-{key}")).unwrap()),
        id,
        version: None,
    };
    w.events
        .emit(
            tx,
            EventDraft::new(event_type, subject, payload, acl).unwrap(),
        )
        .await
        .unwrap();
}

async fn links(tx: &mut Tx, source: Uuid, customer: &str) -> (Option<String>, Option<String>) {
    sqlx::query(
        "SELECT account_ref, company_id::text FROM revenue.customer_link
         WHERE valid_to IS NULL AND source_id = $1 AND stripe_customer_id = $2",
    )
    .bind(source)
    .bind(customer)
    .fetch_optional(&mut **tx)
    .await
    .unwrap()
    .map_or((None, None), |r| (r.get(0), r.get(1)))
}

fn stable_uuid(text: &str) -> Uuid {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

/// The earlier `write_movements` and `write_states`, per row, with the ops the diff produces
/// for the compared build by construction of the fixture.
async fn old_writer(f: &Fixture, build: &PublishTarget) {
    let w = &f.w;
    let cx = Ctx::system("revenue.ledger", w.deps.clock.clone());
    let now = w.deps.clock.now();
    let l8 = w.deps.settings.get(&L8_THRESHOLD_CENTS);
    let mut ops: Vec<OldOp> = Vec::new();
    for it in &f.all {
        let src = &f.sources[it.source];
        let id = movement_id(
            &f.wh[it.source],
            &customer(it),
            &subscription(it),
            &origin(it),
        );
        let stored: Option<(String, i64, i64, Timestamp, String)> = sqlx::query_as(
            "SELECT stripe_customer_id, mrr_delta_cents, mrr_before_cents, effective_at, content_hash
             FROM revenue.movement_ledger WHERE source_id = $1 AND movement_id = $2",
        )
        .bind(src.id)
        .bind(&id)
        .fetch_optional(w.test.admin())
        .await
        .unwrap();
        let recent = at(NOW).as_jiff() - jiff::SignedDuration::from_hours(24 * 7);
        let eff = Timestamp::from_jiff(jiff::Timestamp::from_second(effective(it)).unwrap());
        match it.cat {
            Cat::Unchanged => {}
            Cat::Corrected | Cat::Reactivated => ops.push(OldOp {
                source: src.id,
                customer: customer(it),
                id,
                amount: amount(it, 3),
                before: 0,
                effective: eff,
                retract: false,
                notice: Some(RestatementChange::Corrected),
                hash: String::new(),
            }),
            Cat::New => ops.push(OldOp {
                source: src.id,
                customer: customer(it),
                id,
                amount: amount(it, 3),
                before: 0,
                effective: eff,
                retract: false,
                notice: if eff.as_jiff() >= recent {
                    None
                } else {
                    Some(RestatementChange::Added)
                },
                hash: String::new(),
            }),
            Cat::Retracted => {
                let (cust, _delta, before, effective_at, hash) = stored.unwrap();
                ops.push(OldOp {
                    source: src.id,
                    customer: cust,
                    id,
                    amount: 0,
                    before,
                    effective: effective_at,
                    retract: true,
                    notice: Some(RestatementChange::Retracted),
                    hash,
                });
            }
        }
    }
    ops.sort_by(|a, b| (a.source, &a.id).cmp(&(b.source, &b.id)));
    let mut tx = Tx::begin(&w.deps.db, wrapt_db::Schema::new("revenue"), &cx)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('revenue.ledger'))")
        .execute(&mut *tx)
        .await
        .unwrap();
    for op in &ops {
        let rev = revision(
            &mut tx,
            "SELECT revision_at FROM revenue.movement_ledger WHERE source_id = $1 AND movement_id = $2",
            op.source,
            &op.id,
            now,
        )
        .await;
        let (account_ref, company_ref) = links(&mut tx, op.source, &op.customer).await;
        if op.retract {
            sqlx::query(
                "UPDATE revenue.movement_ledger SET state = 'retracted', revision_at = $3, last_build = $4
                 WHERE source_id = $1 AND movement_id = $2",
            )
            .bind(op.source)
            .bind(&op.id)
            .bind(rev)
            .bind(build.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        } else {
            sqlx::query(
                "INSERT INTO revenue.movement_ledger (source_id, movement_id, stripe_customer_id, kind,
                    mrr_delta_cents, mrr_before_cents, mrr_after_cents, currency, effective_at,
                    billing_interval, inferred, content_hash, state, revision_at, first_build, last_build)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'live', $13, $14, $14)
                 ON CONFLICT (source_id, movement_id) DO UPDATE SET kind = EXCLUDED.kind,
                    mrr_delta_cents = EXCLUDED.mrr_delta_cents, mrr_before_cents = EXCLUDED.mrr_before_cents,
                    mrr_after_cents = EXCLUDED.mrr_after_cents, currency = EXCLUDED.currency,
                    effective_at = EXCLUDED.effective_at, billing_interval = EXCLUDED.billing_interval,
                    inferred = EXCLUDED.inferred, content_hash = EXCLUDED.content_hash, state = 'live',
                    revision_at = EXCLUDED.revision_at, last_build = EXCLUDED.last_build",
            )
            .bind(op.source)
            .bind(&op.id)
            .bind(&op.customer)
            .bind("new")
            .bind(op.amount)
            .bind(op.before)
            .bind(op.amount)
            .bind("usd")
            .bind(op.effective)
            .bind(Some("month".to_owned()))
            .bind(false)
            .bind(content_hash_of(op))
            .bind(rev)
            .bind(build.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        let subject_id = stable_uuid(&format!("{}|{}", op.source, op.id));
        match op.notice {
            None => {
                old_emit(
                    w,
                    &mut tx,
                    "revenue.movement.recorded",
                    "movement",
                    &op.id,
                    subject_id,
                    op.source,
                    &MovementRecordedV1 {
                        source_id: op.source,
                        stripe_customer_id: op.customer.clone(),
                        account_ref,
                        company_ref,
                        movement_id: op.id.clone(),
                        movement_type: MovementType::New,
                        mrr_delta_cents: op.amount,
                        mrr_before_cents: op.before,
                        mrr_after_cents: if op.retract { op.before } else { op.amount },
                        currency: "usd".into(),
                        effective_at: op.effective,
                        billing_interval: Some(BillingInterval::Month),
                        inferred: false,
                        revision_at: rev,
                        l8_threshold_cents: Some(l8),
                    },
                )
                .await;
            }
            Some(change) => {
                old_emit(
                    w,
                    &mut tx,
                    "revenue.movement.restated",
                    "movement",
                    &op.id,
                    subject_id,
                    op.source,
                    &MovementRestatedV1 {
                        change,
                        source_id: op.source,
                        stripe_customer_id: op.customer.clone(),
                        account_ref,
                        company_ref,
                        movement_id: op.id.clone(),
                        movement_type: MovementType::New,
                        mrr_delta_cents: op.amount,
                        mrr_before_cents: op.before,
                        mrr_after_cents: if op.retract { op.before } else { op.amount },
                        currency: "usd".into(),
                        effective_at: op.effective,
                        billing_interval: Some(BillingInterval::Month),
                        inferred: false,
                        revision_at: rev,
                    },
                )
                .await;
            }
        }
    }
    tx.commit().await.unwrap();

    // States: built customers that changed in build order, then the cleared ones sorted.
    struct StateOp {
        source: Uuid,
        customer: String,
        mrr: i64,
        status: String,
        seats: Option<i64>,
        paying_since: Option<Timestamp>,
        currency: String,
        before: i64,
    }
    let mut state_ops = Vec::new();
    let mut cleared = Vec::new();
    for it in &f.all {
        let src = &f.sources[it.source];
        let stored: Option<(i64,)> = sqlx::query_as(
            "SELECT mrr_cents FROM revenue.customer_state WHERE source_id = $1 AND stripe_customer_id = $2",
        )
        .bind(src.id)
        .bind(customer(it))
        .fetch_optional(w.test.admin())
        .await
        .unwrap();
        if in_build(it, 3) {
            let mrr = amount(it, 3);
            if stored.is_some_and(|s| s.0 == mrr) {
                continue;
            }
            state_ops.push(StateOp {
                source: src.id,
                customer: customer(it),
                mrr,
                status: "paying".into(),
                seats: Some(it.i as i64 + 1),
                paying_since: Some(Timestamp::from_jiff(
                    jiff::Timestamp::from_second(effective(it)).unwrap(),
                )),
                currency: "usd".into(),
                before: stored.map_or(0, |s| s.0),
            });
        } else if let Some((mrr,)) = stored.filter(|s| s.0 != 0) {
            let (seats, since): (Option<i64>, Option<Timestamp>) = sqlx::query_as(
                "SELECT seats, paying_since FROM revenue.customer_state WHERE source_id = $1 AND stripe_customer_id = $2",
            )
            .bind(src.id)
            .bind(customer(it))
            .fetch_one(w.test.admin())
            .await
            .unwrap();
            cleared.push(StateOp {
                source: src.id,
                customer: customer(it),
                mrr: 0,
                status: "churned".into(),
                seats,
                paying_since: since,
                currency: "usd".into(),
                before: mrr,
            });
        }
    }
    cleared.sort_by(|a, b| (a.source, &a.customer).cmp(&(b.source, &b.customer)));
    state_ops.extend(cleared);
    let mut tx = Tx::begin(&w.deps.db, wrapt_db::Schema::new("revenue"), &cx)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('revenue.ledger'))")
        .execute(&mut *tx)
        .await
        .unwrap();
    for op in &state_ops {
        let rev = revision(
            &mut tx,
            "SELECT revision_at FROM revenue.customer_state WHERE source_id = $1 AND stripe_customer_id = $2",
            op.source,
            &op.customer,
            now,
        )
        .await;
        sqlx::query(
            "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, plan,
                billing_interval, seats, paying_since, currency, revision_at, last_build)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (source_id, stripe_customer_id) DO UPDATE SET mrr_cents = EXCLUDED.mrr_cents,
                status = EXCLUDED.status, plan = EXCLUDED.plan, billing_interval = EXCLUDED.billing_interval,
                seats = EXCLUDED.seats, paying_since = EXCLUDED.paying_since, currency = EXCLUDED.currency,
                revision_at = EXCLUDED.revision_at, last_build = EXCLUDED.last_build",
        )
        .bind(op.source)
        .bind(&op.customer)
        .bind(op.mrr)
        .bind(&op.status)
        .bind(None::<String>)
        .bind(Some("month".to_owned()))
        .bind(op.seats)
        .bind(op.paying_since)
        .bind(&op.currency)
        .bind(rev)
        .bind(build.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        let (account_ref, company_ref) = links(&mut tx, op.source, &op.customer).await;
        old_emit(
            w,
            &mut tx,
            "revenue.customer.mrr_changed",
            "customer",
            &op.customer,
            stable_uuid(&format!("{}|{}", op.source, op.customer)),
            op.source,
            &CustomerMrrChangedV1 {
                source_id: op.source,
                stripe_customer_id: op.customer.clone(),
                account_ref,
                company_ref,
                mrr_before_cents: op.before,
                mrr_after_cents: op.mrr,
                currency: op.currency.clone(),
                status: op.status.clone(),
                plan: None,
                billing_interval: Some(BillingInterval::Month),
                seats: op.seats,
                paying_since: op.paying_since,
                revision_at: rev,
            },
        )
        .await;
    }
    tx.commit().await.unwrap();
}

/// The stored content hash the real writer computes for a built row of this fixture.
fn content_hash_of(op: &OldOp) -> String {
    use sha2::{Digest, Sha256};
    if op.retract {
        return op.hash.clone();
    }
    let text = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        "new",
        op.effective.as_jiff().as_second(),
        op.amount,
        0,
        op.amount,
        "usd",
        "month",
        false
    );
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn dump(w: &World) -> (Vec<String>, Vec<String>, Vec<Value>) {
    let ledger = sqlx::query_scalar(
        "SELECT concat_ws('|', source_id, movement_id, stripe_customer_id, kind, mrr_delta_cents, mrr_before_cents,
                mrr_after_cents, currency, effective_at, billing_interval, inferred, content_hash, state, revision_at,
                (SELECT number FROM revenue.build WHERE id = first_build),
                (SELECT number FROM revenue.build WHERE id = last_build))
         FROM revenue.movement_ledger l ORDER BY source_id, movement_id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let states = sqlx::query_scalar(
        "SELECT concat_ws('|', source_id, stripe_customer_id, mrr_cents, status, plan, billing_interval, seats,
                paying_since, currency, revision_at, (SELECT number FROM revenue.build WHERE id = last_build))
         FROM revenue.customer_state ORDER BY source_id, stripe_customer_id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let outbox = sqlx::query_scalar(
        "SELECT jsonb_build_object('type', type, 'subject_ref', subject_ref, 'subject_id', subject_id,
                'payload', payload, 'acl', acl, 'module', module, 'schema_version', schema_version)
         FROM events.outbox WHERE type LIKE 'revenue.%' ORDER BY id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    (ledger, states, outbox)
}

#[tokio::test]
async fn the_set_based_writer_equals_the_per_row_writer() {
    for n in [5, 50] {
        let new = fixture(n).await;
        new.history().await;
        let old = fixture(n).await;
        old.history().await;
        // Both worlds hold the same history.
        assert_eq!(dump(&new.w).await, dump(&old.w).await, "history, n = {n}");

        new.apply(LedgerDiff::with_chunk(100_000), 3).await;
        let target = make_build_once(&old.w, 3).await;
        old_writer(&old, &target).await;

        let (nl, ns, no) = dump(&new.w).await;
        let (ol, os, oo) = dump(&old.w).await;
        assert_eq!(nl, ol, "ledger rows, n = {n}");
        assert_eq!(ns, os, "customer states, n = {n}");
        assert_eq!(no.len(), oo.len(), "outbox rows, n = {n}");
        assert_eq!(no, oo, "outbox rows, n = {n}");
        assert!(no.len() > 2 * n, "the fixture writes events");
        // The multi-chunk path writes the same too.
        let chunked = fixture(n).await;
        chunked.history().await;
        chunked.apply(LedgerDiff::with_chunk(3), 3).await;
        let (cl, cs, co) = dump(&chunked.w).await;
        assert_eq!((cl, cs), (ol, os), "chunked rows, n = {n}");
        assert_eq!(co.len(), oo.len());
    }
}

#[tokio::test]
async fn a_stored_customer_absent_from_the_build_is_cleared_with_an_event() {
    for others in [1, 50] {
        let f = fixture(others + 1).await;
        let sources = &f.sources;
        let _ = sources;
        // Build 1: everyone (builds with the unchanged category only: use build 1 rows).
        f.apply(LedgerDiff::with_chunk(100_000), 1).await;
        let before: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
            "SELECT stripe_customer_id, mrr_cents FROM revenue.customer_state",
        )
        .fetch_all(f.w.test.admin())
        .await
        .unwrap()
        .into_iter()
        .collect();
        assert!(before.contains_key(&customer(&f.all[0])) && before.len() > others / 2);
        // Build 2: the same movements, but the customer rows of item 0 are gone (excluded).
        let target = make_build_once(&f.w, 2).await;
        let (m, mut c) = f.rows(1);
        let gone = customer(&f.all[0]);
        c.retain(|r| r.stripe_customer_id != gone);
        let changed_before = f.w.events_of("revenue.customer.mrr_changed").await.len();
        LedgerDiff::with_chunk(100_000)
            .apply(&f.w.deps, &target, m, c)
            .await
            .unwrap();
        let (mrr, status): (i64, String) = sqlx::query_as(
            "SELECT mrr_cents, status FROM revenue.customer_state WHERE stripe_customer_id = $1",
        )
        .bind(&gone)
        .fetch_one(f.w.test.admin())
        .await
        .unwrap();
        assert_eq!((mrr, status.as_str()), (0, "churned"), "others = {others}");
        let events = f.w.events_of("revenue.customer.mrr_changed").await;
        assert_eq!(events.len(), changed_before + 1);
        let last = events.last().unwrap();
        assert_eq!(last["stripe_customer_id"], gone.as_str());
        assert_eq!(last["mrr_after_cents"], 0);
        assert_eq!(last["mrr_before_cents"], before[&gone]);
        let untouched: i64 =
            sqlx::query_scalar("SELECT count(*) FROM revenue.customer_state WHERE mrr_cents <> 0")
                .fetch_one(f.w.test.admin())
                .await
                .unwrap();
        assert!(untouched >= 1);
    }
}

/// Scan pages of the ledger reads: the keyset-paged statements (they carry a `LIMIT`).
fn scans_of(statements: &[String], table: &str) -> usize {
    statements
        .iter()
        .filter(|s| {
            let up = s.to_ascii_uppercase();
            up.trim_start().starts_with("SELECT") && up.contains(table) && up.contains("LIMIT")
        })
        .count()
}

#[tokio::test]
async fn the_keyset_scans_continue_across_read_pages() {
    // 100 items: 20 are live in the ledger and absent from build 3 (retracted), and their
    // customers hold revenue the build no longer has (cleared); the rest are present.
    let paged = fixture(100).await;
    paged.history().await;
    let whole = fixture(100).await;
    whole.history().await;

    let page_statements =
        statements(&paged, LedgerDiff::with_chunk(100_000).with_read_page(3), 3).await;
    let whole_statements = statements(&whole, LedgerDiff::with_chunk(100_000), 3).await;

    // A dropped second page would leave one scan statement per table; with pages of 3 there are
    // many, with the default page exactly one.
    for table in ["MOVEMENT_LEDGER", "CUSTOMER_STATE"] {
        assert!(
            scans_of(&page_statements, table) > 1,
            "{table}: the scan did not continue past the first page"
        );
        assert_eq!(scans_of(&whole_statements, table), 1, "{table}");
    }

    let (pl, ps, po) = dump(&paged.w).await;
    let (wl, ws, wo) = dump(&whole.w).await;
    assert_eq!(pl, wl, "ledger rows");
    assert_eq!(ps, ws, "customer states");
    assert_eq!(po, wo, "outbox rows");
    let retracted = wl.iter().filter(|r| r.contains("|retracted|")).count();
    assert!(
        retracted >= 20,
        "the fixture retracts 20 live rows: {retracted}"
    );
    let cleared = ws.iter().filter(|r| r.contains("|churned|")).count();
    assert!(cleared >= 20, "the fixture clears 20 customers: {cleared}");
}
