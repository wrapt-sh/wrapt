//! SV9 T2.7: version fences and definition-independent replay.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use support::workflows::*;
use wrapt_core::time::Clock;
use wrapt_jobs::{Generation, Jobs, QueueSpec};

struct Old;
impl Definition for Old {
    const VERSION: u32 = 1;
    const MIN_VERSION: u32 = 1;
    const COMPENSATE: Option<&'static str> = None;
    const STEPS: &'static [&'static str] = &["prepare"];
    fn queue(_: &str) -> &'static str {
        "default"
    }
}
struct New;
impl Definition for New {
    const VERSION: u32 = 2;
    const MIN_VERSION: u32 = 1;
    const COMPENSATE: Option<&'static str> = None;
    const STEPS: &'static [&'static str] = &["prepare", "finish", "third"];
    fn queue(step: &str) -> &'static str {
        if step == "finish" {
            "v2_queue"
        } else {
            "default"
        }
    }
    fn max_attempts(_: &str) -> u32 {
        9
    }
}

#[tokio::test]
async fn newer_version_and_unknown_step_snooze_a_minute_without_using_attempts() {
    for unknown_step in [false, true] {
        let script = Arc::new(Script::default());
        let mut env = setup::<Old>(script.clone()).await;
        let run = start::<Old>(&env, "complete").await;
        let job = current(&env, run).await;
        if unknown_step {
            sqlx::query("UPDATE jobs.job SET step='finish' WHERE id=$1")
                .bind(job.as_uuid())
                .execute(env.test.admin())
                .await
                .unwrap();
            sqlx::query("UPDATE jobs.workflow_run SET step='finish' WHERE id=$1")
                .bind(run.as_uuid())
                .execute(env.test.admin())
                .await
                .unwrap();
        } else {
            sqlx::query("UPDATE jobs.workflow_run SET version=2 WHERE id=$1")
                .bind(run.as_uuid())
                .execute(env.test.admin())
                .await
                .unwrap();
        }
        let before = run_row(&env, run).await;
        let now = env.clock.now();
        assert_eq!(worker(&env).run_once().await.unwrap().snoozed, 1);
        assert_eq!(run_row(&env, run).await, before);
        let jobs = run_jobs(&env, run).await;
        assert_eq!(jobs[0]["attempt"], 0);
        assert_eq!(
            jobs[0]["run_at"]
                .as_str()
                .unwrap()
                .parse::<wrapt_core::time::Timestamp>()
                .unwrap(),
            plus(now, 60)
        );
        assert_eq!(script.calls.load(Ordering::SeqCst), 0);
        // A capable binary can continue after the rolling-deploy snooze.
        env.jobs = Jobs::builder(env.clock.clone())
            .queue(QueueSpec::new("v2_queue", 2))
            .workflow(Arc::new(Flow::<New>::new(Arc::new(Script::default()))))
            .build()
            .unwrap();
        env.jobs
            .sync(
                &env.db,
                &support::system_cx(env.clock.clone()),
                Generation(2),
            )
            .await
            .unwrap();
        drain(&env).await;
        assert_eq!(run_row(&env, run).await["state"], "completed");
    }
}

#[tokio::test]
async fn version_below_minimum_fails_and_supported_old_version_reaches_context() {
    struct V3;
    impl Definition for V3 {
        const VERSION: u32 = 3;
        const MIN_VERSION: u32 = 2;
        const COMPENSATE: Option<&'static str> = None;
        fn queue(_: &str) -> &'static str {
            "default"
        }
    }
    for version in [1, 2] {
        let script = Arc::new(Script::default());
        let env = setup::<V3>(script.clone()).await;
        let run = start::<V3>(&env, "complete").await;
        sqlx::query("UPDATE jobs.workflow_run SET version=$2 WHERE id=$1")
            .bind(run.as_uuid())
            .bind(i64::from(version))
            .execute(env.test.admin())
            .await
            .unwrap();
        worker(&env).run_once().await.unwrap();
        let row = run_row(&env, run).await;
        if version == 1 {
            assert_eq!(row["state"], "failed");
            assert_eq!(row["error"], "unsupported_version");
            assert_eq!(records(&env, run).await[0]["state"], "failed");
            assert_eq!(script.calls.load(Ordering::SeqCst), 0);
        } else {
            assert_eq!(row["state"], "completed");
            assert_eq!(row["data"]["identity"]["version"], 2);
        }
    }
}

#[tokio::test]
async fn older_binary_replays_v2_record_with_recorded_queue_and_attempt_limit() {
    let mut env = setup::<Old>(Arc::new(Script::default())).await;
    let old = env.jobs.clone();
    let script = Arc::new(Script::default());
    let newer = Jobs::builder(env.clock.clone())
        .queue(QueueSpec::new("v2_queue", 2))
        .workflow(Arc::new(Flow::<New>::new(script.clone())))
        .build()
        .unwrap();
    newer
        .sync(
            &env.db,
            &support::system_cx(env.clock.clone()),
            Generation(2),
        )
        .await
        .unwrap();
    env.jobs = newer.clone();
    let run = start::<New>(&env, "complete").await;
    committed(
        &env,
        run,
        json!({"Goto":"finish"}),
        finish_job("v2_queue", 9),
    )
    .await;
    env.jobs = old.clone();
    assert!(old.queues().iter().all(|q| q.name != "v2_queue"));
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    let jobs = run_jobs(&env, run).await;
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1]["queue"], "v2_queue");
    assert_eq!(jobs[1]["max_attempts"], 9);
    // An older worker serving the new queue still does not understand the new step/version.
    let old_serving = Jobs::builder(env.clock.clone())
        .queue(QueueSpec::new("v2_queue", 2))
        .workflow(Arc::new(Flow::<Old>::new(Arc::new(Script::default()))))
        .build()
        .unwrap();
    let w = old_serving.worker(
        env.db.clone(),
        support::system_cx(env.clock.clone()),
        Arc::new(wrapt_testkit::jobs::TrustedActors),
        wrapt_jobs::WorkerConfig {
            queues: vec!["v2_queue".into()],
            ..wrapt_jobs::WorkerConfig::default()
        },
    );
    assert_eq!(w.run_once().await.unwrap().snoozed, 1);
    assert_eq!(run_jobs(&env, run).await[1]["attempt"], 0);
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
    env.jobs = newer;
    drain(&env).await;
    assert_eq!(run_row(&env, run).await["state"], "completed");
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn older_binary_delivers_v2_signal_from_resume_then_newer_binary_completes() {
    let old_script = Arc::new(Script::default());
    let mut env = setup::<Old>(old_script.clone()).await;
    let older = env.jobs.clone();
    let new_script = Arc::new(Script::default());
    let newer = Jobs::builder(env.clock.clone())
        .queue(QueueSpec::new("v2_queue", 2))
        .workflow(Arc::new(Flow::<New>::new(new_script.clone())))
        .build()
        .unwrap();
    newer
        .sync(
            &env.db,
            &support::system_cx(env.clock.clone()),
            Generation(2),
        )
        .await
        .unwrap();
    env.jobs = newer.clone();
    let run = start::<New>(&env, "await").await;
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    let waiting = run_row(&env, run).await;
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(
        waiting["resume"],
        json!({"step":"finish","queue":"v2_queue","max_attempts":9})
    );
    let timer = current(&env, run).await;
    env.jobs = older;
    assert!(env.jobs.queues().iter().all(|q| q.name != "v2_queue"));
    signal(&env, run, "review.decided", &json!({"approved":true})).await;
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "running");
    assert_eq!(row["seq"], waiting["seq"]);
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, timer).await.unwrap().state,
        wrapt_jobs::JobState::Cancelled
    );
    let then = current(&env, run).await;
    let resumed = env.jobs.get(&env.db, &env.cx, then).await.unwrap();
    assert_eq!(resumed.queue, "v2_queue");
    assert_eq!(resumed.max_attempts, 9);
    assert_eq!(signals(&env, run).await[0]["consumed_seq"], 2);
    let old_serving = Jobs::builder(env.clock.clone())
        .queue(QueueSpec::new("v2_queue", 2))
        .workflow(Arc::new(Flow::<Old>::new(old_script.clone())))
        .build()
        .unwrap();
    env.jobs = old_serving;
    let now = env.clock.now();
    assert_eq!(
        queue_worker(&env, "v2_queue")
            .run_once()
            .await
            .unwrap()
            .snoozed,
        1
    );
    let snoozed = env.jobs.get(&env.db, &env.cx, then).await.unwrap();
    assert_eq!(snoozed.attempt, 0);
    assert_eq!(snoozed.run_at, plus(now, 60));
    assert_eq!(old_script.calls.load(Ordering::SeqCst), 0);
    env.jobs = newer;
    drain(&env).await;
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["data"]["signal"], json!({"approved":true}));
    assert_eq!(new_script.calls.load(Ordering::SeqCst), 2);
}

struct NewCompensated;
impl Definition for NewCompensated {
    const VERSION: u32 = 2;
    const MIN_VERSION: u32 = 1;
    const COMPENSATE: Option<&'static str> = Some("undo");
    const STEPS: &'static [&'static str] = &["prepare", "finish", "undo"];
    fn queue(step: &str) -> &'static str {
        if step == "undo" {
            "v2_queue"
        } else {
            "default"
        }
    }
    fn max_attempts(_: &str) -> u32 {
        9
    }
}

async fn compensated_v2(env: &support::Env, script: Arc<Script>) -> Jobs {
    let jobs = Jobs::builder(env.clock.clone())
        .queue(QueueSpec::new("v2_queue", 2))
        .workflow(Arc::new(Flow::<NewCompensated>::new(script)))
        .build()
        .unwrap();
    jobs.sync(
        &env.db,
        &support::system_cx(env.clock.clone()),
        Generation(2),
    )
    .await
    .unwrap();
    jobs
}

#[tokio::test]
async fn older_binary_cancels_newer_run_with_stored_compensation_route() {
    let old_script = Arc::new(Script::default());
    let mut env = setup::<Old>(old_script.clone()).await;
    let older = env.jobs.clone();
    let new_script = Arc::new(Script::default());
    let newer = compensated_v2(&env, new_script.clone()).await;
    env.jobs = newer.clone();
    let run = start::<NewCompensated>(&env, "complete").await;
    env.jobs = older;
    assert!(
        env.jobs
            .queues()
            .iter()
            .all(|queue| queue.name != "v2_queue")
    );
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["step"], "undo");
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["version"], 2);
    assert_eq!(row["seq"], 2);
    assert!(row["finished_at"].is_null());
    assert_eq!(
        row["compensate"],
        json!({"step":"undo","queue":"v2_queue","max_attempts":9})
    );
    let compensate = current(&env, run).await;
    let job = env.jobs.get(&env.db, &env.cx, compensate).await.unwrap();
    assert_eq!(job.queue, "v2_queue");
    assert_eq!(job.max_attempts, 9);

    // An older worker that serves the new queue still lacks the compensation step.
    env.jobs = Jobs::builder(env.clock.clone())
        .queue(QueueSpec::new("v2_queue", 2))
        .workflow(Arc::new(Flow::<Old>::new(old_script.clone())))
        .build()
        .unwrap();
    let now = env.clock.now();
    assert_eq!(
        queue_worker(&env, "v2_queue")
            .run_once()
            .await
            .unwrap()
            .snoozed,
        1
    );
    let snoozed = env.jobs.get(&env.db, &env.cx, compensate).await.unwrap();
    assert_eq!(snoozed.attempt, 0);
    assert_eq!(snoozed.run_at, plus(now, 60));
    assert_eq!(old_script.calls.load(Ordering::SeqCst), 0);

    env.jobs = newer;
    assert_eq!(drain(&env).await.completed, 1);
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["error"], "stop");
    assert!(!row["finished_at"].is_null());
    assert!(row["current_job_id"].is_null());
    assert_eq!(new_script.calls.load(Ordering::SeqCst), 1);
    assert_eq!(widget_count(&env).await, 1);
    assert_eq!(run_jobs(&env, run).await.len(), 2);
}

#[tokio::test]
async fn newer_binary_cancels_old_run_without_adding_its_compensation() {
    let mut env = setup::<Old>(Arc::new(Script::default())).await;
    let run = start::<Old>(&env, "complete").await;
    let script = Arc::new(Script::default());
    env.jobs = compensated_v2(&env, script.clone()).await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "stop")
        .await
        .unwrap();
    let row = run_row(&env, run).await;
    assert!(!row["finished_at"].is_null(), "{row}");
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["step"], "prepare");
    assert_eq!(row["seq"], 1);
    assert!(row["compensate"].is_null());
    assert!(row["current_job_id"].is_null());
    assert_eq!(run_jobs(&env, run).await.len(), 1);
    assert_eq!(worker(&env).run_once().await.unwrap().claimed, 0);
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
    assert_eq!(widget_count(&env).await, 0);
}

#[tokio::test]
async fn version_below_minimum_with_removed_step_fails_instead_of_snoozing() {
    struct RemovedPrepare;
    impl Definition for RemovedPrepare {
        const VERSION: u32 = 3;
        const MIN_VERSION: u32 = 2;
        const START: &'static str = "finish";
        const STEPS: &'static [&'static str] = &["finish"];
        const COMPENSATE: Option<&'static str> = None;
        fn queue(_: &str) -> &'static str {
            "default"
        }
    }
    let mut env = setup::<Old>(Arc::new(Script::default())).await;
    let run = start::<Old>(&env, "complete").await;
    let job = current(&env, run).await;
    let script = Arc::new(Script::default());
    env.jobs = Jobs::builder(env.clock.clone())
        .workflow(Arc::new(Flow::<RemovedPrepare>::new(script.clone())))
        .build()
        .unwrap();
    let report = worker(&env).run_once().await.unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "failed");
    assert_eq!(row["error"], "unsupported_version");
    assert_eq!(report.snoozed, 0);
    assert_eq!(report.completed, 1);
    assert!(!row["finished_at"].is_null());
    let records = records(&env, run).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["state"], "failed");
    assert_eq!(records[0]["error"], "unsupported_version");
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, job).await.unwrap().state,
        wrapt_jobs::JobState::Completed
    );
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
}
