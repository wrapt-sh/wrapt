//! AG6d D13: the run-aware gate for tool calls of sandbox loop runs.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use support::tools::*;
use support::*;
use wrapt_core::auth::Listener;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp::{AuditOutcome, McpAuditSink, McpConfig, ToolRegistry, router};
use wrapt_mcp_api::{
    Access, GateDecision, ProxyCall, ProxyResult, ProxyTool, ProxyToolSource, RunToolGate,
    ToolError, ToolInfo, ToolOutput, ToolSpec, Toolset,
};

#[derive(Default)]
struct FakeGate {
    /// What `before_call` answers next; `Dispatch` by default.
    next: Mutex<Option<Result<GateDecision, ToolError>>>,
    /// `before:<run>:<tool>` and `after:<run>:<tool>:<ok>` in order.
    log: Mutex<Vec<String>>,
    /// What `check_proxied` / `before_proxied_call` answer next (PL8-5); only used by the tests
    /// that call a proxied tool.
    check_next: Mutex<Option<Result<(), ToolError>>>,
    before_proxied_next: Mutex<Option<Result<GateDecision, ToolError>>>,
}

impl FakeGate {
    fn script(&self, answer: Result<GateDecision, ToolError>) {
        *self.next.lock().unwrap() = Some(answer);
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

/// A gate that keeps the defaults of the proxied hooks.
struct DefaultGate;

#[async_trait]
impl RunToolGate for DefaultGate {
    async fn before_call(
        &self,
        _: &Ctx,
        _: &str,
        _: &ToolSpec,
        _: &Value,
    ) -> Result<GateDecision, ToolError> {
        Ok(GateDecision::Dispatch)
    }

    async fn after_call(
        &self,
        _: &Ctx,
        _: &str,
        _: &ToolSpec,
        _: &Value,
        _: &Result<ToolOutput, ToolError>,
    ) {
    }
}

#[async_trait]
impl RunToolGate for FakeGate {
    async fn check_proxied(
        &self,
        _cx: &Ctx,
        run_ref: &str,
        wire_name: &str,
        tool: Option<&ToolInfo>,
    ) -> Result<(), ToolError> {
        self.log.lock().unwrap().push(format!(
            "check:{run_ref}:{wire_name}:{}",
            tool.map_or("hidden", |t| t.name.as_str())
        ));
        self.check_next.lock().unwrap().take().unwrap_or(Ok(()))
    }

    async fn before_proxied_call(
        &self,
        _cx: &Ctx,
        run_ref: &str,
        tool: &ToolInfo,
        _args: &Value,
    ) -> Result<GateDecision, ToolError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("before_proxied:{run_ref}:{}", tool.name));
        self.before_proxied_next
            .lock()
            .unwrap()
            .take()
            .unwrap_or(Ok(GateDecision::Dispatch))
    }

    async fn after_proxied_call(
        &self,
        _cx: &Ctx,
        run_ref: &str,
        tool: &ToolInfo,
        _args: &Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        self.log.lock().unwrap().push(format!(
            "after_proxied:{run_ref}:{}:{}",
            tool.name,
            outcome.is_ok()
        ));
    }

    async fn before_call(
        &self,
        _cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        _args: &Value,
    ) -> Result<GateDecision, ToolError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("before:{run_ref}:{}", spec.name));
        self.next
            .lock()
            .unwrap()
            .take()
            .unwrap_or(Ok(GateDecision::Dispatch))
    }

    async fn after_call(
        &self,
        _cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        _args: &Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        self.log
            .lock()
            .unwrap()
            .push(format!("after:{run_ref}:{}:{}", spec.name, outcome.is_ok()));
    }
}

fn both(who: wrapt_core::auth::Authenticated) -> wrapt_http::testing::StaticAuthenticator {
    authenticator(who.clone(), who)
}

fn gate_gateway(who: wrapt_core::auth::Authenticated, gate: Option<Arc<FakeGate>>) -> Gateway {
    gate_gateway_for(vec![fixture_read(), fixture_write()], who, gate)
}

fn gate_gateway_for(
    tools: Vec<ToolSpec>,
    who: wrapt_core::auth::Authenticated,
    gate: Option<Arc<FakeGate>>,
) -> Gateway {
    gateway_gated(
        tools,
        Listener::Sandbox,
        both(who),
        |_| {},
        None,
        gate.map(|g| g as Arc<dyn RunToolGate>),
    )
}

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

fn run_agent() -> wrapt_core::auth::Authenticated {
    loop_run_agent(true, &["tasks", "tasks-write"], &["tasks:write"])
}

#[tokio::test]
async fn a_sandbox_run_call_goes_through_before_then_after() {
    let gate = Arc::new(FakeGate::default());
    let gw = gate_gateway(run_agent(), Some(gate.clone()));
    let body = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(structured(&body)["key"], "k-1");
    assert_eq!(
        gate.log(),
        [
            "before:L-1/run-1:tasks.fixture_write",
            "after:L-1/run-1:tasks.fixture_write:true"
        ]
    );
}

#[tokio::test]
async fn an_answer_is_returned_without_dispatch_or_after() {
    let gate = Arc::new(FakeGate::default());
    gate.script(Ok(GateDecision::Answer(json!({"recorded": "test run"}))));
    let gw = gate_gateway(run_agent(), Some(gate.clone()));
    let body = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(structured(&body), &json!({"recorded": "test run"}));
    assert_eq!(gate.log(), ["before:L-1/run-1:tasks.fixture_write"]);
}

#[tokio::test]
async fn a_refusal_refuses_the_call_and_dispatches_nothing() {
    let gate = Arc::new(FakeGate::default());
    gate.script(Err(ToolError::new(ErrorCode::Forbidden, "limit reached")));
    let gw = gate_gateway(run_agent(), Some(gate.clone()));
    let body = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(structured(&body)["code"], "forbidden");
    assert_eq!(gate.log(), ["before:L-1/run-1:tasks.fixture_write"]);
}

#[tokio::test]
async fn a_failed_call_is_reported_to_after_call() {
    let gate = Arc::new(FakeGate::default());
    let failing = ToolSpec {
        handler: handler(|_| Err(fixture_error(ErrorCode::NotFound))),
        ..fixture_write()
    };
    let gw = gateway_gated(
        vec![failing],
        Listener::Sandbox,
        both(run_agent()),
        |_| {},
        None,
        Some(gate.clone() as Arc<dyn RunToolGate>),
    );
    let body = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(
        gate.log(),
        [
            "before:L-1/run-1:tasks.fixture_write",
            "after:L-1/run-1:tasks.fixture_write:false"
        ]
    );
}

#[tokio::test]
async fn an_answer_does_not_skip_input_validation() {
    let gate = Arc::new(FakeGate::default());
    gate.script(Ok(GateDecision::Answer(json!({"recorded": "test run"}))));
    let gw = gate_gateway(run_agent(), Some(gate.clone()));
    // A write without its idempotency key must fail validation, not be answered as recorded.
    let body = agent_call(&gw, "tasks_fixture_write", json!({"title": "t"})).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(structured(&body)["code"], "validation_failed");
    assert!(gate.log().is_empty(), "{:?}", gate.log());
}

#[tokio::test]
async fn an_answer_does_not_skip_the_data_class_check() {
    let gate = Arc::new(FakeGate::default());
    gate.script(Ok(GateDecision::Answer(json!({"recorded": "test run"}))));
    let gw = gate_gateway_for(
        vec![fixture_pii()],
        loop_run_agent_with(
            true,
            &["crm"],
            &["crm:read"],
            Default::default(),
            wrapt_core::principal::DataClassSet::empty(),
        ),
        Some(gate.clone()),
    );
    let body = agent_call(&gw, "crm_fixture_pii", json!({})).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(structured(&body)["code"], "forbidden");
    assert_eq!(structured(&body)["message"], "missing data class");
    assert!(gate.log().is_empty(), "{:?}", gate.log());
}

#[tokio::test]
async fn an_answer_does_not_skip_the_deny_policy() {
    let gate = Arc::new(FakeGate::default());
    gate.script(Ok(GateDecision::Answer(json!({"recorded": "test run"}))));
    let gw = gate_gateway_for(
        vec![fixture_write()],
        loop_run_agent_with(
            true,
            &["tasks-write"],
            &["tasks:write"],
            policies(&[("*", wrapt_core::principal::PolicyMode::Deny)]),
            wrapt_core::principal::DataClassSet::empty(),
        ),
        Some(gate.clone()),
    );
    let body = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(structured(&body)["code"], "forbidden");
    assert!(gate.log().is_empty(), "{:?}", gate.log());
}

#[tokio::test]
async fn other_principals_never_reach_the_gate() {
    // A thread grant.
    let gate = Arc::new(FakeGate::default());
    let gw = gate_gateway(
        agent_with(
            &["tasks", "tasks-write"],
            &["tasks:write"],
            policies(&[("tasks:write", wrapt_core::principal::PolicyMode::Direct)]),
            wrapt_core::principal::DataClassSet::empty(),
        ),
        Some(gate.clone()),
    );
    assert!(!is_error(
        &agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await
    ));
    // A worker-held run grant (no sandbox).
    let worker = loop_run_agent(false, &["tasks", "tasks-write"], &["tasks:write"]);
    let gw = gate_gateway(worker, Some(gate.clone()));
    assert!(!is_error(
        &agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await
    ));
    // A personal access token.
    let gw = gateway_gated(
        vec![fixture_write()],
        Listener::Public,
        both(pat(&["tasks:write"])),
        |_| {},
        None,
        Some(gate.clone() as Arc<dyn RunToolGate>),
    );
    let (_, body) = call_tool(
        &gw.server.app,
        PAT_TOKEN,
        "tasks_fixture_write",
        write_args("k-1"),
    )
    .await;
    assert!(!is_error(&body), "{body}");
    assert!(gate.log().is_empty(), "{:?}", gate.log());
}

#[tokio::test]
async fn without_a_gate_a_sandbox_run_call_is_unchanged() {
    let gw = gate_gateway(run_agent(), None);
    let body = agent_call(&gw, "tasks_fixture_write", write_args("k-1")).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(structured(&body)["key"], "k-1");
}

// ---- PL8-5 T2: proxied (plugin) tools through the gate ----

/// A source that logs into the gate's log, so a test sees the order of hooks and the source.
struct Source {
    tools: Vec<ProxyTool>,
    log: Arc<FakeGate>,
}

#[async_trait]
impl ProxyToolSource for Source {
    async fn tools(&self, _cx: &Ctx) -> Vec<ProxyTool> {
        self.tools.clone()
    }

    async fn call(&self, tool: &ProxyTool, _call: ProxyCall) -> Result<ProxyResult, ToolError> {
        self.log
            .log
            .lock()
            .unwrap()
            .push(format!("source:{}", tool.name));
        Ok(ProxyResult::Forwarded {
            text: "pong".into(),
        })
    }
}

fn proxy_tool(name: &str, scopes: &[&str], classes: &[DataClass]) -> ProxyTool {
    wrapt_core::agent::register_plugin_toolset("acme-sync.read").unwrap();
    ProxyTool {
        name: name.to_owned(),
        plugin: "acme-sync".to_owned(),
        changes: vec!["plugins".to_owned()],
        title: "Run".to_owned(),
        description: "Runs a sync.".to_owned(),
        input_schema: json!({"type": "object", "additionalProperties": false})
            .as_object()
            .unwrap()
            .clone(),
        toolset: Toolset::parse("acme-sync.read"),
        access: Access::Read,
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        data_classes: classes.to_vec(),
        answers: None,
    }
}

fn plugin_agent(sandboxed: bool) -> wrapt_core::auth::Authenticated {
    loop_run_agent(sandboxed, &["acme-sync.read"], &["tasks:read"])
}

fn proxy_gateway(
    tools: Vec<ProxyTool>,
    who: wrapt_core::auth::Authenticated,
    gate: Arc<FakeGate>,
    register_gate: Option<Arc<dyn RunToolGate>>,
) -> Gateway {
    let registry = Arc::new(
        ToolRegistry::builder()
            .tools(vec![fixture_read()])
            .build()
            .unwrap(),
    );
    registry.add_proxy_source(Arc::new(Source { tools, log: gate }));
    let audit = Arc::new(RecordingAudit::default());
    let sink: Arc<dyn McpAuditSink> = audit.clone();
    let mut config = McpConfig::builder().audit(sink);
    if let Some(g) = register_gate {
        config = config.run_gate(g);
    }
    let mcp = router(registry, config.build());
    let server = server_with(mcp, Listener::Sandbox, both(who), |mut config| {
        config.rate_limits.agent = loose();
        config.rate_limits.agent_write = loose();
        config
    });
    Gateway { server, audit }
}

fn run_ref_tool() -> ProxyTool {
    proxy_tool("acme-sync.run", &["tasks:read"], &[])
}

fn with_gate(tools: Vec<ProxyTool>, sandboxed: bool) -> (Gateway, Arc<FakeGate>) {
    let gate = Arc::new(FakeGate::default());
    let gw = proxy_gateway(
        tools,
        plugin_agent(sandboxed),
        gate.clone(),
        Some(gate.clone() as Arc<dyn RunToolGate>),
    );
    (gw, gate)
}

#[tokio::test]
async fn a_proxied_call_goes_check_before_source_after_and_is_audited() {
    let (gw, gate) = with_gate(vec![run_ref_tool()], true);
    let body = agent_call(&gw, "acme-sync_run", json!({})).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(
        gate.log(),
        [
            "check:L-1/run-1:acme-sync_run:acme-sync.run",
            "before_proxied:L-1/run-1:acme-sync.run",
            "source:acme-sync.run",
            "after_proxied:L-1/run-1:acme-sync.run:true"
        ]
    );
    let rows = gw.audit.records();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tool, "acme-sync.run");
    assert_eq!(rows[0].outcome, AuditOutcome::Ok);
}

#[tokio::test]
async fn a_proxied_answer_skips_the_source_and_after() {
    let (gw, gate) = with_gate(vec![run_ref_tool()], true);
    *gate.before_proxied_next.lock().unwrap() =
        Some(Ok(GateDecision::Answer(json!({"recorded": "test run"}))));
    let body = agent_call(&gw, "acme-sync_run", json!({})).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(structured(&body), &json!({"recorded": "test run"}));
    assert_eq!(
        gate.log(),
        [
            "check:L-1/run-1:acme-sync_run:acme-sync.run",
            "before_proxied:L-1/run-1:acme-sync.run"
        ]
    );
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Recorded);
}

#[tokio::test]
async fn a_check_proxied_refusal_skips_the_source_and_is_audited_as_denied() {
    let (gw, gate) = with_gate(vec![run_ref_tool()], true);
    *gate.check_next.lock().unwrap() =
        Some(Err(ToolError::new(ErrorCode::Forbidden, "not declared")));
    let body = agent_call(&gw, "acme-sync_run", json!({})).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(structured(&body)["code"], "forbidden");
    assert_eq!(gate.log(), ["check:L-1/run-1:acme-sync_run:acme-sync.run"]);
    let rows = gw.audit.records();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, AuditOutcome::Denied);
}

#[tokio::test]
async fn a_before_proxied_refusal_skips_the_source() {
    let (gw, gate) = with_gate(vec![run_ref_tool()], true);
    *gate.before_proxied_next.lock().unwrap() =
        Some(Err(ToolError::new(ErrorCode::Forbidden, "limit reached")));
    let body = agent_call(&gw, "acme-sync_run", json!({})).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(structured(&body)["code"], "forbidden");
    assert_eq!(
        gate.log(),
        [
            "check:L-1/run-1:acme-sync_run:acme-sync.run",
            "before_proxied:L-1/run-1:acme-sync.run"
        ]
    );
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Denied);
}

#[tokio::test]
async fn a_non_sandbox_caller_takes_the_old_path_with_no_hook() {
    let (gw, gate) = with_gate(vec![run_ref_tool()], false);
    let body = agent_call(&gw, "acme-sync_run", json!({})).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(gate.log(), ["source:acme-sync.run"]);
}

#[tokio::test]
async fn a_gateway_with_no_gate_takes_the_old_path() {
    let gate = Arc::new(FakeGate::default());
    let gw = proxy_gateway(vec![run_ref_tool()], plugin_agent(true), gate.clone(), None);
    let body = agent_call(&gw, "acme-sync_run", json!({})).await;
    assert!(!is_error(&body), "{body}");
    assert_eq!(gate.log(), ["source:acme-sync.run"]);
}

#[tokio::test]
async fn a_hidden_name_is_unknown_after_check_proxied_with_none() {
    // The agent holds tasks:read only; the tool needs tasks:write, so it is not visible.
    let hidden = proxy_tool("acme-sync.hidden", &["tasks:write"], &[]);
    let (gw, gate) = with_gate(vec![hidden], true);
    let body = agent_call(&gw, "acme-sync_hidden", json!({})).await;
    assert_eq!(body["error"]["message"], "unknown tool");
    assert_eq!(gate.log(), ["check:L-1/run-1:acme-sync_hidden:hidden"]);
    // A name no source offers is not asked about at all.
    let body = agent_call(&gw, "acme-sync_nothing", json!({})).await;
    assert_eq!(body["error"]["message"], "unknown tool");
    assert_eq!(gate.log().len(), 2);
}

#[tokio::test]
async fn a_gate_with_the_default_hooks_refuses_a_visible_proxied_call() {
    let log = Arc::new(FakeGate::default());
    let gw = proxy_gateway(
        vec![run_ref_tool()],
        plugin_agent(true),
        log.clone(),
        Some(Arc::new(DefaultGate) as Arc<dyn RunToolGate>),
    );
    let body = agent_call(&gw, "acme-sync_run", json!({})).await;
    assert!(is_error(&body), "{body}");
    assert_eq!(structured(&body)["code"], "forbidden");
    assert!(log.log().is_empty(), "the source was not reached");
    assert_eq!(gw.audit.records()[0].outcome, AuditOutcome::Denied);
}
