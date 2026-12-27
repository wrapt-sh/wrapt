//! SV9 T3.8: wall-clock deadlines cut off waits, retries, snoozes and running steps.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::json;
use support::Env;
use support::workflows::*;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{JobId, JobState, RunId, StartOptions, WorkerConfig};
use wrapt_testkit::jobs::RevokedGrants;

/// Isolates step jobs from the deadline's default queue.
struct Timed;
impl Definition for Timed {
    const VERSION: u32 = 1;
    const MIN_VERSION: u32 = 1;
    const STEPS: &'static [&'static str] = Engine::STEPS;
    const COMPENSATE: Option<&'static str> = None;
    const TIMEOUT: std::time::Duration = Engine::TIMEOUT;
    const MAX_ATTEMPTS: u32 = 3;
    fn queue(_: &str) -> &'static str {
        "media"
    }
    fn max_attempts(_: &str) -> u32 {
        Self::MAX_ATTEMPTS
    }
}

async fn start_deadline<D: Definition>(env: &Env, mode: &str, deadline: Timestamp) -> RunId {
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let run = env
        .jobs
        .workflows()
        .start_with::<Flow<D>>(
            &mut tx,
            "W-1",
            &json!({"mode":mode}),
            StartOptions {
                deadline: Some(deadline),
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    run
}

async fn deadline_job(env: &Env, run: RunId) -> JobId {
    let rows = run_jobs(env, run).await;
    serde_json::from_value(
        rows.iter()
            .find(|row| row["kind"] == "jobs.workflow_deadline")
            .unwrap()["id"]
            .clone(),
    )
    .unwrap()
}

async fn assert_deadline(env: &Env, run: RunId, seq: i64) {
    let row = run_row(env, run).await;
    assert_eq!(row["state"], "failed");
    assert_eq!(row["error"], "deadline_exceeded");
    assert_eq!(row["seq"], seq);
    assert_eq!(
        row["finished_at"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap(),
        env.clock.now()
    );
    for field in [
        "current_job_id",
        "waiting_for",
        "timeout_step",
        "wake_at",
        "resume",
    ] {
        assert!(row[field].is_null(), "{field}: {row}");
    }
    let records = records(env, run).await;
    let fence = records.iter().find(|row| row["seq"] == seq).unwrap();
    assert_eq!(fence["state"], "failed");
    assert_eq!(fence["attempt"], 0);
    assert_eq!(fence["error"], "deadline_exceeded");
}

#[tokio::test]
async fn deadline_fails_sleeping_and_awaiting_runs_and_cancels_their_timers() {
    for mode in ["sleep", "await"] {
        let env = setup::<Timed>(Arc::new(Script::default())).await;
        let deadline = plus(env.clock.now(), 5);
        let run = start_deadline::<Timed>(&env, mode, deadline).await;
        assert_eq!(
            queue_worker(&env, "media")
                .run_once()
                .await
                .unwrap()
                .completed,
            1
        );
        assert_eq!(run_row(&env, run).await["state"], "waiting");
        let timer = current(&env, run).await;
        env.clock.set(deadline);
        assert_eq!(
            queue_worker(&env, "default")
                .run_once()
                .await
                .unwrap()
                .completed,
            1
        );
        assert_deadline(&env, run, 2).await;
        assert_eq!(
            env.jobs.get(&env.db, &env.cx, timer).await.unwrap().state,
            JobState::Cancelled
        );
        assert_eq!(
            queue_worker(&env, "media")
                .run_once()
                .await
                .unwrap()
                .claimed,
            0
        );
        assert_eq!(widget_count(&env).await, 1);
    }
}

#[tokio::test]
async fn deadline_cuts_off_retry_backoff_and_later_retry_is_stale() {
    let script = Arc::new(Script::default());
    let env = setup::<Timed>(script.clone()).await;
    let deadline = plus(env.clock.now(), 1);
    let run = start_deadline::<Timed>(&env, "exhaust", deadline).await;
    let job = current(&env, run).await;
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .retried,
        1
    );
    let retry = env.jobs.get(&env.db, &env.cx, job).await.unwrap();
    assert_eq!(retry.state, JobState::Retryable);
    assert!(retry.run_at > deadline);
    env.clock.set(deadline);
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_deadline(&env, run, 1).await;
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, job).await.unwrap().state,
        JobState::Cancelled
    );
    let before = run_row(&env, run).await;
    env.clock.set(retry.run_at);
    env.jobs.retry(&env.db, &env.cx, job).await.unwrap();
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(run_row(&env, run).await, before);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert_eq!(widget_count(&env).await, 0);
}

#[tokio::test]
async fn deadline_cuts_off_provider_snooze_and_later_attempt_is_stale() {
    let script = Arc::new(Script::default());
    let env = setup::<Timed>(script.clone()).await;
    let deadline = plus(env.clock.now(), 1);
    let run = start_deadline::<Timed>(&env, "snooze", deadline).await;
    let job = current(&env, run).await;
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .snoozed,
        1
    );
    let snoozed = env.jobs.get(&env.db, &env.cx, job).await.unwrap();
    assert_eq!(snoozed.attempt, 0);
    assert!(snoozed.run_at > deadline);
    env.clock.set(deadline);
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_deadline(&env, run, 1).await;
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, job).await.unwrap().state,
        JobState::Cancelled
    );
    let before = run_row(&env, run).await;
    env.clock.set(snoozed.run_at);
    env.jobs.retry(&env.db, &env.cx, job).await.unwrap();
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(run_row(&env, run).await, before);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert_eq!(widget_count(&env).await, 0);
}

#[tokio::test]
async fn deadline_on_second_worker_fences_running_steps_writes_before_heartbeat() {
    let gate = Arc::new(Gate::default());
    let script = Arc::new(Script {
        gate: Some(gate.clone()),
        ..Script::default()
    });
    let env = setup::<Timed>(script.clone()).await;
    let deadline = plus(env.clock.now(), 5);
    let run = start_deadline::<Timed>(&env, "complete", deadline).await;
    let job = current(&env, run).await;
    let step_worker = queue_worker(&env, "media");
    let task = tokio::spawn(async move { step_worker.run_once().await });
    entered(&gate).await;
    env.clock.set(deadline);
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_deadline(&env, run, 1).await;
    let running = env.jobs.get(&env.db, &env.cx, job).await.unwrap();
    assert_eq!(running.state, JobState::Running);
    assert!(running.cancel_requested);
    assert_eq!(widget_count(&env).await, 0);
    let before = run_row(&env, run).await;
    gate.release.notify_one();
    assert_eq!(task.await.unwrap().unwrap().completed, 1);
    assert_eq!(run_row(&env, run).await, before);
    assert_eq!(widget_count(&env).await, 0);
    assert_eq!(records(&env, run).await.len(), 1);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn step_beginning_at_or_after_deadline_fails_without_running_body() {
    for elapsed in [5, 6] {
        let script = Arc::new(Script::default());
        let env = setup::<Timed>(script.clone()).await;
        let now = env.clock.now();
        let run = start_deadline::<Timed>(&env, "complete", plus(now, 5)).await;
        let deadline = deadline_job(&env, run).await;
        env.clock.set(plus(now, elapsed));
        assert_eq!(
            queue_worker(&env, "media")
                .run_once()
                .await
                .unwrap()
                .completed,
            1
        );
        assert_deadline(&env, run, 1).await;
        assert_eq!(script.calls.load(Ordering::SeqCst), 0);
        assert_eq!(widget_count(&env).await, 0);
        assert_eq!(
            env.jobs
                .get(&env.db, &env.cx, deadline)
                .await
                .unwrap()
                .state,
            JobState::Cancelled
        );
    }
}

#[tokio::test]
async fn completing_before_deadline_cancels_deadline_and_redelivery_changes_nothing() {
    let env = setup::<Timed>(Arc::new(Script::default())).await;
    let at = plus(env.clock.now(), 5);
    let run = start_deadline::<Timed>(&env, "complete", at).await;
    let deadline = deadline_job(&env, run).await;
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    let before = run_row(&env, run).await;
    assert_eq!(before["state"], "completed");
    assert_eq!(
        env.jobs
            .get(&env.db, &env.cx, deadline)
            .await
            .unwrap()
            .state,
        JobState::Cancelled
    );
    env.clock.set(at);
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .claimed,
        0
    );
    // Explicit redelivery exercises the handler's finished-run guard.
    env.jobs.retry(&env.db, &env.cx, deadline).await.unwrap();
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(run_row(&env, run).await, before);
    assert_eq!(records(&env, run).await.len(), 1);
}

#[tokio::test]
async fn deadline_does_not_apply_to_cancelled_runs_compensation() {
    struct Compensating;
    impl Definition for Compensating {
        const VERSION: u32 = 1;
        const MIN_VERSION: u32 = 1;
        const COMPENSATE: Option<&'static str> = Some("undo");
        fn queue(step: &str) -> &'static str {
            if step == "undo" { "llm" } else { "media" }
        }
    }
    let env = setup::<Compensating>(Arc::new(Script::default())).await;
    let at = plus(env.clock.now(), 5);
    let run = start_deadline::<Compensating>(&env, "complete", at).await;
    let deadline = deadline_job(&env, run).await;
    env.jobs
        .workflows()
        .cancel(&env.db, &env.cx, run, "owner stopped")
        .await
        .unwrap();
    let before = run_row(&env, run).await;
    assert!(before["finished_at"].is_null());
    assert_eq!(before["step"], "undo");
    env.clock.set(at);
    env.jobs.retry(&env.db, &env.cx, deadline).await.unwrap();
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(run_row(&env, run).await, before);
    assert_eq!(records(&env, run).await.len(), 1);
    assert_eq!(
        queue_worker(&env, "llm")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "cancelled");
    assert_eq!(row["error"], "owner stopped");
    assert!(!row["finished_at"].is_null());
}

#[tokio::test]
async fn deadline_applies_committed_completion_before_recovery() {
    let script = Arc::new(Script::default());
    let env = setup::<Timed>(script.clone()).await;
    let at = plus(env.clock.now(), 5);
    let run = start_deadline::<Timed>(&env, "complete", at).await;
    committed(&env, run, json!("Complete"), json!([])).await;
    assert!(records(&env, run).await[0]["applied_at"].is_null());

    env.clock.set(at);
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["data"], json!({"mode":"complete","recovered":true}));
    assert!(row["error"].is_null());
    assert!(!row["finished_at"].is_null());
    let records = records(&env, run).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["state"], "committed");
    assert!(!records[0]["applied_at"].is_null());
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .claimed,
        0
    );
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn deadline_applies_committed_goto_then_fences_and_cancels_next_step() {
    let script = Arc::new(Script::default());
    let env = setup::<Timed>(script.clone()).await;
    let at = plus(env.clock.now(), 5);
    let run = start_deadline::<Timed>(&env, "chain", at).await;
    committed(&env, run, json!({"Goto":"finish"}), finish_job("media", 3)).await;
    assert!(records(&env, run).await[0]["applied_at"].is_null());

    env.clock.set(at);
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(
        run_row(&env, run).await["data"],
        json!({"mode":"complete","recovered":true})
    );
    assert_deadline(&env, run, 2).await;
    let records = records(&env, run).await;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["state"], "committed");
    assert!(!records[0]["applied_at"].is_null());
    let jobs = run_jobs(&env, run).await;
    let next = jobs.iter().find(|job| job["step"] == "finish").unwrap();
    assert_eq!(next["state"], "cancelled");
    assert_eq!(next["attempt"], 0);
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .claimed,
        0
    );
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
    assert_eq!(widget_count(&env).await, 0);
}

#[tokio::test]
async fn deadline_is_enforced_after_run_actors_grant_is_revoked() {
    let script = Arc::new(Script::default());
    let mut env = setup::<Timed>(script.clone()).await;
    let (cx, grant) = agent_context(env.clock.clone());
    env.cx = cx;
    let at = plus(env.clock.now(), 5);
    let run = start_deadline::<Timed>(&env, "sleep", at).await;
    queue_worker(&env, "media").run_once().await.unwrap();
    assert_eq!(run_row(&env, run).await["state"], "waiting");
    let timer = current(&env, run).await;
    let deadline = deadline_job(&env, run).await;
    env.clock.set(at);
    let guarded = env.jobs.worker(
        env.db.clone(),
        support::system_cx(env.clock.clone()),
        Arc::new(RevokedGrants::new([grant])),
        WorkerConfig {
            queues: vec!["default".into()],
            local_concurrency: 1,
            ..WorkerConfig::default()
        },
    );
    guarded.run_once().await.unwrap();
    assert_deadline(&env, run, 2).await;
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, timer).await.unwrap().state,
        JobState::Cancelled
    );
    let deadline = env.jobs.get(&env.db, &env.cx, deadline).await.unwrap();
    assert_eq!(deadline.state, JobState::Completed);
    assert_eq!(
        deadline.actor,
        json!(wrapt_core::Ctx::system("workflows", env.clock.clone()).actor())
    );
    assert_eq!(deadline.correlation_id, env.cx.correlation_id());
    assert_eq!(run_row(&env, run).await["actor"], json!(env.cx.actor()));
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
}
