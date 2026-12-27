//! The snapshot client (plan DT3 D2): pulls the configuration snapshot from the monolith's
//! internal route with a service-account bearer token, sends the last `ETag` as
//! `If-None-Match`, refreshes periodically, and keeps the last good snapshot on any failure.
//! The edge is not ready before the first successful load.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_NONE_MATCH};
use tokio_util::sync::CancellationToken;
use wrapt_analytics_api::{CollectSnapshot, SNAPSHOT_SCHEMA_VERSION};
use wrapt_config::Secret;

use crate::config::SnapshotConfig;
use crate::http::Readiness;

const STATE_ACCEPTING: &str = "accepting";
const STATE_QUIESCED: &str = "quiesced";
/// A drain that timed out: the edge stopped accepting but is not flushed. Reported as
/// `accepting` (it is not quiesced), and an accepting snapshot resumes it.
const STATE_DRAINING: &str = "draining";

/// The most response bytes the client reads.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Shared access to the current snapshot (cheap to clone).
#[derive(Debug, Clone, Default)]
pub struct SnapshotHandle(Arc<RwLock<Option<Arc<CollectSnapshot>>>>);

impl SnapshotHandle {
    /// The current snapshot; `None` before the first load.
    #[must_use]
    pub fn current(&self) -> Option<Arc<CollectSnapshot>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the snapshot.
    pub fn set(&self, snapshot: CollectSnapshot) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(snapshot));
    }
}

/// How the client reaches the snapshot route.
#[derive(Debug)]
pub struct SnapshotClientConfig {
    /// The snapshot URL.
    pub url: String,
    /// The service-account token.
    pub token: Secret,
    /// Time between refreshes.
    pub refresh: Duration,
    /// Timeout of one request.
    pub timeout: Duration,
}

impl From<&SnapshotConfig> for SnapshotClientConfig {
    fn from(c: &SnapshotConfig) -> Self {
        Self {
            url: c.url.clone(),
            token: Secret::new(c.token.expose()),
            refresh: Duration::from_secs(c.refresh_secs),
            timeout: Duration::from_secs(c.timeout_secs),
        }
    }
}

/// What the edge does when the snapshot says to stop or resume accepting (the purge quiescence
/// protocol, PL7 plan decision 2).
pub trait Quiesce: Send + Sync + std::fmt::Debug {
    /// Stops accepting and flushes the sinks; true once nothing is outstanding.
    fn quiesce(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;
    /// Accepts again.
    fn resume(&self);
}

impl Quiesce for crate::batch::Ingestor {
    fn quiesce(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(crate::batch::Ingestor::quiesce(self))
    }

    fn resume(&self) {
        crate::batch::Ingestor::resume(self);
    }
}

/// The result of one refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refresh {
    /// A new snapshot was stored.
    Loaded,
    /// `304`: the stored snapshot is current.
    NotModified,
    /// The refresh failed; the last good snapshot (if any) stays. The text carries no secrets.
    Failed(String),
}

/// Pulls the snapshot.
#[derive(Debug)]
pub struct SnapshotClient {
    config: SnapshotClientConfig,
    http: reqwest::Client,
    handle: SnapshotHandle,
    readiness: Readiness,
    etag: Mutex<Option<String>>,
    /// What the edge reports on every request: `accepting`, or `quiesced` once it stopped and
    /// flushed because a snapshot said so.
    state: Mutex<&'static str>,
    instance: String,
    quiesce: Option<Arc<dyn Quiesce>>,
}

impl SnapshotClient {
    /// A client that stores into `handle` and flips `readiness` on the first load.
    ///
    /// # Panics
    /// The HTTP client cannot be built (a broken TLS setup).
    #[must_use]
    pub fn new(config: SnapshotClientConfig, handle: SnapshotHandle, readiness: Readiness) -> Self {
        // reqwest is built without a TLS provider; the repo's choice is ring.
        let _ = rustls::crypto::ring::default_provider().install_default();
        #[allow(clippy::expect_used)]
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .expect("the HTTP client builds");
        Self {
            config,
            http,
            handle,
            readiness,
            etag: Mutex::new(None),
            state: Mutex::new(STATE_ACCEPTING),
            instance: format!("collect-{}", uuid::Uuid::now_v7().simple()),
            quiesce: None,
        }
    }

    /// Names this edge instance in the `x-collect-instance` header (the pod incarnation id).
    #[must_use]
    pub fn with_instance(mut self, instance: impl Into<String>) -> Self {
        self.instance = instance.into();
        self
    }

    /// Stops and resumes `quiesce` as the snapshot's `accepting` flag changes.
    #[must_use]
    pub fn with_quiesce(mut self, quiesce: Arc<dyn Quiesce>) -> Self {
        self.quiesce = Some(quiesce);
        self
    }

    fn state(&self) -> &'static str {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the request header says: only a flushed edge reports `quiesced`.
    fn reported(&self) -> &'static str {
        if self.state() == STATE_QUIESCED {
            STATE_QUIESCED
        } else {
            STATE_ACCEPTING
        }
    }

    fn set_state(&self, state: &'static str) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = state;
    }

    /// Applies the snapshot's `accepting` flag: stop and flush when it turns false, resume when it
    /// turns true again. The state is reported on the next request.
    async fn apply_accepting(&self, accepting: bool) {
        let current = self.state();
        if !accepting && current != STATE_QUIESCED {
            let flushed = match &self.quiesce {
                Some(q) => q.quiesce().await,
                None => true,
            };
            // Only a flushed edge reports quiesced; otherwise it keeps draining and tries again
            // on the next refresh.
            self.set_state(if flushed {
                STATE_QUIESCED
            } else {
                STATE_DRAINING
            });
        } else if accepting && current != STATE_ACCEPTING {
            // Quiesced or half-drained: the quiesce flag is set in the edge either way.
            if let Some(q) = &self.quiesce {
                q.resume();
            }
            self.set_state(STATE_ACCEPTING);
        }
    }

    /// One conditional request.
    pub async fn refresh(&self) -> Refresh {
        match self.fetch().await {
            Ok(outcome) => outcome,
            Err(message) => Refresh::Failed(message),
        }
    }

    async fn fetch(&self) -> Result<Refresh, String> {
        let known = self
            .etag
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut request = self
            .http
            .get(&self.config.url)
            .bearer_auth(self.config.token.expose())
            .header("x-collect-state", self.reported())
            .header("x-collect-instance", &self.instance);
        // A tag without a stored snapshot would answer 304 forever.
        if let (Some(tag), true) = (&known, self.handle.current().is_some()) {
            request = request.header(IF_NONE_MATCH, tag);
        }
        let response = request.send().await.map_err(|e| describe(&e))?;
        let status = response.status();
        if status == StatusCode::NOT_MODIFIED && self.handle.current().is_some() {
            if let Some(current) = self.handle.current() {
                self.apply_accepting(current.accepting).await;
            }
            return Ok(Refresh::NotModified);
        }
        if status != StatusCode::OK {
            return Err(format!(
                "the snapshot route answered HTTP {}",
                status.as_u16()
            ));
        }
        let tag = response
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BODY_BYTES as u64)
        {
            return Err("the snapshot is too large".to_owned());
        }
        let body = response.bytes().await.map_err(|e| describe(&e))?;
        if body.len() > MAX_BODY_BYTES {
            return Err("the snapshot is too large".to_owned());
        }
        let snapshot: CollectSnapshot = serde_json::from_slice(&body)
            .map_err(|_| "the snapshot is not valid JSON".to_owned())?;
        if snapshot.schema_version > SNAPSHOT_SCHEMA_VERSION {
            return Err(format!(
                "the snapshot has schema version {}, newer than {SNAPSHOT_SCHEMA_VERSION}",
                snapshot.schema_version
            ));
        }
        let accepting = snapshot.accepting;
        self.handle.set(snapshot);
        *self.etag.lock().unwrap_or_else(PoisonError::into_inner) = tag;
        self.readiness.set_ready();
        self.apply_accepting(accepting).await;
        Ok(Refresh::Loaded)
    }

    /// Refreshes until `cancel` fires: at once, then every `refresh` (every second or so until
    /// the first load, so a starting edge becomes ready quickly).
    pub async fn run(self, cancel: CancellationToken) {
        loop {
            match self.refresh().await {
                Refresh::Loaded => tracing::info!("config snapshot loaded"),
                Refresh::NotModified => {}
                Refresh::Failed(message) => {
                    tracing::warn!(%message, "config snapshot refresh failed; keeping the last good one");
                }
            }
            let wait = if self.handle.current().is_some() {
                self.config.refresh
            } else {
                self.config.refresh.min(Duration::from_secs(1))
            };
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }
}

/// An error text without the URL (it may name an internal host) or any header.
fn describe(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "the snapshot request timed out".to_owned()
    } else if error.is_connect() {
        "the snapshot server is unreachable".to_owned()
    } else {
        "the snapshot request failed".to_owned()
    }
}
