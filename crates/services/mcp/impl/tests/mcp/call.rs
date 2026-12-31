//! D3: calling tools, the guard, error mapping, write charging, audit and panics.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::fmt;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use support::tools::*;
use support::*;
use wrapt_core::auth::Listener;
use wrapt_core::principal::{DataClassSet, PolicyMode};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_mcp::AuditOutcome;
use wrapt_mcp_api::{Outcome, ToolError, ToolOutput, ToolSpec, Toolset};

#[derive(Debug)]
struct Boom(ErrorCode);

impl fmt::Display for Boom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "detail for jo@wrapt.example")
    }
}

impl HasErrorCode for Boom {
    fn error_code(&self) -> ErrorCode {
        self.0
    }
}

fn counting_read(counter: Arc<AtomicUsize>) -> ToolSpec {
    ToolSpec {
        handler: handler(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok(json!({"ok": true})))
        }),
        ..fixture_read()
    }
}

fn both(who: wrapt_core::auth::Authenticated) -> wrapt_http::testing::StaticAuthenticator {
    authenticator(who.clone(), who)
}

fn error_of(body: &Value) -> &Value {
    assert!(is_error(body), "{body}");
    structured(body)
}

// ---- unknown and hidden ----

#[tokio::test]
async fn unknown_and_hidden_tools_give_the_same_error() {
    let gw = gateway(
        vec![fixture_read(), fixture_write()],
        both(pat(&["tasks:read"])),
    );
    let (s1, unknown) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_nosuch", json!({})).await;
    let (s2, hidden) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_write", json!({})).await;
    assert_eq!(s1, s2);
    assert_eq!(unknown, hidden, "no oracle");
    assert_eq!(unknown["error"]["code"], -32602);
    assert_eq!(unknown["error"]["message"], "unknown tool");
    // and both are audited as denied
    let r = gw.audit.records();
    assert_eq!(r.len(), 2);
    assert!(r.iter().all(|r| r.outcome == AuditOutcome::Denied));
}

/// The tool of a plugin that is not on the server is no unknown tool: the answer says which
/// plugin is missing, as the REST API does. Whoever calls it learns nothing about data.
#[tokio::test]
async fn a_tool_of_a_plugin_that_is_not_installed_says_so() {
    fn notes(name: &str) -> Option<String> {
        name.starts_with("notes_")
            .then(|| "The plugin Notes is not installed on this server".to_owned())
    }
    let gw = gateway_without(vec![fixture_read()], both(pat(&["tasks:read"])), notes);
    let (status, body) = call_tool(&gw.server.app, PAT_TOKEN, "notes_get", json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["isError"], true, "{body}");
    let error = &body["result"]["structuredContent"];
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["module_code"], "plugin_unavailable");
    assert_eq!(
        error["message"],
        "The plugin Notes is not installed on this server"
    );
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Denied);

    let (_, other) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_nosuch", json!({})).await;
    assert_eq!(other["error"]["message"], "unknown tool");
}

#[tokio::test]
async fn a_toolset_not_granted_to_the_agent_is_hidden_too() {
    let who = agent(&["notes"], &["tasks:read"]);
    let gw = gateway_with(vec![fixture_read()], Listener::Sandbox, both(who), |_| {});
    let mut req = envelope_2026(
        Some(AGENT_TOKEN),
        1,
        "tools/call",
        Some("tasks_fixture_read"),
        json!({"name": "tasks_fixture_read", "arguments": {}}),
    );
    req.headers_mut()
        .insert("x-workplace-sandbox", SANDBOX.parse().unwrap());
    let body = body_json(send(&gw.server.app, req).await).await;
    assert_eq!(body["error"]["message"], "unknown tool");
}

// ---- results ----

#[tokio::test]
async fn a_result_is_structured_content_and_the_same_compact_json_as_text() {
    let gw = gateway(vec![fixture_read()], both(pat(&["tasks:read"])));
    let (status, body) = call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_read",
        json!({"query": "x"}),
    )
    .await;
    assert_eq!(status, 200);
    assert!(!is_error(&body));
    assert_eq!(structured(&body), &json!({"ok": true}));
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, "{\"ok\":true}");
    assert_eq!(body["result"]["content"][0]["type"], "text");
}

#[tokio::test]
async fn the_handler_gets_the_callers_context_and_the_arguments() {
    let seen = Arc::new(std::sync::Mutex::new(None));
    let sink = seen.clone();
    let tool = ToolSpec {
        handler: handler(move |call| {
            *sink.lock().unwrap() = Some((
                call.cx.principal().user_id,
                call.cx.actor().kind().as_str(),
                call.args.clone(),
                call.cx.deadline().is_some(),
            ));
            Ok(ToolOutput::ok(json!({"ok": true})))
        }),
        ..fixture_read()
    };
    let gw = gateway(vec![tool], both(pat(&["tasks:read"])));
    call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_read",
        json!({"limit": 3}),
    )
    .await;
    let (user_id, actor, args, deadline) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(user_id, user());
    assert_eq!(actor, "user");
    assert_eq!(args, json!({"limit": 3}));
    assert!(deadline);
}

#[tokio::test]
async fn a_result_over_the_budget_is_cut_and_marked() {
    let tool = ToolSpec {
        handler: handler(|_| Ok(ToolOutput::ok(json!({"body": "x".repeat(40_000)})))),
        ..fixture_read()
    };
    let gw = gateway(vec![tool], both(pat(&["tasks:read"])));
    let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
    assert!(!is_error(&body));
    assert_eq!(structured(&body)["truncated"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.chars().count() <= 24_000);
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        *structured(&body)
    );
    assert!(gw.audit.records()[0].result_chars <= 24_000);
}

#[tokio::test]
async fn a_result_that_cannot_fit_is_an_internal_error() {
    let tool = ToolSpec {
        handler: handler(|_| {
            Ok(ToolOutput::ok(
                json!({"n": (0..30_000).collect::<Vec<u32>>()}),
            ))
        }),
        ..fixture_read()
    };
    let gw = gateway(vec![tool], both(pat(&["tasks:read"])));
    let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
    let e = error_of(&body);
    assert_eq!(e["code"], "internal");
    assert_eq!(e["message"], "result too large");
    assert_eq!(e["retryable"], false);
}

// ---- validation ----

#[tokio::test]
async fn schema_violations_are_tool_errors_with_the_failing_paths() {
    let gw = gateway(vec![fixture_read()], both(pat(&["tasks:read"])));
    for args in [
        json!({"limit": 0}),
        json!({"limit": "ten"}),
        json!({"query": 5}),
        json!({"nosuch": true}),
    ] {
        let (status, body) = call_tool(
            &gw.server.app,
            PAT_TOKEN,
            "tasks_fixture_read",
            args.clone(),
        )
        .await;
        assert_eq!(status, 200, "{args}");
        let e = error_of(&body);
        assert_eq!(e["code"], "validation_failed", "{args}");
        assert_eq!(e["retryable"], false);
        assert!(!e["errors"].as_array().unwrap().is_empty(), "{args}");
    }
    let (_, body) = call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_read",
        json!({"limit": 0}),
    )
    .await;
    assert_eq!(structured(&body)["errors"][0]["path"], "/limit");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        *structured(&body)
    );
}

#[tokio::test]
async fn a_write_tool_without_its_required_arguments_fails_validation_and_is_not_charged() {
    let who = agent(&["tasks-write"], &["tasks:write"]);
    let gw = gateway_with(vec![fixture_write()], Listener::Sandbox, both(who), |c| {
        c.rate_limits.agent_daily_writes = 1;
    });
    let call = |args: Value| {
        let app = gw.server.app.clone();
        async move {
            let mut req = envelope_2026(
                Some(AGENT_TOKEN),
                1,
                "tools/call",
                Some("tasks_fixture_write"),
                json!({"name": "tasks_fixture_write", "arguments": args}),
            );
            req.headers_mut()
                .insert("x-workplace-sandbox", SANDBOX.parse().unwrap());
            body_json(send(&app, req).await).await
        }
    };
    let body = call(json!({"title": "no key"})).await;
    assert_eq!(structured(&body)["code"], "validation_failed");
    let body = call(json!({"title": "t", "idempotency_key": "k-1"})).await;
    assert!(
        !is_error(&body),
        "the failed call did not use the cap: {body}"
    );
}

// ---- error mapping ----

fn failing(error: ToolError) -> ToolSpec {
    ToolSpec {
        handler: handler(move |_| Err(error.clone())),
        ..fixture_read()
    }
}

#[tokio::test]
async fn a_module_error_maps_to_its_code_retryable_and_hint() {
    for (code, retryable) in [
        (ErrorCode::NotFound, false),
        (ErrorCode::Forbidden, false),
        (ErrorCode::Conflict, false),
        (ErrorCode::RateLimited, true),
        (ErrorCode::IdempotencyInProgress, true),
        (ErrorCode::VersionConflict, false),
    ] {
        let tool = failing(ToolError::new(code, "fixture failure").with_hint("try the hint"));
        let gw = gateway(vec![tool], both(pat(&["tasks:read"])));
        let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
        let e = error_of(&body);
        assert_eq!(e["code"], code.as_str());
        assert_eq!(e["message"], "fixture failure");
        assert_eq!(e["retryable"], retryable, "{code}");
        assert_eq!(e["hint"], "try the hint");
    }
}

#[tokio::test]
async fn an_error_without_a_hint_has_a_null_hint() {
    let tool = failing(ToolError::new(ErrorCode::NotFound, "no such task"));
    let gw = gateway(vec![tool], both(pat(&["tasks:read"])));
    let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
    assert!(error_of(&body)["hint"].is_null());
}

#[tokio::test]
async fn server_errors_have_a_fixed_message() {
    for tool in [
        failing(ToolError::from(Boom(ErrorCode::Internal))),
        failing(ToolError::new(
            ErrorCode::Internal,
            "secret jo@wrapt.example",
        )),
        failing(ToolError::new(
            ErrorCode::ServiceUnavailable,
            "db host 10.0.0.1",
        )),
    ] {
        let gw = gateway(vec![tool], both(pat(&["tasks:read"])));
        let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
        let e = error_of(&body);
        let text = body.to_string();
        assert!(
            !text.contains("wrapt.example") && !text.contains("10.0.0.1"),
            "{text}"
        );
        assert_eq!(e["retryable"], e["code"] == "service_unavailable");
    }
}

#[tokio::test]
async fn a_slow_tool_hits_the_deadline() {
    let tool = ToolSpec {
        handler: Arc::new(|_| {
            Box::pin(async {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                Ok(ToolOutput::ok(json!({})))
            })
        }),
        ..fixture_read()
    };
    let gw = gateway_with(
        vec![tool],
        Listener::Public,
        both(pat(&["tasks:read"])),
        |c| {
            c.handler_timeout_ms = 600;
        },
    );
    let started = std::time::Instant::now();
    let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let e = error_of(&body);
    assert_eq!(e["code"], "service_unavailable");
    assert_eq!(e["retryable"], true);
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Error);
}

// ---- the guard ----

#[tokio::test]
async fn without_credentials_rmcp_never_runs() {
    let counter = Arc::new(AtomicUsize::new(0));
    let gw = gateway(
        vec![counting_read(counter.clone())],
        both(pat(&["tasks:read"])),
    );
    for (method, name, params) in [
        (
            "tools/call",
            Some("tasks_fixture_read"),
            json!({"name": "tasks_fixture_read", "arguments": {}}),
        ),
        ("tools/list", None, json!({})),
        ("server/discover", None, json!({})),
    ] {
        let res = send(&gw.server.app, envelope_2026(None, 1, method, name, params)).await;
        assert_eq!(res.status().as_u16(), 401, "{method}");
        assert!(res.headers().contains_key("www-authenticate"), "{method}");
        assert_eq!(content_type(&res), "application/problem+json");
        assert_eq!(body_json(res).await["code"], "unauthenticated");
    }
    let res = send(
        &gw.server.app,
        legacy(None, 1, "initialize", initialize_params()),
    )
    .await;
    assert_eq!(res.status().as_u16(), 401);
    assert!(res.headers().contains_key("www-authenticate"));
    // an unknown token is refused the same way
    let res = send(
        &gw.server.app,
        legacy(Some("nosuch"), 1, "initialize", initialize_params()),
    )
    .await;
    assert_eq!(res.status().as_u16(), 401);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert!(gw.audit.records().is_empty());
}

#[tokio::test]
async fn an_unavailable_authenticator_is_a_503() {
    let counter = Arc::new(AtomicUsize::new(0));
    let gw = gateway(
        vec![counting_read(counter.clone())],
        both(pat(&["tasks:read"])),
    );
    gw.server.auth.set_unavailable(true);
    for method in ["tools/list", "server/discover"] {
        let res = send(
            &gw.server.app,
            envelope_2026(Some(PAT_TOKEN), 1, method, None, json!({})),
        )
        .await;
        assert_eq!(res.status().as_u16(), 503, "{method}");
        assert_eq!(content_type(&res), "application/problem+json");
    }
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_session_is_forbidden() {
    let counter = Arc::new(AtomicUsize::new(0));
    let auth = both(pat(&["tasks:read"])).with_session(SESSION_ID, session_principal());
    let gw = gateway(vec![counting_read(counter.clone())], auth);
    for (method, name, params) in [
        ("tools/list", None, json!({})),
        (
            "tools/call",
            Some("tasks_fixture_read"),
            json!({"name": "tasks_fixture_read", "arguments": {}}),
        ),
    ] {
        let mut req = envelope_2026(None, 1, method, name, params);
        req.headers_mut().insert(
            "cookie",
            format!("{}={SESSION_ID}", wrapt_core::auth::SESSION_COOKIE)
                .parse()
                .unwrap(),
        );
        // KR7's CSRF rules pass, so the refusal is the guard's own.
        req.headers_mut().insert("origin", ORIGIN.parse().unwrap());
        req.headers_mut()
            .insert("x-csrf-token", "csrf-fictional-1".parse().unwrap());
        let res = send(&gw.server.app, req).await;
        assert_eq!(res.status().as_u16(), 403, "{method}");
        assert_eq!(content_type(&res), "application/problem+json");
        let v = body_json(res).await;
        assert_eq!(v["code"], "forbidden");
        assert!(
            v["detail"]
                .as_str()
                .unwrap()
                .contains("personal access token")
        );
    }
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_accept_header_must_list_both_media_types() {
    let counter = Arc::new(AtomicUsize::new(0));
    let gw = gateway(
        vec![counting_read(counter.clone())],
        both(pat(&["tasks:read"])),
    );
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
        let res = send(&gw.server.app, req).await;
        assert_eq!(res.status().as_u16(), 400, "{accept:?}");
        assert_eq!(content_type(&res), "application/problem+json");
        let v = body_json(res).await;
        assert_eq!(v["code"], "malformed_request");
        assert!(v["detail"].as_str().unwrap().contains("text/event-stream"));
    }
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_malformed_envelope_never_reaches_a_tool() {
    let counter = Arc::new(AtomicUsize::new(0));
    let gw = gateway(
        vec![counting_read(counter.clone())],
        both(pat(&["tasks:read"])),
    );
    let call = json!({"name": "tasks_fixture_read", "arguments": {}});
    type Edit = fn(&mut axum::http::Request<axum::body::Body>);
    let edits: [Edit; 3] = [
        |r| {
            r.headers_mut().remove("mcp-method");
        },
        |r| {
            r.headers_mut()
                .insert("mcp-name", "tasks_other".parse().unwrap());
        },
        |r| {
            r.headers_mut()
                .insert("mcp-protocol-version", V2025.parse().unwrap());
        },
    ];
    for edit in edits {
        let mut req = envelope_2026(
            Some(PAT_TOKEN),
            1,
            "tools/call",
            Some("tasks_fixture_read"),
            call.clone(),
        );
        edit(&mut req);
        let res = send(&gw.server.app, req).await;
        assert_eq!(res.status().as_u16(), 400);
        assert_eq!(body_json(res).await["error"]["code"], -32020);
    }
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert!(gw.audit.records().is_empty());
}

#[tokio::test]
async fn get_and_delete_are_405_problems() {
    let gw = gateway(vec![fixture_read()], both(pat(&["tasks:read"])));
    for method in ["GET", "DELETE"] {
        let req = axum::http::Request::builder()
            .method(method)
            .uri("/mcp")
            .header("host", "localhost")
            .header("accept", ACCEPT)
            .header("authorization", format!("Bearer {PAT_TOKEN}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let res = send(&gw.server.app, req).await;
        assert_eq!(res.status().as_u16(), 405, "{method}");
        assert_eq!(content_type(&res), "application/problem+json");
    }
}

#[tokio::test]
async fn a_foreign_host_is_refused_and_the_allowed_hosts_are_configurable() {
    let gw = gateway(vec![fixture_read()], both(pat(&["tasks:read"])));
    let mut req = envelope_2026(Some(PAT_TOKEN), 1, "tools/list", None, json!({}));
    req.headers_mut()
        .insert("host", "evil.example".parse().unwrap());
    assert_eq!(send(&gw.server.app, req).await.status().as_u16(), 403);
    for host in [
        "localhost",
        "127.0.0.1",
        "[::1]",
        "localhost:8080",
        "[::1]:8080",
    ] {
        let mut req = envelope_2026(Some(PAT_TOKEN), 1, "tools/list", None, json!({}));
        req.headers_mut().insert("host", host.parse().unwrap());
        assert_eq!(
            send(&gw.server.app, req).await.status().as_u16(),
            200,
            "{host}"
        );
    }
    // a configured host
    let registry = Arc::new(
        wrapt_mcp::ToolRegistry::builder()
            .tool(fixture_read())
            .build()
            .unwrap(),
    );
    let mcp = wrapt_mcp::router(
        registry,
        wrapt_mcp::McpConfig::builder()
            .allowed_hosts(["mcp.wrapt.example"])
            .build(),
    );
    let s = server(mcp, Listener::Public, both(pat(&["tasks:read"])));
    let mut req = envelope_2026(Some(PAT_TOKEN), 1, "tools/list", None, json!({}));
    req.headers_mut()
        .insert("host", "mcp.wrapt.example".parse().unwrap());
    assert_eq!(send(&s.app, req).await.status().as_u16(), 200);
    let req = envelope_2026(Some(PAT_TOKEN), 1, "tools/list", None, json!({}));
    assert_eq!(
        send(&s.app, req).await.status().as_u16(),
        403,
        "localhost is no longer allowed"
    );
}

// ---- write charging ----

async fn agent_call(gw: &Gateway, name: &str, args: Value) -> Value {
    let mut req = envelope_2026(
        Some(AGENT_TOKEN),
        1,
        "tools/call",
        Some(name),
        json!({"name": name, "arguments": args}),
    );
    req.headers_mut()
        .insert("x-workplace-sandbox", SANDBOX.parse().unwrap());
    body_json(send(&gw.server.app, req).await).await
}

fn write_args(key: &str) -> Value {
    json!({"idempotency_key": key, "title": "t"})
}

#[tokio::test]
async fn write_tools_are_charged_against_the_agent_and_reads_are_not() {
    let who = agent_with(
        &["tasks", "tasks-write"],
        &["tasks:write"],
        policies(&[("tasks:write", PolicyMode::Direct)]),
        DataClassSet::empty(),
    );
    let gw = gateway_with(
        vec![fixture_read(), fixture_write()],
        Listener::Sandbox,
        both(who),
        |c| {
            c.rate_limits.agent_daily_writes = 1;
        },
    );
    for _ in 0..5 {
        let body = agent_call(&gw, "tasks_fixture_read", json!({})).await;
        assert!(!is_error(&body), "{body}");
    }
    let first = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    assert!(!is_error(&first), "{first}");
    assert_eq!(structured(&first)["key"], "k-1");
    let second = agent_call(&gw, "tasks_fixture_write", write_args("k-2")).await;
    let e = error_of(&second);
    assert_eq!(e["code"], "rate_limited");
    assert_eq!(e["retryable"], true);
    assert!(e["hint"].as_str().unwrap().contains("retry in"), "{e}");
    // a read is still free
    assert!(!is_error(
        &agent_call(&gw, "tasks_fixture_read", json!({})).await
    ));
    // the refusal is audited as denied
    let r = gw.audit.records();
    let denied: Vec<_> = r
        .iter()
        .filter(|r| r.outcome == AuditOutcome::Denied)
        .collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].tool, "tasks.fixture_write");
}

#[derive(Default)]
struct Alarms(std::sync::Mutex<Vec<wrapt_core::alarm::AgentAlarmKind>>);

impl wrapt_core::alarm::AgentAlarm for Alarms {
    fn raise(&self, _cx: &wrapt_core::Ctx, kind: wrapt_core::alarm::AgentAlarmKind) {
        self.0.lock().unwrap().push(kind);
    }
}

#[tokio::test]
async fn a_refused_agent_write_raises_write_rate_limited_and_a_pat_never_does() {
    use wrapt_core::alarm::AgentAlarmKind;
    let who = agent_with(
        &["tasks", "tasks-write"],
        &["tasks:write"],
        policies(&[("tasks:write", PolicyMode::Direct)]),
        DataClassSet::empty(),
    );
    let grant_id = who.principal.agent.as_ref().unwrap().grant_id;
    let alarms = Arc::new(Alarms::default());
    let gw = gateway_alarmed(
        vec![fixture_read(), fixture_write()],
        Listener::Sandbox,
        both(who),
        |c| {
            c.rate_limits.agent_daily_writes = 1;
        },
        Some(alarms.clone()),
    );
    // Reads and the first write raise nothing.
    assert!(!is_error(
        &agent_call(&gw, "tasks_fixture_read", json!({})).await
    ));
    assert!(!is_error(
        &agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await
    ));
    assert!(alarms.0.lock().unwrap().is_empty());
    // The refused write answers rate_limited as before and raises the alarm, each time.
    for key in ["k-2", "k-3"] {
        let body = agent_call(&gw, "tasks_fixture_write", write_args(key)).await;
        assert_eq!(error_of(&body)["code"], "rate_limited");
    }
    assert_eq!(
        *alarms.0.lock().unwrap(),
        vec![
            AgentAlarmKind::WriteRateLimited { grant_id },
            AgentAlarmKind::WriteRateLimited { grant_id }
        ]
    );
}

#[tokio::test]
async fn a_refused_write_without_an_alarm_registered_is_still_rate_limited() {
    let who = agent(&["tasks-write"], &["tasks:write"]);
    let gw = gateway_with(vec![fixture_write()], Listener::Sandbox, both(who), |c| {
        c.rate_limits.agent_daily_writes = 1;
    });
    let _ = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    let body = agent_call(&gw, "tasks_fixture_write", write_args("k-2")).await;
    assert_eq!(error_of(&body)["code"], "rate_limited");
}

#[tokio::test]
async fn a_pat_write_is_not_charged_by_the_gateway() {
    let gw = gateway_with(
        vec![fixture_write()],
        Listener::Public,
        both(pat(&["tasks:write"])),
        |c| {
            c.rate_limits.agent_daily_writes = 1;
        },
    );
    for i in 0..4 {
        let (_, body) = call_tool(
            &gw.server.app,
            PAT_TOKEN,
            "tasks_fixture_write",
            write_args(&format!("k-{i}")),
        )
        .await;
        assert!(!is_error(&body), "{body}");
    }
}

// ---- data classes ----

#[tokio::test]
async fn a_missing_data_class_is_forbidden_with_a_hint() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let tool = ToolSpec {
        handler: handler(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok(json!({"ok": true})))
        }),
        ..fixture_pii()
    };
    // the agent has the module scope but not the class
    let who = agent(&["crm"], &["crm:read"]);
    let gw = gateway_with(vec![tool.clone()], Listener::Sandbox, both(who), |_| {});
    let body = agent_call(&gw, "crm_fixture_pii", json!({})).await;
    let e = error_of(&body);
    assert_eq!(e["code"], "forbidden");
    assert_eq!(e["hint"], "requires `dc:crm.pii`; ask the thread owner");
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Denied);

    // with the class the call runs
    let mut classes = DataClassSet::empty();
    classes.insert(wrapt_core::principal::DataClass::CrmPii);
    let who = agent_with(&["crm"], &["crm:read"], Default::default(), classes);
    let gw = gateway_with(vec![tool], Listener::Sandbox, both(who), |_| {});
    let body = agent_call(&gw, "crm_fixture_pii", json!({})).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

// ---- audit ----

#[tokio::test]
async fn audit_records_have_keys_and_a_hash_but_never_values() {
    let sentinel = "sentinel-value-7f3a-jo@wrapt.example";
    let gw = gateway(
        vec![fixture_write(), fixture_read()],
        both(pat(&["tasks:write"])),
    );
    let args = json!({"title": sentinel, "idempotency_key": "k-9", "reason": sentinel});
    let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_write", args).await;
    assert!(!is_error(&body));
    let r = gw.audit.records();
    assert_eq!(r.len(), 1);
    let rec = &r[0];
    assert_eq!(rec.tool, "tasks.fixture_write");
    assert_eq!(rec.arg_keys, ["idempotency_key", "reason", "title"]);
    assert_eq!(rec.outcome, AuditOutcome::Applied);
    assert_eq!(rec.on_behalf_of, user());
    assert!(rec.subject.is_none());
    assert_eq!(rec.actor.kind().as_str(), "user");
    assert_eq!(
        rec.result_chars,
        serde_json::to_string(structured(&body))
            .unwrap()
            .chars()
            .count()
    );
    // the hash is of the canonical arguments: key order does not matter
    assert_eq!(rec.args_sha256.len(), 64);
    let reordered = json!({"reason": sentinel, "idempotency_key": "k-9", "title": sentinel});
    call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_write", reordered).await;
    let r = gw.audit.records();
    assert_eq!(r[0].args_sha256, r[1].args_sha256);
    let other = json!({"title": "other", "idempotency_key": "k-9"});
    call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_write", other).await;
    assert_ne!(gw.audit.records()[2].args_sha256, r[0].args_sha256);
    assert!(!format!("{:?}", gw.audit.records()).contains(sentinel));
}

#[tokio::test]
async fn audit_records_for_agents_carry_the_actor_and_subject() {
    let who = agent(&["tasks"], &["tasks:read"]);
    let gw = gateway_with(vec![fixture_read()], Listener::Sandbox, both(who), |_| {});
    agent_call(&gw, "tasks_fixture_read", json!({"limit": 2})).await;
    let rec = &gw.audit.records()[0];
    assert_eq!(rec.actor.kind().as_str(), "agent");
    assert_eq!(rec.subject.as_ref().unwrap().to_string(), "TH-1");
    assert_eq!(rec.outcome, AuditOutcome::Ok);
    assert_eq!(rec.arg_keys, ["limit"]);
}

#[tokio::test]
async fn audit_outcomes_follow_the_tool_outcome() {
    for (outcome, expected) in [
        (Outcome::Ok, AuditOutcome::Ok),
        (Outcome::Applied, AuditOutcome::Applied),
        (Outcome::Proposed, AuditOutcome::Proposed),
        (Outcome::Recorded, AuditOutcome::Recorded),
    ] {
        let tool = ToolSpec {
            handler: handler(move |_| Ok(ToolOutput::with_outcome(json!({"ok": true}), outcome))),
            ..fixture_read()
        };
        let gw = gateway(vec![tool], both(pat(&["tasks:read"])));
        call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
        assert_eq!(gw.audit.records()[0].outcome, expected);
    }
    // a validation failure and a tool error are errors
    let gw = gateway(vec![fixture_read()], both(pat(&["tasks:read"])));
    call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_read",
        json!({"limit": 0}),
    )
    .await;
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Error);
    // a forbidden tool error is a denial
    let gw = gateway(
        vec![failing(ToolError::new(ErrorCode::Forbidden, "no"))],
        both(pat(&["tasks:read"])),
    );
    call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Denied);
}

// ---- panics ----

const SENTINEL: &str = "panic-sentinel-5c1d@wrapt.example";

fn panicking() -> ToolSpec {
    ToolSpec {
        handler: Arc::new(|_| {
            Box::pin(async {
                tokio::task::yield_now().await;
                if true {
                    panic!("failure for {SENTINEL}");
                }
                Ok(ToolOutput::ok(json!({})))
            })
        }),
        ..fixture_boom()
    }
}

#[tokio::test]
async fn a_panic_after_an_await_is_an_internal_error_at_once() {
    let gw = gateway(vec![panicking()], both(pat(&["tasks:read"])));
    let started = std::time::Instant::now();
    let (status, body) = call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_boom",
        json!({"limit": 1}),
    )
    .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert_eq!(status, 200);
    let e = error_of(&body);
    assert_eq!(e["code"], "internal");
    assert!(!body.to_string().contains(SENTINEL));
    let r = gw.audit.records();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].outcome, AuditOutcome::Error);
    assert!(!format!("{r:?}").contains(SENTINEL));
}

const CHILD: &str = "WRAPT_MCP_PANIC_CHILD";

#[tokio::test]
async fn child_panicking_tool() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let gw = gateway(vec![panicking()], both(pat(&["tasks:read"])));
    let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_boom", json!({})).await;
    assert_eq!(structured(&body)["code"], "internal");
}

#[test]
fn a_panicking_tool_prints_no_payload_to_stderr() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    // The libtest name of a test is its module path without the crate root, then the function name.
    let child = match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::child_panicking_tool"),
        None => "child_panicking_tool".to_owned(),
    };
    let out = Command::new(std::env::current_exe().unwrap())
        .args([child.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the child failed:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("running 1 test\n") && stdout.contains("1 passed"),
        "the child did not run exactly one test:\n{stdout}"
    );
    assert!(
        !stdout.contains(SENTINEL) && !stderr.contains(SENTINEL),
        "the payload leaked:\n{stdout}\n{stderr}"
    );
}

// ---- logs ----

#[derive(Clone, Default)]
struct Buf(Arc<std::sync::Mutex<Vec<u8>>>);

struct BufWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for BufWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
    type Writer = BufWriter;
    fn make_writer(&'a self) -> Self::Writer {
        BufWriter(self.0.clone())
    }
}

impl Buf {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

#[tokio::test]
async fn logs_at_trace_carry_no_argument_or_result_values() {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt;
    let arg_sentinel = "arg-sentinel-91be@wrapt.example";
    let result_sentinel = "result-sentinel-44ad@wrapt.example";
    let tool = ToolSpec {
        handler: handler(move |_| Ok(ToolOutput::ok(json!({"note": result_sentinel})))),
        ..fixture_write()
    };
    // The default audit sink (it logs) and no recording sink, as in production.
    let registry = Arc::new(
        wrapt_mcp::ToolRegistry::builder()
            .tool(tool)
            .build()
            .unwrap(),
    );
    let app = server(
        wrapt_mcp::router(registry, wrapt_mcp::McpConfig::default()),
        Listener::Public,
        both(pat(&["tasks:write"])),
    )
    .app;

    // The wrapt layer at `trace`, and, as a control, a plain layer that has no cap.
    let capped = Buf::default();
    let uncapped = Buf::default();
    let cfg = wrapt_telemetry::TelemetryConfig {
        log_filter: "trace".to_owned(),
        ..Default::default()
    };
    let subscriber = tracing_subscriber::Registry::default()
        .with(wrapt_telemetry::layer(&cfg, capped.clone()).unwrap())
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(uncapped.clone())
                .with_filter(tracing_subscriber::filter::LevelFilter::TRACE),
        );
    let _guard = tracing::subscriber::set_default(subscriber);

    let args = json!({"title": arg_sentinel, "idempotency_key": "k-1", "reason": arg_sentinel});
    let (_, body) = call_tool(&app, PAT_TOKEN, "tasks_fixture_write", args).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(structured(&body)["note"], result_sentinel);

    let capped = capped.text();
    assert!(!capped.is_empty(), "the capped layer saw nothing");
    assert!(
        capped.contains("tasks.fixture_write"),
        "our own span is logged:\n{capped}"
    );
    for s in [arg_sentinel, result_sentinel] {
        assert!(!capped.contains(s), "{s} reached the logs:\n{capped}");
    }
    // The control proves rmcp does log content, so the cap is what keeps it out.
    let uncapped = uncapped.text();
    assert!(
        uncapped.contains(arg_sentinel) || uncapped.contains(result_sentinel),
        "the control layer saw no content, so this test would pass for any reason:\n{uncapped}"
    );
}

// ---- failed calls obey the result budget ----

#[tokio::test]
async fn a_huge_rejected_argument_is_not_echoed_and_the_result_stays_within_the_budget() {
    let gw = gateway(vec![fixture_read()], both(pat(&["tasks:read"])));
    let huge = "x".repeat(30_000);
    let (status, body) = call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_read",
        json!({"limit": huge, "query": 5, "nosuch": huge}),
    )
    .await;
    assert_eq!(status, 200);
    let e = error_of(&body);
    assert_eq!(e["code"], "validation_failed");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.chars().count() <= 24_000,
        "{} chars",
        text.chars().count()
    );
    assert!(
        !text.contains(&huge[..100]),
        "the rejected value was echoed"
    );
    let errors = e["errors"].as_array().unwrap();
    assert!(!errors.is_empty() && errors.len() <= 10);
    for f in errors {
        assert!(f["message"].as_str().unwrap().chars().count() <= 200, "{f}");
        assert!(f["path"].as_str().unwrap().chars().count() <= 200, "{f}");
    }
}

#[tokio::test]
async fn a_tool_error_with_a_huge_message_and_hint_is_bounded() {
    let spec = ToolSpec {
        handler: handler(|_| {
            Err(ToolError::new(ErrorCode::NotFound, "m".repeat(100_000))
                .with_hint("h".repeat(100_000)))
        }),
        ..fixture_boom()
    };
    let gw = gateway(vec![spec], both(pat(&["tasks:read"])));
    let (status, body) =
        call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_boom", json!({})).await;
    assert_eq!(status, 200);
    let e = error_of(&body);
    assert_eq!(e["code"], "not_found");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.chars().count() <= 24_000,
        "{} chars",
        text.chars().count()
    );
    assert!(e["message"].as_str().unwrap().chars().count() <= 1_000);
    assert!(e["message"].as_str().unwrap().ends_with('…'));
    assert!(e["hint"].as_str().unwrap().chars().count() <= 1_000);
}

// ---- the expensive class ----

#[tokio::test]
async fn an_expensive_tool_is_charged_against_the_rest_bucket_and_others_are_not() {
    let expensive = ToolSpec {
        expensive: true,
        run_scoped: false,
        ..read("tasks.fixture_expensive", Toolset::Tasks, &["tasks:read"])
    };
    let gw = gateway_with(
        vec![fixture_read(), expensive],
        Listener::Public,
        both(pat(&["tasks:read"])),
        |c| {
            // 5 at once, then one per hour: the sixth call refuses whatever the machine's speed.
            c.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1, 3600, 5);
        },
    );
    for i in 0..5 {
        let (_, body) = call_tool(
            &gw.server.app,
            PAT_TOKEN,
            "tasks_fixture_expensive",
            json!({}),
        )
        .await;
        assert!(!is_error(&body), "call {i}: {body}");
    }
    let (_, sixth) = call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_expensive",
        json!({}),
    )
    .await;
    let e = error_of(&sixth);
    assert_eq!(e["code"], "rate_limited");
    assert_eq!(e["retryable"], true);
    assert!(e["hint"].as_str().unwrap().contains("retry in"), "{e}");
    // A tool that is not expensive is never charged.
    for _ in 0..8 {
        let (_, body) = call_tool(&gw.server.app, PAT_TOKEN, "tasks_fixture_read", json!({})).await;
        assert!(!is_error(&body), "{body}");
    }
    let denied = gw
        .audit
        .records()
        .into_iter()
        .filter(|r| r.outcome == AuditOutcome::Denied)
        .count();
    assert_eq!(denied, 1);
}
