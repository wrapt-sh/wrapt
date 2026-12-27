//! SV9 T3.7: cancellation fences, compensation and compensation failure.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use support::workflows::*;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{JobState, Jobs, JobsError};

#[tokio::test]
async fn cancel_pending_run_fences_current_seq_and_finishes_with_reason() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "complete").await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "owner stopped")
        .await
        .unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["error"], "owner stopped");
    assert!(!row["finished_at"].is_null());
    assert!(row["current_job_id"].is_null());
    assert_eq!(run_jobs(&env, run).await[0]["state"], "cancelled");
    assert_eq!(records(&env, run).await[0]["state"], "cancelled");
    assert_eq!(records(&env, run).await[0]["attempt"], 0);
}

#[tokio::test]
async fn cancel_before_heartbeat_fences_writes_and_compensates_exactly_once() {
    let gate = Arc::new(Gate::default());
    let script = Arc::new(Script {
        gate: Some(gate.clone()),
        ..Script::default()
    });
    let env = setup::<Compensated>(script.clone()).await;
    let run = start::<Compensated>(&env, "complete").await;
    let original = current(&env, run).await;
    let w = worker(&env);
    let task = tokio::spawn(async move { w.run_once().await });
    entered(&gate).await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "cancelled");
    assert!(row["finished_at"].is_null());
    assert_eq!(row["step"], "undo");
    assert_eq!(row["seq"], 2);
    let old = env.jobs.get(&env.db, &env.cx, original).await.unwrap();
    assert_eq!(old.state, JobState::Running);
    assert!(old.cancel_requested);
    assert_eq!(records(&env, run).await[0]["state"], "cancelled");
    // Compensation runs while the original transaction is still uncommitted.
    assert_eq!(widget_count(&env).await, 0);
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    assert_eq!(widget_count(&env).await, 1);
    gate.release.notify_one();
    task.await.unwrap().unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["error"], "stop");
    assert_eq!(row["data"]["undo_visible"], 0);
    assert!(!row["finished_at"].is_null());
    assert_eq!(widget_count(&env).await, 1);
    assert_eq!(script.calls.load(Ordering::SeqCst), 2);
    assert_eq!(records(&env, run).await.len(), 2);
    assert_eq!(worker(&env).run_once().await.unwrap().claimed, 0);
}

#[tokio::test]
async fn cancellation_without_compensation_fences_a_running_steps_write() {
    let gate = Arc::new(Gate::default());
    let env = setup::<Engine>(Arc::new(Script {
        gate: Some(gate.clone()),
        ..Script::default()
    }))
    .await;
    let run = start::<Engine>(&env, "complete").await;
    let w = worker(&env);
    let task = tokio::spawn(async move { w.run_once().await });
    entered(&gate).await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    gate.release.notify_one();
    task.await.unwrap().unwrap();
    assert_eq!(widget_count(&env).await, 0);
    assert_eq!(run_row(&env, run).await["state"], "cancelled");
    assert!(!run_row(&env, run).await["finished_at"].is_null());
}

#[tokio::test]
async fn compensation_must_finish_and_explicit_fail_keeps_run_cancelled() {
    for (mode, error) in [
        ("compensate_goto", "compensate_must_finish"),
        ("compensate_fail", "undo failed"),
    ] {
        let env = setup::<Compensated>(Arc::new(Script::default())).await;
        let run = start::<Compensated>(&env, mode).await;
        env.jobs
            .workflows()
            .cancel(&env.db, &env.cx, run, "stop")
            .await
            .unwrap();
        drain(&env).await;
        let row = run_row(&env, run).await;
        assert_eq!(row["state"], "cancelled");
        assert_eq!(row["error"], error);
        assert!(!row["finished_at"].is_null());
        assert_eq!(run_jobs(&env, run).await.len(), 2);
    }
}

#[tokio::test]
async fn compensation_permanent_exhausted_and_expired_lease_failures_finish_cancelled() {
    for (mode, prefix) in [
        ("compensate_permanent", "fixture:"),
        ("compensate_exhaust", "max_attempts:"),
        ("lease", "lease_expired:"),
    ] {
        let env = setup::<Compensated>(Arc::new(Script::default())).await;
        let run = start::<Compensated>(&env, mode).await;
        env.jobs
            .workflows()
            .cancel(&env.db, &env.cx, run, "stop")
            .await
            .unwrap();
        if mode == "lease" {
            expire(&env, current(&env, run).await, 1).await;
            assert_eq!(reap(&env).await.discarded, 1);
        } else {
            assert_eq!(drain(&env).await.discarded, 1);
        }
        let row = run_row(&env, run).await;
        assert_eq!(row["state"], "cancelled");
        assert!(
            row["error"]
                .as_str()
                .unwrap()
                .starts_with(&format!("compensation failed: {prefix}")),
            "{row}"
        );
        assert!(!row["finished_at"].is_null());
        assert!(row["current_job_id"].is_null());
        assert_eq!(records(&env, run).await[1]["state"], "failed");
        assert_eq!(widget_count(&env).await, 0);
    }
}

#[tokio::test]
async fn cancel_waiting_run_cancels_await_timer() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "await").await;
    worker(&env).run_once().await.unwrap();
    assert_eq!(run_row(&env, run).await["state"], "waiting");
    let timer = current(&env, run).await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, timer).await.unwrap().state,
        JobState::Cancelled
    );
    assert_eq!(run_row(&env, run).await["state"], "cancelled");
    assert_eq!(records(&env, run).await[1]["state"], "cancelled");
}

#[tokio::test]
async fn cancelling_finished_or_already_compensating_run_does_not_enqueue_again() {
    let env = setup::<Compensated>(Arc::new(Script::default())).await;
    let run = start::<Compensated>(&env, "complete").await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    let before = run_row(&env, run).await;
    assert!(matches!(
        env.jobs
            .workflows()
            .cancel(&env.db, &env.cx, run, "again")
            .await,
        Err(JobsError::RunFinished)
    ));
    assert_eq!(run_row(&env, run).await, before);
    drain(&env).await;
    assert!(matches!(
        env.jobs
            .workflows()
            .cancel(&env.db, &env.cx, run, "again")
            .await,
        Err(JobsError::RunFinished)
    ));
    assert_eq!(run_jobs(&env, run).await.len(), 2);
    let run = start::<Compensated>(&env, "complete").await;
    drain(&env).await;
    assert!(matches!(
        env.jobs
            .workflows()
            .cancel(&env.db, &env.cx, run, "stop")
            .await,
        Err(JobsError::RunFinished)
    ));
}

#[tokio::test]
async fn unregistered_handle_cancels_using_stored_compensation() {
    let script = Arc::new(Script::default());
    let env = setup::<Compensated>(script.clone()).await;
    let run = start::<Compensated>(&env, "complete").await;
    let unknown = Jobs::builder(env.clock.clone()).build().unwrap();
    unknown
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["step"], "undo");
    assert!(row["finished_at"].is_null());
    assert_eq!(records(&env, run).await[0]["state"], "cancelled");
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    assert!(!run_row(&env, run).await["finished_at"].is_null());
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancel_applies_committed_data_before_compensation_reads_resource_id() {
    let script = Arc::new(Script::default());
    let env = setup::<Compensated>(script.clone()).await;
    let run = start::<Compensated>(&env, "compensate_resource").await;
    let job = current(&env, run).await;
    let now = env.clock.now();
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let id = wrapt_fixture_widgets::insert(&mut tx, "prepare", None, now)
        .await
        .unwrap();
    // The module write and decided transition land together, then the worker dies before Apply.
    let data = json!({"mode":"compensate_resource","widget_id":id});
    let outcome = json!({"next":{"Goto":"finish"},"data":data,"jobs":finish_job("default",2)});
    sqlx::query!(
        "INSERT INTO jobs.workflow_step \
         (run_id,seq,step,attempt,state,outcome,job_id,started_at,finished_at) \
         VALUES ($1,1,'prepare',1,'committed',$2,$3,$4,$4)",
        run.as_uuid(),
        outcome,
        job.as_uuid(),
        now,
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(records(&env, run).await[0]["applied_at"].is_null());

    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    worker(&env).run_once().await.unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["data"]["undo_widget_id"], json!(id));
    assert_eq!(row["data"]["undo_visible"], 1);
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["error"], "stop");
    assert_eq!(row["seq"], 3);
    assert!(!row["finished_at"].is_null());
    let records = records(&env, run).await;
    assert_eq!(records.len(), 3);
    assert!(!records[0]["applied_at"].is_null());
    assert_eq!(records[1]["state"], "cancelled");
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert_eq!(widget_count(&env).await, 2);
    assert_eq!(worker(&env).run_once().await.unwrap().claimed, 0);
}

#[tokio::test]
async fn cancel_commits_pending_completion_and_returns_run_finished() {
    let script = Arc::new(Script::default());
    let env = setup::<Compensated>(script.clone()).await;
    let run = start::<Compensated>(&env, "complete").await;
    committed(&env, run, json!("Complete"), json!([])).await;
    let result = env
        .jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await;
    assert!(matches!(result, Err(JobsError::RunFinished)), "{result:?}");
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["data"], json!({"mode":"complete","recovered":true}));
    assert!(row["error"].is_null());
    assert!(!row["finished_at"].is_null());
    let records = records(&env, run).await;
    assert_eq!(records.len(), 1);
    assert!(!records[0]["applied_at"].is_null());
    assert_eq!(run_jobs(&env, run).await.len(), 1);
    assert_eq!(worker(&env).run_once().await.unwrap().claimed, 0);
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancel_applies_committed_compensation_before_returning_run_finished() {
    let script = Arc::new(Script::default());
    let env = setup::<Compensated>(script.clone()).await;
    let run = start::<Compensated>(&env, "complete").await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    committed(&env, run, json!("Complete"), json!([])).await;
    let result = env
        .jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "again")
        .await;
    assert!(matches!(result, Err(JobsError::RunFinished)), "{result:?}");
    let row = run_row(&env, run).await;
    assert!(!row["finished_at"].is_null(), "{row}");
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["error"], "stop");
    assert_eq!(row["data"], json!({"mode":"complete","recovered":true}));
    assert!(!records(&env, run).await[1]["applied_at"].is_null());
    assert_eq!(run_jobs(&env, run).await.len(), 2);
    assert_eq!(worker(&env).run_once().await.unwrap().claimed, 0);
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
}
