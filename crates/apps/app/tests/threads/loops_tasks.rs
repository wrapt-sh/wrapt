//! A loop's run that makes tasks. These tests meet Tasks as `tasks_form` says.

use serde_json::json;

use crate::loops_world::{Options, World, failed};
use crate::tasks_form::{self, Tasks};

async fn world() -> (World, Tasks) {
    let w = World::on(tasks_form::database().await, Options::default());
    let w = Box::pin(w).await;
    let tasks = Tasks::start(&w.t).await;
    (w, tasks)
}

#[tokio::test]
async fn an_allowed_write_is_listed_in_the_outputs_and_the_run_succeeds() {
    let (w, _tasks) = world().await;
    let (key, up) = w.running(w.definition(&json!({}))).await;
    let wrote = w
        .agent_call(
            &up,
            "tasks_create",
            json!({"title": "Fix the login error", "idempotency_key": "k-create"}),
        )
        .await;
    assert!(!failed(&wrote), "{wrote}");
    assert_eq!(w.task_count().await, 1);
    let report = w
        .agent_call(
            &up,
            "loops_report_run",
            json!({"summary": "Filed one task.", "idempotency_key": "k-report"}),
        )
        .await;
    assert!(!failed(&report), "{report}");
    w.settle().await;
    assert_eq!(
        w.outputs(&key, 1).await,
        [(
            "entity_create".to_owned(),
            "applied".to_owned(),
            Some("tasks.create".to_owned()),
            None
        )]
    );
    assert_eq!(w.run_status(&key, 1).await, "succeeded");
    assert_eq!(w.run_col(&key, 1, "writes").await, 1);
}

#[tokio::test]
async fn in_a_test_run_the_same_write_is_recorded_and_changes_nothing() {
    let (w, _tasks) = world().await;
    let key = w
        .publish("Fictional triage", w.definition(&json!({})))
        .await;
    let (status, run) = w.run_mode(&key, "test").await;
    assert_eq!(status, 202, "{run}");
    w.settle().await;
    let up = w.up(1).await;
    let wrote = w
        .agent_call(
            &up,
            "tasks_create",
            json!({"title": "Fix the login error", "idempotency_key": "k-create"}),
        )
        .await;
    assert!(!failed(&wrote), "{wrote}");
    assert_eq!(
        w.task_count().await,
        0,
        "a test run never reaches the module"
    );
    let report = w
        .agent_call(
            &up,
            "loops_report_run",
            json!({"summary": "Would file one task.", "idempotency_key": "k-report"}),
        )
        .await;
    assert!(!failed(&report), "{report}");
    w.settle().await;
    let outputs = w.outputs(&key, 1).await;
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    assert_eq!(outputs[0].1, "test");
    assert_eq!(outputs[0].2.as_deref(), Some("tasks.create"));
    assert_eq!(w.run_status(&key, 1).await, "test");
}
