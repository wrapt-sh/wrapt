//! OV4c T6: Wrapt's side of the link, the hub. The machine ends are in-process,
//! built from the link crate: `server_config_pinned` + `runner_start` for a machine that Wrapt
//! dials, `upgrade_dial` + `tls_connect` + `runner_start` for one that dials Wrapt.
//!
//! Every wait is a bounded loop; nothing asserts a duration. The hub runs with millisecond
//! timings (`fast`) and a clock the test moves (`TestClock`).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::response::IntoResponse;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_runner_link::{
    AcceptedState, EndedState, HANDSHAKE_TIMEOUT, LinkError, LinkKey, OpenError, PeerKey, Preface,
    Refusal, RunnerLink, StreamKind, UpdateSide, client_config, runner_start, server_config_pinned,
    tls_accept, tls_connect, upgrade_dial,
};
use wrapt_runner_pairing::MachineKey;
use wrapt_threads::runner::link::{
    ConsoleTarget, LinkClock, LinkHub, LinkHubHandle, LinkOptions, LinkTargets, LinkTiming,
};
use wrapt_threads::runner::link_key::load_or_create;
use wrapt_threads::runner::pairing::{LinkDirectionSetting, PairingRuntime, PairingSettings};
use wrapt_threads::sandbox::{pairing_router, router_as_service_account};

use super::runner_pairing::{audit_rows, claim_for, count, meta, post_claim, token_for};
use super::runner_pairing_adopt::{
    listed as listed_as, populate, remote, sandbox_refs, set_expiry,
};
use super::runner_pairing_guard::{
    Pairing, confirm, confirmed, lease, paired, paired_with, profile_row, proof,
};
use super::support::http::Api;
use super::support::*;

// --- helpers -----------------------------------------------------------------------------------

/// A clock the test moves.
pub(super) struct TestClock(AtomicU64);

impl TestClock {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(1_000)))
    }
    pub(super) fn advance_secs(&self, secs: u64) {
        self.0.fetch_add(secs * 1_000, Ordering::SeqCst);
    }
}

impl LinkClock for TestClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

pub(super) fn fast() -> LinkTiming {
    LinkTiming {
        refresh: Duration::from_millis(50),
        lock_retry: Duration::from_millis(50),
        lock_check: Duration::from_millis(50),
        backoff_millis: Some((10, 100)),
    }
}

/// Polls `f` until it answers `Some`, at most ~40 s.
pub(super) async fn until<T, F, Fut>(what: &str, mut f: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    for _ in 0..800 {
        if let Some(v) = f().await {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Accepts connections and echoes every byte back; a stand-in for any target.
pub(super) async fn echo() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = tcp.read(&mut buf).await {
                    if n == 0 || tcp.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

/// The echo target as a gateway at a fixed address.
pub(super) async fn fixed_echo() -> ConsoleTarget {
    ConsoleTarget::Fixed(echo().await.to_string())
}

/// Answers a request the link marked `OffPath` with the 404 the real listener's layer gives, so
/// a test application shows the allow-list (RS2) as the real one does.
pub(super) fn with_allow_list(router: Router) -> Router {
    router.layer(axum::middleware::from_fn(
        |req: axum::extract::Request, next: axum::middleware::Next| async move {
            if req.extensions().get::<wrapt_http::OffPath>().is_some() {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            }
            next.run(req).await
        },
    ))
}

/// The threads sandbox router as the account of `p`, with the allow-list.
pub(super) fn sandbox_app_of(fx: &Fx, p: &Pairing) -> Router {
    let inner = router_as_service_account(
        fx.deps.clone(),
        Arc::new(|_, _| false),
        &p.account,
        p.account_id,
    );
    // `/mcp` stands in for the gateway, which the real listener serves for `ThreadCore`.
    with_allow_list(
        Router::new()
            .nest("/api/internal", inner)
            .route("/mcp", axum::routing::post(|| async { "mcp" })),
    )
}

/// The threads sandbox router as the account of `p`, on a loopback listener.
pub(super) async fn sandbox_of(fx: &Fx, p: &Pairing) -> SocketAddr {
    let app = sandbox_app_of(fx, p);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

pub(super) struct World {
    pub(super) sandbox: SocketAddr,
    /// The application the hub serves `/control` and `/thread-core` with.
    pub(super) app: Router,
    pub(super) console: ConsoleTarget,
    pub(super) clock: Arc<TestClock>,
    pub(super) handles: Mutex<Vec<LinkHubHandle>>,
}

/// A started hub; the world keeps its handle so a test can stop every hub at its end.
pub(super) struct Started(LinkHub);

impl Started {
    pub(super) fn hub(&self) -> LinkHub {
        self.0.clone()
    }
}

impl World {
    pub(super) async fn new() -> Self {
        Self {
            sandbox: echo().await,
            app: with_allow_list(Router::new().fallback(|| async { "pong" })),
            console: fixed_echo().await,
            clock: TestClock::new(),
            handles: Mutex::new(Vec::new()),
        }
    }

    fn options(&self, versions: &[u16]) -> LinkOptions {
        LinkOptions {
            supported: versions.to_vec(),
            clock: self.clock.clone(),
            timing: fast(),
        }
    }

    pub(super) async fn hub(&self, fx: &Fx, versions: &[u16]) -> Started {
        let key = load_or_create(&fx.deps).await.unwrap();
        let handle = LinkHub::start(
            fx.deps.clone(),
            key,
            LinkTargets {
                sandbox: self.sandbox,
                console: self.console.clone(),
                app: self.app.clone(),
            },
            self.options(versions),
        );
        let hub = handle.hub();
        self.handles.lock().unwrap().push(handle);
        Started(hub)
    }

    /// Stops every hub gracefully, so no database session outlives the test.
    pub(super) async fn stop(&self) {
        let handles: Vec<LinkHubHandle> = self.handles.lock().unwrap().drain(..).collect();
        for handle in handles {
            handle.stop().await;
        }
    }
}

pub(super) async fn wrapt_peer(fx: &Fx) -> PeerKey {
    load_or_create(&fx.deps).await.unwrap().key().public_key()
}

pub(super) fn link_key_of(key: &MachineKey) -> LinkKey {
    LinkKey::from_pkcs8_der(&key.to_pkcs8_der()).unwrap()
}

pub(super) type Dialed = Result<(RunnerLink, u16, AcceptedState), LinkError>;

/// A machine that Wrapt dials: a TLS listener pinned on Wrapt's key whose runner end names
/// `pairing` and offers `versions`.
pub(super) struct MachineEnd {
    pub(super) addr: SocketAddr,
    pairing: Arc<Mutex<String>>,
    links: tokio::sync::Mutex<mpsc::UnboundedReceiver<Dialed>>,
    accepts: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl MachineEnd {
    pub(super) async fn start(
        key: LinkKey,
        wrapt: PeerKey,
        pairing: Uuid,
        versions: &[u16],
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::on(listener, &key, wrapt, pairing, versions)
    }

    fn on(
        listener: TcpListener,
        key: &LinkKey,
        wrapt: PeerKey,
        pairing: Uuid,
        versions: &[u16],
    ) -> Self {
        let addr = listener.local_addr().unwrap();
        let pairing = Arc::new(Mutex::new(pairing.to_string()));
        let accepts = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::unbounded_channel();
        let config = server_config_pinned(key, wrapt).unwrap();
        let (named, count, versions) = (pairing.clone(), accepts.clone(), versions.to_vec());
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let (config, tx) = (config.clone(), tx.clone());
                let preface = Preface {
                    versions: versions.clone(),
                    agent: "wrapt-sandbox-test".to_owned(),
                    pairing: named.lock().unwrap().clone(),
                };
                tokio::spawn(async move {
                    let Ok((tls, _)) = tls_accept(tcp, config).await else {
                        return;
                    };
                    let _ = tx.send(runner_start(tls, &preface).await);
                });
            }
        });
        Self {
            addr,
            pairing,
            links: tokio::sync::Mutex::new(rx),
            accepts,
            task,
        }
    }

    fn name(&self, pairing: Uuid) {
        *self.pairing.lock().unwrap() = pairing.to_string();
    }

    /// The next connection's outcome.
    async fn next(&self) -> Dialed {
        let mut rx = self.links.lock().await;
        tokio::time::timeout(Duration::from_secs(40), rx.recv())
            .await
            .expect("the hub dialed the machine")
            .expect("the machine end is alive")
    }

    /// The next accepted link.
    pub(super) async fn next_link(&self) -> (RunnerLink, AcceptedState) {
        let (link, _, state) = self.next().await.expect("an accepted link");
        (link, state)
    }

    fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for MachineEnd {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One HTTP/1.1 request over a stream; the status and the body.
pub(super) async fn http_over(link: &RunnerLink, kind: StreamKind, request: &str) -> (u16, String) {
    let mut stream = link.open(kind).await.expect("the stream opens");
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&out);
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let want = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    break;
                }
            }
        }
    })
    .await
    .expect("the answer arrives");
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, text)
}

/// Bytes through an echo stream: what was written comes back.
async fn echoes(link: &RunnerLink, kind: StreamKind) -> bool {
    // `Control` and `ThreadCore` are served in-process (RS2): the stream carries an HTTP
    // request on one of the stream's own allowed paths, and the test application answers 200.
    let request = match kind {
        StreamKind::Control => Some(
            "GET /api/internal/sandbox/th-1 HTTP/1.1\r\nhost: wrapt.example\r\nconnection: close\r\n\r\n",
        ),
        StreamKind::ThreadCore => Some(
            "POST /mcp HTTP/1.1\r\nhost: wrapt.example\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        ),
        _ => None,
    };
    if let Some(request) = request {
        if link.open(kind).await.is_err() {
            return false;
        }
        let (status, text) = http_over(link, kind, request).await;
        return status == 200 && text.ends_with("pong");
    }
    let Ok(mut stream) = link.open(kind).await else {
        return false;
    };
    if stream.write_all(b"ping-link").await.is_err() || stream.flush().await.is_err() {
        return false;
    }
    let mut back = [0u8; 9];
    matches!(
        tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut back)).await,
        Ok(Ok(_))
    ) && &back == b"ping-link"
}

pub(super) async fn link_state(fx: &Fx, id: Uuid) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT link_state, link_detail FROM threads.runner_pairing WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

pub(super) async fn await_state(fx: &Fx, id: Uuid, want: &str) -> Option<String> {
    until(&format!("link_state {want}"), || async {
        let (state, detail) = link_state(fx, id).await;
        (state.as_deref() == Some(want)).then_some(detail)
    })
    .await
}

async fn told(fx: &Fx, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT end_told_at IS NOT NULL FROM threads.runner_pairing WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

pub(super) async fn point_at(fx: &Fx, id: Uuid, address: SocketAddr) {
    sqlx::query("UPDATE threads.runner_pairing SET link_address = $2 WHERE id = $1")
        .bind(id)
        .bind(address.to_string())
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn cancel(api: &Api, id: Uuid) -> u16 {
    api.call_as_session(
        "sess-admin",
        "POST",
        "/api/v1/admin/runner-pairings/{id}:cancel",
        &format!("{}/{id}:cancel", super::runner_pairing::PAIRINGS),
        &[],
        Some(json!({})),
    )
    .await
    .status
}

async fn unpair(api: &Api, name: &str) -> u16 {
    api.call_as_session(
        "sess-admin",
        "POST",
        "/api/v1/admin/runners/{name}:unpair",
        &format!("/api/v1/admin/runners/{name}:unpair"),
        &[],
        Some(json!({})),
    )
    .await
    .status
}

/// An app whose code pairings are `wrapt_dials` (no `core_url`).
pub(super) async fn dials_api() -> Api {
    let mut fx = Fx::new().await;
    fx.deps.pairing = Arc::new(PairingRuntime::new(PairingSettings {
        core_url: None,
        thread_core_url: None,
        thread_console_addr: Some("core.wrapt.example:8091".to_owned()),
        runner_binary_url: Some("https://downloads.wrapt.example/wrapt-sandbox".to_owned()),
        runner_binary_sha256: Some("a".repeat(64)),
        thread_image: Some(format!(
            "registry.example/wrapt/thread@sha256:{}",
            "b".repeat(64)
        )),
        public_origin: "https://wrapt.example".to_owned(),
        link_direction: LinkDirectionSetting::WraptDials,
        link_console_addr: None,
        tunnel_ca_dir: None,
        runner_image: None,
        aws_template_url: None,
        aws_instance_types: Vec::new(),
        ..Default::default()
    }));
    fx.service = wrapt_threads::service(fx.deps.clone());
    Api::over(fx).await
}

/// A pairing Wrapt dials, with its machine end on a loopback port the row points at.
async fn dialed(api: &Api, confirm_it: bool) -> (Pairing, MachineEnd) {
    let p = if confirm_it {
        confirmed(api).await
    } else {
        paired(api).await
    };
    let wrapt = wrapt_peer(&api.fx).await;
    let end = MachineEnd::start(link_key_of(p.key()), wrapt, p.id, &[1]).await;
    point_at(&api.fx, p.id, end.addr).await;
    (p, end)
}

// --- Wrapt dials ---------------------------------------------------------------------------------

#[tokio::test]
async fn runner_hub_dials_a_confirmed_pairing_and_routes_all_three_kinds() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, true).await;
    let world = World {
        sandbox: sandbox_of(fx, &p).await,
        app: sandbox_app_of(fx, &p),
        console: fixed_echo().await,
        clock: TestClock::new(),
        handles: Mutex::new(Vec::new()),
    };
    let thread_core = echo().await;
    let _ = thread_core;
    let _hub = world.hub(fx, &[1]).await;

    let (link, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Confirmed);
    let detail = await_state(fx, p.id, "connected").await;
    assert_eq!(detail.as_deref(), Some("1"));

    // /control reaches the sandbox router: a paired poll with a valid proof is 200 through the
    // real guard.
    let uri = format!("/sandbox/runners/{}", p.profile);
    let signed = proof(fx, p.key(), "GET", &uri);
    let request = format!(
        "GET /api/internal{uri} HTTP/1.1\r\nhost: wrapt.example\r\nwrapt-runner-proof: {signed}\r\nconnection: close\r\n\r\n"
    );
    let (status, text) = http_over(&link, StreamKind::Control, &request).await;
    assert_eq!(status, 200, "{text}");
    // Without the proof the guard answers 401: the request really reached it.
    let bare = format!(
        "GET /api/internal{uri} HTTP/1.1\r\nhost: wrapt.example\r\nconnection: close\r\n\r\n"
    );
    let (status, _) = http_over(&link, StreamKind::Control, &bare).await;
    assert_eq!(status, 401);
    // /thread-core reaches the same application, on its own paths only: the control path is
    // refused there before the guard sees it, and `/mcp` reaches the application.
    let (status, _) = http_over(&link, StreamKind::ThreadCore, &bare).await;
    assert_eq!(status, 404);
    let mcp = "POST /mcp HTTP/1.1\r\nhost: wrapt.example\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    let (status, text) = http_over(&link, StreamKind::ThreadCore, mcp).await;
    assert_eq!(status, 200, "{text}");
    // The same path on /control is not on its list.
    let (status, _) = http_over(&link, StreamKind::Control, mcp).await;
    assert_eq!(status, 404);
    // /console reaches the echo target of the console address.
    assert!(echoes(&link, StreamKind::Console).await);
    world.stop().await;
}

/// The gateway a server runs itself has another address after every start, and sometimes none.
#[tokio::test]
async fn runner_hub_a_console_stream_goes_where_the_gateway_is_now() {
    let api = dials_api().await;
    let (_, end) = dialed(&api, true).await;
    let gateway: Arc<Mutex<Option<SocketAddr>>> = Arc::default();
    let mut world = World::new().await;
    world.console = ConsoleTarget::Live({
        let gateway = gateway.clone();
        Arc::new(move || *gateway.lock().unwrap())
    });
    let _hub = world.hub(&api.fx, &[1]).await;
    let (link, _) = end.next_link().await;
    assert!(!echoes(&link, StreamKind::Console).await, "there is none");
    let first = echo().await;
    *gateway.lock().unwrap() = Some(first);
    assert!(echoes(&link, StreamKind::Console).await);
    *gateway.lock().unwrap() = None;
    assert!(!echoes(&link, StreamKind::Console).await);
    *gateway.lock().unwrap() = Some(echo().await);
    assert!(echoes(&link, StreamKind::Console).await);
    // The link itself was never in doubt.
    assert!(echoes(&link, StreamKind::Control).await);
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_a_pending_pairing_gets_control_only() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, false).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let (link, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Pending);
    assert!(echoes(&link, StreamKind::Control).await);
    assert!(matches!(
        link.open(StreamKind::ThreadCore).await,
        Err(OpenError::Forbidden)
    ));
    assert!(matches!(
        link.open(StreamKind::Console).await,
        Err(OpenError::Forbidden)
    ));
    await_state(fx, p.id, "connected").await;
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_reconnects_after_the_machine_end_drops() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, true).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let (link, _) = end.next_link().await;
    assert!(echoes(&link, StreamKind::Control).await);
    await_state(fx, p.id, "connected").await;
    link.close();
    let (again, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Confirmed);
    assert!(echoes(&again, StreamKind::Control).await);
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_a_machine_end_with_another_key_is_key_refused_and_audited_once() {
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let world = World::new().await;
    let wrapt = wrapt_peer(fx).await;
    let wrong = MachineEnd::start(LinkKey::from_seed([9; 32]), wrapt, p.id, &[1]).await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down = closed.local_addr().unwrap();
    drop(closed);
    point_at(fx, p.id, wrong.addr).await;
    let _hub = world.hub(fx, &[1]).await;

    await_state(fx, p.id, "key_refused").await;
    assert_eq!(audit_rows(fx, "threads.runner_link_refused").await.len(), 1);

    // A second transition into the same state inside the hour adds no audit row.
    point_at(fx, p.id, down).await;
    world.clock.advance_secs(11);
    await_state(fx, p.id, "unreachable").await;
    point_at(fx, p.id, wrong.addr).await;
    world.clock.advance_secs(11);
    await_state(fx, p.id, "key_refused").await;
    assert_eq!(audit_rows(fx, "threads.runner_link_refused").await.len(), 1);

    // After an hour a new transition is audited again.
    world.clock.advance_secs(3_700);
    point_at(fx, p.id, down).await;
    await_state(fx, p.id, "unreachable").await;
    point_at(fx, p.id, wrong.addr).await;
    world.clock.advance_secs(11);
    await_state(fx, p.id, "key_refused").await;
    assert_eq!(audit_rows(fx, "threads.runner_link_refused").await.len(), 2);
    let rows = audit_rows(fx, "threads.runner_link_refused").await;
    let text = format!("{rows:?}");
    assert!(
        text.contains(&p.fingerprint()) || text.contains(&p.profile),
        "{text}"
    );
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_version_refusals_name_the_side_to_update() {
    // Hub speaks 2, the machine only 1: update the runner.
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, true).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[2]).await;
    let refused = end.next().await.map(|_| ()).unwrap_err();
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::VersionUnsupported {
                update: UpdateSide::Runner,
                ..
            })
        ),
        "{refused:?}"
    );
    let detail = await_state(fx, p.id, "version_refused").await;
    assert_eq!(detail.as_deref(), Some("runner"));
    assert_eq!(audit_rows(fx, "threads.runner_link_refused").await.len(), 1);

    // Hub speaks 1, the machine only 2: update Wrapt.
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let wrapt = wrapt_peer(fx).await;
    let end = MachineEnd::start(link_key_of(p.key()), wrapt, p.id, &[2]).await;
    point_at(fx, p.id, end.addr).await;
    world.stop().await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let refused = end.next().await.map(|_| ()).unwrap_err();
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::VersionUnsupported {
                update: UpdateSide::Wrapt,
                ..
            })
        ),
        "{refused:?}"
    );
    let detail = await_state(fx, p.id, "version_refused").await;
    assert_eq!(detail.as_deref(), Some("wrapt"));
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_a_pairing_id_it_never_recorded_is_unknown() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, true).await;
    end.name(Uuid::now_v7());
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let refused = end.next().await.map(|_| ()).unwrap_err();
    assert!(
        matches!(refused, LinkError::Refused(Refusal::PairingUnknown)),
        "{refused:?}"
    );
    await_state(fx, p.id, "unknown_to_machine").await;
    // Not a valid uuid at all is unknown too.
    *end.pairing.lock().unwrap() = "not-a-pairing".to_owned();
    let refused = end.next().await.map(|_| ()).unwrap_err();
    assert!(matches!(
        refused,
        LinkError::Refused(Refusal::PairingUnknown)
    ));
    world.stop().await;
}

// --- ending --------------------------------------------------------------------------------------

#[tokio::test]
async fn runner_hub_cancel_closes_the_link_and_refuses_new_streams() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, false).await;
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;
    let (link, _) = end.next_link().await;
    assert!(echoes(&link, StreamKind::Control).await);

    assert_eq!(cancel(&api, p.id).await, 200);
    // At once: a new stream is refused, and the link goes within a refresh.
    assert!(link.open(StreamKind::Control).await.is_err());
    until("the link closes", || async {
        link.is_closed().then_some(())
    })
    .await;
    assert!(!hub.hub().has_link(p.id));
    // The machine reached again is told, and the dialer stops.
    let refused = end.next().await.map(|_| ()).unwrap_err();
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::PairingEnded {
                state: EndedState::Cancelled
            })
        ),
        "{refused:?}"
    );
    until("end_told_at", || async {
        told(fx, p.id).await.then_some(())
    })
    .await;
    until("the dialer stops", || async {
        (hub.hub().dialing_groups() == 0).then_some(())
    })
    .await;
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_unpair_closes_the_link() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, true).await;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let (link, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Confirmed);
    assert!(echoes(&link, StreamKind::ThreadCore).await);

    assert_eq!(unpair(&api, &p.profile).await, 200);
    assert!(link.open(StreamKind::ThreadCore).await.is_err());
    until("the link closes", || async {
        link.is_closed().then_some(())
    })
    .await;
    let refused = end.next().await.map(|_| ()).unwrap_err();
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::PairingEnded {
                state: EndedState::Replaced
            })
        ),
        "{refused:?}"
    );
    until("end_told_at", || async {
        told(fx, p.id).await.then_some(())
    })
    .await;
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_a_cancellation_while_the_machine_is_down_is_told_when_it_returns() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, false).await;
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;
    let (link, _) = end.next_link().await;
    link.close();
    end.stop();
    drop(end);
    // The machine is down while an admin cancels.
    assert_eq!(cancel(&api, p.id).await, 200);
    assert!(!told(fx, p.id).await);
    let wrapt = wrapt_peer(fx).await;
    // Let the dialer fail against the closed port for a moment, then bring the machine back.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let back = MachineEnd::start(link_key_of(p.key()), wrapt, p.id, &[1]).await;
    point_at(fx, p.id, back.addr).await;
    let refused = back.next().await.map(|_| ()).unwrap_err();
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::PairingEnded {
                state: EndedState::Cancelled
            })
        ),
        "{refused:?}"
    );
    until("end_told_at", || async {
        told(fx, p.id).await.then_some(())
    })
    .await;
    until("the dialer stops", || async {
        (hub.hub().dialing_groups() == 0).then_some(())
    })
    .await;
    let seen = back.accepts.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(back.accepts.load(Ordering::SeqCst), seen, "no more dials");
    world.stop().await;
}

#[tokio::test]
async fn runner_hub_the_same_key_in_two_pairings_is_told_apart_by_the_pairing_id() {
    let api = dials_api().await;
    let fx = &api.fx;
    let a = confirmed(&api).await;
    let wrapt = wrapt_peer(fx).await;
    let end = MachineEnd::start(link_key_of(a.key()), wrapt, a.id, &[1]).await;
    point_at(fx, a.id, end.addr).await;
    let world = World::new().await;
    let hub = world.hub(fx, &[1]).await;
    let (first, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Confirmed);
    assert!(echoes(&first, StreamKind::ThreadCore).await);

    // The machine is reset and paired again, adopting the profile of its earlier pairing: the
    // new pairing carries the same key.
    let b = paired_with(&api, meta(), json!({"adopt": a.profile})).await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET public_key = $2, fingerprint = $3 WHERE id = $1",
    )
    .bind(b.id)
    .bind(a.key().public_line())
    .bind(a.key().fingerprint())
    .execute(fx.test.admin())
    .await
    .unwrap();
    point_at(fx, b.id, end.addr).await;
    end.name(b.id);
    first.close();
    let (second, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Pending);
    // Before confirmation the link serves the new pairing: /control only.
    assert!(echoes(&second, StreamKind::Control).await);
    for kind in [StreamKind::ThreadCore, StreamKind::Console] {
        let opened = second.open(kind).await.map(|_| ());
        assert!(
            matches!(opened, Err(OpenError::Forbidden)),
            "{kind:?}: {opened:?}"
        );
    }
    assert!(hub.hub().has_link(b.id));
    assert!(!hub.hub().has_link(a.id));
    // The earlier pairing is no longer named by the machine (its write waits out the throttle).
    world.clock.advance_secs(11);
    await_state(fx, a.id, "unknown_to_machine").await;

    // After confirmation the new pairing gets everything and the earlier one is replaced and told.
    let r = confirm(&api, "sess-admin", b.id, &a.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    until("all streams on the new pairing", || async {
        echoes(&second, StreamKind::ThreadCore).await.then_some(())
    })
    .await;
    assert!(echoes(&second, StreamKind::Console).await);
    let state: String =
        sqlx::query_scalar("SELECT state FROM threads.runner_pairing WHERE id = $1")
            .bind(a.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "replaced");
    until("the earlier pairing is told", || async {
        told(fx, a.id).await.then_some(())
    })
    .await;
    assert!(!told(fx, b.id).await);
    world.stop().await;
}

// --- the lock ------------------------------------------------------------------------------------

pub(super) async fn lock_holder_pid(fx: &Fx) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_optional(fx.test.admin())
    .await
    .unwrap()
}

pub(super) async fn terminate(fx: &Fx, pid: i32) {
    let done: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(done);
}

#[tokio::test]
async fn runner_hub_only_the_lock_holder_dials_and_a_lost_lock_stops_it() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, end) = dialed(&api, true).await;
    let world = World::new().await;
    let first = world.hub(fx, &[1]).await;
    until("the first hub holds the lock", || async {
        first.hub().is_holder().then_some(())
    })
    .await;
    let (link, _) = end.next_link().await;
    assert!(echoes(&link, StreamKind::Control).await);

    // A second hub on the same database waits: it is not the holder and does not dial.
    let second = world.hub(fx, &[1]).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.hub().is_holder());
    assert_eq!(second.hub().dials(), 0);

    // The holder's lock session is terminated while its process stays up.
    let pid = lock_holder_pid(fx).await.expect("a lock holder");
    let dials_before = first.hub().dials();
    terminate(fx, pid).await;
    until(
        "the first hub closes its links and stops dialing",
        || async { (!first.hub().is_holder() || second.hub().is_holder()).then_some(()) },
    )
    .await;
    until("the second hub takes over", || async {
        second.hub().is_holder().then_some(())
    })
    .await;
    until("the old link is closed", || async {
        link.is_closed().then_some(())
    })
    .await;
    assert!(
        !first.hub().is_holder(),
        "the first stays out while the second holds"
    );
    let (relinked, _) = end.next_link().await;
    assert!(echoes(&relinked, StreamKind::Control).await);
    assert!(second.hub().dials() >= 1);
    let after = first.hub().dials();
    assert!(after <= dials_before + 1, "{after} vs {dials_before}");
    let frozen = first.hub().dials();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(first.hub().dials(), frozen, "the first does not dial");

    // The second loses its lock in turn: the first resumes only after reacquiring.
    let pid = lock_holder_pid(fx).await.expect("a lock holder");
    terminate(fx, pid).await;
    until("the first reacquires", || async {
        first.hub().is_holder().then_some(())
    })
    .await;
    let (again, _) = end.next_link().await;
    assert!(echoes(&again, StreamKind::Control).await);
    let _ = p;
    world.stop().await;
}

// --- link state writes ---------------------------------------------------------------------------

#[tokio::test]
async fn runner_hub_state_writes_follow_transitions_and_are_throttled_per_pairing() {
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let world = World::new().await;
    let wrapt = wrapt_peer(fx).await;
    let wrong = MachineEnd::start(LinkKey::from_seed([8; 32]), wrapt, p.id, &[1]).await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down = closed.local_addr().unwrap();
    drop(closed);
    point_at(fx, p.id, down).await;
    let hub = world.hub(fx, &[1]).await;

    // `waiting` at pairing, then `unreachable`: one write.
    await_state(fx, p.id, "unreachable").await;
    assert_eq!(hub.hub().state_writes(), 1);
    // A different failure inside ten seconds is held back (newest kept), however often it repeats.
    point_at(fx, p.id, wrong.addr).await;
    until("the wrong-key machine was tried several times", || async {
        (wrong.accepts.load(Ordering::SeqCst) >= 3).then_some(())
    })
    .await;
    assert_eq!(link_state(fx, p.id).await.0.as_deref(), Some("unreachable"));
    assert_eq!(hub.hub().state_writes(), 1);
    // Ten seconds later the newest transition is written, once.
    world.clock.advance_secs(11);
    await_state(fx, p.id, "key_refused").await;
    assert_eq!(hub.hub().state_writes(), 2);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        hub.hub().state_writes(),
        2,
        "a repeated failure writes nothing"
    );

    // A transition emits `threads.runner.changed` with the action `link_changed`.
    let events: i64 = count(
        fx,
        "SELECT count(*) FROM events.outbox WHERE type = 'threads.runner.changed' AND payload->>'action' = 'link_changed'",
    )
    .await;
    assert!(events >= 2, "{events}");
    let detail = link_state(fx, p.id).await.1.unwrap_or_default();
    assert!(!detail.contains("SHA256") && !detail.to_lowercase().contains("backtrace"));
    world.stop().await;
}

// --- the acceptor --------------------------------------------------------------------------------

/// The sandbox listener's pairing routes on loopback, as `core_url`.
pub(super) async fn core_url(fx: &Fx) -> String {
    let app = Router::new().nest("/api/internal", pairing_router(fx.deps.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    format!("http://{addr}")
}

/// A machine that dials Wrapt through the upgrade route, with `key`, naming `pairing`.
pub(super) async fn dial_in(
    core: &str,
    key: &MachineKey,
    wrapt: PeerKey,
    pairing: &str,
    versions: &[u16],
) -> Dialed {
    let upgraded = upgrade_dial(core).await?;
    let tls = tls_connect(
        upgraded,
        client_config(&link_key_of(key), wrapt).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await?;
    runner_start(
        tls,
        &Preface {
            versions: versions.to_vec(),
            agent: "wrapt-sandbox-test".to_owned(),
            pairing: pairing.to_owned(),
        },
    )
    .await
}

/// A pairing made by token: the machine dials Wrapt. Returns its key and id.
pub(super) async fn claimed(api: &Api, confirm_it: bool, ip: &str) -> (MachineKey, Uuid) {
    let fx = &api.fx;
    let token = token_for(api, json!({})).await;
    let key = MachineKey::generate().unwrap();
    let mut metadata = meta();
    metadata.link = Some(vec![1]);
    let r = post_claim(fx, &claim_for(fx, &key, &token, &metadata), ip).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let id: Uuid = r.body["pairing_id"].as_str().unwrap().parse().unwrap();
    if confirm_it {
        let r = confirm(api, "sess-admin", id, &key.fingerprint()).await;
        assert_eq!(r.status, 200, "{}", r.body);
    }
    (key, id)
}

#[tokio::test]
async fn runner_acceptor_a_runner_that_dials_links_with_its_pairing_and_state() {
    let api = Api::new().await;
    let fx = &api.fx;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let core = core_url(fx).await;
    let wrapt = wrapt_peer(fx).await;

    let (pending_key, pending) = claimed(&api, false, "198.51.100.51").await;
    let (link, _, state) = dial_in(
        &core,
        &pending_key,
        wrapt.clone(),
        &pending.to_string(),
        &[1],
    )
    .await
    .unwrap();
    assert_eq!(state, AcceptedState::Pending);
    assert!(echoes(&link, StreamKind::Control).await);
    assert!(matches!(
        link.open(StreamKind::Console).await,
        Err(OpenError::Forbidden)
    ));
    await_state(fx, pending, "connected").await;

    let (key, id) = claimed(&api, true, "198.51.100.52").await;
    let (link, _, state) = dial_in(&core, &key, wrapt.clone(), &id.to_string(), &[1])
        .await
        .unwrap();
    assert_eq!(state, AcceptedState::Confirmed);
    assert!(echoes(&link, StreamKind::ThreadCore).await);
    assert!(echoes(&link, StreamKind::Console).await);

    // The right key naming another machine's pairing is refused and the live link stays.
    let refused = dial_in(&core, &key, wrapt.clone(), &pending.to_string(), &[1])
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(
        matches!(refused, LinkError::Refused(Refusal::PairingUnknown)),
        "{refused:?}"
    );
    assert!(!link.is_closed());
    assert!(echoes(&link, StreamKind::Control).await);
    // A newer link of the same pairing replaces the older one.
    let (newer, _, _) = dial_in(&core, &key, wrapt, &id.to_string(), &[1])
        .await
        .unwrap();
    until("the older link was replaced", || async {
        link.is_closed().then_some(())
    })
    .await;
    assert!(echoes(&newer, StreamKind::Control).await);
    world.stop().await;
}

#[tokio::test]
async fn runner_acceptor_closes_an_unknown_key_and_a_wrapt_dials_key_without_an_answer() {
    let api = dials_api().await;
    let fx = &api.fx;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let core = core_url(fx).await;
    let wrapt = wrapt_peer(fx).await;

    let stranger = MachineKey::generate().unwrap();
    let refused = dial_in(
        &core,
        &stranger,
        wrapt.clone(),
        &Uuid::now_v7().to_string(),
        &[1],
    )
    .await
    .map(|_| ())
    .unwrap_err();
    assert!(
        !matches!(refused, LinkError::Refused(_)),
        "no answer is written: {refused:?}"
    );
    // The key of a `wrapt_dials` pairing is refused on the acceptor too.
    let dials = confirmed(&api).await;
    let refused = dial_in(&core, dials.key(), wrapt, &dials.id.to_string(), &[1])
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(!matches!(refused, LinkError::Refused(_)), "{refused:?}");
    world.stop().await;
}

#[tokio::test]
async fn runner_acceptor_tells_an_ended_pairing_once() {
    let api = Api::new().await;
    let fx = &api.fx;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let core = core_url(fx).await;
    let wrapt = wrapt_peer(fx).await;
    let (key, id) = claimed(&api, false, "198.51.100.53").await;
    assert_eq!(cancel(&api, id).await, 200);

    let refused = dial_in(&core, &key, wrapt.clone(), &id.to_string(), &[1])
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::PairingEnded {
                state: EndedState::Cancelled
            })
        ),
        "{refused:?}"
    );
    until("end_told_at", || async { told(fx, id).await.then_some(()) }).await;
    // Told once: the next attempt finds nothing.
    let refused = dial_in(&core, &key, wrapt, &id.to_string(), &[1])
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(
        matches!(refused, LinkError::Refused(Refusal::PairingUnknown)),
        "{refused:?}"
    );
    world.stop().await;
}

#[tokio::test]
async fn runner_acceptor_refuses_the_versions_it_does_not_speak() {
    let api = Api::new().await;
    let fx = &api.fx;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let core = core_url(fx).await;
    let wrapt = wrapt_peer(fx).await;
    let (key, id) = claimed(&api, true, "198.51.100.54").await;
    let refused = dial_in(&core, &key, wrapt, &id.to_string(), &[2])
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(
        matches!(
            refused,
            LinkError::Refused(Refusal::VersionUnsupported {
                update: UpdateSide::Wrapt,
                ..
            })
        ),
        "{refused:?}"
    );
    let detail = await_state(fx, id, "version_refused").await;
    assert_eq!(detail.as_deref(), Some("wrapt"));
    world.stop().await;
}

#[tokio::test]
async fn runner_acceptor_is_rate_limited_per_source_address() {
    let api = Api::new().await;
    let fx = &api.fx;
    let world = World::new().await;
    let _hub = world.hub(fx, &[1]).await;
    let app = || Router::new().nest("/api/internal", pairing_router(fx.deps.clone()));
    let mut statuses = Vec::new();
    for _ in 0..31 {
        let mut req = axum::http::Request::builder()
            .method("GET")
            .uri("/api/internal/runner-link/v1")
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::new(
                "198.51.100.77".parse().unwrap(),
                40_000,
            )));
        let res = tower::ServiceExt::oneshot(app(), req).await.unwrap();
        statuses.push(res.status().as_u16());
    }
    assert!(statuses[..30].iter().all(|s| *s != 429), "{statuses:?}");
    assert_eq!(statuses[30], 429, "{statuses:?}");
    // Another address is not affected.
    let mut req = axum::http::Request::builder()
        .method("GET")
        .uri("/api/internal/runner-link/v1")
        .body(axum::body::Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::new(
            "198.51.100.78".parse().unwrap(),
            40_000,
        )));
    let res = tower::ServiceExt::oneshot(app(), req).await.unwrap();
    assert_ne!(res.status().as_u16(), 429);
    world.stop().await;
}

#[tokio::test]
async fn runner_acceptor_without_a_hub_is_unavailable() {
    let api = Api::new().await;
    let fx = &api.fx;
    let mut req = axum::http::Request::builder()
        .method("GET")
        .uri("/api/internal/runner-link/v1")
        .header("connection", "upgrade")
        .header("upgrade", "wrapt-link")
        .body(axum::body::Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::new(
            "198.51.100.79".parse().unwrap(),
            40_000,
        )));
    let app = Router::new().nest("/api/internal", pairing_router(fx.deps.clone()));
    let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
    assert_eq!(res.status().as_u16(), 503);
}

#[test]
fn runner_acceptor_route_is_the_path_the_runner_dials() {
    assert_eq!(
        format!("/api/internal{}", wrapt_threads::sandbox::LINK_PATH),
        wrapt_runner_link::UPGRADE_PATH
    );
}

// --- the API's `link` object (T11) ------------------------------------------------------------

fn key_set(value: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

async fn profile_view(api: &Api, name: &str) -> serde_json::Value {
    let r = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runners/{name}",
            &format!("/api/v1/admin/runners/{name}"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.body
}

async fn listed(api: &Api) -> serde_json::Value {
    let r = api
        .call_as_session(
            "sess-admin",
            "GET",
            super::runner_pairing::PAIRINGS,
            super::runner_pairing::PAIRINGS,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.body["pairings"][0].clone()
}

#[tokio::test]
async fn runner_api_shows_the_link_of_a_link_pairing_and_nothing_for_others() {
    let api = dials_api().await;
    let fx = &api.fx;
    let p = paired(&api).await;
    sqlx::query("UPDATE threads.runner_pairing SET link_address = '192.0.2.10:8097' WHERE id = $1")
        .bind(p.id)
        .execute(fx.test.admin())
        .await
        .unwrap();

    let view = profile_view(&api, &p.profile).await;
    let link = &view["pairing"]["link"];
    assert_eq!(
        key_set(link),
        ["address", "changed_at", "direction", "state"],
        "{view}"
    );
    assert_eq!(link["direction"], "wrapt_dials");
    assert_eq!(link["state"], "waiting");
    assert_eq!(link["address"], "192.0.2.10:8097");
    assert!(link["changed_at"].is_string());
    let entry = listed(&api).await;
    assert_eq!(entry["link"], *link);

    // A version refusal names the side to update; other failures do not.
    sqlx::query(
        "UPDATE threads.runner_pairing SET link_state = 'version_refused', link_detail = 'wrapt'
         WHERE id = $1",
    )
    .bind(p.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let view = profile_view(&api, &p.profile).await;
    assert_eq!(view["pairing"]["link"]["state"], "version_refused");
    assert_eq!(view["pairing"]["link"]["update"], "wrapt");
    sqlx::query(
        "UPDATE threads.runner_pairing SET link_state = 'unreachable', link_detail = 'timeout'
         WHERE id = $1",
    )
    .bind(p.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let view = profile_view(&api, &p.profile).await;
    assert!(view["pairing"]["link"].get("update").is_none(), "{view}");

    // An OV4b pairing (no link direction) serializes exactly as before.
    sqlx::query(
        "UPDATE threads.runner_pairing SET link_direction = NULL, link_address = NULL,
         link_state = NULL, link_changed_at = NULL, link_detail = NULL WHERE id = $1",
    )
    .bind(p.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let view = profile_view(&api, &p.profile).await;
    assert_eq!(
        key_set(&view["pairing"]),
        ["confirmed_at", "fingerprint", "hostname", "id", "state"],
        "{view}"
    );
    let entry = listed(&api).await;
    assert!(entry.get("link").is_none(), "{entry}");
    assert!(!entry.to_string().contains("\"link"), "{entry}");
}

// --- a remote host adopted through the link ------------------------------------------------------

/// ADR-0092's remote host (a Mac socket path, the forward address, a static listed control plane
/// holding the lease, a suspended thread) is adopted through a `wrapt_dials` pairing: the old
/// controller is fenced out, the machine end polls over the link through the real guard after the
/// takeover window, and the suspended thread's resume command reaches it.
#[tokio::test]
async fn runner_hub_a_remote_host_profile_is_adopted_through_a_wrapt_dials_pairing() {
    const DAEMON: &str = "docker:remote-host";
    const OLD_HOST: &str = "unix:///Users/example/.wrapt/threads-remote/docker.sock";
    let api = dials_api().await;
    let fx = &api.fx;
    remote(fx, "remote", DAEMON).await;
    sqlx::query("UPDATE threads.runner_profile SET config = $1 WHERE name = 'remote'")
        .bind(json!({"host": OLD_HOST, "guest_core_host": "10.209.255.1"}))
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.live_as("remote", "static-control", Some("o1")).await;
    let [_running, suspended, _cold] = populate(fx, "remote").await;
    let refs = sandbox_refs(fx).await;
    let (_, _, identity, _) = profile_row(fx, "remote").await;
    assert_eq!(identity.as_deref(), Some(DAEMON));

    let mut metadata = meta();
    metadata.backend_identity = DAEMON.to_owned();
    let p = paired_with(&api, metadata.clone(), json!({"adopt": "remote"})).await;
    assert_eq!(p.profile, "remote");
    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);

    // The old controller is unbound at once.
    let old_poll = "/sandbox/commands?runner=remote&owner=o1";
    let (status, body) = listed_as(fx, "static-control", "GET", old_poll, None).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], "runner_not_bound");
    assert_eq!(body["profile"], "remote");

    // Wrapt dials the machine end, which speaks for the pairing.
    let world = World {
        sandbox: sandbox_of(fx, &p).await,
        app: sandbox_app_of(fx, &p),
        console: fixed_echo().await,
        clock: TestClock::new(),
        handles: Mutex::new(Vec::new()),
    };
    let wrapt = wrapt_peer(fx).await;
    let end = MachineEnd::start(link_key_of(p.key()), wrapt, p.id, &[1]).await;
    point_at(fx, p.id, end.addr).await;
    let _hub = world.hub(fx, &[1]).await;
    let (link, state) = end.next_link().await;
    assert_eq!(state, AcceptedState::Confirmed);
    await_state(fx, p.id, "connected").await;

    let poll = "/sandbox/commands?runner=remote&owner=n1";
    let over_link = |uri: String| {
        let signed = proof(fx, p.key(), "GET", &uri);
        format!(
            "GET /api/internal{uri} HTTP/1.1\r\nhost: wrapt.example\r\nwrapt-runner-proof: {signed}\r\nconnection: close\r\n\r\n"
        )
    };
    // Inside the takeover window the lease still belongs to the old controller.
    let (status, text) = http_over(&link, StreamKind::Control, &over_link(poll.to_owned())).await;
    assert_eq!(status, 409, "{text}");
    assert!(text.contains("runner_owned"), "{text}");

    // After the window (the same hook OV4b's adoption test uses; no sleeping) the machine end
    // takes the lease over the link.
    let window = i64::try_from(wrapt_threads::runner::MAX_OPERATION.as_secs()).unwrap();
    set_expiry(fx, "remote", -window - 5).await;
    let (_, old_epoch) = lease(fx, "remote").await;
    let (status, text) = http_over(&link, StreamKind::Control, &over_link(poll.to_owned())).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(lease(fx, "remote").await.0, "n1");
    assert!(lease(fx, "remote").await.1 > old_epoch);

    // The profile keeps its name and backend identity; host and core address are the machine's.
    assert_eq!(sandbox_refs(fx).await, refs);
    let (enabled, config, after_identity, _) = profile_row(fx, "remote").await;
    assert!(enabled);
    assert_eq!(after_identity, identity);
    assert_eq!(config["host"], metadata.docker_host);
    assert_ne!(config["host"], OLD_HOST);
    assert_eq!(config["guest_core_url"], "http://10.209.255.1:8081");
    assert!(config.get("guest_core_host").is_none(), "{config}");

    // The suspended thread's resume command reaches the machine end over the link.
    fx.service
        .resume(&fx.cx(member(1)), &suspended, None)
        .await
        .unwrap();
    let (status, text) = http_over(&link, StreamKind::Control, &over_link(poll.to_owned())).await;
    assert_eq!(status, 200, "{text}");
    let sandbox = format!("th-{}", number_of(&suspended));
    let body: serde_json::Value =
        serde_json::from_str(text.split_once("\r\n\r\n").map_or("", |(_, b)| b)).unwrap();
    assert!(
        body["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["sandbox"] == sandbox && c["desired"] == "running"),
        "{text}"
    );
    world.stop().await;
}
