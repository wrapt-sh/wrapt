//! SV9 T2.2 and T2.3: atomic module writes and crash recovery.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::workflows::*;
use wrapt_core::time::Clock;
use wrapt_jobs::{Jobs, ReaperConfig, WorkerConfig};
use wrapt_testkit::jobs::TrustedActors;

#[tokio::test]
async fn committed_record_is_applied_without_rerunning_the_body() {
    let script = Arc::new(Script::default());
    let env = setup::<Engine>(script.clone()).await;
    let run = start::<Engine>(&env, "complete").await;
    committed(
        &env,
        run,
        json!({"Goto":"finish"}),
        finish_job("default", 3),
    )
    .await;
    worker(&env).run_once().await.unwrap();
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
    assert_eq!(run_row(&env, run).await["seq"], 2);
    drain(&env).await;
    assert_eq!(run_row(&env, run).await["state"], "completed");
    assert_eq!(widget_count(&env).await, 1);
}

#[tokio::test]
async fn last_attempt_reaper_applies_committed_record_instead_of_failing_run() {
    struct Single;
    impl Definition for Single {
        const VERSION: u32 = 1;
        const MIN_VERSION: u32 = 1;
        const COMPENSATE: Option<&'static str> = None;
        const MAX_ATTEMPTS: u32 = 1;
        fn queue(_: &str) -> &'static str {
            "default"
        }
        fn max_attempts(_: &str) -> u32 {
            Self::MAX_ATTEMPTS
        }
    }
    let script = Arc::new(Script::default());
    let env = setup::<Single>(script.clone()).await;
    let run = start::<Single>(&env, "complete").await;
    let job = current(&env, run).await;
    committed(
        &env,
        run,
        json!({"Goto":"finish"}),
        finish_job("default", 1),
    )
    .await;
    expire(&env, job, 1).await;
    assert_eq!(reap(&env).await.discarded, 1);
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "running");
    assert_eq!(row["seq"], 2);
    assert!(row["error"].is_null());
    assert!(!records(&env, run).await[0]["applied_at"].is_null());
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
    drain(&env).await;
    assert_eq!(run_row(&env, run).await["state"], "completed");
}

#[tokio::test]
async fn step_record_conflict_rolls_back_all_module_writes() {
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
    committed(&env, run, json!("Complete"), json!([])).await;
    gate.release.notify_one();
    assert_eq!(task.await.unwrap().unwrap().completed, 1);
    assert_eq!(widget_count(&env).await, 0);
    assert_eq!(records(&env, run).await.len(), 1);
    assert_eq!(run_row(&env, run).await["state"], "completed");
}

#[tokio::test]
async fn lost_lease_two_workers_commit_one_write_record_and_transition() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "complete").await;
    let gate = Arc::new(Gate::default());
    let clock_a = wrapt_testkit::manual_clock();
    let jobs_a = Jobs::builder(clock_a.clone())
        .workflow(Arc::new(Flow::<Engine>::new(Arc::new(Script {
            gate: Some(gate.clone()),
            ..Script::default()
        }))))
        .build()
        .unwrap();
    let w = jobs_a.worker(
        env.db.clone(),
        support::system_cx(clock_a),
        Arc::new(TrustedActors),
        WorkerConfig {
            lease: Duration::from_secs(600),
            ..WorkerConfig::default()
        },
    );
    let task = tokio::spawn(async move { w.run_once().await });
    entered(&gate).await;
    env.clock.advance(jiff::SignedDuration::from_secs(601));
    let reaper = env.jobs.reaper(
        env.db.clone(),
        support::system_cx(env.clock.clone()),
        ReaperConfig::default(),
    );
    assert_eq!(reaper.run_once().await.unwrap().retried, 1);
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    gate.release.notify_one();
    assert_eq!(task.await.unwrap().unwrap().lease_lost, 1);
    assert_eq!(widget_count(&env).await, 1);
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["seq"], 1);
    let rec = records(&env, run).await;
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0]["attempt"], 2);
    assert_eq!(run_jobs(&env, run).await[0]["attempt"], 2);
    assert!(env.clock.now() > row["started_at"].as_str().unwrap().parse().unwrap());
}
