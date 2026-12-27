//! A12 against the lane's ClickHouse (`TestClickHouse`, DT2 migrations) and Garage
//! (`WRAPT_TEST_S3_*`, per-test buckets): the happy path through the real sinks and an outage
//! of each. Skipped without the variables, and failing under `CI` (the repo convention of
//! `TestClickHouse::require` and the files service's Garage tests). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use crate::rows;

use std::sync::Arc;
use std::time::Duration;

use aws_sdk_s3::Client;
use rows::{consent, event, forward, id, pii};
use uuid::Uuid;
use wrapt_analytics_clickhouse::SCHEMA;
use wrapt_analytics_ingest::archive::{self, Record};
use wrapt_analytics_ingest::manifest::{ClosedMarker, Manifest};
use wrapt_clickhouse::migrate::{Migration, SchemaSpec, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig};
use wrapt_collect::batch::{Ingestor, Rows, ServerAck};
use wrapt_collect::clock::Clock;
use wrapt_collect::config::{ArchiveConfig, BatchConfig};
use wrapt_collect::sinks::archive::{S3ArchiveStore, build_client};
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_config::Secret;

struct Ch {
    _test: TestClickHouse,
    handle: ClickHouse,
    db: String,
}

async fn clickhouse(name: &str) -> Option<Ch> {
    let test = TestClickHouse::require(name)?;
    test.ensure_dict_user().await;
    let dbs = test.databases(&["analytics", "dim"]);
    let handle = test.handle(dbs.clone());
    let migrations: Vec<Migration> = SCHEMA
        .migrations
        .iter()
        .map(|m| Migration {
            version: m.version,
            name: m.name,
            sql: m.sql,
        })
        .collect();
    let migrations: &'static [Migration] = Box::leak(migrations.into_boxed_slice());
    let spec = SchemaSpec {
        owner: SCHEMA.owner,
        databases: SCHEMA.databases,
        ledger_database: SCHEMA.ledger_database,
        migrations,
    };
    run(&handle, &spec, handle.databases(), &test.lock())
        .await
        .unwrap();
    let db = dbs.get("analytics").unwrap().to_owned();
    Some(Ch {
        _test: test,
        handle,
        db,
    })
}

impl Ch {
    async fn count(&self, sql: &str) -> u64 {
        self.handle
            .client()
            .query_raw(&sql.replace("{db}", &self.db))
            .fetch_one::<u64>()
            .await
            .unwrap()
    }
}

struct Garage {
    cfg: ArchiveConfig,
    client: Client,
}

impl Garage {
    fn connect(name: &str) -> Option<Self> {
        let get = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
        let (Some(endpoint), Some(access), Some(secret)) = (
            get("WRAPT_TEST_S3_ENDPOINT"),
            get("WRAPT_TEST_S3_ACCESS_KEY"),
            get("WRAPT_TEST_S3_SECRET_KEY"),
        ) else {
            assert!(
                std::env::var_os("CI").is_none(),
                "WRAPT_TEST_S3_* is not set but CI is: the Garage tests must run in CI"
            );
            eprintln!(
                "skipping {name}: WRAPT_TEST_S3_ENDPOINT/_ACCESS_KEY/_SECRET_KEY are not set"
            );
            return None;
        };
        let random = Uuid::now_v7().simple().to_string();
        let prefix = format!("t{}", &random[random.len() - 12..]);
        let cfg = ArchiveConfig {
            endpoint,
            region: get("WRAPT_TEST_S3_REGION").unwrap_or_else(|| "garage".to_owned()),
            access_key_id: Secret::new(access),
            secret_access_key: Secret::new(secret),
            events_bucket: format!("{prefix}-raw"),
            pii_bucket: format!("{prefix}-pii"),
            force_path_style: true,
        };
        let client = build_client(&cfg, Duration::from_secs(30));
        Some(Self { cfg, client })
    }

    async fn create_buckets(&self) {
        for bucket in [&self.cfg.events_bucket, &self.cfg.pii_bucket] {
            self.client
                .create_bucket()
                .bucket(bucket)
                .send()
                .await
                .unwrap();
        }
    }

    async fn keys(&self, bucket: &str) -> Vec<String> {
        let out = self
            .client
            .list_objects_v2()
            .bucket(bucket)
            .send()
            .await
            .unwrap();
        let mut keys: Vec<String> = out
            .contents()
            .iter()
            .filter_map(|o| o.key().map(str::to_owned))
            .collect();
        keys.sort();
        keys
    }

    async fn get(&self, bucket: &str, key: &str) -> Vec<u8> {
        self.client
            .get_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap()
            .to_vec()
    }

    async fn cleanup(&self) {
        for bucket in [&self.cfg.events_bucket, &self.cfg.pii_bucket] {
            for key in self.keys(bucket).await {
                let _ = self
                    .client
                    .delete_object()
                    .bucket(bucket)
                    .key(key)
                    .send()
                    .await;
            }
            let _ = self.client.delete_bucket().bucket(bucket).send().await;
        }
    }
}

fn batch_cfg() -> BatchConfig {
    BatchConfig {
        max_age_ms: 50,
        retry_initial_ms: 50,
        retry_max_ms: 200,
        sink_timeout_secs: 10,
        shutdown_grace_secs: 10,
        ..BatchConfig::default()
    }
}

fn now_ms() -> i64 {
    Clock::system().now().as_millisecond()
}

fn request() -> Rows {
    let now = now_ms();
    Rows {
        events: vec![event(1, 7, now), event(2, 7, now)],
        consent_records: vec![consent(3, 7, now)],
        identify_rows: vec![pii(4, now)],
        forward_rows: vec![forward(5)],
    }
}

fn ingestor(ch: &ClickHouse, db: &str, garage: &Garage) -> Ingestor {
    Ingestor::start(
        batch_cfg(),
        "collect",
        Clock::system(),
        Arc::new(ClickHouseSink::new(ch, db)),
        Arc::new(S3ArchiveStore::new(&garage.cfg, Duration::from_secs(10))),
    )
}

#[tokio::test]
async fn a_server_batch_reaches_clickhouse_and_the_archive_and_shutdown_closes_the_pod() {
    let Some(ch) = clickhouse("real_sinks_happy").await else {
        return;
    };
    let Some(garage) = Garage::connect("real_sinks_happy") else {
        return;
    };
    garage.create_buckets().await;
    let ingestor = ingestor(&ch.handle, &ch.db, &garage);

    assert_eq!(ingestor.submit_server(request()).await, ServerAck::Durable);

    // ClickHouse: every table has its rows, all stamped with one batch id.
    assert_eq!(ch.count("SELECT count() FROM {db}.events").await, 2);
    assert_eq!(
        ch.count("SELECT count() FROM {db}.consent_records").await,
        1
    );
    assert_eq!(
        ch.count("SELECT count() FROM {db}.identify_pii_queue")
            .await,
        1
    );
    assert_eq!(
        ch.count("SELECT count() FROM {db}.forward_context").await,
        1
    );
    assert_eq!(
        ch.count(
            "SELECT uniqExact(batch_id) FROM (SELECT batch_id FROM {db}.events \
             UNION ALL SELECT batch_id FROM {db}.consent_records \
             UNION ALL SELECT batch_id FROM {db}.identify_pii_queue)"
        )
        .await,
        1
    );

    ingestor.shutdown().await;

    // Garage: the event object, the PII object (other bucket), the manifests and `closed`.
    let event_keys = garage.keys(&garage.cfg.events_bucket).await;
    let objects: Vec<&String> = event_keys
        .iter()
        .filter(|k| k.starts_with("events/"))
        .collect();
    assert_eq!(objects.len(), 1, "{event_keys:?}");
    let records =
        archive::decode(&garage.get(&garage.cfg.events_bucket, objects[0]).await).unwrap();
    assert_eq!(records.len(), 3);
    assert!(matches!(&records[0], Record::Event(e) if e.uuid == id(1)));
    assert!(matches!(&records[2], Record::Consent(c) if c.uuid == id(3)));
    let pii_keys = garage.keys(&garage.cfg.pii_bucket).await;
    assert_eq!(pii_keys.len(), 1, "{pii_keys:?}");
    assert!(pii_keys[0].starts_with("pii/v1/"));
    let pii_records =
        archive::decode(&garage.get(&garage.cfg.pii_bucket, &pii_keys[0]).await).unwrap();
    assert!(matches!(pii_records.as_slice(), [Record::Pii(p)] if p.uuid == id(4)));

    let manifest_keys: Vec<&String> = event_keys
        .iter()
        .filter(|k| k.starts_with("manifests/") && k.ends_with(".json"))
        .collect();
    assert!(
        manifest_keys.iter().any(|k| k.ends_with("-0.json")),
        "registration"
    );
    let mut listed = 0;
    for key in &manifest_keys {
        let m = Manifest::from_bytes(&garage.get(&garage.cfg.events_bucket, key).await).unwrap();
        assert_eq!(m.pod, ingestor.pod());
        listed += m.batches.len();
    }
    assert_eq!(listed, 1);
    let closed = event_keys.iter().find(|k| k.ends_with("/closed")).unwrap();
    let marker: ClosedMarker =
        serde_json::from_slice(&garage.get(&garage.cfg.events_bucket, closed).await).unwrap();
    assert_eq!(marker.pod, ingestor.pod());

    garage.cleanup().await;
}

#[tokio::test]
async fn with_clickhouse_down_the_archive_makes_the_server_request_durable() {
    let Some(garage) = Garage::connect("real_sinks_ch_down") else {
        return;
    };
    // A closed local port: the connection is refused at once.
    let down = wrapt_clickhouse::ClickHouse::connect(&ClickHouseConfig::new(
        "http://127.0.0.1:9",
        Secret::new("unused"),
    ))
    .unwrap();
    garage.create_buckets().await;
    let ingestor = ingestor(&down, "analytics", &garage);
    assert_eq!(ingestor.submit_server(request()).await, ServerAck::Durable);
    ingestor.shutdown().await;
    let keys = garage.keys(&garage.cfg.events_bucket).await;
    assert_eq!(keys.iter().filter(|k| k.starts_with("events/")).count(), 1);
    assert_eq!(garage.keys(&garage.cfg.pii_bucket).await.len(), 1);
    garage.cleanup().await;
}

#[tokio::test]
async fn with_the_archive_down_clickhouse_makes_the_server_request_durable() {
    let Some(ch) = clickhouse("real_sinks_s3_down").await else {
        return;
    };
    let Some(mut garage) = Garage::connect("real_sinks_s3_down") else {
        return;
    };
    garage.cfg.endpoint = "http://127.0.0.1:9".to_owned();
    let ingestor = ingestor(&ch.handle, &ch.db, &garage);
    assert_eq!(ingestor.submit_server(request()).await, ServerAck::Durable);
    assert_eq!(ch.count("SELECT count() FROM {db}.events").await, 2);
    // Both down: 503.
    let both_down = wrapt_clickhouse::ClickHouse::connect(&ClickHouseConfig::new(
        "http://127.0.0.1:9",
        Secret::new("unused"),
    ))
    .unwrap();
    let ingestor_down = Ingestor::start(
        batch_cfg(),
        "collect",
        Clock::system(),
        Arc::new(ClickHouseSink::new(&both_down, "analytics")),
        Arc::new(S3ArchiveStore::new(&garage.cfg, Duration::from_secs(10))),
    );
    assert_eq!(
        ingestor_down.submit_server(request()).await,
        ServerAck::Unavailable
    );
}
