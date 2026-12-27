//! The agent stream (link version 3, OV4g2 plan D1): inside a `/agent` stream the runner is an
//! HTTP/2 **server** and Wrapt the HTTP/2 **client**, over any duplex byte stream.
//!
//! * [`serve_agent`]: the runner's end, one async [`AgentHandler`] call per request;
//! * [`AgentClient`]: Wrapt's end, one request at a time per HTTP/2 stream;
//! * [`AgentChannels`]: Wrapt's registry of one live channel per key (a pairing id);
//! * [`wire`]: routes, capability, install status, reason codes and the spool request;
//! * [`grant`]: the signed install grant and its verification.
//!
//! Nothing here touches files or processes; the registry knows no threads types.

use std::{
    collections::HashMap,
    future::{Future, poll_fn},
    hash::Hash,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use h2::{Reason, RecvStream, SendStream, client::SendRequest, server::SendResponse};
use tokio::time::timeout;

use crate::{error::LinkError, link::Closer};

pub mod grant;
pub mod wire;

pub use grant::{
    GRANT_LABEL, GRANT_MAX_LIFETIME_SECS, GRANT_SKEW_SECS, GrantContext, GrantOp, HomeGrant,
    SignedGrant, sign_grant, verify_grant,
};
pub use wire::{
    HomeCapability, HomeReason, InstallState, InstallStatus, MOVE_FORWARD_HEADERS, MOVE_PREFIX,
    ROUTE_HOME, ROUTE_HOME_INSTALL_PREFIX, ROUTE_HOME_INSTALLS, ROUTE_HOME_REMOVALS, SPOOL_MAX,
    SpoolError, SpoolRequest, install_status_path, move_forward_headers, parse_install_status_path,
};

/// Most concurrent requests per channel.
pub const MAX_CONCURRENT_REQUESTS: u32 = 8;
/// Request and answer body cap for every path but a move (64 KiB).
pub const BODY_CAP: usize = 64 * 1024;
/// Body cap under [`MOVE_PREFIX`]: a forwarded move part (8 MiB) and its framing (64 KiB).
pub const MOVE_BODY_CAP: usize = 8 * 1024 * 1024 + 64 * 1024;
/// A request's deadline. A liveness setting, not tested as a timing.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(60);
const AUTHORITY: &str = "wrapt-agent.invalid";

/// The body cap of `path`.
#[must_use]
pub fn body_cap(path: &str) -> usize {
    if path.starts_with(MOVE_PREFIX) {
        MOVE_BODY_CAP
    } else {
        BODY_CAP
    }
}

/// A request as the runner's handler sees it.
#[derive(Debug, Clone)]
pub struct AgentRequest {
    /// The method.
    pub method: http::Method,
    /// The path and query.
    pub path: String,
    /// The headers, names lower case.
    pub headers: Vec<(String, String)>,
    /// The body, within the cap.
    pub body: Bytes,
}

impl AgentRequest {
    /// The first header called `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The path without its query.
    #[must_use]
    pub fn route(&self) -> &str {
        self.path.split('?').next().unwrap_or_default()
    }
}

/// An answer: what the handler returns and the client receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentResponse {
    /// The status code.
    pub status: u16,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Bytes,
}

impl AgentResponse {
    /// The first header called `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// An answer with a JSON body.
    #[must_use]
    pub fn json<T: serde::Serialize>(status: u16, value: &T) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::to_vec(value).unwrap_or_default().into(),
        }
    }

    /// An answer with no body.
    #[must_use]
    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Bytes::new(),
        }
    }
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Why a request over the channel failed.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The channel is closed.
    #[error("the agent channel is closed")]
    Closed,
    /// The request did not finish within [`REQUEST_DEADLINE`].
    #[error("the agent request timed out")]
    Timeout,
    /// The answer is larger than its cap.
    #[error("the agent's answer is too large")]
    TooLarge,
    /// The method, path or a header is not valid.
    #[error("invalid request: {0}")]
    Invalid(String),
    /// HTTP/2 failed.
    #[error("agent channel failed: {0}")]
    Protocol(String),
}

impl AgentError {
    fn from_h2(error: &h2::Error) -> Self {
        if error.is_io() || error.is_reset() || error.is_go_away() {
            Self::Closed
        } else {
            Self::Protocol(error.to_string())
        }
    }
}

/// The runner's side: answers each request.
#[async_trait::async_trait]
pub trait AgentHandler: Send + Sync + 'static {
    /// Answers one request.
    async fn handle(&self, request: AgentRequest) -> AgentResponse;
}

#[async_trait::async_trait]
impl<F, Fut> AgentHandler for F
where
    F: Fn(AgentRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = AgentResponse> + Send,
{
    async fn handle(&self, request: AgentRequest) -> AgentResponse {
        self(request).await
    }
}

async fn send_body(
    send: &mut SendStream<Bytes>,
    mut data: Bytes,
    end: bool,
) -> Result<(), h2::Error> {
    if data.is_empty() {
        if end {
            send.send_data(Bytes::new(), true)?;
        }
        return Ok(());
    }
    while !data.is_empty() {
        send.reserve_capacity(data.len());
        let capacity = match poll_fn(|cx| send.poll_capacity(cx)).await {
            Some(Ok(n)) => n,
            Some(Err(e)) => return Err(e),
            None => return Err(Reason::CANCEL.into()),
        };
        if capacity == 0 {
            continue;
        }
        let chunk = data.split_to(capacity.min(data.len()));
        send.send_data(chunk, end && data.is_empty())?;
    }
    Ok(())
}

enum ReadError {
    TooLarge,
    H2(h2::Error),
}

async fn read_body(recv: &mut RecvStream, cap: usize) -> Result<Bytes, ReadError> {
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = recv.data().await {
        let chunk = chunk.map_err(ReadError::H2)?;
        let _ = recv.flow_control().release_capacity(chunk.len());
        if body.len() + chunk.len() > cap {
            return Err(ReadError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

fn content_length(headers: &http::HeaderMap) -> Option<usize> {
    headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
}

fn plain(status: u16) -> http::Response<()> {
    let mut builder = http::Response::builder().status(status);
    builder = builder.header("content-length", "0");
    builder.body(()).unwrap_or_default()
}

fn headers_of(map: &http::HeaderMap) -> Vec<(String, String)> {
    map.iter()
        .filter_map(|(n, v)| Some((n.as_str().to_owned(), v.to_str().ok()?.to_owned())))
        .collect()
}

async fn serve_request<H: AgentHandler>(
    request: http::Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    handler: Arc<H>,
) {
    let (head, mut recv) = request.into_parts();
    let path = head
        .uri
        .path_and_query()
        .map_or_else(|| head.uri.path().to_owned(), |p| p.as_str().to_owned());
    let cap = body_cap(head.uri.path());
    if content_length(&head.headers).is_some_and(|n| n > cap) {
        let _ = respond.send_response(plain(413), true);
        return;
    }
    let body = match read_body(&mut recv, cap).await {
        Ok(body) => body,
        Err(ReadError::TooLarge) => {
            let _ = respond.send_response(plain(413), true);
            return;
        }
        Err(ReadError::H2(_)) => return,
    };
    let request = AgentRequest {
        method: head.method,
        path,
        headers: headers_of(&head.headers),
        body,
    };
    let answer = match timeout(REQUEST_DEADLINE, handler.handle(request)).await {
        Ok(answer) => answer,
        Err(_) => AgentResponse::status(504),
    };
    let mut builder = http::Response::builder().status(answer.status);
    for (name, value) in &answer.headers {
        if name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder = builder.header("content-length", answer.body.len());
    let Ok(response) = builder.body(()) else {
        let _ = respond.send_response(plain(500), true);
        return;
    };
    let end = answer.body.is_empty();
    let Ok(mut send) = respond.send_response(response, end) else {
        return;
    };
    if !end {
        let _ = send_body(&mut send, answer.body, true).await;
    }
}

/// Runs the agent's HTTP/2 server over `io` until the connection ends: at most
/// [`MAX_CONCURRENT_REQUESTS`] requests at once, bodies within [`body_cap`] (`413` beyond),
/// each handler call within [`REQUEST_DEADLINE`] (`504` beyond).
///
/// # Errors
/// [`LinkError::Protocol`] when the HTTP/2 handshake fails.
pub async fn serve_agent<IO, H>(io: IO, handler: Arc<H>) -> Result<(), LinkError>
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    H: AgentHandler,
{
    let mut connection = h2::server::Builder::new()
        .max_concurrent_streams(MAX_CONCURRENT_REQUESTS)
        .handshake::<_, Bytes>(io)
        .await
        .map_err(|e| LinkError::Protocol(e.to_string()))?;
    while let Some(next) = connection.accept().await {
        match next {
            Ok((request, respond)) => {
                tokio::spawn(serve_request(request, respond, handler.clone()));
            }
            Err(error) => {
                tracing::debug!(%error, "the agent connection ended");
                break;
            }
        }
    }
    Ok(())
}

/// Wrapt's end of one agent channel: an HTTP/2 client. Cloneable; closing any clone closes the
/// channel.
#[derive(Clone)]
pub struct AgentClient {
    send: SendRequest<Bytes>,
    closer: Closer,
}

impl std::fmt::Debug for AgentClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentClient")
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl AgentClient {
    /// Starts the HTTP/2 client over `io` (one end of the pipe whose other end is the agent
    /// stream).
    ///
    /// # Errors
    /// [`LinkError::Protocol`] when the HTTP/2 handshake fails.
    pub async fn connect<IO>(io: IO) -> Result<Self, LinkError>
    where
        IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (send, mut connection) = h2::client::Builder::new()
            .handshake::<_, Bytes>(io)
            .await
            .map_err(|e| LinkError::Protocol(e.to_string()))?;
        let closer = Closer::new();
        let driver = closer.clone();
        tokio::spawn(async move {
            tokio::select! {
                result = &mut connection => {
                    if let Err(error) = result {
                        tracing::debug!(%error, "the agent channel ended");
                    }
                }
                () = driver.closed() => {}
            }
            driver.close();
        });
        Ok(Self { send, closer })
    }

    /// Sends one request and returns the answer. Answers are capped at [`body_cap`] of `path`;
    /// the whole call has the [`REQUEST_DEADLINE`].
    ///
    /// # Errors
    /// [`AgentError`].
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: Bytes,
    ) -> Result<AgentResponse, AgentError> {
        match timeout(REQUEST_DEADLINE, self.exchange(method, path, headers, body)).await {
            Ok(result) => result,
            Err(_) => Err(AgentError::Timeout),
        }
    }

    async fn exchange(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: Bytes,
    ) -> Result<AgentResponse, AgentError> {
        if self.is_closed() {
            return Err(AgentError::Closed);
        }
        let invalid = |what: &str| AgentError::Invalid(what.to_owned());
        if !path.starts_with('/') {
            return Err(invalid("the path must start with /"));
        }
        let mut builder = http::Request::builder()
            .method(http::Method::from_bytes(method.as_bytes()).map_err(|_| invalid("method"))?)
            .uri(format!("https://{AUTHORITY}{path}"));
        for (name, value) in headers {
            let name = http::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| invalid("header name"))?;
            let value = http::HeaderValue::from_str(value).map_err(|_| invalid("header value"))?;
            builder = builder.header(name, value);
        }
        let request = builder.body(()).map_err(|_| invalid("request"))?;
        let cap = body_cap(path.split('?').next().unwrap_or_default());
        let mut send = self
            .send
            .clone()
            .ready()
            .await
            .map_err(|e| AgentError::from_h2(&e))?;
        let (response, mut stream) = send
            .send_request(request, body.is_empty())
            .map_err(|e| AgentError::from_h2(&e))?;
        // The agent may answer (`413`) and reset before the whole body is sent; its answer
        // still counts.
        let sent = if body.is_empty() {
            Ok(())
        } else {
            send_body(&mut stream, body, true).await
        };
        let response = match response.await {
            Ok(response) => response,
            Err(error) => {
                return Err(sent
                    .err()
                    .map_or_else(|| AgentError::from_h2(&error), |e| AgentError::from_h2(&e)));
            }
        };
        let (head, mut recv) = response.into_parts();
        if content_length(&head.headers).is_some_and(|n| n > cap) {
            return Err(AgentError::TooLarge);
        }
        let body = read_body(&mut recv, cap).await.map_err(|e| match e {
            ReadError::TooLarge => AgentError::TooLarge,
            ReadError::H2(e) => AgentError::from_h2(&e),
        })?;
        Ok(AgentResponse {
            status: head.status.as_u16(),
            headers: headers_of(&head.headers),
            body,
        })
    }

    /// Whether the channel is gone.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closer.is_closed()
    }

    /// Resolves when the channel is gone.
    pub async fn closed(&self) {
        self.closer.closed().await;
    }

    /// Closes the channel; requests in flight fail.
    pub fn close(&self) {
        self.closer.close();
    }
}

/// The live agent channel of each key (a pairing id): a newer channel replaces and closes the
/// older one; a closed one is forgotten when looked up.
pub struct AgentChannels<K> {
    channels: Mutex<HashMap<K, AgentClient>>,
}

impl<K> Default for AgentChannels<K> {
    fn default() -> Self {
        Self {
            channels: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Hash + Eq + Clone> AgentChannels<K> {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<K, AgentClient>> {
        self.channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Registers `client` for `key`, closing and returning the older channel.
    pub fn insert(&self, key: K, client: AgentClient) -> Option<AgentClient> {
        let old = self.lock().insert(key, client);
        if let Some(old) = &old {
            old.close();
        }
        old
    }

    /// The live channel of `key`; a closed one is forgotten.
    #[must_use]
    pub fn get(&self, key: &K) -> Option<AgentClient> {
        let mut channels = self.lock();
        match channels.get(key) {
            Some(client) if client.is_closed() => {
                channels.remove(key);
                None
            }
            other => other.cloned(),
        }
    }

    /// Closes and forgets the channel of `key`.
    pub fn remove(&self, key: &K) -> Option<AgentClient> {
        let old = self.lock().remove(key);
        if let Some(old) = &old {
            old.close();
        }
        old
    }

    /// The keys with a live channel.
    #[must_use]
    pub fn keys(&self) -> Vec<K> {
        self.lock()
            .iter()
            .filter(|(_, client)| !client.is_closed())
            .map(|(key, _)| key.clone())
            .collect()
    }
}
