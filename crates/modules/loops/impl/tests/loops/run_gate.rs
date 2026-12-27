//! The run-aware tool gate for `sandbox` runs (AG6d D13): the limits, the run log and outputs,
//! test-run capture and the access re-check that the MCP gateway applies to a VM agent's calls.

use std::sync::Arc;

use futures_util::FutureExt;
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::principal::{DataClass, PolicyKey, PolicyMode, WritePolicies};
use wrapt_core::{Clock, Ctx, ErrorCode};
use wrapt_identity::GrantTarget;
use wrapt_loops_api::{LimitsDecl, LoopDefinition, ReportRun};
use wrapt_mcp_api::{
    Access, GateDecision, Outcome, RunToolGate, ToolError, ToolOutput, ToolSpec, Toolset,
};

use super::support::runs::{col, counters, number, outputs, published, run_now, run_test, status};
use super::support::{Fx, member, run_agent, sandbox_def, user};

const RUN: &str = "L-1/run-1";

fn schema() -> schemars::Schema {
    schemars::json_schema!({"type": "object"})
}

fn spec(name: &'static str, toolset: Toolset, access: Access) -> ToolSpec {
    ToolSpec {
        name,
        title: name,
        description: name,
        toolset,
        access,
        scopes: &[],
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input: schema,
        output: schema,
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(|_| async { Ok(ToolOutput::ok(json!({}))) }.boxed()),
    }
}

fn read() -> ToolSpec {
    spec("tasks.search", Toolset::Tasks, Access::Read)
}

fn tasks_create() -> ToolSpec {
    spec("tasks.create", Toolset::TasksWrite, Access::Write)
}

fn notes_update() -> ToolSpec {
    spec("notes.update", Toolset::NotesWrite, Access::Write)
}

/// The VM agent's context, with `mode` as its write policy for every scope.
fn vm(f: &Fx, mode: PolicyMode) -> Ctx {
    let (actor, mut principal) = run_agent(1, RUN);
    principal.agent.as_mut().unwrap().policies = WritePolicies::new().with(PolicyKey::Any, mode);
    Ctx::builder(actor, principal, f.clock.clone())
        .build()
        .unwrap()
}

fn gate(f: &Fx) -> Arc<dyn RunToolGate> {
    wrapt_loops::run_tool_gate(f.deps.clone())
}

async fn stop_jobs(f: &Fx) -> usize {
    wrapt_testkit::jobs::jobs_of_kind(&f.jobs, f.test.db(), "loops.stop_host")
        .await
        .unwrap()
        .len()
}

/// A published sandbox loop whose first run is started and waits for the host.
async fn waiting_with(f: &Fx, def: LoopDefinition) -> String {
    let key = published(f, def).await;
    run_now(f, &key).await;
    f.drain_now().await;
    assert_eq!(status(f, &key, 1).await, "running");
    key
}

async fn waiting(f: &Fx) -> String {
    waiting_with(f, sandbox_def("Triage the errors.")).await
}

fn with_limits(limits: LimitsDecl) -> LoopDefinition {
    LoopDefinition {
        limits,
        ..sandbox_def("Triage the errors.")
    }
}

async fn run_events(f: &Fx, key: &str, kind: &str) -> Vec<Value> {
    sqlx::query(
        "SELECT e.payload FROM loops.run_event e
         JOIN loops.run r ON r.id = e.run_id JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = 1 AND e.kind = $2 ORDER BY e.seq",
    )
    .bind(number(key))
    .bind(kind)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| r.get("payload"))
    .collect()
}

async fn call(
    f: &Fx,
    gate: &Arc<dyn RunToolGate>,
    mode: PolicyMode,
    spec: &ToolSpec,
    args: Value,
) -> Result<GateDecision, ToolError> {
    gate.before_call(&vm(f, mode), RUN, spec, &args).await
}

async fn finish(
    f: &Fx,
    gate: &Arc<dyn RunToolGate>,
    mode: PolicyMode,
    spec: &ToolSpec,
    args: Value,
    result: Result<ToolOutput, ToolError>,
) {
    gate.after_call(&vm(f, mode), RUN, spec, &args, &result)
        .await;
}

#[tokio::test]
async fn the_200th_tool_call_passes_and_the_201st_ends_the_run() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    let g = gate(&f);
    for i in 0..200 {
        let decision = call(&f, &g, PolicyMode::Direct, &read(), json!({"i": i}))
            .await
            .unwrap();
        assert_eq!(decision, GateDecision::Dispatch, "call {i}");
    }
    let refused = call(&f, &g, PolicyMode::Direct, &read(), json!({"i": 200}))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert!(refused.message.contains("200 tool calls"), "{refused}");
    assert_eq!(counters(&f, &key, 1).await.3, 200);
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "failed");
    assert_eq!(col(&f, &key, 1, "error_class").await, "limit_exceeded");
    assert_eq!(stop_jobs(&f).await, 1);
    f.drain_now().await;
    assert_eq!(f.host.stops.lock().unwrap().as_slice(), ["TH-1"]);
    // The run is over: nothing more passes.
    let late = call(&f, &g, PolicyMode::Direct, &read(), json!({"i": 201}))
        .await
        .unwrap_err();
    assert!(late.message.contains("not running"), "{late}");
}

#[tokio::test]
async fn the_21st_tasks_create_ends_the_run() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    let g = gate(&f);
    for i in 0..20 {
        let args = json!({"title": format!("Fictional task {i}")});
        let decision = call(&f, &g, PolicyMode::Direct, &tasks_create(), args)
            .await
            .unwrap();
        assert_eq!(decision, GateDecision::Dispatch, "task {i}");
    }
    let refused = call(
        &f,
        &g,
        PolicyMode::Direct,
        &tasks_create(),
        json!({"title": "One too many"}),
    )
    .await
    .unwrap_err();
    assert!(refused.message.contains("20 task suggestions"), "{refused}");
    let (writes, proposals, tasks, _) = counters(&f, &key, 1).await;
    assert_eq!((writes, proposals, tasks), (20, 0, 20));
    f.drain_now().await;
    assert_eq!(col(&f, &key, 1, "error_class").await, "limit_exceeded");
    assert_eq!(stop_jobs(&f).await, 1);
}

#[tokio::test]
async fn the_201st_proposal_ends_the_run() {
    let f = Fx::new().await;
    let key = waiting_with(
        &f,
        with_limits(LimitsDecl {
            tool_calls: Some(1000),
            ..LimitsDecl::default()
        }),
    )
    .await;
    let g = gate(&f);
    for i in 0..200 {
        let decision = call(&f, &g, PolicyMode::Review, &notes_update(), json!({"i": i}))
            .await
            .unwrap();
        assert_eq!(decision, GateDecision::Dispatch, "proposal {i}");
    }
    let refused = call(
        &f,
        &g,
        PolicyMode::Review,
        &notes_update(),
        json!({"i": 200}),
    )
    .await
    .unwrap_err();
    assert!(refused.message.contains("200 proposals"), "{refused}");
    assert_eq!(counters(&f, &key, 1).await.1, 200);
    f.drain_now().await;
    assert_eq!(col(&f, &key, 1, "error_class").await, "limit_exceeded");
    assert_eq!(stop_jobs(&f).await, 1);
}

#[tokio::test]
async fn a_normal_write_is_logged_recorded_and_a_pending_proposal_needs_review() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    let g = gate(&f);
    let args = json!({"title": "Fix the crash"});
    assert_eq!(
        call(&f, &g, PolicyMode::Direct, &tasks_create(), args.clone())
            .await
            .unwrap(),
        GateDecision::Dispatch
    );
    finish(
        &f,
        &g,
        PolicyMode::Direct,
        &tasks_create(),
        args,
        Ok(ToolOutput::with_outcome(
            json!({"key": "T-5"}),
            Outcome::Applied,
        )),
    )
    .await;
    let proposed_args = json!({"id": "N-3", "body": "New text"});
    call(
        &f,
        &g,
        PolicyMode::Review,
        &notes_update(),
        proposed_args.clone(),
    )
    .await
    .unwrap();
    finish(
        &f,
        &g,
        PolicyMode::Review,
        &notes_update(),
        proposed_args,
        Ok(ToolOutput::with_outcome(
            json!({"proposal": {"key": "PC-14"}}),
            Outcome::Proposed,
        )),
    )
    .await;

    let calls = run_events(&f, &key, "tool.call").await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["tool"], "tasks.create");
    assert_eq!(calls[0]["access"], "write");
    let results = run_events(&f, &key, "tool.result").await;
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["outcome"], "applied");
    assert_eq!(results[0]["value"]["key"], "T-5");
    let outs = outputs(&f, &key, 1).await;
    assert_eq!(outs.len(), 2);
    assert_eq!(outs[0].state, "applied");
    assert_eq!(outs[0].target_ref.as_deref(), Some("T-5"));
    assert_eq!(outs[1].state, "pending");
    assert_eq!(outs[1].proposal_ref.as_deref(), Some("PC-14"));

    // The VM agent ends its run; the pending proposal makes it need review.
    f.service
        .report_run(
            &f.run_agent_cx(1, RUN),
            RUN,
            ReportRun {
                summary: "Done.".to_owned(),
                result: None,
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "needs_review");
}

#[tokio::test]
async fn a_test_run_write_is_recorded_as_a_test_output_and_not_dispatched() {
    let f = Fx::new().await;
    let key = published(&f, sandbox_def("Triage.")).await;
    run_test(&f, &key).await;
    f.drain_now().await;
    let g = gate(&f);
    let args = json!({"title": "Fix the crash"});
    let decision = call(&f, &g, PolicyMode::RecordOnly, &tasks_create(), args)
        .await
        .unwrap();
    assert!(matches!(decision, GateDecision::Answer(_)), "{decision:?}");
    let outs = outputs(&f, &key, 1).await;
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].state, "test");
    assert_eq!(outs[0].tool.as_deref(), Some("tasks.create"));
    // A read in a test run dispatches.
    assert_eq!(
        call(&f, &g, PolicyMode::RecordOnly, &read(), json!({}))
            .await
            .unwrap(),
        GateDecision::Dispatch
    );
    assert_eq!(outputs(&f, &key, 1).await.len(), 1);
}

#[tokio::test]
async fn a_repeated_identity_answers_the_recorded_result() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    let g = gate(&f);
    let args = json!({"title": "Fix the crash"});
    call(&f, &g, PolicyMode::Direct, &tasks_create(), args.clone())
        .await
        .unwrap();
    finish(
        &f,
        &g,
        PolicyMode::Direct,
        &tasks_create(),
        args.clone(),
        Ok(ToolOutput::with_outcome(
            json!({"key": "T-5"}),
            Outcome::Applied,
        )),
    )
    .await;
    let again = call(&f, &g, PolicyMode::Direct, &tasks_create(), args)
        .await
        .unwrap();
    let GateDecision::Answer(answer) = again else {
        panic!("a repeated effect must not be dispatched");
    };
    assert_eq!(answer["already_done"], true);
    assert_eq!(answer["state"], "applied");
    assert_eq!(answer["target_ref"], "T-5");
    assert_eq!(outputs(&f, &key, 1).await.len(), 1);
    // The repeated call is not charged again as a task creation.
    assert_eq!(counters(&f, &key, 1).await.2, 1);
}

/// A run reads every class its owner holds (threads-ux-v2 D9): nothing is declared.
fn revenue_def() -> LoopDefinition {
    sandbox_def("Read revenue.")
}

#[tokio::test]
async fn losing_a_class_mid_run_keeps_the_run_and_identity_narrows_its_reads() {
    let f = Fx::new().await;
    let until = wrapt_core::time::Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(10 * 60))
            .unwrap(),
    );
    f.deps
        .identity
        .grant_data_class(
            &f.admin_cx(),
            GrantTarget::User(user(1)),
            DataClass::Revenue,
            "fictional test grant",
            Some(until),
        )
        .await
        .unwrap();
    let owner = f.cx(super::support::with_class(member(1), DataClass::Revenue));
    let key = f
        .service
        .create(
            &owner,
            wrapt_loops_api::CreateLoop {
                project: None,
                name: "Fictional loop".to_owned(),
                task_ref: None,
                definition: revenue_def(),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap()
        .loop_
        .key;
    f.publish_as(&owner, &key).await.unwrap();
    f.drain().await;
    f.service
        .run(
            &owner,
            &key,
            wrapt_loops_api::RunLoop {
                mode: wrapt_loops_api::RunMode::Normal,
                version: wrapt_loops_api::RunVersion::Current,
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    let g = gate(&f);
    // While the owner holds the class, calls pass.
    assert_eq!(
        call(&f, &g, PolicyMode::Direct, &read(), json!({"i": 1}))
            .await
            .unwrap(),
        GateDecision::Dispatch
    );
    // The class lapses, well before the run's wall clock. A run reads what its owner holds at
    // each request (identity narrows the grant), so the gate neither refuses nor ends the run
    // (threads-ux-v2 D9: `gap()` checks only writes and the owner's status).
    f.clock.advance(jiff::SignedDuration::from_secs(20 * 60));
    assert_eq!(
        call(&f, &g, PolicyMode::Direct, &read(), json!({"i": 2}))
            .await
            .unwrap(),
        GateDecision::Dispatch
    );
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
    assert_ne!(f.loop_col(&key, "status").await, "paused");
}

#[tokio::test]
async fn a_call_for_a_run_that_is_not_running_is_refused() {
    let f = Fx::new().await;
    let key = published(&f, sandbox_def("Triage.")).await;
    let g = gate(&f);
    // No such run yet.
    assert!(
        call(&f, &g, PolicyMode::Direct, &read(), json!({}))
            .await
            .is_err()
    );
    run_now(&f, &key).await;
    f.drain_now().await;
    f.service
        .report_run(
            &f.run_agent_cx(1, RUN),
            RUN,
            ReportRun {
                summary: "Done.".to_owned(),
                result: None,
            },
        )
        .await
        .unwrap();
    // Told to finish but not yet over.
    let refused = call(&f, &g, PolicyMode::Direct, &read(), json!({}))
        .await
        .unwrap_err();
    assert!(refused.message.contains("not running"), "{refused}");
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "succeeded");
    assert!(
        call(&f, &g, PolicyMode::Direct, &read(), json!({}))
            .await
            .is_err()
    );
    // And a run that is not a sandbox run.
    let digest = super::support::runs::digest(&f).await;
    run_now(&f, &digest).await;
    f.drain_now().await;
    let other = g
        .before_call(
            &vm(&f, PolicyMode::Direct),
            "L-2/run-1",
            &read(),
            &json!({}),
        )
        .await
        .unwrap_err();
    assert!(other.message.contains("not a sandbox run"), "{other}");
}

/// A revenue-declaring sandbox run of `user(1)` whose class grant lapses after ten minutes, then
/// reassigned to `user(2)` (who holds the class for good when `new_owner_holds`, and not at all
/// otherwise). Returns the loop key.
async fn reassigned_revenue_run(f: &Fx, new_owner_holds: bool) -> String {
    let until = wrapt_core::time::Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(10 * 60))
            .unwrap(),
    );
    f.deps
        .identity
        .grant_data_class(
            &f.admin_cx(),
            GrantTarget::User(user(1)),
            DataClass::Revenue,
            "fictional test grant",
            Some(until),
        )
        .await
        .unwrap();
    if new_owner_holds {
        f.deps
            .identity
            .grant_data_class(
                &f.admin_cx(),
                GrantTarget::User(user(2)),
                DataClass::Revenue,
                "fictional test grant",
                None,
            )
            .await
            .unwrap();
    }
    let owner = f.cx(super::support::with_class(member(1), DataClass::Revenue));
    let key = f
        .service
        .create(
            &owner,
            wrapt_loops_api::CreateLoop {
                project: None,
                name: "Fictional loop".to_owned(),
                task_ref: None,
                definition: revenue_def(),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap()
        .loop_
        .key;
    f.publish_as(&owner, &key).await.unwrap();
    f.drain().await;
    f.service
        .run(
            &owner,
            &key,
            wrapt_loops_api::RunLoop {
                mode: wrapt_loops_api::RunMode::Normal,
                version: wrapt_loops_api::RunVersion::Current,
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    // The admin must see the loop to reassign it, so it holds the class too.
    let admin = f.cx(super::support::fresh(
        super::support::with_class(super::support::admin(9), DataClass::Revenue),
        f.clock.now(),
    ));
    f.service
        .update(
            &admin,
            &key,
            wrapt_loops_api::UpdateLoop {
                owner_id: Some(user(2)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    key
}

#[tokio::test]
async fn after_a_reassignment_the_run_is_checked_against_its_own_owner_who_still_holds_the_class() {
    let f = Fx::new().await;
    // The new owner lacks the class; the run's owner (user 1) still has it.
    let key = reassigned_revenue_run(&f, false).await;
    let g = gate(&f);
    assert_eq!(
        call(&f, &g, PolicyMode::Direct, &read(), json!({"i": 1}))
            .await
            .unwrap(),
        GateDecision::Dispatch
    );
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
}

#[tokio::test]
async fn after_a_reassignment_a_run_whose_owner_loses_the_class_keeps_running() {
    let f = Fx::new().await;
    // The new owner holds the class for good; the run's owner (user 1) loses it, which narrows
    // the run's reads in identity and ends nothing (threads-ux-v2 D9).
    let key = reassigned_revenue_run(&f, true).await;
    let g = gate(&f);
    f.clock.advance(jiff::SignedDuration::from_secs(20 * 60));
    assert_eq!(
        call(&f, &g, PolicyMode::Direct, &read(), json!({"i": 2}))
            .await
            .unwrap(),
        GateDecision::Dispatch
    );
    f.drain_now().await;
    assert_eq!(status(&f, &key, 1).await, "running");
}

#[tokio::test]
async fn a_run_finished_while_a_write_is_in_flight_needs_review_and_keeps_the_proposal() {
    let f = Fx::new().await;
    let key = waiting(&f).await;
    let g = gate(&f);
    // A write is dispatched and has not returned yet.
    let args = json!({"id": "N-3", "body": "New text"});
    assert_eq!(
        call(&f, &g, PolicyMode::Review, &notes_update(), args.clone())
            .await
            .unwrap(),
        GateDecision::Dispatch
    );
    // Meanwhile the VM agent reports and the run is finished.
    f.service
        .report_run(
            &f.run_agent_cx(1, RUN),
            RUN,
            ReportRun {
                summary: "Done.".to_owned(),
                result: None,
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    assert_ne!(status(&f, &key, 1).await, "running");
    // The write returns a proposal after the run ended.
    finish(
        &f,
        &g,
        PolicyMode::Review,
        &notes_update(),
        args,
        Ok(ToolOutput::with_outcome(
            json!({"proposal": {"key": "PC-14"}}),
            Outcome::Proposed,
        )),
    )
    .await;
    let outs: Vec<_> = outputs(&f, &key, 1)
        .await
        .into_iter()
        .filter(|o| o.tool.as_deref() == Some("notes.update"))
        .collect();
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].state, "pending");
    assert_eq!(outs[0].proposal_ref.as_deref(), Some("PC-14"));
    // A pending proposal never sits on a run that succeeded.
    assert_eq!(status(&f, &key, 1).await, "needs_review");
}
