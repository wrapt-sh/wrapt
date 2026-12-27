//! The link (D2, D3): the runner is the HTTP/2 client and Wrapt the HTTP/2 server over any IO
//! that has already finished TLS; one link per pairing, replaced only after validation.

use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use h2::{Reason, client::SendRequest, server::SendResponse};
use tokio::{
    io::{AsyncWriteExt, copy_bidirectional},
    sync::watch,
    time::timeout,
};

use crate::{
    KEEPALIVE_INTERVAL, KEEPALIVE_MISSES, MAX_STREAMS,
    error::LinkError,
    key::PeerKey,
    preface::{AcceptedState, EndedState, Preface, PrefaceAnswer, Refusal, negotiate, read_line},
    streams::{LinkIo, LinkStream, OpenError, StreamKind, StreamPolicy},
};

/// How long Wrapt waits for a target to connect before answering `503`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a closing link waits for its frames to flush.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
const AUTHORITY: &str = "wrapt-link.invalid";

/// The accepting side's verdict on the pairing the preface names (D2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingCheck {
    /// The pairing exists with the proven key and direction and is pending.
    Pending,
    /// The same, confirmed.
    Confirmed,
    /// The pairing ended.
    Ended(EndedState),
    /// No pairing with that id, key and direction.
    Unknown,
}

/// Both ends signal "closed" through one watch channel.
#[derive(Debug, Clone)]
pub(crate) struct Closer {
    tx: Arc<watch::Sender<bool>>,
}

impl Closer {
    pub(crate) fn new() -> Self {
        Self {
            tx: Arc::new(watch::channel(false).0),
        }
    }

    pub(crate) fn close(&self) {
        self.tx.send_replace(true);
    }

    pub(crate) fn is_closed(&self) -> bool {
        *self.tx.borrow()
    }

    pub(crate) async fn closed(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|closed| *closed).await;
    }
}

/// PINGs the peer; a link that misses [`KEEPALIVE_MISSES`] in a row is closed.
async fn keepalive(mut pings: h2::PingPong, closer: Closer) {
    let mut missed = 0;
    loop {
        tokio::select! {
            () = tokio::time::sleep(KEEPALIVE_INTERVAL) => {}
            () = closer.closed() => return,
        }
        match timeout(KEEPALIVE_INTERVAL, pings.ping(h2::Ping::opaque())).await {
            Ok(Ok(_)) => missed = 0,
            _ => {
                missed += 1;
                if missed >= KEEPALIVE_MISSES {
                    closer.close();
                    return;
                }
            }
        }
    }
}

// ------------------------------------------------------------------ runner side

/// The runner's end of a link: a cloneable handle that opens streams.
#[derive(Clone)]
pub struct RunnerLink {
    send: SendRequest<Bytes>,
    closer: Closer,
    version: u16,
}

impl std::fmt::Debug for RunnerLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerLink")
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl RunnerLink {
    /// The negotiated link version.
    #[must_use]
    pub fn version(&self) -> u16 {
        self.version
    }

    /// Opens a stream of `kind`. [`StreamKind::Agent`] needs a version 3 link.
    ///
    /// # Errors
    /// [`OpenError::VersionTooOld`] (nothing is sent), [`OpenError::Forbidden`] (`403`), [`OpenError::Unavailable`] (`503`) or
    /// [`OpenError::Closed`] when the link is gone.
    pub async fn open(&self, kind: StreamKind) -> Result<LinkStream, OpenError> {
        if kind == StreamKind::Agent && self.version < 3 {
            return Err(OpenError::VersionTooOld);
        }
        if self.is_closed() {
            return Err(OpenError::Closed);
        }
        let mut send = self
            .send
            .clone()
            .ready()
            .await
            .map_err(|_| OpenError::Closed)?;
        let request = http::Request::post(format!("https://{AUTHORITY}{}", kind.path()))
            .body(())
            .map_err(|_| OpenError::Closed)?;
        let (response, body) = send
            .send_request(request, false)
            .map_err(|_| OpenError::Closed)?;
        let response = response.await.map_err(|_| OpenError::Closed)?;
        match response.status().as_u16() {
            200 => Ok(LinkStream::new(response.into_body(), body)),
            403 => Err(OpenError::Forbidden),
            503 => Err(OpenError::Unavailable),
            other => Err(OpenError::Unexpected(other)),
        }
    }

    /// Whether the link is gone.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closer.is_closed()
    }

    /// Resolves when the link is gone (dropped by the peer, a missed keep-alive, or closed here).
    pub async fn closed(&self) {
        self.closer.closed().await;
    }

    /// Closes the link; open streams end.
    pub fn close(&self) {
        self.closer.close();
    }
}

/// Writes the preface, reads the answer and, when accepted, starts the HTTP/2 client over `io`
/// (which has already finished TLS). A `moved` answer is an error here
/// ([`LinkError::Moved`]); a runner that acts on it uses
/// [`runner_start_or_moved`](crate::moved::runner_start_or_moved).
///
/// # Errors
/// [`LinkError::Refused`] with Wrapt's refusal, [`LinkError::KeyRefused`] when Wrapt refused our
/// key, or a transport error.
pub async fn runner_start<IO>(
    io: IO,
    preface: &Preface,
) -> Result<(RunnerLink, u16, AcceptedState), LinkError>
where
    IO: LinkIo + 'static,
{
    match crate::moved::runner_start_or_moved(io, preface).await? {
        crate::moved::RunnerStarted::Linked(link, version, state) => Ok((link, version, state)),
        crate::moved::RunnerStarted::Moved(pending) => {
            Err(LinkError::Moved(pending.notice().clone()))
        }
    }
}

/// Writes the preface and reads the answer line.
pub(crate) async fn runner_preface<IO>(
    io: &mut IO,
    preface: &Preface,
) -> Result<PrefaceAnswer, LinkError>
where
    IO: LinkIo + 'static,
{
    let line = preface.to_line()?;
    timeout(crate::preface::PREFACE_TIMEOUT, async {
        io.write_all(&line).await?;
        io.flush().await
    })
    .await
    .map_err(|_| LinkError::Timeout)?
    .map_err(LinkError::from_io)?;
    let answer = read_line(io).await?;
    serde_json::from_slice(&answer).map_err(|e| LinkError::BadPreface(e.to_string()))
}

/// Starts the HTTP/2 client of an accepted link.
pub(crate) async fn runner_h2<IO>(
    io: IO,
    version: u16,
    state: AcceptedState,
) -> Result<(RunnerLink, u16, AcceptedState), LinkError>
where
    IO: LinkIo + 'static,
{
    let (send, mut connection) = h2::client::Builder::new()
        .handshake::<_, Bytes>(io)
        .await
        .map_err(|e| LinkError::Protocol(e.to_string()))?;
    let closer = Closer::new();
    if let Some(pings) = connection.ping_pong() {
        tokio::spawn(keepalive(pings, closer.clone()));
    }
    let driver = closer.clone();
    tokio::spawn(async move {
        tokio::select! {
            result = &mut connection => {
                if let Err(error) = result {
                    tracing::debug!(%error, "the link's connection ended");
                }
            }
            () = driver.closed() => {}
        }
        driver.close();
    });
    Ok((
        RunnerLink {
            send,
            closer,
            version,
        },
        version,
        state,
    ))
}

// ------------------------------------------------------------------ Wrapt side

struct WraptInner {
    closer: Closer,
    version: u16,
    state: AcceptedState,
    preface: Preface,
}

/// Wrapt's end of a link; cloneable, and closable from outside.
#[derive(Clone)]
pub struct WraptLink {
    inner: Arc<WraptInner>,
}

impl std::fmt::Debug for WraptLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WraptLink")
            .field("pairing", &self.inner.preface.pairing)
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl WraptLink {
    /// The negotiated version.
    #[must_use]
    pub fn version(&self) -> u16 {
        self.inner.version
    }

    /// The pairing's state when the link was accepted.
    #[must_use]
    pub fn state(&self) -> AcceptedState {
        self.inner.state
    }

    /// The runner's preface.
    #[must_use]
    pub fn preface(&self) -> &Preface {
        &self.inner.preface
    }

    /// Closes the link at once: new streams are refused and open ones end.
    pub fn close(&self) {
        self.inner.closer.close();
    }

    /// Whether the link is gone.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.inner.closer.is_closed()
    }

    /// Resolves when the link is gone.
    pub async fn closed(&self) {
        self.inner.closer.closed().await;
    }
}

async fn respond_status(mut respond: SendResponse<Bytes>, status: u16) {
    if let Ok(response) = http::Response::builder().status(status).body(()) {
        let _ = respond.send_response(response, true);
    }
}

async fn serve_stream(
    request: http::Request<h2::RecvStream>,
    mut respond: SendResponse<Bytes>,
    policy: Arc<dyn StreamPolicy>,
    closer: Closer,
) {
    let kind = if request.method() == http::Method::POST {
        StreamKind::from_path(request.uri().path())
    } else {
        None
    };
    let Some(kind) = kind else {
        respond_status(respond, 404).await;
        return;
    };
    if !policy.allow(kind) {
        respond_status(respond, 403).await;
        return;
    }
    let Ok(Ok(mut target)) = timeout(CONNECT_TIMEOUT, policy.connect(kind)).await else {
        respond_status(respond, 503).await;
        return;
    };
    let Ok(response) = http::Response::builder().status(200).body(()) else {
        return;
    };
    let Ok(send) = respond.send_response(response, false) else {
        return;
    };
    let mut stream = LinkStream::new(request.into_body(), send);
    tokio::select! {
        result = copy_bidirectional(&mut stream, &mut target) => {
            if let Err(error) = result {
                tracing::debug!(%error, kind = ?kind, "a link stream ended with an error");
            }
        }
        () = closer.closed() => {}
    }
}

async fn serve_wrapt_side<IO>(io: IO, policy: Arc<dyn StreamPolicy>, closer: Closer)
where
    IO: LinkIo + 'static,
{
    let handshake = h2::server::Builder::new()
        .max_concurrent_streams(MAX_STREAMS)
        .handshake::<_, Bytes>(io);
    let Ok(mut connection) = handshake.await else {
        closer.close();
        return;
    };
    if let Some(pings) = connection.ping_pong() {
        tokio::spawn(keepalive(pings, closer.clone()));
    }
    loop {
        tokio::select! {
            next = connection.accept() => match next {
                Some(Ok((request, respond))) => {
                    tokio::spawn(serve_stream(request, respond, policy.clone(), closer.clone()));
                }
                _ => break,
            },
            () = closer.closed() => {
                connection.abrupt_shutdown(Reason::NO_ERROR);
                let _ = timeout(CLOSE_GRACE, async { while connection.accept().await.is_some() {} }).await;
                break;
            }
        }
    }
    closer.close();
}

/// Reads the preface, asks `check` about the pairing it names, negotiates the version, writes
/// the answer and, when accepted, starts the HTTP/2 server over `io` (which has already
/// finished TLS and proved `peer`). Every refusal is answered and the IO closed; a malformed or
/// oversize preface closes it with no answer.
///
/// # Errors
/// [`LinkError::Refused`] with what was sent (only when the refusal was written and flushed;
/// a failed or timed-out write is that transport or timeout error instead), [`LinkError::BadPreface`],
/// [`LinkError::PrefaceTooLarge`] or a transport error.
pub async fn wrapt_start<IO, C, Fut>(
    mut io: IO,
    peer: PeerKey,
    supported: &[u16],
    check: C,
    policy: Arc<dyn StreamPolicy>,
) -> Result<WraptLink, LinkError>
where
    IO: LinkIo + 'static,
    C: FnOnce(Preface, PeerKey) -> Fut,
    Fut: Future<Output = PairingCheck> + Send,
{
    let line = match read_line(&mut io).await {
        Ok(line) => line,
        Err(error) => {
            let _ = io.shutdown().await;
            return Err(error);
        }
    };
    let preface: Preface = match serde_json::from_slice(&line) {
        Ok(preface) => preface,
        Err(error) => {
            let _ = io.shutdown().await;
            return Err(LinkError::BadPreface(error.to_string()));
        }
    };
    let verdict = check(preface.clone(), peer).await;
    let answer = match verdict {
        PairingCheck::Unknown => PrefaceAnswer::Refused(Refusal::PairingUnknown),
        PairingCheck::Ended(state) => PrefaceAnswer::Refused(Refusal::PairingEnded { state }),
        PairingCheck::Pending | PairingCheck::Confirmed => {
            let state = if verdict == PairingCheck::Pending {
                AcceptedState::Pending
            } else {
                AcceptedState::Confirmed
            };
            match negotiate(&preface.versions, supported) {
                Ok(version) => PrefaceAnswer::Accepted { version, state },
                Err(update) => PrefaceAnswer::Refused(Refusal::VersionUnsupported {
                    supported: supported.to_vec(),
                    update,
                }),
            }
        }
    };
    let written = async {
        io.write_all(&answer.to_line()?)
            .await
            .map_err(LinkError::from_io)?;
        io.flush().await.map_err(LinkError::from_io)
    };
    let written = timeout(crate::preface::PREFACE_TIMEOUT, written)
        .await
        .map_err(|_| LinkError::Timeout)
        .and_then(|result| result);
    let (version, state) = match answer {
        PrefaceAnswer::Refused(refusal) => {
            let _ = io.shutdown().await;
            // Only a refusal the runner was sent counts as delivered; a failed or timed-out
            // write is a transport error so the caller keeps the delivery eligible.
            written?;
            return Err(LinkError::Refused(refusal));
        }
        PrefaceAnswer::Accepted { version, state } => (version, state),
        // `wrapt_start` never builds a `moved` answer; `moved::wrapt_answer_moved` does.
        PrefaceAnswer::Moved(_) => return Err(LinkError::Closed),
    };
    written?;
    let closer = Closer::new();
    tokio::spawn(serve_wrapt_side(io, policy, closer.clone()));
    Ok(WraptLink {
        inner: Arc::new(WraptInner {
            closer,
            version,
            state,
            preface,
        }),
    })
}

// ------------------------------------------------------------------ one link per pairing

/// The live link of each pairing. A link is installed only after its TLS handshake and preface
/// validated, so a connection that fails validation never touches the live one (D3, M2).
pub struct LinkSlots<K> {
    links: Mutex<HashMap<K, WraptLink>>,
}

impl<K> Default for LinkSlots<K> {
    fn default() -> Self {
        Self {
            links: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Hash + Eq + Clone> LinkSlots<K> {
    /// An empty set of slots.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<K, WraptLink>> {
        self.links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Installs a validated `link` for `key`, closing and returning the older one.
    pub fn install(&self, key: K, link: WraptLink) -> Option<WraptLink> {
        let old = self.lock().insert(key, link);
        if let Some(old) = &old {
            old.close();
        }
        old
    }

    /// The live link of `key`; a closed one is forgotten.
    #[must_use]
    pub fn get(&self, key: &K) -> Option<WraptLink> {
        let mut links = self.lock();
        match links.get(key) {
            Some(link) if link.is_closed() => {
                links.remove(key);
                None
            }
            other => other.cloned(),
        }
    }

    /// Closes and forgets the link of `key` (its pairing ended).
    pub fn end(&self, key: &K) -> Option<WraptLink> {
        let old = self.lock().remove(key);
        if let Some(old) = &old {
            old.close();
        }
        old
    }

    /// Closes and forgets every link.
    pub fn close_all(&self) {
        for (_, link) in self.lock().drain() {
            link.close();
        }
    }

    /// The keys with a live link.
    #[must_use]
    pub fn keys(&self) -> Vec<K> {
        self.lock()
            .iter()
            .filter(|(_, link)| !link.is_closed())
            .map(|(key, _)| key.clone())
            .collect()
    }
}
