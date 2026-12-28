//! The collector inside the server (ADR-0133): `serve` receives the visits of the installation's
//! sites, writes them to ClickHouse and to an archive in the server's own files, here on a local
//! disk. The server is the real one, and every request goes over the network.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each test skips without them and
//! fails under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use wrapt_analytics_api::{CreateProperty, HostEntry, PropertyKind};
use wrapt_app::cli::{ServeOptions, serve_with};
use wrapt_app::collector::CollectorStatus;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_settings::SettingPatch;
use wrapt_testkit::TestDb;

use crate::fixtures::{UA, consent};
use crate::support::realtime::free_addr;
use crate::support::{
    MAYA, TestApp, config, grant_platform_roles, load_fixture_people, session_cx,
};

const SITE: (&str, &str) = ("x-wrapt-site-host", "www.shop.example");
/// 32 fictional bytes as base64.
const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

/// An installation with one site, and what its tests look into.
struct Installation {
    t: Arc<TestApp>,
    ch: ClickHouse,
    db: String,
    key: String,
    at: SocketAddr,
    http: reqwest::Client,
    files: tempfile::TempDir,
    _dbs: TestClickHouse,
}

/// The running server.
struct Server {
    stop: CancellationToken,
    task: JoinHandle<Result<(), String>>,
}

impl Server {
    async fn stop(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
    }
}

impl Installation {
    async fn new(name: &str, collects: bool) -> Option<Self> {
        let dbs = TestClickHouse::require(name)?;
        dbs.ensure_dict_user().await;
        let names = dbs.databases(&[
            "analytics",
            "dim",
            "experiments",
            "revenue_raw",
            "revenue_dict",
            "revenue_api",
        ]);
        let ch = dbs.handle(names.clone());
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let files = tempfile::tempdir().unwrap();
        let (at, blobs) = (free_addr(), free_addr());
        let (listen, blob_listen) = (at.to_string(), blobs.to_string());
        let blob_origin = format!("http://{blobs}");
        let dir = files.path().to_str().unwrap();
        let cfg = config(
            &test,
            &[
                ("WRAPT__SERVER__LISTEN", listen.as_str()),
                ("WRAPT__FILES__BACKEND", "local"),
                ("WRAPT__FILES__LOCAL__DIR", dir),
                ("WRAPT__FILES__LOCAL__BLOB_LISTEN", blob_listen.as_str()),
                ("WRAPT__FILES__LOCAL__BLOB_ORIGIN", blob_origin.as_str()),
                (
                    "WRAPT__ANALYTICS__COLLECTOR__ENABLED",
                    if collects { "true" } else { "false" },
                ),
                ("WRAPT__ANALYTICS__COLLECTOR__POLICY_SIGNING_KEY", KEY),
            ],
        );
        let clock = wrapt_testkit::manual_clock();
        // The collector runs on the time of this computer, so the rest has to agree with it.
        clock.set(SystemClock.now());
        let app = Box::pin(build_with(
            cfg,
            ProcessRole::Server,
            Overrides {
                db: Some(crate::support::app_pool(&test).await),
                clickhouse: Some(ch.clone()),
                clock: Some(clock.clone()),
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        for spec in &app.clickhouse_schemas {
            run(&ch, spec, ch.databases(), &dbs.lock()).await.unwrap();
        }
        let t = Arc::new(TestApp { test, app, clock });
        crate::support::sync_jobs(&t).await;
        load_fixture_people(&t).await;
        let key = site(&t).await;
        Some(Self {
            db: names.get("analytics").unwrap().to_owned(),
            t,
            ch,
            key,
            at,
            http: reqwest::Client::new(),
            files,
            _dbs: dbs,
        })
    }

    /// Starts the server and waits until it takes requests and, if it collects, visits.
    async fn serve(&self) -> Server {
        let stop = CancellationToken::new();
        let (t, token) = (Arc::clone(&self.t), stop.clone());
        let task = tokio::spawn(async move {
            Box::pin(serve_with(&t.app, ServeOptions::new(false), token)).await
        });
        for _ in 0..300 {
            if let Ok(answer) = self.get("/api/health/ready", &[]).await
                && answer.status() == 200
            {
                break;
            }
            assert!(!task.is_finished(), "{:?}", task.await);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if self.t.app.platform.collector.get() != CollectorStatus::Off {
            for _ in 0..100 {
                // Until the first snapshot arrived the collector answers 503.
                if self.get("/_hx/s.js", &[SITE]).await.unwrap().status() != 503 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        Server { stop, task }
    }

    async fn get(
        &self,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut request = self.http.get(format!("http://{}{path}", self.at));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await
    }

    /// Sends one page view whose visitor agreed.
    async fn visit(&self, n: u32) -> u16 {
        self.send(&page(n)).await
    }

    async fn send(&self, message: &Value) -> u16 {
        let body = json!({"writeKey": self.key, "sentAt": now(), "batch": [message]});
        self.http
            .post(format!("http://{}/_hx/e", self.at))
            .header("content-type", "text/plain")
            .header("user-agent", UA)
            .header(SITE.0, SITE.1)
            .header("x-wrapt-visitor-address", "192.0.2.10")
            .body(body.to_string())
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    async fn rows(&self, table: &str) -> u64 {
        self.ch
            .client()
            .query_raw(&format!("SELECT count() FROM `{}`.{table}", self.db))
            .fetch_one::<u64>()
            .await
            .unwrap()
    }

    /// Waits until `table` has `n` rows.
    async fn until_rows(&self, table: &str, n: u64) {
        for _ in 0..200 {
            if self.rows(table).await >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(self.rows(table).await, n, "{table}");
    }

    /// The keys of the archive's objects, those that contain `part`.
    async fn archived(&self, part: &str) -> Vec<String> {
        let files = &self.t.app.platform.files;
        let mut found = Vec::new();
        for role in ["analytics-raw", "analytics-pii"] {
            let bucket = format!("{}-{role}", files.config.bucket_prefix);
            assert!(self.files.path().join(&bucket).is_dir(), "{bucket}");
            found.extend(files.store.list_keys(&bucket, "").await.unwrap());
        }
        found.retain(|key| key.contains(part));
        found
    }

    fn deps(&self) -> wrapt_analytics::AnalyticsDeps {
        let p = &self.t.app.platform;
        wrapt_analytics::AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: Some(self.ch.clone()),
            archive: p.analytics_archive.clone(),
            jobs: p.late_jobs.clone(),
        }
    }

    async fn seen(&self) -> Vec<(String, String)> {
        sqlx::query_as("SELECT instance, state FROM analytics.collector_seen ORDER BY seen_at")
            .fetch_all(self.t.test.admin())
            .await
            .unwrap()
    }
}

fn now() -> String {
    SystemClock.now().to_string()
}

fn page(n: u32) -> Value {
    let mut page = crate::fixtures::page(n, consent("granted"));
    page["timestamp"] = json!(now());
    page
}

/// Makes the site `www.shop.example` with the default policy; returns its browser key.
async fn site(t: &TestApp) -> String {
    let p = &t.app.platform;
    let service = wrapt_analytics::service(wrapt_analytics::AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: p.late_jobs.clone(),
    });
    let cx = Ctx::system("collector.tests", t.clock.clone());
    let made = service
        .create(
            &cx,
            CreateProperty {
                slug: "shop".into(),
                name: "Fictional shop".into(),
                kind: PropertyKind::Web,
                namespace: None,
                timezone: Some("UTC".into()),
                cookie_domain: None,
                hosts: vec![HostEntry {
                    host: SITE.1.into(),
                    environment: "production".into(),
                }],
                internal_networks: vec![],
                write_key_label: None,
            },
        )
        .await
        .unwrap();
    made.property.browser_keys[0].key.clone()
}

#[tokio::test]
async fn a_visit_reaches_the_store_and_the_archive_in_the_servers_own_files() {
    let Some(i) = Installation::new("collector_visit", true).await else {
        return;
    };
    let server = i.serve().await;
    assert_eq!(
        i.t.app.platform.collector.get(),
        CollectorStatus::Ready { countries: None }
    );
    assert_eq!(i.visit(1).await, 202);
    i.until_rows("events", 1).await;
    // The policy is signed with the installation's key, for this site only.
    let policy = i.get("/_hx/policy", &[SITE]).await.unwrap();
    assert_eq!(policy.status(), 200);
    assert_eq!(i.get("/_hx/policy", &[]).await.unwrap().status(), 404);
    // The rest of the server is as it was, and its own headers stay off these answers.
    let api = i.get("/api/v1/me", &[]).await.unwrap();
    assert_eq!(api.status(), 401);
    assert!(api.headers().contains_key("x-content-type-options"));
    assert!(!policy.headers().contains_key("content-security-policy"));
    server.stop().await;
    assert!(!i.archived("events").await.is_empty());
    assert!(!i.archived("manifests").await.is_empty());
}

#[tokio::test]
async fn a_visit_that_the_store_refused_is_loaded_from_the_archive_later() {
    let Some(i) = Installation::new("collector_repair", true).await else {
        return;
    };
    let server = i.serve().await;
    let rename = async |from: &str, to: &str| {
        let sql = format!("RENAME TABLE `{0}`.{from} TO `{0}`.{to}", i.db);
        i.ch.execute(&sql).await.unwrap();
    };
    rename("events", "events_away").await;
    assert_eq!(i.visit(1).await, 202);
    server.stop().await;
    rename("events_away", "events").await;
    assert_eq!(i.rows("events").await, 0);
    i.t.clock.advance(jiff::SignedDuration::from_mins(10));
    let cx = Ctx::system("collector.tests", i.t.clock.clone());
    wrapt_analytics::reconcile(&i.deps(), &cx).await.unwrap();
    assert_eq!(i.rows("events").await, 1);
}

#[tokio::test]
async fn a_server_that_stops_writes_the_open_batch_and_its_counters_first() {
    let Some(i) = Installation::new("collector_stop", true).await else {
        return;
    };
    let server = i.serve().await;
    assert_eq!(i.visit(1).await, 202);
    // At once: the batch is still open.
    server.stop().await;
    assert_eq!(i.rows("events").await, 1);
    assert!(i.rows("ingest_counters").await > 0);
    assert_eq!(i.archived("closed").await.len(), 1);
}

#[tokio::test]
async fn a_server_that_does_not_collect_answers_404_and_never_the_web_app() {
    let Some(i) = Installation::new("collector_off", false).await else {
        return;
    };
    let server = i.serve().await;
    assert_eq!(i.t.app.platform.collector.get(), CollectorStatus::Off);
    assert_eq!(i.visit(1).await, 404);
    for path in ["/_hx/s.js", "/_hx/", "/v1/batch"] {
        assert_eq!(i.get(path, &[SITE]).await.unwrap().status(), 404, "{path}");
    }
    server.stop().await;
    assert!(i.seen().await.is_empty());
}

#[tokio::test]
async fn a_whole_site_behind_one_address_does_not_meet_the_apps_rate_limiter() {
    let Some(i) = Installation::new("collector_limit", true).await else {
        return;
    };
    let server = i.serve().await;
    for n in 0..1_500 {
        let status = i.get("/_hx/s.js", &[SITE]).await.unwrap().status();
        // The scripts are not built in this test: 404 is the answer, never 429.
        assert_ne!(status, 429, "request {n}");
    }
    server.stop().await;
}

#[tokio::test]
async fn a_purge_waits_for_the_collector_and_nothing_is_written_after_it() {
    purge_stops_the_collector("collector_purge", false).await;
}

/// The switch `analytics.enabled` keeps the collector on the configuration it has. It may not keep
/// it from hearing that a purge has begun.
#[tokio::test]
async fn a_purge_also_stops_a_collector_whose_analytics_were_switched_off_before() {
    purge_stops_the_collector("collector_purge_off", true).await;
}

async fn purge_stops_the_collector(name: &str, switched_off: bool) {
    let Some(i) = Installation::new(name, true).await else {
        return;
    };
    let server = i.serve().await;
    assert_eq!(i.visit(1).await, 202);
    i.until_rows("events", 1).await;
    let p = &i.t.app.platform;
    if switched_off {
        let off = json!({"all": false, "groups": [], "users": [], "percentage": 0});
        let system = Ctx::system("test", p.clock.clone());
        p.settings
            .update(&system, "analytics.enabled", SettingPatch::Merge(off), None)
            .await
            .unwrap();
        // The server hears of it.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    sqlx::query("UPDATE plugins.plugin SET state = 'maintenance' WHERE id = 'analytics'")
        .execute(i.t.test.admin())
        .await
        .unwrap();
    p.plugin_gate.refresh(&p.plugins).await.unwrap();
    let admin = session_cx(&i.t, MAYA, Role::Admin, 0);
    let purge = async || p.plugins.purge(&admin, "analytics", "analytics").await;
    assert!(purge().await.is_err(), "the collector still collects");
    // It asks every five seconds, stops, and says so the next time.
    let mut view = purge().await;
    for _ in 0..30 {
        if view.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        view = purge().await;
    }
    assert_eq!(view.unwrap().state, PluginState::Purged);
    assert_eq!(i.seen().await.last().unwrap().1, "quiesced");

    i.visit(2).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    server.stop().await;
    for table in ["events", "ingest_counters", "identify_pii_queue"] {
        assert_eq!(i.rows(table).await, 0, "{table}");
    }
    assert_eq!(i.archived("").await, Vec::<String>::new());
}

#[tokio::test]
async fn after_a_crash_the_next_server_takes_the_place_of_the_collector_that_is_gone() {
    let Some(i) = Installation::new("collector_crash", true).await else {
        return;
    };
    sqlx::query(
        "INSERT INTO analytics.collector_seen (instance, state, seen_at) \
         VALUES ('server-gone', 'accepting', now()), ('collect-0-other', 'accepting', now())",
    )
    .execute(i.t.test.admin())
    .await
    .unwrap();
    let server = i.serve().await;
    let seen: Vec<String> = i.seen().await.into_iter().map(|(name, _)| name).collect();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen.contains(&"collect-0-other".to_owned()));
    assert!(!seen.contains(&"server-gone".to_owned()));
    server.stop().await;
}
