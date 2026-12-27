//! The machine's side of the runner link (OV4c plan D8).
//!
//! A pairing that carries a link (`pair.v2` or the claim answer) never uses OV4b's direct mode:
//! the agent serves the link (`wrapt_dials`, on the pairing address) or dials Wrapt
//! (`runner_dials`), always pinned to Wrapt's key, and runs three local forwards over it: the
//! control plane on `127.0.0.1:<ephemeral>`, and the threads' two ports on the forward address.
//! The runner is always the HTTP/2 client, so every stream starts here.

use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use wrapt_runner_link::{
    AcceptedState, Backoff, EndedState, HANDSHAKE_TIMEOUT, LinkError, LinkKey, OpenError, PeerKey,
    Preface, Refusal, RunnerLink, SUPPORTED_VERSIONS, StreamKind, UpdateSide, UpgradeTls,
    accept_tls,
    agent::serve_agent,
    client_config,
    moved::{MovedPending, RunnerStarted, runner_start_or_moved},
    server_config_pinned, tls_connect, upgrade_dial_via,
};
use wrapt_runner_pairing::{LinkDirection, LinkInfo, MachineKey};

use super::{
    AgentEvent,
    home::HomeAgent,
    moved,
    state::{self, MovedRecord, Paths},
};

/// How many connections one forward carries at once.
const MAX_CONNECTIONS: usize = 256;
/// How many handshakes the link's listener runs at once.
const MAX_HANDSHAKES: usize = 32;
/// Opening a stream.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// The two thread forwards, for the busy-port flags.
#[derive(Clone, Copy, Debug)]
pub(super) enum ThreadPort {
    Core = 0,
    Console = 1,
}

/// What the link told the pairing loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Note {
    /// A link was accepted for this pairing (`pending` or `confirmed`).
    Accepted,
    /// Wrapt answered that the pairing ended.
    Ended(EndedState),
    /// Wrapt answered that it does not know the pairing.
    Unknown,
    /// Wrapt moved: the new configuration is persisted and acknowledged (OV4g); the agent
    /// restarts the link service for the new direction.
    Moved,
}

/// `<runtime>/link.json`: what `runner status` shows. No secret: the fingerprint of Wrapt's
/// public key and states.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkFile {
    pub direction: LinkDirection,
    /// `SHA256:...` of Wrapt's link key.
    pub wrapt_fingerprint: String,
    /// `connected`, `waiting`, `refused_update_runner`, `refused_update_wrapt`, `refused_key`,
    /// `pairing_unknown` or `pairing_ended`.
    pub state: String,
    /// Unix seconds since the state began.
    pub since: i64,
    /// The SSH tunnel still holds a thread port.
    #[serde(default)]
    pub ports_busy: bool,
    /// Where Wrapt was before it moved (OV4g); no secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<String>,
    /// Unix seconds of the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_at: Option<i64>,
}

struct Shared {
    path: PathBuf,
    paths: Paths,
    /// Set once a `moved` answer was persisted: this service dials and serves no more.
    moved: AtomicBool,
    clock: wrapt_runner_pairing::server::Clock,
    file: Mutex<LinkFile>,
    busy: Mutex<[bool; 2]>,
    /// The live link of this pairing; the forwards read it.
    link: watch::Sender<Option<RunnerLink>>,
    /// Which link is the current one (so an older link's end does not mark a newer one down).
    generation: Mutex<u64>,
    accepted: AtomicBool,
    notes: mpsc::UnboundedSender<Note>,
    events: Option<mpsc::UnboundedSender<AgentEvent>>,
    /// The agent stream's handler (OV4g2) and the schedule it is re-opened on.
    home: Arc<HomeAgent>,
    agent_backoff: Backoff,
}

fn unix(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Shared {
    fn now(&self) -> i64 {
        unix((self.clock)())
    }

    fn emit(&self, event: AgentEvent) {
        if let Some(tx) = &self.events {
            let _ = tx.send(event);
        }
    }

    fn write(&self, file: &LinkFile) {
        if state::write_json(&self.path, file, 0o644).is_err() {
            tracing::warn!("the link status could not be written");
        }
    }

    fn set_state(&self, new: &str) {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if file.state != new {
            file.state = new.to_owned();
            file.since = self.now();
        }
        self.write(&file);
    }

    fn set_busy(&self, port: ThreadPort, busy: bool) {
        let any = {
            let mut flags = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
            flags[port as usize] = busy;
            flags.iter().any(|b| *b)
        };
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        file.ports_busy = any;
        self.write(&file);
    }

    fn has_link(&self) -> bool {
        self.link.borrow().is_some()
    }

    /// A link that passed the preface: it replaces the older one only now (D3).
    fn install(self: &Arc<Self>, link: RunnerLink, state: AcceptedState) {
        let generation = {
            let mut generation = self
                .generation
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *generation += 1;
            *generation
        };
        self.accepted.store(true, Ordering::SeqCst);
        if let Some(older) = self.link.send_replace(Some(link.clone())) {
            older.close();
        }
        self.set_state("connected");
        tracing::info!(?state, "the link to Wrapt is up");
        let _ = self.notes.send(Note::Accepted);
        self.emit(AgentEvent::LinkUp);
        // The agent stream (version 3): on any version 3 link, pending or confirmed. Wrapt
        // updates the pairing's state live on the link and refuses `/agent` (403) while it is
        // pending, so the loop below retries on the backoff until it opens. An older Wrapt
        // negotiates a lower version and never gets one.
        if link.version() >= 3 {
            tokio::spawn(agent_stream(
                link.clone(),
                self.home.clone(),
                self.agent_backoff.clone(),
            ));
        }
        let shared = self.clone();
        tokio::spawn(async move {
            link.closed().await;
            let current = {
                let current = shared
                    .generation
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *current == generation
            };
            if current {
                shared.link.send_replace(None);
                shared.set_state("waiting");
                tracing::info!("the link to Wrapt is down; threads keep running");
                shared.emit(AgentEvent::LinkDown);
            }
        });
    }

    /// A connection that did not become a link. Only the pairing's own answers and the pinned
    /// key matter; the state is left alone while a live link exists.
    fn failed(&self, error: &LinkError) {
        match error {
            LinkError::Refused(Refusal::PairingEnded { state }) => {
                let _ = self.notes.send(Note::Ended(*state));
                if !self.has_link() {
                    self.set_state("pairing_ended");
                }
            }
            LinkError::Refused(Refusal::PairingUnknown) => {
                let _ = self.notes.send(Note::Unknown);
                if !self.has_link() {
                    self.set_state("pairing_unknown");
                }
            }
            LinkError::Refused(Refusal::VersionUnsupported { update, .. }) => {
                if !self.has_link() {
                    self.set_state(match update {
                        UpdateSide::Runner => "refused_update_runner",
                        UpdateSide::Wrapt => "refused_update_wrapt",
                    });
                }
            }
            LinkError::KeyRefused => {
                if !self.has_link() {
                    self.set_state("refused_key");
                }
            }
            other => tracing::debug!(%other, "a link attempt did not succeed"),
        }
    }
}

impl Shared {
    /// A `moved` answer: persist the new configuration first, acknowledge only then, then tell
    /// the agent (it restarts this service for the new direction). A notice the runner may not
    /// follow, or one that cannot be persisted, changes nothing and sends no acknowledgement.
    /// True when the move was persisted.
    ///
    /// `install` is the grant of the machine's own install when the notice arrived on the
    /// loopback dial to that very install: its Wrapt has left, and the machine records that
    /// after the move is stored and before the acknowledgement (OV4g4 D1a). Any other
    /// connection passes `None` and marks nothing.
    async fn receive_moved<IO: tokio::io::AsyncWrite + Unpin>(
        &self,
        pending: MovedPending<IO>,
        install: Option<&str>,
    ) -> bool {
        let notice = pending.notice().clone();
        if !notice.origin_is_valid() {
            tracing::warn!("Wrapt named a new address a runner may not follow; ignoring it");
            return false;
        }
        let record = match moved::persist(&self.paths, &notice, self.now()) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(%error, "the new address could not be stored; not acknowledging");
                return false;
            }
        };
        if let Some(grant) = install {
            // A failed write is logged there; the record then stays and the acknowledgement
            // still goes out.
            self.home.note_left(grant);
        }
        if let Err(error) = pending.ack().await {
            tracing::debug!(%error, "the move was stored; its acknowledgement did not go out");
        }
        self.moved.store(true, Ordering::SeqCst);
        {
            let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
            file.moved_from = Some(record.from);
            file.moved_at = Some(record.at);
            self.write(&file);
        }
        tracing::info!("Wrapt moved; following it");
        let _ = self.notes.send(Note::Moved);
        true
    }
}

/// Where the link service takes its parameters from.
pub(super) struct LinkParams {
    pub paths: Paths,
    /// What a `moved` answer recorded before, shown by `runner status` and kept in `link.json`.
    pub moved: Option<MovedRecord>,
    pub runtime: PathBuf,
    pub pair_listen: SocketAddr,
    pub info: LinkInfo,
    pub wrapt_key: PeerKey,
    pub pairing_id: String,
    pub core_url: String,
    pub key: Arc<MachineKey>,
    pub clock: wrapt_runner_pairing::server::Clock,
    pub events: Option<mpsc::UnboundedSender<AgentEvent>>,
    pub backoff: Backoff,
    pub forward_retry: Duration,
    /// The home routes served on the agent stream and the spool driver (OV4g2).
    pub home: Arc<HomeAgent>,
}

/// The running link: its listener or dialer, the control forward and the shared state.
pub(super) struct LinkService {
    shared: Arc<Shared>,
    cancel: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    notes: mpsc::UnboundedReceiver<Note>,
    link_rx: watch::Receiver<Option<RunnerLink>>,
    forward_retry: Duration,
    /// `http://127.0.0.1:<port>`: the base of the control plane and of the `status` calls.
    pub control_url: String,
    /// When the service started (unix seconds): the grace period counts from here.
    pub started_at: i64,
}

impl LinkService {
    /// # Errors
    /// The pairing address cannot be bound (`wrapt_dials`), the control forward cannot be
    /// bound, or the machine key cannot make the link key.
    pub(super) async fn start(params: LinkParams) -> Result<Self, String> {
        let link_key = LinkKey::from_pkcs8_der(&params.key.to_pkcs8_der())
            .map_err(|_| "the machine key cannot be used for the link".to_owned())?;
        let (link_tx, link_rx) = watch::channel(None);
        let (notes_tx, notes) = mpsc::unbounded_channel();
        let now = unix((params.clock)());
        let shared = Arc::new(Shared {
            path: params.runtime.join("link.json"),
            paths: params.paths.clone(),
            moved: AtomicBool::new(false),
            clock: params.clock.clone(),
            file: Mutex::new(LinkFile {
                direction: params.info.direction,
                wrapt_fingerprint: params.wrapt_key.fingerprint(),
                state: "waiting".into(),
                since: now,
                ports_busy: false,
                moved_from: params.moved.as_ref().map(|m| m.from.clone()),
                moved_at: params.moved.as_ref().map(|m| m.at),
            }),
            busy: Mutex::new([false; 2]),
            link: link_tx,
            generation: Mutex::new(0),
            accepted: AtomicBool::new(false),
            notes: notes_tx,
            events: params.events.clone(),
            home: params.home.clone(),
            agent_backoff: params.backoff.clone(),
        });
        let cancel = CancellationToken::new();
        let mut tasks = Vec::new();
        let preface = Preface {
            versions: SUPPORTED_VERSIONS.to_vec(),
            agent: env!("CARGO_PKG_VERSION").to_owned(),
            pairing: params.pairing_id.clone(),
        };
        let control = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("could not bind the control forward: {e}"))?;
        let control_port = control
            .local_addr()
            .map_err(|e| format!("the control forward has no address: {e}"))?
            .port();
        tasks.push(tokio::spawn(forward_loop(
            control,
            StreamKind::Control,
            shared.link.subscribe(),
            cancel.clone(),
        )));
        tasks.push(tokio::spawn(params.home.clone().drive(cancel.clone())));
        let key = Arc::new(link_key);
        let listening = match params.info.direction {
            LinkDirection::WraptDials => {
                let config = server_config_pinned(&key, params.wrapt_key)
                    .map_err(|e| format!("the link's TLS could not be configured: {e}"))?;
                let listener = TcpListener::bind(params.pair_listen).await.map_err(|e| {
                    format!(
                        "could not listen for the link on {}: {e}",
                        params.pair_listen
                    )
                })?;
                let addr = listener.local_addr().ok();
                tasks.push(tokio::spawn(serve_dialed(
                    listener,
                    config,
                    preface,
                    shared.clone(),
                    cancel.clone(),
                )));
                addr
            }
            LinkDirection::RunnerDials => {
                let config = client_config(&key, params.wrapt_key)
                    .map_err(|e| format!("the link's TLS could not be configured: {e}"))?;
                let outer = if params.moved.as_ref().is_some_and(|m| m.local_certificate) {
                    UpgradeTls::AnyCertificate
                } else {
                    UpgradeTls::PublicChain
                };
                tasks.push(tokio::spawn(dial_loop(
                    params.core_url,
                    outer,
                    config,
                    preface,
                    params.backoff,
                    shared.clone(),
                    cancel.clone(),
                )));
                None
            }
        };
        shared.write(&shared.file.lock().unwrap_or_else(PoisonError::into_inner));
        shared.emit(AgentEvent::LinkStarted(listening));
        Ok(Self {
            shared,
            cancel,
            tasks,
            notes,
            link_rx,
            forward_retry: params.forward_retry,
            control_url: format!("http://127.0.0.1:{control_port}"),
            started_at: now,
        })
    }

    /// Whether a link was accepted for this pairing since the service started.
    pub(super) fn accepted(&self) -> bool {
        self.shared.accepted.load(Ordering::SeqCst)
    }

    /// The next thing the link told the pairing loop, when there is one now.
    pub(super) fn try_note(&mut self) -> Option<Note> {
        self.notes.try_recv().ok()
    }

    /// A watch on whether a link is live now (`Some` while one is).
    pub(super) fn live(&self) -> watch::Receiver<Option<RunnerLink>> {
        self.link_rx.clone()
    }

    /// Waits for the next note (never resolves once the service has ended).
    pub(super) async fn note(&mut self) -> Note {
        match self.notes.recv().await {
            Some(note) => note,
            None => std::future::pending().await,
        }
    }

    /// The thread forward `port` on `ip`: opens `/thread-core` or `/console` streams. When the
    /// port is taken (the SSH tunnel of ADR-0092 still up) it retries the bind and `runner status`
    /// says so. Returns the bound port, or `port` while it is busy.
    pub(super) async fn thread_forward(
        &mut self,
        which: ThreadPort,
        ip: IpAddr,
        port: u16,
        stop: &CancellationToken,
    ) -> u16 {
        let (kind, announce): (_, fn(SocketAddr) -> AgentEvent) = match which {
            ThreadPort::Core => (StreamKind::ThreadCore, AgentEvent::CoreForward),
            ThreadPort::Console => (StreamKind::Console, AgentEvent::ConsoleForward),
        };
        let shared = self.shared.clone();
        let link_rx = self.link_rx.clone();
        match TcpListener::bind((ip, port)).await {
            Ok(listener) => {
                let bound = listener.local_addr().ok();
                if let Some(addr) = bound {
                    shared.emit(announce(addr));
                }
                self.tasks.push(tokio::spawn(forward_loop(
                    listener,
                    kind,
                    link_rx,
                    stop.clone(),
                )));
                bound.map_or(port, |a| a.port())
            }
            Err(error) => {
                tracing::warn!(%error, "a thread port is in use; retrying");
                shared.set_busy(which, true);
                let retry = self.forward_retry;
                let stop = stop.clone();
                self.tasks.push(tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            () = stop.cancelled() => return,
                            () = tokio::time::sleep(retry) => {}
                        }
                        if let Ok(listener) = TcpListener::bind((ip, port)).await {
                            if let Ok(addr) = listener.local_addr() {
                                shared.emit(announce(addr));
                            }
                            shared.set_busy(which, false);
                            tracing::info!("the thread port is free; forwarding");
                            forward_loop(listener, kind, link_rx, stop).await;
                            return;
                        }
                    }
                }));
                port
            }
        }
    }

    /// Stops the listener or dialer and the forwards, closes the link and removes the status
    /// file.
    pub(super) async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(link) = self.shared.link.send_replace(None) {
            link.close();
        }
        for task in self.tasks.drain(..) {
            task.abort();
            let _ = task.await;
        }
        let _ = state::remove(&self.shared.path);
    }
}

/// `wrapt_dials`: serves the link on the pairing address, one TLS handshake and preface per
/// connection. Only Wrapt's pinned key gets through.
async fn serve_dialed(
    listener: TcpListener,
    config: Arc<rustls::ServerConfig>,
    preface: Preface,
    shared: Arc<Shared>,
    cancel: CancellationToken,
) {
    let permits = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    loop {
        let (tcp, _) = tokio::select! {
            () = cancel.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        if shared.moved.load(Ordering::SeqCst) {
            return;
        }
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            continue;
        };
        let (config, preface, shared) = (config.clone(), preface.clone(), shared.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let outcome = async {
                let (tls, _peer) = accept_tls(tcp, config).await?;
                runner_start_or_moved(tls, &preface).await
            }
            .await;
            match outcome {
                Ok(RunnerStarted::Linked(link, _version, state)) => shared.install(link, state),
                Ok(RunnerStarted::Moved(pending)) => {
                    shared.receive_moved(pending, None).await;
                }
                Err(error) => shared.failed(&error),
            }
        });
    }
}

/// `runner_dials`: dials the upgrade route, runs the pinned TLS and the preface, and redials
/// on the link crate's backoff.
async fn dial_loop(
    core_url: String,
    outer: UpgradeTls,
    config: Arc<rustls::ClientConfig>,
    preface: Preface,
    mut backoff: Backoff,
    shared: Arc<Shared>,
    cancel: CancellationToken,
) {
    loop {
        let started = tokio::time::Instant::now();
        let install = shared.home.loopback_install(&core_url);
        let attempt = async {
            let via = install.as_ref().map(|(addr, _)| *addr);
            // The loopback dial reaches this machine's own stack: whoever answers on the
            // loopback address, the inner pinned mutual TLS is what authenticates Wrapt, so
            // the outer certificate is not judged (a home network's own authority signs it,
            // and a move over the link never says so in its notice).
            let outer = if via.is_some() {
                UpgradeTls::AnyCertificate
            } else {
                outer
            };
            let upgraded = upgrade_dial_via(&core_url, outer, via).await?;
            let tls = tls_connect(upgraded, config.clone(), HANDSHAKE_TIMEOUT).await?;
            runner_start_or_moved(tls, &preface).await
        };
        let outcome = tokio::select! {
            () = cancel.cancelled() => return,
            outcome = attempt => outcome,
        };
        match outcome {
            Ok(RunnerStarted::Linked(link, _version, state)) => {
                shared.install(link.clone(), state);
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = link.closed() => {}
                }
                backoff.after_link(started.elapsed());
            }
            Ok(RunnerStarted::Moved(pending)) => {
                let grant = install.as_ref().map(|(_, grant)| grant.as_str());
                if shared.receive_moved(pending, grant).await {
                    return;
                }
            }
            Err(error) => shared.failed(&error),
        }
        let delay = backoff.next_delay(&mut rand::thread_rng());
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

/// One local forward: every accepted connection becomes a stream of `kind` on the live link.
/// While there is no link, a new connection is closed at once (the thread's client retries, as
/// it does with the SSH tunnel). Returns when `stop` is cancelled.
async fn forward_loop(
    listener: TcpListener,
    kind: StreamKind,
    link: watch::Receiver<Option<RunnerLink>>,
    stop: CancellationToken,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = tokio::task::JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let (client, _) = tokio::select! {
            () = stop.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let Some(current) = link.borrow().clone() else {
            drop(client);
            continue;
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            continue;
        };
        connections.spawn(async move {
            let _permit = permit;
            carry(client, &current, kind).await;
        });
    }
    connections.abort_all();
}

async fn carry(mut client: TcpStream, link: &RunnerLink, kind: StreamKind) {
    let opened = tokio::time::timeout(OPEN_TIMEOUT, link.open(kind)).await;
    let Ok(Ok(mut stream)) = opened else {
        // The stream was refused or the link is gone: the client sees a closed connection.
        return;
    };
    let _ = tokio::io::copy_bidirectional(&mut client, &mut stream).await;
}

/// The agent stream of one link (OV4g2 D1): the runner opens `/agent` and is its HTTP/2 server;
/// whenever Wrapt ends it while the link lives, it opens it again on the link's backoff.
async fn agent_stream(link: RunnerLink, home: Arc<HomeAgent>, mut backoff: Backoff) {
    loop {
        let started = tokio::time::Instant::now();
        match tokio::time::timeout(OPEN_TIMEOUT, link.open(StreamKind::Agent)).await {
            Ok(Ok(stream)) => {
                if let Err(error) = serve_agent(stream, home.clone()).await {
                    tracing::debug!(%error, "the agent stream failed");
                }
                backoff.after_link(started.elapsed());
            }
            Ok(Err(OpenError::Closed | OpenError::VersionTooOld)) => return,
            Ok(Err(error)) => tracing::debug!(%error, "Wrapt did not open the agent stream"),
            Err(_) => tracing::debug!("opening the agent stream timed out"),
        }
        if link.is_closed() {
            return;
        }
        let delay = backoff.next_delay(&mut rand::thread_rng());
        tokio::select! {
            () = link.closed() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}
