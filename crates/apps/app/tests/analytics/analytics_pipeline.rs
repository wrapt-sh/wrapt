//! The ingestion pipeline end to end under faults (DT3a A16, plan D5, D14): the
//! edge runs in process with the real ClickHouse and S3 sinks behind switches, and the real
//! reconciler repairs what ClickHouse lacks from the archive. After every scenario the certified
//! counts (`LIMIT 1 BY uuid`), the `experiment_exposures` count and the consent-record count equal
//! the sent set.
//!
//! The faults are switches in wrappers around the real sinks (no container is stopped); a
//! "crash" turns both sinks off for good and abandons the edge without a shutdown, so no further
//! manifest, `closed` marker or object is written, as when a process dies. The edge's clock runs
//! in real time from a chosen start, so the tests that cross a minute or an hour boundary wait a
//! few seconds. Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and
//! `WRAPT_TEST_S3_*` (each test skips without them and fails under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use crate::fixtures;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fixtures::{ANON, consent, evidence, identify, msg_id, page, snapshot, track, ts};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use support::analytics_world::*;
use tower::ServiceExt;
use wrapt_collect::batch::{CounterValues, Ingestor, SealedBatch};
use wrapt_collect::clock::Clock;
use wrapt_collect::config::{ArchiveConfig, BatchConfig};
use wrapt_collect::sinks::archive::S3ArchiveStore;
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_collect::sinks::{ArchiveBucket, ArchiveStore, EventSink, SinkError, Table};
use wrapt_collect::{EdgeState, HttpSettings, Readiness, ScriptFiles, edge_router};
use wrapt_config::Secret;

const WRITE_KEY: &str = "hxs_example_write_key";
const BROWSER_KEY: &str = "hxk_example";
const HOST: &str = "www.shop.example";

/// The switches of one edge: ClickHouse and S3 down, and a dead process (both down for good).
#[derive(Default)]
struct Faults {
    clickhouse_down: AtomicBool,
    s3_down: AtomicBool,
    dead: AtomicBool,
}

impl Faults {
    fn clickhouse_is_down(&self) -> bool {
        self.clickhouse_down.load(Ordering::SeqCst) || self.dead.load(Ordering::SeqCst)
    }
    fn s3_is_down(&self) -> bool {
        self.s3_down.load(Ordering::SeqCst) || self.dead.load(Ordering::SeqCst)
    }
}

struct FaultySink {
    inner: ClickHouseSink,
    faults: Arc<Faults>,
}

#[async_trait]
impl EventSink for FaultySink {
    async fn insert(&self, table: Table, batch: &SealedBatch) -> Result<(), SinkError> {
        if self.faults.clickhouse_is_down() {
            return Err(SinkError::Unavailable("ClickHouse is down".to_owned()));
        }
        self.inner.insert(table, batch).await
    }
}

struct FaultyStore {
    inner: S3ArchiveStore,
    faults: Arc<Faults>,
}

#[async_trait]
impl ArchiveStore for FaultyStore {
    async fn put(&self, bucket: ArchiveBucket, key: &str, body: Vec<u8>) -> Result<(), SinkError> {
        if self.faults.s3_is_down() {
            return Err(SinkError::Unavailable("S3 is down".to_owned()));
        }
        self.inner.put(bucket, key, body).await
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One edge process: the router, its ingestor and its switches.
struct Edge {
    app: Router,
    ingestor: Arc<Ingestor>,
    faults: Arc<Faults>,
    clock: Clock,
}

impl Edge {
    /// Starts an edge whose clock reads `start` now, writing into the world's databases and
    /// buckets.
    fn start(w: &World, start: &str) -> Self {
        let faults = Arc::new(Faults::default());
        let env = |n: &str| std::env::var(n).unwrap_or_default();
        let archive = ArchiveConfig {
            endpoint: env("WRAPT_TEST_S3_ENDPOINT"),
            region: std::env::var("WRAPT_TEST_S3_REGION").unwrap_or_else(|_| "garage".into()),
            access_key_id: Secret::new(env("WRAPT_TEST_S3_ACCESS_KEY")),
            secret_access_key: Secret::new(env("WRAPT_TEST_S3_SECRET_KEY")),
            events_bucket: w.raw.clone(),
            pii_bucket: w.pii.clone(),
            force_path_style: true,
        };
        let cfg = BatchConfig {
            retry_initial_ms: 100,
            retry_max_ms: 500,
            sink_timeout_secs: 5,
            shutdown_grace_secs: 5,
            ..BatchConfig::default()
        };
        let clock = Clock::starting_at(ts(start));
        let ingestor = Arc::new(Ingestor::start(
            cfg,
            "collect-0",
            clock,
            Arc::new(FaultySink {
                inner: ClickHouseSink::new(&w.handle, &w.db),
                faults: faults.clone(),
            }),
            Arc::new(FaultyStore {
                inner: S3ArchiveStore::new(&archive, Duration::from_secs(5)),
                faults: faults.clone(),
            }),
        ));
        let readiness = Readiness::new();
        readiness.set_ready();
        let handle = wrapt_collect::snapshot::SnapshotHandle::default();
        let mut snap = snapshot();
        snap.properties[0].write_key_hashes = vec![sha256_hex(WRITE_KEY)];
        handle.set(snap);
        let state = EdgeState {
            readiness,
            snapshot: handle,
            pipeline: fixtures::pipeline_arc(true).clone(),
            ingestor: ingestor.clone(),
            clock,
            settings: Arc::new(HttpSettings {
                country_header: "CloudFront-Viewer-Country".into(),
                region_header: "CloudFront-Viewer-Country-Region".into(),
                trust_country_header: true,
                trust_forwarded_host: false,
                way: wrapt_collect::Way::Edge,
            }),
            policy: None,
            scripts: Arc::new(ScriptFiles::default()),
        };
        Self {
            app: edge_router(state),
            ingestor,
            faults,
            clock,
        }
    }

    async fn post(&self, request: Request<Body>) -> StatusCode {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let _ = response.into_body().collect().await;
        status
    }

    /// `POST /v1/batch` with the server write key.
    async fn server(&self, messages: &[Value]) -> StatusCode {
        let auth = format!("Basic {}", STANDARD.encode(format!("{WRITE_KEY}:")));
        let body = json!({"batch": messages, "sentAt": "2026-10-27T10:00:00Z"});
        self.post(
            Request::post("/v1/batch")
                .header("content-type", "application/json")
                .header("authorization", auth)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    /// `POST /v1/e` as a browser in the US.
    async fn browser(&self, messages: &[Value]) -> StatusCode {
        let body =
            json!({"writeKey": BROWSER_KEY, "sentAt": "2026-10-27T10:00:00Z", "batch": messages});
        self.post(
            Request::post("/v1/e")
                .header("content-type", "text/plain")
                .header("cloudfront-viewer-country", "US")
                .header("user-agent", fixtures::UA)
                .header("origin", format!("https://{HOST}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    fn counters(&self) -> CounterValues {
        self.ingestor.counters()
    }

    /// Waits (real time) until `done` holds.
    async fn wait(&self, what: &str, done: impl Fn(CounterValues) -> bool) {
        for _ in 0..400 {
            if done(self.counters()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}: {:?}", self.counters());
    }

    /// Waits until every sealed batch is archived or, for a refused server batch, dropped (and at
    /// least `n` were sealed).
    async fn archived(&self, n: u64) {
        // Past the 500 ms seal.
        tokio::time::sleep(Duration::from_millis(900)).await;
        self.wait("every sealed batch to be archived", |c| {
            c.batches_sealed >= n && c.archive_batches_ok + c.batches_dropped == c.batches_sealed
        })
        .await;
    }

    /// Waits until the edge's clock reads `at` or later.
    async fn until(&self, at: &str) {
        while self.clock.now() < at.parse::<jiff::Timestamp>().unwrap() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// A graceful stop: the final manifest and the `closed` marker.
    async fn stop(&self) {
        self.ingestor.shutdown().await;
    }

    /// A crash: nothing more is written, and no shutdown runs.
    fn crash(self) {
        self.faults.dead.store(true, Ordering::SeqCst);
        drop(self.app);
        drop(self.ingestor);
    }
}

fn server_message(n: u32) -> Value {
    json!({
        "type": "track", "event": "invoice_paid", "userId": "user-42",
        "messageId": msg_id(n), "timestamp": "2026-10-27T09:59:59Z",
        "properties": {"amount": 12}
    })
}

fn exposure(n: u32) -> Value {
    let mut m = track(n, "experiment_exposure", consent("granted"));
    m["properties"] = json!({
        "experiment_key": "checkout-cta",
        "experiment_id": "0190a5c0-0000-7000-8000-0000000000e1",
        "phase": 1, "variation_key": "b", "variation_index": 1,
        "unit_type": "visitor", "unit_id": ANON,
        "flag_key": "checkout-cta", "hash_version": 1,
        "sdk": "web-sdk", "sdk_version": "1.4.0", "source": "browser"
    });
    m
}

async fn exposures(w: &World) -> u64 {
    w.ch_u64("SELECT count() FROM (SELECT uuid FROM `{db}`.experiment_exposures LIMIT 1 BY uuid)")
        .await
}

/// A world and an edge starting at `start`, or `None` without the services.
async fn setup(name: &str, start: &str) -> Option<(World, Edge)> {
    let w = world(name).await?;
    let edge = Edge::start(&w, start);
    Some((w, edge))
}

#[tokio::test]
async fn with_clickhouse_down_the_archive_carries_the_rows_and_the_reconciler_loads_them() {
    let Some((w, edge)) = setup("pipeline_ch_down", "2026-10-27T10:00:10Z").await else {
        return;
    };
    edge.faults.clickhouse_down.store(true, Ordering::SeqCst);
    // The archive makes the batch durable: a server SDK is told 200.
    let server: Vec<Value> = (1..=3).map(server_message).collect();
    assert_eq!(edge.server(&server).await, StatusCode::OK);
    assert_eq!(
        edge.browser(&[
            page(10, consent("granted")),
            page(11, consent("granted")),
            exposure(12)
        ])
        .await,
        StatusCode::ACCEPTED
    );
    edge.archived(1).await;
    edge.stop().await;
    assert_eq!(w.events().await, 0, "nothing reached ClickHouse");

    w.now("2026-10-27T10:05:00Z");
    let report = w.reconcile().await;
    assert!(report.parts_loaded >= 1, "{report:?}");
    assert_eq!(w.events().await, 6);
    assert_eq!(exposures(&w).await, 1);
    assert_eq!(
        w.reconcile().await.parts_loaded,
        0,
        "a second run loads nothing"
    );
    assert_eq!(w.events().await, 6);
    w.cleanup().await;
}

#[tokio::test]
async fn with_s3_down_clickhouse_makes_the_batch_durable_and_the_archive_catches_up() {
    let Some((w, edge)) = setup("pipeline_s3_down", "2026-10-27T10:00:10Z").await else {
        return;
    };
    edge.faults.s3_down.store(true, Ordering::SeqCst);
    let server: Vec<Value> = (1..=3).map(server_message).collect();
    assert_eq!(edge.server(&server).await, StatusCode::OK);
    assert_eq!(
        edge.browser(&[page(10, consent("granted")), exposure(11)])
            .await,
        StatusCode::ACCEPTED
    );
    // Past the 500 ms seal of the browser rows.
    tokio::time::sleep(Duration::from_millis(900)).await;
    edge.wait("the ClickHouse inserts", |c| {
        c.batches_sealed >= 1 && c.clickhouse_batches_ok == c.batches_sealed
    })
    .await;
    assert_eq!(edge.counters().archive_batches_ok, 0);
    assert_eq!(w.events().await, 5, "ClickHouse has the rows already");

    // S3 returns: the retries write the objects (the registration manifest first).
    edge.faults.s3_down.store(false, Ordering::SeqCst);
    edge.archived(1).await;
    edge.stop().await;

    w.now("2026-10-27T10:05:00Z");
    let report = w.reconcile().await;
    assert_eq!(
        (report.missing_found, report.parts_loaded),
        (0, 0),
        "{report:?}"
    );
    assert_eq!(w.events().await, 5);
    assert_eq!(exposures(&w).await, 1);
    w.cleanup().await;
}

#[tokio::test]
async fn with_both_down_a_server_gets_503_and_the_browser_rows_are_retried_until_durable() {
    let Some((w, edge)) = setup("pipeline_both_down", "2026-10-27T10:00:10Z").await else {
        return;
    };
    edge.faults.clickhouse_down.store(true, Ordering::SeqCst);
    edge.faults.s3_down.store(true, Ordering::SeqCst);
    let server: Vec<Value> = (1..=3).map(server_message).collect();
    assert_eq!(edge.server(&server).await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        edge.browser(&[page(10, consent("granted")), exposure(11)])
            .await,
        StatusCode::ACCEPTED
    );

    edge.faults.clickhouse_down.store(false, Ordering::SeqCst);
    edge.faults.s3_down.store(false, Ordering::SeqCst);
    edge.archived(1).await;
    // The server SDK retries the refused batch.
    assert_eq!(edge.server(&server).await, StatusCode::OK);
    edge.archived(2).await;
    edge.stop().await;

    w.now("2026-10-27T10:05:00Z");
    w.reconcile().await;
    assert_eq!(
        w.events().await,
        5,
        "3 server events and 2 browser events, once each"
    );
    assert_eq!(exposures(&w).await, 1);
    w.cleanup().await;
}

#[tokio::test]
async fn a_form_identification_during_a_clickhouse_outage_reaches_the_trait_queue() {
    let Some((w, edge)) = setup("pipeline_identify", "2026-10-27T10:00:10Z").await else {
        return;
    };
    edge.faults.clickhouse_down.store(true, Ordering::SeqCst);
    assert_eq!(
        edge.browser(&[identify(1, consent("granted"))]).await,
        StatusCode::ACCEPTED
    );
    edge.archived(1).await;
    edge.stop().await;
    assert_eq!(w.trait_rows().await, 0);

    w.now("2026-10-27T10:05:00Z");
    w.reconcile().await;
    assert_eq!(
        w.trait_rows().await,
        1,
        "the traits came from the PII object"
    );
    w.cleanup().await;
}

#[tokio::test]
async fn an_evidence_only_request_during_a_clickhouse_outage_keeps_its_consent_record() {
    let Some((w, edge)) = setup("pipeline_evidence", "2026-10-27T10:00:10Z").await else {
        return;
    };
    edge.faults.clickhouse_down.store(true, Ordering::SeqCst);
    assert_eq!(
        edge.browser(&[evidence(1, "banner")]).await,
        StatusCode::ACCEPTED
    );
    edge.archived(1).await;
    edge.stop().await;
    assert_eq!(w.consent_rows().await, 0);

    w.now("2026-10-27T10:05:00Z");
    w.reconcile().await;
    assert_eq!(
        w.consent_rows().await,
        1,
        "the consent record was loaded by uuid"
    );
    assert_eq!(
        w.events().await,
        0,
        "an evidence-only batch has no event rows"
    );
    // A second run does not duplicate it.
    w.reconcile().await;
    assert_eq!(w.consent_rows().await, 1);
    w.cleanup().await;
}

#[tokio::test]
async fn an_edge_that_dies_before_its_first_minute_manifest_is_found_and_repaired() {
    let Some((w, edge)) = setup("pipeline_crash", "2026-10-27T10:00:10Z").await else {
        return;
    };
    edge.faults.clickhouse_down.store(true, Ordering::SeqCst);
    let server: Vec<Value> = (1..=3).map(server_message).collect();
    assert_eq!(edge.server(&server).await, StatusCode::OK);
    assert_eq!(
        edge.browser(&[
            page(10, consent("granted")),
            exposure(11),
            identify(12, consent("granted")),
            evidence(13, "banner"),
        ])
        .await,
        StatusCode::ACCEPTED
    );
    edge.archived(1).await;
    // The registration manifest and the archive objects exist; the first minute manifest (10:01)
    // does not: the pod dies at 10:00:1x.
    assert!(edge.clock.now() < ts("2026-10-27T10:01:00Z"));
    edge.crash();

    w.now("2026-10-27T10:30:00Z");
    w.reconcile().await;
    let pods: Vec<(String, bool, bool)> = sqlx::query_as(
        "SELECT pod, closed_at IS NOT NULL, repaired_at IS NOT NULL FROM analytics.archive_pod",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(pods.len(), 1, "{pods:?}");
    assert_eq!(
        (pods[0].1, pods[0].2),
        (false, true),
        "found by listing its prefixes"
    );
    assert_eq!(
        w.events().await,
        3 + 1 + 1 + 1,
        "server, page, exposure, identify events"
    );
    assert_eq!(exposures(&w).await, 1);
    assert_eq!(w.trait_rows().await, 1);
    assert_eq!(w.consent_rows().await, 1);
    w.cleanup().await;
}

#[tokio::test]
async fn an_edge_that_dies_across_an_hour_boundary_is_repaired_from_the_neighbouring_hour() {
    let Some((w, edge)) = setup("pipeline_crash_hour", "2026-10-27T10:59:50Z").await else {
        return;
    };
    edge.faults.clickhouse_down.store(true, Ordering::SeqCst);
    // Batch A is archived under hour 10 and listed by the 11:00 manifest (minute 10:59).
    assert_eq!(
        edge.server(&[server_message(1), server_message(2)]).await,
        StatusCode::OK
    );
    edge.archived(1).await;
    edge.until("2026-10-27T11:00:03Z").await;
    // Batch B is archived under hour 11; the pod dies before the 11:01 manifest.
    assert_eq!(
        edge.browser(&[page(10, consent("granted")), exposure(11)])
            .await,
        StatusCode::ACCEPTED
    );
    edge.archived(2).await;
    assert!(edge.clock.now() < ts("2026-10-27T11:01:00Z"));
    edge.crash();

    w.now("2026-10-27T11:30:00Z");
    w.reconcile().await;
    let repaired: bool =
        sqlx::query_scalar("SELECT bool_and(repaired_at IS NOT NULL) FROM analytics.archive_pod")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(repaired);
    assert_eq!(
        w.events().await,
        4,
        "2 server events, a page and an exposure"
    );
    assert_eq!(exposures(&w).await, 1);
    w.cleanup().await;
}

#[tokio::test]
async fn a_batch_sent_again_counts_once_whether_or_not_its_first_copy_was_acknowledged() {
    let Some((w, edge)) = setup("pipeline_resend", "2026-10-27T10:00:10Z").await else {
        return;
    };
    let server: Vec<Value> = (1..=3).map(server_message).collect();
    let browser = [
        page(10, consent("granted")),
        exposure(11),
        evidence(12, "banner"),
    ];
    // Everything healthy: sent, then sent again (a client that lost the answer retries; the second
    // copy is a new batch with a new insert token, "outside the window").
    assert_eq!(edge.server(&server).await, StatusCode::OK);
    assert_eq!(edge.browser(&browser).await, StatusCode::ACCEPTED);
    edge.archived(1).await;
    assert_eq!(edge.server(&server).await, StatusCode::OK);
    assert_eq!(edge.browser(&browser).await, StatusCode::ACCEPTED);
    edge.archived(2).await;
    edge.stop().await;

    w.now("2026-10-27T10:05:00Z");
    let report = w.reconcile().await;
    assert_eq!(
        (report.missing_found, report.parts_loaded),
        (0, 0),
        "{report:?}"
    );
    assert_eq!(
        w.events().await,
        5,
        "3 server events, a page and an exposure"
    );
    assert!(w.event_rows().await >= 5, "duplicates may exist raw");
    assert_eq!(exposures(&w).await, 1);
    assert_eq!(w.consent_rows().await, 1);
    // Reconciling again changes nothing.
    w.reconcile().await;
    assert_eq!(w.events().await, 5);
    assert_eq!(w.consent_rows().await, 1);
    w.cleanup().await;
}
