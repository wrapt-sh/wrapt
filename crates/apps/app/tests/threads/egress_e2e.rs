//! The egress tier end to end (AG3 plan G4 step 2): the real app on its sandbox listener, a fake
//! `EgressDirectory` with one sandbox on `127.0.0.1`, a live agent grant for it, a service
//! account, and `wrapt_egress` started in process against the app. Needs
//! `WRAPT_TEST_DATABASE_URL`.
//!
//! The egress tier reaches the core through a small forwarder that records the session answers
//! (so the tests know which tokens existed) and, once, drops the answer to a records post after
//! the core applied it, so the tier retries the same batch under the same `Idempotency-Key`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use support::{TOM, TestApp, config, grant_platform_roles, load_fixture_people, mcp};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wrapt_app::{AppBuilder, Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind, Role, Scope};
use wrapt_core::time::{Clock, SystemClock, Timestamp};
use wrapt_db::Tx;
use wrapt_egress::{Deps, Resolve, Running, Settings, start};
use wrapt_egress_api::internal::{EgressDenial, Integrations, SandboxEgress};
use wrapt_egress_api::{
    AddressGuard, DirectoryError, EffectivePolicy, EgressDirectory, GlobalLists, PolicyInputs,
};
use wrapt_identity::{Binding, CreateServiceAccount, NewAgentGrant};
use wrapt_mcp::{HttpFetcher, NameLookup};
use wrapt_testkit::TestDb;

const SANDBOX: &str = "sb-e2e-1";
const SUBJECT: &str = "TH-1";
const DOMAIN: &str = "sb.wrapt.example";

// ------------------------------------------------------------------ fakes

/// One sandbox on loopback; the policy answers both the egress tier's directory and
/// `internet.fetch`'s `policy_for_subject`; it counts the calls to `record_denials`.
struct FakeDirectory {
    policy: EffectivePolicy,
    denials: Mutex<Vec<EgressDenial>>,
    denial_calls: Mutex<usize>,
}

impl FakeDirectory {
    fn new(policy: EffectivePolicy) -> Arc<Self> {
        Arc::new(Self {
            policy,
            denials: Mutex::new(Vec::new()),
            denial_calls: Mutex::new(0),
        })
    }

    fn denials(&self) -> Vec<EgressDenial> {
        self.denials.lock().unwrap().clone()
    }
}

#[async_trait]
impl EgressDirectory for FakeDirectory {
    async fn sandboxes(&self, _cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        Ok(vec![SandboxEgress {
            sandbox: SANDBOX.to_owned(),
            subject: SUBJECT.to_owned(),
            addresses: vec!["127.0.0.1".parse().unwrap()],
            policy: self.policy.clone(),
            integrations: Integrations::default(),
        }])
    }

    async fn policy_for_subject(
        &self,
        _cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        Ok((subject == SUBJECT).then(|| self.policy.clone()))
    }

    async fn record_denials(
        &self,
        _cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError> {
        *self.denial_calls.lock().unwrap() += 1;
        self.denials.lock().unwrap().extend_from_slice(denials);
        Ok(())
    }
}

fn policy() -> EffectivePolicy {
    let lists = GlobalLists::parse(
        "allowed.example\ndeny-wins.example\n",
        "deny-wins.example\n",
        "",
    )
    .unwrap();
    EffectivePolicy::compute(&lists, &PolicyInputs::default())
}

/// Resolves the names of the test to local servers (the proxy's resolver).
struct Names(HashMap<String, Vec<SocketAddr>>);

impl Resolve for Names {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.0.get(host).cloned().unwrap_or_default()) })
    }
}

/// The same names for `internet.fetch`.
struct FetchNames(SocketAddr);

impl NameLookup for FetchNames {
    fn lookup<'a>(
        &'a self,
        _host: &'a str,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        let addr = self.0;
        Box::pin(async move { Ok(vec![addr]) })
    }
}

/// A TCP echo server and the HTTP page `internet.fetch` reads, on one port each.
async fn spawn_echo() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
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
    addr
}

async fn spawn_page() -> SocketAddr {
    let app = Router::new().fallback(|| async {
        let mut res = Response::new(Body::from("fictional page"));
        res.headers_mut()
            .insert("content-type", "text/plain".parse().unwrap());
        res
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

// ------------------------------------------------------------------ the forwarder

#[derive(Default)]
struct Forwarded {
    /// Every token the core handed out through a session answer.
    tokens: Mutex<Vec<String>>,
    /// Every records post that arrived: (idempotency key, answered to the tier).
    record_posts: Mutex<Vec<(String, bool)>>,
    drop_first_records_answer: AtomicBool,
}

#[derive(Clone)]
struct Forwarder {
    core: String,
    client: reqwest::Client,
    seen: Arc<Forwarded>,
}

async fn forward(
    State(f): State<Forwarder>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let url = format!("{}{}", f.core, uri.path_and_query().unwrap());
    let mut request = f.client.request(method, url).body(body);
    for (name, value) in &headers {
        if !["host", "content-length", "connection", "transfer-encoding"].contains(&name.as_str()) {
            request = request.header(name, value);
        }
    }
    let Ok(answer) = request.send().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let status = answer.status();
    let answer_headers = answer.headers().clone();
    let bytes = answer.bytes().await.unwrap_or_default();

    if uri.path().ends_with("/session")
        && status.is_success()
        && let Ok(v) = serde_json::from_slice::<Value>(&bytes)
        && let Some(token) = v["token"].as_str()
    {
        f.seen.tokens.lock().unwrap().push(token.to_owned());
    }
    if uri.path() == "/api/internal/sandbox/egress/records" {
        let key = headers
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let drop_it = f
            .seen
            .drop_first_records_answer
            .swap(false, Ordering::SeqCst);
        f.seen.record_posts.lock().unwrap().push((key, !drop_it));
        if drop_it {
            // The core applied the batch; the tier never hears it.
            return StatusCode::BAD_GATEWAY.into_response();
        }
    }
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    for (name, value) in &answer_headers {
        if !["content-length", "transfer-encoding", "connection"].contains(&name.as_str()) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

// ------------------------------------------------------------------ the rig

struct Rig {
    t: TestApp,
    directory: Arc<FakeDirectory>,
    egress: Running,
    seen: Arc<Forwarded>,
    http: reqwest::Client,
    grant: wrapt_core::id::GrantId,
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

impl Rig {
    async fn start() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let echo = spawn_echo().await;
        let page = spawn_page().await;
        let directory = FakeDirectory::new(policy());

        // The app on the system clock (the egress tier compares session expiry with it).
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let sandbox_listen = format!("127.0.0.1:{}", free_port());
        let build = |egress_accounts: Vec<uuid::Uuid>| {
            let mut cfg = config(&test, &[("WRAPT__SERVER__SANDBOX_LISTEN", &sandbox_listen)]);
            cfg.sandbox.egress_accounts = egress_accounts;
            let fetcher = HttpFetcher::new(
                AddressGuard::new().with_exempt(page),
                Arc::new(FetchNames(page)),
            )
            .unwrap();
            let provider = directory.clone();
            let test = &test;
            async move {
                build_with(
                    cfg,
                    ProcessRole::Server,
                    Overrides {
                        db: Some(support::app_pool(test).await),
                        internet_fetcher: Some(Arc::new(fetcher)),
                        extra: vec![Box::new(move |app: &mut AppBuilder| {
                            app.egress_directory(provider);
                        })],
                        ..Overrides::default()
                    },
                )
                .await
                .unwrap()
            }
        };
        // The egress tier's service account exists first, so the app can list it
        // (`[sandbox] egress_accounts`); the app is then built again on the same database.
        let first = build(vec![]).await;
        let system = Ctx::system("test", Arc::new(SystemClock));
        let account = first
            .platform
            .identity
            .service_accounts()
            .create(
                &system,
                CreateServiceAccount {
                    name: "egress-tier".to_owned(),
                    scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                    expires_in_days: None,
                },
            )
            .await
            .unwrap();
        drop(first);
        let service = account.token;
        let app = build(vec![account.id]).await;
        let t = TestApp {
            test,
            app,
            clock: wrapt_testkit::manual_clock(),
        };
        load_fixture_people(&t).await;

        // The sandbox listener, for real.
        let sandbox_app = wrapt_app::http::sandbox_app(&t.app).unwrap();
        let listener = TcpListener::bind(&sandbox_listen).await.unwrap();
        tokio::spawn(wrapt_app::http::serve(
            listener,
            sandbox_app,
            tokio_util::sync::CancellationToken::new(),
        ));

        // The thread's grant.
        let grant = issue_grant(&t).await;

        // The forwarder between the egress tier and the core.
        let seen = Arc::new(Forwarded::default());
        let forwarder = Forwarder {
            core: format!("http://{sandbox_listen}"),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            seen: seen.clone(),
        };
        let fwd_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fwd_url = format!("http://{}", fwd_listener.local_addr().unwrap());
        let router = Router::new().fallback(forward).with_state(forwarder);
        tokio::spawn(async move { axum::serve(fwd_listener, router).await.unwrap() });

        let mut settings = Settings::new(&fwd_url, &service, DOMAIN);
        settings.proxy_listen = "127.0.0.1:0".parse().unwrap();
        settings.inject_listen = "127.0.0.1:0".parse().unwrap();
        settings.directory_poll_ms = 50;
        settings.session_poll_ms = 50;
        settings.records_flush_ms = 30;
        settings.connect_timeout_ms = 2000;
        let egress = start(
            settings,
            Deps {
                guard: AddressGuard::new().with_exempt(echo),
                resolver: Arc::new(Names(HashMap::from([
                    ("allowed.example".to_owned(), vec![echo]),
                    ("deny-wins.example".to_owned(), vec![echo]),
                ]))),
            },
        )
        .await
        .unwrap();

        let rig = Self {
            t,
            directory,
            egress,
            seen,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            grant: grant.id,
        };
        rig.ready().await;
        rig
    }

    async fn ready(&self) {
        let state = self.egress.state.clone();
        eventually("sandbox bound with a session", || {
            state.lookup("127.0.0.1".parse().unwrap()).is_ok() && state.session(SANDBOX).is_some()
        })
        .await;
    }

    /// An MCP `tools/call` through the injecting `mcp.` route, with `authorization` when given.
    async fn call(&self, authorization: Option<&str>, tool: &str, args: Value) -> (u16, String) {
        let mut request = self
            .http
            .post(format!("http://{}/mcp", self.egress.inject_addr))
            .header("host", format!("mcp.{DOMAIN}"))
            .body(mcp::envelope_body(
                1,
                "tools/call",
                json!({"name": tool, "arguments": args}),
            ));
        for (k, v) in mcp::envelope_headers("tools/call", Some(tool)) {
            request = request.header(k, v);
        }
        if let Some(authorization) = authorization {
            request = request
                .header("authorization", authorization)
                .header("x-workplace-sandbox", "sb-someone-else");
        }
        let answer = request.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.text().await.unwrap())
    }

    /// `CONNECT host:443` through the proxy: the status line's code.
    async fn connect(&self, host: &str) -> u16 {
        let mut s = TcpStream::connect(self.egress.proxy_addr).await.unwrap();
        let target = format!("{host}:443");
        s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut raw = Vec::new();
        let mut byte = [0u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut byte))
                .await
                .unwrap()
                .unwrap();
            if n == 0 {
                break;
            }
            raw.push(byte[0]);
        }
        String::from_utf8_lossy(&raw)
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0)
    }

    /// `(action, outcome, actor type, details)` of the egress audit rows, oldest first.
    async fn rows(&self) -> Vec<(String, String, String, Value)> {
        self.t.app.flush_audit().await;
        let rows: Vec<(String, String, Value, Value)> = sqlx::query_as(
            "SELECT action, outcome, actor, details FROM audit.entry \
             WHERE action LIKE 'egress.%' ORDER BY occurred_at, id",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap();
        rows.into_iter()
            .map(|(action, outcome, actor, details)| {
                (
                    action,
                    outcome,
                    actor["type"].as_str().unwrap_or_default().to_owned(),
                    details,
                )
            })
            .collect()
    }
}

/// A sandbox-bound grant for Tom's thread, on the system clock, with the internet toolset.
async fn issue_grant(t: &TestApp) -> wrapt_identity::AgentGrant {
    let identity = &t.app.platform.identity;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let now = clock.now();
    let principal = Principal::new(TOM, Role::Member, PrincipalKind::Session).with_auth_time(now);
    let cx = Ctx::builder(Actor::User { user_id: TOM }, principal, clock.clone())
        .build()
        .unwrap();
    let expires_at = Timestamp::from_jiff(
        now.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let grant = identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: TOM,
                subject: SUBJECT.parse().unwrap(),
                scopes: ["tasks:read", "links:read", "internet:read"]
                    .iter()
                    .map(|s| s.parse().unwrap())
                    .collect(),
                data_classes: vec![],
                resource_limit: None,
                toolsets: vec!["core".to_owned(), "internet".to_owned()],
                policies: json!({"*": {"mode": "review"}}),
                binding: Binding::Sandbox,
                sandbox_id: Some(SANDBOX.to_owned()),
                expires_at,
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    grant
}

async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..250 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn structured(body: &str) -> Value {
    let v: Value = serde_json::from_str(body).unwrap_or_else(|_| panic!("not JSON: {body}"));
    v["result"]["structuredContent"].clone()
}

// ------------------------------------------------------------------ the tests

#[tokio::test(flavor = "multi_thread")]
async fn the_mcp_route_runs_as_the_threads_agent_and_the_client_never_holds_a_token() {
    let rig = Rig::start().await;
    let mut client_saw = String::new();

    // No credential from the client.
    let (status, body) = rig.call(None, "wrapt_whoami", json!({})).await;
    assert_eq!(status, 200, "{body}");
    let me = structured(&body);
    assert_eq!(me["kind"], "agent", "{body}");
    assert_eq!(me["agent"]["subject"]["ref"], SUBJECT);
    assert_eq!(me["agent"]["grant_id"], rig.grant.to_string());
    assert_eq!(me["user"]["handle"], "@tom");
    client_saw.push_str(&body);

    // A forged Authorization and sandbox id change nothing.
    let (status, body) = rig
        .call(
            Some("Bearer hrn_agt_FAKE-forged-by-the-client"),
            "wrapt_whoami",
            json!({}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let me = structured(&body);
    assert_eq!(me["agent"]["grant_id"], rig.grant.to_string());
    assert_eq!(me["agent"]["subject"]["ref"], SUBJECT);
    client_saw.push_str(&body);

    // Revoke the grant: the next call fails, whatever the egress tier has cached.
    rig.t
        .app
        .platform
        .identity
        .agent_grants()
        .revoke(
            &Ctx::system("test", Arc::new(SystemClock)),
            rig.grant,
            "e2e",
        )
        .await
        .unwrap();
    let (status, body) = rig.call(None, "wrapt_whoami", json!({})).await;
    assert_ne!(status, 200, "a revoked grant must not work: {body}");
    client_saw.push_str(&body);
    // Once the tier has seen the 410 it stops injecting at all.
    let state = rig.egress.state.clone();
    eventually("the tier dropped the revoked session", || {
        state.session(SANDBOX).is_none()
    })
    .await;
    let (status, body) = rig.call(None, "wrapt_whoami", json!({})).await;
    assert_ne!(status, 200, "{body}");
    client_saw.push_str(&body);

    // Every token the core issued stayed on the core's side of the tier.
    let tokens = rig.seen.tokens.lock().unwrap().clone();
    assert!(!tokens.is_empty(), "the tier fetched at least one session");
    for token in tokens {
        assert!(!client_saw.contains(&token), "a token reached the client");
    }
    rig.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_decisions_become_audit_rows_and_a_retried_batch_counts_a_denial_once() {
    let rig = Rig::start().await;
    rig.seen
        .drop_first_records_answer
        .store(true, Ordering::SeqCst);

    // The denial goes first, so it is in the batch whose answer is lost.
    assert_eq!(rig.connect("blocked.example").await, 403);
    let seen = rig.seen.clone();
    eventually("the first records post was made and lost", || {
        !seen.record_posts.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(rig.connect("allowed.example").await, 200);

    let mut rows = Vec::new();
    for _ in 0..250 {
        rows = rig.rows().await;
        let connect = rows.iter().filter(|r| r.0 == "egress.connect").count();
        let retried = seen.record_posts.lock().unwrap().len() >= 2;
        if connect >= 2 && retried {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let connects: Vec<_> = rows.iter().filter(|r| r.0 == "egress.connect").collect();
    assert_eq!(
        connects.len(),
        2,
        "one row per decision, no duplicates: {rows:?}"
    );
    let denied: Vec<_> = connects
        .iter()
        .filter(|r| r.3["decision"] == "deny")
        .collect();
    let allowed: Vec<_> = connects
        .iter()
        .filter(|r| r.3["decision"] == "allow")
        .collect();
    assert_eq!(denied.len(), 1, "{rows:?}");
    assert_eq!(allowed.len(), 1, "{rows:?}");
    assert_eq!(denied[0].1, "denied");
    assert_eq!(denied[0].3["host"], "blocked.example");
    assert_eq!(denied[0].3["reason"], "not_allowed");
    assert_eq!(denied[0].3["sandbox"], SANDBOX);
    assert_eq!(denied[0].3["subject"], SUBJECT);
    assert_eq!(allowed[0].1, "success");
    assert_eq!(allowed[0].3["host"], "allowed.example");
    // Written as the thread's agent, not as the service account.
    assert!(connects.iter().all(|r| r.2 == "agent"), "{rows:?}");

    // The lost answer made the tier post the same batch again under the same key.
    let posts = rig.seen.record_posts.lock().unwrap().clone();
    assert!(posts.len() >= 2, "{posts:?}");
    assert_eq!(
        posts[0].0, posts[1].0,
        "the retry keeps the idempotency key"
    );
    assert!(!posts[0].1, "the first answer was lost");

    // The directory heard the denial exactly once.
    let denials = rig.directory.denials();
    assert_eq!(denials.len(), 1, "{denials:?}");
    assert_eq!(denials[0].host, "blocked.example");
    assert_eq!(denials[0].reason, "not_allowed");
    assert_eq!(*rig.directory.denial_calls.lock().unwrap(), 1);
    rig.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn internet_fetch_and_the_proxy_decide_alike_for_the_same_host_and_policy() {
    let rig = Rig::start().await;
    // (host, the proxy lets it through, the reason of a refusal)
    let cases = [
        ("allowed.example", true, None),
        ("blocked.example", false, Some("not_allowed")),
        ("deny-wins.example", false, Some("deny_listed")),
    ];
    for (host, allowed, reason) in cases {
        let proxy = rig.connect(host).await;
        let (status, body) = rig
            .call(
                None,
                "internet_fetch",
                json!({"url": format!("http://{host}/doc")}),
            )
            .await;
        assert_eq!(status, 200, "{host}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        let is_error = v["result"]["isError"] == true;
        assert_eq!(proxy == 200, allowed, "proxy on {host}");
        assert_eq!(!is_error, allowed, "fetch on {host}: {body}");
        if let Some(reason) = reason {
            assert!(
                v["result"]["structuredContent"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(reason),
                "{host}: {body}"
            );
        } else {
            assert_eq!(structured(&body)["content"]["text"], "fictional page");
            assert_eq!(structured(&body)["content"]["trust"], "untrusted");
        }
    }

    // Both channels wrote their rows for the same hosts with the same reasons.
    let mut rows = Vec::new();
    for _ in 0..250 {
        rows = rig.rows().await;
        if rows.iter().filter(|r| r.0 == "egress.connect").count() >= 3
            && rows.iter().filter(|r| r.0 == "egress.fetch").count() >= 3
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for channel in ["egress.connect", "egress.fetch"] {
        let mut decided: Vec<(String, String, Option<String>)> = rows
            .iter()
            .filter(|r| r.0 == channel)
            .map(|r| {
                (
                    r.3["host"].as_str().unwrap().to_owned(),
                    r.3["decision"].as_str().unwrap().to_owned(),
                    r.3["reason"].as_str().map(str::to_owned),
                )
            })
            .collect();
        decided.sort();
        assert_eq!(
            decided,
            [
                ("allowed.example".to_owned(), "allow".to_owned(), None),
                (
                    "blocked.example".to_owned(),
                    "deny".to_owned(),
                    Some("not_allowed".to_owned())
                ),
                (
                    "deny-wins.example".to_owned(),
                    "deny".to_owned(),
                    Some("deny_listed".to_owned())
                ),
            ],
            "{channel}"
        );
    }
    // The fetch rows are the agent's own.
    assert!(
        rows.iter()
            .filter(|r| r.0 == "egress.fetch")
            .all(|r| r.2 == "agent")
    );
    // Every denial, from both channels, reached the directory.
    let denials = rig.directory.denials();
    assert_eq!(
        denials
            .iter()
            .filter(|d| d.channel == wrapt_egress_api::internal::Channel::Fetch)
            .count(),
        2
    );
    rig.egress.shutdown().await;
}
