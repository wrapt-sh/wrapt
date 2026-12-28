//! The snapshot client (plan DT3 D2): asks its source for the configuration snapshot, refreshes
//! periodically, and keeps the last good snapshot on any failure. The collector is not ready
//! before the first successful load.
//!
//! The separate edge asks the monolith's internal route ([`HttpSource`]) with a service-account
//! bearer token, and sends the last `ETag` as `If-None-Match`. The server of an installation gives
//! its own source (ADR-0133 section 2).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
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

/// What a collector says about itself when it asks for the snapshot.
#[derive(Debug, Clone, Copy)]
pub struct CollectorState<'a> {
    /// The instance (the pod incarnation id).
    pub instance: &'a str,
    /// `accepting`, or `quiesced` once it stopped and wrote everything out because a snapshot
    /// said so.
    pub state: &'static str,
}

/// Where the snapshot comes from.
#[async_trait]
pub trait SnapshotSource: Send + Sync + std::fmt::Debug {
    /// Records `collector` and answers the snapshot; `None` when the one given before is still
    /// current. `held` is false while the collector has none, and then `None` is no answer.
    ///
    /// # Errors
    /// The text for the log. It carries no secret and no address.
    async fn fetch(
        &self,
        collector: CollectorState<'_>,
        held: bool,
    ) -> Result<Option<CollectSnapshot>, String>;
}

/// The monolith's internal route.
#[derive(Debug)]
pub struct HttpSource {
    url: String,
    token: Secret,
    http: reqwest::Client,
    etag: Mutex<Option<String>>,
}

impl HttpSource {
    /// A source for `url`.
    ///
    /// # Panics
    /// The HTTP client cannot be built (a broken TLS setup).
    #[must_use]
    pub fn new(url: String, token: Secret, timeout: Duration) -> Self {
        // reqwest is built without a TLS provider; the repo's choice is ring.
        let _ = rustls::crypto::ring::default_provider().install_default();
        #[allow(clippy::expect_used)]
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("the HTTP client builds");
        Self {
            url,
            token,
            http,
            etag: Mutex::new(None),
        }
    }
}

#[async_trait]
impl SnapshotSource for HttpSource {
    async fn fetch(
        &self,
        collector: CollectorState<'_>,
        held: bool,
    ) -> Result<Option<CollectSnapshot>, String> {
        let known = self
            .etag
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut request = self
            .http
            .get(&self.url)
            .bearer_auth(self.token.expose())
            .header("x-collect-state", collector.state)
            .header("x-collect-instance", collector.instance);
        // A tag without a stored snapshot would answer 304 forever.
        if let (Some(tag), true) = (&known, held) {
            request = request.header(IF_NONE_MATCH, tag);
        }
        let response = request.send().await.map_err(|e| describe(&e))?;
        let status = response.status();
        if status == StatusCode::NOT_MODIFIED && held {
            return Ok(None);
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
        *self.etag.lock().unwrap_or_else(PoisonError::into_inner) = tag;
        Ok(Some(snapshot))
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
    source: Arc<dyn SnapshotSource>,
    refresh: Duration,
    handle: SnapshotHandle,
    readiness: Readiness,
    /// What the edge reports on every request: `accepting`, or `quiesced` once it stopped and
    /// flushed because a snapshot said so.
    state: Mutex<&'static str>,
    instance: String,
    quiesce: Option<Arc<dyn Quiesce>>,
}

impl SnapshotClient {
    /// A client of the internal route that stores into `handle` and flips `readiness` on the
    /// first load.
    ///
    /// # Panics
    /// As [`HttpSource::new`].
    #[must_use]
    pub fn new(config: SnapshotClientConfig, handle: SnapshotHandle, readiness: Readiness) -> Self {
        let source = HttpSource::new(config.url, config.token, config.timeout);
        Self::of(Arc::new(source), config.refresh, handle, readiness)
    }

    /// A client that asks `source` every `refresh`.
    #[must_use]
    pub fn of(
        source: Arc<dyn SnapshotSource>,
        refresh: Duration,
        handle: SnapshotHandle,
        readiness: Readiness,
    ) -> Self {
        Self {
            source,
            refresh,
            handle,
            readiness,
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

    /// Asks the source once.
    pub async fn refresh(&self) -> Refresh {
        let held = self.handle.current();
        let collector = CollectorState {
            instance: &self.instance,
            state: self.reported(),
        };
        match (self.source.fetch(collector, held.is_some()).await, held) {
            (Ok(Some(snapshot)), _) => {
                let accepting = snapshot.accepting;
                self.handle.set(snapshot);
                self.readiness.set_ready();
                self.apply_accepting(accepting).await;
                Refresh::Loaded
            }
            (Ok(None), Some(current)) => {
                self.apply_accepting(current.accepting).await;
                Refresh::NotModified
            }
            (Ok(None), None) => Refresh::Failed("the source has no snapshot".to_owned()),
            (Err(message), _) => Refresh::Failed(message),
        }
    }

    /// Refreshes until `cancel` fires: at once, then every `refresh` (every second or so until
    /// the first load, so a starting edge becomes ready quickly).
    pub async fn run(self, cancel: CancellationToken) {
        // A failure that repeats is logged once.
        let mut failing: Option<String> = None;
        loop {
            match self.refresh().await {
                Refresh::Loaded => {
                    tracing::info!("config snapshot loaded");
                    failing = None;
                }
                Refresh::NotModified => failing = None,
                Refresh::Failed(message) if failing.as_ref() == Some(&message) => {}
                Refresh::Failed(message) => {
                    tracing::warn!(%message, "config snapshot refresh failed; keeping the last good one");
                    failing = Some(message);
                }
            }
            let wait = if self.handle.current().is_some() {
                self.refresh
            } else {
                self.refresh.min(Duration::from_secs(1))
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
