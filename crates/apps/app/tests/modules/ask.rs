//! Home's Ask through the composed app (HL2, ADR-0129): the real MCP gateway, the real `agent_loop`
//! and a fake Anthropic server (wiremock). Needs `WRAPT_TEST_DATABASE_URL`. Fictional data only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::type_complexity
)]

use crate::support;

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config, get_with, http_app,
    load_fixture_people, send, session_cx, sign_in,
};
use tokio::sync::Notify;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};
use wrapt_app::{AppBuilder, ProcessRole};
use wrapt_core::Ctx;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::time::Clock;
use wrapt_http::HttpApp;
use wrapt_mcp_api::{Access, ToolOutput, ToolSpec, Toolset};
use wrapt_testkit::TestDb;

const KEY: &str = "sk-ant-test-fake-0000";
const KEY_ENV: &str = "WRAPT__AI__ANTHROPIC__API_KEY";
const BASE_URL_ENV: &str = "WRAPT__AI__ANTHROPIC__BASE_URL";

// ---------------------------------------------------------------- the fake provider

/// One scripted answer of the fake Messages API.
struct Step {
    body: Value,
    delay: Option<Duration>,
}

fn message(stop: &str, content: Value) -> Step {
    Step {
        body: json!({"id": "msg_fictional", "type": "message", "role": "assistant",
            "model": "claude-opus-5-5", "content": content, "stop_reason": stop,
            "stop_sequence": null,
            "usage": {"input_tokens": 12, "output_tokens": 4}}),
        delay: None,
    }
}

fn text(answer: &str) -> Step {
    message("end_turn", json!([{"type": "text", "text": answer}]))
}

fn truncated() -> Step {
    let mut step = message("max_tokens", json!([{"type": "text", "text": "cut of"}]));
    step.delay = Some(Duration::from_secs(3));
    step
}

fn tool_use(calls: &[(&str, Value)]) -> Step {
    static IDS: AtomicUsize = AtomicUsize::new(0);
    let blocks: Vec<Value> = calls
        .iter()
        .map(|(name, input)| {
            json!({"type": "tool_use", "id": format!("toolu_{}", IDS.fetch_add(1, Ordering::SeqCst)),
                "name": name, "input": input})
        })
        .collect();
    message("tool_use", Value::Array(blocks))
}

#[derive(Clone, Default)]
struct Script(Arc<Mutex<VecDeque<(Value, Option<Duration>)>>>);

impl Script {
    fn push(&self, steps: Vec<Step>) {
        self.0
            .lock()
            .unwrap()
            .extend(steps.into_iter().map(|s| (s.body, s.delay)));
    }
}

impl Respond for Script {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        let (body, delay) = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| (text("An unscripted answer.").body, None));
        let response = ResponseTemplate::new(200).set_body_json(body);
        match delay {
            Some(delay) => response.set_delay(delay),
            None => response,
        }
    }
}

// ---------------------------------------------------------------- probe tools

#[derive(Clone)]
struct Probes {
    /// The gated tool has started.
    started: Arc<Notify>,
    /// Lets the gated tool return.
    release: Arc<Notify>,
    reads: Arc<AtomicUsize>,
    writes: Arc<AtomicUsize>,
}

impl Probes {
    fn new() -> Self {
        Self {
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            reads: Arc::new(AtomicUsize::new(0)),
            writes: Arc::new(AtomicUsize::new(0)),
        }
    }
}

fn schema() -> schemars::Schema {
    schemars::json_schema!({"type": "object",
        "properties": {"project": {"type": "string"}}, "additionalProperties": false})
}

fn write_schema() -> schemars::Schema {
    schemars::json_schema!({"type": "object",
        "properties": {"idempotency_key": {"type": "string"}, "reason": {"type": "string"},
            "confidence": {"type": "number"}},
        "required": ["idempotency_key"], "additionalProperties": false})
}

fn probe(
    name: &'static str,
    toolset: Toolset,
    access: Access,
    scope: &'static str,
    classes: &'static [DataClass],
    handler: wrapt_mcp_api::ToolHandler,
) -> ToolSpec {
    let scopes: &'static [&'static str] = match scope {
        "loops:read" => &["loops:read"],
        _ => &["loops:write"],
    };
    ToolSpec {
        name,
        title: "Probe",
        description: "probe keywords first. A fictional tool for the Ask tests.",
        toolset,
        access,
        scopes,
        data_classes: classes,
        external_channel: false,
        untrusted_output: false,
        input: if access == Access::Write {
            write_schema
        } else {
            schema
        },
        output: schema,
        always_load: true,
        expensive: false,
        run_scoped: false,
        handler,
    }
}

fn probe_tools(p: &Probes) -> Vec<ToolSpec> {
    let reads = p.reads.clone();
    let writes = p.writes.clone();
    let (started, release) = (p.started.clone(), p.release.clone());
    vec![
        probe(
            "loops.ask_probe_read",
            Toolset::Loops,
            Access::Read,
            "loops:read",
            &[],
            Arc::new(move |_| {
                reads.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(ToolOutput::ok(json!({"probe": "read"}))) })
            }),
        ),
        probe(
            "loops.ask_probe_write",
            Toolset::LoopsWrite,
            Access::Write,
            "loops:write",
            &[],
            Arc::new(move |_| {
                writes.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(ToolOutput::ok(json!({"probe": "write"}))) })
            }),
        ),
        probe(
            "loops.ask_probe_gated",
            Toolset::Loops,
            Access::Read,
            "loops:read",
            &[DataClass::Revenue],
            Arc::new(move |_| {
                let (started, release) = (started.clone(), release.clone());
                Box::pin(async move {
                    started.notify_one();
                    release.notified().await;
                    Ok(ToolOutput::ok(json!({"probe": "gated"})))
                })
            }),
        ),
    ]
}

// ---------------------------------------------------------------- the world

struct World {
    t: TestApp,
    app: HttpApp,
    server: MockServer,
    script: Script,
    probes: Probes,
    cookie: String,
    csrf: String,
}

impl World {
    /// A member's (Tom's) session on an app with the probe tools; `key` configures the provider.
    async fn new(key: bool) -> Self {
        Self::with(TOM, key, &[]).await
    }

    async fn with(user: UserId, key: bool, classes: &[DataClass]) -> Self {
        let server = MockServer::start().await;
        let script = Script::default();
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(script.clone())
            .mount(&server)
            .await;
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let uri = server.uri();
        let mut settings = Vec::new();
        if key {
            settings.push((KEY_ENV, KEY));
            settings.push((BASE_URL_ENV, uri.as_str()));
        }
        let cfg = config(&test, &settings);
        let probes = Probes::new();
        let specs = probe_tools(&probes);
        let t = build_on(
            test,
            cfg,
            ProcessRole::Server,
            vec![Box::new(move |b: &mut AppBuilder| {
                for spec in specs {
                    b.mcp_tool(spec);
                }
            })],
        )
        .await;
        load_fixture_people(&t).await;
        let cx = Ctx::system("test.ask", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        for class in classes {
            sqlx::query(
                "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at)
                 VALUES ($1, 'user', $2, $3, 'fictional test grant', $2, now())",
            )
            .bind(uuid::Uuid::now_v7())
            .bind(user.as_uuid())
            .bind(class.as_str())
            .execute(t.test.admin())
            .await
            .unwrap();
        }
        t.app.platform.identity.evict_cached_all();
        let app = http_app(&t);
        let cookie = sign_in(&app, user).await;
        let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
        Self {
            t,
            app,
            server,
            script,
            probes,
            cookie,
            csrf,
        }
    }

    fn post(&self, uri: &str, body: &Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &self.csrf)
            .header("idempotency-key", uuid::Uuid::now_v7().simple().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// `POST /api/v1/asks`: the status and the body.
    async fn ask(&self, project: &str, question: &str) -> (u16, Value) {
        let res = send(
            &self.app,
            self.post(
                "/api/v1/asks",
                &json!({"question": question, "project": project}),
            ),
            None,
        )
        .await;
        (res.status().as_u16(), body_json(res).await)
    }

    async fn get_ask(&self, id: &str) -> Value {
        body_json(
            send(
                &self.app,
                get_with(&format!("/api/v1/asks/{id}"), &self.cookie),
                None,
            )
            .await,
        )
        .await
    }

    /// Waits until the turn is no longer running; returns the ask.
    async fn settle(&self, id: &str) -> Value {
        for _ in 0..600 {
            let ask = self.get_ask(id).await;
            if ask["state"] != "running" {
                return ask;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the turn did not end: {}", self.get_ask(id).await);
    }

    /// The bodies of the requests the provider received.
    async fn requests(&self) -> Vec<Value> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    /// The live Ask grant (the latest `ask:` subject).
    async fn grant(&self) -> GrantId {
        let id: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM identity.agent_grant WHERE subject_ref LIKE 'ask:%' ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(self.t.test.admin())
        .await
        .unwrap();
        GrantId::from_uuid(id)
    }

    /// Waits until the provider has received `n` requests.
    async fn until_requests(&self, n: usize) {
        for _ in 0..600 {
            if self.server.received_requests().await.unwrap().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the provider did not receive {n} requests");
    }
}

fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The tool-result blocks of the last user message of a provider request.
fn tool_results(request: &Value) -> Vec<Value> {
    request["messages"]
        .as_array()
        .and_then(|m| m.last())
        .and_then(|m| m["content"].as_array())
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "tool_result")
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------- through the real gateway

#[tokio::test]
async fn a_members_turn_lists_and_calls_read_tools_only_and_the_audit_names_the_ask() {
    let w = World::new(true).await;
    w.script.push(vec![
        tool_use(&[("loops_ask_probe_read", json!({}))]),
        tool_use(&[
            ("loops_ask_probe_write", json!({})),
            (
                "internet_fetch",
                json!({"url": "https://docs.example/page"}),
            ),
        ]),
        text("All read."),
    ]);
    let (status, ask) = w.ask("default", "What probes exist?").await;
    assert_eq!(status, 202, "{ask}");
    let id = ask["id"].as_str().unwrap().to_owned();
    let done = w.settle(&id).await;
    assert_eq!(done["state"], "answered", "{done}");
    let requests = w.requests().await;
    assert_eq!(requests.len(), 3, "{requests:?}");

    // What the model is offered.
    let offered = tool_names(&requests[0]);
    assert!(
        offered.contains(&"loops_ask_probe_read".to_owned()),
        "{offered:?}"
    );
    assert!(offered.contains(&"loops_list".to_owned()), "{offered:?}");
    for hidden in [
        "loops_ask_probe_write",
        "loops_ask_probe_gated",
        "loops_create",
        "internet_fetch",
        "internet_search",
    ] {
        assert!(
            !offered.contains(&hidden.to_owned()),
            "{hidden} in {offered:?}"
        );
    }

    // The read ran; the write and the outside fetch were refused by the toolbelt.
    assert_eq!(w.probes.reads.load(Ordering::SeqCst), 1);
    assert_eq!(w.probes.writes.load(Ordering::SeqCst), 0);
    let first = tool_results(&requests[1]);
    assert_eq!(first.len(), 1);
    assert!(first[0]["is_error"] != true, "{first:?}");
    assert!(first[0].to_string().contains("probe"), "{first:?}");
    let refused = tool_results(&requests[2]);
    assert_eq!(refused.len(), 2, "{refused:?}");
    for result in &refused {
        assert_eq!(result["is_error"], true, "{result}");
        assert!(result.to_string().contains("Unknown tool"), "{result}");
    }

    // The gateway's audit record: the Ask kind and the person. Only the admitted call reached the
    // gateway; the refused ones never did.
    w.t.app.flush_audit().await;
    let rows: Vec<(String, String, Value, Value)> = sqlx::query_as(
        "SELECT action, outcome, actor, details FROM audit.agent_call ORDER BY occurred_at, id",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (_, outcome, actor, details) = &rows[0];
    assert_eq!(outcome, "success", "{rows:?}");
    assert!(
        details.to_string().contains("loops.ask_probe_read"),
        "{details}"
    );
    assert_eq!(actor["type"], "agent", "{actor}");
    assert_eq!(actor["agent"]["kind"], "ask", "{actor}");
    assert_eq!(actor["agent"]["ref"], format!("ask:{id}"), "{actor}");
    assert_eq!(actor["user_id"], TOM.as_uuid().to_string(), "{actor}");
}

#[tokio::test]
async fn a_call_naming_another_project_is_refused_and_a_module_that_is_off_is_not_listed() {
    use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};
    let w = World::new(true).await;
    let platform = &w.t.app.platform;
    let system = Ctx::system("test.ask", w.t.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    let admin = session_cx(&w.t, MAYA, Role::Admin, 0);
    let mut ids = Vec::new();
    for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        let project = platform
            .projects
            .create(
                &admin,
                NewProject {
                    slug: slug.to_owned(),
                    name: name.to_owned(),
                    description: String::new(),
                    currency: None,
                },
            )
            .await
            .unwrap();
        ids.push(project.id);
    }
    platform
        .projects
        .add_member(&admin, ids[0], TOM, ProjectRole::Member)
        .await
        .unwrap();
    platform
        .projects
        .set_module(&admin, ids[0], "threads", false)
        .await
        .unwrap();
    platform.identity.evict_cached_all();

    w.script.push(vec![
        tool_use(&[
            ("loops_ask_probe_read", json!({"project": "beta"})),
            ("loops_ask_probe_read", json!({"project": "alpha"})),
        ]),
        text("Done."),
    ]);
    let (status, ask) = w.ask("alpha", "Anything in beta?").await;
    assert_eq!(status, 202, "{ask}");
    let done = w.settle(ask["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "answered", "{done}");
    let requests = w.requests().await;
    let offered = tool_names(&requests[0]);
    assert!(offered.contains(&"loops_list".to_owned()), "{offered:?}");
    assert!(
        !offered.iter().any(|n| n.starts_with("threads_")),
        "threads is off in alpha: {offered:?}"
    );
    let results = tool_results(&requests[1]);
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[0]["is_error"], true, "{results:?}");
    assert!(
        results[0].to_string().contains("project.mismatch"),
        "{results:?}"
    );
    assert!(results[1]["is_error"] != true, "{results:?}");
    assert_eq!(w.probes.reads.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------- B2: every step is checked

#[derive(Clone, Copy, Debug)]
enum Change {
    ClassRevoked,
    GrantRevoked,
    AgentsFrozen,
}

async fn apply(w: &World, change: Change) {
    let identity = &w.t.app.platform.identity;
    match change {
        Change::ClassRevoked => {
            sqlx::query(
                "UPDATE identity.\"grant\" SET revoked_at = now(), revoked_by = $1 WHERE principal_id = $1 AND data_class = 'revenue'",
            )
            .bind(TOM.as_uuid())
            .execute(w.t.test.admin())
            .await
            .unwrap();
            identity.evict_cached_all();
        }
        Change::GrantRevoked => {
            let system = Ctx::system("test.ask", w.t.clock.clone());
            identity
                .agent_grants()
                .revoke(&system, w.grant().await, "test: revoked mid-turn")
                .await
                .unwrap();
        }
        Change::AgentsFrozen => {
            let admin = session_cx(&w.t, MAYA, Role::Admin, 0);
            identity
                .agent_grants()
                .freeze(&admin, "test: frozen mid-turn")
                .await
                .unwrap();
        }
    }
}

fn assert_access_changed(done: &Value) {
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["turns"][0]["state"], "failed", "{done}");
    assert_eq!(
        done["turns"][0]["error"]["code"], "ask_access_changed",
        "{done}"
    );
    assert!(done["turns"][0]["answer_md"].is_null(), "{done}");
}

#[tokio::test]
async fn a_change_of_access_while_a_tool_call_is_gated_ends_the_turn_before_another_request() {
    for change in [
        Change::ClassRevoked,
        Change::GrantRevoked,
        Change::AgentsFrozen,
    ] {
        let w = World::with(TOM, true, &[DataClass::Revenue]).await;
        w.script.push(vec![
            tool_use(&[("loops_ask_probe_gated", json!({}))]),
            text("This request must never be made."),
        ]);
        let (status, ask) = w.ask("default", "Read the gated probe.").await;
        assert_eq!(status, 202, "{change:?}: {ask}");
        let id = ask["id"].as_str().unwrap().to_owned();
        w.probes.started.notified().await;
        apply(&w, change).await;
        w.probes.release.notify_one();
        let done = w.settle(&id).await;
        assert_access_changed(&done);
        assert_eq!(
            w.requests().await.len(),
            1,
            "{change:?}: the provider got a request after the change"
        );
    }
}

#[tokio::test]
async fn a_change_of_access_before_a_truncation_retry_stops_it_with_one_request() {
    for change in [Change::GrantRevoked, Change::AgentsFrozen] {
        let w = World::with(TOM, true, &[]).await;
        w.script
            .push(vec![truncated(), text("The retry must never be made.")]);
        let (status, ask) = w.ask("default", "Write a long answer.").await;
        assert_eq!(status, 202, "{change:?}: {ask}");
        let id = ask["id"].as_str().unwrap().to_owned();
        // The first answer is held back by the fake; the change lands while it is in flight.
        w.until_requests(1).await;
        apply(&w, change).await;
        let done = w.settle(&id).await;
        assert_access_changed(&done);
        assert_eq!(
            w.requests().await.len(),
            1,
            "{change:?}: the truncation retry reached the provider"
        );
    }
}

#[tokio::test]
async fn a_turn_outlives_a_ten_second_request_deadline() {
    let w = World::with(TOM, true, &[DataClass::Revenue]).await;
    w.script.push(vec![
        tool_use(&[("loops_ask_probe_gated", json!({}))]),
        text("It took a while."),
    ]);
    let (status, ask) = w.ask("default", "Read the slow probe.").await;
    assert_eq!(status, 202, "{ask}");
    let id = ask["id"].as_str().unwrap().to_owned();
    w.probes.started.notified().await;
    // Twelve seconds pass in the handler, past the gateway's 10 s default. Time is frozen only for
    // the jump, so the database traffic around it runs in real time.
    w.t.clock.advance(jiff::SignedDuration::from_secs(12));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(12)).await;
    tokio::time::resume();
    w.probes.release.notify_one();
    let done = w.settle(&id).await;
    assert_eq!(done["state"], "answered", "{done}");
    assert_eq!(done["turns"][0]["steps"][0]["state"], "done", "{done}");
    let requests = w.requests().await;
    let results = tool_results(&requests[1]);
    assert!(results[0]["is_error"] != true, "{results:?}");
    assert!(results[0].to_string().contains("gated"), "{results:?}");
}

// ---------------------------------------------------------------- availability

async fn bootstrap_ask(w: &World, request: Request<Body>) -> Value {
    let res = send(&w.app, request, None).await;
    assert_eq!(res.status(), 200);
    body_json(res).await["ask"].clone()
}

#[tokio::test]
async fn bootstrap_says_whether_ask_is_available_and_why_not() {
    let w = World::new(true).await;
    let member = bootstrap_ask(&w, get_with("/api/v1/bootstrap", &w.cookie)).await;
    assert_eq!(member, json!({"available": true, "reason": null}));

    // A guest's session.
    let guest = UserId::new();
    w.t.app
        .platform
        .identity
        .seed_users(&[wrapt_identity::SeedUser {
            id: guest,
            email: "gia@wrapt.example",
            handle: "@gia",
            display_name: "Gia Stone",
            role: Role::Guest,
        }])
        .await
        .unwrap();
    let session =
        w.t.app
            .platform
            .identity
            .start_session(wrapt_identity::StartSession::new(
                guest,
                wrapt_identity::SignInMethod::Dev,
            ))
            .await
            .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let shown = bootstrap_ask(&w, get_with("/api/v1/bootstrap", &cookie)).await;
    assert_eq!(shown, json!({"available": false, "reason": "guest"}));

    // A personal access token is not a session.
    let token = support::mcp::pat(&w.t, TOM).await;
    let mut request = get_with("/api/v1/bootstrap", "unused=1");
    request.headers_mut().remove(header::COOKIE);
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    request
        .headers_mut()
        .insert(header::HOST, "localhost:5173".parse().unwrap());
    let shown = bootstrap_ask(&w, request).await;
    assert_eq!(
        shown,
        json!({"available": false, "reason": "not_a_session"})
    );

    // The runtime override switches the route off.
    let system = Ctx::system("test.ask", w.t.clock.clone());
    w.t.app
        .platform
        .settings
        .update(
            &system,
            "ai.route_overrides",
            wrapt_settings::SettingPatch::Merge(json!({"shell.ask": {"disabled": true}})),
            None,
        )
        .await
        .unwrap();
    let shown = bootstrap_ask(&w, get_with("/api/v1/bootstrap", &w.cookie)).await;
    assert_eq!(shown, json!({"available": false, "reason": "disabled"}));
    let (status, body) = w.ask("default", "Anything?").await;
    assert_eq!(status, 503, "{body}");
}

#[tokio::test]
async fn bootstrap_says_not_configured_without_a_provider_key() {
    let w = World::new(false).await;
    let shown = bootstrap_ask(&w, get_with("/api/v1/bootstrap", &w.cookie)).await;
    assert_eq!(
        shown,
        json!({"available": false, "reason": "not_configured"})
    );
    let (status, body) = w.ask("default", "Anything?").await;
    assert_eq!(status, 503, "{body}");
    assert!(w.requests().await.is_empty());
}

// ---------------------------------------------------------------- conformance (decision 5, B1)

/// Whether `object` names an entity itself: one of its own string values (or keys) is an entity's
/// ref, or a text of it cites one as `[[REF]]` (an untrusted envelope's `source` counts).
fn names_an_entity(object: &serde_json::Map<String, Value>, keys: &BTreeSet<String>) -> bool {
    object.iter().any(|(key, item)| {
        keys.contains(key.trim())
            || match item {
                Value::String(s) => {
                    keys.contains(s.trim())
                        || s.split("[[").skip(1).any(|rest| {
                            rest.split("]]")
                                .next()
                                .and_then(|inner| inner.split('|').next())
                                .is_some_and(|r| keys.contains(r.trim()))
                        })
                }
                _ => false,
            }
    })
}

/// The entities whose title is the whole value of a field that no enclosing object anchors by a
/// ref (ADR-0129 decision 5: "a result carries an entity's fields without that entity's ref").
/// A title inside an object that names an entity (its own row, or a row above it) is that
/// entity's field and is covered by its ref; free text that merely contains a title is not a
/// field of the titled entity.
fn unanchored(
    value: &Value,
    keys: &BTreeSet<String>,
    titles: &std::collections::BTreeMap<String, String>,
    anchored: bool,
    at: &str,
    out: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            let here = anchored || names_an_entity(map, keys);
            for (key, item) in map {
                unanchored(item, keys, titles, here, &format!("{at}/{key}"), out);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                unanchored(item, keys, titles, anchored, &format!("{at}/{i}"), out);
            }
        }
        Value::String(s) if !anchored => {
            if let Some(key) = titles.get(s.trim()) {
                out.push(format!("{key} ({}) at {at}", s.trim()));
            }
        }
        _ => {}
    }
}

/// Ask reads a private page that is shared with the person (ADR-0009;
/// NTS-FR-91). When the share is removed, a new question gets nothing from the page and the old
/// answer is withheld.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn ask_reads_a_private_page_shared_with_the_person_until_the_share_is_removed() {
    let w = World::new(true).await;
    let cookie = sign_in(&w.app, MAYA).await;
    let csrf = authenticate(&w.t, &cookie).await.csrf_token.unwrap();
    let owner = async |method: &str, uri: &str, body: Value| -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = send(&w.app, request, None).await;
        let status = response.status().as_u16();
        if status == 204 {
            return (status, Value::Null);
        }
        (status, body_json(response).await)
    };
    let (_, spaces) = owner("GET", "/api/v1/notes/spaces", Value::Null).await;
    let private = spaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .clone();
    let (status, page) = owner(
        "POST",
        "/api/v1/notes",
        json!({"space_id": private, "title": "Fictional offer", "markdown": "The okapi price is 12."}),
    )
    .await;
    assert_eq!(status, 201, "{page}");
    let key = page["key"].as_str().unwrap().to_owned();
    let shares = format!("/api/v1/notes/{key}/shares");
    let ask = async || -> (Value, Value) {
        let before = w.requests().await.len();
        w.script.push(vec![
            tool_use(&[("notes_get", json!({"key": key}))]),
            text("The okapi price is 12."),
        ]);
        let (status, ask) = w.ask("default", "What is the price?").await;
        assert_eq!(status, 202, "{ask}");
        let done = w.settle(ask["id"].as_str().unwrap()).await;
        let requests = w.requests().await;
        (done, tool_results(&requests[before + 1]).remove(0))
    };

    // Not shared: the tool says there is no such page.
    let (_, result) = ask().await;
    assert!(!result.to_string().contains("okapi"), "{result}");

    let share = json!({"user_id": TOM, "role": "viewer"});
    let (status, reply) = owner("POST", &shares, share).await;
    assert_eq!(status, 201, "{reply}");
    let (done, result) = ask().await;
    assert_eq!(done["state"], "answered", "{done}");
    assert!(result.to_string().contains("okapi price"), "{result}");
    assert!(done.to_string().contains("okapi price"), "{done}");

    let gone = format!("{shares}/{}", TOM.as_uuid());
    let (status, reply) = owner("DELETE", &gone, Value::Null).await;
    assert_eq!(status, 204, "{reply}");
    let old = w.get_ask(done["id"].as_str().unwrap()).await;
    assert!(!old.to_string().contains("okapi price"), "{old}");
    let (_, result) = ask().await;
    assert!(!result.to_string().contains("okapi"), "{result}");
}

/// The prefixes of the entities a tool of this module takes by ref (the tool's module is the
/// first word of its wire name).
fn ref_prefixes(tool: &str) -> &'static [&'static str] {
    match tool.split('_').next().unwrap_or_default() {
        "meetings" => &["M"],
        "loops" => &["L"],
        "boards" => &["B"],
        "campaigns" => &["MC"],
        "crm" => &["C", "D", "P"],
        "notes" => &["N"],
        "tasks" => &["T"],
        "ab" => &["AB"],
        "review" => &["PC"],
        "threads" => &["TH"],
        "product" => &["MET"],
        "revenue" | "web" => &["C"],
        _ => &[],
    }
}

/// Property names that take words to find.
const QUERY_NAMES: &[&str] = &["query", "q", "text", "term", "search"];

/// Property names that take an entity's ref.
const REF_NAMES: &[&str] = &[
    "ref",
    "refs",
    "key",
    "id",
    "subject",
    "entity",
    "company",
    "experiment",
    "proposal",
];

/// Values for fields whose schema says only "an object" or "a string" while the tool wants a
/// particular shape (the shapes the tools' descriptions give).
fn shaped(name: &str) -> Option<Value> {
    Some(match name {
        "range" => json!({"last": "30d"}),
        "steps" => json!([{"event": "visit"}, {"event": "signup"}]),
        "series" => json!([{"id": "A", "event": "visit", "measure": {"type": "count"}}]),
        "return" => json!({"any_event": true}),
        "event" => json!("signup"),
        "window" => json!("7d"),
        "user_id" => json!("user-1"),
        "conversion" => json!("signup"),
        "number" => json!(1),
        _ => return None,
    })
}

/// Arguments a tool's own semantics need on top of its schema (for example the two numbers
/// `ab_plan_sample` wants though the schema calls them optional).
fn needs(tool: &str) -> Value {
    match tool {
        "ab_plan_sample" => json!({"metric_type": "conversion", "baseline": 0.1, "mde_rel": 0.2}),
        "product_impact" => json!({"from": "2026-10-01T00:00:00Z", "to": "2026-10-20T00:00:00Z"}),
        "product_query" => {
            json!({"series": [{"id": "A", "event": "visit", "measure": {"type": "count"}}], "range": {"last": "30d"}, "grain": "day", "namespace": NAMESPACE})
        }
        "product_account_usage"
        | "product_funnel"
        | "product_retention"
        | "product_user_activity" => {
            json!({"namespace": NAMESPACE})
        }
        "web_visitor_journey" => json!({"property": PROPERTY, "email": "visitor@acme.example"}),
        "revenue_get_customer" => json!({"company": "C-1"}),
        name if name.starts_with("web_") => json!({"property": PROPERTY}),
        _ => json!({}),
    }
}

/// Fills a schema node with a plausible value: an enum's first value, an integer at its minimum,
/// a ref for a ref-like string, the first entry of an array that needs one, the required fields
/// of an object.
fn fill_node(root: &Value, node: &Value, name: &str, a_ref: &str, word: &str) -> Value {
    if let Some(reference) = node["$ref"].as_str() {
        let target = reference
            .strip_prefix("#/")
            .and_then(|pointer| root.pointer(&format!("/{pointer}")));
        if let Some(target) = target {
            return fill_node(root, target, name, a_ref, word);
        }
    }
    if let Some(first) = node["enum"]
        .as_array()
        .and_then(|e| e.iter().find(|v| !v.is_null()))
    {
        return first.clone();
    }
    let ty = match &node["type"] {
        Value::String(s) => s.as_str(),
        Value::Array(types) => types
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .unwrap_or("string"),
        _ => "string",
    };
    let lower = name.to_lowercase();
    match ty {
        "string" => match node["format"].as_str() {
            Some("date") => json!("2026-10-10"),
            Some("date-time") => json!("2026-10-10T00:00:00Z"),
            Some("uuid") => json!("00000000-0000-7000-8000-000000000000"),
            _ => {
                if let Some(value) = shaped(&lower) {
                    value
                } else if QUERY_NAMES.contains(&lower.as_str()) {
                    json!(word)
                } else if node["pattern"].is_string() || REF_NAMES.contains(&lower.as_str()) {
                    json!(a_ref)
                } else {
                    json!(word)
                }
            }
        },
        "integer" | "number" => {
            if let Some(value) = shaped(&lower) {
                return value;
            }
            let at = node["minimum"].as_i64().unwrap_or(0).max(1);
            if ty == "integer" {
                json!(at)
            } else {
                json!(f64::from(i32::try_from(at).unwrap_or(1)))
            }
        }
        "boolean" => json!(false),
        "array" => {
            if let Some(value) = shaped(&lower) {
                return value;
            }
            if node["minItems"].as_u64().unwrap_or(0) > 0 {
                json!([fill_node(root, &node["items"], name, a_ref, word)])
            } else {
                json!([])
            }
        }
        _ => {
            if let Some(value) = shaped(&lower) {
                return value;
            }
            let mut object = serde_json::Map::new();
            let required: Vec<&str> = node["required"]
                .as_array()
                .map(|r| r.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            for field in required {
                object.insert(
                    field.to_owned(),
                    fill_node(root, &node["properties"][field], field, a_ref, word),
                );
            }
            Value::Object(object)
        }
    }
}

/// The argument objects tried for a tool: `{}`, then the required properties filled in, then the
/// same with every optional enum and query-like string. `refs` are the refs to try for a
/// ref-like property; `extra` is merged into the filled ones.
fn variants(schema: &Value, refs: &[String], word: &str, extra: &Value) -> Vec<Value> {
    let props = schema["properties"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let required: BTreeSet<String> = schema["required"]
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let fill = |only_required: bool, a_ref: &str| {
        let mut args = serde_json::Map::new();
        for (name, prop) in &props {
            let lower = name.to_lowercase();
            let optional_fill = !prop["enum"].is_null()
                || QUERY_NAMES.contains(&lower.as_str())
                || (["ref", "key", "proposal", "experiment"].contains(&lower.as_str())
                    && prop["type"] != "array");
            if required.contains(name) || (!only_required && optional_fill) {
                args.insert(name.clone(), fill_node(schema, prop, name, a_ref, word));
            }
        }
        if let Some(extra) = extra.as_object() {
            for (name, value) in extra {
                if schema["additionalProperties"] != false || props.contains_key(name) {
                    args.insert(name.clone(), value.clone());
                }
            }
        }
        Value::Object(args)
    };
    let mut out = vec![json!({})];
    for a_ref in refs {
        out.push(fill(true, a_ref));
        out.push(fill(false, a_ref));
    }
    out
}

/// The fictional web property and namespace the conformance test creates for the analytics tools.
const PROPERTY: &str = "shop";
const NAMESPACE: &str = "acme.example";

/// The toolsets whose tools answer from ClickHouse (analytics: web and product; revenue). A tool
/// of one is skipped only when the lane has no ClickHouse; every other tool must be inspected.
const STORE_TOOLSETS: &[&str] = &["web", "product", "revenue"];

/// What the sample dataset lacks and the tools need: an analytics property, an experiment from a
/// task, a thread, a pending proposal and a run of a sample loop. All fictional, all made
/// through the modules' own routes and tools.
async fn seed_extras(api: &support::integrations::Api) {
    let maya = Some(&api.maya);
    let make = async |verb: &str, uri: &str, body: Value, want: u16| {
        let (status, _, value) = api.call(maya, verb, uri, Some(&body)).await;
        assert_eq!(status, want, "{verb} {uri}: {value}");
        value
    };
    make(
        "POST",
        "/api/v1/analytics/properties?project=default",
        json!({"slug": PROPERTY, "name": "Fictional shop", "kind": "web", "namespace": NAMESPACE,
               "hosts": [{"host": "www.shop.example"}]}),
        201,
    )
    .await;
    let task = make(
        "POST",
        "/api/v1/tasks?project=default",
        json!({"title": "Test the pricing page", "type": "ab"}),
        201,
    )
    .await;
    make(
        "POST",
        "/api/v1/ab?project=default",
        json!({
            "title": "Annual plan first",
            "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
            "origin_task": task["key"], "surface": "web", "results_mode": "manual",
            "variants": [
                {"key": "A", "name": "Monthly first", "description": "Today", "weight": 0.5},
                {"key": "B", "name": "Annual first", "description": "Annual on top", "weight": 0.5}
            ],
            "metrics": [{"name": "Checkout start rate", "role": "primary"}]
        }),
        201,
    )
    .await;
    // The control plane's announce: threads need an enabled runner profile.
    sqlx::query(
        "WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING",
    )
    .execute(api.t.test.admin())
    .await
    .unwrap();
    // A Claude account: a thread for a person with none is refused (OS5b-1).
    support::claude_account(&api.t).await;
    make(
        "POST",
        "/api/v1/threads",
        json!({"goal": "Fix the widget", "project": "default"}),
        201,
    )
    .await;
    let token = support::mcp::pat(&api.t, MAYA).await;
    let proposed = body_json(
        send(
            &api.app,
            support::mcp::call(
                "localhost:5173",
                Some(&token),
                "review_propose",
                json!({"kind": "tasks.update", "target": task["key"], "base_version": task["version"],
                       "payload": {"patch": {"title": "Fictional proposed title"}},
                       "rationale_md": "Fictional rationale", "sources": [task["key"]],
                       "confidence": 0.8, "idempotency_key": "ask-conformance"}),
            ),
            None,
        )
        .await,
    )
    .await;
    assert!(
        support::mcp::ok_content(&proposed)["proposal"].is_string(),
        "{proposed}"
    );
    // A person the property knows by email, for `web_visitor_journey`.
    sqlx::query(
        "INSERT INTO analytics.person (person_id, namespace, user_id, email, name, email_domain, first_seen, seq, created_at, updated_at)
         VALUES ($1, $2, 'user-1', 'visitor@acme.example', 'Fictional Visitor', 'acme.example', now(), 1, now(), now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(NAMESPACE)
    .execute(api.t.test.admin())
    .await
    .unwrap();
    // One run of the sample loop `L-1` (published by the sample dataset), in test mode.
    make(
        "POST",
        "/api/v1/loops/L-1:run",
        json!({"mode": "test", "version": "current"}),
        202,
    )
    .await;
}

/// The server app of the conformance test: the development configuration, an in-memory files
/// store, and the lane's ClickHouse (every registered schema applied) when there is one.
async fn conformance_app(ch: Option<&wrapt_clickhouse::testing::TestClickHouse>) -> TestApp {
    use wrapt_app::{Overrides, build_with};
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let handle = if let Some(ch) = ch {
        ch.ensure_dict_user().await;
        Some(ch.handle(ch.databases(&[
            "analytics",
            "dim",
            "revenue_raw",
            "revenue_dict",
            "revenue_api",
            "experiments",
        ])))
    } else {
        None
    };
    let app = Box::pin(build_with(
        config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            clickhouse: handle.clone(),
            files: Some((
                Arc::new(wrapt_files::store::memory::MemoryStore::new()),
                wrapt_files::FilesConfig::new("hns-test"),
            )),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    if let (Some(ch), Some(handle)) = (ch, &handle) {
        for spec in &app.clickhouse_schemas {
            wrapt_clickhouse::migrate::run(handle, spec, handle.databases(), &ch.lock())
                .await
                .unwrap();
        }
    }
    TestApp { test, app, clock }
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
#[allow(clippy::print_stderr)] // names the tools a lane without ClickHouse skips
async fn every_read_tool_ask_offers_names_the_entities_it_mentions_by_ref() {
    use wrapt_app::seed::{self, Dataset};
    // The analytics, product, web and revenue tools read ClickHouse. With the lane's ClickHouse
    // (`WRAPT_TEST_CLICKHOUSE_*`) they run against it; without it only they may be skipped, and
    // under `CI` they never are (docs/dev-setup.md, "Store tests (ClickHouse)").
    let ch = if std::env::var_os("WRAPT_TEST_CLICKHOUSE_URL").is_some()
        || std::env::var_os("CI").is_some()
    {
        // Panics under `CI` when the variables are unset.
        wrapt_clickhouse::testing::TestClickHouse::require("ask_conformance")
    } else {
        eprintln!(
            "ask conformance: WRAPT_TEST_CLICKHOUSE_URL is unset; the tools of the store-backed \
             toolsets ({STORE_TOOLSETS:?}) are skipped"
        );
        None
    };
    let t = conformance_app(ch.as_ref()).await;
    support::sync_jobs(&t).await;
    let system = Ctx::system("test.ask", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &system)
        .await
        .unwrap();
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    support::load_fixture_people(&t).await;
    t.app.platform.identity.evict_cached_all();

    // A grant as Ask issues it: the person's own session, every first-party read toolset, the
    // four restricted classes (which the person holds, as the route admits them).
    let classes = [
        DataClass::Revenue,
        DataClass::CrmPii,
        DataClass::RecordingsPrivate,
        DataClass::AnalyticsPii,
    ];
    let admin = support::session_cx(&t, MAYA, Role::Admin, 60);
    for class in classes {
        let granted = t
            .app
            .platform
            .identity
            .grant_data_class(
                &admin,
                wrapt_identity::GrantTarget::User(MAYA),
                class,
                "fictional test grant",
                None,
            )
            .await;
        // The sample seed may have granted a class already.
        if let Err(error) = granted {
            assert!(
                format!("{error:?}").contains("already granted"),
                "{error:?}"
            );
        }
    }
    t.app.platform.identity.evict_cached_all();
    let api = support::integrations::Api::from_app(t).await;
    let t = &api.t;
    seed_extras(&api).await;
    // Boards reads go through the collaboration leader the server runs.
    let (_http, tasks) = support::http_app_with_extensions(t);
    let stop = tokio_util::sync::CancellationToken::new();
    let leader = tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        Duration::from_secs(5),
        tasks,
    ));
    for _ in 0..200 {
        let ready: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM boards.collab_leader)")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let session = {
        let at = wrapt_core::Timestamp::from_jiff(t.clock.now().as_jiff());
        let principal = wrapt_core::principal::Principal::new(
            MAYA,
            Role::Admin,
            wrapt_core::principal::PrincipalKind::Session,
        )
        .with_auth_time(at)
        .with_data_classes(classes.iter().copied().collect());
        let clock: Arc<dyn wrapt_core::time::Clock> = t.clock.clone();
        Ctx::builder(wrapt_core::Actor::User { user_id: MAYA }, principal, clock)
            .build()
            .unwrap()
    };
    let mut toolsets: BTreeSet<String> = ["core", "inbox", "review", "comments"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let mut scopes: BTreeSet<String> = [
        "search:read",
        "links:read",
        "inbox:read",
        "review:read",
        "comments:read",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    for id in wrapt_core::agent::TOOLSET_IDS {
        if let Some(module) = Toolset::parse(id).and_then(Toolset::module)
            && module != "internet"
        {
            toolsets.insert((*id).to_owned());
            scopes.insert(format!("{module}:read"));
        }
    }
    let ask = uuid::Uuid::now_v7();
    let expires = wrapt_core::Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(180))
            .unwrap(),
    );
    let mut tx = wrapt_db::Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &session)
        .await
        .unwrap();
    let grant = t
        .app
        .platform
        .identity
        .agent_grants()
        .issue(
            &mut tx,
            &session,
            wrapt_identity::NewAgentGrant {
                on_behalf_of: MAYA,
                subject: format!("ask:{ask}").parse().unwrap(),
                scopes: scopes.iter().filter_map(|s| s.parse().ok()).collect(),
                data_classes: classes.to_vec(),
                resource_limit: None,
                toolsets: toolsets.iter().cloned().collect(),
                tools: Some(toolsets.iter().map(|t| format!("toolset:{t}")).collect()),
                policies: json!({"*": {"mode": "deny"}}),
                binding: wrapt_identity::Binding::Worker,
                sandbox_id: None,
                expires_at: expires,
                project_id: Some(wrapt_projects_api::DEFAULT_PROJECT_ID),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let agent = t
        .app
        .platform
        .identity
        .worker_context(&system, grant.id)
        .await
        .unwrap();

    // The seeded entities.
    let entities: Vec<(String, String)> = sqlx::query_as(
        "SELECT COALESCE(external_key, prefix || '-' || number), title FROM graph.entity \
         WHERE parent_id IS NULL AND state = 'active' AND length(title) >= 8",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(
        entities.len() > 20,
        "the sample dataset seeded {} entities",
        entities.len()
    );
    let titles: std::collections::BTreeMap<String, String> = entities
        .iter()
        .map(|(key, title)| (title.trim().to_owned(), key.clone()))
        .collect();
    // Every entity's ref, whatever its state or title, anchors a row.
    let keys: BTreeSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(external_key, prefix || '-' || number) FROM graph.entity \
         WHERE parent_id IS NULL",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    let mut refs_by_prefix: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (prefix, key) in sqlx::query_as::<_, (String, String)>(
        "SELECT prefix, COALESCE(external_key, prefix || '-' || number) FROM graph.entity \
         WHERE parent_id IS NULL AND prefix IS NOT NULL AND (external_key IS NOT NULL OR number IS NOT NULL) \
         ORDER BY prefix, number",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
    {
        refs_by_prefix.entry(prefix).or_default().push(key);
    }
    let a_ref = entities[0].0.clone();
    let word = entities[0]
        .1
        .split_whitespace()
        .next()
        .unwrap_or("a")
        .to_owned();

    // The tools Ask would offer (the filter of `AskToolbelt`).
    let tools: Vec<_> = t
        .app
        .platform
        .tools
        .tools(&agent)
        .await
        .into_iter()
        .filter(|tool| wrapt_shell::ask::offerable(tool, &classes))
        .collect();
    assert!(tools.len() > 15, "only {} read tools offered", tools.len());

    let mut offenders: Vec<String> = Vec::new();
    let mut judged = 0_usize;
    // Every offered tool must be inspected at least once.
    let mut uncovered: Vec<String> = Vec::new();
    for tool in &tools {
        let mut inspected = false;
        let mut last_error = String::new();
        let refs: Vec<String> = match ref_prefixes(&tool.wire_name) {
            [] => vec![a_ref.clone()],
            prefixes => prefixes
                .iter()
                .filter_map(|prefix| refs_by_prefix.get(*prefix))
                .flatten()
                .take(2)
                .cloned()
                .collect(),
        };
        let refs = if refs.is_empty() {
            vec![a_ref.clone()]
        } else {
            refs
        };
        for args in variants(&tool.input_schema, &refs, &word, &needs(&tool.wire_name)) {
            let out = match t
                .app
                .platform
                .tools
                .call(&agent, &tool.wire_name, args.clone())
                .await
            {
                Ok(out) => out,
                Err(error) => {
                    last_error = format!("{args} -> {}: {}", error.code, error.message);
                    continue;
                }
            };
            inspected = true;
            judged += 1;
            let mut missing = Vec::new();
            unanchored(&out.value, &keys, &titles, false, "", &mut missing);
            if !missing.is_empty() {
                offenders.push(format!("{} {args}: {}", tool.wire_name, missing.join("; ")));
            }
        }
        if !inspected
            && ch.is_none()
            && tool
                .toolset
                .module()
                .is_some_and(|module| STORE_TOOLSETS.contains(&module))
        {
            eprintln!(
                "ask conformance: skipped {} (its toolset needs ClickHouse, which this lane lacks): {last_error}",
                tool.wire_name
            );
        } else if !inspected {
            uncovered.push(format!("{} ({last_error})", tool.wire_name));
        }
    }
    assert!(
        uncovered.is_empty(),
        "offered read tools with no successful call to inspect:\n{}",
        uncovered.join("\n")
    );
    stop.cancel();
    let _ = leader.await;
    assert!(judged > 15, "only {judged} calls produced a result");
    assert!(
        offenders.is_empty(),
        "tools whose results carry an entity's title with no ref anchoring it:\n{}",
        offenders.join("\n")
    );
}
