//! OV4g H (plan D8, task 14): the way back. A Wrapt on a server moves to a computer: the computer
//! dials the server and the server runs the move protocol over that connection.
//!
//! The server is the source world served on a real loopback listener; the computer is a target
//! whose restore is the real pipeline, dialing through a TCP forwarder the test can cut, hold shut
//! and point at another server (the moved one). A fault on the computer's router loses the answer
//! of one request, or drops the request itself, exactly once.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use jiff::SignedDuration;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;
use wrapt_app::relocation::reverse::dial_loop;
use wrapt_app::relocation::serve::{RestartSignal, serve_moved};
use wrapt_app::relocation::target::services_for;
use wrapt_relocation::client::{ClientError, Transport, TransportFactory};
use wrapt_relocation::crypto::{SetupKey, b64_encode};
use wrapt_relocation::reverse::{DialTuning, Dials, HubTuning, ReverseHub};
use wrapt_relocation_api::protocol::{HEADER_REVERSE_RENDEZVOUS, REVERSE_PATH};

use crate::mv::{Dst, pg_bin};
use crate::rig::{FlakyWire, Rig};
use crate::support::realtime::{free_addr, wait_for};
use crate::support::{TOM, body_json, send};
use crate::tgt::Target;

const MOVE: &str = "/api/v1/admin/move";
const AWAIT: &str = "/api/v1/admin/move/target:await";
const MOVE_IN: &str = "/auth/setup/move-in";

/// The computer's dialer paces: fast, but not a busy loop.
const DIAL: DialTuning = DialTuning {
    redial: Duration::from_millis(100),
    poll: Duration::from_millis(50),
    dial_timeout: Duration::from_secs(3),
    drain: Duration::from_millis(500),
};

/// The hub of the server waits this long for a dial before a request fails as unreachable (the
/// production wait is 60 s).
const HUB: HubTuning = HubTuning {
    no_connection_wait: Duration::from_millis(400),
    request_timeout: Duration::from_secs(10),
};

// ------------------------------------------------------------------ the network between them

/// A TCP forwarder: what the computer dials. It can cut every connection, refuse new ones and be
/// pointed at another server.
struct Net {
    upstream: Mutex<SocketAddr>,
    blocked: AtomicBool,
    accepted: AtomicUsize,
    pipes: Mutex<Vec<AbortHandle>>,
}

impl Net {
    async fn start(upstream: SocketAddr) -> (Arc<Self>, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let net = Arc::new(Self {
            upstream: Mutex::new(upstream),
            blocked: AtomicBool::new(false),
            accepted: AtomicUsize::new(0),
            pipes: Mutex::new(Vec::new()),
        });
        let accept = net.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut down, _)) = listener.accept().await else {
                    return;
                };
                if accept.blocked.load(Ordering::SeqCst) {
                    drop(down);
                    continue;
                }
                accept.accepted.fetch_add(1, Ordering::SeqCst);
                let to = *accept.upstream.lock().unwrap();
                let pipe = tokio::spawn(async move {
                    if let Ok(mut up) = TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut down, &mut up).await;
                    }
                });
                accept.pipes.lock().unwrap().push(pipe.abort_handle());
            }
        });
        (net, addr)
    }

    /// Cuts every connection that is open now.
    fn sever(&self) {
        for pipe in self.pipes.lock().unwrap().drain(..) {
            pipe.abort();
        }
    }

    fn block(&self, on: bool) {
        self.blocked.store(on, Ordering::SeqCst);
    }

    fn point_at(&self, upstream: SocketAddr) {
        *self.upstream.lock().unwrap() = upstream;
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

/// What the computer's router does to one request, once.
enum Fault {
    /// The request is applied, its answer never leaves and the connection is cut.
    LoseAnswer,
    /// The connection is cut before the request is applied.
    DropRequest,
}

struct Faults {
    net: Arc<Net>,
    once: Mutex<Option<(String, Fault)>>,
}

impl Faults {
    fn armed(&self) -> bool {
        self.once.lock().unwrap().is_some()
    }
}

async fn fault_layer(State(faults): State<Arc<Faults>>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let hit = {
        let mut once = faults.once.lock().unwrap();
        match once.as_ref() {
            Some((fragment, _)) if path.contains(fragment.as_str()) => once.take(),
            _ => None,
        }
    };
    match hit {
        // The answer is written to a connection that is gone; the wait lets the server side see
        // it go before the handler ends.
        Some((_, Fault::DropRequest)) => {
            faults.net.sever();
            tokio::time::sleep(Duration::from_millis(300)).await;
            Response::new(Body::empty())
        }
        Some((_, Fault::LoseAnswer)) => {
            let applied = next.run(request).await;
            faults.net.sever();
            tokio::time::sleep(Duration::from_millis(300)).await;
            applied
        }
        None => next.run(request).await,
    }
}

pub async fn serve_http(app: wrapt_http::HttpApp) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    addr
}

// ------------------------------------------------------------------ the two worlds

/// The server (a source world), the computer (a target) and the way between them.
struct Rev {
    rig: Rig,
    net: Arc<Net>,
    faults: Arc<Faults>,
    /// Where the computer dials.
    wire: String,
    token: CancellationToken,
    dialer: Option<JoinHandle<()>>,
}

impl Rev {
    async fn new(bin: &str) -> Self {
        Self::with(bin, &[]).await
    }

    async fn with(bin: &str, source: &[(&str, &str)]) -> Self {
        let dst = Dst::new(bin, &[]).await;
        Self::over(Rig::reverse(bin, source, dst, HUB).await).await
    }

    async fn over(rig: Rig) -> Self {
        let source_addr = serve_http(rig.w.http.clone()).await;
        let (net, addr) = Net::start(source_addr).await;
        Self {
            faults: Arc::new(Faults {
                net: net.clone(),
                once: Mutex::new(None),
            }),
            rig,
            net,
            wire: format!("http://{addr}"),
            token: CancellationToken::new(),
            dialer: None,
        }
    }

    /// The computer's dialer, as a process that has just started runs it.
    fn start_dialer(&mut self) {
        self.stop_dialer();
        let app = &self.rig.dst.t.app;
        let router = wrapt_relocation::protocol::router(services_for(app)).layer(
            axum::middleware::from_fn_with_state(self.faults.clone(), fault_layer),
        );
        let dials = Dials::new(app.platform.db.clone(), app.platform.clock.clone());
        let kick = app.platform.move_hooks.dial_kick.clone();
        self.token = CancellationToken::new();
        self.dialer = Some(tokio::spawn(dial_loop(
            dials,
            router,
            kick,
            self.token.clone(),
            DIAL,
        )));
    }

    fn stop_dialer(&mut self) {
        self.token.cancel();
        if let Some(handle) = self.dialer.take() {
            handle.abort();
        }
    }

    /// A request to the computer as its own browser makes it (`peer` is the client address).
    async fn computer(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        peer: &str,
    ) -> (StatusCode, Value) {
        let app = self.rig.dst.wire.0.lock().unwrap().clone();
        computer_call(&app, method, path, body, peer).await
    }

    /// "Bring Wrapt back from a server": the computer issues its code and dials.
    async fn move_in(&mut self) -> String {
        let (status, body) = self
            .computer(
                "POST",
                MOVE_IN,
                Some(json!({"source": self.wire})),
                "127.0.0.1",
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        self.start_dialer();
        body["code"].as_str().unwrap().to_owned()
    }

    async fn await_code(&self, code: &str) -> (StatusCode, Value) {
        self.rig.post(AWAIT, Some(json!({"code": code}))).await
    }

    /// The code, the wait and the first dial: the move is a draft.
    async fn connect(&mut self) -> Value {
        let code = self.move_in().await;
        let (status, body) = self.await_code(&code).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        self.rig.until(&["draft"]).await
    }

    async fn dial_view(&self) -> Value {
        let (status, body) = self.computer("GET", MOVE_IN, None, "127.0.0.1").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn dial_state(&self) -> String {
        self.dial_view().await["state"].as_str().unwrap().to_owned()
    }

    /// The dialer as the setup entry would show it, read from the database: a committed
    /// computer has finished setup, so its entry is gone.
    async fn dial_view_db(&self) -> wrapt_relocation::reverse::DialView {
        let app = &self.rig.dst.t.app;
        Dials::new(app.platform.db.clone(), app.platform.clock.clone())
            .view()
            .await
            .unwrap()
            .expect("a dial was made")
    }

    async fn start(&self) {
        let (status, body) = self.rig.post("/api/v1/admin/move:start", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn computer_scalar<T>(&self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.rig.dst.t.test.admin())
            .await
            .unwrap()
    }

    async fn source_scalar<T>(&self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.rig.w.t.test.admin())
            .await
            .unwrap()
    }

    /// Polls `check` (bounded) until it holds.
    async fn eventually<F, Fut>(&self, what: &str, check: F)
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        for _ in 0..400 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never happened: {what}");
    }

    /// The moved server the source becomes: a process over the source's database that serves the
    /// moved answers and the reverse route, with its own hub. The network is pointed at it.
    async fn start_moved_server(&self) -> (CancellationToken, JoinHandle<Result<(), String>>) {
        self.start_moved_server_over(Arc::new(self.rig.transports()))
            .await
    }

    /// As [`start_moved_server`](Self::start_moved_server), with the way to the other `servers`.
    async fn start_moved_server_over(
        &self,
        servers: Arc<dyn TransportFactory>,
    ) -> (CancellationToken, JoinHandle<Result<(), String>>) {
        let listen = free_addr();
        let mut cfg = crate::support::config(
            &self.rig.w.t.test,
            &[("WRAPT__SERVER__LISTEN", &listen.to_string())],
        );
        let state = wrapt_app::relocation::startup::prepare(&mut cfg)
            .await
            .unwrap();
        let mut runtime = wrapt_app::relocation::serve::MiniRuntime::open(&mut cfg)
            .await
            .unwrap();
        // The moved process runs on the test's clock, like everything else in the rig.
        runtime.clock = self.rig.w.t.clock.clone();
        let hub = Arc::new(ReverseHub::new(HUB));
        let tasks = self.rig.moved_tasks_reverse(hub, servers);
        let token = CancellationToken::new();
        let restart = RestartSignal::new(token.clone());
        let to = state.moved_to.clone();
        let shutdown = token.clone();
        let handle =
            tokio::spawn(
                async move { serve_moved(&cfg, runtime, to, &tasks, restart, shutdown).await },
            );
        wait_for(listen).await;
        // The old process is over: what it held open goes with it.
        self.net.point_at(listen);
        self.net.sever();
        (token, handle)
    }

    /// The computer is out of reach, and the administrator cancels the move to it.
    async fn cancel_while_away(&self) {
        self.net.block(true);
        self.net.sever();
        let (status, body) = self.rig.post("/api/v1/admin/move:cancel", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["attempt"]["state"], "cancelled", "{body}");
        assert_eq!(self.rig.dst.receive().await.0, "claimed");
    }

    /// Another computer dials with `code`, and never answers. What the server sends it.
    async fn another_computer(&self, code: &str) -> Arc<Mutex<Vec<u8>>> {
        let to = *self.net.upstream.lock().unwrap();
        let mut stream = TcpStream::connect(to).await.unwrap();
        let dial = format!(
            "GET {REVERSE_PATH} HTTP/1.1\r\nhost: localhost\r\nconnection: upgrade\r\n\
             upgrade: wrapt-move\r\n{HEADER_REVERSE_RENDEZVOUS}: {}\r\n\r\n",
            rendezvous_of(code)
        );
        stream.write_all(dial.as_bytes()).await.unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hears = heard.clone();
        tokio::spawn(async move {
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = stream.read(&mut buffer).await {
                hears.lock().unwrap().extend_from_slice(&buffer[..n]);
            }
        });
        heard
    }
}

/// Whether `heard` has a request with `path` in it.
fn heard(heard: &Mutex<Vec<u8>>, path: &str) -> bool {
    String::from_utf8_lossy(&heard.lock().unwrap()).contains(path)
}

/// Several servers with an address of their own, each with its own network.
struct Servers(Vec<(&'static str, FlakyWire)>);

impl TransportFactory for Servers {
    fn transport(&self, address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        let found = self.0.iter().find(|(origin, _)| address == *origin);
        let (_, wire) = found.unwrap_or_else(|| panic!("nobody is at {address}"));
        Ok(Arc::new(wire.clone()))
    }
}

impl Drop for Rev {
    fn drop(&mut self) {
        self.token.cancel();
        if let Some(handle) = self.dialer.take() {
            handle.abort();
        }
    }
}

/// A request to `app` as the computer's own browser makes it from `peer`.
async fn computer_call(
    app: &wrapt_http::HttpApp,
    method: &str,
    path: &str,
    body: Option<Value>,
    peer: &str,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "localhost:5173");
    if method != "GET" {
        request = request.header(header::ORIGIN, "http://localhost:5173");
    }
    let request = match body {
        Some(value) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = send(app, request, Some(peer)).await;
    let status = response.status();
    (status, body_json(response).await)
}

/// A dial as a computer makes it, without the upgrade: what the server answers to `rendezvous`.
async fn dial_answer(rig: &Rig, rendezvous: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(REVERSE_PATH)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, "wrapt-move")
        .header(HEADER_REVERSE_RENDEZVOUS, rendezvous)
        .body(Body::empty())
        .unwrap();
    let response = send(&rig.w.http, request, Some("203.0.113.9")).await;
    let status = response.status();
    (status, body_json(response).await)
}

fn rendezvous_of(code: &str) -> String {
    b64_encode(&SetupKey::from_token(code).rendezvous())
}

// ------------------------------------------------------------------ the connection

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_dials_with_its_code_is_connected_and_the_move_is_a_draft_via_reverse() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    let code = rev.move_in().await;

    // Nobody waits for the code yet: the computer says so, and goes on dialing.
    rev.eventually(
        "the computer notes that the server is not waiting",
        || async {
            rev.dial_view().await["last_error"]
                .as_str()
                .is_some_and(|e| e.contains("not waiting"))
        },
    )
    .await;
    assert_eq!(rev.dial_state().await, "dialing");
    assert_eq!(rev.rig.state().await, "none");

    // The administrator pastes the code: the next dial is claimed, `hello` and `claim` run over
    // it, and the attempt is a draft that reaches its target over the computer's connection.
    let (status, body) = rev.await_code(&code).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The computer is already dialing, so the claim may have started by the time this answers.
    assert!(
        ["waiting", "connecting"].contains(&body["awaiting"]["state"].as_str().unwrap()),
        "{body}"
    );
    let view = rev.rig.until(&["draft"]).await;
    assert_eq!(view["attempt"]["target"]["via"], "reverse", "{view}");
    assert_eq!(
        view["attempt"]["target"]["address"], "http://localhost:5173",
        "the page names the computer's own address: {view}"
    );
    let (status, awaiting) = rev.rig.get(AWAIT).await;
    assert_eq!(status, StatusCode::OK, "{awaiting}");
    assert_eq!(awaiting["state"], "connected", "{awaiting}");
    let via: String = rev
        .source_scalar("SELECT via FROM relocation.attempt")
        .await;
    assert_eq!(via, "reverse");
    // The computer holds the claim, and says it receives.
    let received: String = rev
        .computer_scalar("SELECT via FROM relocation.receive")
        .await;
    assert_eq!(received, "reverse");
    rev.eventually("the computer shows that it receives", || async {
        rev.dial_state().await == "receiving"
    })
    .await;
    let audited: i64 = rev
        .source_scalar("SELECT count(*) FROM audit.entry WHERE action = 'move.reverse_awaited'")
        .await;
    assert_eq!(audited, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rendezvous_the_server_does_not_know_is_answered_with_a_404_and_writes_nothing() {
    let Some(bin) = pg_bin() else { return };
    let rev = Rev::new(&bin).await;
    // A wait for another code is live: it must not be touched by a stranger's dial.
    let (status, body) = rev.await_code("wsetup_the-code-the-server-waits-for").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let counts = || async {
        let mut all = Vec::new();
        for table in [
            "relocation.reverse_wait",
            "relocation.attempt",
            "relocation.receive",
            "relocation.attempt_event",
            "audit.entry",
        ] {
            let n: i64 = rev
                .source_scalar(&format!("SELECT count(*) FROM {table}"))
                .await;
            all.push(n);
        }
        let state: String = rev
            .source_scalar("SELECT state FROM relocation.reverse_wait")
            .await;
        (all, state)
    };
    let before = counts().await;
    for wrong in [
        rendezvous_of("wsetup_another-code"),
        "not base64!".to_owned(),
        b64_encode(&[7u8; 5]),
        String::new(),
    ] {
        let (status, body) = dial_answer(&rev.rig, &wrong).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{wrong}: {body}");
        assert_eq!(body["error"], "not_found");
    }
    assert_eq!(counts().await, before, "nothing was written");
    assert_eq!(before.1, "waiting");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_wait_answers_move_reverse_expired_to_the_admin_and_to_the_computers_dial() {
    let Some(bin) = pg_bin() else { return };
    let rev = Rev::new(&bin).await;
    let code = "wsetup_a-code-that-nobody-dials-in-time";
    let (status, body) = rev.await_code(code).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rev.rig.w.t.clock.advance(SignedDuration::from_mins(16));
    let maya = rev.rig.maya_again().await;

    let (status, body) = rev.rig.call_as(&maya, "GET", AWAIT, None).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "move_reverse_expired", "{body}");
    let (status, body) = dial_answer(&rev.rig, &rendezvous_of(code)).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["error"], "move_reverse_expired", "{body}");
    // The page reads it as an expired wait, not as a move.
    let (status, view) = rev.rig.call_as(&maya, "GET", MOVE, None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["awaiting"]["state"], "expired", "{view}");
    assert!(view["attempt"].is_null(), "{view}");
    assert_eq!(rev.rig.state().await, "none");
}

// ------------------------------------------------------------------ an interrupted claim

impl Rev {
    /// The computer's code, issued without starting its dialer yet.
    async fn issue_code_without_dialing(&self) -> String {
        let (status, body) = self
            .computer(
                "POST",
                MOVE_IN,
                Some(json!({"source": self.wire})),
                "127.0.0.1",
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["code"].as_str().unwrap().to_owned()
    }

    async fn wait_row(&self) -> (String, Option<String>, Option<String>) {
        sqlx::query_as("SELECT state, attempt_id::text, last_error FROM relocation.reverse_wait")
            .fetch_one(self.rig.w.t.test.admin())
            .await
            .unwrap()
    }

    /// What a process that died during the claim leaves: the wait in `claiming`.
    async fn interrupt_claim(&self) {
        sqlx::query("UPDATE relocation.reverse_wait SET state = 'claiming', attempt_id = NULL")
            .execute(self.rig.w.t.test.admin())
            .await
            .unwrap();
    }

    async fn recover_waits(&self) -> usize {
        self.rig
            .w
            .t
            .app
            .platform
            .recover_reverse_waits()
            .await
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_cut_short_before_any_attempt_is_claimed_again_by_the_next_dial() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    let code = rev.issue_code_without_dialing().await;
    let (status, body) = rev.await_code(&code).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The process stopped after the claim began and before anything was recorded.
    rev.interrupt_claim().await;
    assert_eq!(rev.recover_waits().await, 1);
    assert_eq!(rev.wait_row().await.0, "waiting");
    // The next dial claims it and the move is a draft.
    rev.start_dialer();
    rev.rig.until(&["draft"]).await;
    assert_eq!(rev.wait_row().await.0, "attached");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_cut_short_after_the_draft_was_made_attaches_that_draft() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    let attempt = rev.rig.attempt_id().await.to_string();
    // The process stopped between the draft and the attach.
    rev.interrupt_claim().await;
    assert_eq!(rev.recover_waits().await, 1);
    let (state, attached, _) = rev.wait_row().await;
    assert_eq!(state, "attached");
    assert_eq!(attached.as_deref(), Some(attempt.as_str()));
    // Nothing else is left to recover.
    assert_eq!(rev.recover_waits().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_cut_short_that_ran_out_ends_as_failed_not_stuck() {
    let Some(bin) = pg_bin() else { return };
    let rev = Rev::new(&bin).await;
    let (status, body) = rev
        .await_code("wsetup_a-code-whose-claim-was-cut-short")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rev.interrupt_claim().await;
    rev.rig.w.t.clock.advance(SignedDuration::from_mins(16));
    assert_eq!(rev.recover_waits().await, 1);
    let (state, _, error) = rev.wait_row().await;
    assert_eq!(state, "failed");
    assert!(error.is_some_and(|e| !e.is_empty()));
    let (status, awaiting) = rev.rig.get(AWAIT).await;
    assert_eq!(status, StatusCode::OK, "{awaiting}");
    assert_eq!(awaiting["state"], "failed", "{awaiting}");
}

// ------------------------------------------------------------------ over the connection

/// What a server before the source proof stored when the administrator pasted `code`: the
/// rendezvous hashed and `K` sealed as `reverse-key` (plan `2026-12-14-move-key-verifier` D5).
async fn insert_wait_made_before_the_proof(rev: &Rev, code: &str) {
    use wrapt_core::time::Clock as _;
    let id = uuid::Uuid::now_v7();
    let k = SetupKey::from_token(code);
    let attempts = rev.rig.w.t.app.platform.move_attempts();
    let sealed = attempts
        .sealer()
        .unwrap()
        .seal(
            "reverse-key",
            "relocation.reverse_wait",
            &id.to_string(),
            &k.to_bytes(),
        )
        .unwrap();
    let now = rev.rig.w.t.clock.now();
    sqlx::query(
        "INSERT INTO relocation.reverse_wait (id, rendezvous_hash, key_sealed, key_nonce, state, \
         created_by, created_at, expires_at, updated_at) \
         VALUES ($1, $2, $3, $4, 'waiting', $5, $6, $6 + interval '15 minutes', $6)",
    )
    .bind(id)
    .bind(wrapt_relocation::crypto::sha256(&k.rendezvous()).to_vec())
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .bind(crate::support::MAYA.as_uuid())
    .bind(now)
    .execute(rev.rig.w.t.test.admin())
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_made_before_the_update_turns_the_dial_away_and_the_code_pasted_again_connects() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    let code = rev.issue_code_without_dialing().await;
    insert_wait_made_before_the_proof(&rev, &code).await;

    // The computer dials: the wait holds only `K`, which cannot prove the code, so it fails with
    // a sentence and the dial is turned away (not upgraded), so the computer goes on dialing.
    rev.start_dialer();
    rev.eventually("the old wait fails", || async {
        rev.wait_row().await.0 == "failed"
    })
    .await;
    let (_, _, error) = rev.wait_row().await;
    assert_eq!(error.as_deref(), Some(wrapt_relocation::reverse::OLD_WAIT));
    let (status, awaiting) = rev.rig.get(AWAIT).await;
    assert_eq!(status, StatusCode::OK, "{awaiting}");
    assert_eq!(awaiting["state"], "failed", "{awaiting}");
    assert_eq!(
        awaiting["error"],
        wrapt_relocation::reverse::OLD_WAIT,
        "{awaiting}"
    );
    rev.eventually("the computer goes on dialing", || async {
        let view = rev.dial_view().await;
        view["state"] == "dialing"
            && view["last_error"]
                .as_str()
                .is_some_and(|e| e.contains("not waiting"))
    })
    .await;
    assert_eq!(rev.rig.state().await, "none");

    // The administrator pastes the same code again: the same running dialer is claimed.
    let (status, body) = rev.await_code(&code).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rev.rig.until(&["draft"]).await;
    assert_eq!(view["attempt"]["target"]["via"], "reverse", "{view}");
    rev.eventually("the computer shows that it receives", || async {
        rev.dial_state().await == "receiving"
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drop_during_the_upload_resumes_after_the_computer_dials_again() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    // The first part reaches the computer and its answer never comes back: the connection is cut.
    *rev.faults.once.lock().unwrap() = Some(("/parts/".to_owned(), Fault::LoseAnswer));
    let dials = rev.net.accepted();
    rev.start().await;
    let view = rev.rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
    assert!(!rev.faults.armed(), "the fault was used");
    assert!(
        rev.net.accepted() > dials,
        "the computer dialed again after the drop"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_connection_a_request_fails_as_unreachable_and_retry_works_after_the_redial() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    // The computer is out of reach: every request waits for a dial for the hub's wait and then
    // fails as unreachable; the upload step fails.
    rev.net.block(true);
    rev.net.sever();
    rev.start().await;
    let view = rev.rig.until(&["failed"]).await;
    assert_eq!(view["attempt"]["failure"]["step"], "upload", "{view}");
    // The computer is back: it dials again, and Retry runs the move to the end.
    rev.net.block(false);
    let dials = rev.net.accepted();
    rev.eventually("the computer dials again", || async {
        rev.net.accepted() > dials
    })
    .await;
    let (status, body) = rev.rig.post("/api/v1/admin/move:retry", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rev.rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_was_away_at_the_cancel_dials_again_and_is_released() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    rev.cancel_while_away().await;
    // The computer is back: its dial is still answered, so it can be told.
    rev.net.block(false);
    rev.rig.released().await;
    rev.eventually("the dial stops", || async {
        rev.dial_state().await == "stopped"
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_was_away_at_the_cancel_is_released_although_another_one_is_awaited() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    rev.cancel_while_away().await;
    // The administrator pastes the code of another computer, which never dials.
    let (status, body) = rev.await_code("wsetup_another-fictional-code").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The first computer is back. The word does not get through the first time: it dials again.
    *rev.faults.once.lock().unwrap() = Some((":discard".to_owned(), Fault::DropRequest));
    rev.net.block(false);
    rev.rig.released().await;
    assert!(!rev.faults.armed(), "the fault was used");
    rev.eventually("the dial stops", || async {
        rev.dial_state().await == "stopped"
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_is_released_over_its_own_connection_while_another_one_is_connected() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    rev.cancel_while_away().await;
    let code = "wsetup_another-fictional-code";
    let (status, body) = rev.await_code(code).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let other = rev.another_computer(code).await;
    rev.eventually("the other computer is greeted", || async {
        heard(&other, "/hello")
    })
    .await;
    rev.net.block(false);
    rev.rig.released().await;
    assert!(
        !heard(&other, ":discard"),
        "the other computer is not told about a move that is not its own"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_whose_answer_to_the_release_was_lost_is_not_asked_for_ever() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    *rev.faults.once.lock().unwrap() = Some((":discard".to_owned(), Fault::LoseAnswer));
    let (status, body) = rev.rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // It let go, so it does not dial any more, and this Wrapt does not know that.
    rev.eventually("the dial stops", || async {
        rev.dial_state().await == "stopped"
    })
    .await;
    assert!(!rev.faults.armed(), "the fault was used");
    assert_eq!(rev.rig.dst.receive().await.0, "released");
    let platform = rev.rig.w.t.app.platform.clone();
    let asked = async || platform.move_attempts().releases_pending().await.unwrap();
    assert!(asked().await.is_empty(), "nobody is asked");
    // Nor after a restart.
    platform.recover_move_attempts().await.unwrap();
    assert!(asked().await.is_empty(), "nobody is asked");
    // The computer can be moved to again.
    rev.rig.dst.t.clock.advance(SignedDuration::from_mins(5));
    rev.connect().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_moved_goes_on_telling_the_targets_of_earlier_cancelled_moves() {
    const OFF: &str = "https://off.example";
    const NEW: &str = "https://new.example";
    let Some(bin) = pg_bin() else { return };
    let at = async |origin: &str| {
        Dst::new(
            &bin,
            &[
                ("WRAPT__IDENTITY__PUBLIC_ORIGIN", origin),
                ("WRAPT__HTTP__APP_ORIGIN", origin),
            ],
        )
        .await
    };
    let (off, new) = (at(OFF).await, at(NEW).await);
    let wire = |dst: &Dst| FlakyWire {
        inner: dst.wire.clone(),
        faults: Arc::default(),
    };
    let (to_off, to_new) = (wire(&off), wire(&new));
    let down = to_off.faults.clone();
    let servers = Arc::new(Servers(vec![(OFF, to_off), (NEW, to_new)]));
    let computer = Dst::new(&bin, &[]).await;
    let transports = servers.clone();
    let rig = Rig::hooked(&bin, &[], computer, move |hooks| {
        hooks.reverse = Arc::new(ReverseHub::new(HUB));
        hooks.allow_loopback_source = true;
        hooks.transports = transports;
        // The old process asks once: what is told later, the moved server told.
        hooks.tuning.moved.commit_base = Duration::from_secs(3600);
        hooks.tuning.moved.commit_max = Duration::from_secs(3600);
    })
    .await;
    let mut rev = Rev::over(rig).await;
    let connect = async |rev: &Rev, origin: &str, code: &str| {
        let link = format!("{origin}/setup#token={code}");
        let path = "/api/v1/admin/move/target:connect";
        let (status, body) = rev.rig.post(path, Some(json!({"setup_link": link}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    };

    // A move to a computer and one to a server are cancelled while they are off.
    rev.connect().await;
    rev.cancel_while_away().await;
    connect(&rev, OFF, &off.code).await;
    down.down.store(true, Ordering::SeqCst);
    let (status, body) = rev.rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(off.receive().await.0, "claimed");
    // The move to a third one succeeds.
    connect(&rev, NEW, &new.code).await;
    rev.start().await;
    let view = rev.rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
    rev.rig.switch(true).await;

    let (token, handle) = rev.start_moved_server_over(servers).await;
    down.down.store(false, Ordering::SeqCst);
    rev.net.block(false);
    rev.eventually("the server let go", || async {
        off.receive().await.0 == "released"
    })
    .await;
    rev.eventually("the computer let go", || async {
        rev.rig.dst.receive().await.0 == "released"
    })
    .await;
    rev.eventually("the moved server knows", || async {
        rev.source_scalar::<i64>(
            "SELECT count(*) FROM relocation.attempt WHERE target_release_pending",
        )
        .await
            == 0
    })
    .await;
    assert_eq!(new.receive().await.0, "committed");
    token.cancel();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_dial_after_a_cancelled_move_back_is_not_stopped_by_the_old_release() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    // The administrator cancels: the computer's receive is released, and its dial stops.
    let (status, body) = rev.rig.post("/api/v1/admin/move:cancel", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rev.eventually("the old dial stops", || async {
        rev.dial_state().await == "stopped"
    })
    .await;
    rev.rig.released().await;

    // The next attempt, some time later: a new code, a new dial. The old release is not about it.
    rev.rig.dst.t.clock.advance(SignedDuration::from_mins(5));
    let code = rev.move_in().await;
    rev.eventually("the new dial reaches the server", || async {
        rev.dial_view().await["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("not waiting"))
    })
    .await;
    assert_eq!(rev.dial_state().await, "dialing");
    let (status, body) = rev.await_code(&code).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = rev.rig.until(&["draft"]).await;
    assert_eq!(view["attempt"]["target"]["via"], "reverse", "{view}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fenced_computer_keeps_dialing_after_a_restart() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    rev.connect().await;
    // The claim restarted the computer into its fenced mode: a new process over the same
    // database. The dial is kept in the database, so the new process dials at once.
    rev.stop_dialer();
    rev.rig.dst.restart().await;
    rev.net.sever();
    rev.start_dialer();
    rev.start().await;
    let view = rev.rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
    // The restored copy has finished setup: its entry is gone, the database says where it stands.
    assert_eq!(rev.dial_view_db().await.state.as_str(), "ready");
}

// ------------------------------------------------------------------ after the switch

/// The switch with one fault on the computer's way, and what the moved server does next.
async fn switched_with(rev: &mut Rev, fault: Fault) {
    rev.connect().await;
    rev.start().await;
    let view = rev.rig.until(&["ready", "failed"]).await;
    assert_eq!(view["attempt"]["state"], "ready", "{view}");
    *rev.faults.once.lock().unwrap() = Some((":commit".to_owned(), fault));
    let moved = rev.rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], false, "{moved}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_settlement_after_the_loops_own_commit_is_sent_again() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    // The switch's own commit never reaches the computer: the connection is cut first.
    switched_with(&mut rev, Fault::DropRequest).await;
    let state: String = rev
        .computer_scalar("SELECT state FROM relocation.receive")
        .await;
    assert_eq!(state, "ready", "the computer has not committed yet");
    // The old process is gone; the moved one answers at the same address, and the computer dials
    // it. The moved server's loop sends the commit and it is acknowledged, but the first
    // settlement request is cut before the computer applies it.
    *rev.faults.once.lock().unwrap() = Some((":settled".to_owned(), Fault::DropRequest));
    let (token, handle) = rev.start_moved_server().await;
    rev.eventually("the source recorded the acknowledgement", || async {
        rev.source_scalar::<bool>("SELECT commit_acked_at IS NOT NULL FROM relocation.instance")
            .await
    })
    .await;
    // The loop does not stop after the failed settlement: it sends it again.
    rev.eventually("the computer recorded the settlement", || async {
        rev.computer_scalar::<bool>("SELECT settled_at IS NOT NULL FROM relocation.receive")
            .await
    })
    .await;
    assert!(!rev.faults.armed(), "the fault was used");
    rev.eventually("the source recorded the settlement", || async {
        rev.source_scalar::<bool>(
            "SELECT EXISTS (SELECT 1 FROM relocation.attempt_event WHERE kind = 'settled')",
        )
        .await
    })
    .await;
    token.cancel();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_commit_answer_then_a_restart_of_the_committed_computer_ends_only_with_the_settlement()
 {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    // The computer commits and the answer is lost: the source does not know it committed.
    switched_with(&mut rev, Fault::LoseAnswer).await;
    let state: String = rev
        .computer_scalar("SELECT state FROM relocation.receive")
        .await;
    assert_eq!(state, "committed");

    // The computer restarts in its normal mode and keeps dialing: nothing has settled. The moved
    // server is not there yet.
    rev.net.block(true);
    rev.net.sever();
    rev.stop_dialer();
    rev.rig.dst.restart_after_move().await;
    rev.start_dialer();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let stopped: String = rev
        .computer_scalar("SELECT state FROM relocation.reverse_dial")
        .await;
    assert_ne!(
        stopped, "stopped",
        "the committed computer is still dialing"
    );
    let settled: bool = rev
        .computer_scalar("SELECT settled_at IS NOT NULL FROM relocation.receive")
        .await;
    assert!(!settled);

    // The moved server comes up: its commit loop retries the commit, gets the recorded answer,
    // records the acknowledgement and sends the settlement; only then does the computer stop.
    let (token, handle) = rev.start_moved_server().await;
    rev.net.block(false);
    rev.eventually("the source recorded the acknowledgement", || async {
        rev.source_scalar::<bool>("SELECT commit_acked_at IS NOT NULL FROM relocation.instance")
            .await
    })
    .await;
    rev.eventually("the source recorded the settlement", || async {
        rev.source_scalar::<bool>(
            "SELECT EXISTS (SELECT 1 FROM relocation.attempt_event WHERE kind = 'settled')",
        )
        .await
    })
    .await;
    rev.eventually("the computer recorded the settlement", || async {
        rev.computer_scalar::<bool>("SELECT settled_at IS NOT NULL FROM relocation.receive")
            .await
    })
    .await;
    rev.eventually("the computer stopped dialing", || async {
        rev.computer_scalar::<String>("SELECT state FROM relocation.reverse_dial")
            .await
            == "stopped"
    })
    .await;
    assert_eq!(rev.dial_view_db().await.state.as_str(), "committed");
    // The settled move's rendezvous is unknown to the moved server from now on.
    assert_eq!(moved_answer(&rev).await, StatusCode::NOT_FOUND);
    token.cancel();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_computers_page_reads_a_committed_move_back_after_setup_is_complete() {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    switched_with(&mut rev, Fault::LoseAnswer).await;
    let state: String = rev
        .computer_scalar("SELECT state FROM relocation.receive")
        .await;
    assert_eq!(state, "committed");
    // The computer restarts as a normal server: setup is complete and an administrator exists.
    rev.stop_dialer();
    rev.rig.dst.restart_after_move().await;
    let source = json!({"source": rev.wire});

    // The page polls its own computer: it reads that the move committed, so it can reload.
    let (status, view) = rev.computer("GET", MOVE_IN, None, "127.0.0.1").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "committed", "{view}");
    // Not the computer's own browser: refused.
    let (status, body) = rev.computer("GET", MOVE_IN, None, "203.0.113.9").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // Starting and stopping stay behind the setup gate.
    let (status, body) = rev
        .computer("POST", MOVE_IN, Some(source), "127.0.0.1")
        .await;
    assert_ne!(status, StatusCode::OK, "{body}");
    let (status, body) = rev
        .computer(
            "POST",
            "/auth/setup/move-in:stop",
            Some(json!({})),
            "127.0.0.1",
        )
        .await;
    assert_ne!(status, StatusCode::OK, "{body}");
    let active: i64 = rev
        .computer_scalar("SELECT count(*) FROM relocation.reverse_dial WHERE state <> 'stopped'")
        .await;
    assert_eq!(active, 1, "the stop did nothing");
}

/// What the moved server answers to the move's rendezvous now: read the computer's stored
/// rendezvous and dial the moved server directly.
async fn moved_answer(rev: &Rev) -> StatusCode {
    let rendezvous: Vec<u8> = rev
        .computer_scalar("SELECT rendezvous FROM relocation.reverse_dial")
        .await;
    let to = *rev.net.upstream.lock().unwrap();
    let response = reqwest::Client::new()
        .get(format!("http://{to}{REVERSE_PATH}"))
        .header(reqwest::header::CONNECTION, "upgrade")
        .header(reqwest::header::UPGRADE, "wrapt-move")
        .header(HEADER_REVERSE_RENDEZVOUS, b64_encode(&rendezvous))
        .send()
        .await
        .unwrap();
    response.status()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moved_source_whose_fallback_was_deleted_answers_the_rendezvous_as_unknown_and_the_computer_stops()
 {
    let Some(bin) = pg_bin() else { return };
    let mut rev = Rev::new(&bin).await;
    switched_with(&mut rev, Fault::LoseAnswer).await;
    rev.net.block(true);
    rev.net.sever();
    rev.stop_dialer();
    rev.rig.dst.restart_after_move().await;
    rev.start_dialer();

    // Thirty days later the source deleted its copy: it no longer knows the move.
    sqlx::query("UPDATE relocation.instance SET fallback_deleted_at = now()")
        .execute(rev.rig.w.t.test.admin())
        .await
        .unwrap();
    let (token, handle) = rev.start_moved_server().await;
    rev.net.block(false);
    rev.eventually("the computer stopped dialing", || async {
        rev.computer_scalar::<String>("SELECT state FROM relocation.reverse_dial")
            .await
            == "stopped"
    })
    .await;
    let view = rev.dial_view_db().await;
    assert!(
        view.last_error
            .as_deref()
            .is_some_and(|e| e.contains("no longer knows")),
        "{view:?}"
    );
    // It never got a settlement, and the move is still committed on the computer.
    let settled: bool = rev
        .computer_scalar("SELECT settled_at IS NOT NULL FROM relocation.receive")
        .await;
    assert!(!settled);
    let state: String = rev
        .computer_scalar("SELECT state FROM relocation.receive")
        .await;
    assert_eq!(state, "committed");
    token.cancel();
    handle.await.unwrap().unwrap();
}

// ------------------------------------------------------------------ the entry on the computer

#[tokio::test(flavor = "multi_thread")]
async fn move_in_is_refused_off_loopback_once_an_admin_exists_and_for_a_second_dialer() {
    let t = Target::new().await;
    let app = t.wire.0.lock().unwrap().clone();
    let call =
        |method: &'static str, path: &'static str, body: Option<Value>, peer: &'static str| {
            let app = app.clone();
            async move { computer_call(&app, method, path, body, peer).await }
        };
    let source = json!({"source": "https://wrapt.example.com"});

    // Not this computer's own browser.
    let (status, body) = call("POST", MOVE_IN, Some(source.clone()), "203.0.113.9").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "not_local");
    let (status, _) = call("GET", MOVE_IN, None, "203.0.113.9").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A server that cannot be dialed.
    for bad in [
        "ftp://wrapt.example.com",
        "http://wrapt.example.com",
        "nonsense",
    ] {
        let (status, body) = call("POST", MOVE_IN, Some(json!({"source": bad})), "127.0.0.1").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {body}");
    }

    // The first dialer starts: the code is shown once.
    let (status, started) = call("POST", MOVE_IN, Some(source.clone()), "127.0.0.1").await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert!(started["code"].as_str().unwrap().starts_with("wsetup_"));
    let (status, view) = call("GET", MOVE_IN, None, "127.0.0.1").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["state"], "dialing");
    assert_eq!(view["source"], "https://wrapt.example.com");
    // A second one at the same time is refused, and it issued no second code.
    let (status, body) = call("POST", MOVE_IN, Some(source.clone()), "127.0.0.1").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "dialer_active");

    // Stopping ends it; then a new one may start.
    let (status, stopped) = call(
        "POST",
        "/auth/setup/move-in:stop",
        Some(json!({})),
        "127.0.0.1",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["state"], "stopped");
    let (status, again) = call("POST", MOVE_IN, Some(source.clone()), "127.0.0.1").await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_ne!(again["code"], started["code"]);
    let (status, _) = call(
        "POST",
        "/auth/setup/move-in:stop",
        Some(json!({})),
        "127.0.0.1",
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Once an administrator exists the entry is closed.
    let (status, body) = call("POST", "/auth/setup/owner", Some(json!({})), "127.0.0.1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call("POST", MOVE_IN, Some(source), "127.0.0.1").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "admin_exists");
}

// ------------------------------------------------------------------ the server's side

#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_a_computer_is_refused_on_a_computer_for_a_member_and_without_a_recent_sign_in()
{
    let Some(bin) = pg_bin() else { return };
    // A Wrapt on a computer (a loopback public origin) cannot be dialed.
    let rig = Rig::new(&bin).await;
    let (status, body) = rig.post(AWAIT, Some(json!({"code": "wsetup_x"}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["reason"], "move_address_invalid", "{body}");
    let waits: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.reverse_wait")
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(waits, 0);

    // On a server: a member may not, and an admin needs a recent sign-in.
    let rev = Rev::new(&bin).await;
    let tom = crate::fx::browser(&rev.rig.w.t, &rev.rig.w.http, TOM).await;
    for method in ["GET", "POST"] {
        let (status, body) = rev
            .rig
            .call_as(
                &tom,
                method,
                AWAIT,
                (method == "POST").then(|| json!({"code": "wsetup_x"})),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {body}");
    }
    rev.rig.w.t.clock.advance(SignedDuration::from_hours(3));
    let (status, body) = rev.rig.post(AWAIT, Some(json!({"code": "wsetup_x"}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "step_up_required", "{body}");
    let waits: i64 = rev
        .source_scalar("SELECT count(*) FROM relocation.reverse_wait")
        .await;
    assert_eq!(waits, 0);
}

// ------------------------------------------------------------------ the checks

#[tokio::test(flavor = "multi_thread")]
async fn the_checks_of_a_move_to_a_computer_list_the_plugins_and_runners_that_need_an_address() {
    let Some(bin) = pg_bin() else { return };
    let settings = crate::follow::source_settings();
    let mut rev = Rev::with(&bin, &crate::follow::borrowed(&settings)).await;
    // A runner that dials Wrapt and has no address Wrapt could dial instead.
    let runner = crate::follow::pair(&rev.rig, "cloud-1", None).await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET link_direction = 'runner_dials', address = NULL, \
         link_address = NULL WHERE id = $1",
    )
    .bind(runner.id)
    .execute(rev.rig.w.t.test.admin())
    .await
    .unwrap();
    rev.connect().await;
    let (status, checks) = rev.rig.get("/api/v1/admin/move/checks").await;
    assert_eq!(status, StatusCode::OK, "{checks}");
    let plugins: Vec<&str> = checks["to_computer"]["plugins_need_public_address"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["plugin"].as_str().unwrap())
        .collect();
    let ours = [
        "revenue",
        "web-analytics",
        "product-analytics",
        "ab-tests",
        "tasks",
    ];
    if cfg!(not(feature = "bundled-plugins")) {
        assert!(plugins.is_empty(), "{plugins:?}");
    }
    for expected in ours
        .into_iter()
        .filter(|_| cfg!(feature = "bundled-plugins"))
    {
        assert!(plugins.contains(&expected), "{expected} in {plugins:?}");
    }
    let runners = checks["to_computer"]["runners_cannot_follow"]
        .as_array()
        .unwrap();
    assert_eq!(runners.len(), 1, "{checks}");
    assert_eq!(runners[0]["name"], runner.profile);
    assert_eq!(runners[0]["reason"], "needs_relay");
    assert_eq!(
        checks["passes"], true,
        "information, never a gate: {checks}"
    );

    // A runner with an address is not listed.
    sqlx::query("UPDATE threads.runner_pairing SET address = '198.51.100.9:8097' WHERE id = $1")
        .bind(runner.id)
        .execute(rev.rig.w.t.test.admin())
        .await
        .unwrap();
    let (_, checks) = rev.rig.get("/api/v1/admin/move/checks").await;
    assert!(
        checks["to_computer"]["runners_cannot_follow"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{checks}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_checks_of_a_move_to_a_server_have_no_computer_card() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.connect().await;
    let (status, checks) = rig.get("/api/v1/admin/move/checks").await;
    assert_eq!(status, StatusCode::OK, "{checks}");
    assert!(checks.get("to_computer").is_none(), "{checks}");
}
