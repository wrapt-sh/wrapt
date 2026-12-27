//! SV9 T2.4 and T2.6: failure propagation, validation, fences and stale jobs.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use support::workflows::*;
use wrapt_core::time::Clock;
use wrapt_jobs::JobState;

#[tokio::test]
async fn retryable_errors_roll_back_writes_then_complete_on_third_attempt() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "retry").await;
    let report = drain(&env).await;
    assert_eq!((report.retried, report.completed), (2, 1));
    assert_eq!(run_jobs(&env, run).await[0]["attempt"], 3);
    assert_eq!(run_row(&env, run).await["state"], "completed");
    assert_eq!(widget_count(&env).await, 1);
    assert_eq!(records(&env, run).await[0]["attempt"], 3);
}

#[tokio::test]
async fn permanent_and_exhausted_errors_fail_run_and_fence_module_writes() {
    for (mode, prefix) in [
        ("permanent", "fixture: cannot proceed"),
        ("exhaust", "max_attempts: failed: try again"),
    ] {
        let env = setup::<Engine>(Arc::new(Script::default())).await;
        let run = start::<Engine>(&env, mode).await;
        assert_eq!(drain(&env).await.discarded, 1);
        let row = run_row(&env, run).await;
        assert_eq!(row["state"], "failed");
        assert_eq!(row["error"], prefix);
        assert!(!row["finished_at"].is_null());
        assert!(row["current_job_id"].is_null());
        assert_eq!(widget_count(&env).await, 0);
        let rec = records(&env, run).await;
        assert_eq!(rec[0]["state"], "failed");
        assert_eq!(rec[0]["attempt"], 0);
        // A late module transaction cannot commit a write past the fence.
        let mut tx = wrapt_db::Tx::begin(&env.db, wrapt_fixture_widgets::SCHEMA, &env.cx)
            .await
            .unwrap();
        wrapt_fixture_widgets::insert(&mut tx, "Late step", None, env.clock.now())
            .await
            .unwrap();
        let result = sqlx::query("INSERT INTO jobs.workflow_step (run_id,seq,step,attempt,state,job_id,started_at,finished_at) VALUES ($1,1,'prepare',1,'committed',$2,$3,$3)")
            .bind(run.as_uuid()).bind(serde_json::from_value::<uuid::Uuid>(rec[0]["job_id"].clone()).unwrap()).bind(env.clock.now()).execute(&mut *tx).await.unwrap_err();
        assert_eq!(support::sqlstate(&result), "23505");
        tx.rollback().await.unwrap();
        assert_eq!(widget_count(&env).await, 0);
    }
}

#[tokio::test]
async fn expired_last_lease_fails_the_run_in_the_discard_transaction() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "complete").await;
    let job = current(&env, run).await;
    expire(&env, job, 1).await;
    assert_eq!(reap(&env).await.discarded, 1);
    assert_eq!(run_jobs(&env, run).await[0]["state"], "discarded");
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "failed");
    assert!(row["error"].as_str().unwrap().starts_with("lease_expired:"));
    assert_eq!(records(&env, run).await[0]["state"], "failed");
}

#[tokio::test]
async fn invalid_target_and_oversized_data_discard_without_module_writes() {
    for (mode, code) in [("invalid", "unknown_step"), ("large", "data_too_large")] {
        let env = setup::<Engine>(Arc::new(Script::default())).await;
        let run = start::<Engine>(&env, mode).await;
        assert_eq!(worker(&env).run_once().await.unwrap().discarded, 1);
        let row = run_row(&env, run).await;
        assert_eq!(row["state"], "failed");
        assert!(row["error"].as_str().unwrap().starts_with(code));
        assert_eq!(widget_count(&env).await, 0);
    }
}

#[tokio::test]
async fn admin_retry_of_finished_run_is_stale_and_never_runs_body() {
    let script = Arc::new(Script::default());
    let env = setup::<Engine>(script.clone()).await;
    let run = start::<Engine>(&env, "permanent").await;
    let job = current(&env, run).await;
    worker(&env).run_once().await.unwrap();
    let before = run_row(&env, run).await;
    env.jobs.retry(&env.db, &env.cx, job).await.unwrap();
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert_eq!(run_row(&env, run).await, before);
}

#[tokio::test]
async fn admin_job_cancel_cancels_current_run_but_a_stale_jobs_cancel_is_a_noop() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "complete").await;
    let job = current(&env, run).await;
    assert_eq!(
        env.jobs.cancel(&env.db, &env.cx, job).await.unwrap(),
        JobState::Cancelled
    );
    assert_eq!(run_row(&env, run).await["state"], "cancelled");
    assert_eq!(records(&env, run).await[0]["state"], "cancelled");
    let before = run_row(&env, run).await;
    env.jobs.retry(&env.db, &env.cx, job).await.unwrap();
    env.jobs.cancel(&env.db, &env.cx, job).await.unwrap();
    assert_eq!(run_row(&env, run).await, before);
}

#[tokio::test]
async fn admin_job_cancel_applies_a_committed_outcome_before_cancelling_the_run() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "complete").await;
    let job = current(&env, run).await;
    committed(
        &env,
        run,
        json!({"Goto":"finish"}),
        finish_job("default", 3),
    )
    .await;
    env.jobs.cancel(&env.db, &env.cx, job).await.unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "running");
    assert_eq!(row["seq"], 2);
    drain(&env).await;
    assert_eq!(run_row(&env, run).await["state"], "completed");
}

#[tokio::test]
async fn admin_cancel_of_running_job_propagates_when_worker_records_cancelled() {
    let gate = Arc::new(Gate::default());
    let env = setup::<Engine>(Arc::new(Script {
        gate: Some(gate.clone()),
        ..Script::default()
    }))
    .await;
    let run = start::<Engine>(&env, "wait_cancel").await;
    let job = current(&env, run).await;
    let w = env.jobs.worker(
        env.db.clone(),
        support::system_cx(env.clock.clone()),
        Arc::new(wrapt_testkit::jobs::TrustedActors),
        wrapt_jobs::WorkerConfig {
            lease: std::time::Duration::from_millis(300),
            ..wrapt_jobs::WorkerConfig::default()
        },
    );
    let task = tokio::spawn(async move { w.run_once().await });
    entered(&gate).await;
    assert_eq!(
        env.jobs.cancel(&env.db, &env.cx, job).await.unwrap(),
        JobState::Running
    );
    let report = tokio::time::timeout(std::time::Duration::from_secs(30), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.cancelled, 1);
    assert_eq!(run_row(&env, run).await["state"], "cancelled");
    assert_eq!(widget_count(&env).await, 0);
    assert_eq!(records(&env, run).await[0]["state"], "cancelled");
}
