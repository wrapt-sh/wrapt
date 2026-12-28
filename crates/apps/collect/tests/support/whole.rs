//! A whole collector over fake stores, the way the server of an installation runs it, with a
//! snapshot the test decides.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use uuid::Uuid;
use wrapt_analytics_api::{CollectSnapshot, ConsentMode};
use wrapt_analytics_ingest::rows::IngestCounterRow;
use wrapt_collect::clock::Clock;
use wrapt_collect::config::{BatchConfig, GeoConfig, ScriptsConfig};
use wrapt_collect::enrich::EnrichConfig;
use wrapt_collect::policy::{PolicySigner, generate_keypair};
use wrapt_collect::runtime::{Collector, Settings, Stores};
use wrapt_collect::sinks::{CounterSink, SinkError};
use wrapt_collect::snapshot::{CollectorState, SnapshotClient, SnapshotSource};
use wrapt_collect::testing::{Writer, map, s};
use wrapt_collect::{HttpSettings, installation_router};

use super::fixtures::{RECEIVED, UA, snapshot, ts};
use super::sinks::{FakeSink, FakeStore};

pub const BROWSER_KEY: &str = "hxk_example";
/// The body of the fixture `s.js`.
pub const S_JS: &str = "/* s.js */";

/// Counter rows, written after a delay the test sets.
#[derive(Default)]
pub struct FakeCounters {
    pub slow_ms: AtomicU64,
    rows: Mutex<Vec<IngestCounterRow>>,
}

impl FakeCounters {
    pub fn slow(&self, wait: Duration) {
        self.slow_ms
            .store(u64::try_from(wait.as_millis()).unwrap(), Ordering::SeqCst);
    }

    /// The sum of a counter.
    pub fn sum(&self, counter: &str) -> u64 {
        let rows = self.rows.lock().unwrap();
        rows.iter()
            .filter(|r| r.counter == counter)
            .map(|r| r.value)
            .sum()
    }

    pub fn len(&self) -> usize {
        self.rows.lock().unwrap().len()
    }
}

#[async_trait]
impl CounterSink for FakeCounters {
    async fn insert_counters(&self, _: Uuid, rows: &[IngestCounterRow]) -> Result<(), SinkError> {
        tokio::time::sleep(Duration::from_millis(self.slow_ms.load(Ordering::SeqCst))).await;
        self.rows.lock().unwrap().extend(rows.iter().cloned());
        Ok(())
    }
}

/// The snapshot the test decides, and what the collector said when it asked.
#[derive(Debug)]
pub struct FakeSource {
    pub snapshot: Mutex<Result<CollectSnapshot, String>>,
    pub heard: Mutex<Vec<(String, &'static str)>>,
}

impl FakeSource {
    pub fn accepting(&self, accepting: bool) {
        self.snapshot
            .lock()
            .unwrap()
            .as_mut()
            .expect("a snapshot")
            .accepting = accepting;
    }

    pub fn last_state(&self) -> &'static str {
        self.heard.lock().unwrap().last().expect("it asked").1
    }
}

#[async_trait]
impl SnapshotSource for FakeSource {
    async fn fetch(
        &self,
        collector: CollectorState<'_>,
        _held: bool,
    ) -> Result<Option<CollectSnapshot>, String> {
        self.heard
            .lock()
            .unwrap()
            .push((collector.instance.to_owned(), collector.state));
        self.snapshot.lock().unwrap().clone().map(Some)
    }
}

/// A folder that goes away with the test.
pub struct Folder(pub PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wrapt-collect-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, body: impl AsRef<[u8]>) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A table that knows countries only, like the one in the server's image: 192.0.2.0/24 is DE,
/// 198.51.100.0/24 US, 203.0.113.0/24 JP and 2001:db8::/32 FR.
fn country_db() -> Vec<u8> {
    let of = |code: &str| map(vec![("country", map(vec![("iso_code", s(code))]))]);
    Writer::new("DBIP-Country-Lite")
        .insert("192.0.2.0/24", of("DE"))
        .insert("198.51.100.0/24", of("US"))
        .insert("203.0.113.0/24", of("JP"))
        .insert("2001:db8::/32", of("FR"))
        .build()
}

pub struct Whole {
    pub collector: Arc<Collector>,
    pub client: SnapshotClient,
    pub source: Arc<FakeSource>,
    pub sink: Arc<FakeSink>,
    pub store: Arc<FakeStore>,
    pub counters: Arc<FakeCounters>,
    pub router: Router,
    _folder: Folder,
}

/// What the test wants to differ.
pub struct Wanted {
    pub country_table: bool,
    pub own_proxies: u8,
    pub snapshot: CollectSnapshot,
    pub grace_secs: u64,
}

impl Default for Wanted {
    fn default() -> Self {
        // The policy of the fixtures without its entry for California, which a table of countries
        // cannot tell: DE and GB ask first, FR is measured without a cookie, the rest fully.
        let mut snapshot = snapshot();
        snapshot.properties[0].consent_policy.modes.remove("US-CA");
        Self {
            country_table: true,
            own_proxies: 1,
            snapshot,
            grace_secs: 10,
        }
    }
}

impl Whole {
    /// A collector that has its first snapshot. The clock starts at [`RECEIVED`].
    pub async fn start(wanted: Wanted) -> Self {
        let folder = Folder::new();
        folder.write("dist/s.js", S_JS);
        folder.write("dist/a.js", "/* a.js */");
        folder.write("flags/sx.js", "/* sx.js */");
        folder.write("country.mmdb", country_db());
        let path = |name: &str| -> PathBuf { Path::new(&folder.0).join(name) };
        let (seed, _) = generate_keypair();
        let settings = Settings {
            batch: BatchConfig {
                shutdown_grace_secs: wanted.grace_secs,
                ..BatchConfig::default()
            },
            pod_name: "server".to_owned(),
            enrich: EnrichConfig {
                geo: GeoConfig {
                    city_db: wanted.country_table.then(|| path("country.mmdb")),
                    asn_db: None,
                },
                ..EnrichConfig::default()
            },
            http: HttpSettings::installation(wanted.own_proxies),
            scripts: ScriptsConfig {
                dir: path("dist"),
                flags_dir: path("flags"),
            },
            policy: Some(PolicySigner::from_seed(&seed, "policy-test-1").unwrap()),
            pii_pepper: None,
        };
        let (sink, store, counters) = (
            Arc::new(FakeSink::default()),
            Arc::new(FakeStore::default()),
            Arc::new(FakeCounters::default()),
        );
        let stores = Stores {
            events: sink.clone(),
            counters: counters.clone(),
            archive: store.clone(),
        };
        let collector =
            Collector::start(settings, stores, Clock::starting_at(ts(RECEIVED))).unwrap();
        let source = Arc::new(FakeSource {
            snapshot: Mutex::new(Ok(wanted.snapshot)),
            heard: Mutex::default(),
        });
        let client = collector.snapshots(source.clone(), Duration::from_secs(5));
        client.refresh().await;
        Self {
            router: installation_router(collector.state()),
            collector,
            client,
            source,
            sink,
            store,
            counters,
            _folder: folder,
        }
    }

    pub async fn send(&self, request: Request<Body>) -> Answer {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = body.collect().await.unwrap().to_bytes();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8(body.to_vec()).unwrap(),
        }
    }

    /// Sends one page view and waits until it is written.
    pub async fn visit(&self, headers: &[(&str, &str)], messages: &[serde_json::Value]) -> Answer {
        let body = serde_json::json!({
            "writeKey": BROWSER_KEY, "sentAt": RECEIVED, "batch": messages
        });
        let mut request = Request::post("/_hx/e")
            .header("content-type", "text/plain")
            .header("user-agent", UA);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let answer = self
            .send(request.body(Body::from(body.to_string())).unwrap())
            .await;
        // Past the seal of the batch; paused time advances on its own.
        tokio::time::sleep(Duration::from_secs(2)).await;
        answer
    }

    /// `GET` with headers.
    pub async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Answer {
        let mut request = Request::get(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }

    /// The consent mode that a script carries in its first line.
    pub fn mode(&self) -> ConsentMode {
        let mode = self.body.split("\"mode\":\"").nth(1).unwrap_or_default();
        ConsentMode::parse(mode.split('"').next().unwrap_or_default()).expect("a mode")
    }
}
