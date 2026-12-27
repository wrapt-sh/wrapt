//! The raw writer's batch claim (plan `db-revenue-ingest-claim`): no Postgres transaction is open
//! while ClickHouse is called, an erasure or a purge cannot pass an in-flight batch, and a batch
//! that died is recovered once. Each test needs `WRAPT_TEST_CLICKHOUSE_*` (skipped without it).
//!
//! The tests describe the designed behaviour: the `revenue.raw_batch` claim table, query ids
//! `revenue-raw-<batch>-<table>`, the `revenue.raw_batch` pending store of the erasure, the purge
//! failure "a raw write is in flight", the flush reconciliation and children-first inserts.
//! Tables that do not exist yet are read with runtime queries.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_integrations_api::stripe::StripeObjectKind;
use wrapt_plugins_api::PurgeFailure;
use wrapt_privacy_api::{EraseMode, EraseReport, PrivacyHandler};
use wrapt_revenue::raw::columns::{FetchReason, Provenance, RawRow, extract};
use wrapt_revenue::raw::{RawWriter, SourceRef, Table, WriteError, WriteHooks};
use wrapt_revenue_api::RevenueCatalog;

use crate::archive::{flush, lines};
use crate::catalog::{CHANGED, changes, pid, price};
use crate::drift::{seed, sweep};
use crate::fetch::{advance, connect, latest, now_secs};
use crate::privacy::{handler, pcx, subject};
use crate::support::{Ch, Gate, Options, World};

const BOUND: Duration = Duration::from_secs(30);

macro_rules! world {
    ($name:literal, $options:expr) => {
        match World::with_options($name, $options).await {
            Some(w) => w,
            None => return,
        }
    };
}

fn insert_gate(gate: &Arc<Gate>) -> Options {
    Options {
        insert_gate: Some(gate.clone()),
        ..Options::default()
    }
}

fn complete_gate(gate: &Arc<Gate>) -> Options {
    Options {
        complete_gate: Some(gate.clone()),
        ..Options::default()
    }
}

/// Awaits `f` for at most 30 s; a timeout is a test failure.
async fn bounded<F: Future>(what: &str, f: F) -> F::Output {
    match tokio::time::timeout(BOUND, f).await {
        Ok(out) => out,
        Err(_) => panic!("{what} did not finish within 30 s"),
    }
}

/// As [`bounded`], but a timeout is a value (so a test can clean up before it fails).
async fn within<F: Future>(f: F) -> Option<F::Output> {
    tokio::time::timeout(BOUND, f).await.ok()
}

fn prov(w: &World, offset_ms: i64) -> Provenance {
    Provenance {
        fetched_at_ms: w.clock_now().as_jiff().as_millisecond() + offset_ms,
        reason: FetchReason::Webhook,
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
    }
}

fn customer_json(id: &str, email: &str) -> Value {
    json!({"id": id, "object": "customer", "created": 1_790_000_000,
           "email": email, "name": "Claim Example", "metadata": {}})
}

fn customer_row(w: &World, source: &SourceRef, id: &str, email: &str) -> RawRow {
    extract(
        Table::Customers,
        &source.key,
        &customer_json(id, email).to_string(),
        &prov(w, 0),
        false,
    )
    .unwrap()
}

fn price_row(w: &World, source: &SourceRef) -> RawRow {
    extract(
        Table::Prices,
        &source.key,
        &price(1).to_string(),
        &prov(w, 0),
        false,
    )
    .unwrap()
}

type Write = JoinHandle<Result<usize, WriteError>>;

fn spawn_write(w: &World, source: &SourceRef, rows: Vec<RawRow>) -> Write {
    spawn_with(w.deps.writer(), w, source, rows)
}

fn spawn_with(writer: RawWriter, w: &World, source: &SourceRef, rows: Vec<RawRow>) -> Write {
    let cx = w.system_cx();
    let source = source.clone();
    tokio::spawn(async move { writer.write(&cx, &source, rows).await })
}

/// Arms the gate, starts the write and returns once it is held.
async fn hold(w: &World, gate: &Arc<Gate>, source: &SourceRef, rows: Vec<RawRow>) -> Write {
    gate.arm();
    let handle = spawn_write(w, source, rows);
    bounded("the write reaching its gate", gate.wait_entered()).await;
    handle
}

async fn join(what: &str, handle: Write) -> Result<usize, WriteError> {
    bounded(what, handle).await.unwrap()
}

async fn crash(handle: Write) {
    handle.abort();
    let _ = bounded("the aborted write", handle).await;
}

async fn pg_count(w: &World, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(w.test.admin())
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

async fn try_count(w: &World, sql: &str) -> Result<i64, String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(w.test.admin())
        .await
        .map_err(|e| e.to_string())
}

async fn claims(w: &World) -> i64 {
    pg_count(w, "SELECT count(*) FROM revenue.raw_batch").await
}

async fn the_batch(w: &World) -> Uuid {
    sqlx::query_scalar("SELECT id FROM revenue.raw_batch")
        .fetch_one(w.test.admin())
        .await
        .unwrap_or_else(|e| panic!("the claim row: {e}"))
}

async fn expire_lease(w: &World) {
    sqlx::query(
        "UPDATE revenue.raw_batch SET lease_until = clock_timestamp() - interval '1 second'",
    )
    .execute(w.test.admin())
    .await
    .unwrap_or_else(|e| panic!("expire the lease: {e}"));
}

async fn dirty(w: &World) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT dirty_since IS NOT NULL FROM revenue.build_state")
        .fetch_optional(w.test.admin())
        .await
        .unwrap()
        .unwrap_or(false)
}

fn ch(w: &World) -> &Ch {
    w.ch.as_ref().unwrap()
}

async fn emails(w: &World, customer: &str) -> Vec<String> {
    let ch = ch(w);
    ch.strings(&format!(
        "SELECT email FROM {}.stripe_customers WHERE id = '{customer}' ORDER BY _fetched_at",
        ch.raw()
    ))
    .await
}

async fn ch_rows(w: &World, table: &str, id: &str) -> u64 {
    let ch = ch(w);
    ch.count(&format!(
        "SELECT count() FROM {}.{table} WHERE id = '{id}'",
        ch.raw()
    ))
    .await
}

/// Every row of the customer holds the pseudonym, never the clear email (polls the mutation, at
/// most 100 times).
async fn wait_pseudonymised(w: &World, customer: &str, email: &str) -> bool {
    for _ in 0..100 {
        let rows = emails(w, customer).await;
        if !rows.is_empty()
            && rows
                .iter()
                .all(|e| e.starts_with("erased:") && !e.contains(email))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// Erases and re-runs until nothing is pending (at most 300 runs, each bounded).
async fn erase_done(w: &World, ids: &[&str]) -> Result<(), String> {
    let h = handler(w);
    for _ in 0..300 {
        let report = within(h.erase(&pcx(w), &subject(ids), EraseMode::Pseudonymize))
            .await
            .ok_or("an erase run did not finish within 30 s")?
            .map_err(|e| format!("erase: {e:?}"))?;
        if !report.has_pending() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("the erasure still had pending work after 300 runs".to_owned())
}

fn pending_batch(report: &EraseReport) -> bool {
    report
        .pending
        .iter()
        .any(|p| p.store == "revenue.raw_batch")
}

/// What an older release's erasure does without waiting for a writer: tombstone with a salt, key
/// deleted, mutations marked issued.
async fn old_erasure(w: &World, source: &SourceRef, customer: &str) {
    crate::purge::erase(w, source.id, customer, &[9, 9, 9]).await;
    sqlx::query("DELETE FROM revenue.pii_key WHERE source_id = $1 AND stripe_customer_id = $2")
        .bind(source.id)
        .bind(customer)
        .execute(w.test.admin())
        .await
        .unwrap();
}

// ---- T1 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn the_writer_holds_no_transaction_or_lock_while_clickhouse_is_called() {
    let gate = Gate::new();
    let w = world!("claim_t1", insert_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let cus = "cus_ClaimT1";
    let handle = hold(
        &w,
        &gate,
        &source,
        vec![customer_row(&w, &source, cus, "t1@acme.example")],
    )
    .await;
    let held_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
        .fetch_one(w.test.admin())
        .await
        .unwrap();

    // (a) The erasure lock is free.
    let free: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("revenue.erasure|{}|{cus}", source.id))
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(
        free,
        "(a) the erasure lock is held while ClickHouse is called"
    );
    // (b) The purge fence row is not locked.
    let fence = sqlx::query("SELECT 1 FROM revenue.purge_fence WHERE id FOR UPDATE NOWAIT")
        .fetch_optional(w.test.admin())
        .await;
    assert!(
        fence.is_ok(),
        "(b) the purge fence row is locked while ClickHouse is called: {fence:?}"
    );
    // (c) No transaction older than the hold is open and idle.
    let idle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
         AND state LIKE 'idle in transaction%' AND xact_start < $1::timestamptz",
    )
    .bind(&held_at)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        idle, 0,
        "(c) a transaction is idle while ClickHouse is called"
    );
    // (d) One claim lists the customer.
    let listed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.raw_batch WHERE clear_customers @> ARRAY[$1::text]",
    )
    .bind(cus)
    .fetch_one(w.test.admin())
    .await
    .unwrap_or_else(|e| panic!("(d) the claim table: {e}"));
    assert_eq!(listed, 1, "(d) one claim lists the customer");
    // (e) The flush does not take the batch's line.
    assert_eq!(flush(&w).await, 0, "(e) the flush took a held batch's line");

    gate.release();
    assert_eq!(join("the released write", handle).await, Ok(1));
    assert_eq!(claims(&w).await, 0, "the claim is gone");
    assert_eq!(ch_rows(&w, "stripe_customers", cus).await, 1);
    assert_eq!(flush(&w).await, 1, "the line is archived once");
    assert_eq!(flush(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- T2 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn an_erasure_that_starts_during_a_slow_batch_cannot_pass_it() {
    let gate = Gate::new();
    let w = world!("claim_t2", insert_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let (cus, email) = ("cus_ClaimT2", "t2@acme.example");
    let handle = hold(
        &w,
        &gate,
        &source,
        vec![customer_row(&w, &source, cus, email)],
    )
    .await;
    let held_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    // What the server's idle limit does to a transaction left open across the inserts.
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() \
         AND state LIKE 'idle in transaction%' AND xact_start < $1::timestamptz",
    )
    .bind(&held_at)
    .execute(w.test.admin())
    .await
    .unwrap();

    let mut problems: Vec<String> = Vec::new();
    match within(handler(&w).erase(&pcx(&w), &subject(&[cus]), EraseMode::Pseudonymize)).await {
        None => problems.push("the first erase run did not finish within 30 s".to_owned()),
        Some(Err(e)) => problems.push(format!("the first erase run failed: {e:?}")),
        Some(Ok(report)) => {
            if !pending_batch(&report) {
                problems.push(format!(
                    "the erasure did not report revenue.raw_batch pending: {report:?}"
                ));
            }
        }
    }
    let issued: Option<bool> = sqlx::query_scalar(
        "SELECT mutations_issued_at IS NOT NULL FROM revenue.privacy_tombstone WHERE stripe_customer_id = $1",
    )
    .bind(cus)
    .fetch_optional(w.test.admin())
    .await
    .unwrap();
    if issued != Some(false) {
        problems.push(format!(
            "the mutations were issued while the batch was in flight: {issued:?}"
        ));
    }

    gate.release();
    let _ = join("the released write", handle).await;
    if let Err(e) = erase_done(&w, &[cus]).await {
        problems.push(e);
    }
    if !wait_pseudonymised(&w, cus, email).await {
        problems.push(format!(
            "a row of the customer is not pseudonymised: {:?}",
            emails(&w, cus).await
        ));
    }
    assert!(problems.is_empty(), "{problems:#?}");
    w.test.close().await.unwrap();
}

// ---- T3 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_crash_between_claim_and_completion_is_recovered_once() {
    for (name, in_completion) in [("claim_t3a", false), ("claim_t3b", true)] {
        let gate = Gate::new();
        let options = if in_completion {
            complete_gate(&gate)
        } else {
            insert_gate(&gate)
        };
        let Some(w) = World::with_options(name, options).await else {
            return;
        };
        w.gate(true).await;
        let source = w.bare_source("toucan").await;
        let (cus, email) = ("cus_ClaimT3", "t3@acme.example");
        let rows = vec![
            customer_row(&w, &source, cus, email),
            price_row(&w, &source),
        ];
        let handle = hold(&w, &gate, &source, rows).await;
        crash(handle).await;

        // Part 1: the claim holds the batch's lines, and nothing was announced.
        assert_eq!(claims(&w).await, 1, "{name}: the claim is there");
        assert_eq!(
            flush(&w).await,
            0,
            "{name}: the flush took a claimed batch's lines"
        );
        assert!(
            w.events_of(CHANGED).await.is_empty(),
            "{name}: announced early"
        );
        // Part 2: an erasure waits for the claim.
        let report = within(handler(&w).erase(&pcx(&w), &subject(&[cus]), EraseMode::Pseudonymize))
            .await
            .unwrap_or_else(|| panic!("{name}: the erase run did not finish within 30 s"))
            .unwrap();
        assert!(pending_batch(&report), "{name}: {report:?}");

        expire_lease(&w).await;
        assert_eq!(
            flush(&w).await,
            2,
            "{name}: the flush reconciles and archives both lines"
        );
        assert_eq!(claims(&w).await, 0, "{name}: the claim is gone");
        assert!(dirty(&w).await, "{name}: the environment is marked dirty");
        assert_eq!(lines(&w, "customers").await.len(), 1, "{name}");
        assert_eq!(lines(&w, "prices").await.len(), 1, "{name}");
        assert_eq!(flush(&w).await, 0, "{name}: a second flush writes nothing");
        erase_done(&w, &[cus])
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));

        // The retry at a later fetch time completes and announces the price once.
        advance(&w, 30);
        let retry = vec![
            customer_row(&w, &source, cus, email),
            price_row(&w, &source),
        ];
        assert_eq!(
            join("the retried write", spawn_write(&w, &source, retry)).await,
            Ok(2)
        );
        assert_eq!(changes(&w, &pid(1)).await, vec!["created"], "{name}");
        let ch = ch(&w);
        for table in ["stripe_customers", "stripe_prices"] {
            let doubled = ch
                .count(&format!(
                    "SELECT count() FROM (SELECT id, _fetched_at FROM {}.{table} \
                     GROUP BY id, _fetched_at HAVING count() > 1)",
                    ch.raw()
                ))
                .await;
            assert_eq!(doubled, 0, "{name}: {table} holds two rows of one fetch");
        }
        w.test.close().await.unwrap();
    }
}

// ---- T4 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_plugin_purge_that_starts_during_a_slow_batch_fails_and_the_next_run_leaves_nothing() {
    let gate = Gate::new();
    let w = world!("claim_t4", insert_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let cus = "cus_ClaimT4";
    let handle = hold(
        &w,
        &gate,
        &source,
        vec![customer_row(&w, &source, cus, "t4@acme.example")],
    )
    .await;

    let mut problems: Vec<String> = Vec::new();
    match within(crate::purge::run(&w)).await {
        None => problems
            .push("the purge did not finish within 30 s (it waits for the writer)".to_owned()),
        Some(result) => {
            if result != Err(PurgeFailure("a raw write is in flight".into())) {
                problems.push(format!("the purge answered {result:?}"));
            }
        }
    }
    gate.release();
    let written = join("the released write", handle).await;
    if written != Err(WriteError::Unavailable) {
        problems.push(format!("the write answered {written:?}"));
    }
    match try_count(&w, "SELECT count(*) FROM revenue.raw_batch").await {
        Ok(0) => {}
        other => problems.push(format!("claims after the release: {other:?}")),
    }
    match within(crate::purge::run(&w)).await {
        None => problems.push("the second purge did not finish within 30 s".to_owned()),
        Some(Err(e)) => problems.push(format!("the second purge failed: {e:?}")),
        Some(Ok(())) => {
            for sql in [
                "SELECT count(*) FROM revenue.archive_outbox",
                "SELECT count(*) FROM revenue.raw_batch",
            ] {
                match try_count(&w, sql).await {
                    Ok(0) => {}
                    other => problems.push(format!("{sql}: {other:?}")),
                }
            }
            let ch = ch(&w);
            let rows = ch
                .count(&format!(
                    "SELECT count() FROM {}.stripe_customers",
                    ch.raw()
                ))
                .await;
            if rows != 0 {
                problems.push(format!("{rows} raw customer rows remain"));
            }
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
    w.test.close().await.unwrap();
}

// ---- T5 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_writer_past_its_deadline_sends_nothing() {
    let gate = Gate::new();
    let w = world!("claim_t5", insert_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let cus = "cus_ClaimT5";
    let writer = w.deps.writer().with_insert_timeout(Duration::from_secs(1));
    gate.arm();
    let rows = vec![customer_row(&w, &source, cus, "t5@acme.example")];
    let handle = spawn_with(writer, &w, &source, rows);
    bounded("the write reaching its gate", gate.wait_entered()).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    gate.release();
    let result = join("the released write", handle).await;
    assert_eq!(
        ch_rows(&w, "stripe_customers", cus).await,
        0,
        "a row of the batch was sent past the deadline"
    );
    assert_eq!(result, Err(WriteError::Unavailable));
    assert_eq!(claims(&w).await, 1, "the claim stays for reconciliation");
    w.test.close().await.unwrap();
}

// ---- T6 ----------------------------------------------------------------------------------------

/// The world's hooks, except that the first `after_insert` fails.
struct FailOnce(AtomicBool, Arc<dyn WriteHooks>);

#[async_trait]
impl WriteHooks for FailOnce {
    async fn before_write(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        batch: Uuid,
        rows: &mut Vec<RawRow>,
    ) -> Result<Vec<String>, WriteError> {
        self.1.before_write(tx, source, batch, rows).await
    }

    async fn archive_event(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        event: &wrapt_revenue::raw::EventRecord<'_>,
    ) -> Result<(), WriteError> {
        self.1.archive_event(tx, source, event).await
    }

    async fn before_insert(&self, source: &SourceRef, batch: Uuid) -> Result<(), WriteError> {
        self.1.before_insert(source, batch).await
    }

    async fn after_insert(&self, tx: &mut Tx, source: &SourceRef) -> Result<(), WriteError> {
        if self.0.swap(false, Ordering::SeqCst) {
            Err(WriteError::Unavailable)
        } else {
            self.1.after_insert(tx, source).await
        }
    }
}

#[tokio::test]
async fn a_failed_completion_releases_the_claim_at_once() {
    let w = world!("claim_t6", Options::default());
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let writer = RawWriter::new(
        w.deps.db.clone(),
        w.deps.clickhouse.clone(),
        w.deps.clock.clone(),
        Arc::new(FailOnce(true.into(), w.deps.write_hooks.clone())),
    )
    .with_events(w.deps.events.clone());
    let rows = vec![customer_row(&w, &source, "cus_ClaimT6", "t6@acme.example")];
    let result = join("the write", spawn_with(writer, &w, &source, rows)).await;
    assert_eq!(result, Err(WriteError::Unavailable));
    assert_eq!(claims(&w).await, 0, "the claim is released at once");
    assert_eq!(flush(&w).await, 1, "the line is flushable");
    assert!(
        dirty(&w).await,
        "the rows landed, so the environment is dirty"
    );
    w.test.close().await.unwrap();
}

// ---- T7 ----------------------------------------------------------------------------------------

/// Runs one statement with settings on the test's ClickHouse.
async fn ch_run(ch: &Ch, settings: &[(&str, &str)], sql: &str) -> Result<(), String> {
    let mut client = ch.handle.client();
    for (key, value) in settings {
        client = client.with_setting(*key, *value);
    }
    client
        .query_raw(sql)
        .execute()
        .await
        .map_err(|e| e.to_string())
}

async fn running(ch: &Ch, batch: Uuid) -> u64 {
    ch.count(&format!(
        "SELECT count() FROM system.processes WHERE startsWith(query_id, 'revenue-raw-{batch}-')"
    ))
    .await
}

async fn queued(ch: &Ch, batch: Uuid) -> u64 {
    ch.count(&format!(
        "SELECT count() FROM system.asynchronous_inserts \
         WHERE arrayExists(q -> startsWith(q, 'revenue-raw-{batch}-'), `entries.query_id`)"
    ))
    .await
}

#[tokio::test]
async fn an_insert_that_outlives_the_lease_keeps_the_claim_until_clickhouse_has_finished_it() {
    let gate = Gate::new();
    let w = world!("claim_t7", insert_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let (cus, email) = ("cus_ClaimT7", "t7@acme.example");
    let handle = hold(
        &w,
        &gate,
        &source,
        vec![customer_row(&w, &source, cus, email)],
    )
    .await;
    crash(handle).await;
    let batch = the_batch(&w).await;
    let ch = ch(&w);

    // The inserts the dead writer had already submitted and the server still works on.
    let late = format!(
        "INSERT INTO {}.stripe_customers (source_id, id, email, name, payload, _fetched_at, _fetch_reason, _api_version) \
         VALUES ('{}', '{cus}', '{email}', 'Claim Example', '{{\"id\":\"{cus}\"}}', '2026-12-01 00:00:00.000', 'webhook', '2024-11-20.acacia')",
        ch.raw(),
        source.key
    );
    let id = format!("revenue-raw-{batch}-stripe_customers");
    ch_run(
        ch,
        &[
            ("async_insert", "1"),
            ("wait_for_async_insert", "0"),
            ("async_insert_busy_timeout_ms", "600000"),
            ("async_insert_busy_timeout_max_ms", "600000"),
            ("async_insert_use_adaptive_busy_timeout", "0"),
            ("query_id", &id),
        ],
        &late,
    )
    .await
    .expect("the stand-in async insert");
    let long_id = format!("revenue-raw-{batch}-stripe_invoices");
    let long_client = ch
        .handle
        .client()
        .with_setting("query_id", long_id.as_str());
    let long = tokio::spawn(async move {
        let _ = long_client
            .query_raw(
                "SELECT sleepEachRow(1) FROM numbers(600) \
                 SETTINGS function_sleep_max_microseconds_per_block = 0, max_block_size = 1 FORMAT Null",
            )
            .execute()
            .await;
    });
    // Both must be live before the lease expires (bounded wait).
    let mut live = false;
    for _ in 0..50 {
        if running(ch, batch).await == 1 && queued(ch, batch).await == 1 {
            live = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let mut problems: Vec<String> = Vec::new();
    if !live {
        problems.push("the stand-in insert and query never became live".to_owned());
    }
    expire_lease(&w).await;
    if let Err(e) = erase_done(&w, &[cus]).await {
        problems.push(e);
    }
    let still_running = running(ch, batch).await;
    if still_running != 0 {
        problems.push(format!("{still_running} queries of the batch still run"));
    }
    let still_queued = queued(ch, batch).await;
    if still_queued != 0 {
        problems.push(format!("{still_queued} queue entries of the batch remain"));
    }
    match try_count(&w, "SELECT count(*) FROM revenue.raw_batch").await {
        Ok(0) => {}
        other => problems.push(format!("claims remain: {other:?}")),
    }
    if !wait_pseudonymised(&w, cus, email).await {
        problems.push(format!(
            "a row holds the clear email: {:?}",
            emails(&w, cus).await
        ));
    }
    // Never leave the ten-minute query behind.
    let _ = ch_run(
        ch,
        &[],
        &format!("KILL QUERY WHERE startsWith(query_id, 'revenue-raw-{batch}-') SYNC"),
    )
    .await;
    let _ = ch_run(ch, &[], "SYSTEM FLUSH ASYNC INSERT QUEUE").await;
    long.abort();
    assert!(problems.is_empty(), "{problems:#?}");
    w.test.close().await.unwrap();
}

// ---- T8 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_release_pseudonymises_rows_an_erasure_did_not_wait_for() {
    // The writer is released after an older release's erasure ran.
    {
        let gate = Gate::new();
        let w = world!("claim_t8a", insert_gate(&gate));
        w.gate(true).await;
        let source = w.bare_source("toucan").await;
        let (cus, email) = ("cus_ClaimT8", "t8@acme.example");
        let handle = hold(
            &w,
            &gate,
            &source,
            vec![customer_row(&w, &source, cus, email)],
        )
        .await;
        old_erasure(&w, &source, cus).await;
        gate.release();
        assert_eq!(join("the released write", handle).await, Ok(1));
        assert!(
            wait_pseudonymised(&w, cus, email).await,
            "the release left a clear row: {:?}",
            emails(&w, cus).await
        );
        w.test.close().await.unwrap();
    }
    // The writer died after its rows landed; the reconciliation repairs them.
    {
        let gate = Gate::new();
        let w = world!("claim_t8b", complete_gate(&gate));
        w.gate(true).await;
        let source = w.bare_source("toucan").await;
        let (cus, email) = ("cus_ClaimT8", "t8@acme.example");
        let handle = hold(
            &w,
            &gate,
            &source,
            vec![customer_row(&w, &source, cus, email)],
        )
        .await;
        crash(handle).await;
        old_erasure(&w, &source, cus).await;
        expire_lease(&w).await;
        flush(&w).await;
        assert!(
            wait_pseudonymised(&w, cus, email).await,
            "the reconciliation left a clear row: {:?}",
            emails(&w, cus).await
        );
        w.test.close().await.unwrap();
    }
}

// ---- T9 ----------------------------------------------------------------------------------------

fn invoice_with_line(w: &World, version: i64) -> Value {
    json!({"id": "in_ClaimT9", "object": "invoice", "created": now_secs(w) - 86_400,
           "customer": "cus_ClaimT9", "status": "open", "total": 1000 * version, "currency": "usd",
           "description": format!("v{version}"),
           "lines": {"object": "list", "has_more": false, "data": [{
               "id": "il_ClaimT9a", "object": "line_item", "amount": 500 * version,
               "currency": "usd", "quantity": 1, "price": {"id": "price_ClaimT9"}}]}})
}

#[tokio::test]
async fn a_drift_retry_after_a_failure_between_child_and_parent_inserts_writes_both() {
    let w = world!("claim_t9", Options::default());
    connect(&w).await;
    seed(&w, StripeObjectKind::Invoice, &invoice_with_line(&w, 1)).await;
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice_with_line(&w, 2));
    advance(&w, 60);

    let ch = ch(&w);
    let lines_table = format!("{}.stripe_invoice_lines", ch.raw());
    ch_run(
        ch,
        &[],
        &format!("RENAME TABLE {lines_table} TO {lines_table}_away"),
    )
    .await
    .expect("rename the lines table away");
    sweep(&w).await;
    ch_run(
        ch,
        &[],
        &format!("RENAME TABLE {lines_table}_away TO {lines_table}"),
    )
    .await
    .expect("rename the lines table back");
    advance(&w, 60);
    sweep(&w).await;

    let invoice = latest(&w, Table::Invoices, "in_ClaimT9")
        .await
        .expect("the invoice");
    let line = latest(&w, Table::InvoiceLines, "il_ClaimT9a")
        .await
        .expect("the line");
    assert_eq!(
        invoice["description"], "v2",
        "the invoice is the drifted version"
    );
    assert_eq!(
        line["amount"], 1000,
        "the line is still the old version: {line}"
    );
    w.test.close().await.unwrap();
}

// ---- T10 ---------------------------------------------------------------------------------------

/// What an older release's plugin purge does without knowing `raw_batch`: sets the fence,
/// truncates the raw tables, deletes the archive lines and the source row.
async fn old_purge(w: &World, source: &SourceRef) {
    wrapt_revenue::set_purge_fence(&w.deps, &w.system_cx())
        .await
        .expect("the fence");
    let ch = ch(w);
    for table in Table::ALL {
        ch_run(
            ch,
            &[],
            &format!("TRUNCATE TABLE {}.{}", ch.raw(), table.name()),
        )
        .await
        .expect("truncate");
    }
    sqlx::query("DELETE FROM revenue.archive_outbox WHERE source_id = $1")
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM revenue.pii_key WHERE source_id = $1")
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM revenue.source WHERE id = $1")
        .bind(source.id)
        .execute(w.test.admin())
        .await
        .unwrap();
}

/// Rows of the source in every raw table, once the mutations are done (at most 100 polls).
async fn rows_left(w: &World, source: &SourceRef) -> u64 {
    let ch = ch(w);
    for _ in 0..100 {
        let open = ch
            .count(&format!(
                "SELECT count() FROM system.mutations WHERE database = '{}' AND is_done = 0",
                ch.raw()
            ))
            .await;
        if open == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut total = 0;
    for table in Table::ALL {
        total += ch
            .count(&format!(
                "SELECT count() FROM {}.{} WHERE source_id = '{}'",
                ch.raw(),
                table.name(),
                source.key
            ))
            .await;
    }
    total
}

#[tokio::test]
async fn a_purge_by_an_older_release_leaves_no_row_a_batch_wrote_after_it() {
    // Part A: the writer's own release.
    {
        let gate = Gate::new();
        let w = world!("claim_t10a", insert_gate(&gate));
        w.gate(true).await;
        let source = w.bare_source("toucan").await;
        let handle = hold(
            &w,
            &gate,
            &source,
            vec![customer_row(
                &w,
                &source,
                "cus_ClaimT10",
                "t10@acme.example",
            )],
        )
        .await;
        old_purge(&w, &source).await;
        gate.release();
        assert_eq!(
            join("the released write", handle).await,
            Err(WriteError::Unavailable),
            "A: the write of a purged source is refused"
        );
        assert_eq!(claims(&w).await, 0, "A: the claim is gone");
        assert_eq!(
            rows_left(&w, &source).await,
            0,
            "A: a row of the batch stays in the purged tables"
        );
        w.test.close().await.unwrap();
    }
    // Part B: the reconciliation of a batch whose writer died before it sent anything.
    {
        let gate = Gate::new();
        let w = world!("claim_t10b", insert_gate(&gate));
        w.gate(true).await;
        let source = w.bare_source("toucan").await;
        let row = customer_row(&w, &source, "cus_ClaimT10", "t10@acme.example");
        let fetched_ms = row.fetched_at_ms();
        let handle = hold(&w, &gate, &source, vec![row]).await;
        crash(handle).await;
        assert_eq!(claims(&w).await, 1, "B: the claim is there");
        old_purge(&w, &source).await;
        // The batch's late insert lands after the purge.
        let ch = ch(&w);
        ch_run(
            ch,
            &[],
            &format!(
                "INSERT INTO {}.stripe_customers (source_id, id, email, name, payload, _fetched_at, _fetch_reason, _api_version) \
                 VALUES ('{}', 'cus_ClaimT10', 't10@acme.example', 'Claim Example', '{{}}', fromUnixTimestamp64Milli({fetched_ms}), 'webhook', '2024-11-20.acacia')",
                ch.raw(),
                source.key
            ),
        )
        .await
        .expect("the late insert");
        wrapt_revenue::clear_purge_fence(&w.deps, &w.system_cx())
            .await
            .expect("clear the fence");
        expire_lease(&w).await;
        flush(&w).await;
        assert_eq!(claims(&w).await, 0, "B: the claim is gone");
        assert_eq!(
            rows_left(&w, &source).await,
            0,
            "B: a row of the batch stays in the purged tables"
        );
        w.test.close().await.unwrap();
    }
}

// ---- T11 ---------------------------------------------------------------------------------------

async fn price_with(w: &World, source: &SourceRef, nickname: &str, offset_ms: i64) -> RawRow {
    let mut p = price(1);
    p["nickname"] = json!(nickname);
    extract(
        Table::Prices,
        &source.key,
        &p.to_string(),
        &prov(w, offset_ms),
        false,
    )
    .unwrap()
}

#[tokio::test]
async fn concurrent_completions_never_move_the_price_checkpoint_back() {
    let gate = Gate::new();
    let w = world!(
        "claim_t11",
        Options {
            before_complete_gate: Some(gate.clone()),
            ..Options::default()
        }
    );
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let write = |row: RawRow| join("a write", spawn_write(&w, &source, vec![row]));
    // Version 0: created.
    assert_eq!(write(price_with(&w, &source, "v0", 0).await).await, Ok(1));
    assert_eq!(changes(&w, &pid(1)).await, vec!["created"]);
    // Writer A (version 1, fetched first) is held before its completion.
    advance(&w, 1);
    gate.arm();
    let a = spawn_write(&w, &source, vec![price_with(&w, &source, "v1", 0).await]);
    bounded("writer A reaching its gate", gate.wait_entered()).await;
    // Writer B (version 2, fetched later) completes.
    advance(&w, 1);
    assert_eq!(write(price_with(&w, &source, "v2", 0).await).await, Ok(1));
    gate.release();
    assert_eq!(join("writer A", a).await, Ok(1));

    assert_eq!(
        changes(&w, &pid(1)).await,
        vec!["created", "updated"],
        "a stale snapshot was announced"
    );
    let stored: Option<String> =
        sqlx::query_scalar("SELECT notified_hash FROM revenue.price_notified WHERE price_id = $1")
            .bind(pid(1))
            .fetch_optional(w.test.admin())
            .await
            .unwrap();
    let current = wrapt_revenue::service(w.deps.clone())
        .catalog_price(&w.system_cx(), None, &pid(1), None)
        .await
        .unwrap()
        .snapshot_hash;
    assert_eq!(stored, Some(current), "the checkpoint moved back");
    // A later genuine return to version 1 is announced.
    advance(&w, 1);
    assert_eq!(write(price_with(&w, &source, "v1", 0).await).await, Ok(1));
    assert_eq!(
        changes(&w, &pid(1)).await,
        vec!["created", "updated", "updated"]
    );
    w.test.close().await.unwrap();
}
