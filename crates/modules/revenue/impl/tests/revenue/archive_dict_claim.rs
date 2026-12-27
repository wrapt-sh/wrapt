//! The archive flush's durable claim (plan `revenue-archive-dict-claim`, Task 1; database audit P4):
//! no Postgres transaction or lock is held while an object is put, a crashed flush is recovered
//! with the same object keys, a cancelled flush keeps its claim live until its `put` has
//! answered, and an erasure or a purge cannot pass an in-flight upload. Each test needs
//! `WRAPT_TEST_CLICKHOUSE_*` (skipped without it).
//!
//! Tables and columns the claim adds are read with runtime queries.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, json};
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_plugins_api::PurgeFailure;
use wrapt_privacy_api::{EraseMode, PrivacyHandler};
use wrapt_revenue::raw::SourceRef;
use wrapt_revenue::{ArchiveLine, FlushTiming, RawArchive, object_key};

use crate::archive::{CUS, lines as object_lines};
use crate::fetch::connect;
use crate::privacy::{handler, pcx, subject};
use crate::support::{Gate, Options, World};

const BOUND: Duration = Duration::from_secs(30);
const EMAIL: &str = "ana@acme.example";
const NAME: &str = "Ana Example";

macro_rules! world {
    ($name:literal, $options:expr) => {
        match World::with_options($name, $options).await {
            Some(w) => w,
            None => return,
        }
    };
}

fn put_gate(gate: &Arc<Gate>) -> Options {
    Options {
        archive_put_gate: Some(gate.clone()),
        ..Options::default()
    }
}

fn stored_gate(gate: &Arc<Gate>) -> Options {
    Options {
        archive_stored_gate: Some(gate.clone()),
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

fn timing(detach: bool) -> FlushTiming {
    FlushTiming {
        detach,
        ..FlushTiming::default()
    }
}

type Flush = JoinHandle<Result<usize, String>>;

fn spawn_flush(w: &World, timing: FlushTiming) -> Flush {
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.system_cx();
    tokio::spawn(async move { service.flush_archive_with(&cx, timing).await })
}

/// Arms the gate, starts a flush and returns once the gate holds it.
async fn hold(w: &World, gate: &Arc<Gate>, timing: FlushTiming) -> Flush {
    gate.arm();
    let handle = spawn_flush(w, timing);
    bounded("the flush reaching its gate", gate.wait_entered()).await;
    handle
}

async fn join(what: &str, handle: Flush) -> Result<usize, String> {
    bounded(what, handle).await.unwrap()
}

async fn crash(handle: Flush) {
    handle.abort();
    let _ = bounded("the aborted flush", handle).await;
}

async fn flush(w: &World) -> usize {
    bounded(
        "a flush",
        wrapt_revenue::service(w.deps.clone()).flush_archive_with(&w.system_cx(), timing(true)),
    )
    .await
    .unwrap_or_else(|e| panic!("the flush failed: {e}"))
}

async fn pg_count(w: &World, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(w.test.admin())
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

async fn claims(w: &World) -> i64 {
    pg_count(w, "SELECT count(*) FROM revenue.archive_flush").await
}

async fn outbox(w: &World) -> i64 {
    pg_count(w, "SELECT count(*) FROM revenue.archive_outbox").await
}

async fn expire_lease(w: &World) {
    sqlx::query(
        "UPDATE revenue.archive_flush SET lease_until = clock_timestamp() - interval '1 second'",
    )
    .execute(w.test.admin())
    .await
    .unwrap_or_else(|e| panic!("expire the lease: {e}"));
}

async fn warehouse(w: &World, source: &SourceRef) -> String {
    sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
        .bind(source.id)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

fn line(kind: &str, id: &str) -> ArchiveLine {
    ArchiveLine {
        fetched_at: 1,
        reason: "webhook".to_owned(),
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
        object_type: kind.to_owned(),
        id: id.to_owned(),
        customer_id: String::new(),
        payload: json!({"id": id}),
        pii: None,
        meta: Map::new(),
    }
}

/// Queues one outbox line per object id and returns the row ids.
async fn queue(w: &World, source: &SourceRef, kind: &str, ids: &[&str]) -> Vec<Uuid> {
    let mut rows = Vec::new();
    for id in ids {
        let row = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO revenue.archive_outbox (id, source_id, kind, line, created_at) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(row)
        .bind(source.id)
        .bind(kind)
        .bind(serde_json::to_value(line(kind, id)).unwrap())
        .bind(w.clock_now())
        .execute(w.test.admin())
        .await
        .unwrap();
        rows.push(row);
    }
    rows
}

/// The object ids of every line of every `customers` object, sorted.
async fn archived(w: &World) -> Vec<String> {
    let mut ids: Vec<String> = object_lines(w, "customers")
        .await
        .into_iter()
        .map(|l| l.id)
        .collect();
    ids.sort();
    ids
}

// ---- A1 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn the_flush_holds_no_transaction_or_lock_while_the_archive_is_written() {
    let gate = Gate::new();
    let w = world!("adc_a1", put_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let rows = queue(&w, &source, "customers", &["a", "b"]).await;
    let handle = hold(&w, &gate, timing(true)).await;
    let held_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
        .fetch_one(w.test.admin())
        .await
        .unwrap();

    // (a) No transaction older than the hold is open and idle.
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
        "(a) a transaction is idle while the archive is written"
    );
    // (b) The purge fence row is not locked.
    let fence = sqlx::query("SELECT 1 FROM revenue.purge_fence WHERE id FOR UPDATE NOWAIT")
        .fetch_optional(w.test.admin())
        .await;
    assert!(fence.is_ok(), "(b) the fence row is locked: {fence:?}");
    // (c) The claimed outbox rows are not locked.
    let locked = sqlx::query("SELECT id FROM revenue.archive_outbox FOR UPDATE NOWAIT")
        .fetch_all(w.test.admin())
        .await;
    assert!(locked.is_ok(), "(c) outbox rows are locked: {locked:?}");
    // (d) One claim; both lines carry its id and a key that is not `{kind}-{a line id}`.
    assert_eq!(claims(&w).await, 1, "(d) one claim");
    let stamped: Vec<(Uuid, Option<Uuid>, Option<String>)> =
        sqlx::query_as("SELECT id, flush_id, flush_key FROM revenue.archive_outbox ORDER BY id")
            .fetch_all(w.test.admin())
            .await
            .unwrap_or_else(|e| panic!("(d) the claim columns: {e}"));
    assert_eq!(stamped.len(), 2);
    let claim: Uuid = sqlx::query_scalar("SELECT id FROM revenue.archive_flush")
        .fetch_one(w.test.admin())
        .await
        .unwrap_or_else(|e| panic!("(d) the claim table: {e}"));
    for (_, flush_id, key) in &stamped {
        assert_eq!(*flush_id, Some(claim), "(d) a line is not stamped");
        let key = key.as_deref().expect("(d) a line has no key");
        let name = key.rsplit('/').next().unwrap();
        for row in &rows {
            assert_ne!(
                name,
                format!("customers-{row}.ndjson.zst"),
                "(d) the key is derived from a line id"
            );
        }
    }

    gate.release();
    assert_eq!(join("the released flush", handle).await, Ok(2));
    assert_eq!(w.archive.keys().len(), 1);
    assert_eq!(archived(&w).await, ["a", "b"]);
    assert_eq!(outbox(&w).await, 0);
    assert_eq!(claims(&w).await, 0);
    assert_eq!(flush(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- A2 / A3 -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_crash_after_the_upload_is_recovered_with_the_same_object() {
    let gate = Gate::new();
    let w = world!("adc_a2", stored_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    let handle = hold(&w, &gate, timing(false)).await;
    crash(handle).await;
    let keys = w.archive.keys();
    assert_eq!(keys.len(), 1, "the object was stored before the crash");
    assert_eq!(claims(&w).await, 1, "the claim remains");
    assert_eq!(outbox(&w).await, 2, "the lines remain");
    assert_eq!(flush(&w).await, 0, "a live claim is not taken");
    assert_eq!(outbox(&w).await, 2);

    expire_lease(&w).await;
    assert_eq!(flush(&w).await, 2);
    assert_eq!(w.archive.keys(), keys, "the same key is written again");
    assert_eq!(archived(&w).await, ["a", "b"]);
    assert_eq!(outbox(&w).await, 0);
    assert_eq!(claims(&w).await, 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_crash_before_the_upload_is_recovered_once() {
    let gate = Gate::new();
    let w = world!("adc_a3", put_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    let handle = hold(&w, &gate, timing(false)).await;
    crash(handle).await;
    assert!(w.archive.keys().is_empty(), "nothing was stored");
    assert_eq!(claims(&w).await, 1, "the claim remains");
    assert_eq!(flush(&w).await, 0, "a live claim is not taken");

    expire_lease(&w).await;
    assert_eq!(flush(&w).await, 2);
    assert_eq!(w.archive.keys().len(), 1);
    assert_eq!(archived(&w).await, ["a", "b"]);
    assert_eq!(outbox(&w).await, 0);
    assert_eq!(claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- A4 ----------------------------------------------------------------------------------------

/// Polls (bounded) until `sql` counts zero rows.
async fn wait_zero(w: &World, what: &str, sql: &str) {
    for _ in 0..100 {
        if pg_count(w, sql).await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what} did not happen within 10 s");
}

/// Short timings: the retries and the renewals are fast, the run's budget is short.
fn quick(budget: Duration) -> FlushTiming {
    FlushTiming {
        budget,
        renew_every: Duration::from_millis(100),
        retry_min: Duration::from_millis(50),
        retry_max: Duration::from_millis(200),
        ..timing(true)
    }
}

#[tokio::test]
async fn a_failed_upload_keeps_the_lines_and_the_claim() {
    let w = world!("adc_a4", Options::default());
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    w.archive.fail_writes(true);
    // The upload task keeps retrying; the run ends with its budget, the claim stays live.
    let result = bounded(
        "the failing flush",
        wrapt_revenue::service(w.deps.clone())
            .flush_archive_with(&w.system_cx(), quick(Duration::from_millis(500))),
    )
    .await;
    assert!(result.is_err(), "the flush answered {result:?}");
    assert_eq!(outbox(&w).await, 2, "the lines remain");
    assert_eq!(claims(&w).await, 1, "the claim remains");
    let live: bool = sqlx::query_scalar(
        "SELECT bool_and(lease_until > clock_timestamp()) FROM revenue.archive_flush",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(live, "the claim's lease is live while the task retries");

    // The store works again: the task's own retry archives every line once, no expiry needed.
    w.archive.fail_writes(false);
    wait_zero(
        &w,
        "the retry",
        "SELECT count(*) FROM revenue.archive_flush",
    )
    .await;
    assert_eq!(archived(&w).await, ["a", "b"]);
    assert_eq!(w.archive.keys().len(), 1);
    assert_eq!(outbox(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- A5 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_cancelled_flush_keeps_its_claim_live_until_the_upload_answers_and_the_purge_waits() {
    let gate = Gate::new();
    let w = world!("adc_a5", put_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    let fast = FlushTiming {
        renew_every: Duration::from_millis(100),
        ..timing(true)
    };
    let handle = hold(&w, &gate, fast).await;
    // The job is cancelled: only the awaiting future is dropped.
    crash(handle).await;

    // The lease is set into the past and the upload task renews it.
    expire_lease(&w).await;
    let mut renewed = false;
    for _ in 0..50 {
        let live: bool = sqlx::query_scalar(
            "SELECT bool_and(lease_until > clock_timestamp()) FROM revenue.archive_flush",
        )
        .fetch_one(w.test.admin())
        .await
        .unwrap_or(false);
        if live {
            renewed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        renewed,
        "the lease was not renewed while the put is pending"
    );

    let purge = bounded("the purge", crate::purge::run(&w)).await;
    assert_eq!(
        purge,
        Err(PurgeFailure("an archive flush is in flight".into()))
    );

    // The put answers; the fence is set, so the task removes its object and expires the claim.
    gate.release();
    let mut done = false;
    for _ in 0..50 {
        let expired: bool = sqlx::query_scalar(
            "SELECT coalesce(bool_and(lease_until <= clock_timestamp()), true) FROM revenue.archive_flush",
        )
        .fetch_one(w.test.admin())
        .await
        .unwrap_or(false);
        if expired {
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(done, "the upload task did not finish");
    let purge = bounded("the second purge", crate::purge::run(&w)).await;
    assert_eq!(purge, Ok(()));
    assert!(w.archive.keys().is_empty(), "an object is left");
    assert_eq!(outbox(&w).await, 0);
    assert_eq!(claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- A9 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn an_upload_whose_answer_was_lost_blocks_the_purge_until_its_retry_succeeds() {
    let gate = Gate::new();
    let w = world!(
        "adc_a9",
        Options {
            archive_put_gate: Some(gate.clone()),
            archive_answer_lost: true,
            ..Options::default()
        }
    );
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    // The first put stores the object and answers "timeout"; the retry is held at the gate.
    let handle = hold(&w, &gate, quick(Duration::from_secs(60))).await;
    assert_eq!(w.archive.keys().len(), 1, "the first put stored the object");

    // The lease is set into the past: the task, which has not given up, renews it.
    expire_lease(&w).await;
    let mut renewed = false;
    for _ in 0..50 {
        let live: bool = sqlx::query_scalar(
            "SELECT bool_and(lease_until > clock_timestamp()) FROM revenue.archive_flush",
        )
        .fetch_one(w.test.admin())
        .await
        .unwrap_or(false);
        if live {
            renewed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        renewed,
        "the lease was not renewed while the retry is pending"
    );
    let purge = bounded("the purge", crate::purge::run(&w)).await;
    assert_eq!(
        purge,
        Err(PurgeFailure("an archive flush is in flight".into()))
    );

    // The retry succeeds, finds the fence, removes the object and expires the claim.
    gate.release();
    let mut done = false;
    for _ in 0..50 {
        let expired: bool = sqlx::query_scalar(
            "SELECT coalesce(bool_and(lease_until <= clock_timestamp()), true) \
             FROM revenue.archive_flush",
        )
        .fetch_one(w.test.admin())
        .await
        .unwrap_or(false);
        if expired {
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(done, "the upload task did not finish");
    let _ = join("the released flush", handle).await;
    let purge = bounded("the second purge", crate::purge::run(&w)).await;
    assert_eq!(purge, Ok(()));
    assert!(w.archive.keys().is_empty(), "an object is left");
    assert_eq!(outbox(&w).await, 0);
    assert_eq!(claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- A10 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_flush_takes_no_new_lines_while_a_claim_is_live() {
    let gate = Gate::new();
    let w = world!("adc_a10", put_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    let handle = hold(&w, &gate, timing(true)).await;
    queue(&w, &source, "customers", &["c", "d"]).await;

    assert_eq!(flush(&w).await, 0, "a live claim blocks a new one");
    assert_eq!(claims(&w).await, 1);
    let stamped = pg_count(
        &w,
        "SELECT count(*) FROM revenue.archive_outbox WHERE flush_id IS NOT NULL",
    )
    .await;
    assert_eq!(stamped, 2, "nothing new was stamped");

    gate.release();
    assert_eq!(join("the released flush", handle).await, Ok(2));
    assert_eq!(flush(&w).await, 2);
    assert_eq!(archived(&w).await, ["a", "b", "c", "d"]);
    assert_eq!(w.archive.keys().len(), 2);
    assert_eq!(outbox(&w).await, 0);
    assert_eq!(claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- A6 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn an_older_flusher_taking_claimed_lines_loses_none() {
    let gate = Gate::new();
    let w = world!("adc_a6", put_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    let handle = hold(&w, &gate, timing(true)).await;
    queue(&w, &source, "customers", &["c"]).await;

    // What an older release's flush does: every line, claims ignored, one object keyed by the
    // first line's id, then the lines are deleted.
    let rows: Vec<(Uuid, serde_json::Value, wrapt_core::Timestamp)> = sqlx::query_as(
        "SELECT id, line, created_at FROM revenue.archive_outbox ORDER BY created_at, id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 3);
    let mut body = Vec::new();
    for (_, line, _) in &rows {
        body.extend(serde_json::to_vec(line).unwrap());
        body.push(b'\n');
    }
    let older_key = object_key(
        &warehouse(&w, &source).await,
        rows[0].2,
        "customers",
        rows[0].0,
    );
    w.archive
        .put(
            &older_key,
            zstd::stream::encode_all(body.as_slice(), 3).unwrap(),
        )
        .await
        .unwrap();
    let ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    bounded(
        "the older release's delete",
        sqlx::query("DELETE FROM revenue.archive_outbox WHERE id = ANY($1)")
            .bind(&ids)
            .execute(w.test.admin()),
    )
    .await
    .unwrap();

    gate.release();
    // The holder finds its lines gone: it may answer an error. No line is lost either way.
    let _ = join("the released flush", handle).await;
    let keys = w.archive.keys();
    assert_eq!(
        keys.len(),
        2,
        "this release writes its own object: {keys:?}"
    );
    assert!(keys.contains(&older_key));
    let archived = archived(&w).await;
    for id in ["a", "b", "c"] {
        assert!(
            archived.contains(&id.to_owned()),
            "{id} is lost: {archived:?}"
        );
    }
    w.test.close().await.unwrap();
}

// ---- A7 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn an_erasure_during_an_in_flight_archive_batch_is_not_passed() {
    let gate = Gate::new();
    let w = world!("adc_a7", put_gate(&gate));
    w.gate(true).await;
    connect(&w).await;
    crate::archive::ingest(&w, 1).await;
    assert!(outbox(&w).await > 0, "the ingestion queued lines");
    let handle = hold(&w, &gate, timing(true)).await;

    // `find` still counts the customer's queued line.
    let found = bounded("find", handler(&w).find(&pcx(&w), &subject(&[CUS])))
        .await
        .unwrap();
    assert!(
        found.iter().any(|f| f.store == "revenue.archive_outbox"),
        "find does not report the outbox: {found:?}"
    );
    // The erasure completes with nothing pending from the archive.
    let h = handler(&w);
    let mut finished = false;
    for _ in 0..300 {
        let report = bounded(
            "an erase run",
            h.erase(&pcx(&w), &subject(&[CUS]), EraseMode::Pseudonymize),
        )
        .await
        .unwrap();
        assert!(
            report.pending.iter().all(|p| !p.store.contains("archive")),
            "the erasure waits for the archive: {report:?}"
        );
        if !report.has_pending() {
            finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(finished, "the erasure did not finish");

    gate.release();
    assert!(join("the released flush", handle).await.is_ok());
    let customers: Vec<ArchiveLine> = object_lines(&w, "customers")
        .await
        .into_iter()
        .filter(|l| l.customer_id == CUS)
        .collect();
    assert_eq!(customers.len(), 1, "{customers:?}");
    assert!(customers[0].pii.is_some(), "the line has no sealed fields");
    for key in w.archive.keys() {
        let plain = zstd::stream::decode_all(w.archive.bytes(&key).unwrap().as_slice()).unwrap();
        let text = String::from_utf8(plain).unwrap();
        for secret in [EMAIL, NAME, "Leeds"] {
            assert!(!text.contains(secret), "{key} holds {secret}");
        }
    }
    let bundle = handler(&w)
        .export(&pcx(&w), &subject(&[CUS]))
        .await
        .unwrap();
    let text = serde_json::to_string(&bundle).unwrap();
    for secret in [EMAIL, NAME, "Leeds"] {
        assert!(!text.contains(secret), "the export holds {secret}");
    }
    w.test.close().await.unwrap();
}

// ---- A8 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_late_upload_after_an_older_purge_is_removed() {
    let gate = Gate::new();
    let w = world!("adc_a8", put_gate(&gate));
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    queue(&w, &source, "customers", &["a", "b"]).await;
    let handle = hold(&w, &gate, timing(true)).await;

    // An older release's purge: the fence, an empty bucket, no outbox lines; the claim is unknown
    // to it.
    bounded(
        "the fence",
        wrapt_revenue::set_purge_fence(&w.deps, &w.system_cx()),
    )
    .await
    .unwrap();
    for key in w.archive.list("").await.unwrap() {
        w.archive.delete(&key).await.unwrap();
    }
    sqlx::query("DELETE FROM revenue.archive_outbox")
        .execute(w.test.admin())
        .await
        .unwrap();

    gate.release();
    let result = join("the released flush", handle).await;
    assert!(result.is_err(), "the flush answered {result:?}");
    assert!(
        w.archive.keys().is_empty(),
        "the late object is left: {:?}",
        w.archive.keys()
    );
    w.test.close().await.unwrap();
}

// ==== Task 2: the dictionary push claim ========================================================

use async_trait::async_trait;
use wrapt_revenue::dict::{
    DictTable, NoProbe, PushOptions, PushProbe, push_all, push_table_probed, push_table_probed_with,
};

use crate::dict::{SEAT_INSERT, change, final_rows, reload};

/// Holds a push at `before_insert` and/or `before_complete`.
struct Hold {
    insert: Option<Arc<Gate>>,
    complete: Option<Arc<Gate>>,
}

#[async_trait]
impl PushProbe for Hold {
    async fn before_insert(&self, _claim: Uuid) {
        if let Some(g) = &self.insert {
            g.pass().await;
        }
    }

    async fn before_complete(&self, _claim: Uuid) {
        if let Some(g) = &self.complete {
            g.pass().await;
        }
    }
}

type Push = JoinHandle<Result<usize, String>>;

fn spawn_push(w: &World, table: DictTable, full: bool, hold: Hold) -> Push {
    let deps = w.deps.clone();
    tokio::spawn(async move { push_table_probed(&deps, table, full, Arc::new(hold)).await })
}

/// Arms the gate, starts a push and returns once the gate holds it.
async fn hold_push(w: &World, table: DictTable, gate: &Arc<Gate>, at_insert: bool) -> Push {
    gate.arm();
    let hold = if at_insert {
        Hold {
            insert: Some(gate.clone()),
            complete: None,
        }
    } else {
        Hold {
            insert: None,
            complete: Some(gate.clone()),
        }
    };
    let handle = spawn_push(w, table, false, hold);
    bounded("the push reaching its gate", gate.wait_entered()).await;
    handle
}

async fn crash_push(handle: Push) {
    handle.abort();
    let _ = bounded("the aborted push", handle).await;
}

async fn push(w: &World, table: DictTable) -> Result<usize, String> {
    bounded(
        "a push",
        push_table_probed(&w.deps, table, false, Arc::new(NoProbe)),
    )
    .await
}

async fn push_claims(w: &World) -> i64 {
    pg_count(w, "SELECT count(*) FROM revenue.dict_push_claim").await
}

async fn expire_push_lease(w: &World) {
    sqlx::query(
        "UPDATE revenue.dict_push_claim SET lease_until = clock_timestamp() - interval '1 second'",
    )
    .execute(w.test.admin())
    .await
    .unwrap_or_else(|e| panic!("expire the push lease: {e}"));
}

fn dict_db(w: &World) -> String {
    w.ch.as_ref()
        .unwrap()
        .dbs
        .get("revenue_dict")
        .unwrap()
        .to_owned()
}

async fn ledger(w: &World, table: &str) -> Vec<(String, i64, bool)> {
    sqlx::query_as(
        "SELECT key, version, deleted FROM revenue.dict_pushed WHERE table_name = $1 ORDER BY key",
    )
    .bind(table)
    .fetch_all(w.test.admin())
    .await
    .unwrap()
}

const SEAT_COLS: &str =
    "source_id, seat_metadata_key, unlimited_free_threshold, version, is_deleted";

// ---- B1 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn the_push_holds_no_transaction_or_lock_while_clickhouse_is_called() {
    let gate = Gate::new();
    let w = world!("adc_b1", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, true).await;
    let held_at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
        .fetch_one(w.test.admin())
        .await
        .unwrap();

    // (a) No idle transaction older than the hold.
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
        "(a) a transaction is idle while ClickHouse is called"
    );
    // (b) The fence row is not locked.
    let fence = sqlx::query("SELECT 1 FROM revenue.purge_fence WHERE id FOR UPDATE NOWAIT")
        .fetch_optional(w.test.admin())
        .await;
    assert!(fence.is_ok(), "(b) the fence row is locked: {fence:?}");
    // (c) The table's advisory lock is free.
    let free: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtext('revenue.dict_push:seat_settings'))",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(free, "(c) the advisory lock of the table is held");
    // (d) One claim row with a one-entry manifest.
    let manifest: Vec<i32> =
        sqlx::query_scalar("SELECT jsonb_array_length(manifest) FROM revenue.dict_push_claim")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(manifest, [1], "(d) one claim with a one-entry manifest");

    gate.release();
    assert_eq!(bounded("the released push", handle).await.unwrap(), Ok(1));
    assert_eq!(
        final_rows(&w, "seat_settings", SEAT_COLS).await,
        [
            r#"{"source_id":"dt7c","seat_metadata_key":"plan_name","unlimited_free_threshold":500,"version":3,"is_deleted":0}"#
        ]
    );
    assert_eq!(
        ledger(&w, "seat_settings").await,
        [("dt7c".to_owned(), 3, false)]
    );
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- B2 / B3 -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_crash_after_the_insert_is_recovered_at_a_superseding_version() {
    let gate = Gate::new();
    let w = world!("adc_b2", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, false).await;
    crash_push(handle).await;
    assert_eq!(push_claims(&w).await, 1, "the claim remains");
    assert!(ledger(&w, "seat_settings").await.is_empty());

    // A live claim: the push is busy and writes nothing.
    assert_eq!(
        push(&w, DictTable::SeatSettings).await,
        Err("busy".to_owned())
    );
    assert_eq!(push_claims(&w).await, 1);

    expire_push_lease(&w).await;
    push(&w, DictTable::SeatSettings)
        .await
        .unwrap_or_else(|e| panic!("the recovering push failed: {e}"));
    assert_eq!(
        ledger(&w, "seat_settings").await,
        [("dt7c".to_owned(), 4, false)],
        "the recovery supersedes the attempted version 3"
    );
    assert_eq!(
        final_rows(&w, "seat_settings", SEAT_COLS).await,
        [
            r#"{"source_id":"dt7c","seat_metadata_key":"plan_name","unlimited_free_threshold":500,"version":4,"is_deleted":0}"#
        ],
        "one row for the key, at the superseding version"
    );
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_crash_before_the_insert_is_recovered() {
    let gate = Gate::new();
    let w = world!("adc_b3", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, true).await;
    crash_push(handle).await;
    assert_eq!(push_claims(&w).await, 1, "the claim remains");
    assert!(final_rows(&w, "seat_settings", SEAT_COLS).await.is_empty());

    expire_push_lease(&w).await;
    push(&w, DictTable::SeatSettings)
        .await
        .unwrap_or_else(|e| panic!("the recovering push failed: {e}"));
    assert_eq!(
        final_rows(&w, "seat_settings", SEAT_COLS).await,
        [
            r#"{"source_id":"dt7c","seat_metadata_key":"plan_name","unlimited_free_threshold":500,"version":4,"is_deleted":0}"#
        ]
    );
    assert_eq!(
        ledger(&w, "seat_settings").await,
        [("dt7c".to_owned(), 4, false)]
    );
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- B4 ----------------------------------------------------------------------------------------

const LINK_CUS: &str = "cus_DT7cAcme01";

async fn link_live_rows(w: &World) -> u64 {
    let ch = w.ch.as_ref().unwrap();
    ch.count(&format!(
        "SELECT count() FROM {}.customer_links FINAL \
         WHERE stripe_customer_id = '{LINK_CUS}' AND is_deleted = 0",
        dict_db(w)
    ))
    .await
}

async fn link_in_dictionary(w: &World) -> bool {
    reload(w, "customer_links_dict").await;
    let ch = w.ch.as_ref().unwrap();
    ch.strings(&format!(
        "SELECT toString(dictHas('{}.customer_links_dict', ('dt7c', '{LINK_CUS}')))",
        dict_db(w)
    ))
    .await
        == ["1"]
}

#[tokio::test]
async fn a_lost_acknowledgement_then_an_erasure_still_removes_the_link() {
    let gate = Gate::new();
    let w = world!("adc_b4", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, account_confidence, valid_from)
         VALUES ($1, $2, $3, 'acct:DT7c-acme', 'manual', 1, '2026-01-01T00:00:00Z')",
    )
    .bind(Uuid::now_v7())
    .bind(source.id)
    .bind(LINK_CUS)
    .execute(w.test.admin())
    .await
    .unwrap();
    change(
        &w,
        DictTable::CustomerLinks,
        "SELECT 1 WHERE $1::uuid IS NOT NULL",
        source.id,
    )
    .await;
    // The insert lands, the acknowledgement is lost.
    let handle = hold_push(&w, DictTable::CustomerLinks, &gate, false).await;
    crash_push(handle).await;
    assert_eq!(link_live_rows(&w).await, 1, "the insert landed");
    assert!(ledger(&w, "customer_links").await.is_empty());

    // The erasure removes the link in Postgres and enqueues the push.
    let h = handler(&w);
    let mut finished = false;
    for _ in 0..100 {
        let report = bounded(
            "an erase run",
            h.erase(&pcx(&w), &subject(&[LINK_CUS]), EraseMode::Pseudonymize),
        )
        .await
        .unwrap();
        if !report.has_pending() {
            finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(finished, "the erasure did not finish");
    assert_eq!(
        pg_count(&w, "SELECT count(*) FROM revenue.customer_link").await,
        0
    );

    expire_push_lease(&w).await;
    push(&w, DictTable::CustomerLinks)
        .await
        .unwrap_or_else(|e| panic!("the recovering push failed: {e}"));
    assert_eq!(
        link_live_rows(&w).await,
        0,
        "a live row of the link remains"
    );
    assert!(
        !link_in_dictionary(&w).await,
        "the dictionary maps the link"
    );

    // A full push keeps it removed.
    bounded("the full push", push_all(&w.deps)).await.unwrap();
    assert_eq!(link_live_rows(&w).await, 0, "the full push brought it back");
    assert!(!link_in_dictionary(&w).await);
    w.test.close().await.unwrap();
}

// ---- B5 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_ledger_moved_by_an_older_push_converges() {
    let gate = Gate::new();
    let w = world!("adc_b5", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, false).await;

    // What an older release's push does for the key: a different row at the next version in
    // ClickHouse, recorded in the ledger.
    let ch = w.ch.as_ref().unwrap();
    ch.handle
        .client()
        .query_raw(&format!(
            "INSERT INTO {}.seat_settings (source_id, seat_metadata_key, unlimited_free_threshold, version, is_deleted) \
             VALUES ('dt7c', 'older_key', 111, 4, 0)",
            dict_db(&w)
        ))
        .execute()
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO revenue.dict_pushed (table_name, key, version, hash, deleted, row, pushed_at)
         VALUES ('seat_settings', 'dt7c', 4, 'older-hash', false,
                 '{\"source_id\":\"dt7c\",\"seat_metadata_key\":\"older_key\",\"unlimited_free_threshold\":111}', now())
         ON CONFLICT (table_name, key) DO UPDATE
         SET version = EXCLUDED.version, hash = EXCLUDED.hash, deleted = EXCLUDED.deleted,
             row = EXCLUDED.row, pushed_at = EXCLUDED.pushed_at",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    // The Postgres row changes again.
    change(
        &w,
        DictTable::SeatSettings,
        "UPDATE revenue.seat_setting SET unlimited_free_threshold = 900, version = version + 1 WHERE source_id = $1",
        source.id,
    )
    .await;

    gate.release();
    bounded("the released push", handle)
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("the push failed: {e}"));
    let rows = final_rows(&w, "seat_settings", SEAT_COLS).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["seat_metadata_key"], "plan_name", "{row}");
    assert_eq!(row["unlimited_free_threshold"], 900, "{row}");
    let version = row["version"].as_i64().unwrap();
    assert!(
        version >= 5,
        "the newest version is below the older push: {row}"
    );
    let recorded: Vec<(i64, serde_json::Value)> = sqlx::query_as(
        "SELECT version, row FROM revenue.dict_pushed WHERE table_name = 'seat_settings'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, version, "the ledger names another version");
    assert_eq!(recorded[0].1["unlimited_free_threshold"], 900);
    assert_eq!(recorded[0].1["seat_metadata_key"], "plan_name");
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- B6 / B7 -----------------------------------------------------------------------------------

async fn table_rows(w: &World, table: &str) -> u64 {
    let ch = w.ch.as_ref().unwrap();
    ch.count(&format!("SELECT count() FROM {}.{table}", dict_db(w)))
        .await
}

#[tokio::test]
async fn a_plugin_purge_during_an_in_flight_push_fails_and_the_next_run_leaves_nothing() {
    let gate = Gate::new();
    let w = world!("adc_b6", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, true).await;

    let purge = bounded("the purge", crate::purge::run(&w)).await;
    assert_eq!(
        purge,
        Err(PurgeFailure("a dictionary push is in flight".into()))
    );

    gate.release();
    assert_eq!(
        bounded("the released push", handle).await.unwrap(),
        Err("disabled".to_owned())
    );
    assert_eq!(push_claims(&w).await, 0, "the claim remains");
    assert_eq!(table_rows(&w, "seat_settings").await, 0, "a row remains");

    let purge = bounded("the second purge", crate::purge::run(&w)).await;
    assert_eq!(purge, Ok(()));
    assert_eq!(table_rows(&w, "seat_settings").await, 0);
    assert_eq!(
        pg_count(&w, "SELECT count(*) FROM revenue.dict_pushed").await,
        0
    );
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_late_insert_after_an_older_purge_is_removed() {
    let gate = Gate::new();
    let w = world!("adc_b7", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, true).await;

    // An older release's purge: the fence, an empty table, no ledger; the claim is unknown to it.
    bounded(
        "the fence",
        wrapt_revenue::set_purge_fence(&w.deps, &w.system_cx()),
    )
    .await
    .unwrap();
    let ch = w.ch.as_ref().unwrap();
    ch.handle
        .client()
        .query_raw(&format!("TRUNCATE TABLE {}.seat_settings", dict_db(&w)))
        .execute()
        .await
        .unwrap();
    sqlx::query("DELETE FROM revenue.dict_pushed")
        .execute(w.test.admin())
        .await
        .unwrap();

    gate.release();
    assert_eq!(
        bounded("the released push", handle).await.unwrap(),
        Err("disabled".to_owned())
    );
    assert_eq!(
        table_rows(&w, "seat_settings").await,
        0,
        "the late row is left"
    );
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

// ---- B8 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_busy_push_snoozes_its_job() {
    let w = world!("adc_b8", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    // A live claim of the table.
    sqlx::query(
        "INSERT INTO revenue.dict_push_claim (table_name, id, claimed_at, lease_until)
         VALUES ('seat_settings', $1, clock_timestamp(), clock_timestamp() + interval '60 seconds')",
    )
    .bind(Uuid::now_v7())
    .execute(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        push(&w, DictTable::SeatSettings).await,
        Err("busy".to_owned()),
        "the mapping to a snoozed job is the unit test in dict.rs"
    );
    assert_eq!(table_rows(&w, "seat_settings").await, 0);
    assert_eq!(push_claims(&w).await, 1, "the live claim is not touched");
    w.test.close().await.unwrap();
}

// ---- B9 ----------------------------------------------------------------------------------------

/// Without ClickHouse a push fails before it claims: no claim is left to fail the purge.
#[tokio::test]
async fn a_push_without_clickhouse_takes_no_claim() {
    let w = World::new().await;
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    assert!(push(&w, DictTable::SeatSettings).await.is_err());
    assert_eq!(push_claims(&w).await, 0, "a claim was left behind");
    w.test.close().await.unwrap();
}

// ---- B10 - B13 ----------------------------------------------------

/// What an older release's push does for a seat key: a row at `version` in ClickHouse and in the
/// ledger (a removal when `deleted`).
async fn older_push(w: &World, version: i64, deleted: bool) {
    let ch = w.ch.as_ref().unwrap();
    ch.handle
        .client()
        .query_raw(&format!(
            "INSERT INTO {}.seat_settings (source_id, seat_metadata_key, unlimited_free_threshold, version, is_deleted) \
             VALUES ('dt7c', 'older_key', 111, {version}, {})",
            dict_db(w),
            u8::from(deleted)
        ))
        .execute()
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO revenue.dict_pushed (table_name, key, version, hash, deleted, row, pushed_at)
         VALUES ('seat_settings', 'dt7c', $1, 'older-hash', $2,
                 '{\"source_id\":\"dt7c\",\"seat_metadata_key\":\"older_key\",\"unlimited_free_threshold\":111}', now())
         ON CONFLICT (table_name, key) DO UPDATE
         SET version = EXCLUDED.version, hash = EXCLUDED.hash, deleted = EXCLUDED.deleted,
             row = EXCLUDED.row, pushed_at = EXCLUDED.pushed_at",
    )
    .bind(version)
    .bind(deleted)
    .execute(w.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_conflict_repair_supersedes_the_attempted_version() {
    let gate = Gate::new();
    let w = world!("adc_b10", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    change(
        &w,
        DictTable::SeatSettings,
        "UPDATE revenue.seat_setting SET version = 10 WHERE source_id = $1",
        source.id,
    )
    .await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, false).await;
    let attempted: Vec<i64> = sqlx::query_scalar(
        "SELECT (manifest -> 0 ->> 'version')::bigint FROM revenue.dict_push_claim",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(attempted, [10], "the claim attempts the Postgres version");

    // An older release's push removes the key at ledger version 2, and the row goes.
    older_push(&w, 2, true).await;
    change(
        &w,
        DictTable::SeatSettings,
        "DELETE FROM revenue.seat_setting WHERE source_id = $1",
        source.id,
    )
    .await;

    gate.release();
    bounded("the released push", handle)
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("the push failed: {e}"));
    assert!(
        final_rows(&w, "seat_settings", SEAT_COLS).await.is_empty(),
        "a live row of the removed key remains: {:?}",
        final_rows(&w, "seat_settings", SEAT_COLS).await
    );
    let newest =
        w.ch.as_ref()
            .unwrap()
            .count(&format!(
                "SELECT max(version) FROM {}.seat_settings",
                dict_db(&w)
            ))
            .await;
    assert!(newest > 10, "the newest version {newest} is not above 10");
    let recorded = ledger(&w, "seat_settings").await;
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert!(recorded[0].2, "the ledger does not record a removal");
    assert!(recorded[0].1 > 10, "the removal is at {}", recorded[0].1);
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

/// A probe that moves the ledger of the seat key at every completion, like an older release's
/// push that always wins the race (while `on`).
struct Mover {
    pool: sqlx::PgPool,
    n: std::sync::atomic::AtomicI64,
    on: std::sync::atomic::AtomicBool,
    insert: Option<Arc<Gate>>,
}

#[async_trait]
impl PushProbe for Mover {
    async fn before_insert(&self, _claim: Uuid) {
        if let Some(g) = &self.insert {
            g.pass().await;
        }
    }

    async fn before_complete(&self, _claim: Uuid) {
        use std::sync::atomic::Ordering;
        if !self.on.load(Ordering::SeqCst) {
            return;
        }
        let version = 100 + self.n.fetch_add(1, Ordering::SeqCst);
        sqlx::query(
            "INSERT INTO revenue.dict_pushed (table_name, key, version, hash, deleted, row, pushed_at)
             VALUES ('seat_settings', 'dt7c', $1, 'older-hash', false,
                     '{\"source_id\":\"dt7c\",\"seat_metadata_key\":\"older_key\",\"unlimited_free_threshold\":111}', now())
             ON CONFLICT (table_name, key) DO UPDATE SET version = EXCLUDED.version",
        )
        .bind(version)
        .execute(&self.pool)
        .await
        .unwrap();
    }
}

fn mover(w: &World, insert: Option<Arc<Gate>>) -> Arc<Mover> {
    Arc::new(Mover {
        pool: w.test.admin().clone(),
        n: std::sync::atomic::AtomicI64::new(0),
        on: std::sync::atomic::AtomicBool::new(true),
        insert,
    })
}

/// A repair that keeps conflicting is never reported as done: the push answers busy, and the
/// claim stays (expired, with the conflicted key) until a later push repairs it.
#[tokio::test]
async fn a_repair_that_keeps_conflicting_answers_busy_and_stays_durable() {
    let w = world!("adc_b11b", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let m = mover(&w, None);
    let answer = bounded(
        "the conflicting push",
        push_table_probed(&w.deps, DictTable::SeatSettings, false, m.clone()),
    )
    .await;
    assert_eq!(answer, Err("busy".to_owned()), "conflicts left unresolved");
    let left: Vec<(bool, i32)> = sqlx::query_as(
        "SELECT lease_until <= clock_timestamp(), jsonb_array_length(manifest)
         FROM revenue.dict_push_claim",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        left,
        [(true, 1)],
        "an expired claim keeps the conflicted key"
    );

    m.on.store(false, std::sync::atomic::Ordering::SeqCst);
    push(&w, DictTable::SeatSettings)
        .await
        .unwrap_or_else(|e| panic!("the repairing push failed: {e}"));
    let rows = final_rows(&w, "seat_settings", SEAT_COLS).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["seat_metadata_key"], "plan_name", "{row}");
    assert_eq!(row["unlimited_free_threshold"], 500, "{row}");
    let recorded = ledger(&w, "seat_settings").await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].1, row["version"].as_i64().unwrap());
    assert!(recorded[0].1 > 102, "{recorded:?}");
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_conflict_found_before_a_crash_is_still_repaired() {
    let at_complete = Gate::new();
    let at_repair = Gate::new();
    let w = world!("adc_b11", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    at_complete.arm();
    let deps = w.deps.clone();
    let hold = Hold {
        insert: Some(at_repair.clone()),
        complete: Some(at_complete.clone()),
    };
    let handle: Push = tokio::spawn(async move {
        push_table_probed(&deps, DictTable::SeatSettings, false, Arc::new(hold)).await
    });
    bounded(
        "the push reaching its completion",
        at_complete.wait_entered(),
    )
    .await;

    older_push(&w, 4, false).await;
    change(
        &w,
        DictTable::SeatSettings,
        "UPDATE revenue.seat_setting SET unlimited_free_threshold = 900, version = version + 1 WHERE source_id = $1",
        source.id,
    )
    .await;

    // The completion finds the conflict; the repair's insert is held, then the process dies.
    at_repair.arm();
    at_complete.release();
    bounded("the repair reaching its insert", at_repair.wait_entered()).await;
    crash_push(handle).await;
    let left: Vec<String> =
        sqlx::query_scalar("SELECT manifest -> 0 ->> 'key' FROM revenue.dict_push_claim")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(left, ["dt7c"], "the conflicted key is still in the claim");

    expire_push_lease(&w).await;
    push(&w, DictTable::SeatSettings)
        .await
        .unwrap_or_else(|e| panic!("the repairing push failed: {e}"));
    let rows = final_rows(&w, "seat_settings", SEAT_COLS).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["seat_metadata_key"], "plan_name", "{row}");
    assert_eq!(row["unlimited_free_threshold"], 900, "{row}");
    let recorded: Vec<(i64, serde_json::Value)> = sqlx::query_as(
        "SELECT version, row FROM revenue.dict_pushed WHERE table_name = 'seat_settings'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, row["version"].as_i64().unwrap());
    assert_eq!(recorded[0].1["unlimited_free_threshold"], 900);
    assert_eq!(push_claims(&w).await, 0);
    w.test.close().await.unwrap();
}

/// Polls (bounded) until the table is empty and no claim is left.
async fn settles_empty(w: &World) {
    for _ in 0..100 {
        if table_rows(w, "seat_settings").await == 0 && push_claims(w).await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "no clean-up: {} rows, {} claims",
        table_rows(w, "seat_settings").await,
        push_claims(w).await
    );
}

#[tokio::test]
async fn a_cancelled_push_finishes_its_insert_and_cleans_up_after_an_older_purge() {
    let gate = Gate::new();
    let w = world!("adc_b12", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    gate.arm();
    let deps = w.deps.clone();
    let hold = Hold {
        insert: Some(gate.clone()),
        complete: None,
    };
    let handle: Push = tokio::spawn(async move {
        push_table_probed_with(
            &deps,
            DictTable::SeatSettings,
            false,
            Arc::new(hold),
            PushOptions::default(),
        )
        .await
    });
    bounded("the push reaching its gate", gate.wait_entered()).await;
    // The job is cancelled: the future that awaits the push is dropped.
    crash_push(handle).await;

    // An older release's purge: the fence, an empty table, no ledger; the claim is unknown to it.
    bounded(
        "the fence",
        wrapt_revenue::set_purge_fence(&w.deps, &w.system_cx()),
    )
    .await
    .unwrap();
    let ch = w.ch.as_ref().unwrap();
    ch.handle
        .client()
        .query_raw(&format!("TRUNCATE TABLE {}.seat_settings", dict_db(&w)))
        .execute()
        .await
        .unwrap();
    sqlx::query("DELETE FROM revenue.dict_pushed")
        .execute(w.test.admin())
        .await
        .unwrap();

    gate.release();
    settles_empty(&w).await;
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_failed_insert_with_the_fence_set_cleans_up_and_releases() {
    let gate = Gate::new();
    let w = world!("adc_b13", Options::default());
    w.gate(true).await;
    let source = w.bare_source("dt7c").await;
    change(&w, DictTable::SeatSettings, SEAT_INSERT, source.id).await;
    let handle = hold_push(&w, DictTable::SeatSettings, &gate, true).await;

    // The purge sets the fence; the insert then fails (its table is gone).
    bounded(
        "the fence",
        wrapt_revenue::set_purge_fence(&w.deps, &w.system_cx()),
    )
    .await
    .unwrap();
    let ch = w.ch.as_ref().unwrap();
    for sql in [
        format!("DROP DICTIONARY {}.seat_settings_dict", dict_db(&w)),
        format!("DROP TABLE {}.seat_settings", dict_db(&w)),
    ] {
        ch.handle.client().query_raw(&sql).execute().await.unwrap();
    }

    gate.release();
    assert_eq!(
        bounded("the released push", handle).await.unwrap(),
        Err("disabled".to_owned())
    );
    assert_eq!(push_claims(&w).await, 0, "the claim remains");
    w.test.close().await.unwrap();
}
