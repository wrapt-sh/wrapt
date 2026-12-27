//! Helpers for the MCP gateway tests: the protocol envelope of 2026-07-28, PATs and agent
//! tokens through identity, and the audit rows. Everything here uses fictional values.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use wrapt_core::actor::Actor;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_identity::{Binding, CreatePat, NewAgentGrant};

use super::{MAYA, TestApp, session_cx};

const ACCEPT: &str = "application/json, text/event-stream";
const VERSION: &str = "2026-07-28";

/// The body of a JSON-RPC request in the 2026-07-28 envelope.
pub fn envelope_body(id: u64, method: &str, mut params: Value) -> String {
    params.as_object_mut().unwrap().insert(
        "_meta".to_owned(),
        json!({
            "io.modelcontextprotocol/protocolVersion": VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        }),
    );
    serde_json::to_string(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        .unwrap()
}

/// The headers the gateway requires for `method` (and `name`, for `tools/call`).
pub fn envelope_headers(method: &str, name: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Accept".to_owned(), ACCEPT.to_owned()),
        ("MCP-Protocol-Version".to_owned(), VERSION.to_owned()),
        ("Mcp-Method".to_owned(), method.to_owned()),
    ];
    if let Some(name) = name {
        headers.push(("Mcp-Name".to_owned(), name.to_owned()));
    }
    headers
}

/// An in-process `POST /mcp` with `host` and optional bearer token and sandbox id.
pub fn request(
    host: &str,
    token: Option<&str>,
    sandbox: Option<&str>,
    method: &str,
    name: Option<&str>,
    params: Value,
) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, host);
    for (k, v) in envelope_headers(method, name) {
        b = b.header(k, v);
    }
    if let Some(token) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(sandbox) = sandbox {
        b = b.header("x-workplace-sandbox", sandbox);
    }
    b.body(Body::from(envelope_body(1, method, params)))
        .unwrap()
}

/// A `tools/call` request.
pub fn call(host: &str, token: Option<&str>, tool: &str, args: Value) -> Request<Body> {
    request(
        host,
        token,
        None,
        "tools/call",
        Some(tool),
        json!({"name": tool, "arguments": args}),
    )
}

/// A `tools/list` request.
pub fn list(host: &str, token: Option<&str>) -> Request<Body> {
    request(host, token, None, "tools/list", None, json!({}))
}

/// The wire names of a `tools/list` result, sorted.
pub fn tool_names(body: &Value) -> Vec<String> {
    let mut names: Vec<String> = body["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools in {body}"))
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

/// The structured content of a successful tool result.
pub fn ok_content(body: &Value) -> &Value {
    assert!(
        body["result"]["isError"] != true && body["result"]["structuredContent"].is_object(),
        "expected a successful tool result, got {body}"
    );
    &body["result"]["structuredContent"]
}

/// A PAT of the `cli` preset for `user` (Maya is an admin, Tom a member).
pub async fn pat(t: &TestApp, user: UserId) -> String {
    let role = if user == MAYA {
        Role::Admin
    } else {
        Role::Member
    };
    t.app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(t, user, role, 60),
            CreatePat {
                name: "fixture".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

/// A minted agent token and what the sandbox listener needs with it.
#[derive(Debug, Clone)]
pub struct AgentCreds {
    pub token: String,
    pub sandbox: String,
    pub grant_id: GrantId,
}

/// Issues a sandbox-bound grant for `user` (as that user) and mints its token (as the system).
pub async fn agent(t: &TestApp, user: UserId, sandbox: &str) -> AgentCreds {
    agent_in(t, user, sandbox, None).await
}

/// As [`agent`], bound to `project` (ADR-0112) when given.
pub async fn agent_in(
    t: &TestApp,
    user: UserId,
    sandbox: &str,
    project: Option<uuid::Uuid>,
) -> AgentCreds {
    agent_for(t, user, sandbox, "TH-1", project).await
}

/// As [`agent_in`], for the thread or run `subject` instead of `TH-1`.
pub async fn agent_for(
    t: &TestApp,
    user: UserId,
    sandbox: &str,
    subject: &str,
    project: Option<uuid::Uuid>,
) -> AgentCreds {
    let identity = &t.app.platform.identity;
    let role = if user == MAYA {
        Role::Admin
    } else {
        Role::Member
    };
    let cx = session_cx(t, user, role, 60);
    let clock: Arc<dyn Clock> = t.clock.clone();
    let expires_at = Timestamp::from_jiff(
        clock
            .now()
            .as_jiff()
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
                on_behalf_of: user,
                subject: subject.parse().unwrap(),
                scopes: vec!["tasks:read".parse().unwrap(), "links:read".parse().unwrap()],
                data_classes: vec![],
                resource_limit: None,
                toolsets: vec!["core".to_owned()],
                policies: json!({"*": {"mode": "review"}}),
                binding: Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at,
                project_id: project,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    let token = identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap();
    AgentCreds {
        token: token.token,
        sandbox: sandbox.to_owned(),
        grant_id: grant.id,
    }
}

/// One audit row of the gateway: `(action, outcome, actor kind, agent ref, request id, details)`.
#[derive(Debug, Clone)]
pub struct AuditRow {
    pub action: String,
    pub outcome: String,
    pub actor_kind: String,
    pub request_id: Option<String>,
    pub details: Value,
}

/// The `agent_call` rows, oldest first, after the writer has flushed what is queued.
pub async fn audit_rows(t: &TestApp) -> Vec<AuditRow> {
    t.app.flush_audit().await;
    let rows: Vec<(String, String, Value, Option<String>, Value)> = sqlx::query_as(
        "SELECT action, outcome, actor, request_id, details FROM audit.agent_call ORDER BY occurred_at, id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    rows.into_iter()
        .map(|(action, outcome, actor, request_id, details)| AuditRow {
            action,
            outcome,
            actor_kind: actor["type"].as_str().unwrap_or_default().to_owned(),
            request_id,
            details,
        })
        .collect()
}

/// The actor of a PAT call, for assertions.
pub fn user_actor(user: UserId) -> Actor {
    Actor::User { user_id: user }
}

pub const KIND_PAT: PrincipalKind = PrincipalKind::Pat;

/// Chosen grant capabilities for a gateway test.
pub struct AgentProfile<'a> {
    pub toolsets: &'a [&'a str],
    pub scopes: &'a [&'a str],
    pub data_classes: &'a [&'a str],
    pub resource_limit: Option<wrapt_core::principal::ResourceLimit>,
    pub policies: Value,
}

/// Issues an agent grant with the test's explicit capabilities.
pub async fn agent_with(
    t: &TestApp,
    user: UserId,
    sandbox: &str,
    profile: AgentProfile<'_>,
) -> AgentCreds {
    agent_with_subject(t, user, sandbox, "TH-1", profile).await
}

/// Issues a grant for an explicit fictional thread or run source.
pub async fn agent_with_subject(
    t: &TestApp,
    user: UserId,
    sandbox: &str,
    subject: &str,
    profile: AgentProfile<'_>,
) -> AgentCreds {
    agent_with_project(t, user, sandbox, subject, profile, None).await
}

/// As [`agent_with_subject`], bound to `project` (ADR-0112) when given.
pub async fn agent_with_project(
    t: &TestApp,
    user: UserId,
    sandbox: &str,
    subject: &str,
    profile: AgentProfile<'_>,
    project: Option<uuid::Uuid>,
) -> AgentCreds {
    let identity = &t.app.platform.identity;
    let role = if user == MAYA {
        Role::Admin
    } else {
        Role::Member
    };
    let cx = session_cx(t, user, role, 60);
    let expires_at = Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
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
                on_behalf_of: user,
                subject: subject.parse().unwrap(),
                scopes: profile.scopes.iter().map(|s| s.parse().unwrap()).collect(),
                data_classes: profile
                    .data_classes
                    .iter()
                    .map(|s| s.parse().unwrap())
                    .collect(),
                resource_limit: profile.resource_limit,
                toolsets: profile.toolsets.iter().map(|s| (*s).to_owned()).collect(),
                policies: profile.policies,
                binding: Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at,
                tools: None,
                project_id: project,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    let token = identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap();
    AgentCreds {
        token: token.token,
        sandbox: sandbox.to_owned(),
        grant_id: grant.id,
    }
}
