//! SV9 T3.1-T3.6: durable waits, transactional signals and both signal/timer race orders.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use support::Env;
use support::workflows::*;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Schema, Tx};
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{
    ActorGuard, ActorRejection, JobActor, JobState, JobsError, MAX_ARGS_BYTES, RunId, WorkerConfig,
};
use wrapt_testkit::jobs::{
    DrainOptions, RevokedGrants, TrustedActors, drain_until_idle, jobs_of_kind,
};

const NAME: &str = "review.decided";

/// Keeps the timer on a separate queue so a delivery cannot run it accidentally.
struct Waits;
impl Definition for Waits {
    const VERSION: u32 = 1;
    const MIN_VERSION: u32 = 1;
    const STEPS: &'static [&'static str] = Engine::STEPS;
    const COMPENSATE: Option<&'static str> = None;
    fn queue(step: &str) -> &'static str {
        if step == "third" { "media" } else { "default" }
    }
}

async fn no_clock(env: &Env) {
    drain_until_idle(&env.jobs, &env.db, DrainOptions::new())
        .await
        .unwrap();
}

fn timestamp(value: &Value) -> Timestamp {
    value.as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn sleep_stays_waiting_without_clock_and_resumes_at_wake_at() {
    let script = Arc::new(Script::default());
    let env = setup::<Engine>(script.clone()).await;
    let now = env.clock.now();
    let run = start::<Engine>(&env, "sleep").await;
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "waiting");
    assert_eq!(timestamp(&row["wake_at"]), plus(now, 30));
    assert!(row["waiting_for"].is_null());
    assert!(row["resume"].is_null());
    no_clock(&env).await;
    assert_eq!(run_row(&env, run).await, row);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    env.clock.set(plus(now, 30));
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    assert_eq!(run_row(&env, run).await["state"], "completed");
    assert_eq!(script.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn await_signal_is_transactional_consumes_oldest_and_cancels_pending_timer() {
    for timer_state in ["available", "retryable"] {
        let env = setup::<Waits>(Arc::new(Script::default())).await;
        let run = start::<Waits>(&env, "await").await;
        queue_worker(&env, "default").run_once().await.unwrap();
        let waiting = run_row(&env, run).await;
        assert_eq!(waiting["state"], "waiting");
        assert_eq!(waiting["waiting_for"], NAME);
        assert_eq!(waiting["timeout_step"], "third");
        assert_eq!(waiting["resume"]["step"], "finish");
        assert_eq!(waiting["resume"]["queue"], "default");
        let timer = current(&env, run).await;
        sqlx::query("UPDATE jobs.job SET state=$2 WHERE id=$1")
            .bind(timer.as_uuid())
            .bind(timer_state)
            .execute(env.test.admin())
            .await
            .unwrap();
        let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
        let rolled_back = env
            .jobs
            .workflows()
            .signal(&mut tx, run, NAME, &json!({"choice":"rollback"}))
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        no_clock(&env).await;
        assert_eq!(run_row(&env, run).await, waiting);
        assert!(signals(&env, run).await.is_empty());
        assert!(
            jobs_of_kind(&env.jobs, &env.db, "jobs.workflow_signal")
                .await
                .unwrap()
                .is_empty()
        );

        let first = signal(&env, run, NAME, &json!({"choice":"oldest"})).await;
        env.clock.set(plus(env.clock.now(), 1));
        let second = signal(&env, run, NAME, &json!({"choice":"newest"})).await;
        assert_ne!(first, rolled_back);
        // Deliberately deliver the newest notification first. Selection is by the oldest
        // unconsumed signal of this name, not by the notification's signal_id.
        sqlx::query("UPDATE jobs.job SET priority=0 WHERE kind='jobs.workflow_signal' AND args->>'signal_id'=$1")
            .bind(second.to_string()).execute(env.test.admin()).await.unwrap();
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
        assert_ne!(current(&env, run).await, timer);
        for field in ["waiting_for", "timeout_step", "wake_at", "resume"] {
            assert!(row[field].is_null(), "{field}: {row}");
        }
        assert_eq!(
            env.jobs.get(&env.db, &env.cx, timer).await.unwrap().state,
            JobState::Cancelled
        );
        let rows = signals(&env, run).await;
        assert_eq!(rows[0]["id"], json!(first));
        assert_eq!(rows[0]["consumed_seq"], 2);
        assert_eq!(timestamp(&rows[0]["consumed_at"]), env.clock.now());
        assert!(rows[1]["consumed_at"].is_null());
        no_clock(&env).await;
        let row = run_row(&env, run).await;
        assert_eq!(row["state"], "completed");
        assert_eq!(row["data"]["signal"], json!({"choice":"oldest"}));
        assert_eq!(signals(&env, run).await, rows);
        assert_eq!(widget_count(&env).await, 2);
    }
}

#[tokio::test]
async fn early_signal_is_consumed_by_await_and_later_delivery_is_a_noop() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "await").await;
    signal(&env, run, NAME, &json!({"approved":true})).await;
    // One claim per round: the older step job enters Await before delivery is run.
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
    assert_eq!(row["step"], "finish");
    assert_eq!(row["seq"], 2);
    assert!(row["waiting_for"].is_null());
    assert_eq!(signals(&env, run).await[0]["consumed_seq"], 2);
    assert_eq!(run_jobs(&env, run).await.len(), 2);
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(run_row(&env, run).await, row);
    no_clock(&env).await;
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["data"]["signal"], json!({"approved":true}));
    assert_eq!(widget_count(&env).await, 2);
}

#[tokio::test]
async fn timeout_runs_without_signal_and_late_signal_remains_unconsumed() {
    let env = setup::<Waits>(Arc::new(Script::default())).await;
    let run = start::<Waits>(&env, "await").await;
    queue_worker(&env, "default").run_once().await.unwrap();
    env.clock.set(plus(env.clock.now(), 31));
    assert_eq!(
        queue_worker(&env, "media")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["step"], "third");
    assert!(row["data"]["signal"].is_null());
    signal(&env, run, NAME, &json!({"approved":true})).await;
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(run_row(&env, run).await, row);
    assert!(signals(&env, run).await[0]["consumed_at"].is_null());
    assert_eq!(widget_count(&env).await, 2);
}

/// Blocks after the worker claims its timer, before the workflow handler's Begin transaction.
struct BeforeBegin(Arc<Gate>);
impl ActorGuard for BeforeBegin {
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>> {
        Box::pin(async move {
            self.0.entered.notify_one();
            self.0.release.notified().await;
            TrustedActors.context(job).await
        })
    }
}

#[tokio::test]
async fn delivery_before_claimed_timers_begin_makes_timer_stale() {
    let script = Arc::new(Script::default());
    let env = setup::<Waits>(script.clone()).await;
    let run = start::<Waits>(&env, "await").await;
    queue_worker(&env, "default").run_once().await.unwrap();
    let timer = current(&env, run).await;
    env.clock.set(plus(env.clock.now(), 30));
    let gate = Arc::new(Gate::default());
    let timer_worker = env.jobs.worker(
        env.db.clone(),
        support::system_cx(env.clock.clone()),
        Arc::new(BeforeBegin(gate.clone())),
        WorkerConfig {
            queues: vec!["media".into()],
            ..WorkerConfig::default()
        },
    );
    let task = tokio::spawn(async move { timer_worker.run_once().await });
    entered(&gate).await;
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, timer).await.unwrap().state,
        JobState::Running
    );
    signal(&env, run, NAME, &json!({"approved":true})).await;
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    let resumed = run_row(&env, run).await;
    assert_eq!(resumed["state"], "running");
    assert_ne!(current(&env, run).await, timer);
    gate.release.notify_one();
    assert_eq!(task.await.unwrap().unwrap().completed, 1);
    assert_eq!(run_row(&env, run).await, resumed);
    no_clock(&env).await;
    assert_eq!(run_row(&env, run).await["state"], "completed");
    assert_eq!(run_row(&env, run).await["step"], "finish");
    assert_eq!(script.calls.load(Ordering::SeqCst), 2);
    assert_eq!(widget_count(&env).await, 2);
    assert_eq!(records(&env, run).await.len(), 2);
}

#[tokio::test]
async fn timers_begin_before_delivery_keeps_signal_unconsumed() {
    let gate = Arc::new(Gate::default());
    let script = Arc::new(Script {
        gate: Some(gate.clone()),
        gate_step: Some("third"),
        ..Script::default()
    });
    let env = setup::<Waits>(script.clone()).await;
    let run = start::<Waits>(&env, "await").await;
    queue_worker(&env, "default").run_once().await.unwrap();
    env.clock.set(plus(env.clock.now(), 30));
    let timer_worker = queue_worker(&env, "media");
    let task = tokio::spawn(async move { timer_worker.run_once().await });
    entered(&gate).await;
    let begun = run_row(&env, run).await;
    assert_eq!(begun["state"], "running");
    assert_eq!(begun["step"], "third");
    signal(&env, run, NAME, &json!({"approved":true})).await;
    assert_eq!(
        queue_worker(&env, "default")
            .run_once()
            .await
            .unwrap()
            .completed,
        1
    );
    assert_eq!(run_row(&env, run).await, begun);
    assert!(signals(&env, run).await[0]["consumed_at"].is_null());
    gate.release.notify_one();
    assert_eq!(task.await.unwrap().unwrap().completed, 1);
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["step"], "third");
    assert!(row["data"]["signal"].is_null());
    assert_eq!(script.calls.load(Ordering::SeqCst), 2);
    assert_eq!(widget_count(&env).await, 2);
    assert_eq!(records(&env, run).await.len(), 2);
}

#[tokio::test]
async fn unknown_run_returns_not_found_and_callers_transaction_still_commits() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    wrapt_fixture_widgets::insert(&mut tx, "before signal", None, env.clock.now())
        .await
        .unwrap();
    let error = env
        .jobs
        .workflows()
        .signal(&mut tx, RunId::new(), NAME, &json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, JobsError::NotFound), "{error}");
    wrapt_fixture_widgets::insert(&mut tx, "after signal", None, env.clock.now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(widget_count(&env).await, 2);
    assert!(
        jobs_of_kind(&env.jobs, &env.db, "jobs.workflow_signal")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn signal_validates_names_and_payload_bytes_without_aborting_transaction() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "await").await;
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    let long = "a".repeat(101);
    for name in [
        "",
        "Review.decided",
        "a..b",
        ".a",
        "a.",
        "a-b",
        "a b",
        "1a",
        "a.2b",
        "é",
        "a\n",
        &long,
    ] {
        let error = env
            .jobs
            .workflows()
            .signal(&mut tx, run, name, &json!({}))
            .await
            .unwrap_err();
        assert!(matches!(error, JobsError::Invalid(_)), "{name:?}: {error}");
    }
    let error = env
        .jobs
        .workflows()
        .signal(&mut tx, run, NAME, &"x".repeat(MAX_ARGS_BYTES - 1))
        .await
        .unwrap_err();
    assert!(matches!(error, JobsError::Invalid(_)));
    // A JSON string's two quotes count toward the 64 KiB limit.
    let boundary = "x".repeat(MAX_ARGS_BYTES - 2);
    env.jobs
        .workflows()
        .signal(&mut tx, run, &"a".repeat(100), &boundary)
        .await
        .unwrap();
    for name in ["a", "a0_b.c_d1"] {
        env.jobs
            .workflows()
            .signal(&mut tx, run, name, &json!(null))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(signals(&env, run).await.len(), 3);
    assert_eq!(
        jobs_of_kind(&env.jobs, &env.db, "jobs.workflow_signal")
            .await
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn another_module_can_signal_with_its_actor_and_system_delivery_has_no_run_link() {
    let env = setup::<Waits>(Arc::new(Script::default())).await;
    let run = start::<Waits>(&env, "await").await;
    queue_worker(&env, "default").run_once().await.unwrap();
    let caller = wrapt_testkit::user_ctx(env.clock.clone());
    let mut tx = Tx::begin(&env.db, Schema::new("tasks"), &caller)
        .await
        .unwrap();
    let now = env.clock.now();
    let id = env
        .jobs
        .workflows()
        .signal(&mut tx, run, NAME, &json!({"approved":true}))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let rows = signals(&env, run).await;
    assert_eq!(rows[0]["id"], json!(id));
    assert_eq!(rows[0]["actor"], json!(caller.actor()));
    assert_eq!(timestamp(&rows[0]["received_at"]), now);
    let delivery = jobs_of_kind(&env.jobs, &env.db, "jobs.workflow_signal")
        .await
        .unwrap();
    assert_eq!(delivery.len(), 1);
    assert_eq!(delivery[0].queue, "default");
    assert_eq!(delivery[0].args, json!({"run_id":run,"signal_id":id}));
    assert_eq!(
        delivery[0].actor,
        json!(Ctx::system("workflows", env.clock.clone()).actor())
    );
    assert_eq!(delivery[0].correlation_id, caller.correlation_id());
    let linked: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT workflow_run_id FROM jobs.job WHERE id=$1")
            .bind(delivery[0].id.as_uuid())
            .fetch_one(env.test.admin())
            .await
            .unwrap();
    assert_eq!(linked, None);
    queue_worker(&env, "default").run_once().await.unwrap();
    let resumed = env
        .jobs
        .get(&env.db, &env.cx, current(&env, run).await)
        .await
        .unwrap();
    assert_eq!(resumed.actor, json!(env.cx.actor()));
    assert_eq!(resumed.correlation_id, env.cx.correlation_id());
    no_clock(&env).await;
    assert_eq!(run_row(&env, run).await["state"], "completed");
}

#[tokio::test]
async fn revoked_actors_cannot_block_signal_delivery_but_still_cannot_run_steps() {
    let script = Arc::new(Script::default());
    let mut env = setup::<Waits>(script.clone()).await;
    let (run_cx, run_grant) = agent_context(env.clock.clone());
    env.cx = run_cx;
    let run = start::<Waits>(&env, "await").await;
    queue_worker(&env, "default").run_once().await.unwrap();
    let timer = current(&env, run).await;
    let (caller, signal_grant) = agent_context(env.clock.clone());
    let mut tx = Tx::begin(&env.db, WIDGETS, &caller).await.unwrap();
    let id = env
        .jobs
        .workflows()
        .signal(&mut tx, run, NAME, &json!({"approved":true}))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let guarded = env.jobs.worker(
        env.db.clone(),
        support::system_cx(env.clock.clone()),
        Arc::new(RevokedGrants::new([run_grant, signal_grant])),
        WorkerConfig {
            queues: vec!["default".into()],
            local_concurrency: 1,
            ..WorkerConfig::default()
        },
    );
    guarded.run_once().await.unwrap();
    let signals = signals(&env, run).await;
    assert_eq!(signals[0]["consumed_seq"], 2);
    assert_eq!(signals[0]["id"], json!(id));
    assert_eq!(signals[0]["actor"], json!(caller.actor()));
    assert_eq!(timestamp(&signals[0]["consumed_at"]), env.clock.now());
    assert_eq!(
        env.jobs.get(&env.db, &env.cx, timer).await.unwrap().state,
        JobState::Cancelled
    );
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "running");
    assert_eq!(row["step"], "finish");
    let then = current(&env, run).await;
    let step = env.jobs.get(&env.db, &env.cx, then).await.unwrap();
    assert_eq!(step.actor, json!(env.cx.actor()));
    let delivery = jobs_of_kind(&env.jobs, &env.db, "jobs.workflow_signal")
        .await
        .unwrap();
    assert_eq!(delivery[0].state, JobState::Completed);
    assert_eq!(
        delivery[0].actor,
        json!(Ctx::system("workflows", env.clock.clone()).actor())
    );
    assert_eq!(delivery[0].correlation_id, caller.correlation_id());

    assert_eq!(guarded.run_once().await.unwrap().discarded, 1);
    let step = env.jobs.get(&env.db, &env.cx, then).await.unwrap();
    assert_eq!(step.state, JobState::Discarded);
    assert_eq!(step.errors[0]["code"], "grant_revoked");
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "failed");
    assert!(row["error"].as_str().unwrap().starts_with("grant_revoked:"));
    assert!(!row["finished_at"].is_null());
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert_eq!(widget_count(&env).await, 1);
}
