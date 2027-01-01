//! AG7 D9: `ToolInvoker`, the gateway pipeline without HTTP. The cases mirror the HTTP ones in
//! `call.rs`: visibility, validation, data classes, the `deny` policy, audit, the budget and the
//! deadline.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use support::tools::*;
use support::*;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::auth::Authenticated;
use wrapt_core::id::GrantId;
use wrapt_core::principal::ModuleOff;
use wrapt_core::principal::{DataClass, DataClassSet, PolicyMode, PrincipalKind};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp::{AuditOutcome, ToolRegistry, invoker};
use wrapt_mcp_api::{
    Access, Outcome, ProxyCall, ProxyResult, ProxyTool, ProxyToolSource, ToolError, ToolInvoker,
    ToolOutput, ToolSpec, Toolset,
};

struct Rig {
    invoker: Arc<dyn ToolInvoker>,
    audit: Arc<RecordingAudit>,
    clock: Arc<wrapt_core::time::ManualClock>,
}

fn rig(tools: Vec<ToolSpec>) -> Rig {
    let registry = Arc::new(ToolRegistry::builder().tools(tools).build().unwrap());
    let audit = Arc::new(RecordingAudit::default());
    Rig {
        invoker: invoker(registry, audit.clone()),
        audit,
        clock: wrapt_testkit::manual_clock(),
    }
}

fn ctx(rig: &Rig, who: &Authenticated) -> Ctx {
    let principal = (*who.principal).clone();
    let actor = if principal.kind == PrincipalKind::Agent {
        Actor::Agent {
            user_id: principal.user_id,
            agent: AgentInfo {
                kind: AgentKind::LoopRun,
                reference: "TH-1".parse().unwrap(),
                grant_id: GrantId::new(),
                provider: "loops".to_owned(),
            },
        }
    } else {
        Actor::User {
            user_id: principal.user_id,
        }
    };
    let clock: Arc<dyn Clock> = rig.clock.clone();
    Ctx::builder(actor, principal, clock).build().unwrap()
}

fn error(result: Result<ToolOutput, ToolError>) -> ToolError {
    result.expect_err("the call should fail")
}

#[tokio::test]
async fn the_listing_is_what_tools_list_shows_that_principal() {
    let tools = vec![
        fixture_read(),
        fixture_write(),
        comments_list(),
        fixture_pii(),
    ];
    let who = agent(&["tasks"], &["tasks:read", "tasks:write", "comments:read"]);
    let gw = gateway_with(
        tools.clone(),
        wrapt_core::auth::Listener::Sandbox,
        authenticator(who.clone(), who.clone()),
        |_| {},
    );
    let http: Vec<String> = list_tools(&gw.server.app, AGENT_TOKEN).await["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    let r = rig(tools);
    let listed = r.invoker.tools(&ctx(&r, &who)).await;
    let names: Vec<&str> = listed.iter().map(|t| t.wire_name.as_str()).collect();
    assert_eq!(names, http);
    // core tools and the granted toolset: the Tasks read tool, comments (not granted) is hidden
    assert!(names.contains(&"tasks_fixture_read"));
    assert!(!names.contains(&"comments_list"));
    assert!(
        !names.contains(&"tasks_fixture_write"),
        "no tasks-write toolset"
    );
    let info = listed
        .iter()
        .find(|t| t.wire_name == "tasks_fixture_read")
        .unwrap();
    assert_eq!(info.name, "tasks.fixture_read");
    assert_eq!(info.access, Access::Read);
    assert_eq!(info.toolset, Toolset::Tasks);
    assert_eq!(info.input_schema["type"], "object");
    // ADR-0129: a first-party tool is neither proxied nor, unless declared, an outside channel.
    assert!(!info.external_channel && !info.proxied);
}

/// ADR-0129: `ToolInfo` says which read tools reach outside (`external_channel`), so an
/// in-process caller such as Home's Ask can leave them out.
#[tokio::test]
async fn an_external_channel_tool_is_listed_with_its_flag() {
    let mut outside = read(
        "internet.fixture_fetch",
        Toolset::Internet,
        &["internet:read"],
    );
    outside.external_channel = true;
    let r = rig(vec![fixture_read(), outside]);
    let who = agent(&["tasks", "internet"], &["tasks:read", "internet:read"]);
    let listed = r.invoker.tools(&ctx(&r, &who)).await;
    let flags: Vec<(&str, bool, bool)> = listed
        .iter()
        .map(|t| (t.name.as_str(), t.external_channel, t.proxied))
        .collect();
    assert_eq!(
        flags,
        [
            ("tasks.fixture_read", false, false),
            ("internet.fixture_fetch", true, false)
        ]
    );
}

#[tokio::test]
async fn an_invisible_toolset_a_missing_scope_and_an_unknown_tool_answer_the_same_not_found() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let read = ToolSpec {
        handler: handler(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok(json!({"ok": true})))
        }),
        ..fixture_read()
    };
    let r = rig(vec![read, fixture_write()]);
    // toolset not granted
    let no_toolset = agent(&["notes"], &["tasks:read"]);
    // toolset granted, scope missing
    let no_scope = agent(&["tasks"], &["notes:read"]);
    let mut seen = Vec::new();
    for who in [&no_toolset, &no_scope] {
        let e = error(
            r.invoker
                .call(&ctx(&r, who), "tasks_fixture_read", json!({}))
                .await,
        );
        seen.push(e);
    }
    let unknown = error(
        r.invoker
            .call(&ctx(&r, &no_toolset), "tasks_does_not_exist", json!({}))
            .await,
    );
    assert_eq!(unknown.code, ErrorCode::NotFound);
    for e in &seen {
        assert_eq!(e, &unknown, "no oracle between hidden and unknown");
    }
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    // every refusal is audited as denied
    let records = r.audit.records();
    assert_eq!(records.len(), 3);
    assert!(records.iter().all(|x| x.outcome == AuditOutcome::Denied));
    // a session is never served
    let session = session_principal();
    assert!(r.invoker.tools(&ctx(&r, &session)).await.is_empty());
}

#[tokio::test]
async fn a_valid_call_runs_for_an_agent_and_for_a_pat() {
    let r = rig(vec![fixture_read()]);
    for who in [agent(&["tasks"], &["tasks:read"]), pat(&["tasks:read"])] {
        let out = r
            .invoker
            .call(&ctx(&r, &who), "tasks_fixture_read", json!({"limit": 2}))
            .await
            .unwrap();
        assert_eq!(out.value, json!({"ok": true}));
        assert_eq!(out.outcome, Outcome::Ok);
    }
}

#[tokio::test]
async fn schema_errors_are_validation_failed_with_the_paths_and_do_not_run_the_handler() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let read = ToolSpec {
        handler: handler(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok(json!({})))
        }),
        ..fixture_read()
    };
    let r = rig(vec![read]);
    let who = agent(&["tasks"], &["tasks:read"]);
    let e = error(
        r.invoker
            .call(
                &ctx(&r, &who),
                "tasks_fixture_read",
                json!({"limit": 0, "extra": "x".repeat(50_000)}),
            )
            .await,
    );
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    let hint = e.hint.unwrap();
    assert!(hint.contains("/limit"), "{hint}");
    assert!(hint.chars().count() <= 1_000);
    assert!(
        !hint.contains(&"x".repeat(100)),
        "the rejected value is never echoed"
    );
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert_eq!(r.audit.records()[0].outcome, AuditOutcome::Error);
}

#[tokio::test]
async fn a_missing_data_class_is_forbidden_with_a_hint() {
    let r = rig(vec![fixture_pii()]);
    let who = agent(&["crm"], &["crm:read"]);
    let e = error(
        r.invoker
            .call(&ctx(&r, &who), "crm_fixture_pii", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert_eq!(
        e.hint.as_deref(),
        Some("requires `dc:crm.pii`; ask the thread owner")
    );
    assert_eq!(r.audit.records()[0].outcome, AuditOutcome::Denied);

    let mut classes = DataClassSet::empty();
    classes.insert(DataClass::CrmPii);
    let with = agent_with(&["crm"], &["crm:read"], Default::default(), classes);
    r.invoker
        .call(&ctx(&r, &with), "crm_fixture_pii", json!({}))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_deny_write_policy_refuses_a_write_tool_and_apply_runs_it() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let write = ToolSpec {
        handler: handler(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::with_outcome(
                json!({"ok": true}),
                Outcome::Applied,
            ))
        }),
        ..fixture_write()
    };
    let r = rig(vec![write]);
    let args = json!({"idempotency_key": "k-1", "title": "A fictional title"});
    let denied = agent_with(
        &["tasks-write"],
        &["tasks:write"],
        policies(&[("*", PolicyMode::Deny)]),
        DataClassSet::empty(),
    );
    let e = error(
        r.invoker
            .call(&ctx(&r, &denied), "tasks_fixture_write", args.clone())
            .await,
    );
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert_eq!(r.audit.records()[0].outcome, AuditOutcome::Denied);

    let direct = agent_with(
        &["tasks-write"],
        &["tasks:write"],
        policies(&[("tasks:write", PolicyMode::Direct)]),
        DataClassSet::empty(),
    );
    let out = r
        .invoker
        .call(&ctx(&r, &direct), "tasks_fixture_write", args)
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_call_writes_one_audit_record_with_keys_and_a_hash_but_no_values() {
    let r = rig(vec![fixture_read()]);
    let who = agent(&["tasks"], &["tasks:read"]);
    r.invoker
        .call(
            &ctx(&r, &who),
            "tasks_fixture_read",
            json!({"query": "secret-q"}),
        )
        .await
        .unwrap();
    let records = r.audit.records();
    assert_eq!(records.len(), 1);
    let rec = &records[0];
    assert_eq!(rec.tool, "tasks.fixture_read");
    assert_eq!(rec.actor.kind().as_str(), "agent");
    assert_eq!(rec.subject.as_ref().unwrap().to_string(), "TH-1");
    assert_eq!(rec.arg_keys, ["query"]);
    assert_eq!(rec.args_sha256.len(), 64);
    assert_eq!(rec.outcome, AuditOutcome::Ok);
    assert!(rec.result_chars > 0);
    assert!(!format!("{rec:?}").contains("secret-q"));
}

#[tokio::test]
async fn a_result_over_the_budget_is_cut_and_marked_and_one_that_cannot_fit_is_internal() {
    let big = ToolSpec {
        handler: handler(|_| Ok(ToolOutput::ok(json!({"body": "x".repeat(40_000)})))),
        ..fixture_read()
    };
    let r = rig(vec![big]);
    let who = pat(&["tasks:read"]);
    let out = r
        .invoker
        .call(&ctx(&r, &who), "tasks_fixture_read", json!({}))
        .await
        .unwrap();
    assert_eq!(out.value["truncated"], true);
    assert!(out.value.to_string().chars().count() <= 24_000);
    assert!(r.audit.records()[0].result_chars <= 24_000);

    let huge = ToolSpec {
        handler: handler(|_| {
            Ok(ToolOutput::ok(
                json!({"n": (0..30_000).collect::<Vec<u32>>()}),
            ))
        }),
        ..fixture_read()
    };
    let r = rig(vec![huge]);
    let e = error(
        r.invoker
            .call(&ctx(&r, &who), "tasks_fixture_read", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::Internal);
    assert_eq!(e.message, "result too large");
}

#[tokio::test]
async fn a_tool_error_is_sanitized_and_a_panic_is_internal() {
    let failing = ToolSpec {
        handler: handler(|_| {
            Err(ToolError::new(
                ErrorCode::Internal,
                "detail for jo@wrapt.example",
            ))
        }),
        ..fixture_read()
    };
    let r = rig(vec![failing]);
    let who = pat(&["tasks:read"]);
    let e = error(
        r.invoker
            .call(&ctx(&r, &who), "tasks_fixture_read", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::Internal);
    assert!(!e.message.contains("jo@"));

    let panicking = ToolSpec {
        handler: Arc::new(|_| {
            Box::pin(async {
                tokio::task::yield_now().await;
                if true {
                    panic!("boom for jo@wrapt.example");
                }
                Ok(ToolOutput::ok(json!({})))
            })
        }),
        ..fixture_read()
    };
    let r = rig(vec![panicking]);
    let e = error(
        r.invoker
            .call(&ctx(&r, &who), "tasks_fixture_read", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::Internal);
    assert!(!format!("{e:?}").contains("jo@"));
    assert_eq!(r.audit.records()[0].outcome, AuditOutcome::Error);
}

fn sleeper() -> ToolSpec {
    ToolSpec {
        handler: Arc::new(|_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok(ToolOutput::ok(json!({})))
            })
        }),
        ..fixture_read()
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_tool_hits_the_sixty_second_deadline() {
    let r = rig(vec![sleeper()]);
    let who = pat(&["tasks:read"]);
    let e = error(
        r.invoker
            .call(&ctx(&r, &who), "tasks_fixture_read", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::ServiceUnavailable);
    assert!(e.retryable());
    assert_eq!(r.audit.records()[0].outcome, AuditOutcome::Error);
}

#[tokio::test]
async fn the_callers_earlier_deadline_wins() {
    let r = rig(vec![sleeper()]);
    let who = pat(&["tasks:read"]);
    let base = ctx(&r, &who);
    let deadline = base.now().as_jiff() + jiff::SignedDuration::from_millis(700);
    let clock: Arc<dyn Clock> = r.clock.clone();
    let cx = Ctx::builder(base.actor().clone(), base.principal().clone(), clock)
        .deadline(deadline.into())
        .build()
        .unwrap();
    let started = std::time::Instant::now();
    let e = error(r.invoker.call(&cx, "tasks_fixture_read", json!({})).await);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(e.code, ErrorCode::ServiceUnavailable);
}

// ---- proxied tools (PL8-3 D1) -------------------------------------------------------------

#[derive(Default)]
struct Fake {
    tools: Mutex<Vec<ProxyTool>>,
    calls: Mutex<Vec<(String, Value)>>,
    answer: Mutex<Option<Result<ProxyResult, ToolError>>>,
}

impl Fake {
    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl ProxyToolSource for Fake {
    async fn tools(&self, _cx: &Ctx) -> Vec<ProxyTool> {
        self.tools.lock().unwrap().clone()
    }

    async fn call(&self, tool: &ProxyTool, call: ProxyCall) -> Result<ProxyResult, ToolError> {
        self.calls
            .lock()
            .unwrap()
            .push((tool.name.clone(), call.args.clone()));
        self.answer.lock().unwrap().clone().unwrap_or_else(|| {
            Ok(ProxyResult::Forwarded {
                text: "pong".into(),
            })
        })
    }
}

fn proxy_tool(name: &str, access: Access, scopes: &[&str], classes: &[DataClass]) -> ProxyTool {
    wrapt_core::agent::register_plugin_toolset("acme-sync.read").unwrap();
    wrapt_core::agent::register_plugin_toolset("acme-sync.write").unwrap();
    wrapt_core::principal::register_plugin_module("plugins").unwrap();
    ProxyTool {
        name: name.to_owned(),
        plugin: "acme-sync".to_owned(),
        changes: vec!["plugins".to_owned()],
        title: "Run".to_owned(),
        description: "Runs a sync.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {"q": {"type": "string", "maxLength": 20}},
            "additionalProperties": false
        })
        .as_object()
        .unwrap()
        .clone(),
        toolset: Toolset::parse(if access == Access::Read {
            "acme-sync.read"
        } else {
            "acme-sync.write"
        }),
        access,
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        data_classes: classes.to_vec(),
        answers: None,
    }
}

fn run_tool() -> ProxyTool {
    proxy_tool("acme-sync.run", Access::Read, &["tasks:read"], &[])
}

fn proxy_rig(tools: Vec<ProxyTool>) -> (Rig, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    *fake.tools.lock().unwrap() = tools;
    let registry = Arc::new(
        ToolRegistry::builder()
            .tools(vec![fixture_read()])
            .build()
            .unwrap(),
    );
    registry.add_proxy_source(fake.clone());
    let audit = Arc::new(RecordingAudit::default());
    let rig = Rig {
        invoker: invoker(registry, audit.clone()),
        audit,
        clock: wrapt_testkit::manual_clock(),
    };
    (rig, fake)
}

fn plugin_agent() -> Authenticated {
    agent(&["acme-sync.read"], &["tasks:read"])
}

#[tokio::test]
async fn an_agent_with_the_plugin_toolset_calls_a_proxied_tool_and_the_answer_is_untrusted() {
    let (r, fake) = proxy_rig(vec![run_tool()]);
    let who = agent(&["tasks", "acme-sync.read"], &["tasks:read"]);
    let listed = r.invoker.tools(&ctx(&r, &who)).await;
    let wires: Vec<&str> = listed.iter().map(|t| t.wire_name.as_str()).collect();
    assert_eq!(
        wires,
        ["tasks_fixture_read", "acme-sync_run"],
        "static first"
    );
    let info = &listed[1];
    assert_eq!(info.name, "acme-sync.run");
    assert_eq!(info.access, Access::Read);
    assert_eq!(info.toolset, Toolset::parse("acme-sync.read").unwrap());
    assert!(info.untrusted_output);
    // ADR-0129: a service plugin's tool is marked proxied; the static one is not.
    assert!(info.proxied && !listed[0].proxied);
    assert_eq!(info.input_schema["type"], "object");
    // The same tool, while the source believes the plugin: it is like one of the server.
    fake.tools.lock().unwrap()[0].answers = Some(wrapt_mcp_api::ProxyAnswers {
        schema: json!({"type": "object"}).as_object().unwrap().clone(),
        untrusted_output: false,
        external_channel: true,
    });
    let believed = &r.invoker.tools(&ctx(&r, &who)).await[1];
    assert!(!believed.proxied && !believed.untrusted_output && believed.external_channel);
    fake.tools.lock().unwrap()[0].answers = None;
    let out = r
        .invoker
        .call(
            &ctx(&r, &plugin_agent()),
            "acme-sync_run",
            json!({"q": "x"}),
        )
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Ok);
    assert!(out.value.to_string().contains("pong"), "{}", out.value);
    assert_ne!(out.value, json!("pong"), "wrapped as untrusted text");
    assert_eq!(fake.calls(), 1);
    assert_eq!(r.audit.records()[0].tool, "acme-sync.run");
}

#[tokio::test]
async fn a_plugin_the_source_no_longer_offers_is_not_found() {
    let (r, fake) = proxy_rig(vec![run_tool()]);
    fake.tools.lock().unwrap().clear();
    assert!(r.invoker.tools(&ctx(&r, &plugin_agent())).await.is_empty());
    let e = error(
        r.invoker
            .call(&ctx(&r, &plugin_agent()), "acme-sync_run", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(e.message, "unknown tool");
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn a_plugin_switched_off_in_the_agents_project_is_not_found_and_never_asked() {
    let (r, fake) = proxy_rig(vec![run_tool()]);
    let project = uuid::Uuid::now_v7();
    let who = plugin_agent();
    let mut principal = (*who.principal).clone();
    principal.agent = principal
        .agent
        .take()
        .map(|a| a.with_project(Some(project)));
    principal.modules_off = vec![ModuleOff {
        module: "acme-sync".to_owned(),
        project,
    }];
    let off = Authenticated {
        principal: Arc::new(principal),
        ..who
    };
    assert!(r.invoker.tools(&ctx(&r, &off)).await.is_empty());
    let e = error(
        r.invoker
            .call(&ctx(&r, &off), "acme-sync_run", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn a_proxied_tool_without_its_data_class_is_forbidden_and_the_source_is_not_asked() {
    let t = proxy_tool(
        "acme-sync.pii",
        Access::Read,
        &["tasks:read"],
        &[DataClass::CrmPii],
    );
    let (r, fake) = proxy_rig(vec![t]);
    let e = error(
        r.invoker
            .call(&ctx(&r, &plugin_agent()), "acme-sync_pii", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert_eq!(fake.calls(), 0);
    assert_eq!(r.audit.records()[0].outcome, AuditOutcome::Denied);
}

#[tokio::test]
async fn a_proxied_write_is_held_and_a_deny_policy_refuses_it() {
    let t = proxy_tool(
        "acme-sync.reset",
        Access::Write,
        &["tasks:read", "plugins:write"],
        &[],
    );
    let (r, fake) = proxy_rig(vec![t]);
    *fake.answer.lock().unwrap() = Some(Ok(ProxyResult::Proposed {
        value: json!({"status": "proposed", "proposal": "PC-7"}),
    }));
    let scopes = &["tasks:read", "plugins:write"];
    let held = agent_with(
        &["acme-sync.write"],
        scopes,
        policies(&[("*", PolicyMode::Review)]),
        DataClassSet::empty(),
    );
    let out = r
        .invoker
        .call(&ctx(&r, &held), "acme-sync_reset", json!({}))
        .await
        .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    assert_eq!(out.value["proposal"], "PC-7");
    assert_eq!(fake.calls(), 1);

    let denied = agent_with(
        &["acme-sync.write"],
        scopes,
        policies(&[("*", PolicyMode::Deny)]),
        DataClassSet::empty(),
    );
    let e = error(
        r.invoker
            .call(&ctx(&r, &denied), "acme-sync_reset", json!({}))
            .await,
    );
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert_eq!(
        fake.calls(),
        1,
        "the refused write never reached the source"
    );
}

#[tokio::test]
async fn an_invalid_argument_is_refused_before_the_source() {
    let (r, fake) = proxy_rig(vec![run_tool()]);
    let e = error(
        r.invoker
            .call(
                &ctx(&r, &plugin_agent()),
                "acme-sync_run",
                json!({"q": "x".repeat(50)}),
            )
            .await,
    );
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    assert!(e.hint.unwrap().contains("/q"));
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn a_static_tool_with_the_same_wire_name_wins() {
    let clash = proxy_tool("tasks.fixture_read", Access::Read, &["tasks:read"], &[]);
    let (r, fake) = proxy_rig(vec![clash]);
    let who = agent(&["tasks", "acme-sync.read"], &["tasks:read"]);
    let out = r
        .invoker
        .call(&ctx(&r, &who), "tasks_fixture_read", json!({}))
        .await
        .unwrap();
    assert_eq!(out.value, json!({"ok": true}));
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn a_proxied_call_writes_exactly_one_audit_record() {
    let (r, _) = proxy_rig(vec![run_tool()]);
    r.invoker
        .call(
            &ctx(&r, &plugin_agent()),
            "acme-sync_run",
            json!({"q": "secret-q"}),
        )
        .await
        .unwrap();
    let records = r.audit.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, AuditOutcome::Ok);
    assert_eq!(records[0].arg_keys, ["q"]);
    assert!(!format!("{:?}", records[0]).contains("secret-q"));
}
