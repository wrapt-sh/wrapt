//! Shared helpers for the gateway tests: principals, the layered server and JSON-RPC requests.
//! Everything here uses fictional values.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use axum::response::Response;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::auth::{Authenticated, Listener};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClassSet, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, Scope,
    ScopeSet, WritePolicies,
};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, RouteTable, layers};
use wrapt_testkit::manual_clock;

pub mod tools;
pub mod world;

pub const ORIGIN: &str = "https://wrapt.example";
pub const PAT_TOKEN: &str = "pat-fictional-1";
pub const AGENT_TOKEN: &str = "agt-fictional-1";
pub const SESSION_ID: &str = "session-fictional-1";
pub const SANDBOX: &str = "sb-fictional-1";

/// The layered app, its authenticator and its context.
pub struct Server {
    pub app: HttpApp,
    pub auth: Arc<StaticAuthenticator>,
    pub cx: Arc<HttpContext>,
    pub clock: Arc<ManualClock>,
}

/// Wraps `router` in KR7's stack on `listener`, with `auth` as the authenticator.
pub fn server(router: Router, listener: Listener, auth: StaticAuthenticator) -> Server {
    server_with(router, listener, auth, |config| config)
}

/// Like [`server`], with `customize` applied to the [`HttpConfig`].
pub fn server_with(
    router: Router,
    listener: Listener,
    auth: StaticAuthenticator,
    customize: impl FnOnce(HttpConfig) -> HttpConfig,
) -> Server {
    let mut config = HttpConfig::new(ORIGIN);
    config.listener = listener;
    let config = customize(config);
    let auth = Arc::new(auth);
    let clock = manual_clock();
    let cx = Arc::new(
        HttpContext::new(config, auth.clone(), clock.clone() as Arc<dyn Clock>)
            .panic_on_late_render(true),
    );
    let app = layers::apply(router, &RouteTable::new(), cx.clone());
    Server {
        app,
        auth,
        cx,
        clock,
    }
}

pub fn user() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001))
}

pub fn scope_set(scopes: &[&str]) -> ScopeSet {
    scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

fn authenticated(principal: Principal, fingerprint: &str) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: fingerprint.to_owned(),
        csrf_token: None,
    }
}

/// A member's PAT with `scopes`.
pub fn pat(scopes: &[&str]) -> Authenticated {
    pat_with_classes(scopes, DataClassSet::empty())
}

/// A member's PAT with `scopes` and data classes.
pub fn pat_with_classes(scopes: &[&str], classes: DataClassSet) -> Authenticated {
    authenticated(
        Principal::new(user(), Role::Member, PrincipalKind::Pat)
            .with_scopes(scope_set(scopes))
            .with_data_classes(classes),
        "fp-pat",
    )
}

/// Every module at read and write: the `cli` preset.
pub fn cli_preset_scopes() -> Vec<String> {
    wrapt_core::principal::MODULES
        .iter()
        .flat_map(|m| [format!("{m}:read"), format!("{m}:write")])
        .collect()
}

pub fn cli_pat() -> Authenticated {
    let scopes = cli_preset_scopes();
    let refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
    pat(&refs)
}

/// An agent for thread `TH-1` with `toolsets` and `scopes`.
pub fn agent(toolsets: &[&str], scopes: &[&str]) -> Authenticated {
    agent_with(
        toolsets,
        scopes,
        WritePolicies::new(),
        DataClassSet::empty(),
    )
}

/// An agent whose grant carries an exact tool list (AG6d D7).
pub fn agent_with_tools(toolsets: &[&str], scopes: &[&str], tools: &[&str]) -> Authenticated {
    let scope = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2026-10-24T10:00:00Z".parse().unwrap(),
    )
    .with_toolsets(toolsets.iter().copied())
    .with_tools(Some(tools.iter().map(|t| (*t).to_owned()).collect()))
    .with_sandbox(SANDBOX);
    authenticated(
        Principal::new(user(), Role::Member, PrincipalKind::Agent)
            .with_scopes(scope_set(scopes))
            .with_agent(scope),
        "fp-agent-tools",
    )
}

/// A loop-run agent for `L-1/run-1`, bound to the sandbox when `sandboxed` (AG6d D13).
pub fn loop_run_agent(sandboxed: bool, toolsets: &[&str], scopes: &[&str]) -> Authenticated {
    loop_run_agent_with(
        sandboxed,
        toolsets,
        scopes,
        policies(&[("tasks:write", PolicyMode::Direct)]),
        DataClassSet::empty(),
    )
}

/// [`loop_run_agent`] with its write policies and data classes.
pub fn loop_run_agent_with(
    sandboxed: bool,
    toolsets: &[&str],
    scopes: &[&str],
    write_policies: WritePolicies,
    classes: DataClassSet,
) -> Authenticated {
    let mut scope = AgentScope::new(
        GrantId::new(),
        "L-1/run-1".parse().unwrap(),
        "2026-10-24T10:00:00Z".parse().unwrap(),
    )
    .with_toolsets(toolsets.iter().copied())
    .with_policies(write_policies);
    if sandboxed {
        scope = scope.with_sandbox(SANDBOX);
    }
    authenticated(
        Principal::new(user(), Role::Member, PrincipalKind::Agent)
            .with_scopes(scope_set(scopes))
            .with_data_classes(classes)
            .with_agent(scope),
        "fp-loop-run",
    )
}

/// An agent with write policies and data classes.
pub fn agent_with(
    toolsets: &[&str],
    scopes: &[&str],
    policies: WritePolicies,
    classes: DataClassSet,
) -> Authenticated {
    let scope = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2026-10-24T10:00:00Z".parse().unwrap(),
    )
    .with_toolsets(toolsets.iter().copied())
    .with_policies(policies)
    .with_sandbox(SANDBOX);
    authenticated(
        Principal::new(user(), Role::Member, PrincipalKind::Agent)
            .with_scopes(scope_set(scopes))
            .with_data_classes(classes)
            .with_agent(scope),
        "fp-agent",
    )
}

/// `{ "*": mode }` and per-scope entries.
pub fn policies(entries: &[(&str, PolicyMode)]) -> WritePolicies {
    entries
        .iter()
        .fold(WritePolicies::new(), |acc, (key, mode)| {
            let key = if *key == "*" {
                PolicyKey::Any
            } else {
                PolicyKey::Scope(key.parse().unwrap())
            };
            acc.with(key, *mode)
        })
}

/// An authenticator with a PAT, an agent and a session.
pub fn authenticator(pat: Authenticated, agent: Authenticated) -> StaticAuthenticator {
    StaticAuthenticator::new()
        .with_token(PAT_TOKEN, pat)
        .with_token(AGENT_TOKEN, agent)
}

pub fn session_principal() -> Authenticated {
    let mut who = authenticated(
        Principal::new(user(), Role::Member, PrincipalKind::Session),
        "fp-session",
    );
    who.csrf_token = Some("csrf-fictional-1".to_owned());
    who
}

pub const ACCEPT: &str = "application/json, text/event-stream";
pub const V2026: &str = "2026-07-28";
pub const V2025: &str = "2025-11-25";

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": V2026,
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

/// The exact envelope of plan D15 for protocol 2026-07-28: headers and body of `method`.
/// `name` is the tool for `tools/call`.
pub fn envelope_2026(
    token: Option<&str>,
    id: u64,
    method: &str,
    name: Option<&str>,
    mut params: Value,
) -> Request<Body> {
    params
        .as_object_mut()
        .unwrap()
        .insert("_meta".to_owned(), meta());
    let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let mut b = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, ACCEPT)
        .header("MCP-Protocol-Version", V2026)
        .header("Mcp-Method", method);
    if let Some(name) = name {
        b = b.header("Mcp-Name", name);
    }
    if let Some(token) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    b.body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

/// A request without an envelope: the caller sets every header, for negative cases.
pub fn raw_request(headers: &[(&str, &str)], body: &Value) -> Request<Body> {
    let mut b = Request::builder().method("POST").uri("/mcp");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

/// A 2025-11-25 style request: no per-request `_meta`, no session header.
pub fn legacy(token: Option<&str>, id: u64, method: &str, params: Value) -> Request<Body> {
    let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let mut b = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, ACCEPT);
    if let Some(token) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    b.body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": V2025,
        "capabilities": {},
        "clientInfo": {"name": "fictional-client", "version": "1.0.0"}
    })
}

pub async fn send(app: &HttpApp, req: Request<Body>) -> Response {
    tower::ServiceExt::oneshot(app.clone(), req).await.unwrap()
}

pub async fn body_bytes(res: Response) -> bytes::Bytes {
    http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes()
}

pub async fn body_text(res: Response) -> String {
    String::from_utf8_lossy(&body_bytes(res).await).into_owned()
}

pub async fn body_json(res: Response) -> Value {
    let bytes = body_bytes(res).await;
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(400)])
        )
    })
}

pub fn content_type(res: &Response) -> String {
    res.headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default()
}

// ---- the gateway under test ----

use std::sync::Mutex;

use wrapt_core::auth::Listener as L;
use wrapt_http::ratelimit::RateQuota;
use wrapt_mcp::{CallRecord, McpAuditSink, McpConfig, ToolRegistry, router};
use wrapt_mcp_api::ToolSpec;

/// A sink that keeps every record.
#[derive(Debug, Default)]
pub struct RecordingAudit(Mutex<Vec<CallRecord>>);

impl RecordingAudit {
    pub fn records(&self) -> Vec<CallRecord> {
        self.0.lock().unwrap().clone()
    }
}

impl McpAuditSink for RecordingAudit {
    fn record(&self, record: CallRecord) {
        self.0.lock().unwrap().push(record);
    }
}

pub struct Gateway {
    pub server: Server,
    pub audit: Arc<RecordingAudit>,
}

/// A quota that never refuses.
pub fn loose() -> RateQuota {
    RateQuota::new(1_000_000, 1, 1_000_000)
}

/// The gateway router over `tools`, inside KR7's stack on `listener`. Rate limits are loose
/// except for `config_edit`'s changes.
pub fn gateway_with(
    tools: Vec<ToolSpec>,
    listener: L,
    auth: StaticAuthenticator,
    config_edit: impl FnOnce(&mut HttpConfig),
) -> Gateway {
    gateway_alarmed(tools, listener, auth, config_edit, None)
}

/// [`gateway_with`] with an agent alarm registered.
pub fn gateway_alarmed(
    tools: Vec<ToolSpec>,
    listener: L,
    auth: StaticAuthenticator,
    config_edit: impl FnOnce(&mut HttpConfig),
    alarm: Option<Arc<dyn wrapt_core::alarm::AgentAlarm>>,
) -> Gateway {
    gateway_gated(tools, listener, auth, config_edit, alarm, None)
}

/// The gateway router over `tools` on a server that does not have the plugins `not_installed`
/// knows: it answers with what to say for the name of a tool of one.
pub fn gateway_without(
    tools: Vec<ToolSpec>,
    auth: StaticAuthenticator,
    not_installed: fn(&str) -> Option<String>,
) -> Gateway {
    let registry = registry_of(tools);
    registry.set_not_installed(Arc::new(not_installed));
    gateway_over(registry, L::Public, auth, |_| {}, None, None)
}

/// [`gateway_alarmed`] with a run-aware gate registered (AG6d D13).
pub fn gateway_gated(
    tools: Vec<ToolSpec>,
    listener: L,
    auth: StaticAuthenticator,
    config_edit: impl FnOnce(&mut HttpConfig),
    alarm: Option<Arc<dyn wrapt_core::alarm::AgentAlarm>>,
    gate: Option<Arc<dyn wrapt_mcp_api::RunToolGate>>,
) -> Gateway {
    gateway_over(registry_of(tools), listener, auth, config_edit, alarm, gate)
}

fn registry_of(tools: Vec<ToolSpec>) -> Arc<ToolRegistry> {
    Arc::new(
        ToolRegistry::builder()
            .tools(tools)
            .build()
            .expect("the fixture registry is valid"),
    )
}

fn gateway_over(
    registry: Arc<ToolRegistry>,
    listener: L,
    auth: StaticAuthenticator,
    config_edit: impl FnOnce(&mut HttpConfig),
    alarm: Option<Arc<dyn wrapt_core::alarm::AgentAlarm>>,
    gate: Option<Arc<dyn wrapt_mcp_api::RunToolGate>>,
) -> Gateway {
    let audit = Arc::new(RecordingAudit::default());
    let sink: Arc<dyn McpAuditSink> = audit.clone();
    let mut config = McpConfig::builder().audit(sink);
    if let Some(alarm) = alarm {
        config = config.alarm(alarm);
    }
    if let Some(gate) = gate {
        config = config.run_gate(gate);
    }
    let mcp = router(registry, config.build());
    let server = server_with(mcp, listener, auth, |mut config| {
        config.rate_limits.session = loose();
        config.rate_limits.token = loose();
        config.rate_limits.agent = loose();
        config.rate_limits.agent_write = loose();
        config.rate_limits.agent_daily_writes = 1_000_000;
        config_edit(&mut config);
        config
    });
    Gateway { server, audit }
}

pub fn gateway(tools: Vec<ToolSpec>, auth: StaticAuthenticator) -> Gateway {
    gateway_with(tools, L::Public, auth, |_| {})
}

/// `tools/call` through the 2026-07-28 envelope: (status, body JSON).
pub async fn call_tool(app: &HttpApp, token: &str, name: &str, arguments: Value) -> (u16, Value) {
    let res = send(
        app,
        envelope_2026(
            Some(token),
            1,
            "tools/call",
            Some(name),
            json!({"name": name, "arguments": arguments}),
        ),
    )
    .await;
    let status = res.status().as_u16();
    (status, body_json(res).await)
}

/// `tools/list` through the 2026-07-28 envelope: the `result` object.
pub async fn list_tools(app: &HttpApp, token: &str) -> Value {
    let res = send(
        app,
        envelope_2026(Some(token), 1, "tools/list", None, json!({})),
    )
    .await;
    assert_eq!(res.status().as_u16(), 200);
    let mut v = body_json(res).await;
    v.get_mut("result").unwrap().take()
}

/// The `structuredContent` of a tool result, asserting the call itself succeeded as JSON-RPC.
pub fn structured(body: &Value) -> &Value {
    &body["result"]["structuredContent"]
}

pub fn is_error(body: &Value) -> bool {
    body["result"]["isError"] == true
}
