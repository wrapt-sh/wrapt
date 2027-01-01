//! The run-aware gate for the plugin tools of a `sandbox` loop (PL8-5 T3, D4 and D5): what the
//! gateway asks of Loops for a proxied tool of a service plugin.
//!
//! The "offered tools contain only declared ones" rule is the gateway's visibility rule over the
//! run's frozen list; it is covered by the app test of task 4, not here.

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_core::principal::{DataClass, ModuleOff, Principal, ProjectSet};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_loops_api::{CreateLoop, LimitsDecl, LoopDefinition, PluginToolAccess, ReadsDecl};
use wrapt_mcp_api::{
    Access, GateDecision, Outcome, RunToolGate, ToolError, ToolInfo, ToolOutput, Toolset,
};

use super::support::runs::{col, counters, number, outputs, run_now, run_test, status};
use super::support::{Fx, member, run_agent};

const RUN: &str = "L-1/run-1";
const READ: PluginToolAccess = PluginToolAccess::Read;
const WRITE: PluginToolAccess = PluginToolAccess::Write;
const PUSH_SCOPES: &[&str] = &["plugins:write", "review:write"];

fn def(limits: LimitsDecl) -> LoopDefinition {
    LoopDefinition {
        instructions: "Look things up and push them.".to_owned(),
        reads: ReadsDecl {
            plugin_tools: vec!["acme-sync.lookup".to_owned()],
            ..ReadsDecl::default()
        },
        writes: vec!["acme-sync.push".to_owned()],
        limits,
        ..LoopDefinition::default()
    }
}

fn info(name: &str, access: Access, classes: &[DataClass]) -> ToolInfo {
    let id = if access == Access::Read {
        "acme-sync.read"
    } else {
        "acme-sync.write"
    };
    wrapt_core::agent::register_plugin_toolset(id).unwrap();
    ToolInfo {
        name: name.to_owned(),
        wire_name: name.replace('.', "_"),
        title: name.to_owned(),
        description: name.to_owned(),
        input_schema: Value::Null,
        access,
        toolset: Toolset::parse(id).unwrap(),
        data_classes: classes.to_vec(),
        untrusted_output: true,
        external_channel: false,
        proxied: true,
    }
}

fn lookup() -> ToolInfo {
    info("acme-sync.lookup", Access::Read, &[])
}

fn push() -> ToolInfo {
    info("acme-sync.push", Access::Write, &[])
}

fn gate(f: &Fx) -> Arc<dyn RunToolGate> {
    wrapt_loops::run_tool_gate(f.deps.clone())
}

/// The VM agent's context for `n`, with `shape` applied to its principal.
fn vm_for(f: &Fx, n: u128, shape: impl FnOnce(&mut Principal)) -> Ctx {
    let (actor, mut principal) = run_agent(n, RUN);
    shape(&mut principal);
    Ctx::builder(actor, principal, f.clock.clone())
        .build()
        .unwrap()
}

fn vm(f: &Fx) -> Ctx {
    vm_for(f, 1, |_| {})
}

/// A published sandbox loop (in the project `Alpha` when `in_project`) whose first run waits.
async fn waiting(f: &Fx, def: LoopDefinition, project: Option<&str>) -> String {
    f.catalog.offer("lookup", READ, &[], &[]);
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    let key = f
        .service
        .create(
            &f.cx(member(1)),
            CreateLoop {
                project: project.map(str::to_owned),
                name: "Fictional plugin loop".to_owned(),
                task_ref: None,
                definition: def,
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.drain_now().await;
    run_now(f, &key).await;
    f.drain_now().await;
    assert_eq!(status(f, &key, 1).await, "running");
    key
}

async fn events(f: &Fx, key: &str, kind: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM loops.run_event e
         JOIN loops.run r ON r.id = e.run_id JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = 1 AND e.kind = $2",
    )
    .bind(number(key))
    .bind(kind)
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn stop_jobs(f: &Fx) -> usize {
    wrapt_testkit::jobs::jobs_of_kind(&f.jobs, f.test.db(), "loops.stop_host")
        .await
        .unwrap()
        .len()
}

async fn check(
    g: &Arc<dyn RunToolGate>,
    cx: &Ctx,
    wire: &str,
    tool: Option<&ToolInfo>,
) -> Result<(), ToolError> {
    g.check_proxied(cx, RUN, wire, tool).await
}

async fn before(
    g: &Arc<dyn RunToolGate>,
    cx: &Ctx,
    tool: &ToolInfo,
    args: &Value,
) -> Result<GateDecision, ToolError> {
    g.before_proxied_call(cx, RUN, tool, args).await
}

fn proposed(n: u32) -> Result<ToolOutput, ToolError> {
    Ok(ToolOutput::with_outcome(
        json!({"proposal": format!("PC-{n}")}),
        Outcome::Proposed,
    ))
}

async fn failed_with(f: &Fx, key: &str, class: &str, prefix: &str) {
    f.drain_now().await;
    assert_eq!(status(f, key, 1).await, "failed");
    assert_eq!(col(f, key, 1, "error_class").await, class);
    let message = col(f, key, 1, "error_message").await;
    assert!(message.as_str().unwrap().starts_with(prefix), "{message}");
    assert_eq!(stop_jobs(f).await, 1);
}

// ----- declared or not ------------------------------------------------------------------------

#[tokio::test]
async fn an_undeclared_plugin_tool_is_refused_and_a_declared_one_passes() {
    let f = Fx::new().await;
    waiting(&f, def(LimitsDecl::default()), None).await;
    let g = gate(&f);
    let cx = vm(&f);
    let other = info("acme-sync.other", Access::Read, &[]);
    let refused = check(&g, &cx, "acme-sync_other", Some(&other))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert!(refused.message.contains("not declared"), "{refused}");
    // A name nothing offers is the gateway's `unknown tool`, not the gate's refusal.
    check(&g, &cx, "acme-sync_other", None).await.unwrap();
    check(&g, &cx, "acme-sync_lookup", Some(&lookup()))
        .await
        .unwrap();
    check(&g, &cx, "acme-sync_push", Some(&push()))
        .await
        .unwrap();
    // The run goes on: nothing declared was refused.
    f.drain_now().await;
    assert_eq!(status(&f, "L-1", 1).await, "running");
}

#[tokio::test]
async fn a_call_for_a_run_that_is_not_running_is_refused() {
    let f = Fx::new().await;
    let g = gate(&f);
    let refused = check(&g, &vm(&f), "acme-sync_lookup", Some(&lookup()))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
}

// ----- the bookkeeping ----------------------------------------------------------------------------

#[tokio::test]
async fn a_declared_read_is_logged_and_counted() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    let g = gate(&f);
    let cx = vm(&f);
    let args = json!({"q": "x"});
    assert_eq!(
        before(&g, &cx, &lookup(), &args).await.unwrap(),
        GateDecision::Dispatch
    );
    g.after_proxied_call(
        &cx,
        RUN,
        &lookup(),
        &args,
        &Ok(ToolOutput::ok(json!({"n": 1}))),
    )
    .await;
    assert_eq!(events(&f, &key, "tool.call").await, 1);
    assert_eq!(events(&f, &key, "tool.result").await, 1);
    assert_eq!(counters(&f, &key, 1).await, (0, 0, 0, 1));
    assert!(outputs(&f, &key, 1).await.is_empty());
}

#[tokio::test]
async fn a_declared_write_is_a_pending_output_with_the_proposal_key() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    let g = gate(&f);
    let cx = vm(&f);
    let args = json!({"title": "Fictional record"});
    assert_eq!(
        before(&g, &cx, &push(), &args).await.unwrap(),
        GateDecision::Dispatch
    );
    g.after_proxied_call(&cx, RUN, &push(), &args, &proposed(7))
        .await;
    let rows = outputs(&f, &key, 1).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "pending");
    assert_eq!(rows[0].tool.as_deref(), Some("acme-sync.push"));
    assert_eq!(rows[0].proposal_ref.as_deref(), Some("PC-7"));
    // A write counts as a write and as a proposal.
    assert_eq!(counters(&f, &key, 1).await, (1, 1, 0, 1));
}

#[tokio::test]
async fn a_test_run_write_is_a_test_output_and_not_dispatched() {
    let f = Fx::new().await;
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    f.catalog.offer("lookup", READ, &[], &[]);
    let key = f
        .create("Fictional plugin loop", def(LimitsDecl::default()))
        .await;
    let key = key.loop_.key;
    f.publish(&key).await;
    run_test(&f, &key).await;
    f.drain_now().await;
    let g = gate(&f);
    let decision = before(&g, &vm(&f), &push(), &json!({"title": "x"}))
        .await
        .unwrap();
    assert!(matches!(decision, GateDecision::Answer(_)), "{decision:?}");
    let rows = outputs(&f, &key, 1).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "test");
    assert_eq!(rows[0].tool.as_deref(), Some("acme-sync.push"));
    // A read in a test run dispatches.
    assert_eq!(
        before(&g, &vm(&f), &lookup(), &json!({})).await.unwrap(),
        GateDecision::Dispatch
    );
}

#[tokio::test]
async fn a_repeated_plugin_write_answers_already_done_and_is_not_charged_twice() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    let g = gate(&f);
    let cx = vm(&f);
    let args = json!({"title": "Fictional record"});
    before(&g, &cx, &push(), &args).await.unwrap();
    g.after_proxied_call(&cx, RUN, &push(), &args, &proposed(7))
        .await;
    let again = before(&g, &cx, &push(), &args).await.unwrap();
    let GateDecision::Answer(answer) = again else {
        panic!("a repeated effect must not be dispatched");
    };
    assert_eq!(answer["already_done"], true);
    assert_eq!(answer["state"], "pending");
    assert_eq!(answer["proposal_ref"], "PC-7");
    let (writes, proposals, _, _) = counters(&f, &key, 1).await;
    assert_eq!((writes, proposals), (1, 1));
    assert_eq!(outputs(&f, &key, 1).await.len(), 1);
}

// ----- limits ---------------------------------------------------------------------------------------

fn one_proposal() -> LoopDefinition {
    def(LimitsDecl {
        proposals: Some(1),
        ..LimitsDecl::default()
    })
}

#[tokio::test]
async fn the_second_plugin_write_under_one_proposal_ends_the_run() {
    let f = Fx::new().await;
    let key = waiting(&f, one_proposal(), None).await;
    let g = gate(&f);
    let cx = vm(&f);
    let first = json!({"title": "one"});
    before(&g, &cx, &push(), &first).await.unwrap();
    g.after_proxied_call(&cx, RUN, &push(), &first, &proposed(1))
        .await;
    // A replay is not charged: the same call goes through again.
    assert!(matches!(
        before(&g, &cx, &push(), &first).await.unwrap(),
        GateDecision::Answer(_)
    ));
    let refused = before(&g, &cx, &push(), &json!({"title": "two"}))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert!(refused.message.contains("1 proposals"), "{refused}");
    assert_eq!(counters(&f, &key, 1).await.1, 1);
    failed_with(&f, &key, "limit_exceeded", "The run reached its limit").await;
}

#[tokio::test]
async fn a_static_proposal_and_a_plugin_write_share_the_counter() {
    use std::sync::Arc as A;
    use wrapt_core::principal::{PolicyKey, PolicyMode, WritePolicies};
    use wrapt_mcp_api::ToolSpec;
    let f = Fx::new().await;
    let key = waiting(&f, one_proposal(), None).await;
    let g = gate(&f);
    let review = vm_for(&f, 1, |p| {
        p.agent.as_mut().unwrap().policies =
            WritePolicies::new().with(PolicyKey::Any, PolicyMode::Review);
    });
    let schema = || schemars::json_schema!({"type": "object"});
    let notes = ToolSpec {
        name: "notes.update",
        title: "notes.update",
        description: "notes.update",
        toolset: Toolset::NotesWrite,
        access: Access::Write,
        scopes: &[],
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input: schema,
        output: schema,
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: A::new(|_| Box::pin(async { Ok(ToolOutput::ok(json!({}))) })),
    };
    g.before_call(&review, RUN, &notes, &json!({"id": "N-1"}))
        .await
        .unwrap();
    let refused = before(&g, &vm(&f), &push(), &json!({"title": "x"}))
        .await
        .unwrap_err();
    assert!(refused.message.contains("1 proposals"), "{refused}");
    failed_with(&f, &key, "limit_exceeded", "The run reached its limit").await;
}

/// Tasks that is a program of its own: the limits are those of the built-in Tasks.
#[tokio::test]
async fn a_tool_of_our_own_plugin_is_like_one_of_the_server() {
    let f = Fx::new().await;
    let limits = LimitsDecl {
        task_creates: Some(1),
        ..LimitsDecl::default()
    };
    let key = waiting(&f, def(limits), None).await;
    let g = gate(&f);
    let cx = vm(&f);
    let mut create = info("tasks.create", Access::Write, &[]);
    // Somebody else's plugin with this tool: the loop had to name it.
    let refused = check(&g, &cx, "tasks_create", Some(&create)).await;
    assert_eq!(refused.unwrap_err().code, ErrorCode::Forbidden);

    create.proxied = false;
    create.toolset = Toolset::TasksWrite;
    check(&g, &cx, "tasks_create", Some(&create)).await.unwrap();
    let decided = before(&g, &cx, &create, &json!({"title": "one"})).await;
    assert!(matches!(decided, Ok(GateDecision::Dispatch)), "{decided:?}");
    // It is a task and no proposal.
    assert_eq!(counters(&f, &key, 1).await.1, 0);
    let refused = before(&g, &cx, &create, &json!({"title": "two"}))
        .await
        .unwrap_err();
    assert!(refused.message.contains("limit"), "{refused}");
    failed_with(&f, &key, "limit_exceeded", "The run reached its limit").await;
}

// ----- what the run declared is still there --------------------------------------------------------

#[tokio::test]
async fn a_plugin_removed_mid_run_ends_the_run_and_refuses_the_call() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    f.catalog.clear();
    let refused = check(&gate(&f), &vm(&f), "acme-sync_lookup", None)
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert!(
        refused
            .message
            .starts_with("plugin_tool_unavailable: acme-sync.lookup"),
        "{refused}"
    );
    failed_with(
        &f,
        &key,
        "executor_error",
        "plugin_tool_unavailable: acme-sync.lookup",
    )
    .await;
}

#[tokio::test]
async fn a_tool_that_changed_access_ends_the_run() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    f.catalog.clear();
    f.catalog.offer("lookup", WRITE, PUSH_SCOPES, &[]);
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    check(&gate(&f), &vm(&f), "acme-sync_lookup", Some(&lookup()))
        .await
        .unwrap_err();
    failed_with(
        &f,
        &key,
        "executor_error",
        "plugin_tool_unavailable: acme-sync.lookup",
    )
    .await;
}

#[tokio::test]
async fn a_plugin_switched_off_in_the_loops_project_ends_the_run() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let key = waiting(&f, def(LimitsDecl::default()), Some("alpha")).await;
    let cx = vm_for(&f, 1, |p| {
        p.agent.as_mut().unwrap().project = Some(alpha);
        p.projects = ProjectSet::list([alpha]);
        p.modules_off = vec![ModuleOff {
            module: "acme-sync".to_owned(),
            project: alpha,
        }];
    });
    let refused = check(&gate(&f), &cx, "acme-sync_lookup", Some(&lookup()))
        .await
        .unwrap_err();
    assert!(
        refused
            .message
            .starts_with("plugin_tool_unavailable: acme-sync.lookup"),
        "{refused}"
    );
    failed_with(
        &f,
        &key,
        "executor_error",
        "plugin_tool_unavailable: acme-sync.lookup",
    )
    .await;
}

#[tokio::test]
async fn a_scope_module_switched_off_in_the_loops_project_ends_the_run() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let key = waiting(&f, def(LimitsDecl::default()), Some("alpha")).await;
    // The plugin's approved scopes grew a company module after the publish.
    f.catalog.clear();
    f.catalog.offer("lookup", READ, &["notes:read"], &[]);
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    let cx = vm_for(&f, 1, |p| {
        p.agent.as_mut().unwrap().project = Some(alpha);
        p.projects = ProjectSet::list([alpha]);
        p.modules_off = vec![ModuleOff {
            module: "notes".to_owned(),
            project: alpha,
        }];
    });
    let refused = check(&gate(&f), &cx, "acme-sync_lookup", Some(&lookup()))
        .await
        .unwrap_err();
    assert!(refused.message.contains("notes"), "{refused}");
    failed_with(
        &f,
        &key,
        "executor_error",
        "plugin_tool_unavailable: acme-sync.lookup",
    )
    .await;
}

#[tokio::test]
async fn a_boards_scope_switched_off_in_the_loops_project_ends_the_run() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let key = waiting(&f, def(LimitsDecl::default()), Some("alpha")).await;
    // The plugin's approved scopes grew a company module after the publish.
    f.catalog.clear();
    f.catalog.offer("lookup", READ, &["boards:read"], &[]);
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    let cx = vm_for(&f, 1, |p| {
        p.agent.as_mut().unwrap().project = Some(alpha);
        p.projects = ProjectSet::list([alpha]);
        p.modules_off = vec![ModuleOff {
            module: "boards".to_owned(),
            project: alpha,
        }];
    });
    let refused = check(&gate(&f), &cx, "acme-sync_lookup", Some(&lookup()))
        .await
        .unwrap_err();
    assert!(refused.message.contains("boards"), "{refused}");
    failed_with(
        &f,
        &key,
        "executor_error",
        "plugin_tool_unavailable: acme-sync.lookup",
    )
    .await;
}

#[tokio::test]
async fn a_run_principal_without_the_class_ends_the_run() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    // The plugin's tool now carries a class the run's principal does not hold.
    f.catalog.clear();
    f.catalog
        .offer("lookup", READ, &["crm:read"], &[DataClass::CrmPii]);
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    let crm = info("acme-sync.lookup", Access::Read, &[DataClass::CrmPii]);
    let refused = check(&gate(&f), &vm(&f), "acme-sync_lookup", Some(&crm))
        .await
        .unwrap_err();
    assert!(
        refused
            .message
            .starts_with("plugin_tool_class: acme-sync.lookup"),
        "{refused}"
    );
    failed_with(
        &f,
        &key,
        "executor_error",
        "plugin_tool_class: acme-sync.lookup",
    )
    .await;
}

#[tokio::test]
async fn a_failing_catalog_is_retryable_and_ends_nothing() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    f.catalog.set_failing(true);
    let g = gate(&f);
    for tool in [None, Some(lookup())] {
        let err = check(&g, &vm(&f), "acme-sync_lookup", tool.as_ref())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
    }
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    assert_eq!(stop_jobs(&f).await, 0);
    // A hidden tool that the catalog still offers is a transient gap too.
    f.catalog.set_failing(false);
    let err = check(&g, &vm(&f), "acme-sync_lookup", None)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ServiceUnavailable);
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
}

// ----- who the run acts for -------------------------------------------------------------------------

#[tokio::test]
async fn an_owner_removed_from_the_loops_project_ends_the_run_permission_revoked() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let key = waiting(&f, def(LimitsDecl::default()), Some("alpha")).await;
    let cx = vm_for(&f, 1, |p| {
        p.agent.as_mut().unwrap().project = Some(alpha);
        p.projects = ProjectSet::list([]);
    });
    let refused = check(&gate(&f), &cx, "acme-sync_push", Some(&push()))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    failed_with(&f, &key, "permission_revoked", "").await;
    // Nothing was dispatched or recorded for the call.
    assert_eq!(counters(&f, &key, 1).await, (0, 0, 0, 0));
}

#[tokio::test]
async fn an_owner_who_lost_access_ends_the_run_permission_revoked() {
    let f = Fx::new().await;
    let key = waiting(&f, def(LimitsDecl::default()), None).await;
    // User 3 is a guest in the identity store.
    let cx = vm_for(&f, 3, |_| {});
    let refused = before(&gate(&f), &cx, &push(), &json!({"title": "x"}))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    failed_with(&f, &key, "permission_revoked", "").await;
}
