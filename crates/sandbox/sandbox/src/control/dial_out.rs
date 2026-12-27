//! Dial-out guest transport (ADR-0117 section 1, OS4c): the guest connects out to a relay
//! listener on the control plane over mTLS and the control plane matches the connection to its
//! machine by certificate identity. The registry parks one attach per `(sandbox, thread,
//! machine)`; [`DialOutLink`] hands it to the worker as a [`GuestSession`].

use crate::{
    GuestLink, GuestSession,
    control::ControlClock,
    provider::{Machine, SandboxError},
};
use futures_util::StreamExt;
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc},
    task::JoinSet,
    time::{Instant, timeout_at},
};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::{
    Request, Response, Status, Streaming,
    transport::{Certificate, Identity, Server, ServerTlsConfig},
};
use wrapt_tunnel_api::{
    TunnelCa, TunnelIdentity, identity_from_cert_der,
    proto::{
        Chunk,
        guest_relay_server::{GuestRelay, GuestRelayServer},
    },
    relay::{ChunkWriter, data_stream},
};

const CHANNEL_CAPACITY: usize = 16;

/// Why an attach is refused. Mapped to tonic status codes for the guest.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RelayRefusal {
    /// The certificate identity fails its grammar.
    #[error("malformed guest identity")]
    InvalidIdentity,
    /// The registry holds its maximum number of parked attaches.
    #[error("relay registry is full")]
    Full,
}

impl From<RelayRefusal> for Status {
    fn from(refusal: RelayRefusal) -> Self {
        match refusal {
            RelayRefusal::InvalidIdentity => Status::permission_denied("malformed guest identity"),
            RelayRefusal::Full => Status::resource_exhausted("relay registry is full"),
        }
    }
}

/// The control plane's end of one attach.
struct ControlEnd {
    from_guest: mpsc::Receiver<Chunk>,
    to_guest: mpsc::Sender<Chunk>,
}

struct Parked {
    id: u64,
    end: ControlEnd,
}

struct State {
    parked: HashMap<TunnelIdentity, Parked>,
    capacity: usize,
}

struct Inner {
    state: Mutex<State>,
    arrived: Notify,
    next: AtomicU64,
}

/// Parked guest attaches, at most one per identity, with a global cap.
#[derive(Clone)]
pub struct RelayRegistry {
    inner: Arc<Inner>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl RelayRegistry {
    /// An empty registry that parks at most `capacity` attaches.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    parked: HashMap::new(),
                    capacity,
                }),
                arrived: Notify::new(),
                next: AtomicU64::new(1),
            }),
        }
    }

    /// Attached guests waiting for the control plane to open them.
    #[must_use]
    pub fn parked(&self) -> usize {
        lock(&self.inner.state).parked.len()
    }

    /// Parks an attach for `identity`, replacing (and closing) an older one for the same key.
    ///
    /// # Errors
    /// [`RelayRefusal::InvalidIdentity`] for a malformed identity, [`RelayRefusal::Full`] when
    /// the cap is reached.
    pub fn attach(&self, identity: TunnelIdentity) -> Result<GuestEnd, RelayRefusal> {
        identity
            .validate()
            .map_err(|_| RelayRefusal::InvalidIdentity)?;
        let (to_guest_tx, to_guest) = mpsc::channel(CHANNEL_CAPACITY);
        let (from_guest, from_guest_rx) = mpsc::channel(CHANNEL_CAPACITY);
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut state = lock(&self.inner.state);
            if !state.parked.contains_key(&identity) && state.parked.len() >= state.capacity {
                return Err(RelayRefusal::Full);
            }
            // Replacing drops the old control end, which closes the old guest's stream.
            state.parked.insert(
                identity.clone(),
                Parked {
                    id,
                    end: ControlEnd {
                        from_guest: from_guest_rx,
                        to_guest: to_guest_tx,
                    },
                },
            );
        }
        self.inner.arrived.notify_waiters();
        Ok(GuestEnd {
            to_guest,
            from_guest,
            guard: AttachGuard(Arc::new(GuardInner {
                registry: self.clone(),
                identity,
                id,
            })),
        })
    }

    fn release(&self, identity: &TunnelIdentity, id: u64) {
        let mut state = lock(&self.inner.state);
        if state.parked.get(identity).is_some_and(|p| p.id == id) {
            state.parked.remove(identity);
        }
    }

    fn take(&self, identity: &TunnelIdentity) -> Option<ControlEnd> {
        lock(&self.inner.state)
            .parked
            .remove(identity)
            .map(|parked| parked.end)
    }

    /// Waits until `deadline` for an attach with exactly this identity.
    async fn wait_for(
        &self,
        identity: &TunnelIdentity,
        deadline: Instant,
    ) -> Result<ControlEnd, SandboxError> {
        loop {
            let notified = self.inner.arrived.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(end) = self.take(identity) {
                return Ok(end);
            }
            if timeout_at(deadline, notified).await.is_err() {
                return Err(SandboxError::Timeout(
                    "no dial-out guest attached for this machine".into(),
                ));
            }
        }
    }
}

struct GuardInner {
    registry: RelayRegistry,
    identity: TunnelIdentity,
    id: u64,
}

impl Drop for GuardInner {
    fn drop(&mut self) {
        self.registry.release(&self.identity, self.id);
    }
}

/// Removes the attach from the registry, but only while it is still this attachment. Dropping
/// the last clone releases it too.
#[derive(Clone)]
pub struct AttachGuard(Arc<GuardInner>);

impl AttachGuard {
    /// Removes this attachment now if it is still parked; an old connection's cleanup never
    /// removes its replacement.
    pub fn release(&self) {
        self.0.registry.release(&self.0.identity, self.0.id);
    }
}

/// The guest's end of one attach: chunks from the control plane, chunks to it.
pub struct GuestEnd {
    /// Chunks the control plane sends to the guest; `None` when it closes the session or the
    /// attach is replaced.
    pub to_guest: mpsc::Receiver<Chunk>,
    /// Chunks the guest sends to the control plane.
    pub from_guest: mpsc::Sender<Chunk>,
    /// Frees the registry slot when dropped or released.
    pub guard: AttachGuard,
}

/// What a dial-out guest dials: the relay address and the DNS name its certificate carries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayEndpoint {
    /// `host:port` the guest connects to.
    pub addr: String,
    /// The server name the guest verifies (the listener's `dns`).
    pub server_name: String,
}

impl RelayEndpoint {
    /// The `relay.json` the guest reads on every dial.
    #[must_use]
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::json!({
            "relay_addr": self.addr,
            "relay_server_name": self.server_name,
        })
        .to_string()
        .into_bytes()
    }
}

/// The dial-out side of a control plane: the link that waits for guests, and where they dial.
#[derive(Clone)]
pub struct DialOut {
    /// Opens a machine's relay once its guest has dialled in.
    pub link: Arc<dyn GuestLink>,
    /// Delivered to each dial-out machine as `relay.json`.
    pub endpoint: RelayEndpoint,
}

/// A [`GuestLink`] that waits for the machine's guest to dial in.
pub struct DialOutLink {
    registry: RelayRegistry,
    wait: Duration,
}

impl DialOutLink {
    /// Each `open` waits up to `wait` for the guest.
    #[must_use]
    pub fn new(registry: RelayRegistry, wait: Duration) -> Self {
        Self { registry, wait }
    }
}

#[async_trait::async_trait]
impl GuestLink for DialOutLink {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        let thread = machine.launch.thread.as_ref().ok_or_else(|| {
            SandboxError::InvalidRequest("dial-out identity requires a thread key".into())
        })?;
        let identity = TunnelIdentity::new(
            machine.sandbox.to_string(),
            thread.to_string(),
            machine.id.to_string(),
        )
        .map_err(|_| SandboxError::InvalidRequest("invalid dial-out identity".into()))?;
        let end = self
            .registry
            .wait_for(&identity, Instant::now() + self.wait)
            .await?;
        let reader = ReceiverStream::new(end.from_guest).map(Ok::<_, Status>);
        Ok(GuestSession::from_streams(
            data_stream(reader),
            ChunkWriter::new(end.to_guest),
        ))
    }
}

/// Listener tunables.
#[derive(Clone, Debug)]
pub struct RelayListenerConfig {
    /// DNS name in the server certificate; what guests verify (`relay_server_name`).
    pub dns: String,
    /// Life of each server certificate.
    pub server_cert_validity: Duration,
    /// A new TLS generation (with a fresh server certificate) starts this often.
    pub server_cert_renew_after: Duration,
}

impl RelayListenerConfig {
    /// Defaults matching the tunnel's certificate timings.
    #[must_use]
    pub fn new(dns: impl Into<String>) -> Self {
        Self {
            dns: dns.into(),
            server_cert_validity: wrapt_tunnel_api::timing::TUNNEL_CERT_VALIDITY,
            server_cert_renew_after: wrapt_tunnel_api::timing::TUNNEL_CERT_RENEW_AFTER,
        }
    }
}

struct RelayService {
    registry: RelayRegistry,
    stop: CancellationToken,
}

/// The identity of the verified peer certificate; never read from a message.
fn peer<T>(request: &Request<T>) -> Result<TunnelIdentity, Status> {
    let certificate = request
        .peer_certs()
        .and_then(|certificates| certificates.first().cloned())
        .ok_or_else(|| Status::unauthenticated("client certificate required"))?;
    identity_from_cert_der(certificate.as_ref())
        .map_err(|_| Status::permission_denied("malformed guest identity"))
}

#[tonic::async_trait]
impl GuestRelay for RelayService {
    type AttachStream = ReceiverStream<Result<Chunk, Status>>;

    async fn attach(
        &self,
        request: Request<Streaming<Chunk>>,
    ) -> Result<Response<Self::AttachStream>, Status> {
        let identity = peer(&request)?;
        let GuestEnd {
            mut to_guest,
            from_guest,
            guard,
        } = self.registry.attach(identity)?;
        let mut inbound = request.into_inner();
        let (outgoing, response) = mpsc::channel(CHANNEL_CAPACITY);
        let inbound_guard = guard.clone();
        let stop = self.stop.clone();
        // One cancellation per attachment: either pump ending, or the guest's response stream
        // closing, ends both, so a blocked send or an idle wait never outlives the guest.
        let gone = CancellationToken::new();
        let inbound_gone = gone.clone();
        tokio::spawn(async move {
            loop {
                let chunk = tokio::select! {
                    () = stop.cancelled() => break,
                    () = inbound_gone.cancelled() => break,
                    chunk = inbound.message() => chunk,
                };
                let Ok(Some(chunk)) = chunk else { break };
                let sent = tokio::select! {
                    () = stop.cancelled() => break,
                    () = inbound_gone.cancelled() => break,
                    sent = from_guest.send(chunk) => sent,
                };
                if sent.is_err() {
                    break;
                }
            }
            // The guest is gone: free the slot and close the control plane's reader.
            inbound_gone.cancel();
            inbound_guard.release();
            drop(from_guest);
        });
        let outbound_stop = self.stop.clone();
        tokio::spawn(async move {
            loop {
                let chunk = tokio::select! {
                    () = outbound_stop.cancelled() => break,
                    () = gone.cancelled() => break,
                    () = outgoing.closed() => break,
                    chunk = to_guest.recv() => chunk,
                };
                let Some(chunk) = chunk else { break };
                let sent = tokio::select! {
                    () = outbound_stop.cancelled() => break,
                    () = gone.cancelled() => break,
                    sent = outgoing.send(Ok(chunk)) => sent,
                };
                if sent.is_err() {
                    break;
                }
            }
            gone.cancel();
            guard.release();
        });
        Ok(Response::new(ReceiverStream::new(response)))
    }
}

fn server(
    ca: &TunnelCa,
    config: &RelayListenerConfig,
    clock: &ControlClock,
) -> Result<Server, String> {
    let identity = ca
        .issue_server(&config.dns, clock.now(), config.server_cert_validity)
        .map_err(|_| "cannot issue relay server certificate".to_string())?;
    Server::builder()
        .tls_config(
            ServerTlsConfig::new()
                .identity(Identity::from_pem(identity.cert_pem, identity.key_pem))
                .client_ca_root(Certificate::from_pem(ca.cert_pem()))
                .client_auth_optional(false),
        )
        .map_err(|_| "cannot configure relay TLS".to_string())
}

fn generation(
    generations: &mut JoinSet<()>,
    mut server: Server,
    registry: RelayRegistry,
    stop: CancellationToken,
) -> mpsc::Sender<io::Result<tokio::net::TcpStream>> {
    let (tx, rx) = mpsc::channel(128);
    generations.spawn(async move {
        let service = GuestRelayServer::new(RelayService {
            registry,
            stop: stop.clone(),
        });
        if server
            .add_service(service)
            .serve_with_incoming_shutdown(ReceiverStream::new(rx), stop.cancelled_owned())
            .await
            .is_err()
        {
            tracing::error!("relay server generation failed");
        }
    });
    tx
}

/// Serves `GuestRelay` on `listener` until `stop`: mTLS with a server certificate from the
/// tunnel CA, renewed per generation, and a client certificate required and verified against
/// the same CA.
///
/// # Errors
/// The initial TLS configuration cannot be built, or the accept loop fails.
pub async fn serve(
    listener: TcpListener,
    ca: Arc<TunnelCa>,
    registry: RelayRegistry,
    config: RelayListenerConfig,
    clock: ControlClock,
    stop: CancellationToken,
) -> Result<(), String> {
    let mut generations = JoinSet::new();
    let mut incoming = generation(
        &mut generations,
        server(&ca, &config, &clock)?,
        registry.clone(),
        stop.clone(),
    );
    let mut renewal = Instant::now() + config.server_cert_renew_after;
    let mut outcome = Ok(());
    loop {
        tokio::select! { biased;
            () = stop.cancelled() => break,
            () = tokio::time::sleep_until(renewal) => {
                match server(&ca, &config, &clock) {
                    Ok(next) => {
                        // Dropping the old incoming channel starts tonic's graceful shutdown of
                        // the old generation: its live attaches keep running.
                        incoming = generation(&mut generations, next, registry.clone(), stop.clone());
                        renewal = Instant::now() + config.server_cert_renew_after;
                    }
                    Err(error) => {
                        tracing::error!(%error, "cannot renew relay server identity");
                        renewal = Instant::now() + config.server_cert_renew_after.min(Duration::from_secs(1));
                    }
                }
            }
            Some(result) = generations.join_next() => {
                if result.is_err() {
                    tracing::error!("relay server generation failed");
                }
            }
            result = async {
                let permit = incoming.reserve().await.map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
                let (socket, _) = listener.accept().await?;
                permit.send(Ok(socket));
                Ok::<_, io::Error>(())
            } => {
                if result.is_err() {
                    tracing::error!("relay listener failed");
                    outcome = Err("relay listener failed".to_string());
                    break;
                }
            }
        }
    }
    drop(incoming);
    while generations.join_next().await.is_some() {}
    outcome
}
