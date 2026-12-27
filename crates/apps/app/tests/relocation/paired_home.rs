//! OV4g2 T7, first half: creating a server on a paired machine, the
//! paired machines the picker lists, the choice in "Where should Wrapt go?" and the new fields of
//! a server. The machine is a real link end over loopback: a pinned mutual TLS listener that the
//! source's link hub dials, whose `/agent` stream a fake agent serves. Nothing is installed:
//! the driver is the next step. Every wait is a bounded loop; nothing asserts a duration.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_app::relocation::servers::Choice;
use wrapt_core::principal::Role;
use wrapt_relocation::client::{Transport, WireRequest};
use wrapt_relocation_api::{Via, protocol};
use wrapt_runner_link::agent::{
    AgentHandler, AgentRequest, AgentResponse, HomeCapability, HomeReason, InstallState,
    InstallStatus, MOVE_FORWARD_HEADERS, MOVE_PREFIX, ROUTE_HOME, ROUTE_HOME_INSTALL_PREFIX,
    ROUTE_HOME_INSTALLS, ROUTE_HOME_REMOVALS, serve_agent,
};
use wrapt_runner_link::{
    HANDSHAKE_TIMEOUT, LinkKey, PeerKey, Preface, StreamKind, runner_start, server_config_pinned,
    tls_accept,
};
use wrapt_runner_pairing::{MachineKey, Metadata, PairingToken, canonical_json, sign_claim};
use wrapt_threads::runner::link::{LinkHubHandle, LinkOptions, LinkTiming};

use crate::follow::{borrowed, source_settings};
use crate::fx::{Browser, World};
use crate::support::{MAYA, TOM, body_json, send};

pub(crate) const SERVERS: &str = "/api/v1/admin/move/servers";
pub(crate) const TARGETS: &str = "/api/v1/admin/move/targets";
pub(crate) const MACHINES: &str = "/api/v1/admin/move/paired-machines";
pub(crate) const HOST: &str = "wrapt.example.com";

pub(crate) fn server_image() -> String {
    format!("registry.example/wrapt/server@sha256:{}", "a".repeat(64))
}

pub(crate) fn web_image() -> String {
    format!("registry.example/wrapt/web:1.4@sha256:{}", "b".repeat(64))
}

/// A forwarded move request: its move path and the headers it carried.
pub(crate) type Forwarded = (String, Vec<(String, String)>);

/// How the machine answers an install grant.
#[derive(Clone)]
pub(crate) enum InstallAnswer {
    /// Accepts it: the status starts at `queued`.
    Accept,
    /// Refuses it with a stable code, starting nothing.
    Refuse(&'static str),
}

/// What the machine answers to `GET /agent/v1/home`, to a grant and to a forwarded move request,
/// and what it was asked.
pub(crate) struct FakeAgent {
    capability: Mutex<HomeCapability>,
    seen: Mutex<Vec<(String, String)>>,
    /// The install grants it received (the signed grant's JSON, as sent).
    pub(crate) grants: Mutex<Vec<Value>>,
    /// The removal grants it received.
    pub(crate) removals: Mutex<Vec<Value>>,
    answer: Mutex<InstallAnswer>,
    status: Mutex<(InstallState, Option<HomeReason>, Option<String>)>,
    remove_refusal: Mutex<Option<&'static str>>,
    /// What the machine says of a removal it accepted: the post's answer and its status.
    removal: Mutex<(InstallState, Option<HomeReason>)>,
    /// Where `/agent/v1/move/...` goes: the new Wrapt's move routes.
    forward: Mutex<Option<Arc<dyn Transport>>>,
    /// Each forwarded request: its move path and the headers it carried.
    pub(crate) forwarded: Mutex<Vec<Forwarded>>,
    /// Closes the link when notified (the answer to a grant is lost).
    pub(crate) cut: tokio::sync::Notify,
    /// How many of the next install posts lose the link before the grant is recorded.
    pub(crate) cut_before_record: std::sync::atomic::AtomicUsize,
    /// How many of the next install posts lose the link after the grant is recorded.
    pub(crate) cut_after_record: std::sync::atomic::AtomicUsize,
    /// The machine's clock, Unix seconds (a grant past its window is refused `grant_expired`).
    clock: Mutex<Option<Arc<dyn Fn() -> i64 + Send + Sync>>>,
}

impl FakeAgent {
    pub(crate) fn new(fingerprint: &str) -> Arc<Self> {
        Arc::new(Self {
            capability: Mutex::new(HomeCapability::Available {
                fingerprint: fingerprint.to_owned(),
                os: "ubuntu-24.04".to_owned(),
                kind: "docker".to_owned(),
            }),
            seen: Mutex::new(Vec::new()),
            grants: Mutex::new(Vec::new()),
            removals: Mutex::new(Vec::new()),
            answer: Mutex::new(InstallAnswer::Accept),
            status: Mutex::new((InstallState::Queued, None, None)),
            remove_refusal: Mutex::new(None),
            removal: Mutex::new((InstallState::Ready, None)),
            forward: Mutex::new(None),
            forwarded: Mutex::new(Vec::new()),
            cut: tokio::sync::Notify::new(),
            cut_before_record: std::sync::atomic::AtomicUsize::new(0),
            cut_after_record: std::sync::atomic::AtomicUsize::new(0),
            clock: Mutex::new(None),
        })
    }

    pub(crate) fn set_clock(&self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self.clock.lock().unwrap() = Some(clock);
    }

    /// Takes one count off `counter`; true when there was one.
    fn take(counter: &std::sync::atomic::AtomicUsize) -> bool {
        counter
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok()
    }

    /// The link closes and this request never gets an answer.
    async fn lose_the_link(&self) -> AgentResponse {
        self.cut.notify_one();
        std::future::pending().await
    }

    pub(crate) fn say(&self, capability: HomeCapability) {
        *self.capability.lock().unwrap() = capability;
    }

    pub(crate) fn answer_installs(&self, answer: InstallAnswer) {
        *self.answer.lock().unwrap() = answer;
    }

    /// What `GET .../installs/{grant}` answers from now on.
    pub(crate) fn set_status(
        &self,
        state: InstallState,
        reason: Option<HomeReason>,
        message: Option<&str>,
    ) {
        *self.status.lock().unwrap() = (state, reason, message.map(str::to_owned));
    }

    /// What the machine says of every removal it accepted from now on (`Ready` by default: the
    /// helper was quick; `Queued` while it has not run; `Failed` with a reason when it refused).
    pub(crate) fn set_removal(&self, state: InstallState, reason: Option<HomeReason>) {
        *self.removal.lock().unwrap() = (state, reason);
    }

    pub(crate) fn refuse_removals(&self, code: Option<&'static str>) {
        *self.remove_refusal.lock().unwrap() = code;
    }

    pub(crate) fn forward_to(&self, transport: Arc<dyn Transport>) {
        *self.forward.lock().unwrap() = Some(transport);
    }

    /// How many times the machine was asked what it can do.
    pub(crate) fn capability_questions(&self) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, p)| m == "GET" && p == ROUTE_HOME)
            .count()
    }

    /// Every request that was not the capability question.
    fn asked_for_more(&self) -> Vec<(String, String)> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, p)| !(m == "GET" && p == ROUTE_HOME))
            .cloned()
            .collect()
    }
}

fn grant_of(body: &[u8]) -> Value {
    let signed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    serde_json::from_str(signed["grant"].as_str().unwrap_or("null")).unwrap_or(Value::Null)
}

#[async_trait::async_trait]
impl AgentHandler for FakeAgent {
    async fn handle(&self, request: AgentRequest) -> AgentResponse {
        self.seen
            .lock()
            .unwrap()
            .push((request.method.to_string(), request.route().to_owned()));
        let (method, route) = (request.method.as_str(), request.route().to_owned());
        if method == "GET" && route == ROUTE_HOME {
            return AgentResponse::json(200, &*self.capability.lock().unwrap());
        }
        if method == "POST" && route == ROUTE_HOME_INSTALLS {
            let grant = grant_of(&request.body);
            if Self::take(&self.cut_before_record) {
                return self.lose_the_link().await;
            }
            let now = self.clock.lock().unwrap().as_ref().map(|c| c());
            if let (Some(now), Some(expires)) = (now, grant["expires_at"].as_i64())
                && now > expires + 300
            {
                return AgentResponse::json(409, &json!({"reason": "grant_expired"}));
            }
            let known = self
                .grants
                .lock()
                .unwrap()
                .iter()
                .any(|g| g["grant"] == grant["grant"]);
            if !known {
                self.grants.lock().unwrap().push(grant.clone());
            }
            if Self::take(&self.cut_after_record) {
                return self.lose_the_link().await;
            }
            return match self.answer.lock().unwrap().clone() {
                InstallAnswer::Accept => AgentResponse::json(
                    200,
                    &InstallStatus {
                        grant: grant["grant"].as_str().unwrap_or_default().to_owned(),
                        state: InstallState::Queued,
                        reason: None,
                        message: None,
                    },
                ),
                InstallAnswer::Refuse(code) => AgentResponse::json(409, &json!({"reason": code})),
            };
        }
        if method == "GET" && route.starts_with(ROUTE_HOME_INSTALL_PREFIX) {
            let (state, reason, message) = self.status.lock().unwrap().clone();
            let id = route.rsplit('/').next().unwrap_or_default();
            if self
                .removals
                .lock()
                .unwrap()
                .iter()
                .any(|g| g["grant"] == id)
            {
                let (state, reason) = *self.removal.lock().unwrap();
                return AgentResponse::json(
                    200,
                    &InstallStatus {
                        grant: id.to_owned(),
                        state,
                        reason,
                        message: None,
                    },
                );
            }
            if !self.grants.lock().unwrap().iter().any(|g| g["grant"] == id) {
                return AgentResponse::status(404);
            }
            return AgentResponse::json(
                200,
                &InstallStatus {
                    grant: route.rsplit('/').next().unwrap_or_default().to_owned(),
                    state,
                    reason,
                    message,
                },
            );
        }
        if method == "POST" && route == ROUTE_HOME_REMOVALS {
            let grant = grant_of(&request.body);
            self.removals.lock().unwrap().push(grant.clone());
            return match *self.remove_refusal.lock().unwrap() {
                None => {
                    let (state, reason) = *self.removal.lock().unwrap();
                    AgentResponse::json(
                        200,
                        &InstallStatus {
                            grant: grant["grant"].as_str().unwrap_or_default().to_owned(),
                            state,
                            reason,
                            message: None,
                        },
                    )
                }
                Some(code) => AgentResponse::json(409, &json!({"reason": code})),
            };
        }
        if let Some(rest) = request.path.strip_prefix(MOVE_PREFIX) {
            let path = format!("{}/{rest}", wrapt_relocation_api::protocol::BASE_PATH);
            self.forwarded
                .lock()
                .unwrap()
                .push((path.clone(), request.headers.clone()));
            let Some(to) = self.forward.lock().unwrap().clone() else {
                return AgentResponse::status(502);
            };
            let wire = WireRequest {
                method: method.to_owned(),
                path,
                headers: request.headers.clone(),
                body: request.body.clone(),
            };
            return match to.send(wire).await {
                Ok(answer) => AgentResponse {
                    status: answer.status,
                    headers: answer.headers,
                    body: answer.body,
                },
                Err(_) => AgentResponse::status(502),
            };
        }
        AgentResponse::status(404)
    }
}

fn link_key_of(key: &MachineKey) -> LinkKey {
    LinkKey::from_pkcs8_der(&key.to_pkcs8_der()).unwrap()
}

/// Wrapt's link key as the machines pin it (the seat key of `source_settings` seals it).
pub(crate) async fn wrapt_peer(w: &World) -> PeerKey {
    use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};
    let seats: Arc<dyn SeatSecrets> = Arc::new(AesSeatSecrets::new(Some([7u8; 32])));
    let platform = &w.t.app.platform;
    wrapt_threads::runner::link_key::load_or_create_with(&platform.db, &seats, &platform.clock)
        .await
        .unwrap()
        .key()
        .public_key()
}

pub(crate) fn metadata() -> Metadata {
    Metadata {
        hostname: "box-1.example".to_owned(),
        kind: "docker".to_owned(),
        backend_identity: "docker:3b1f6a52-fictional".to_owned(),
        capabilities: json!({"docker_in_thread": "unprivileged", "isolation": "container"}),
        docker_host: "unix:///var/run/docker.sock".to_owned(),
        k8s: None,
        link: Some(vec![1, 2, 3]),
    }
}

pub(crate) async fn call(
    w: &World,
    who: &Browser,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = send(&w.http, who.req(method, path, body), None).await;
    let status = response.status();
    let text = {
        use http_body_util::BodyExt as _;
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// A source with paired-machine settings, and optionally one confirmed machine on a live link.
pub(crate) struct Pw {
    pub(crate) w: World,
    pub(crate) hub: Option<LinkHubHandle>,
    pub(crate) machine: Option<Machine>,
}

pub(crate) struct Machine {
    pub(crate) pairing: Uuid,
    pub(crate) fingerprint: String,
    pub(crate) agent: Arc<FakeAgent>,
    pub(crate) task: JoinHandle<()>,
    pub(crate) key: MachineKey,
}

impl Pw {
    pub(crate) async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        call(&self.w, &self.w.maya, method, path, body).await
    }

    pub(crate) fn machine(&self) -> &Machine {
        self.machine.as_ref().expect("a machine")
    }

    pub(crate) fn body(&self, name: &str) -> Value {
        json!({
            "provider": "paired",
            "name": name,
            "pairing": self.machine().pairing,
            "fingerprint": self.machine().fingerprint,
            "address": {"kind": "domain", "host": HOST},
        })
    }

    pub(crate) async fn column(&self, id: &str, column: &str) -> Option<String> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {column}::text FROM relocation.server WHERE id = $1"
        )))
        .bind(id.parse::<Uuid>().unwrap())
        .fetch_one(self.w.t.test.admin())
        .await
        .unwrap()
    }

    pub(crate) async fn rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM relocation.server")
            .fetch_one(self.w.t.test.admin())
            .await
            .unwrap()
    }

    /// Waits until the machine's capability answer is in the list.
    pub(crate) async fn listed(&self) -> Value {
        for _ in 0..400 {
            let (status, list) = self.call("GET", MACHINES, None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            if let Some(m) = list.as_array().and_then(|l| l.first())
                && m["reason"] != "not_connected"
            {
                return m.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the machine never answered");
    }

    pub(crate) async fn stop(self) {
        if let Some(machine) = &self.machine {
            machine.task.abort();
        }
        if let Some(hub) = self.hub {
            hub.stop().await;
        }
    }
}

pub(crate) fn settings(images: bool) -> Vec<(String, String)> {
    let mut pairs = source_settings();
    if images {
        pairs.push(("WRAPT__RELOCATION__SERVERS__IMAGE".into(), server_image()));
        pairs.push(("WRAPT__RELOCATION__SERVERS__WEB_IMAGE".into(), web_image()));
    }
    pairs
}

/// A source without a machine, with the images set or not.
pub(crate) async fn bare(extra: &[(&str, &str)], images: bool) -> Pw {
    bare_hooks(extra, images, None).await
}

/// As [`bare`], with the move's seams.
pub(crate) async fn bare_hooks(
    extra: &[(&str, &str)],
    images: bool,
    hooks: Option<Arc<wrapt_app::relocation::MoveHooks>>,
) -> Pw {
    let mut pairs = settings(images);
    pairs.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let w = World::with_hooks(&borrowed(&pairs), |_| {}, hooks).await;
    Pw {
        w,
        hub: None,
        machine: None,
    }
}

/// A source with one confirmed machine whose link is up and whose agent answers.
pub(crate) async fn with_machine() -> Pw {
    Box::pin(with_machine_hooks(None)).await
}

/// As [`with_machine`], with the move's seams.
pub(crate) async fn with_machine_hooks(hooks: Option<Arc<wrapt_app::relocation::MoveHooks>>) -> Pw {
    let mut pw = bare_hooks(&[], true, hooks).await;
    pw.machine = Some(pair_machine(&pw.w).await);
    pw.hub = Some(start_hub(&pw.w).await);
    pw
}

/// Pairs a machine (confirmed, dialed by Wrapt at its address) and serves its end of the link.
/// No hub dials it yet: no process holds a channel for it.
pub(crate) async fn pair_machine(w: &World) -> Machine {
    let key = MachineKey::generate().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let pairing = pair(w, "box-1", &key, address).await;
    let wrapt = wrapt_peer(w).await;
    let agent = FakeAgent::new(&key.fingerprint());
    let task = serve_machine(listener, &key, wrapt, pairing, agent.clone());
    Machine {
        pairing,
        fingerprint: key.fingerprint(),
        agent,
        task,
        key,
    }
}

/// Starts this process's link hub: it dials the paired machines and keeps their agent channels.
pub(crate) async fn start_hub(w: &World) -> LinkHubHandle {
    // The hub dials the machine; its sandbox target is never used here.
    let sandbox = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = LinkOptions {
        timing: LinkTiming {
            refresh: Duration::from_millis(50),
            lock_retry: Duration::from_millis(50),
            lock_check: Duration::from_millis(50),
            backoff_millis: Some((10, 100)),
        },
        ..LinkOptions::default()
    };
    let hub = wrapt_app::modules::threads::start_link_hub(
        &w.t.app,
        sandbox.local_addr().unwrap(),
        options,
    )
    .await
    .expect("the link hub starts");
    std::mem::forget(sandbox);
    hub
}

/// Pairs a machine through the real routes and leaves the pairing a `wrapt_dials` one at
/// `address`, as an administrator who typed it would.
pub(crate) async fn pair(w: &World, name: &str, key: &MachineKey, address: SocketAddr) -> Uuid {
    pair_with(w, name, key, address, &metadata()).await
}

/// As [`pair`], for a machine that reports `metadata` (a real agent's backend identity).
pub(crate) async fn pair_with(
    w: &World,
    name: &str,
    key: &MachineKey,
    address: SocketAddr,
    metadata: &Metadata,
) -> Uuid {
    let (status, token) = call(
        w,
        &w.maya,
        "POST",
        "/api/v1/admin/runner-pairing-tokens",
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{token}");
    let token = PairingToken::parse(token["token"].as_str().unwrap()).unwrap();
    let now = {
        use wrapt_core::time::Clock as _;
        w.t.clock.now().as_jiff().as_second()
    };
    let body = sign_claim(key, &token, &canonical_json(metadata), now);
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/internal/runner-pairing/v1/claim")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::new(
            "198.51.100.7".parse().unwrap(),
            40_000,
        )));
    let sandbox = wrapt_app::http::sandbox_app(&w.t.app).unwrap();
    let response = send(&sandbox, request, None).await;
    assert_eq!(response.status(), 200);
    let claimed = body_json(response).await;
    let id: Uuid = claimed["pairing_id"].as_str().unwrap().parse().unwrap();
    let (status, confirmed) = call(
        w,
        &w.maya,
        "POST",
        &format!("/api/v1/admin/runner-pairings/{id}:confirm"),
        Some(json!({"fingerprint": key.fingerprint()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{confirmed}");
    sqlx::query(
        "UPDATE threads.runner_pairing
            SET link_direction = 'wrapt_dials', link_address = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(address.to_string())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

/// The machine's end of the link: a pinned mutual TLS listener; every link it accepts opens the
/// `/agent` stream and serves `agent` on it.
pub(crate) fn serve_machine(
    listener: TcpListener,
    key: &MachineKey,
    wrapt: PeerKey,
    pairing: Uuid,
    agent: Arc<FakeAgent>,
) -> JoinHandle<()> {
    let config = server_config_pinned(&link_key_of(key), wrapt).unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let (config, agent) = (config.clone(), agent.clone());
            let preface = Preface {
                versions: vec![1, 2, 3],
                agent: "wrapt-sandbox-test".to_owned(),
                pairing: pairing.to_string(),
            };
            tokio::spawn(async move {
                let Ok((tls, _)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls_accept(tcp, config))
                    .await
                    .unwrap_or(Err(wrapt_runner_link::LinkError::Closed))
                else {
                    return;
                };
                let Ok((link, _, _)) = runner_start(tls, &preface).await else {
                    return;
                };
                if let Ok(stream) = link.open(StreamKind::Agent).await {
                    tokio::select! {
                        _ = serve_agent(stream, agent.clone()) => {}
                        () = agent.cut.notified() => {}
                    }
                }
                drop(link);
            });
        }
    })
}

// ------------------------------------------------------------------ who may

#[tokio::test]
async fn a_member_gets_403_and_a_writer_without_a_recent_sign_in_the_step_up_answer() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let tom = crate::fx::browser(&pw.w.t, &pw.w.http, TOM).await;
    for (method, path, body) in [
        ("GET", MACHINES, None),
        ("GET", TARGETS, None),
        ("POST", SERVERS, Some(pw.body("box-home"))),
    ] {
        let (status, body) = call(&pw.w, &tom, method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
    pw.w.t
        .clock
        .advance(jiff::SignedDuration::from_secs(3 * 3600));
    let (status, body) = pw.call("POST", SERVERS, Some(pw.body("box-home"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "step_up_required", "{body}");
    assert_eq!(pw.rows().await, 0);
    // Reads stay open to the admin.
    let (status, _) = pw.call("GET", MACHINES, None).await;
    assert_eq!(status, StatusCode::OK);
    pw.stop().await;
}

struct Agent;

impl wrapt_core::auth::Authenticator for Agent {
    fn authenticate<'a>(
        &'a self,
        _: &'a wrapt_core::auth::Credentials,
    ) -> wrapt_core::auth::AuthFuture<'a> {
        Box::pin(async {
            Ok(wrapt_core::auth::Authenticated {
                principal: Arc::new(wrapt_core::principal::Principal::new(
                    MAYA,
                    Role::Admin,
                    wrapt_core::principal::PrincipalKind::Agent,
                )),
                credential_id: Uuid::from_u128(999),
                access_fingerprint: "paired-home-test".into(),
                csrf_token: None,
            })
        })
    }
}

#[tokio::test]
async fn an_agent_token_is_refused_on_every_paired_route() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let parts = wrapt_app::http::api_router(&pw.w.t.app, &wrapt_app::http::Readiness::new())
        .split()
        .unwrap();
    let app = wrapt_http::layers::apply(
        parts.router,
        &parts.routes,
        Arc::new(wrapt_http::HttpContext::new(
            pw.w.t.app.platform.http.clone(),
            Arc::new(Agent),
            pw.w.t.clock.clone(),
        )),
    );
    for (method, path, body) in [
        ("GET", MACHINES, None),
        ("GET", TARGETS, None),
        ("POST", SERVERS, Some(pw.body("box-home"))),
    ] {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(axum::http::header::AUTHORIZATION, "Bearer fictional-agent");
        let request = match body {
            Some(body) => request
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
            None => request.body(axum::body::Body::empty()).unwrap(),
        };
        let response = send(&app, request, None).await;
        let status = response.status();
        let body = body_json(response).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
        assert_eq!(body["code"], "forbidden", "{method} {path}: {body}");
    }
    assert_eq!(pw.rows().await, 0);
    pw.stop().await;
}

// ------------------------------------------------------------------ the machines and the choice

#[tokio::test]
async fn the_machines_list_shows_the_machine_and_why_it_cannot_be_used() {
    let pw = Box::pin(with_machine()).await;
    let m = pw.listed().await;
    assert_eq!(m["pairing"], json!(pw.machine().pairing));
    assert_eq!(m["runner"], "box-1");
    assert_eq!(m["hostname"], "box-1.example");
    assert_eq!(m["fingerprint"], json!(pw.machine().fingerprint));
    assert_eq!(m["available"], true, "{m}");
    assert!(m["reason"].is_null(), "{m}");
    assert!(
        m["address"].as_str().unwrap().starts_with("127.0.0.1:"),
        "{m}"
    );
    assert!(m["link"].is_object(), "{m}");
    // The machine says it cannot: the list passes the reason on, and nothing else changes.
    pw.machine().agent.say(HomeCapability::Unavailable {
        reason: HomeReason::ImageStore,
    });
    let (_, list) = pw.call("GET", MACHINES, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["available"], false, "{list}");
    assert_eq!(list[0]["reason"], "image_store", "{list}");
    pw.stop().await;
}

#[tokio::test]
async fn a_machine_that_is_not_connected_says_so() {
    // A confirmed pairing whose link is down (no hub dials it here).
    let mut pw = bare(&[], true).await;
    let key = MachineKey::generate().unwrap();
    let address: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let pairing = pair(&pw.w, "box-2", &key, address).await;
    pw.machine = Some(Machine {
        pairing,
        fingerprint: key.fingerprint(),
        agent: FakeAgent::new(&key.fingerprint()),
        task: tokio::spawn(async {}),
        key,
    });
    let (status, list) = pw.call("GET", MACHINES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list[0]["available"], false, "{list}");
    assert_eq!(list[0]["reason"], "not_connected", "{list}");
    pw.stop().await;
}

fn choice<'a>(options: &'a Value, name: &str) -> &'a Value {
    options["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["choice"] == name)
        .unwrap_or_else(|| panic!("{name} in {options}"))
}

#[tokio::test]
async fn the_choice_is_available_with_the_images_set_and_a_machine_paired() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let (status, options) = pw.call("GET", TARGETS, None).await;
    assert_eq!(status, StatusCode::OK, "{options}");
    let c = choice(&options, "paired_machine");
    assert_eq!(c["available"], true, "{c}");
    assert!(c["reason"].is_null() && c["code"].is_null(), "{c}");
    // A machine that cannot host Wrapt still counts as paired: the picker says why.
    pw.machine().agent.say(HomeCapability::Unavailable {
        reason: HomeReason::PortsBusy,
    });
    let (_, options) = pw.call("GET", TARGETS, None).await;
    assert_eq!(choice(&options, "paired_machine")["available"], true);
    pw.stop().await;
}

#[tokio::test]
async fn the_choice_says_not_set_up_without_pinned_images_and_no_paired_machine_without_one() {
    // Images set, nothing paired.
    let pw = bare(&[], true).await;
    let (status, options) = pw.call("GET", TARGETS, None).await;
    assert_eq!(status, StatusCode::OK, "{options}");
    let c = choice(&options, "paired_machine");
    assert_eq!(c["available"], false, "{c}");
    assert_eq!(c["code"], "no_paired_machine", "{c}");
    assert!(
        c["reason"].as_str().unwrap().contains("paired"),
        "plain words: {c}"
    );
    pw.stop().await;
    // Nothing set: not set up, whether or not a machine is paired.
    let pw = bare(&[], false).await;
    let (_, options) = pw.call("GET", TARGETS, None).await;
    let c = choice(&options, "paired_machine");
    assert_eq!(c["available"], false, "{c}");
    assert_eq!(c["code"], "not_set_up", "{c}");
    let words = c["reason"].as_str().unwrap();
    for banned in ["ADR", "OV4", "PRD", "plan"] {
        assert!(!words.contains(banned), "{words}");
    }
    // A tag without a digest is not set up either.
    pw.stop().await;
    let pw = bare(
        &[
            (
                "WRAPT__RELOCATION__SERVERS__IMAGE",
                "registry.example/wrapt/server:1",
            ),
            (
                "WRAPT__RELOCATION__SERVERS__WEB_IMAGE",
                "registry.example/wrapt/web:1",
            ),
        ],
        false,
    )
    .await;
    let (_, options) = pw.call("GET", TARGETS, None).await;
    assert_eq!(choice(&options, "paired_machine")["code"], "not_set_up");
    pw.stop().await;
}

// ------------------------------------------------------------------ creating

#[tokio::test]
async fn create_needs_images_pinned_by_digest_and_answers_503_before_asking_the_machine() {
    for extra in [
        vec![],
        vec![
            (
                "WRAPT__RELOCATION__SERVERS__IMAGE",
                "registry.example/wrapt/server:1",
            ),
            (
                "WRAPT__RELOCATION__SERVERS__WEB_IMAGE",
                "registry.example/wrapt/web:1",
            ),
        ],
    ] {
        let pw = bare(&extra, false).await;
        let (status, body) = pw
            .call(
                "POST",
                SERVERS,
                Some(json!({
                    "provider": "paired", "name": "box-home",
                    "pairing": Uuid::now_v7(), "fingerprint": "SHA256:fictional",
                    "address": {"kind": "domain", "host": HOST},
                })),
            )
            .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{extra:?}: {body}");
        assert_eq!(body["reason"], "move_server_unavailable", "{body}");
        assert_eq!(pw.rows().await, 0);
        pw.stop().await;
    }
}

#[tokio::test]
async fn a_fingerprint_that_is_not_the_machines_is_refused_with_409() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let mut body = pw.body("box-home");
    body["fingerprint"] = json!("SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    let (status, answer) = pw.call("POST", SERVERS, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["reason"], "move_paired_fingerprint", "{answer}");
    // A pairing that is not there is refused the same way: nothing about it is revealed.
    let mut body = pw.body("box-home");
    body["pairing"] = json!(Uuid::now_v7());
    let (status, answer) = pw.call("POST", SERVERS, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["reason"], "move_paired_fingerprint", "{answer}");
    assert_eq!(pw.rows().await, 0);
    assert!(pw.machine().agent.asked_for_more().is_empty());
    pw.stop().await;
}

#[tokio::test]
async fn a_machine_that_is_not_available_now_is_refused_with_its_reason() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    pw.machine().agent.say(HomeCapability::Unavailable {
        reason: HomeReason::PortsBusy,
    });
    let (status, answer) = pw.call("POST", SERVERS, Some(pw.body("box-home"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["reason"], "move_paired_unavailable", "{answer}");
    assert_eq!(answer["machine_reason"], "ports_busy", "{answer}");
    let words = answer["detail"].as_str().unwrap();
    assert!(words.contains("443"), "plain words about the port: {words}");
    assert_eq!(
        pw.rows().await,
        0,
        "nothing is recorded for a refused machine"
    );
    pw.stop().await;
}

#[tokio::test]
async fn create_records_the_row_with_the_pairing_and_the_setup_code_and_installs_nothing() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let (status, created) = pw.call("POST", SERVERS, Some(pw.body("box-home"))).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["provider"], "paired", "{created}");
    assert_eq!(created["state"], "requested", "{created}");
    assert_eq!(created["pairing"], json!(pw.machine().pairing), "{created}");
    assert!(created["install_step"].is_null(), "{created}");
    assert_eq!(created["address"], "https://wrapt.example.com");
    assert_eq!(created["files_address"], "https://files.wrapt.example.com");
    assert_eq!(created["address_kind"], "domain");
    for secret in ["aws_link", "helm", "setup_file", "install_command"] {
        assert!(created[secret].is_null(), "{secret}: {created}");
    }
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        pw.column(&id, "pairing_id").await,
        Some(pw.machine().pairing.to_string())
    );
    assert_eq!(pw.column(&id, "grant_id").await, None);
    assert_eq!(
        pw.column(&id, "tag").await,
        Some(format!("wrapt-home-{id}"))
    );
    // The setup code is sealed (72 hours), never part of an answer.
    let servers = pw.w.t.app.platform.move_servers();
    let uuid: Uuid = id.parse().unwrap();
    assert!(servers.has_token(uuid).await.unwrap());
    let code = servers
        .open_token(uuid)
        .await
        .unwrap()
        .expect("sealed code");
    assert!(code.starts_with("wmovekey_"), "a move key");
    assert!(!created.to_string().contains(&code));
    let row = servers.get(uuid).await.unwrap().unwrap();
    let now = {
        use wrapt_core::time::Clock as _;
        pw.w.t.clock.now().as_microsecond()
    };
    assert_eq!(
        row.code_expires_at.as_microsecond() - now,
        72 * 3600 * 1_000_000
    );
    assert_eq!(row.pairing, Some(pw.machine().pairing));
    // The audit row names the provider; the machine was asked only what it can do.
    let audit: Value =
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = 'move.server_created'")
            .fetch_one(pw.w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(audit["provider"], "paired", "{audit}");
    assert!(!audit.to_string().contains(&code), "{audit}");
    assert!(
        pw.machine().agent.asked_for_more().is_empty(),
        "{:?}",
        pw.machine().agent.asked_for_more()
    );
    // The driver finds the row by its pairing and by its address.
    assert_eq!(servers.paired_unsettled().await.unwrap().len(), 1);
    let found = servers
        .paired_by_address("https://wrapt.example.com")
        .await
        .unwrap()
        .expect("found by address");
    assert_eq!(found.id, uuid);
    // The page reads the same row, with the install's step once there is one.
    let (status, read) = pw.call("GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["pairing"], json!(pw.machine().pairing));
    assert!(read["install_step"].is_null());
    servers
        .note(
            uuid,
            &wrapt_relocation::servers::store::Change {
                install_step: Some("pulling"),
                grant_id: Some(Uuid::now_v7()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (_, read) = pw.call("GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(read["install_step"], "pulling", "{read}");
    assert!(pw.column(&id, "grant_id").await.is_some());
    pw.stop().await;
}

#[tokio::test]
async fn a_machine_holds_one_live_server_at_a_time() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let (status, first) = pw.call("POST", SERVERS, Some(pw.body("box-home"))).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let (status, again) = pw.call("POST", SERVERS, Some(pw.body("box-home-2"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["reason"], "move_server_state", "{again}");
    assert_eq!(pw.rows().await, 1);
    // Starting over frees the machine.
    let id = first["id"].as_str().unwrap();
    let (status, released) = pw
        .call("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    let (status, second) = pw.call("POST", SERVERS, Some(pw.body("box-home-2"))).await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    pw.stop().await;
}

#[tokio::test]
async fn a_home_network_address_is_accepted_for_a_paired_machine_and_a_wrong_one_is_not() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let mut body = pw.body("box-home");
    body["address"] = json!({"kind": "home_network", "host": "wrapt.local"});
    let (status, created) = pw.call("POST", SERVERS, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["address_kind"], "home_network", "{created}");
    assert_eq!(created["address"], "https://wrapt.local", "{created}");
    assert_eq!(
        created["files_address"], "https://files.wrapt.local",
        "{created}"
    );
    // A public name on a home network is still refused, as for an own server.
    let id = created["id"].as_str().unwrap();
    let (status, _) = pw
        .call("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let mut body = pw.body("box-home");
    body["address"] = json!({"kind": "home_network", "host": HOST});
    let (status, refused) = pw.call("POST", SERVERS, Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused["reason"], "move_address_invalid", "{refused}");
    pw.stop().await;
}

#[tokio::test]
async fn a_paired_request_without_its_machine_fields_is_invalid() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    for drop in ["pairing", "fingerprint"] {
        let mut body = pw.body("box-home");
        body.as_object_mut().unwrap().remove(drop);
        let (status, answer) = pw.call("POST", SERVERS, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{drop}: {answer}");
    }
    assert_eq!(pw.rows().await, 0);
    pw.stop().await;
}

// ------------------------------------------------------------------ the job and the choice type

#[tokio::test]
async fn the_reconcile_job_leaves_a_paired_row_to_the_driver_and_only_expires_it() {
    let pw = Box::pin(with_machine()).await;
    pw.listed().await;
    let (_, created) = pw.call("POST", SERVERS, Some(pw.body("box-home"))).await;
    let id = created["id"].as_str().unwrap().to_owned();
    pw.w.t.app.platform.move_servers_reconcile().await.unwrap();
    assert_eq!(pw.column(&id, "state").await.as_deref(), Some("requested"));
    pw.w.t
        .clock
        .advance(jiff::SignedDuration::from_secs(73 * 3600));
    pw.w.t.app.platform.move_servers_reconcile().await.unwrap();
    assert_eq!(pw.column(&id, "state").await.as_deref(), Some("failed"));
    assert!(pw.column(&id, "error").await.unwrap().contains("expired"));
    assert!(
        !pw.w
            .t
            .app
            .platform
            .move_servers()
            .has_token(id.parse().unwrap())
            .await
            .unwrap()
    );
    pw.stop().await;
}

#[test]
fn the_paired_choice_is_the_one_a_paired_server_comes_from() {
    use wrapt_relocation_api::ServerProvider;
    assert_eq!(Choice::of(ServerProvider::Paired), Choice::PairedMachine);
    assert_eq!(Via::parse("link"), Some(Via::Link));
}

// ------------------------------------------------------------------ the forwarded headers

#[test]
fn the_agent_forwards_every_move_header_of_the_protocol() {
    let allowed: Vec<String> = MOVE_FORWARD_HEADERS
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    for header in [
        protocol::HEADER_RECEIVE,
        protocol::HEADER_SEQ,
        protocol::HEADER_MAC,
        protocol::HEADER_NONCE,
        protocol::HEADER_ANSWER_MAC,
        "content-type",
        "content-length",
    ] {
        assert!(
            allowed.contains(&header.to_ascii_lowercase()),
            "{header} is not forwarded"
        );
    }
    // And nothing else of Wrapt's own: every forwarded header is a content header or a move one.
    for header in &allowed {
        assert!(
            header.starts_with("x-wrapt-move-") || header.starts_with("content-"),
            "{header}"
        );
    }
}

#[tokio::test]
async fn a_machine_whose_link_is_live_in_another_process_is_refused_at_create_and_leaves_nothing() {
    // OV4g3 D7: the live answer of a machine needs the process that holds its link; this one
    // keeps saying so, and records nothing.
    let mut pw = bare(&[], true).await;
    pw.machine = Some(pair_machine(&pw.w).await);
    let admin = pw.w.t.test.admin();
    sqlx::query("UPDATE threads.runner_pairing SET link_state = 'connected' WHERE id = $1")
        .bind(pw.machine().pairing)
        .execute(admin)
        .await
        .unwrap();
    let (status, answer) = pw.call("POST", SERVERS, Some(pw.body("box-home"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["reason"], "move_paired_unavailable", "{answer}");
    assert_eq!(answer["machine_reason"], "other_process", "{answer}");
    assert!(
        answer["detail"]
            .as_str()
            .unwrap()
            .contains("This machine is connected to another Wrapt process."),
        "{answer}"
    );
    assert_eq!(pw.rows().await, 0, "no server row");
    let reserved: bool = sqlx::query_scalar(
        "SELECT home_reserved_at IS NOT NULL FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(pw.machine().pairing)
    .fetch_one(admin)
    .await
    .unwrap();
    assert!(!reserved, "no reservation");
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'threads.runner_home_grant'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(grants, 0, "no grant");
    pw.stop().await;
}
