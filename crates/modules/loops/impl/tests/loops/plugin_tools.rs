//! Plugin tools in loop definitions (PL8-4): the save checks, the frozen list and the grant, the
//! runtime check and what a run of such a loop records.

use serde_json::json;
use wrapt_ai_api::AgentStop;
use wrapt_core::principal::DataClass;
use wrapt_core::{Clock, FieldError};
use wrapt_loops_api::{
    CreateLoop, LoopClass, LoopDefinition, LoopsError, PluginToolAccess, ReadsDecl, SaveDraft,
};
use wrapt_mcp_api::{Access, Outcome, ToolOutput};

use super::support::agent::{Act, outcome};
use super::support::runs::{col, outputs, run_and_drain, run_now, status};
use super::support::{Fx, member, with_class};

const READ: PluginToolAccess = PluginToolAccess::Read;
const WRITE: PluginToolAccess = PluginToolAccess::Write;
/// What a plugin write tool needs of its caller besides what the plugin was approved for.
const PUSH_SCOPES: &[&str] = &["plugins:write", "review:write"];

fn reading(tool: &str) -> LoopDefinition {
    LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Look things up.".to_owned(),
        reads: ReadsDecl {
            plugin_tools: vec![format!("acme-sync.{tool}")],
            ..ReadsDecl::default()
        },
        ..LoopDefinition::default()
    }
}

fn writing(writes: &[&str]) -> LoopDefinition {
    LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Push things.".to_owned(),
        writes: writes.iter().map(|w| (*w).to_owned()).collect(),
        ..LoopDefinition::default()
    }
}

fn problems(error: LoopsError) -> Vec<(String, String)> {
    match error {
        LoopsError::InvalidDefinition(fields) => fields
            .into_iter()
            .map(|FieldError { pointer, code, .. }| (pointer, code))
            .collect(),
        other => panic!("{other:?}"),
    }
}

fn problem(pointer: &str, code: &str) -> Vec<(String, String)> {
    vec![(pointer.to_owned(), code.to_owned())]
}

async fn create_with(
    f: &Fx,
    def: LoopDefinition,
    keep: bool,
) -> Result<wrapt_loops_api::LoopDetail, LoopsError> {
    create_as(f, &f.cx(member(1)), def, keep).await
}

async fn create_as(
    f: &Fx,
    cx: &wrapt_core::Ctx,
    def: LoopDefinition,
    keep: bool,
) -> Result<wrapt_loops_api::LoopDetail, LoopsError> {
    f.service
        .create(
            cx,
            CreateLoop {
                project: None,
                name: "Fictional plugin loop".to_owned(),
                task_ref: None,
                definition: def,
                keep_unavailable_plugin_tools: keep,
            },
        )
        .await
}

// ----- save checks -------------------------------------------------------------------------

#[tokio::test]
async fn a_tool_the_catalog_does_not_offer_is_refused_with_its_pointer() {
    let f = Fx::new().await;
    let e = create_with(&f, reading("lookup"), false).await.unwrap_err();
    assert_eq!(
        problems(e),
        problem(
            "/definition/reads/plugin_tools/0",
            "plugin_tool_unavailable"
        )
    );
    let e = create_with(&f, writing(&["acme-sync.push"]), false)
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/writes/0", "plugin_tool_unavailable")
    );
}

#[tokio::test]
async fn a_tool_of_the_other_access_is_refused() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    let e = create_with(&f, reading("push"), false).await.unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_not_read")
    );
    let e = create_with(&f, writing(&["acme-sync.lookup"]), false)
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/writes/0", "plugin_tool_not_write")
    );
    create_with(&f, reading("lookup"), false).await.unwrap();
}

#[tokio::test]
async fn a_write_on_a_company_module_the_loop_does_not_write_is_refused_then_accepted() {
    let f = Fx::new().await;
    f.catalog.offer(
        "push",
        WRITE,
        &["tasks:write", "plugins:write", "review:write"],
        &[],
    );
    let e = create_with(&f, writing(&["acme-sync.push"]), false)
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/writes/0", "plugin_tool_scope")
    );
    let ok = create_with(&f, writing(&["acme-sync.push", "tasks.create"]), false)
        .await
        .unwrap();
    // The frozen list names the tool and the grant gets the plugins scope (`access` digest).
    let access = f
        .service
        .effective_access(&f.cx(member(1)), &ok.loop_.key)
        .await
        .unwrap();
    assert!(
        access
            .allowed_tools
            .contains(&"tool:acme-sync.push".to_owned())
    );
    // A plugin write is held for review whatever the output policy.
    assert_eq!(access.policies["plugins:write"], json!({"mode": "review"}));
}

#[tokio::test]
async fn a_tool_needing_a_class_the_run_would_not_hold_is_refused() {
    let f = Fx::new().await;
    f.catalog
        .offer("lookup", READ, &["crm:read"], &[DataClass::CrmPii]);
    // The caller holds no class.
    let e = create_with(&f, reading("lookup"), false).await.unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_class")
    );
    // A caller who holds it may declare it ...
    let cx = f.cx(with_class(member(1), DataClass::CrmPii));
    create_as(&f, &cx, reading("lookup"), false).await.unwrap();
    // ... but not next to `internet`: a run that reaches the open web holds no restricted data.
    let mut def = reading("lookup");
    def.reads.internet.search = true;
    let e = create_as(&f, &cx, def, false).await.unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_class")
    );
}

#[tokio::test]
async fn save_draft_checks_too() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    let made = create_with(&f, reading("lookup"), false).await.unwrap();
    f.catalog.clear();
    let e = f
        .service
        .save_draft(
            &f.cx(member(1)),
            &made.loop_.key,
            SaveDraft {
                definition: reading("lookup"),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem(
            "/definition/reads/plugin_tools/0",
            "plugin_tool_unavailable"
        )
    );
}

#[tokio::test]
async fn an_imported_reference_is_kept_on_request_listed_and_refused_at_publish() {
    let f = Fx::new().await;
    let made = create_with(&f, reading("lookup"), true).await.unwrap();
    let key = made.loop_.key;
    let draft = made.draft.unwrap();
    // Stored as written, never dropped, and in the frozen list.
    assert_eq!(draft.definition.reads.plugin_tools, ["acme-sync.lookup"]);
    let access = f
        .service
        .effective_access(&f.cx(member(1)), &key)
        .await
        .unwrap();
    assert!(
        access
            .allowed_tools
            .contains(&"tool:acme-sync.lookup".to_owned())
    );
    // Publishing is refused while the plugin is away ...
    let e = f.publish_as(&f.cx(member(1)), &key).await.unwrap_err();
    assert_eq!(
        problems(e),
        problem(
            "/definition/reads/plugin_tools/0",
            "plugin_tool_unavailable"
        )
    );
    // ... and works when it returns: the same loop.
    f.catalog.offer("lookup", READ, &[], &[]);
    f.publish(&key).await;
}

// ----- runs -------------------------------------------------------------------------------

fn call(tool: &'static str) -> Act {
    Act::Call(tool, json!({"q": "x"}))
}

#[tokio::test]
async fn a_run_calls_a_plugin_read_tool() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    f.tools.offer_plugin_tool("acme-sync.lookup", Access::Read);
    let made = create_with(&f, reading("lookup"), false).await.unwrap();
    let key = made.loop_.key;
    f.publish(&key).await;
    f.ai.push(
        vec![call("acme-sync_lookup")],
        Ok(outcome(AgentStop::Completed, "done")),
    );
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(f.tools.count("acme-sync_lookup"), 1);
}

#[tokio::test]
async fn a_plugin_write_is_a_pending_output_with_the_proposal_key() {
    let f = Fx::new().await;
    f.catalog.offer("push", WRITE, PUSH_SCOPES, &[]);
    f.tools.offer_plugin_tool("acme-sync.push", Access::Write);
    f.tools.answer(
        "acme-sync_push",
        Ok(ToolOutput::with_outcome(
            json!({"proposal": "PC-7"}),
            Outcome::Proposed,
        )),
    );
    let mut def = writing(&["acme-sync.push"]);
    def.output.policy = wrapt_loops_api::OutputPolicyMode::Direct;
    let made = create_with(&f, def, false).await.unwrap();
    let key = made.loop_.key;
    f.publish(&key).await;
    f.ai.push(
        vec![call("acme-sync_push")],
        Ok(outcome(AgentStop::Completed, "done")),
    );
    let n = run_and_drain(&f, &key).await;
    let rows = outputs(&f, &key, n).await;
    let write = rows
        .iter()
        .find(|o| o.tool.as_deref() == Some("acme-sync.push"))
        .unwrap();
    assert_eq!(write.state, "pending");
    assert_eq!(write.proposal_ref.as_deref(), Some("PC-7"));
}

#[tokio::test]
async fn a_plugin_that_went_away_fails_the_run_with_the_reason() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    f.tools.offer_plugin_tool("acme-sync.lookup", Access::Read);
    let key = create_with(&f, reading("lookup"), false)
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.catalog.clear();
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "executor_error");
    let message = col(&f, &key, n, "error_message").await;
    assert!(
        message
            .as_str()
            .unwrap()
            .starts_with("plugin_tool_unavailable: acme-sync.lookup"),
        "{message}"
    );
    // The model was never called.
    assert_eq!(f.ai.loop_calls(), 0);
}

#[tokio::test]
async fn a_tool_that_changed_access_fails_the_run() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    let key = create_with(&f, reading("lookup"), false)
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.catalog.clear();
    f.catalog.offer("lookup", WRITE, PUSH_SCOPES, &[]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert!(
        col(&f, &key, n, "error_message")
            .await
            .as_str()
            .unwrap()
            .starts_with("plugin_tool_unavailable: acme-sync.lookup")
    );
}

#[tokio::test]
async fn a_failing_catalog_is_a_store_error_and_the_run_waits_instead_of_failing() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    f.tools.offer_plugin_tool("acme-sync.lookup", Access::Read);
    let key = create_with(&f, reading("lookup"), false)
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.catalog.set_failing(true);
    let run = run_now(&f, &key).await;
    f.drain_now().await;
    let state = status(&f, &key, run.number).await;
    assert_ne!(state, "failed");
    assert!(
        col(&f, &key, run.number, "error_message")
            .await
            .as_str()
            .is_none_or(|m| !m.contains("plugin_tool_unavailable")),
        "a lookup that failed is not an absence"
    );
    // Back up: the same run goes on.
    f.catalog.set_failing(false);
    f.ai.push(
        vec![call("acme-sync_lookup")],
        Ok(outcome(AgentStop::Completed, "done")),
    );
    f.drain().await;
    assert_eq!(status(&f, &key, run.number).await, "succeeded");
}

#[tokio::test]
async fn an_owner_who_lost_the_class_fails_the_run_while_the_invoker_still_lists_the_tool() {
    let f = Fx::new().await;
    f.catalog
        .offer("lookup", READ, &["crm:read"], &[DataClass::CrmPii]);
    f.tools.offer_plugin_tool("acme-sync.lookup", Access::Read);
    f.tools.classify("acme-sync_lookup", &[DataClass::CrmPii]);
    // Saved and published while the owner held the class ...
    let cx = f.cx(with_class(member(1), DataClass::CrmPii));
    let key = create_as(&f, &cx, reading("lookup"), false)
        .await
        .unwrap()
        .loop_
        .key;
    f.publish_as(&cx, &key).await.unwrap();
    // ... the run's owner holds none now (the identity store gives the owner no class).
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    let message = col(&f, &key, n, "error_message").await;
    assert!(
        message
            .as_str()
            .unwrap()
            .starts_with("plugin_tool_class: acme-sync.lookup"),
        "{message}"
    );
    assert_eq!(f.tools.count("acme-sync_lookup"), 0);
}

#[tokio::test]
async fn a_tool_hidden_by_a_module_switched_off_in_the_project_ends_the_agent_step_with_the_reason()
{
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    let alpha = f.pproject("Alpha").await;
    let key = create_in_project(&f, "alpha", reading("lookup")).await;
    f.publish(&key).await;
    // The plugin is switched off in the loop's project: the invoker lists nothing of it.
    f.projects
        .isolate(super::support::user(1), &[alpha], &[("acme-sync", alpha)]);
    f.deps.identity.evict_cached_user(super::support::user(1));
    f.ai.push(vec![], Ok(outcome(AgentStop::Completed, "done")));
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "executor_error");
    assert!(
        col(&f, &key, n, "error_message")
            .await
            .as_str()
            .unwrap()
            .starts_with("plugin_tool_unavailable: acme-sync.lookup")
    );
    assert_eq!(f.ai.loop_calls(), 0);
}

#[tokio::test]
async fn an_empty_tool_list_while_the_catalog_offers_the_tool_waits_instead_of_failing() {
    let f = Fx::new().await;
    // The catalog offers the tool, but the invoker lists nothing (the gateway turns a failed
    // lookup into an empty list): a transient gap, not an absence.
    f.catalog.offer("lookup", READ, &[], &[]);
    let key = create_with(&f, reading("lookup"), false)
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.ai.push(vec![], Ok(outcome(AgentStop::Completed, "done")));
    let run = run_now(&f, &key).await;
    f.drain_now().await;
    assert_ne!(status(&f, &key, run.number).await, "failed");
    assert!(
        col(&f, &key, run.number, "error_message")
            .await
            .as_str()
            .is_none_or(|m| !m.contains("plugin_tool_unavailable")),
        "an empty listing is not an absence"
    );
    assert_eq!(f.ai.loop_calls(), 0);
    // The listing is back: the same run goes on.
    f.tools.offer_plugin_tool("acme-sync.lookup", Access::Read);
    f.ai.push(
        vec![call("acme-sync_lookup")],
        Ok(outcome(AgentStop::Completed, "done")),
    );
    f.drain().await;
    assert_eq!(status(&f, &key, run.number).await, "succeeded");
}

async fn create_in_project(f: &Fx, project: &str, def: LoopDefinition) -> String {
    f.service
        .create(
            &f.cx(member(1)),
            CreateLoop {
                project: Some(project.to_owned()),
                name: "Fictional plugin loop".to_owned(),
                task_ref: None,
                definition: def,
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap()
        .loop_
        .key
}

// ----- whose classes a save and a publish judge ---------------------------------------------

#[tokio::test]
async fn an_admin_saves_and_publishes_against_the_classes_the_owner_holds() {
    let f = Fx::new().await;
    f.catalog.offer("classy", READ, &[], &[DataClass::CrmPii]);
    // The owner (user 1) holds the class in the identity store; the admin (user 9) holds none.
    f.deps
        .identity
        .grant_data_class(
            &f.admin_cx(),
            wrapt_identity::GrantTarget::User(super::support::user(1)),
            DataClass::CrmPii,
            "fictional test grant",
            None,
        )
        .await
        .unwrap();
    let owner = f.cx(with_class(member(1), DataClass::CrmPii));
    f.catalog.offer("plain", READ, &[], &[]);
    let key = create_as(&f, &owner, reading("plain"), false)
        .await
        .unwrap()
        .loop_
        .key;
    let admin = f.admin_cx();
    // The tool needs a class the admin lacks and the owner holds: accepted.
    f.service
        .save_draft(
            &admin,
            &key,
            SaveDraft {
                definition: reading("classy"),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    f.publish_as(&admin, &key).await.unwrap();
}

#[tokio::test]
async fn an_admin_who_holds_a_class_the_owner_lacks_cannot_save_the_tool_that_needs_it() {
    let f = Fx::new().await;
    f.catalog.offer("plain", READ, &[], &[]);
    f.catalog.offer("classy", READ, &[], &[DataClass::CrmPii]);
    let key = create_with(&f, reading("plain"), false)
        .await
        .unwrap()
        .loop_
        .key;
    // The admin holds the class; the owner (user 1) does not.
    let admin = f.cx(with_class(
        super::support::fresh(super::support::admin(9), f.clock.now()),
        DataClass::CrmPii,
    ));
    let e = f
        .service
        .save_draft(
            &admin,
            &key,
            SaveDraft {
                definition: reading("classy"),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_class")
    );
}

// ----- modules switched off (PL8-5 T1) ------------------------------------------------------

use super::support::projects::FakeProjects;

/// The owner (user 1) as a session scoped to `project`, with `off` switched off there.
fn scoped_owner(
    project: uuid::Uuid,
    off: &[(&str, uuid::Uuid)],
) -> wrapt_core::principal::Principal {
    FakeProjects::scoped(member(1), &[project], off)
}

#[tokio::test]
async fn create_refuses_a_tool_whose_plugin_is_off_in_the_loops_project() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let cx = f.cx(scoped_owner(alpha, &[("acme-sync", alpha)]));
    let e = f
        .service
        .create(
            &cx,
            CreateLoop {
                project: Some("alpha".to_owned()),
                name: "Fictional plugin loop".to_owned(),
                task_ref: None,
                definition: reading("lookup"),
                keep_unavailable_plugin_tools: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_module_off")
    );
    // The same switch in another project does not matter.
    let cx = f.cx(scoped_owner(alpha, &[("acme-sync", beta)]));
    f.service
        .create(
            &cx,
            CreateLoop {
                project: Some("alpha".to_owned()),
                name: "Fictional plugin loop".to_owned(),
                task_ref: None,
                definition: reading("lookup"),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_empty_modules_off_changes_nothing() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    f.pproject("Alpha").await;
    create_in_project(&f, "alpha", reading("lookup")).await;
}

#[tokio::test]
async fn a_company_module_behind_a_tool_scope_that_is_off_is_refused() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &["notes:read"], &[]);
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(scoped_owner(alpha, &[("notes", alpha)]));
    let e = f
        .service
        .create(
            &cx,
            CreateLoop {
                project: Some("alpha".to_owned()),
                name: "Fictional plugin loop".to_owned(),
                task_ref: None,
                definition: reading("lookup"),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_module_off")
    );
}

#[tokio::test]
async fn save_draft_and_publish_refuse_a_plugin_switched_off_afterwards() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    let alpha = f.pproject("Alpha").await;
    let key = create_in_project(&f, "alpha", reading("lookup")).await;
    let off = f.cx(scoped_owner(alpha, &[("acme-sync", alpha)]));
    let e = f
        .service
        .save_draft(
            &off,
            &key,
            SaveDraft {
                definition: reading("lookup"),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_module_off")
    );
    let e = f.publish_as(&off, &key).await.unwrap_err();
    assert_eq!(
        problems(e),
        problem("/definition/reads/plugin_tools/0", "plugin_tool_module_off")
    );
}

#[tokio::test]
async fn keep_unavailable_still_stores_a_missing_plugin_in_a_project() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(scoped_owner(alpha, &[("other-plugin", alpha)]));
    f.service
        .create(
            &cx,
            CreateLoop {
                project: Some("alpha".to_owned()),
                name: "Fictional plugin loop".to_owned(),
                task_ref: None,
                definition: reading("lookup"),
                keep_unavailable_plugin_tools: true,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_sandbox_loop_with_plugin_tools_creates_and_publishes() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    let def = LoopDefinition {
        class: Some(LoopClass::Sandbox),
        ..reading("lookup")
    };
    let key = create_with(&f, def, false).await.unwrap().loop_.key;
    f.publish(&key).await;
}

#[tokio::test]
async fn a_run_of_a_published_loop_fails_when_its_plugin_is_switched_off_afterwards() {
    let f = Fx::new().await;
    f.catalog.offer("lookup", READ, &[], &[]);
    let alpha = f.pproject("Alpha").await;
    let key = create_in_project(&f, "alpha", reading("lookup")).await;
    f.publish(&key).await;
    f.projects
        .isolate(super::support::user(1), &[alpha], &[("acme-sync", alpha)]);
    f.deps.identity.evict_cached_user(super::support::user(1));
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "executor_error");
    let message = col(&f, &key, n, "error_message").await;
    assert!(
        message
            .as_str()
            .unwrap()
            .starts_with("plugin_tool_unavailable: acme-sync.lookup"),
        "{message}"
    );
    assert_eq!(f.ai.loop_calls(), 0);
}
