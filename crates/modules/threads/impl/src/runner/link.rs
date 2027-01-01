//! The link hub: Wrapt's side of the link to paired runners (OV4c).
//!
//! * the **acceptor** ([`LinkHub::serve_upgraded`]): a runner that dials Wrapt arrives through
//!   the upgrade route of the sandbox listener; the hub runs TLS with Wrapt's link key, asks the
//!   pairing the preface names ([`accept`]) and keeps the link in [`LinkSlots`];
//! * the **dialer** ([`dial`]): the process that holds the advisory lock `runner_link_dialer`
//!   dials every `wrapt_dials` pairing, one connection per (address, machine key), and checks its
//!   lock every few seconds so a lost lock stops it;
//! * **routing** ([`LinkPolicy`]): each stream's kind is checked against the pairing's state
//!   held in memory, updated at once by in-process transitions and on every refresh. `Control`
//!   and `ThreadCore` are HTTP/1.1 served in-process by the sandbox listener's application
//!   behind a per-kind path allow-list ([`LinkCaller`]; RS2); `Console` goes to the console
//!   gateway over TCP and `Agent` to the agent channel;
//! * **state, audit, events** ([`writer`]): `link_state` is written on transitions only, at most
//!   once per 10 s per pairing.
//!
//! Start it from the application with [`LinkHub::start`]; the pairing code paths reach it
//! through `ThreadsDeps::pairing` ([`PairingRuntime::link_hub`](super::pairing::PairingRuntime::link_hub)).
//! It does nothing without Wrapt's link key (the caller does not start it then).

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;
use wrapt_runner_link::agent::{AgentChannels, AgentClient};
use wrapt_runner_link::{
    LinkIo, LinkSlots, PairingCheck, SUPPORTED_VERSIONS, StreamKind, StreamPolicy,
    server_config_any_ed25519,
};

use super::link_key::WraptLinkKey;
use crate::ThreadsDeps;

mod accept;
mod allow;
mod dial;
mod follow_states;
pub(crate) mod home;
mod join;
pub mod moved;
pub mod moved_route;
mod paired_links;
pub(crate) mod realign;
mod serve;
mod store;
mod unaddressed;
mod writer;

/// The default refresh interval: states are read, and the dialer reconciles, this often.
pub const REFRESH: Duration = Duration::from_secs(10);
/// How often a process that does not hold the dialer lock tries for it.
pub const LOCK_RETRY: Duration = Duration::from_secs(30);
/// How often the holder checks its lock session.
pub const LOCK_CHECK: Duration = Duration::from_secs(5);
/// How long Wrapt waits to reach a stream's target.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A monotonic clock in milliseconds, injectable for the write throttling.
pub trait LinkClock: Send + Sync + 'static {
    /// Milliseconds since an arbitrary start.
    fn now_ms(&self) -> u64;
}

/// The real clock.
#[derive(Debug)]
pub struct SystemLinkClock(Instant);

impl Default for SystemLinkClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl LinkClock for SystemLinkClock {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Where the console gateway listens for the machines.
#[derive(Clone)]
pub enum ConsoleTarget {
    /// `[threads.link] console_addr` (`host:port`).
    Fixed(String),
    /// The gateway this server runs itself: it has another address after every start, so it is
    /// asked for at every stream. `None` while there is none.
    Live(Arc<dyn Fn() -> Option<SocketAddr> + Send + Sync>),
}

impl std::fmt::Debug for ConsoleTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fixed(addr) => f.debug_tuple("Fixed").field(addr).finish(),
            Self::Live(_) => f.write_str("Live"),
        }
    }
}

impl ConsoleTarget {
    async fn connect(&self) -> io::Result<TcpStream> {
        match self {
            Self::Fixed(addr) => TcpStream::connect(addr).await,
            Self::Live(now) => match now() {
                Some(addr) => TcpStream::connect(addr).await,
                None => Err(io::ErrorKind::NotConnected.into()),
            },
        }
    }
}

/// Where each stream kind goes on Wrapt's side.
#[derive(Debug, Clone)]
pub struct LinkTargets {
    /// The sandbox listener (`[server] sandbox_listen`). `/control` and `/thread-core` are not
    /// dialed there any more (see [`LinkTargets::app`]): its address family chooses the loopback
    /// address reported as the peer, and it names the listener in logs.
    pub sandbox: SocketAddr,
    /// `/console` goes here.
    pub console: ConsoleTarget,
    /// The sandbox listener's application, served in-process for `/control` and `/thread-core`
    /// (RS2 D3); `sandbox` only chooses the loopback peer address and names the listener in
    /// logs.
    pub app: axum::Router,
}

/// Who a request over a link comes from: the pairing the link serves and the stream kind. The
/// hub puts it in the request's extensions; a request cannot forge it (RS2 D3).
#[derive(Debug, Clone, Copy)]
pub struct LinkCaller {
    /// The pairing the link serves.
    pub pairing: Uuid,
    /// The stream the request arrived on.
    pub kind: StreamKind,
}

/// The intervals the hub runs on. The defaults are the plan's; tests use short ones.
#[derive(Debug, Clone, Copy)]
pub struct LinkTiming {
    /// State refresh and dialer reconciliation.
    pub refresh: Duration,
    /// Lock acquisition retry.
    pub lock_retry: Duration,
    /// Lock check by the holder.
    pub lock_check: Duration,
    /// `(base, cap)` of the reconnect backoff in milliseconds; `None`: the plan's schedule.
    pub backoff_millis: Option<(u64, u64)>,
}

impl Default for LinkTiming {
    fn default() -> Self {
        Self {
            refresh: REFRESH,
            lock_retry: LOCK_RETRY,
            lock_check: LOCK_CHECK,
            backoff_millis: None,
        }
    }
}

/// What the application may set: the link versions Wrapt speaks (a test hook may set `[2]`),
/// the clock of the write throttling, and the timings.
#[derive(Clone)]
pub struct LinkOptions {
    /// The versions Wrapt supports.
    pub supported: Vec<u16>,
    /// The clock of the write throttling and the hourly audit limit.
    pub clock: Arc<dyn LinkClock>,
    /// The intervals.
    pub timing: LinkTiming,
}

impl Default for LinkOptions {
    fn default() -> Self {
        Self {
            supported: SUPPORTED_VERSIONS.to_vec(),
            clock: Arc::new(SystemLinkClock::default()),
            timing: LinkTiming::default(),
        }
    }
}

// --------------------------------------------------------------------------------- routing

const UNSET: u8 = 0;
const PENDING: u8 = 1;
const CONFIRMED: u8 = 2;
const ENDED: u8 = 3;

/// What one link may open now and where its streams go; `allow` is synchronous, so the state is
/// held in memory and updated by the hub.
pub(crate) struct LinkPolicy {
    state: AtomicU8,
    sandbox: SocketAddr,
    console: ConsoleTarget,
    /// The sandbox listener's application, served in-process for `Control` and `ThreadCore`.
    app: axum::Router,
    /// What the idempotency layer asks before it claims a key of a request served over this link
    /// (RS3 D1).
    admission: wrapt_http::idempotency::ClaimAdmission,
    /// The pairing the link serves and the version it negotiated, set while the preface is
    /// judged, before any stream is allowed (the agent stream needs both, OV4g2 D1).
    pairing: Mutex<Option<Uuid>>,
    version: AtomicU16,
    /// This process's agent channels: the agent stream's other end goes here.
    agents: Arc<AgentChannels<Uuid>>,
}

impl LinkPolicy {
    fn new(
        targets: &LinkTargets,
        agents: Arc<AgentChannels<Uuid>>,
        deps: ThreadsDeps,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: AtomicU8::new(UNSET),
            sandbox: targets.sandbox,
            console: targets.console.clone(),
            app: targets.app.clone(),
            admission: wrapt_http::idempotency::ClaimAdmission::new(Arc::new(
                crate::sandbox::LinkAdmission { deps },
            )),
            pairing: Mutex::new(None),
            version: AtomicU16::new(0),
            agents,
        })
    }

    /// Records the pairing and the version the link will have.
    fn set_link(&self, pairing: Uuid, version: u16) {
        *self
            .pairing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pairing);
        self.version.store(version, Ordering::SeqCst);
    }

    fn pairing(&self) -> Option<Uuid> {
        *self
            .pairing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set(&self, state: u8) {
        self.state.store(state, Ordering::SeqCst);
    }

    fn set_check(&self, check: PairingCheck) {
        self.set(match check {
            PairingCheck::Pending => PENDING,
            PairingCheck::Confirmed => CONFIRMED,
            PairingCheck::Ended(_) | PairingCheck::Unknown => ENDED,
        });
    }

    fn set_text(&self, state: &str) {
        self.set(match state {
            "pending" => PENDING,
            "confirmed" => CONFIRMED,
            _ => ENDED,
        });
    }
}

#[async_trait]
impl StreamPolicy for LinkPolicy {
    fn allow(&self, kind: StreamKind) -> bool {
        match self.state.load(Ordering::SeqCst) {
            PENDING => kind == StreamKind::Control,
            // The agent stream (OV4g2 D1) needs a confirmed pairing on a version 3 link.
            CONFIRMED => kind != StreamKind::Agent || self.version.load(Ordering::SeqCst) >= 3,
            _ => false,
        }
    }

    async fn connect(&self, kind: StreamKind) -> io::Result<Box<dyn LinkIo>> {
        let tcp = match kind {
            StreamKind::Console => timeout(CONNECT_TIMEOUT, self.console.connect()).await,
            StreamKind::Control | StreamKind::ThreadCore => {
                return self.connect_served(kind);
            }
            StreamKind::Agent => return self.connect_agent().await,
        }
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        let _ = tcp.set_nodelay(true);
        Ok(Box::new(tcp))
    }
}

/// The in-memory pipe between the agent stream and its channel, and between a served stream and
/// its HTTP/1.1 connection.
const AGENT_PIPE: usize = 64 * 1024;

impl LinkPolicy {
    /// `Control` and `ThreadCore` (RS2 D3): one end of a duplex goes to the link; the other is
    /// an HTTP/1.1 connection served by the sandbox listener's application, after the kind's
    /// allow-list, with the pairing's identity and the listener's loopback peer address.
    fn connect_served(&self, kind: StreamKind) -> io::Result<Box<dyn LinkIo>> {
        let pairing = self
            .pairing()
            .ok_or_else(|| io::Error::from(io::ErrorKind::PermissionDenied))?;
        let (ours, theirs) = tokio::io::duplex(AGENT_PIPE);
        let loopback = if self.sandbox.is_ipv4() {
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        };
        tokio::spawn(serve::serve_stream(
            theirs,
            self.app.clone(),
            LinkCaller { pairing, kind },
            self.admission.clone(),
            SocketAddr::new(loopback, 0),
        ));
        Ok(Box::new(ours))
    }

    /// The agent stream (D1): one end of a duplex goes to the link; the other becomes the
    /// pairing's channel, replacing and closing an older one.
    async fn connect_agent(&self) -> io::Result<Box<dyn LinkIo>> {
        let pairing = self
            .pairing()
            .ok_or_else(|| io::Error::from(io::ErrorKind::PermissionDenied))?;
        let (ours, theirs) = tokio::io::duplex(AGENT_PIPE);
        let client = AgentClient::connect(theirs)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        self.agents.insert(pairing, client);
        Ok(Box::new(ours))
    }
}

// ----------------------------------------------------------------------------------- the hub

/// One pairing's live link bookkeeping.
struct Entry {
    policy: Arc<LinkPolicy>,
    account: Uuid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Dialed,
    Accepted,
}

pub(crate) struct Hub {
    deps: ThreadsDeps,
    key: WraptLinkKey,
    server: Option<Arc<rustls::ServerConfig>>,
    targets: LinkTargets,
    supported: Vec<u16>,
    timing: LinkTiming,
    clock: Arc<dyn LinkClock>,
    dialed: LinkSlots<Uuid>,
    accepted: LinkSlots<Uuid>,
    /// The live agent channel of each pairing in this process (OV4g2 D1).
    agents: Arc<AgentChannels<Uuid>>,
    entries: Mutex<HashMap<Uuid, Entry>>,
    writer: writer::Writer,
    wake: watch::Sender<u64>,
    stop: watch::Sender<bool>,
    holder: AtomicBool,
    dials: AtomicU64,
    groups: AtomicUsize,
    joins: AtomicUsize,
}

/// A cheap handle to the hub: what the pairing code paths and the routes hold.
#[derive(Clone)]
pub struct LinkHub(Arc<Hub>);

/// A weak handle, so the runtime that stores it does not keep the hub alive.
#[derive(Clone, Default)]
pub(crate) struct WeakLinkHub(Weak<Hub>);

impl WeakLinkHub {
    pub(crate) fn upgrade(&self) -> Option<LinkHub> {
        self.0.upgrade().map(LinkHub)
    }
}

/// Owns the hub's tasks: dropping it stops the hub and closes its links.
pub struct LinkHubHandle {
    hub: LinkHub,
    tasks: Vec<JoinHandle<()>>,
}

impl LinkHubHandle {
    /// The hub, for the routes and the pairing code paths.
    #[must_use]
    pub fn hub(&self) -> LinkHub {
        self.hub.clone()
    }

    /// Stops the tasks at once and closes every link.
    pub fn shutdown(&self) {
        for task in &self.tasks {
            task.abort();
        }
        self.hub.0.dialed.close_all();
        self.hub.0.accepted.close_all();
    }

    /// Stops the hub gracefully: the dialer closes its links and releases the lock (and its
    /// database session), then the rest stops. Use it at shutdown instead of dropping the handle.
    pub async fn stop(mut self) {
        self.hub.0.stop.send_replace(true);
        let tasks = std::mem::take(&mut self.tasks);
        for (n, task) in tasks.into_iter().enumerate() {
            if n == 0 {
                // The dialer releases its lock before it ends.
                let mut task = task;
                if timeout(Duration::from_secs(5), &mut task).await.is_err() {
                    task.abort();
                }
            } else {
                task.abort();
            }
        }
        self.hub.0.dialed.close_all();
        self.hub.0.accepted.close_all();
    }
}

impl Drop for LinkHubHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl LinkHub {
    /// Starts the hub: the dialer (it waits for the lock) and the refresher. It attaches itself
    /// to `deps.pairing`, so the upgrade route and the pairing code paths find it.
    pub fn start(
        deps: ThreadsDeps,
        key: WraptLinkKey,
        targets: LinkTargets,
        options: LinkOptions,
    ) -> LinkHubHandle {
        let server = match server_config_any_ed25519(key.key()) {
            Ok(config) => Some(config),
            Err(error) => {
                tracing::error!(%error, "the runner link cannot accept connections");
                None
            }
        };
        let hub = Arc::new(Hub {
            deps,
            key,
            server,
            targets,
            supported: options.supported,
            timing: options.timing,
            clock: options.clock,
            dialed: LinkSlots::new(),
            accepted: LinkSlots::new(),
            agents: Arc::new(AgentChannels::new()),
            entries: Mutex::new(HashMap::new()),
            writer: writer::Writer::default(),
            wake: watch::channel(0).0,
            stop: watch::channel(false).0,
            holder: AtomicBool::new(false),
            dials: AtomicU64::new(0),
            groups: AtomicUsize::new(0),
            joins: AtomicUsize::new(0),
        });
        let hub = LinkHub(hub);
        hub.0.deps.pairing.attach_link_hub(&hub);
        let tasks = vec![
            tokio::spawn(dial::run(hub.0.clone())),
            tokio::spawn(refresher(hub.0.clone())),
        ];
        LinkHubHandle { hub, tasks }
    }

    pub(crate) fn downgrade(&self) -> WeakLinkHub {
        WeakLinkHub(Arc::downgrade(&self.0))
    }

    /// Asks the hub to look again now: a pairing was recorded, confirmed or ended.
    pub fn wake(&self) {
        self.0.wake.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Pairings of these service accounts ended in this process: their links stop taking
    /// streams at once and close, and the hub looks again.
    pub fn notify_ended(&self, accounts: &[Uuid]) {
        let hub = &self.0;
        let ended: Vec<Uuid> = {
            let entries = hub.lock_entries();
            entries
                .iter()
                .filter(|(_, e)| accounts.contains(&e.account))
                .map(|(id, _)| *id)
                .collect()
        };
        for id in ended {
            hub.end_link(id);
        }
        self.wake();
    }

    /// Reads the states of the live links and writes what the throttle held back: what the
    /// refresher does every interval.
    pub async fn refresh_now(&self) {
        self.0.refresh().await;
    }

    /// Whether a live link serves the pairing.
    #[must_use]
    pub fn has_link(&self, pairing: Uuid) -> bool {
        self.0.dialed.get(&pairing).is_some() || self.0.accepted.get(&pairing).is_some()
    }

    /// The live agent channel of the pairing in this process, if there is one (OV4g2 D1): a
    /// channel exists only for a confirmed pairing on a version 3 link whose runner opened
    /// `/agent`. A closed one is forgotten.
    #[must_use]
    pub fn agent_channel(&self, pairing: Uuid) -> Option<AgentClient> {
        self.0.agents.get(&pairing)
    }

    /// The negotiated version of the pairing's live link in this process.
    #[must_use]
    pub fn link_version(&self, pairing: Uuid) -> Option<u16> {
        self.0
            .dialed
            .get(&pairing)
            .map(|l| l.version())
            .or_else(|| self.0.accepted.get(&pairing).map(|l| l.version()))
    }

    /// Signs an install or remove grant with Wrapt's link key.
    #[must_use]
    pub fn sign_grant(
        &self,
        grant: &wrapt_runner_link::agent::HomeGrant,
    ) -> wrapt_runner_link::agent::SignedGrant {
        wrapt_runner_link::agent::sign_grant(self.0.key.key(), grant)
    }

    /// The number of connections the dialer is keeping up, one per (address, machine key).
    #[must_use]
    pub fn dialing_groups(&self) -> usize {
        self.0.groups.load(Ordering::SeqCst)
    }

    /// The number of join tasks the joiner keeps up (OV4d2), one per token it works on.
    #[must_use]
    pub fn joining(&self) -> usize {
        self.0.joins.load(Ordering::SeqCst)
    }

    /// Whether this hub holds the dialer lock.
    #[must_use]
    pub fn is_holder(&self) -> bool {
        self.0.holder.load(Ordering::SeqCst)
    }

    /// How many connections the dialer started.
    #[must_use]
    pub fn dials(&self) -> u64 {
        self.0.dials.load(Ordering::SeqCst)
    }

    /// How many link-state rows the hub has written.
    #[must_use]
    pub fn state_writes(&self) -> u64 {
        self.0.writer.writes()
    }

    /// Serves a runner that dialed Wrapt, over the upgraded connection `io` (D6).
    pub async fn serve_upgraded<IO>(&self, io: IO)
    where
        IO: LinkIo + 'static,
    {
        accept::serve(&self.0, io).await;
    }
}

impl Hub {
    fn lock_entries(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Entry>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn slots(&self, origin: Origin) -> &LinkSlots<Uuid> {
        match origin {
            Origin::Dialed => &self.dialed,
            Origin::Accepted => &self.accepted,
        }
    }

    /// Ends a pairing's link: no new streams, the link closed, the bookkeeping dropped.
    fn end_link(&self, id: Uuid) {
        if let Some(entry) = self.lock_entries().remove(&id) {
            entry.policy.set(ENDED);
        }
        self.dialed.end(&id);
        self.accepted.end(&id);
        self.agents.remove(&id);
    }

    fn has_live_link(&self, id: Uuid) -> bool {
        self.dialed.get(&id).is_some() || self.accepted.get(&id).is_some()
    }

    fn wake(&self) {
        self.wake.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// One refresh: the states of the live links from the database, and the writes the
    /// throttle held back.
    async fn refresh(self: &Arc<Self>) {
        // Forget bookkeeping of links that are gone.
        let dead: Vec<Uuid> = self
            .lock_entries()
            .keys()
            .copied()
            .filter(|id| !self.has_live_link(*id))
            .collect();
        {
            let mut entries = self.lock_entries();
            for id in dead {
                entries.remove(&id);
            }
        }
        let ids: Vec<Uuid> = self.lock_entries().keys().copied().collect();
        if !ids.is_empty() {
            match store::states(&self.deps, &ids).await {
                Ok(rows) => {
                    for id in &ids {
                        match rows.iter().find(|(row, _)| row == id) {
                            Some((_, state))
                                if !matches!(state.as_str(), "cancelled" | "replaced") =>
                            {
                                if let Some(entry) = self.lock_entries().get(id) {
                                    entry.policy.set_text(state);
                                }
                            }
                            _ => self.end_link(*id),
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(?error, "reading the states of the runner links failed");
                }
            }
        }
        self.flush_states().await;
    }
}

/// Refreshes the states every interval and whenever woken.
async fn refresher(hub: Arc<Hub>) {
    let mut wake = hub.wake.subscribe();
    let mut tick = tokio::time::interval(hub.timing.refresh);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            changed = wake.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
        hub.refresh().await;
    }
}
