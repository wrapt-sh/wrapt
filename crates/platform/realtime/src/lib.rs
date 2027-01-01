//! The realtime WebSocket layer (ADR-0005), platform layer 6.
//!
//! * The wire protocol: the frame types of both directions ([`protocol`]), the topic grammar
//!   ([`topic`]) and the JSON Schema export that the SPA's realtime client is checked against
//!   ([`schema`]).
//! * The in-memory core, with no database: the collection registry and ref ownership
//!   ([`registry`]), feed items and the ring buffer ([`feed`]), per-message visibility
//!   ([`acl`]), the bounded outbound queue with coalescing ([`outbound`]) and the hub that fans
//!   feed items out to subscriptions ([`hub`], with the per-item rules in `derive`).
//! * The per-connection protocol over an abstract socket ([`connection`], [`transport`]) and
//!   the in-process metrics ([`metrics`]).
//! * The composition handle [`Realtime`]: the upgrade route (`http`), the background tasks
//!   ([`Realtime::spawn`]) and the drain (`drain`).

pub mod acl;
pub mod authorize;
pub mod broadcast;
pub mod config;
pub mod connection;
pub(crate) mod derive;
mod drain;
pub mod error;
pub mod feed;
pub mod handshake;
mod http;
pub mod hub;
pub mod metrics;
pub mod notify;
pub mod outbound;
pub mod protocol;
pub mod registry;
pub mod replay;
pub mod schema;
pub mod stream_hub;
pub mod streams;
pub mod tailer;
pub mod topic;
pub mod transport;

pub use acl::{VisInputs, can_see_content, can_see_inputs};
pub use authorize::ProjectTopics;
pub use broadcast::{
    BroadcastMessage, BroadcastReceiver, Broadcaster, LocalBroadcaster, PgBroadcaster,
    PgBroadcasterConfig, PublishError, Received, publish_now,
};
pub use config::{ConfigError, Limits, RealtimeConfig, Timings};
pub use connection::{ConnectionContext, ConnectionEnd, Resumer, serve_connection};
pub use error::{BuildError, HubError, RegistryError, TopicError};
pub use feed::{FeedItem, FeedRing};
pub use hub::{
    ActivityDelivery, ConnHandle, ConnId, HubConfig, HubStats, IdentityHook, Outbound, SubId,
    UserNotice, WsHub,
};
pub use metrics::{Metrics, MetricsSnapshot, Summary};
pub use notify::{
    ActivityGuard, GuardError, Notifier, spawn_fan_in, spawn_fan_in_guarded, spawn_fan_in_with,
};
pub use outbound::{OutboundQueue, Overflow, QueueLimits, QueuedFrame, coalesce_replay};
pub use protocol::{ClientFrame, ServerFrame, SystemKind};
pub use registry::{CollectionSpec, RealtimeRegistry};
pub use stream_hub::{StreamHub, StreamOptions};
pub use streams::{
    ChannelAuthorizer, ChannelTopic, Chunk, EphemeralMerge, POINTER_ABOVE_BYTES, StreamAuthorizer,
    StreamError, StreamMode, StreamRegistry, StreamSource, Streams, StreamsError,
};
pub use topic::Topic;
pub use transport::{TransportError, WsMessage, WsRead, WsWrite};

/// The upgrade route of the realtime socket.
pub const WS_PATH: &str = "/api/v1/ws";

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use wrapt_core::auth::Authenticator;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_graph::Graph;

use crate::authorize::GraphAuthorizer;
use crate::protocol::SystemBody;
use crate::replay::Replayer;
use crate::tailer::FeedTailer;

/// Builds a [`Realtime`].
#[derive(Debug)]
pub struct RealtimeBuilder {
    config: RealtimeConfig,
    collections: Vec<CollectionSpec>,
    metrics: Option<Arc<Metrics>>,
    identity_hook: hub::HookSlot,
    streams: StreamRegistry,
    stream_errors: Vec<streams::StreamRegistryError>,
    stream_options: StreamOptions,
    projects: Option<Arc<dyn authorize::ProjectTopics>>,
}

impl RealtimeBuilder {
    /// Registers one stream of a channel kind (`channel:<kind>:<ref>/<stream>`, ADR-0005):
    /// `stream` is the last `/` segment of the topic (`""` for a channel without one).
    /// Persisted and ephemeral streams of one kind are registered separately, each with its
    /// own mode and authorizer. See the [`streams`] module for the semantics.
    #[must_use]
    pub fn stream(
        mut self,
        kind: &str,
        stream: &str,
        mode: StreamMode,
        authorizer: Arc<dyn ChannelAuthorizer>,
    ) -> Self {
        if let Err(e) = self.streams.register(kind, stream, mode, authorizer) {
            self.stream_errors.push(e);
        }
        self
    }

    /// Tunes the receiving side of the streams (reconciliation interval, replay page size).
    #[must_use]
    pub fn stream_options(mut self, options: StreamOptions) -> Self {
        self.stream_options = options;
        self
    }

    /// Registers a collection (`collection:<name>` topics); each module that wants live lists
    /// calls this once.
    #[must_use]
    pub fn collection(mut self, spec: CollectionSpec) -> Self {
        self.collections.push(spec);
        self
    }

    /// Serves `project:<slug>` topics (ADR-0112 "Realtime") through `projects`, which resolves a
    /// slug to a project id. Without it the topic is refused like an unknown one.
    #[must_use]
    pub fn projects(mut self, projects: Arc<dyn authorize::ProjectTopics>) -> Self {
        self.projects = Some(projects);
        self
    }

    /// Reports to these metrics instead of new ones. Pass the same `Arc` to
    /// [`PgBroadcasterConfig::from_timings`] so the broadcaster's drops and send rate show in
    /// [`Realtime::metrics`], which has to be built after the broadcaster.
    #[must_use]
    pub fn metrics(mut self, metrics: Arc<Metrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Calls `hook` for every `identity.*` feed item before the re-authentication sweep that
    /// item triggers, so the sweep reads fresh credentials (see [`IdentityHook`]).
    #[must_use]
    pub fn identity_hook(mut self, hook: Arc<dyn IdentityHook>) -> Self {
        self.identity_hook = hub::HookSlot(Some(hook));
        self
    }

    /// Builds the handle. Nothing runs until [`Realtime::spawn`]; the router refuses upgrades
    /// (`503`) until the tailer has read the head of the feed and the broadcaster listens.
    ///
    /// # Errors
    /// [`BuildError`] when the configuration is inconsistent ([`RealtimeConfig::validate`]) or
    /// the collections do not fit `graph`'s registry.
    pub fn build(
        self,
        db: Db,
        graph: Graph,
        authenticator: Arc<dyn Authenticator>,
        broadcaster: Arc<dyn Broadcaster>,
        clock: Arc<dyn Clock>,
    ) -> Result<Realtime, BuildError> {
        self.config.validate()?;
        if let Some(e) = self.stream_errors.into_iter().next() {
            return Err(e.into());
        }
        let registry = Arc::new(RealtimeRegistry::new(graph.registry(), self.collections)?);
        let metrics = self.metrics.unwrap_or_default();
        // Position 0 until the tailer reads the head (it raises it before it reports ready).
        let mut hub = hub::WsHub::new(Arc::clone(&registry), self.config.hub_config(), 0);
        if let Some(hook) = self.identity_hook.0 {
            hub = hub.with_identity_hook(hook);
        }
        let hub = Arc::new(hub);
        let tailer = FeedTailer::new(
            db.clone(),
            Arc::clone(&hub),
            &self.config,
            Arc::clone(&clock),
        );
        tailer.set_metrics(Arc::clone(&metrics));
        let replayer = Replayer::new(
            db.clone(),
            Arc::clone(&hub),
            tailer.ring(),
            &self.config,
            Arc::clone(&clock),
        );
        let activity_guard = ActivityGuard::new(db.clone(), graph.clone(), Arc::clone(&clock));
        let mut authorizer = GraphAuthorizer::new(db, graph, registry, Arc::clone(&clock));
        if let Some(projects) = self.projects {
            authorizer = authorizer.with_projects(projects);
        }
        let stream_registry = Arc::new(self.streams);
        let authorizer = StreamAuthorizer::new(Arc::new(authorizer), Arc::clone(&stream_registry));
        let stream_hub = StreamHub::new(
            Arc::clone(&stream_registry),
            &hub,
            Arc::clone(&clock),
            self.stream_options,
        );
        let streams = Streams::new(
            stream_registry,
            Arc::clone(&broadcaster),
            Arc::clone(&clock),
        );
        let cx = ConnectionContext {
            hub: Arc::clone(&hub),
            resumer: Arc::new(replayer),
            authorizer: Arc::new(authorizer),
            authenticator,
            config: self.config,
            clock,
            metrics: Arc::clone(&metrics),
            streams: Some(stream_hub),
        };
        Ok(Realtime {
            inner: Arc::new(Inner {
                streams,
                cx,
                tailer,
                broadcaster,
                activity_guard,
                draining: AtomicBool::new(false),
                active: AtomicUsize::new(0),
                stop: watch::channel(false).0,
            }),
        })
    }
}

struct Inner {
    streams: Streams,
    cx: ConnectionContext,
    tailer: FeedTailer,
    broadcaster: Arc<dyn Broadcaster>,
    /// Judges activity notices with the current ACL of the entities they name.
    activity_guard: ActivityGuard,
    draining: AtomicBool,
    /// Upgraded sockets that have not ended (registered in the hub or not yet).
    active: AtomicUsize,
    stop: watch::Sender<bool>,
}

/// Counts one upgraded socket until it is dropped.
pub(crate) struct ActiveGuard(Arc<Inner>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The realtime layer as the composition root sees it (KR8 plan D19): the upgrade route, the
/// background tasks, the notifier and the metrics. Cheap to clone; clones share one state.
#[derive(Clone)]
pub struct Realtime {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Realtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Realtime").finish_non_exhaustive()
    }
}

impl Realtime {
    /// Starts a build with `config`.
    #[must_use]
    pub fn builder(config: RealtimeConfig) -> RealtimeBuilder {
        RealtimeBuilder {
            config,
            collections: Vec::new(),
            metrics: None,
            identity_hook: hub::HookSlot::default(),
            streams: StreamRegistry::new(),
            stream_errors: Vec::new(),
            stream_options: StreamOptions::default(),
            projects: None,
        }
    }

    /// The collections, where those of installed plugins are set while the server runs.
    #[must_use]
    pub fn registry(&self) -> Arc<RealtimeRegistry> {
        self.inner.cx.hub.registry()
    }

    /// The router serving `GET` [`WS_PATH`]. Its state is inside, so it merges into any
    /// router; mount it before `wrapt_http::layers::apply` so the upgrade request gets the
    /// standard stack. It is not part of the OpenAPI document.
    pub fn router(&self) -> axum::Router {
        http::router(self.clone())
    }

    /// Starts the feed tailer and the broadcaster fan-in. The handle completes after
    /// `shutdown` resolved or [`drain`](Self::drain) finished, and both tasks ended.
    pub fn spawn(&self, shutdown: impl Future<Output = ()> + Send + 'static) -> JoinHandle<()> {
        let stopped = |mut rx: watch::Receiver<bool>| async move {
            let _ = rx.wait_for(|stop| *stop).await;
        };
        let tailer = self
            .inner
            .tailer
            .spawn(stopped(self.inner.stop.subscribe()));
        let fan_in = notify::spawn_fan_in_guarded(
            self.inner.broadcaster.as_ref(),
            Arc::clone(&self.inner.cx.hub),
            self.inner.cx.streams.clone(),
            Some(self.inner.activity_guard.clone()),
            stopped(self.inner.stop.subscribe()),
        );
        let flusher = {
            let streams = self.inner.streams.clone();
            let mut stop = self.inner.stop.subscribe();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(FLUSH_EVERY);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = tick.tick() => { streams.flush_due(); }
                        _ = stop.wait_for(|s| *s) => return,
                    }
                }
            })
        };
        let this = self.clone();
        let mut rx = self.inner.stop.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                () = shutdown => {}
                _ = rx.wait_for(|stop| *stop) => {}
            }
            this.stop_tasks();
            let _ = tailer.await;
            let _ = fan_in.await;
            let _ = flusher.await;
        })
    }

    /// The producer handle for channel streams: publishes chunks to subscribers on every
    /// instance.
    #[must_use]
    pub fn streams(&self) -> Streams {
        self.inner.streams.clone()
    }

    /// A notifier over the same broadcaster: `notify_user` and `notify_activity` reach the
    /// subscriptions of every process that listens.
    #[must_use]
    pub fn notifier(&self) -> Notifier {
        Notifier::new(Arc::clone(&self.inner.broadcaster))
    }

    /// The metrics, with the hub's gauges refreshed.
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        self.inner
            .cx
            .metrics
            .observe_hub(&self.inner.cx.hub.stats());
        &self.inner.cx.metrics
    }

    /// The configuration the handle was built with.
    #[must_use]
    pub fn config(&self) -> &RealtimeConfig {
        &self.inner.cx.config
    }

    /// Retains current system state and sends it to welcomed connections. `None` clears the
    /// retained body of `kind` without sending a frame; new connections receive the current
    /// bodies immediately after their welcome. See [`WsHub::set_system`].
    pub fn set_system(&self, kind: SystemKind, body: Option<SystemBody>) {
        self.inner.cx.hub.set_system(kind, body);
    }

    /// The hub (for tests and diagnostics).
    #[doc(hidden)]
    #[must_use]
    pub fn hub(&self) -> &Arc<hub::WsHub> {
        &self.inner.cx.hub
    }

    /// Whether the tailer has read the head of the feed and the broadcaster listens for
    /// notices, so that upgrades are accepted. A client that connected earlier could fetch
    /// data while a notice that would refresh it is lost without any `notify_lost`.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.inner.tailer.is_ready() && self.inner.broadcaster.is_listening()
    }

    /// Resolves when [`is_ready`](Self::is_ready).
    pub async fn wait_ready(&self) {
        self.inner.tailer.wait_ready().await;
        self.inner.broadcaster.wait_listening().await;
    }

    /// Whether [`drain`](Self::drain) has begun.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.inner.draining.load(Ordering::SeqCst)
    }

    pub(crate) fn accepting(&self) -> bool {
        !self.is_draining() && self.is_ready()
    }

    pub(crate) fn set_draining(&self) {
        self.inner.draining.store(true, Ordering::SeqCst);
    }

    pub(crate) fn connection_context(&self) -> &ConnectionContext {
        &self.inner.cx
    }

    pub(crate) fn active_guard(&self) -> ActiveGuard {
        self.inner.active.fetch_add(1, Ordering::SeqCst);
        ActiveGuard(Arc::clone(&self.inner))
    }

    pub(crate) fn active_connections(&self) -> usize {
        self.inner.active.load(Ordering::SeqCst)
    }

    pub(crate) fn stop_tasks(&self) {
        self.inner.stop.send_replace(true);
    }
}

/// How often the background task sends coalesced ephemeral chunks that became due.
const FLUSH_EVERY: Duration = Duration::from_millis(10);

/// How long [`Realtime::drain`] gives clients in production before it closes them.
pub const DEFAULT_DRAIN_GRACE: Duration = Duration::from_secs(20);
