//! The Loops MCP tools (AG7 §5.7): one call test per tool through the real service, the
//! agent restrictions of `report_run`, idempotent create and run, and the input schemas.

use std::time::Duration;

use serde_json::{Value, json};
use wrapt_core::actor::AgentKind;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_loops::{LateLoops, mcp_tools};
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

use super::support::fixture_body::Act;
use super::support::runs::{col, digest};
use super::support::{Fx, digest_def, member};

fn tools(f: &Fx) -> Vec<ToolSpec> {
    let late = LateLoops::new();
    late.set(f.service.clone());
    mcp_tools(&late)
}

/// Calls `name` the way the gateway does: validate against the input schema, then the handler.
async fn call(f: &Fx, cx: &Ctx, name: &str, args: Value) -> Result<ToolOutput, ToolError> {
    let specs = tools(f);
    let spec = specs.iter().find(|s| s.name == name).expect("a Loops tool");
    let schema = serde_json::to_value((spec.input)()).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let problems: Vec<String> = validator
        .iter_errors(&args)
        .map(|e| format!("{} {e}", e.instance_path()))
        .collect();
    assert!(problems.is_empty(), "{name}: {problems:?}");
    (spec.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
}

fn def() -> Value {
    serde_json::to_value(digest_def()).unwrap()
}

#[test]
fn the_specs_follow_the_toolsets_of_the_prd() {
    let late = LateLoops::new();
    let specs = mcp_tools(&late);
    let names: Vec<(&str, Toolset, Access)> = specs
        .iter()
        .map(|s| (s.name, s.toolset, s.access))
        .collect();
    assert_eq!(
        names,
        [
            ("loops.list", Toolset::Loops, Access::Read),
            ("loops.get", Toolset::Loops, Access::Read),
            ("loops.list_runs", Toolset::Loops, Access::Read),
            ("loops.get_run", Toolset::Loops, Access::Read),
            ("loops.create", Toolset::LoopsWrite, Access::Write),
            ("loops.update", Toolset::LoopsWrite, Access::Write),
            ("loops.run", Toolset::LoopsWrite, Access::Write),
            ("loops.report_run", Toolset::LoopsWrite, Access::Write),
        ]
    );
    for s in &specs {
        assert!(s.description.chars().count() <= 1_000, "{}", s.name);
        assert_eq!(
            s.scopes,
            [if s.access == Access::Read {
                "loops:read"
            } else {
                "loops:write"
            }]
        );
    }
}

#[tokio::test]
async fn a_tool_without_the_service_is_unavailable() {
    let late = LateLoops::new();
    let specs = mcp_tools(&late);
    let f = Fx::new().await;
    let spec = &specs[0];
    let err = (spec.handler)(ToolCall {
        cx: f.cx(member(1)),
        args: json!({}),
    })
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::ServiceUnavailable);
}

#[tokio::test]
async fn list_and_get_read_the_loops_the_caller_can_see() {
    let f = Fx::new().await;
    let one = digest(&f).await;
    let two = digest(&f).await;
    let cx = f.cx(member(1));

    let page = call(&f, &cx, "loops.list", json!({"limit": 1}))
        .await
        .unwrap()
        .value;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["truncated"], false);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let next = call(&f, &cx, "loops.list", json!({"limit": 1, "cursor": cursor}))
        .await
        .unwrap()
        .value;
    let first = page["items"][0]["key"].as_str().unwrap();
    let second = next["items"][0]["key"].as_str().unwrap();
    assert_ne!(first, second);
    assert_eq!(
        [first.to_owned(), second.to_owned()]
            .iter()
            .collect::<std::collections::BTreeSet<_>>(),
        [one.clone(), two.clone()].iter().collect()
    );
    assert!(next.get("next_cursor").is_none());

    let by_status = call(&f, &cx, "loops.list", json!({"status": "paused"}))
        .await
        .unwrap()
        .value;
    assert!(by_status["items"].as_array().unwrap().is_empty());

    let got = call(&f, &cx, "loops.get", json!({"ref": one}))
        .await
        .unwrap()
        .value;
    assert_eq!(got["loop"]["key"], json!(one));
    assert!(got["current"].is_object());

    // A cursor that is not ours is a validation error, a missing loop is not found.
    let err = call(&f, &cx, "loops.list", json!({"cursor": "bm9wZQ"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed);
    let err = call(&f, &cx, "loops.get", json!({"ref": "L-999"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    // A person who cannot read the loop gets the same answer.
    let guest = f.cx(super::support::guest(3));
    let err = call(&f, &guest, "loops.get", json!({"ref": one}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn runs_are_listed_and_read_with_agent_text_marked_untrusted() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let cx = f.cx(member(1));
    let run = call(
        &f,
        &cx,
        "loops.run",
        json!({"idempotency_key": "k-run-1", "ref": key, "mode": "test", "version": "current"}),
    )
    .await
    .unwrap();
    assert_eq!(run.outcome, wrapt_mcp_api::Outcome::Applied);
    let number = run.value["number"].as_i64().unwrap();
    f.drain().await;

    let runs = call(&f, &cx, "loops.list_runs", json!({"ref": key}))
        .await
        .unwrap()
        .value;
    let items = runs["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["number"], json!(number));
    assert_eq!(items[0]["mode"], "test");
    let detail = call(
        &f,
        &cx,
        "loops.get_run",
        json!({"ref": key, "number": number}),
    )
    .await
    .unwrap()
    .value;
    assert_eq!(detail["run"]["number"], json!(number));
    assert!(detail["outputs"].is_array());
    if let Some(summary) = detail["run"]["summary"].as_object() {
        assert_eq!(summary["trust"], "untrusted");
    }
    let err = call(&f, &cx, "loops.get_run", json!({"ref": key, "number": 99}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn create_makes_a_draft_once_per_idempotency_key() {
    let f = Fx::new().await;
    // A thread's agent may create drafts (FR-06).
    let agent = f.agent_cx(1, AgentKind::Thread);
    let args =
        json!({"idempotency_key": "k-create-1", "name": "Fictional digest", "definition": def()});
    let first = call(&f, &agent, "loops.create", args.clone())
        .await
        .unwrap();
    assert_eq!(first.outcome, wrapt_mcp_api::Outcome::Applied);
    assert_eq!(first.value["loop"]["status"], "draft");
    assert!(first.value["draft"].is_object());
    let key = first.value["loop"]["key"].as_str().unwrap().to_owned();

    // The same request again returns the same loop and makes no second one.
    let again = call(&f, &agent, "loops.create", args).await.unwrap();
    assert_eq!(again.value["loop"]["key"], json!(key));
    let all = call(&f, &f.cx(member(1)), "loops.list", json!({}))
        .await
        .unwrap()
        .value;
    assert_eq!(all["items"].as_array().unwrap().len(), 1);

    // Another request under the key is refused; another key makes another loop.
    let reused =
        json!({"idempotency_key": "k-create-1", "name": "Another name", "definition": def()});
    let err = call(&f, &agent, "loops.create", reused).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(err.message.contains("idempotency_key_reused"));
    let other =
        json!({"idempotency_key": "k-create-2", "name": "Fictional digest", "definition": def()});
    let second = call(&f, &agent, "loops.create", other).await.unwrap();
    assert_ne!(second.value["loop"]["key"], json!(key));

    // A run agent cannot create loops.
    let run_agent = f.run_agent_cx(1, "L-1/run-1");
    let err = call(
        &f,
        &run_agent,
        "loops.create",
        json!({"idempotency_key": "k-create-3", "name": "Nope", "definition": def()}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
}

#[tokio::test]
async fn an_invalid_definition_lists_the_failing_paths() {
    let f = Fx::new().await;
    let cx = f.cx(member(1));
    let bad = json!({"class": "workflow", "template": "no_such_template"});
    let err = call(
        &f,
        &cx,
        "loops.create",
        json!({"idempotency_key": "k-bad", "name": "Bad", "definition": bad}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed);
    assert!(err.hint.unwrap().contains("/definition"));
}

#[tokio::test]
async fn update_saves_the_draft_and_a_stale_version_is_a_conflict() {
    let f = Fx::new().await;
    let created = f.create("Fictional digest", digest_def()).await;
    let key = created.loop_.key.clone();
    let version = created.loop_.version;
    let cx = f.cx(member(1));
    let mut changed = digest_def();
    changed.instructions = "Changed instructions".to_owned();
    let saved = call(
        &f,
        &cx,
        "loops.update",
        json!({
            "idempotency_key": "k-upd-1", "ref": key,
            "expected_version": i64::from(version),
            "definition": serde_json::to_value(&changed).unwrap()
        }),
    )
    .await
    .unwrap();
    assert_eq!(saved.value["state"], "draft");
    assert_eq!(
        saved.value["definition"]["instructions"],
        "Changed instructions"
    );

    // The same version again is stale now.
    let err = call(
        &f,
        &cx,
        "loops.update",
        json!({
            "idempotency_key": "k-upd-2", "ref": key,
            "expected_version": i64::from(version),
            "definition": serde_json::to_value(&changed).unwrap()
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::VersionConflict);
    assert!(err.hint.unwrap().contains("current version"));
}

#[tokio::test]
async fn run_defaults_to_a_test_of_the_draft_and_is_idempotent() {
    let f = Fx::new().await;
    let key = f.create("Fictional digest", digest_def()).await.loop_.key;
    let cx = f.cx(member(1));
    let args = json!({"idempotency_key": "k-run-a", "ref": key});
    let first = call(&f, &cx, "loops.run", args.clone())
        .await
        .unwrap()
        .value;
    assert_eq!(first["mode"], "test");
    let again = call(&f, &cx, "loops.run", args).await.unwrap().value;
    assert_eq!(again["number"], first["number"], "a replay is the same run");
    let other = call(
        &f,
        &cx,
        "loops.run",
        json!({"idempotency_key": "k-run-b", "ref": key}),
    )
    .await
    .unwrap()
    .value;
    assert_ne!(other["number"], first["number"]);

    // A normal run of a loop that is not active is refused; so is one by a non-owner.
    let err = call(
        &f,
        &cx,
        "loops.run",
        json!({"idempotency_key": "k-run-c", "ref": key, "mode": "normal"}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    f.publish(&key).await;
    let stranger = f.cx(member(2));
    let err = call(
        &f,
        &stranger,
        "loops.run",
        json!({"idempotency_key": "k-run-d", "ref": key, "mode": "normal"}),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err.code, ErrorCode::Forbidden | ErrorCode::NotFound),
        "{err:?}"
    );
}

#[tokio::test]
async fn report_run_is_for_the_agent_of_that_run_only() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Sleep(Duration::from_secs(300))]);
    let run = super::support::runs::run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(col(&f, &key, run.number, "status").await, "running");
    let run_ref = format!("{key}/run-{}", run.number);
    let args = |extra: Value| {
        let mut base = json!({"idempotency_key": "k-rep-1", "summary": "Fictional summary", "result": {"items": 2}});
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        base
    };

    // Another run's agent and a thread's agent are refused.
    let other = f.run_agent_cx(1, "L-1/run-2");
    let err = call(
        &f,
        &other,
        "loops.report_run",
        args(json!({"run_ref": run_ref})),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    let thread = f.agent_cx(1, AgentKind::Thread);
    let err = call(
        &f,
        &thread,
        "loops.report_run",
        args(json!({"run_ref": run_ref})),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    let err = call(&f, &thread, "loops.report_run", args(json!({})))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);

    // The run's own agent reports; the run defaults to its own.
    let own = f.run_agent_cx(1, &run_ref);
    let done = call(&f, &own, "loops.report_run", args(json!({})))
        .await
        .unwrap();
    assert_eq!(done.value["run_ref"], json!(run_ref));
    assert_eq!(
        col(&f, &key, run.number, "summary").await,
        "Fictional summary"
    );
}
