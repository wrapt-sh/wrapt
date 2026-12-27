//! Shared fixtures: the fake core, fake upstreams, the stack builder and raw HTTP helpers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get as route_get, post};
use bytes::Bytes;
use jiff::Timestamp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use wrapt_egress::{Deps, Resolve, Running, Settings, start};
use wrapt_egress_api::internal::{
    Confirmation, DirectoryResponse, Integrations, RecordBatch, RouteCredential, SandboxEgress,
    SessionResponse,
};
use wrapt_egress_api::{AddressGuard, EffectivePolicy, GlobalLists, PolicyInputs};

pub fn clock_now() -> Timestamp {
    use wrapt_core::time::Clock;
    wrapt_core::time::SystemClock.now().as_jiff()
}

pub const SERVICE_TOKEN: &str = "hrn_sat_FAKE-service-token-for-tests";
pub const SANDBOX: &str = "sb-test-1";
pub const SUBJECT: &str = "TH-7";
/// The grant the fake core reports for every session.
pub const GRANT: &str = "01934f5e-aaaa-7000-8000-000000000001";
pub const DOMAIN: &str = "sb.wrapt.example";

/// An obviously fictional token that is different on every run.
pub fn fake_token(prefix: &str) -> String {
    format!("{prefix}FAKE{}", uuid::Uuid::now_v7().simple())
}

// ---------------------------------------------------------------- logs

#[derive(Clone, Default)]
pub struct Logs(Arc<Mutex<Vec<u8>>>);

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logs {
    /// Captures every tracing event of this process (one test per process under nextest).
    pub fn capture() -> Self {
        let logs = Self::default();
        let buf = logs.0.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || LogWriter(buf.clone()))
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        logs
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }

    /// Lines that mention every needle.
    pub fn lines_with(&self, needles: &[&str]) -> Vec<String> {
        self.text()
            .lines()
            .filter(|l| needles.iter().all(|n| l.contains(n)))
            .map(str::to_owned)
            .collect()
    }
}

// ---------------------------------------------------------------- fake core

#[derive(Clone)]
pub enum SessionScript {
    Ok {
        token: String,
        /// The credential `acme` of the route `acme.<domain>`.
        acme: Option<String>,
        expires_in_secs: i64,
    },
    /// A session that carries credentials by id (OS7d T6).
    WithCredentials {
        token: String,
        credentials: Vec<(String, String)>,
    },
    NotFound,
    Gone,
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub method: Method,
    pub uri: Uri,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Default)]
pub struct CoreState {
    pub down: AtomicBool,
    pub directory: Mutex<Vec<SandboxEgress>>,
    pub sessions: Mutex<HashMap<String, SessionScript>>,
    /// Number of upcoming record posts to answer `503`.
    pub records_fail: AtomicUsize,
    /// Every records POST that arrived: (idempotency key, batch, answered ok).
    pub posts: Mutex<Vec<(String, RecordBatch, bool)>>,
    pub seen: Mutex<Vec<Seen>>,
    pub sse_gate: Notify,
    pub directory_hits: AtomicUsize,
    pub session_hits: AtomicUsize,
}

impl CoreState {
    pub fn set_directory(&self, sandboxes: Vec<SandboxEgress>) {
        *self.directory.lock().unwrap() = sandboxes;
    }

    pub fn set_session(&self, sandbox: &str, script: SessionScript) {
        self.sessions.lock().unwrap().insert(sandbox.into(), script);
    }

    /// Records accepted by the core (answered `204`), all batches flattened.
    pub fn accepted_records(&self) -> Vec<wrapt_egress_api::internal::EgressRecord> {
        self.posts
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, ok)| *ok)
            .flat_map(|(_, b, _)| b.records.clone())
            .collect()
    }

    pub fn seen_paths(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == format!("Bearer {SERVICE_TOKEN}"))
}

async fn directory(State(s): State<Arc<CoreState>>, headers: HeaderMap) -> Response {
    s.directory_hits.fetch_add(1, Ordering::Relaxed);
    if s.down.load(Ordering::Relaxed) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    axum::Json(DirectoryResponse {
        sandboxes: s.directory.lock().unwrap().clone(),
        generated_at: clock_now(),
    })
    .into_response()
}

async fn session(
    State(s): State<Arc<CoreState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    s.session_hits.fetch_add(1, Ordering::Relaxed);
    if s.down.load(Ordering::Relaxed) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let script = s.sessions.lock().unwrap().get(&id).cloned();
    match script {
        None | Some(SessionScript::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Some(SessionScript::Gone) => StatusCode::GONE.into_response(),
        Some(SessionScript::WithCredentials { token, credentials }) => {
            let mut session = base_session(id, token, 1800);
            session.credentials = credentials
                .into_iter()
                .map(|(id, token)| (id, RouteCredential { token }))
                .collect();
            axum::Json(session).into_response()
        }
        Some(SessionScript::Ok {
            token,
            acme,
            expires_in_secs,
        }) => {
            let mut session = base_session(id, token, expires_in_secs);
            session.credentials = acme
                .map(|token| ("acme".to_owned(), RouteCredential { token }))
                .into_iter()
                .collect();
            axum::Json(session).into_response()
        }
    }
}

fn base_session(id: String, token: String, expires_in_secs: i64) -> SessionResponse {
    SessionResponse {
        grant_id: GRANT.into(),
        token,
        expires_at: clock_now()
            .checked_add(jiff::SignedDuration::from_secs(expires_in_secs))
            .unwrap(),
        epoch: 1,
        cnf: Confirmation { sandbox: id },
        policies: serde_json::json!({}),
        toolsets: vec![],
        subject: SUBJECT.into(),
        credentials: Default::default(),
    }
}

async fn records(
    State(s): State<Arc<CoreState>>,
    headers: HeaderMap,
    axum::Json(batch): axum::Json<RecordBatch>,
) -> Response {
    if s.down.load(Ordering::Relaxed) || !authorized(&headers) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let fail = s
        .records_fail
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok();
    s.posts.lock().unwrap().push((key, batch, !fail));
    if fail {
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    }
}

struct Chan(mpsc::Receiver<Bytes>);

impl http_body::Body for Chan {
    type Data = Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        self.0
            .poll_recv(cx)
            .map(|chunk| chunk.map(|b| Ok(http_body::Frame::data(b))))
    }
}

/// Records the request and answers by `?mode=`: `sse` (two events, the second after the gate),
/// `status&code=N`, anything else `200 {"ok":true}`. Never echoes request headers.
async fn capture(
    State(s): State<Arc<CoreState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    s.seen.lock().unwrap().push(Seen {
        method,
        uri: uri.clone(),
        headers,
        body,
    });
    let query = uri.query().unwrap_or("");
    if query.contains("mode=sse") {
        let (tx, rx) = mpsc::channel(4);
        tx.send(Bytes::from_static(b"data: one\n\n")).await.unwrap();
        let state = s.clone();
        tokio::spawn(async move {
            state.sse_gate.notified().await;
            let _ = tx.send(Bytes::from_static(b"data: two\n\n")).await;
        });
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::new(Chan(rx)))
            .unwrap();
    }
    if let Some(code) = query
        .split('&')
        .find_map(|p| p.strip_prefix("code="))
        .and_then(|c| c.parse::<u16>().ok())
    {
        return (StatusCode::from_u16(code).unwrap(), "upstream says no").into_response();
    }
    axum::Json(serde_json::json!({"ok": true})).into_response()
}

pub struct FakeCore {
    pub state: Arc<CoreState>,
    pub url: String,
}

pub async fn spawn_core() -> FakeCore {
    let state = Arc::new(CoreState::default());
    let app = Router::new()
        .route("/api/internal/sandbox/egress", route_get(directory))
        .route("/api/internal/sandbox/egress/records", post(records))
        .route("/api/internal/sandbox/{id}/session", route_get(session))
        .fallback(capture)
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    FakeCore { state, url }
}

/// A fake provider API or plain-HTTP upstream: records requests, answers by `?mode=`.
pub struct FakeHttp {
    pub state: Arc<CoreState>,
    pub addr: SocketAddr,
}

pub async fn spawn_http() -> FakeHttp {
    let state = Arc::new(CoreState::default());
    let app = Router::new().fallback(capture).with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    FakeHttp { state, addr }
}

/// A TCP echo server; counts accepted connections.
pub struct Echo {
    pub addr: SocketAddr,
    pub accepted: Arc<AtomicUsize>,
}

pub async fn spawn_echo() -> Echo {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Echo { addr, accepted }
}

// ---------------------------------------------------------------- resolver

#[derive(Default)]
pub struct StubResolver(pub HashMap<String, Vec<SocketAddr>>);

impl Resolve for StubResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.0.get(host).cloned().unwrap_or_default()) })
    }
}

// ---------------------------------------------------------------- the stack

pub fn policy(allow: &str, deny: &str) -> EffectivePolicy {
    let lists = GlobalLists::parse(allow, deny, "").unwrap();
    EffectivePolicy::compute(&lists, &PolicyInputs::default())
}

/// `acme`: the sandbox is granted the credential `acme`.
pub fn sandbox_entry(id: &str, addr: &str, allow: &str, acme: bool) -> SandboxEgress {
    SandboxEgress {
        sandbox: id.into(),
        subject: SUBJECT.into(),
        addresses: vec![addr.parse::<IpAddr>().unwrap()],
        policy: policy(allow, "blocked.example\n"),
        integrations: Integrations::from_credentials(
            acme.then(|| "acme".to_owned()).into_iter().collect(),
        ),
    }
}

pub struct Opts {
    pub sandboxes: Vec<SandboxEgress>,
    pub session: Option<SessionScript>,
    pub resolver: HashMap<String, Vec<SocketAddr>>,
    pub exempt: Vec<SocketAddr>,
    /// The upstream of the named route `acme`.
    pub acme_upstream: Option<SocketAddr>,
    pub core_down_at_start: bool,
    pub tune: Box<dyn FnOnce(&mut Settings)>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            sandboxes: vec![sandbox_entry(
                SANDBOX,
                "127.0.0.1",
                "allowed.example\n",
                false,
            )],
            session: Some(SessionScript::Ok {
                token: fake_token("hrn_agt_"),
                acme: None,
                expires_in_secs: 1800,
            }),
            resolver: HashMap::new(),
            exempt: vec![],
            acme_upstream: None,
            core_down_at_start: false,
            tune: Box::new(|_| {}),
        }
    }
}

pub struct Stack {
    pub core: FakeCore,
    pub egress: Running,
    pub logs: Logs,
}

impl Stack {
    pub async fn start(opts: Opts) -> Self {
        let logs = Logs::capture();
        let core = spawn_core().await;
        core.state.set_directory(opts.sandboxes.clone());
        if let Some(script) = opts.session.clone() {
            for s in &opts.sandboxes {
                core.state.set_session(&s.sandbox, script.clone());
            }
        }
        core.state
            .down
            .store(opts.core_down_at_start, Ordering::Relaxed);
        let mut settings = Settings::new(&core.url, SERVICE_TOKEN, DOMAIN);
        settings.proxy_listen = "127.0.0.1:0".parse().unwrap();
        settings.inject_listen = "127.0.0.1:0".parse().unwrap();
        settings.directory_poll_ms = 50;
        settings.session_poll_ms = 50;
        settings.records_flush_ms = 30;
        settings.connect_timeout_ms = 2000;
        if let Some(upstream) = opts.acme_upstream {
            settings.routes.insert(
                "acme".to_owned(),
                wrapt_egress::RouteSettings {
                    base_url: format!("http://{upstream}"),
                    credential: None,
                },
            );
        }
        (opts.tune)(&mut settings);
        let mut guard = AddressGuard::new();
        for addr in opts.exempt {
            guard = guard.with_exempt(addr);
        }
        let egress = start(
            settings,
            Deps {
                guard,
                resolver: Arc::new(StubResolver(opts.resolver)),
            },
        )
        .await
        .unwrap();
        Self { core, egress, logs }
    }

    /// Waits until the sandbox is bound and its session is cached.
    pub async fn ready(&self) {
        let state = self.egress.state.clone();
        eventually("sandbox bound with a session", || {
            state.lookup("127.0.0.1".parse().unwrap()).is_ok() && state.session(SANDBOX).is_some()
        })
        .await;
    }

    pub async fn bound(&self) {
        let state = self.egress.state.clone();
        eventually("sandbox bound", || {
            state.lookup("127.0.0.1".parse().unwrap()).is_ok()
        })
        .await;
    }
}

pub async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..250 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

// ---------------------------------------------------------------- raw HTTP

pub struct Reply {
    pub status: u16,
    pub raw: Vec<u8>,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.raw).into_owned()
    }

    pub fn body(&self) -> String {
        let t = self.text();
        t.split_once("\r\n\r\n")
            .map(|(_, b)| b.to_owned())
            .unwrap_or_default()
    }
}

fn status_of(raw: &[u8]) -> u16 {
    String::from_utf8_lossy(raw)
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// Sends `request` (which must carry `Connection: close`) and reads the whole answer.
pub async fn raw(addr: SocketAddr, request: &str) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut raw)).await;
    Reply {
        status: status_of(&raw),
        raw,
    }
}

/// `CONNECT host:port`; returns the status and the open stream.
pub async fn connect(proxy: SocketAddr, target: &str) -> (u16, TcpStream, Vec<u8>) {
    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut byte))
            .await
            .unwrap()
            .unwrap();
        if n == 0 {
            break;
        }
        head.push(byte[0]);
    }
    // A denial carries a body; read what remains until the server closes.
    let status = status_of(&head);
    if status != 200 {
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut rest)).await;
        head.extend(rest);
    }
    (status, s, head)
}

pub fn get(host: &str, path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
}

pub fn has(haystack: &[u8], needle: &str) -> bool {
    String::from_utf8_lossy(haystack).contains(needle)
}

pub fn mcp_host() -> String {
    format!("mcp.{DOMAIN}")
}

pub fn acme_host() -> String {
    format!("acme.{DOMAIN}")
}
