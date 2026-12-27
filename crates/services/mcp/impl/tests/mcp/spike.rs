//! The rmcp spike of plan D12: what rmcp 3.7.0 does behind KR7's layer stack, with a stub tool.
//!
//! Proves that the handler reads `Authentication` and `RequestInfo` from the request parts that
//! rmcp injects, builds the `Ctx` with wrapt-http's extractor, serves 2025-11-25 and 2026-07-28
//! clients statelessly, and which rejections happen before any handler runs.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::routing::post_service;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Value, json};
use support::*;
use wrapt_core::auth::Listener;
use wrapt_http::{ApiError, Auth, Authentication, RequestInfo};

#[derive(Clone)]
struct Stub {
    calls: Arc<AtomicUsize>,
}

impl Stub {
    /// The caller as the handler sees it: (user, request id from `RequestInfo`, request id from `Ctx`).
    async fn caller(&self, context: &RequestContext<RoleServer>) -> Result<Value, McpError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let parts = context
            .extensions
            .get::<Parts>()
            .ok_or_else(|| McpError::internal_error("no request parts", None))?;
        let Some(Authentication::Authenticated(who)) = parts.extensions.get::<Authentication>()
        else {
            return Err(McpError::internal_error("not authenticated", None));
        };
        let info = parts
            .extensions
            .get::<RequestInfo>()
            .ok_or_else(|| McpError::internal_error("no request info", None))?;
        let mut clone = parts.clone();
        let cx = wrapt_http::Ctx::from_request_parts(&mut clone, &())
            .await
            .map_err(|_| McpError::internal_error("no ctx", None))?;
        Ok(json!({
            "user": who.principal.user_id.to_string(),
            "kind": format!("{:?}", who.principal.kind),
            "info_request_id": info.request_id.to_string(),
            "ctx_request_id": cx.request_id().to_string(),
            "ctx_actor": cx.actor().kind().as_str(),
            "deadline": cx.deadline().is_some(),
        }))
    }
}

fn stub_tool() -> Tool {
    let schema = json!({"type": "object", "properties": {"q": {"type": "string"}}});
    Tool::new(
        "spike_probe",
        "Probe.",
        Arc::new(schema.as_object().unwrap().clone()),
    )
}

impl ServerHandler for Stub {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("spike")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let caller = self.caller(&context).await?;
        let mut tool = stub_tool();
        tool.description = Some(caller.to_string().into());
        Ok(ListToolsResult::with_all_items(vec![tool])
            .with_ttl_ms(30_000)
            .with_cache_scope(CacheScope::Private))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        (name == "spike_probe").then(stub_tool)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let caller = self.caller(&context).await?;
        if request.name != "spike_probe" {
            return Err(McpError::invalid_params("unknown tool", None));
        }
        Ok(CallToolResult::structured(caller).into())
    }
}

/// The guard of plan D11, as small as the spike needs: the `Auth` extractor and the `Accept` rule.
async fn guard(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, ApiError> {
    let (mut parts, body) = req.into_parts();
    let Auth(who) = <Auth as FromRequestParts<()>>::from_request_parts(&mut parts, &()).await?;
    if who.principal.kind == wrapt_core::principal::PrincipalKind::Session {
        return Err(ApiError::from_code(wrapt_core::ErrorCode::Forbidden));
    }
    let accept = parts
        .headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !(accept.contains("application/json") && accept.contains("text/event-stream")) {
        return Err(ApiError::from_code(wrapt_core::ErrorCode::MalformedRequest)
            .with_detail("Accept must list application/json and text/event-stream."));
    }
    Ok(next
        .run(axum::extract::Request::from_parts(parts, body))
        .await)
}

fn mcp_router(calls: Arc<AtomicUsize>) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let service = StreamableHttpService::new(
        move || {
            Ok(Stub {
                calls: calls.clone(),
            })
        },
        Arc::new(NeverSessionManager::default()),
        config,
    );
    Router::new()
        .route("/mcp", post_service(service))
        .layer(axum::middleware::from_fn(guard))
}

fn spike(listener: Listener) -> (Server, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let auth = authenticator(pat(&["tasks:read"]), agent(&["tasks"], &["tasks:read"]));
    let auth = auth.with_session(SESSION_ID, session_principal());
    (server(mcp_router(calls.clone()), listener, auth), calls)
}

fn result_of(v: &Value) -> &Value {
    v.get("result")
        .unwrap_or_else(|| panic!("no result in {v}"))
}

#[tokio::test]
async fn the_handler_sees_the_principal_and_the_request_ids() {
    let (s, calls) = spike(Listener::Public);
    let res = send(
        &s.app,
        envelope_2026(
            Some(PAT_TOKEN),
            1,
            "tools/call",
            Some("spike_probe"),
            json!({"name": "spike_probe", "arguments": {}}),
        ),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let header_id = res.headers()["x-request-id"].to_str().unwrap().to_owned();
    let v = body_json(res).await;
    let caller = &result_of(&v)["structuredContent"];
    assert_eq!(caller["user"], user().to_string());
    assert_eq!(caller["kind"], "Pat");
    assert_eq!(caller["info_request_id"], header_id);
    assert_eq!(caller["ctx_request_id"], header_id);
    assert_eq!(caller["ctx_actor"], "user");
    assert_eq!(caller["deadline"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_agent_on_the_sandbox_listener_is_an_agent_actor() {
    let (s, _) = spike(Listener::Sandbox);
    let mut req = envelope_2026(
        Some(AGENT_TOKEN),
        1,
        "tools/call",
        Some("spike_probe"),
        json!({"name": "spike_probe", "arguments": {}}),
    );
    req.headers_mut()
        .insert("x-workplace-sandbox", SANDBOX.parse().unwrap());
    let res = send(&s.app, req).await;
    assert_eq!(res.status(), StatusCode::OK);
    let v = body_json(res).await;
    let caller = &result_of(&v)["structuredContent"];
    assert_eq!(caller["kind"], "Agent");
    assert_eq!(caller["ctx_actor"], "agent");
    assert_eq!(
        s.auth.last_credentials().unwrap().sandbox.as_deref(),
        Some(SANDBOX)
    );
}

#[tokio::test]
async fn without_credentials_no_handler_runs() {
    let (s, calls) = spike(Listener::Public);
    for (method, name) in [
        ("tools/list", None),
        ("tools/call", Some("spike_probe")),
        ("server/discover", None),
    ] {
        let params = if method == "tools/call" {
            json!({"name": "spike_probe", "arguments": {}})
        } else {
            json!({})
        };
        let res = send(&s.app, envelope_2026(None, 1, method, name, params)).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method}");
        assert!(res.headers().contains_key("www-authenticate"));
        assert_eq!(content_type(&res), "application/problem+json");
    }
    let res = send(&s.app, legacy(None, 1, "initialize", initialize_params())).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_2025_11_25_flow_needs_no_session_header() {
    let (s, _) = spike(Listener::Public);
    let res = send(
        &s.app,
        legacy(Some(PAT_TOKEN), 1, "initialize", initialize_params()),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(!res.headers().contains_key("mcp-session-id"));
    assert_eq!(content_type(&res), "application/json");
    let v = body_json(res).await;
    assert_eq!(result_of(&v)["protocolVersion"], V2025);
    assert_eq!(result_of(&v)["instructions"], "spike");

    // The initialized notification, then tools/list with no session header and with the version header.
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let res = send(
        &s.app,
        raw_request(
            &[
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("accept", ACCEPT),
                ("authorization", &format!("Bearer {PAT_TOKEN}")),
            ],
            &note,
        ),
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    for with_version in [false, true] {
        let body = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
        let mut headers = vec![
            ("host", "localhost"),
            ("content-type", "application/json"),
            ("accept", ACCEPT),
        ];
        let auth = format!("Bearer {PAT_TOKEN}");
        headers.push(("authorization", &auth));
        if with_version {
            headers.push(("mcp-protocol-version", V2025));
        }
        let res = send(&s.app, raw_request(&headers, &body)).await;
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "version header {with_version}"
        );
        let v = body_json(res).await;
        assert_eq!(result_of(&v)["tools"][0]["name"], "spike_probe");
    }
}

#[tokio::test]
async fn the_2026_07_28_flow_lists_with_ttl_and_cache_scope() {
    let (s, _) = spike(Listener::Public);
    let res = send(
        &s.app,
        envelope_2026(Some(PAT_TOKEN), 7, "tools/list", None, json!({})),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(content_type(&res), "application/json");
    let v = body_json(res).await;
    let r = result_of(&v);
    assert_eq!(r["ttlMs"], 30_000);
    assert_eq!(r["cacheScope"], "private");
    assert_eq!(r["tools"][0]["name"], "spike_probe");
    assert_eq!(v["id"], 7);
}

#[tokio::test]
async fn server_discover_answers_without_initialize() {
    let (s, _) = spike(Listener::Public);
    let res = send(
        &s.app,
        envelope_2026(Some(PAT_TOKEN), 3, "server/discover", None, json!({})),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let v = body_json(res).await;
    assert!(
        result_of(&v)["supportedVersions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == V2026)),
        "{v}"
    );
}

#[tokio::test]
async fn a_session_principal_is_refused_by_the_guard() {
    let (s, calls) = spike(Listener::Public);
    let mut req = envelope_2026(None, 1, "tools/list", None, json!({}));
    req.headers_mut().insert(
        "cookie",
        format!("{}={SESSION_ID}", wrapt_core::auth::SESSION_COOKIE)
            .parse()
            .unwrap(),
    );
    let res = send(&s.app, req).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(content_type(&res), "application/problem+json");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_missing_accept_is_a_problem_from_the_guard() {
    let (s, calls) = spike(Listener::Public);
    for accept in [
        None,
        Some("application/json"),
        Some("text/event-stream"),
        Some("*/*"),
    ] {
        let mut req = envelope_2026(Some(PAT_TOKEN), 1, "tools/list", None, json!({}));
        req.headers_mut().remove("accept");
        if let Some(a) = accept {
            req.headers_mut().insert("accept", a.parse().unwrap());
        }
        let res = send(&s.app, req).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{accept:?}");
        assert_eq!(content_type(&res), "application/problem+json");
        let v = body_json(res).await;
        assert_eq!(v["code"], "malformed_request");
        assert!(v["detail"].as_str().unwrap().contains("text/event-stream"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// Which rejection rmcp itself produces, and that none of them reaches the handler.
#[tokio::test]
async fn envelope_rejections_happen_before_any_handler() {
    let (s, calls) = spike(Listener::Public);
    type Edit = Box<dyn Fn(&mut axum::http::Request<axum::body::Body>)>;
    let call_params = json!({"name": "spike_probe", "arguments": {}});
    let cases: Vec<(&str, &str, Option<&str>, Value, Edit)> = vec![
        (
            "missing Mcp-Method",
            "tools/list",
            None,
            json!({}),
            Box::new(|r| {
                r.headers_mut().remove("mcp-method");
            }),
        ),
        (
            "Mcp-Method differs from the body",
            "tools/list",
            None,
            json!({}),
            Box::new(|r| {
                r.headers_mut()
                    .insert("mcp-method", "tools/call".parse().unwrap());
            }),
        ),
        (
            "missing Mcp-Name",
            "tools/call",
            Some("spike_probe"),
            call_params.clone(),
            Box::new(|r| {
                r.headers_mut().remove("mcp-name");
            }),
        ),
        (
            "Mcp-Name differs from the body",
            "tools/call",
            Some("spike_probe"),
            call_params.clone(),
            Box::new(|r| {
                r.headers_mut()
                    .insert("mcp-name", "other_tool".parse().unwrap());
            }),
        ),
        (
            "_meta version differs from the header",
            "tools/list",
            None,
            json!({}),
            Box::new(|r| {
                r.headers_mut()
                    .insert("mcp-protocol-version", V2025.parse().unwrap());
            }),
        ),
    ];
    for (label, method, name, params, edit) in cases {
        let mut req = envelope_2026(Some(PAT_TOKEN), 1, method, name, params);
        edit(&mut req);
        let res = send(&s.app, req).await;
        let status = res.status();
        let ct = content_type(&res);
        let text = body_text(res).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {text}");
        // rmcp answers these itself, as JSON-RPC errors (-32020 header mismatch), not as text.
        assert_eq!(ct, "application/json", "{label}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["error"]["code"], -32020, "{label}: {text}");
        assert_eq!(v["id"], 1, "{label}");
    }

    // A missing `_meta` protocol version on a 2026-07-28 request.
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});
    let res = send(
        &s.app,
        raw_request(
            &[
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("accept", ACCEPT),
                ("mcp-protocol-version", V2026),
                ("mcp-method", "tools/list"),
                ("authorization", &format!("Bearer {PAT_TOKEN}")),
            ],
            &body,
        ),
    )
    .await;
    let status = res.status();
    let ct = content_type(&res);
    let text = body_text(res).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert_eq!(ct, "application/json");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["error"]["code"], -32602, "{text}");
    assert!(
        text.contains("io.modelcontextprotocol/protocolVersion"),
        "{text}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a handler ran");
}

#[tokio::test]
async fn get_and_delete_are_not_served() {
    let (s, _) = spike(Listener::Public);
    for method in ["GET", "DELETE"] {
        let req = axum::http::Request::builder()
            .method(method)
            .uri("/mcp")
            .header("host", "localhost")
            .header("accept", ACCEPT)
            .header("authorization", format!("Bearer {PAT_TOKEN}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let res = send(&s.app, req).await;
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
        assert_eq!(content_type(&res), "application/problem+json", "{method}");
    }
}

#[tokio::test]
async fn a_foreign_host_is_refused() {
    let (s, calls) = spike(Listener::Public);
    let mut req = envelope_2026(Some(PAT_TOKEN), 1, "tools/list", None, json!({}));
    req.headers_mut()
        .insert("host", "evil.example".parse().unwrap());
    let res = send(&s.app, req).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(content_type(&res), "application/problem+json");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
