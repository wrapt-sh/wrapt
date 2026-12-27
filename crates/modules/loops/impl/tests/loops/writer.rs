//! The run writer (AG7 D6): effect keys, replays, limits, test runs, gate outcomes.

use wrapt_loops_api::{LimitsDecl, LoopDefinition, OutputKind, OutputState};
use wrapt_shell_api::{Applied, GateOutcome, ShellError};
use wrapt_tasks_api::{Mode, TasksError};

use super::support::fixture_body::{Act, Op};
use super::support::runs::{
    col, counters, digest, outputs, published, run_and_drain, run_now, run_test, status,
};
use super::support::{Fx, digest_def};

fn limited(limits: LimitsDecl) -> LoopDefinition {
    LoopDefinition {
        limits,
        ..digest_def()
    }
}

fn tasks(n: usize) -> Vec<Op> {
    (0..n).map(|i| Op::task(&format!("row-{i}"))).collect()
}

fn proposals(n: usize) -> Vec<Op> {
    (0..n).map(|i| Op::propose(&format!("field-{i}"))).collect()
}

#[tokio::test]
async fn a_retried_step_returns_the_recorded_output_and_suggests_one_task() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let ops = vec![Op::task("row-1")];
    f.script
        .then([Act::WritesThenTransient(ops.clone()), Act::Writes(ops)]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(f.tasks.created(), 1);
    assert_eq!(f.tasks.call_count(), 1, "the retry called no module");
    let written = f.script.written.lock().unwrap().clone();
    assert_eq!(written.len(), 2);
    assert!(!written[0].replayed && written[1].replayed);
    assert_eq!(written[0].output_id, written[1].output_id);
    assert_eq!(written[0].target_ref.as_deref(), Some("T-100"));
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "entity_create");
    assert_eq!(rows[0].state, "pending");
    assert_eq!(rows[0].target_ref.as_deref(), Some("T-100"));
    // Counted once, across both attempts.
    assert_eq!(counters(&f, &key, n).await, (1, 0, 1, 0));
    assert_eq!(status(&f, &key, n).await, "needs_review");
}

#[tokio::test]
async fn a_suggestion_is_c1_with_the_run_as_source_and_a_stable_key() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Writes(vec![Op::task("row-1")])]);
    let n = run_and_drain(&f, &key).await;
    let calls = f.tasks.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.mode, Some(Mode::Suggest));
    assert_eq!(
        call.source.as_ref().unwrap().reference,
        format!("{key}/run-{n}")
    );
    let idem = call.idempotency_key.clone().unwrap();
    assert_eq!(idem.len(), 64);
    assert!(idem.chars().all(|c| c.is_ascii_hexdigit()));
    // The writer acts as the run's agent, not as a person or the system.
    assert_eq!(f.tasks.agents.lock().unwrap()[0], "Agent");
    // The same identity in another run is another effect; the key differs by trigger.
    f.script.then([Act::Writes(vec![Op::task("row-1")])]);
    run_and_drain(&f, &key).await;
    let calls = f.tasks.calls.lock().unwrap().clone();
    assert_ne!(calls[1].idempotency_key, calls[0].idempotency_key);
}

#[tokio::test]
async fn the_21st_task_suggestion_ends_the_run_limit_exceeded_and_records_nothing_more() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Writes(tasks(21))]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "limit_exceeded");
    assert_eq!(f.tasks.created(), 20);
    assert_eq!(outputs(&f, &key, n).await.len(), 20);
    assert_eq!(counters(&f, &key, n).await, (20, 0, 20, 0));
}

#[tokio::test]
async fn the_201st_proposal_ends_the_run_limit_exceeded() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Writes(proposals(201))]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "limit_exceeded");
    assert_eq!(f.proposals.call_count(), 200);
    assert_eq!(outputs(&f, &key, n).await.len(), 200);
    assert_eq!(counters(&f, &key, n).await, (200, 200, 0, 0));
}

#[tokio::test]
async fn limits_are_cumulative_across_attempts_and_a_version_may_tighten_them() {
    let f = Fx::new().await;
    let key = published(
        &f,
        limited(LimitsDecl {
            task_creates: Some(3),
            tool_calls: Some(3),
            ..LimitsDecl::default()
        }),
    )
    .await;
    // Two suggestions in the first attempt, two more in the retry: the fourth is over.
    f.script.then([
        Act::WritesThenTransient(vec![Op::task("a"), Op::task("b")]),
        Act::Writes(vec![Op::task("c"), Op::task("d")]),
    ]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "limit_exceeded");
    assert_eq!(f.tasks.created(), 3);

    // Tool calls: two before the retry, two after; the fourth is over 3.
    f.script.then([
        Act::WritesThenTransient(vec![Op::ToolCall, Op::ToolCall]),
        Act::Writes(vec![Op::ToolCall, Op::ToolCall]),
    ]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "limit_exceeded");
    assert_eq!(counters(&f, &key, n).await.3, 3);
}

#[tokio::test]
async fn a_test_run_records_test_outputs_with_bounded_previews_and_calls_no_module() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Writes(vec![
        Op::Task {
            identity: "big".into(),
            title: "x".repeat(20_000),
        },
        Op::propose("field-1"),
        Op::Report("Would write two things".into()),
    ])]);
    let n = run_test(&f, &key).await.number;
    f.drain().await;
    assert_eq!(status(&f, &key, n).await, "test");
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row.state, "test", "{row:?}");
        assert!(row.target_ref.is_none() || row.kind == "run_report");
        assert!(row.proposal_ref.is_none());
        let preview = row.preview.as_ref().expect("a preview");
        assert!(preview.to_string().len() <= 8 * 1024, "bounded");
    }
    assert_eq!(rows[0].preview.as_ref().unwrap()["truncated"], true);
    assert_eq!(f.tasks.call_count(), 0);
    assert_eq!(f.proposals.call_count(), 0);
    // The would-be output counts against the limits like a real one.
    assert_eq!(counters(&f, &key, n).await, (2, 1, 1, 0));
    // The owner reads the previews; they are run content.
    let detail = f
        .service
        .get_run(&f.cx(super::support::member(1)), &key, n)
        .await
        .unwrap();
    assert!(detail.outputs.iter().all(|o| o.preview.is_some()));
    assert!(detail.outputs.iter().all(|o| o.state == OutputState::Test));
    // A test run ends `test`, never `needs_review`, and says so in its event.
    let events = f.events_of("loops.run.succeeded").await;
    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn a_pending_proposal_makes_the_run_needs_review() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([Act::Writes(vec![Op::propose("field-1")])]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "needs_review");
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "entity_patch");
    assert_eq!(rows[0].state, "pending");
    assert_eq!(rows[0].proposal_ref.as_deref(), Some("PC-1"));
    assert_eq!(rows[0].target_ref.as_deref(), Some("N-1"));
    let drafts = f.proposals.drafts.lock().unwrap().clone();
    assert_eq!(
        drafts[0].source_ref.as_deref(),
        Some(&*format!("{key}/run-{n}"))
    );
    assert_eq!(drafts[0].idempotency_key.len(), 64);
    assert!(!drafts[0].test);
}

#[tokio::test]
async fn every_gate_answer_becomes_an_output_and_denied_does_not_stop_the_run() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let applied = Applied {
        version: None,
        created_ref: None,
        created_id: None,
        at: "2026-10-25T12:00:00Z".parse().unwrap(),
        inverse: serde_json::json!({}),
    };
    f.proposals.answer(Ok(GateOutcome::Denied));
    f.proposals.answer(Ok(GateOutcome::Applied {
        key: "PC-7".parse().unwrap(),
        applied,
    }));
    f.proposals
        .answer(Ok(GateOutcome::Recorded("PC-8".parse().unwrap())));
    f.proposals
        .answer(Ok(GateOutcome::Pending("PC-9".parse().unwrap())));
    f.proposals.answer(Err(ShellError::Forbidden));
    f.script.then([Act::Writes(proposals(5))]);
    let n = run_and_drain(&f, &key).await;
    let rows = outputs(&f, &key, n).await;
    let got: Vec<(&str, Option<&str>)> = rows
        .iter()
        .map(|r| (r.state.as_str(), r.proposal_ref.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("failed", None),
            ("applied", Some("PC-7")),
            ("recorded", Some("PC-8")),
            ("pending", Some("PC-9")),
            ("failed", None),
        ]
    );
    assert_eq!(
        rows[0].reason.as_deref(),
        Some("denied by the run's policy")
    );
    // The run went on to the end and waits for the pending one.
    assert_eq!(status(&f, &key, n).await, "needs_review");

    // A run whose only write is denied succeeds.
    f.proposals.answer(Ok(GateOutcome::Denied));
    f.script.then([Act::Writes(proposals(1))]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
}

#[tokio::test]
async fn a_refusal_by_tasks_is_a_failed_output_and_an_outage_is_retried_without_double_counting() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.tasks.fail_next(TasksError::Forbidden);
    f.script.then([Act::Writes(vec![Op::task("a")])]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows[0].state, "failed");
    assert!(
        rows[0]
            .reason
            .as_deref()
            .unwrap()
            .starts_with("tasks refused")
    );

    // Unavailable: the first attempt writes nothing and gives the charge back; the retry works.
    f.tasks.fail_next(TasksError::Unavailable);
    f.script.then([
        Act::Writes(vec![Op::task("b")]),
        Act::Writes(vec![Op::task("b")]),
    ]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "needs_review");
    assert_eq!(counters(&f, &key, n).await, (1, 0, 1, 0));
    assert_eq!(f.script.call_count(), 3);
}

#[tokio::test]
async fn a_report_sets_the_run_summary_and_records_a_run_report_output() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script
        .then([Act::Writes(vec![Op::Report("3 tasks, 2 notes".into())])]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(col(&f, &key, n, "summary").await, "3 tasks, 2 notes");
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, OutputKind::RunReport.as_str());
    assert_eq!(rows[0].state, "recorded");
    assert_eq!(counters(&f, &key, n).await, (0, 0, 0, 0));
    // keep run_now in use for the manual path
    let _ = run_now;
}
