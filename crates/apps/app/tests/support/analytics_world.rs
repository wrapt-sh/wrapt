//! The analytics fixture world shared by the reconciler, watermark and pipeline tests (DT3a): a
//! composed app on a fresh Postgres database and a manual clock, a ClickHouse with the analytics
//! schema in prefixed databases, two Garage buckets read through the production
//! `StoreArchiveReader`, and helpers that write batches, manifests and `closed` markers.
//!
//! Each test skips without `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and
//! `WRAPT_TEST_S3_*` (and fails under `CI`).

use std::collections::BTreeMap;
use std::sync::Arc;

use uuid::Uuid;
use wrapt_analytics::{AnalyticsDeps, ArchiveReader, ReconcileReport};
use wrapt_analytics_ingest::archive::{self, Record, Stream};
use wrapt_analytics_ingest::manifest::{ClosedMarker, Manifest, ManifestBatch};
use wrapt_analytics_ingest::rows::enums::*;
use wrapt_analytics_ingest::rows::{ConsentRecordRow, EventRow, IdentifyPiiRow};
use wrapt_app::{Overrides, ProcessRole, StoreArchiveReader, build_with};
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig};
use wrapt_config::Secret;
use wrapt_core::{Ctx, Timestamp};
use wrapt_files::ObjectStore;
use wrapt_files::testing::GarageStore;
use wrapt_testkit::TestDb;

use super::{TestApp, config};

pub fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

pub fn plus_minutes(base: &str, minutes: i64) -> Timestamp {
    Timestamp::from_jiff(
        base.parse::<jiff::Timestamp>()
            .unwrap()
            .checked_add(jiff::SignedDuration::from_mins(minutes))
            .unwrap(),
    )
}

pub fn ms(text: &str) -> i64 {
    text.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}

pub fn uuid(n: u128) -> Uuid {
    Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0000 + n)
}

/// A pod incarnation id: the configured name and 32 hex digits.
pub fn pod(n: u128) -> String {
    format!("collect-0-{n:032x}")
}

pub fn event(n: u128, property: u16, person: u128, received: &str, batch: u128) -> EventRow {
    EventRow {
        uuid: uuid(n),
        property_id: property,
        namespace: "acme.example".into(),
        event: "$pageview".into(),
        timestamp: ms(received),
        received_at: ms(received),
        batch_id: uuid(batch),
        source: SOURCE_WEB,
        environment: "production".into(),
        anonymous_id: format!("anon-{person}"),
        user_id: String::new(),
        person_id: uuid(person),
        account_id: String::new(),
        session_id: "s-1".into(),
        visitor_hash: 0,
        id_mode: ID_MODE_COOKIE,
        consent_analytics: CONSENT_GRANTED,
        consent_ad_storage: 0,
        consent_ad_user_data: 0,
        consent_ad_personalization: 0,
        host: "www.acme.example".into(),
        path: "/pricing".into(),
        url_query: String::new(),
        referrer: String::new(),
        referrer_domain: String::new(),
        referrer_class: String::new(),
        utm_source: String::new(),
        utm_medium: String::new(),
        utm_campaign: String::new(),
        utm_term: String::new(),
        utm_content: String::new(),
        click_id_type: String::new(),
        click_id: String::new(),
        country: *b"ZZ",
        region: String::new(),
        city: String::new(),
        asn: 64496,
        browser: "Firefox".into(),
        browser_version: "140".into(),
        os: "Linux".into(),
        device_type: "desktop".into(),
        screen_width: 1440,
        locale: "en".into(),
        app_version: String::new(),
        lib: "web-sdk".into(),
        lib_version: "1.4.0".into(),
        is_bot: 0,
        bot_reason: String::new(),
        is_internal: 0,
        schema_status: SCHEMA_UNPLANNED,
        schema_reason: String::new(),
        properties: r#"{"plan":"team"}"#.into(),
    }
}

pub fn consent(
    n: u128,
    property: u16,
    person: u128,
    at_text: &str,
    batch: u128,
) -> ConsentRecordRow {
    ConsentRecordRow {
        property_id: property,
        anonymous_id: format!("anon-{person}"),
        visitor_hash: 0,
        region: "DE".into(),
        mode: "consent_required".into(),
        policy_version: 1,
        signals_before: r#"{"analytics":"unknown"}"#.into(),
        signals_after: r#"{"analytics":"granted"}"#.into(),
        source: "banner".into(),
        banner_version: "2".into(),
        timestamp: ms(at_text),
        uuid: uuid(n),
        batch_id: uuid(batch),
    }
}

pub fn trait_row(n: u128, person: u128, received: &str, batch: u128) -> IdentifyPiiRow {
    IdentifyPiiRow {
        namespace: "acme.example".into(),
        person_id: uuid(person),
        user_id: format!("user-{person}"),
        anonymous_id: format!("anon-{person}"),
        traits: r#"{"plan":"team"}"#.into(),
        received_at: ms(received),
        uuid: uuid(n),
        batch_id: uuid(batch),
    }
}

/// The parts of one batch as the edge archives them.
#[derive(Default, Clone)]
pub struct Parts {
    pub events: Vec<EventRow>,
    pub consent: Vec<ConsentRecordRow>,
    pub pii: Vec<IdentifyPiiRow>,
}

pub struct World {
    pub t: TestApp,
    /// Keeps the prefixed databases alive (dropped with the world).
    pub _ch: TestClickHouse,
    pub handle: ClickHouse,
    pub db: String,
    pub store: Arc<dyn ObjectStore>,
    pub raw: String,
    pub pii: String,
    pub reader: Arc<dyn ArchiveReader>,
}

pub async fn world(name: &str) -> Option<World> {
    world_inner(name, false, true).await
}

/// [`world`] on an in-memory object store: for tests that run the identity and session jobs and
/// the queries over events they insert themselves (no archive objects), so they need no Garage.
pub async fn world_in_memory(name: &str) -> Option<World> {
    world_inner(name, true, false).await
}

/// [`world`] with an in-memory files store, which the privacy service needs for its replay
/// record (`privacy.ledger`).
pub async fn world_with_files(name: &str) -> Option<World> {
    world_inner(name, true, true).await
}

async fn world_inner(name: &str, files: bool, garage: bool) -> Option<World> {
    let ch = TestClickHouse::require(name)?;
    let garage = if garage {
        Some(GarageStore::connect().await?)
    } else {
        None
    };
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "experiments",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
    ]);
    let handle = ch.handle(dbs.clone());
    let test = TestDb::new().await.unwrap();
    // The plugins service audits the purge as its own role, which needs the platform grants.
    super::grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    clock.set(at("2026-10-27T10:00:00Z"));
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    // `/analytics` is an expensive-class prefix (5/s); tests make many calls at one instant.
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(super::app_pool(&test).await),
            clickhouse: Some(handle.clone()),
            clock: Some(dyn_clock),
            // With Garage the app's own archive reader (the plugin purge) must read the buckets
            // the test writes: the same store and the same bucket prefix.
            files: files.then(|| match &garage {
                Some(garage) => (
                    garage.store.clone() as Arc<dyn ObjectStore>,
                    wrapt_files::FilesConfig::new(garage.prefix.clone()),
                ),
                None => (
                    Arc::new(wrapt_files::store::memory::MemoryStore::new())
                        as Arc<dyn ObjectStore>,
                    wrapt_files::FilesConfig::new("hns-test"),
                ),
            }),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    for spec in &app.clickhouse_schemas {
        run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    // `ingest_batches` (7 days), `ingest_counters` (90) and `erased_subjects` (60) expire rows on
    // the real clock from an event instant, and these tests write fixed 2026-10-27 instants: once
    // those are old enough, ClickHouse drops the rows at insert and the reconciler sees nothing.
    // Retention is not under test here.
    for table in ["ingest_batches", "ingest_counters", "erased_subjects"] {
        handle
            .client()
            .query_raw(&format!(
                "ALTER TABLE `{}`.{table} REMOVE TTL",
                dbs.get("analytics").unwrap()
            ))
            .execute()
            .await
            .unwrap();
    }
    let (store, raw, pii): (Arc<dyn ObjectStore>, String, String) = if let Some(garage) = &garage {
        // The app now shares this store, so the privacy service's own buckets must exist in it
        // (`<prefix>-privacy-{exports,ledger,replay}`); with the memory store they were implicit.
        for name in ["privacy-exports", "privacy-ledger", "privacy-replay"] {
            garage.bucket(name).await;
        }
        (
            garage.store.clone(),
            garage.bucket("analytics-raw").await,
            garage.bucket("analytics-pii").await,
        )
    } else {
        (
            Arc::new(wrapt_files::store::memory::MemoryStore::new()),
            "analytics-raw".to_owned(),
            "analytics-pii".to_owned(),
        )
    };
    let reader: Arc<dyn ArchiveReader> = Arc::new(StoreArchiveReader::new(
        store.clone(),
        raw.clone(),
        pii.clone(),
    ));
    Some(World {
        t: TestApp { test, app, clock },
        _ch: ch,
        db: dbs.get("analytics").unwrap().to_owned(),
        handle,
        store,
        raw,
        pii,
        reader,
    })
}

impl World {
    pub fn now(&self, text: &str) {
        self.t.clock.set(at(text));
    }

    pub fn deps_with(&self, clickhouse: ClickHouse) -> AnalyticsDeps {
        let p = &self.t.app.platform;
        AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: Some(clickhouse),
            archive: Some(self.reader.clone()),
            jobs: p.late_jobs.clone(),
        }
    }

    /// One reconcile run against the working ClickHouse.
    pub async fn reconcile(&self) -> ReconcileReport {
        self.try_reconcile(self.handle.clone()).await.unwrap()
    }

    pub async fn try_reconcile(
        &self,
        clickhouse: ClickHouse,
    ) -> Result<ReconcileReport, wrapt_analytics_api::AnalyticsError> {
        let cx = Ctx::system("reconciler-test", self.t.clock.clone());
        wrapt_analytics::reconcile(&self.deps_with(clickhouse), &cx).await
    }

    /// A handle on a ClickHouse that is not there.
    pub fn down(&self) -> ClickHouse {
        let mut config =
            ClickHouseConfig::new("http://127.0.0.1:9", Secret::new("unused".to_owned()));
        config.request_timeout_secs = 2;
        ClickHouse::connect(&config)
            .unwrap()
            .with_databases(self.handle.databases().clone())
    }

    pub async fn put(&self, bucket: &str, key: &str, body: Vec<u8>) {
        self.store
            .put_object(bucket, key, "application/octet-stream", body)
            .await
            .unwrap();
    }

    /// Writes a batch's objects (the PII object first) and returns its manifest entry.
    pub async fn batch(&self, pod: &str, sealed: &str, id: u128, parts: &Parts) -> ManifestBatch {
        let sealed_at = at(sealed).as_jiff();
        let events_key = archive::object_key(Stream::Events, sealed_at, pod, uuid(id));
        let pii_key = (!parts.pii.is_empty())
            .then(|| archive::object_key(Stream::Pii, sealed_at, pod, uuid(id)));
        if let Some(key) = &pii_key {
            let records: Vec<Record> = parts.pii.iter().cloned().map(Record::Pii).collect();
            self.put(&self.pii, key, archive::encode(&records).unwrap())
                .await;
        }
        let records: Vec<Record> = parts
            .events
            .iter()
            .map(|e| Record::Event(Box::new(e.clone())))
            .chain(parts.consent.iter().cloned().map(Record::Consent))
            .collect();
        self.put(&self.raw, &events_key, archive::encode(&records).unwrap())
            .await;
        batch_entry(id, events_key, pii_key, parts)
    }

    /// Writes only the PII object of a batch (a pod that died between the two PUTs).
    pub async fn pii_only(&self, pod: &str, sealed: &str, id: u128, rows: Vec<IdentifyPiiRow>) {
        let key = archive::object_key(Stream::Pii, at(sealed).as_jiff(), pod, uuid(id));
        let records: Vec<Record> = rows.into_iter().map(Record::Pii).collect();
        self.put(&self.pii, &key, archive::encode(&records).unwrap())
            .await;
    }

    pub async fn manifest(
        &self,
        pod: &str,
        minute: Timestamp,
        seq: u64,
        batches: Vec<ManifestBatch>,
    ) {
        let manifest = Manifest {
            pod: pod.to_owned(),
            seq,
            minute: minute.as_jiff(),
            batches,
            pending_since: BTreeMap::new(),
        };
        self.put(
            &self.raw,
            &archive::manifest_key(minute.as_jiff(), pod, seq),
            manifest.to_bytes().unwrap(),
        )
        .await;
    }

    /// A pod's registration manifest (`seq` 0 at `start`), then `manifests` per-minute manifests
    /// `seq` 1.. for the minutes `start`, `start + 1`, … (each carries the minute that just
    /// ended), the batches attached to their `seq`, and the `closed` marker when `closed`.
    pub async fn pod_life(
        &self,
        pod: &str,
        start: &str,
        manifests: u64,
        batches: &[(u64, ManifestBatch)],
        closed: bool,
    ) {
        self.manifest(pod, at(start), 0, vec![]).await;
        for seq in 1..=manifests {
            let minute = plus_minutes(start, i64::try_from(seq).unwrap() - 1);
            let listed = batches
                .iter()
                .filter(|(s, _)| *s == seq)
                .map(|(_, b)| b.clone())
                .collect();
            self.manifest(pod, minute, seq, listed).await;
        }
        if closed {
            self.closed_marker(
                pod,
                plus_minutes(start, i64::try_from(manifests).unwrap()),
                manifests,
            )
            .await;
        }
    }

    /// The `closed` marker a pod writes after its final manifest.
    pub async fn closed_marker(&self, pod: &str, end: Timestamp, last_seq: u64) {
        let marker = ClosedMarker {
            pod: pod.to_owned(),
            last_seq,
            closed_at: end.as_jiff(),
        };
        self.put(
            &self.raw,
            &archive::closed_key(end.as_jiff(), pod),
            serde_json::to_vec(&marker).unwrap(),
        )
        .await;
    }

    pub async fn ch_u64(&self, sql: &str) -> u64 {
        self.handle
            .client()
            .query_raw(&sql.replace("{db}", &self.db))
            .fetch_one::<u64>()
            .await
            .unwrap()
    }

    /// Distinct event rows (the way every assertion counts, ADR-0061 rule 1).
    pub async fn events(&self) -> u64 {
        self.ch_u64("SELECT count() FROM (SELECT uuid FROM `{db}`.events LIMIT 1 BY uuid)")
            .await
    }

    pub async fn event_rows(&self) -> u64 {
        self.ch_u64("SELECT count() FROM `{db}`.events").await
    }

    pub async fn consent_rows(&self) -> u64 {
        self.ch_u64("SELECT count() FROM (SELECT uuid FROM `{db}`.consent_records LIMIT 1 BY uuid)")
            .await
    }

    pub async fn trait_rows(&self) -> u64 {
        self.ch_u64(
            "SELECT count() FROM (SELECT uuid FROM `{db}`.identify_pii_queue LIMIT 1 BY uuid)",
        )
        .await
    }

    /// Puts rows into ClickHouse the way the edge does (the receipts follow from the views).
    pub async fn ch_events(&self, rows: &[EventRow]) {
        let client = self.handle.insert_client().with_database(&self.db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for row in rows {
            insert.write(row).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    pub async fn ch_consent(&self, rows: &[ConsentRecordRow]) {
        let client = self.handle.insert_client().with_database(&self.db);
        let mut insert = client
            .insert::<ConsentRecordRow>("consent_records")
            .await
            .unwrap();
        for row in rows {
            insert.write(row).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    pub async fn erase(&self, person: u128) {
        self.handle
            .execute(&format!(
                "INSERT INTO `{}`.erased_subjects (person_id, erased_at) VALUES ('{}', now())",
                self.db,
                uuid(person)
            ))
            .await
            .unwrap();
    }

    /// `(part, loaded)` of every `archive_missing` row, ordered.
    pub async fn missing(&self) -> Vec<(String, bool)> {
        sqlx::query_as(
            "SELECT part, loaded_at IS NOT NULL FROM analytics.archive_missing ORDER BY part, batch_id",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    pub async fn ledger(&self, hour: &str) -> Option<LedgerRow> {
        sqlx::query_as(
            "SELECT status, pods_seen, batches, rows, missing, duplicate_rows, confirmed_at
             FROM analytics.archive_ledger WHERE hour = $1::text::timestamptz",
        )
        .bind(hour)
        .fetch_optional(self.t.test.admin())
        .await
        .unwrap()
    }

    pub async fn status(&self, hour: &str) -> String {
        self.ledger(hour)
            .await
            .map_or_else(|| "absent".to_owned(), |l| l.status)
    }

    pub async fn last_success(&self) -> Option<Timestamp> {
        sqlx::query_scalar("SELECT last_success_started_at FROM analytics.reconcile_state")
            .fetch_optional(self.t.test.admin())
            .await
            .unwrap()
            .flatten()
    }

    pub async fn pod_row(&self, pod: &str) -> (bool, bool) {
        sqlx::query_as(
            "SELECT closed_at IS NOT NULL, repaired_at IS NOT NULL FROM analytics.archive_pod WHERE pod = $1",
        )
        .bind(pod)
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
    }

    pub async fn cleanup(&self) {
        for (bucket, prefixes) in [
            (&self.raw, ["events/", "manifests/"]),
            (&self.pii, ["pii/", "pii/"]),
        ] {
            for prefix in prefixes {
                for key in self
                    .store
                    .list_keys(bucket, prefix)
                    .await
                    .unwrap_or_default()
                {
                    let _ = self.store.delete_all_versions(bucket, &key).await;
                }
            }
        }
    }
}

#[derive(sqlx::FromRow)]
pub struct LedgerRow {
    pub status: String,
    pub pods_seen: i32,
    pub batches: i64,
    pub rows: i64,
    pub missing: i64,
    pub duplicate_rows: i64,
    pub confirmed_at: Option<Timestamp>,
}

pub fn batch_entry(id: u128, key: String, pii_key: Option<String>, parts: &Parts) -> ManifestBatch {
    let mut by_property: BTreeMap<u16, u64> = BTreeMap::new();
    for e in &parts.events {
        *by_property.entry(e.property_id).or_default() += 1;
    }
    let mut times: Vec<i64> = parts.events.iter().map(|e| e.received_at).collect();
    times.extend(parts.consent.iter().map(|c| c.timestamp));
    times.extend(parts.pii.iter().map(|p| p.received_at));
    let to_ts = |ms: i64| jiff::Timestamp::from_millisecond(ms).unwrap();
    ManifestBatch {
        batch_id: uuid(id),
        key,
        pii_key,
        rows: parts.events.len() as u64,
        rows_by_property: by_property,
        consent_rows: parts.consent.len() as u64,
        pii_rows: parts.pii.len() as u64,
        min_received_at: to_ts(*times.iter().min().unwrap()),
        max_received_at: to_ts(*times.iter().max().unwrap()),
    }
}

/// Three events of property 7 received in the minute after 10:00:30.
pub fn three_events(batch: u128) -> Parts {
    Parts {
        events: (1..=3)
            .map(|n| event(batch * 10 + n, 7, 5, "2026-10-27T10:00:30Z", batch))
            .collect(),
        ..Parts::default()
    }
}

pub const H10: &str = "2026-10-27T10:00:00Z";
pub const H11: &str = "2026-10-27T11:00:00Z";
