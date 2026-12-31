//! The realtime layer in the server (KR10b plan D13, ADR-0005 "Composition contract for KR10").
//!
//! [`ServerRealtime`] builds, for the server role: the [`Metrics`], a [`RealtimeConfig`] from
//! `[http] app_origin`, identity's session cookie name and `[release]`, a [`PgBroadcaster`], and
//! the [`Realtime`] handle with one [`CollectionSpec`] per
//! [`AppBuilder::collection`](crate::AppBuilder::collection) registration. The handle's router
//! (`GET /api/v1/ws`) merges into the public router before the standard stack; its tailer and
//! fan-in start with [`ServerRealtime::start`]; readiness waits for [`Realtime::is_ready`]; on
//! shutdown [`ServerRealtime::drain`] runs before the supervisor is told to stop.
//!
//! The broadcaster is spawned when the handle is built, because the handle needs it; it stops
//! when [`ServerRealtime::shutdown`] runs, when the tasks of [`ServerRealtime::into_tasks`] are
//! cancelled, or when the value is dropped. Under `serve --with-worker` the same broadcaster
//! serves the worker's [`Notifier`](wrapt_realtime::Notifier) ([`ServerRealtime::broadcaster`]).

use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, DropGuard};
use wrapt_core::auth::Authenticator;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_events::{ActivityEntryId, ActivityNotice, ActivityNotifier};
use wrapt_identity::Identity;
use wrapt_realtime::handshake::RecheckBus;
use wrapt_realtime::protocol::{SystemBody, SystemKind};
use wrapt_realtime::{
    Broadcaster, IdentityHook, Metrics, PgBroadcaster, PgBroadcasterConfig, Realtime,
    RealtimeConfig,
};
use wrapt_settings::Settings;

use crate::config::ReleaseConfig;
use crate::settings::{MAINTENANCE, RELEASE};
use crate::supervise::Task;
use crate::{App, BuildError};

/// The producer handle of the channel streams, shared by every clone of the platform. The server's
/// realtime layer installs it when it is built; modules that publish (Threads) hold the handle
/// from before that and publish nothing while it is empty.
#[derive(Clone, Default)]
pub struct LateStreams(Arc<RwLock<Option<wrapt_realtime::Streams>>>);

impl LateStreams {
    /// Installs (or replaces) the producer handle.
    pub fn set(&self, streams: wrapt_realtime::Streams) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(streams);
    }

    /// The producer handle, once there is one.
    #[must_use]
    pub fn get(&self) -> Option<wrapt_realtime::Streams> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl std::fmt::Debug for LateStreams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateStreams").finish_non_exhaustive()
    }
}

/// Identity's credential cache, evicted from the feed (plan D15): a change made by another
/// process reaches this one as an `identity.*` event, and the re-authentication sweep it triggers
/// must not read a principal cached before the change.
///
/// `user:<id>` evicts that user; `group:<id>`, `identity:agents` and anything unparsable evict
/// every cached credential (a group's members are not in the item, and the agent epoch is not
/// per user), which only costs the next request a database read.
#[derive(Debug, Clone)]
pub struct EvictIdentityCache {
    identity: Identity,
    recheck: Option<RecheckBus>,
}

impl EvictIdentityCache {
    /// A hook over `identity`.
    #[must_use]
    pub fn new(identity: Identity) -> Self {
        Self {
            identity,
            recheck: None,
        }
    }

    /// This hook, also asking `bus`'s subscribers (the collaboration sockets) to re-check the
    /// user at once after the cache is evicted.
    #[must_use]
    pub fn with_recheck(mut self, bus: RecheckBus) -> Self {
        self.recheck = Some(bus);
        self
    }
}

impl IdentityHook for EvictIdentityCache {
    fn evict(&self, _event_type: &str, subject: &str) {
        match subject
            .strip_prefix("user:")
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
        {
            Some(id) => self.identity.evict_cached_user(UserId::from_uuid(id)),
            None => self.identity.evict_cached_all(),
        }
        if let Some(bus) = &self.recheck {
            bus.notify_subject(subject);
        }
    }
}

/// The notifier the app's [`Events`](wrapt_events::Events) are built with. It forwards to the
/// real one once a process installs it ([`App::install_activity_notifier`]): the worker's tasks
/// do, since only they own a broadcaster; a process that never does (the `openapi` and `events`
/// exports, a server without a worker) drops the notices, which is the registry's default.
#[derive(Default)]
pub(crate) struct DeferredNotifier {
    inner: std::sync::RwLock<Option<Arc<dyn ActivityNotifier>>>,
}

impl DeferredNotifier {
    pub(crate) fn install(&self, notifier: Arc<dyn ActivityNotifier>) {
        if let Ok(mut slot) = self.inner.write() {
            *slot = Some(notifier);
        }
    }

    fn get(&self) -> Option<Arc<dyn ActivityNotifier>> {
        self.inner.read().ok().and_then(|slot| slot.clone())
    }
}

impl ActivityNotifier for DeferredNotifier {
    fn activity_written(&self, ids: &[ActivityEntryId]) {
        if let Some(notifier) = self.get() {
            notifier.activity_written(ids);
        }
    }

    fn entries_written(&self, notices: &[ActivityNotice]) {
        if let Some(notifier) = self.get() {
            notifier.entries_written(notices);
        }
    }
}

/// The realtime handle of a server process and the tasks behind it.
pub struct ServerRealtime {
    realtime: Realtime,
    broadcaster: Arc<PgBroadcaster>,
    stop: CancellationToken,
    guard: Option<DropGuard>,
    broadcaster_task: Mutex<Option<JoinHandle<()>>>,
    realtime_task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for ServerRealtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerRealtime").finish_non_exhaustive()
    }
}

/// The realtime configuration of `app`: the SPA's origin, identity's cookie name and the release
/// versions; the limits and timings are ADR-0005's defaults.
fn config(app: &App) -> RealtimeConfig {
    let platform = &app.platform;
    RealtimeConfig {
        app_origin: platform.http.app_origin.clone(),
        session_cookie: platform.identity.session_cookie_name().to_owned(),
        server_version: platform.release.version.clone(),
        min_client_version: platform.release.min_client_version.clone(),
        ..RealtimeConfig::default()
    }
}

/// Applies cached system state without IO. The running release remains authoritative for this
/// instance; only another release announced at or after its start reaches its sockets.
pub(crate) fn apply_system_state(
    realtime: &Realtime,
    settings: &Settings,
    release: &ReleaseConfig,
    started_at: Timestamp,
) {
    let maintenance = settings.get(&MAINTENANCE);
    realtime.set_system(
        SystemKind::Maintenance,
        Some(SystemBody::Maintenance {
            read_only: maintenance.read_only,
            message: maintenance.message,
        }),
    );
    let updated_at = settings
        .entry(RELEASE.name())
        .and_then(|entry| entry.updated_at);
    let announcement = settings.get(&RELEASE).filter(|announcement| {
        announcement.server_version != release.version
            && updated_at.is_some_and(|updated_at| updated_at >= started_at)
    });
    realtime.set_system(
        SystemKind::Release,
        announcement.map(|announcement| SystemBody::Release {
            server_version: announcement.server_version,
            min_client_version: announcement.min_client_version,
        }),
    );
}

/// Publishes the move's state to every socket (OV4f, plan D2 step 1): the SPA shows the read-only
/// banner while it is `moving`. A normal instance that never moved retains nothing, so no
/// existing connection sees a new frame; the return to `normal` is announced once and retained.
pub(crate) fn apply_move_state(
    realtime: &Realtime,
    snapshot: &wrapt_relocation::mode::ModeSnapshot,
    announce_normal: bool,
) {
    use wrapt_relocation_api::Mode;
    let body = match snapshot.mode {
        Mode::Moving | Mode::Moved => Some(SystemBody::Move {
            state: snapshot.mode.to_string(),
            moved_to: snapshot.moved_to.clone(),
        }),
        Mode::Normal if announce_normal => Some(SystemBody::Move {
            state: Mode::Normal.to_string(),
            moved_to: None,
        }),
        Mode::Normal | Mode::Receiving => None,
    };
    realtime.set_system(SystemKind::Move, body);
}

/// Resolves `project:<slug>` topics through the projects registry (ADR-0112 "Realtime").
struct RegistryTopics(Arc<dyn wrapt_projects_api::ProjectDirectory>);

impl std::fmt::Debug for RegistryTopics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegistryTopics")
    }
}

impl wrapt_realtime::ProjectTopics for RegistryTopics {
    fn find<'a>(
        &'a self,
        key: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<uuid::Uuid>, wrapt_realtime::authorize::AuthzError>,
    > {
        Box::pin(async move {
            self.0
                .find(key)
                .await
                .map(|found| found.map(|r| r.project.id.as_uuid()))
                .map_err(|e| wrapt_realtime::authorize::AuthzError::Unavailable(e.to_string()))
        })
    }
}

impl ServerRealtime {
    /// Builds the handle and starts the broadcaster (it listens for notices at once). The tailer
    /// and the fan-in wait for [`start`](Self::start), so until then the upgrade answers `503`
    /// and [`Realtime::is_ready`] is false.
    ///
    /// # Errors
    /// [`BuildError::Realtime`] when the configuration is inconsistent or a registered
    /// collection does not fit the graph registry.
    pub fn new(app: &App) -> Result<Self, BuildError> {
        let platform = &app.platform;
        let config = config(app);
        let metrics = Arc::new(Metrics::default());
        let stop = CancellationToken::new();
        let (broadcaster, broadcaster_task) = PgBroadcaster::spawn(
            &platform.db,
            PgBroadcasterConfig::from_timings(&config.timings, metrics.clone()),
            stop.clone().cancelled_owned(),
        );
        let mut builder = Realtime::builder(config)
            .metrics(metrics)
            .projects(Arc::new(RegistryTopics(Arc::new(
                platform.projects.clone(),
            ))))
            .identity_hook(Arc::new(
                EvictIdentityCache::new(platform.identity.clone())
                    .with_recheck(platform.user_recheck.clone()),
            ));
        for spec in &app.collections {
            builder = builder.collection(spec.clone());
        }
        builder = crate::modules::threads::register_streams(builder, platform);
        let authenticator: Arc<dyn Authenticator> = Arc::new(platform.identity.clone());
        let realtime = builder.build(
            platform.db.clone(),
            platform.graph.clone(),
            authenticator,
            broadcaster.clone() as Arc<dyn Broadcaster>,
            platform.clock.clone(),
        );
        // A failed build must not leave the broadcaster running.
        let guard = stop.clone().drop_guard();
        let realtime = realtime?;
        // After the hook that sets their records, so the collections find them. It holds nothing
        // that holds the programs.
        if let Some(programs) = platform.plugins.process_plugins() {
            let (registry, graph) = (realtime.registry(), platform.graph.clone());
            programs.on_offers(Arc::new(move |_, offers| {
                crate::services::plugin_registers::set_collections(&registry, &graph, offers);
            }));
        }
        platform.streams.set(realtime.streams());
        Ok(Self {
            realtime,
            broadcaster,
            stop,
            guard: Some(guard),
            broadcaster_task: Mutex::new(Some(broadcaster_task)),
            realtime_task: Mutex::new(None),
        })
    }

    /// The handle: its router, readiness and drain.
    #[must_use]
    pub fn handle(&self) -> &Realtime {
        &self.realtime
    }

    /// The broadcaster, for a worker's notifier in the same process.
    #[must_use]
    pub fn broadcaster(&self) -> Arc<PgBroadcaster> {
        self.broadcaster.clone()
    }

    /// Starts the feed tailer and the broadcaster fan-in. A second call does nothing.
    pub fn start(&self) {
        let Ok(mut slot) = self.realtime_task.lock() else {
            return;
        };
        if slot.is_none() {
            *slot = Some(self.realtime.spawn(self.stop.clone().cancelled_owned()));
        }
    }

    /// Drains the sockets (`reconnect`, then `1012` after `grace`) and stops the tailer and the
    /// fan-in. The broadcaster keeps running until [`shutdown`](Self::shutdown) or the tasks of
    /// [`into_tasks`](Self::into_tasks) stop.
    pub async fn drain(&self, grace: Duration) {
        self.realtime.drain(grace).await;
    }

    /// Stops everything and waits for the tasks.
    pub async fn shutdown(mut self) {
        if let Some(guard) = self.guard.take() {
            guard.disarm().cancel();
        }
        let handles = [take(&self.realtime_task), take(&self.broadcaster_task)];
        for handle in handles.into_iter().flatten() {
            let _ = handle.await;
        }
    }

    /// Starts the tailer and the fan-in and returns the supervised tasks that own them: each
    /// ends when the supervisor's token is cancelled (after the drain), and a task that ends
    /// before that stops the others.
    #[must_use]
    pub fn into_tasks(mut self) -> Vec<Task> {
        self.start();
        let stop = match self.guard.take() {
            Some(guard) => guard.disarm(),
            None => self.stop.clone(),
        };
        let mut tasks = Vec::new();
        for (name, handle) in [
            ("realtime", take(&self.realtime_task)),
            ("realtime.broadcaster", take(&self.broadcaster_task)),
        ] {
            let Some(handle) = handle else { continue };
            let stop = stop.clone();
            tasks.push(Task::new(
                name,
                move |token: CancellationToken| async move {
                    let mut handle = handle;
                    let result = tokio::select! {
                        () = token.cancelled() => {
                            stop.cancel();
                            handle.await
                        }
                        result = &mut handle => result,
                    };
                    result.map_err(|e| format!("the {name} task failed: {e}"))
                },
            ));
        }
        tasks
    }
}

fn take(slot: &Mutex<Option<JoinHandle<()>>>) -> Option<JoinHandle<()>> {
    slot.lock().ok().and_then(|mut slot| slot.take())
}
