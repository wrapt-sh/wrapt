//! AG6d D7: the exact tool list on an agent grant narrows `tools/list`, `tools/call` and the
//! in-process invoker alike. A grant without a list is unchanged.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::tools::*;
use support::*;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::auth::{Authenticated, Listener};
use wrapt_core::id::GrantId;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp::{ToolRegistry, invoker};
use wrapt_mcp_api::{ToolSpec, Toolset};

fn tools() -> Vec<ToolSpec> {
    vec![
        fixture_read(),  // tasks.fixture_read, Tasks, read
        fixture_write(), // tasks.fixture_write, TasksWrite, write
        ToolSpec {
            title: "Tasks create",
            ..write("tasks.create", Toolset::TasksWrite, &["tasks:write"])
        },
        ToolSpec {
            title: "Report run",
            ..write("loops.report_run", Toolset::LoopsWrite, &["loops:write"])
        },
        ToolSpec {
            title: "Loops list",
            ..read("loops.fixture_list", Toolset::Loops, &["loops:read"])
        },
        comments_list(),
        ToolSpec {
            title: "Core read",
            ..read("wrapt.fixture_core", Toolset::Core, &[])
        },
    ]
}

const TOOLSETS: &[&str] = &[
    "core",
    "tasks",
    "tasks-write",
    "loops",
    "loops-write",
    "comments",
];
const SCOPES: &[&str] = &[
    "tasks:read",
    "tasks:write",
    "loops:read",
    "loops:write",
    "comments:read",
];

fn names(listed: &serde_json::Value) -> Vec<String> {
    let mut v: Vec<String> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    v.sort();
    v
}

fn gateway_for(who: &Authenticated) -> Gateway {
    gateway_with(
        tools(),
        Listener::Sandbox,
        authenticator(who.clone(), who.clone()),
        |_| {},
    )
}

fn expected_with_list() -> Vec<String> {
    let mut v: Vec<String> = vec![
        // every core tool, then tasks read tools, then the one named tool
        "wrapt_fixture_core",
        "loops_report_run",
        "tasks_fixture_read",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    v.sort();
    v
}

#[tokio::test]
async fn a_tool_list_shows_core_the_read_tools_of_a_toolset_and_the_named_tool_only() {
    let who = agent_with_tools(
        TOOLSETS,
        SCOPES,
        &["toolset:core", "toolset:tasks", "tool:loops.report_run"],
    );
    let gw = gateway_for(&who);
    let listed = names(&list_tools(&gw.server.app, AGENT_TOKEN).await);
    for must in expected_with_list() {
        assert!(listed.contains(&must), "{must} missing from {listed:?}");
    }
    for hidden in [
        "tasks_create",
        "tasks_fixture_write",
        "loops_fixture_list",
        "comments_list",
    ] {
        assert!(!listed.contains(&hidden.to_owned()), "{hidden} listed");
    }
    // Nothing beyond the core tool, the tasks read tool and the named tool.
    for n in &listed {
        let ok = n == "wrapt_fixture_core" || n == "loops_report_run" || n == "tasks_fixture_read";
        assert!(ok, "unexpected {n}");
    }
}

#[tokio::test]
async fn a_write_tool_outside_the_list_is_not_callable_and_a_tool_entry_admits_exactly_it() {
    let hidden_who = agent_with_tools(
        TOOLSETS,
        SCOPES,
        &["toolset:core", "toolset:tasks", "tool:loops.report_run"],
    );
    let gw = gateway_for(&hidden_who);
    let args = json!({"idempotency_key": "k1", "title": "Fictional"});
    let (_, unknown) = call_tool(&gw.server.app, AGENT_TOKEN, "tasks_nosuch", json!({})).await;
    for tool in ["tasks_create", "tasks_fixture_write"] {
        let (status, body) = call_tool(&gw.server.app, AGENT_TOKEN, tool, args.clone()).await;
        assert_eq!(status, 200);
        assert_eq!(
            body, unknown,
            "{tool}: no oracle between hidden and unknown"
        );
    }
    // The named tool is callable.
    let (_, body) = call_tool(
        &gw.server.app,
        AGENT_TOKEN,
        "loops_report_run",
        args.clone(),
    )
    .await;
    assert!(!is_error(&body), "{body}");

    // `tool:tasks.create` admits that write tool and nothing else of its toolset.
    let one = agent_with_tools(TOOLSETS, SCOPES, &["toolset:core", "tool:tasks.create"]);
    let gw = gateway_for(&one);
    let listed = names(&list_tools(&gw.server.app, AGENT_TOKEN).await);
    assert!(listed.contains(&"tasks_create".to_owned()));
    for other in [
        "tasks_fixture_read",
        "tasks_fixture_write",
        "loops_report_run",
    ] {
        assert!(!listed.contains(&other.to_owned()), "{other} listed");
    }
    let (_, body) = call_tool(&gw.server.app, AGENT_TOKEN, "tasks_create", args).await;
    assert!(!is_error(&body), "{body}");
}

#[tokio::test]
async fn a_grant_without_a_list_sees_what_its_toolsets_and_scopes_give() {
    let who = agent(TOOLSETS, SCOPES);
    let gw = gateway_for(&who);
    let listed = names(&list_tools(&gw.server.app, AGENT_TOKEN).await);
    for n in [
        "tasks_create",
        "tasks_fixture_read",
        "tasks_fixture_write",
        "loops_report_run",
        "loops_fixture_list",
        "comments_list",
    ] {
        assert!(listed.contains(&n.to_owned()), "{n} missing");
    }
}

#[tokio::test]
async fn the_in_process_invoker_applies_the_same_rule() {
    let registry = Arc::new(ToolRegistry::builder().tools(tools()).build().unwrap());
    let audit = Arc::new(RecordingAudit::default());
    let inv = invoker(registry, audit);
    let clock: Arc<dyn Clock> = wrapt_testkit::manual_clock();
    let ctx = |who: &Authenticated| {
        let principal = (*who.principal).clone();
        Ctx::builder(
            Actor::Agent {
                user_id: principal.user_id,
                agent: AgentInfo {
                    kind: AgentKind::LoopRun,
                    reference: "TH-1".parse().unwrap(),
                    grant_id: GrantId::new(),
                    provider: "loops".to_owned(),
                },
            },
            principal,
            clock.clone(),
        )
        .build()
        .unwrap()
    };
    let who = agent_with_tools(
        TOOLSETS,
        SCOPES,
        &["toolset:core", "toolset:tasks", "tool:loops.report_run"],
    );
    let cx = ctx(&who);
    let listed: Vec<String> = inv
        .tools(&cx)
        .await
        .into_iter()
        .map(|t| t.wire_name)
        .collect();
    assert!(listed.contains(&"tasks_fixture_read".to_owned()));
    assert!(listed.contains(&"loops_report_run".to_owned()));
    for hidden in ["tasks_create", "tasks_fixture_write", "comments_list"] {
        assert!(!listed.contains(&hidden.to_owned()), "{hidden} listed");
    }
    let args = json!({"idempotency_key": "k1", "title": "Fictional"});
    let e = inv
        .call(&cx, "tasks_create", args.clone())
        .await
        .expect_err("hidden");
    assert_eq!(e.code, ErrorCode::NotFound);
    inv.call(&cx, "loops_report_run", args.clone())
        .await
        .expect("admitted");

    let free = agent(TOOLSETS, SCOPES);
    inv.call(&ctx(&free), "tasks_create", args)
        .await
        .expect("no list, unchanged");
}
