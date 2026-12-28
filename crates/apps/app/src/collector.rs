//! The analytics collector inside the server (ADR-0133 section 2): an installation receives the
//! visits of its sites itself. It is the library of `wrapt-collect`, with the server's own
//! ClickHouse, files store and database behind it, as one more task of `serve`.
//!
//! Its routes stand in front of the app ([`front`]): sites forward `/_hx/` here, so sign-in,
//! sessions, CSRF, the app's rate limiter (which would count a whole site as one client) and its
//! security headers do not apply to them.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header::RETRY_AFTER};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use tokio_util::sync::CancellationToken;
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics_api::{AnalyticsError, CollectSnapshot};
use wrapt_collect::clock::Clock as CollectClock;
use wrapt_collect::config::{BatchConfig, GeoConfig, ScriptsConfig};
use wrapt_collect::enrich::EnrichConfig;
use wrapt_collect::enrich::geo::CountryTable;
use wrapt_collect::policy::PolicySigner;
use wrapt_collect::runtime::{Collector, Settings, Stores};
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_collect::sinks::{ArchiveBucket, ArchiveStore, SinkError};
use wrapt_collect::snapshot::{CollectorState, SnapshotSource};
use wrapt_collect::{HttpSettings, closed_router, installation_router};
use wrapt_core::{Clock, Ctx};
use wrapt_files::{ObjectStore, StoreError};
use wrapt_http::HttpApp;
use wrapt_relocation::mode::ModeWatcher;
use wrapt_relocation_api::Mode;

use crate::Platform;
use crate::config::CollectorConfig;
use crate::relocation::storage::{bucket_name, suffix};
use crate::supervise::Task;

/// The name of the collectors that run inside a server; each start adds an id of its own.
const NAME: &str = "server";
/// How often the collector looks for a new snapshot. A new site or key works after this long.
const REFRESH: Duration = Duration::from_secs(5);
/// How long the open batch, the counters and the last manifest may take when the server stops.
const GRACE_SECS: u64 = 10;
/// How long the collector waits for the listener's last requests when the server stops. With
/// [`GRACE_SECS`] it stays under the supervisor's drain timeout.
const LAST_REQUESTS: Duration = Duration::from_secs(12);
/// The longest one write to the archive may take.
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether this server receives visits, for the setups (ADR-0133 section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollectorStatus {
    /// It is not switched on, or there is no analytics store.
    #[default]
    Off,
    /// It is switched on, but the files store has no place for its archive.
    ArchiveMissing,
    /// It receives visits.
    Ready {
        /// The table in which the country of a visitor is looked up.
        countries: Option<CountryTable>,
    },
}

/// The status, set once when the server starts to serve.
#[derive(Debug, Clone, Default)]
pub struct StatusCell(Arc<OnceLock<CollectorStatus>>);

impl StatusCell {
    /// What the server found when it started; `Off` in every other process.
    #[must_use]
    pub fn get(&self) -> CollectorStatus {
        self.0.get().copied().unwrap_or_default()
    }
}

/// A started collector.
pub struct Running {
    collector: Arc<Collector>,
    source: Arc<ServerSource>,
}

/// Starts the collector when `[analytics.collector]` says so and everything it needs is there.
///
/// # Errors
/// A setting is wrong, or the bundled data cannot be read.
pub async fn start(platform: &Platform) -> Result<Option<Running>, String> {
    let (status, running) = match prepare(platform).await? {
        Ok(running) => {
            let countries = running.collector.countries();
            (CollectorStatus::Ready { countries }, Some(running))
        }
        Err(status) => (status, None),
    };
    let _ = platform.collector.0.set(status);
    if platform.analytics.collector.enabled {
        tracing::info!(?status, "the analytics collector");
    }
    Ok(running)
}

async fn prepare(platform: &Platform) -> Result<Result<Running, CollectorStatus>, String> {
    let config = &platform.analytics.collector;
    let policy = policy_signer(config)?;
    let Some(clickhouse) = platform.clickhouse.as_ref().filter(|_| config.enabled) else {
        return Ok(Err(CollectorStatus::Off));
    };
    let Some(archive) = ServerArchive::open(platform).await else {
        tracing::warn!(
            "the analytics collector is off: the files store has no buckets for its archive"
        );
        return Ok(Err(CollectorStatus::ArchiveMissing));
    };
    let database = clickhouse
        .databases()
        .get("analytics")
        .unwrap_or("analytics");
    let sink = Arc::new(ClickHouseSink::new(clickhouse, database));
    let stores = Stores {
        events: sink.clone(),
        counters: sink,
        archive: Arc::new(archive),
    };
    let settings = Settings {
        batch: BatchConfig {
            queue_bytes: config.queue_bytes,
            shutdown_grace_secs: GRACE_SECS,
            ..BatchConfig::default()
        },
        pod_name: NAME.to_owned(),
        enrich: EnrichConfig {
            geo: GeoConfig {
                city_db: config.country_db.clone(),
                asn_db: None,
            },
            ..EnrichConfig::default()
        },
        http: HttpSettings::installation(platform.http.trusted_proxy_hops.max(1)),
        scripts: ScriptsConfig {
            dir: config.scripts_dir.clone(),
            flags_dir: config.flags_dir.clone(),
        },
        policy,
        pii_pepper: crate::modules::analytics::email_pepper(platform),
    };
    let collector =
        Collector::start(settings, stores, CollectClock::system()).map_err(|e| e.to_string())?;
    let deps = crate::modules::analytics::deps(platform);
    register(platform, &deps, collector.instance()).await?;
    Ok(Ok(Running {
        source: Arc::new(ServerSource {
            // Not gated: it collects while the plugin is off, and a purge has to reach it.
            service: wrapt_analytics::service(deps.clone()),
            deps,
            mode: platform.mode.clone(),
            clock: platform.clock.clone(),
            given: Mutex::default(),
        }),
        collector,
    }))
}

fn policy_signer(config: &CollectorConfig) -> Result<Option<PolicySigner>, String> {
    if !config.enabled {
        return Ok(None);
    }
    let Some(key) = &config.policy_signing_key else {
        tracing::warn!("[analytics.collector] policy_signing_key is not set: /_hx/policy is off");
        return Ok(None);
    };
    PolicySigner::from_seed(key.expose(), &config.policy_key_id)
        .map(Some)
        .map_err(|e| format!("[analytics.collector] policy_signing_key: {e}"))
}

/// Makes the collector known, so that a purge waits for it. With its files on a local disk an
/// installation has one server, so earlier collectors of that name are gone, also after a crash.
async fn register(platform: &Platform, deps: &AnalyticsDeps, instance: &str) -> Result<(), String> {
    let cx = Ctx::system("analytics.collector", platform.clock.clone());
    let alone = platform.files.local_blob.is_some();
    wrapt_analytics::record_collector_started(deps, &cx, instance, alone.then_some(NAME))
        .await
        .map_err(|e| format!("the analytics collector could not be registered: {e}"))
}

impl Running {
    /// The task that keeps the snapshot fresh, and writes everything out when the server stops.
    /// `listener_done` is cancelled once the public listener has answered its last request.
    pub fn task(&self, listener_done: CancellationToken) -> Task {
        let (collector, source) = (Arc::clone(&self.collector), Arc::clone(&self.source));
        Task::new(
            "analytics-collector",
            move |token: CancellationToken| async move {
                collector.snapshots(source, REFRESH).run(token).await;
                if tokio::time::timeout(LAST_REQUESTS, listener_done.cancelled())
                    .await
                    .is_err()
                {
                    tracing::warn!("the collector stops while requests are still being answered");
                }
                collector.shutdown().await;
                Ok::<(), String>(())
            },
        )
    }
}

/// Puts the collector's routes in front of `app`: `/_hx/*` and `/v1/batch`. Without a collector
/// they answer 404, so the web app never answers for them.
pub fn front(running: Option<&Running>, app: HttpApp) -> Router {
    let routes = match running {
        Some(running) => installation_router(running.collector.state())
            .layer(from_fn_with_state(running.source.mode.clone(), admit)),
        None => closed_router(),
    };
    routes.fallback_service(app)
}

/// Refuses events while the server is being moved. Analytics being switched off changes nothing
/// here: like the separate edge, the collector goes on until a purge stops it (ADR-0115).
async fn admit(State(mode): State<ModeWatcher>, request: Request, next: Next) -> Response {
    let _admitted = if request.method() == Method::POST {
        let Ok(guard) = mode.admit() else {
            let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("60"));
            return response;
        };
        Some(guard)
    } else {
        None
    };
    next.run(request).await
}

/// The collector's snapshot, from the server's own database.
struct ServerSource {
    service: wrapt_analytics::Service,
    deps: AnalyticsDeps,
    mode: ModeWatcher,
    clock: Arc<dyn Clock>,
    /// The tag of the snapshot the collector has.
    given: Mutex<Option<String>>,
}

impl std::fmt::Debug for ServerSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerSource").finish_non_exhaustive()
    }
}

#[async_trait]
impl SnapshotSource for ServerSource {
    async fn fetch(
        &self,
        collector: CollectorState<'_>,
        held: bool,
    ) -> Result<Option<CollectSnapshot>, String> {
        let cx = Ctx::system("analytics.collector", self.clock.clone());
        // While the server is being moved nothing may be written, not even that we are here.
        let admitted = self.mode.admit();
        if admitted.is_ok() {
            wrapt_analytics::record_collector_seen(
                &self.deps,
                &cx,
                collector.instance,
                collector.state,
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        let mut snapshot = match self.service.collect_snapshot(&cx).await {
            Ok(snapshot) => snapshot,
            // Switched off in the settings: what it has stays good, as at the separate edge.
            Err(AnalyticsError::Disabled) if held => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        snapshot.accepting &= self.mode.mode() == Mode::Normal;
        let tag = wrapt_analytics::snapshot_etag(&snapshot).map_err(|e| e.to_string())?;
        let mut given = self.given.lock().unwrap_or_else(PoisonError::into_inner);
        if held && given.as_ref() == Some(&tag) {
            return Ok(None);
        }
        *given = Some(tag);
        Ok(Some(snapshot))
    }
}

/// The collector's archive in the files store, in the two buckets that the repair job reads.
struct ServerArchive {
    store: Arc<dyn ObjectStore>,
    raw: String,
    pii: String,
}

impl ServerArchive {
    /// `None` when there is no store, its buckets could not be set up, or they are not there.
    async fn open(platform: &Platform) -> Option<Self> {
        // Set only when the store is there and the server could set up what it sets up itself.
        platform.analytics_archive.as_ref()?;
        let files = &platform.files;
        let prefix = &files.config.bucket_prefix;
        let archive = Self {
            store: files.store.clone(),
            raw: bucket_name(prefix, suffix::ANALYTICS_RAW),
            pii: bucket_name(prefix, suffix::ANALYTICS_PII),
        };
        for bucket in [&archive.raw, &archive.pii] {
            // Nothing has this prefix, so the answer is empty, or that the bucket is not there. A
            // store that does not answer right now may be back in a minute.
            let look = archive.store.list_keys(bucket, "wrapt-is-it-there/");
            let answer = tokio::time::timeout(crate::wiring::BUCKET_SETUP_TIMEOUT, look).await;
            if matches!(answer, Ok(Err(StoreError::NotFound | StoreError::Other(_)))) {
                return None;
            }
        }
        Some(archive)
    }
}

#[async_trait]
impl ArchiveStore for ServerArchive {
    async fn put(&self, bucket: ArchiveBucket, key: &str, body: Vec<u8>) -> Result<(), SinkError> {
        let bucket = match bucket {
            ArchiveBucket::Events => &self.raw,
            ArchiveBucket::Pii => &self.pii,
        };
        let put = self
            .store
            .put_object(bucket, key, "application/octet-stream", body);
        match tokio::time::timeout(ARCHIVE_TIMEOUT, put).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(SinkError::Unavailable(error.to_string())),
            Err(_) => Err(SinkError::Unavailable("the archive timed out".to_owned())),
        }
    }
}
