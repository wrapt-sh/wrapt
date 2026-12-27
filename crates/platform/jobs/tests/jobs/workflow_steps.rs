//! SV9 T2.1, T2.5, T2.8 and transition coverage.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use support::workflows::*;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::{SignalId, StartOptions};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

#[tokio::test]
async fn goto_chain_commits_each_steps_widgets_record_and_data() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "chain").await;
    assert_eq!(drain(&env).await.completed, 3);
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "completed");
    assert_eq!(row["data"]["count"], 3);
    assert_eq!(row["seq"], 3);
    assert!(row["current_job_id"].is_null());
    assert!(!row["finished_at"].is_null());
    assert_eq!(widget_count(&env).await, 3);
    let records = records(&env, run).await;
    assert_eq!(records.len(), 3);
    for (i, record) in records.iter().enumerate() {
        assert_eq!(record["state"], "committed");
        assert_eq!(record["outcome"]["data"]["count"], i + 1);
        assert!(!record["applied_at"].is_null());
    }
    for job in run_jobs(&env, run).await {
        assert_eq!(job["actor"], row["actor"]);
        assert_eq!(job["correlation_id"], row["correlation_id"]);
    }
}

#[tokio::test]
async fn next_fail_finishes_with_its_error_and_commits_the_steps_write() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "fail").await;
    assert_eq!(worker(&env).run_once().await.unwrap().completed, 1);
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "failed");
    assert_eq!(row["error"], "x");
    assert!(!row["finished_at"].is_null());
    assert_eq!(widget_count(&env).await, 1);
}

#[tokio::test]
async fn model_rate_limit_snoozes_without_an_attempt_then_completes() {
    let model = Arc::new(RateLimitedModel::default());
    let script = Arc::new(Script {
        model: Some(model.clone()),
        ..Script::default()
    });
    let env = setup::<Engine>(script).await;
    let run = start::<Engine>(&env, "model").await;
    let at = env.clock.now();
    assert_eq!(worker(&env).run_once().await.unwrap().snoozed, 1);
    let jobs = run_jobs(&env, run).await;
    assert_eq!(jobs[0]["attempt"], 0);
    assert_eq!(jobs[0]["state"], "available");
    assert_eq!(widget_count(&env).await, 0);
    assert_eq!(drain(&env).await.completed, 1);
    assert_eq!(env.clock.now(), plus(at, 30));
    assert_eq!(run_row(&env, run).await["state"], "completed");
    assert_eq!(model.0.load(Ordering::SeqCst), 2);
    assert_eq!(run_jobs(&env, run).await[0]["attempt"], 1);
}

#[tokio::test]
async fn step_context_has_stable_key_run_actor_correlation_and_version() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "complete").await;
    drain(&env).await;
    let row = run_row(&env, run).await;
    let identity = &row["data"]["identity"];
    assert_eq!(identity["key"], format!("{run}:prepare:1"));
    assert_eq!(identity["actor"], json!(env.cx.actor()));
    assert_eq!(identity["correlation_id"], json!(env.cx.correlation_id()));
    assert_eq!(identity["version"], 1);
    assert_eq!(identity["seq"], 1);
    assert_eq!(identity["attempt"], 1);
    assert_eq!(identity["kind"], "widgets.workflow");
    assert_eq!(identity["subject_ref"], "W-1");
}

#[tokio::test]
async fn sleep_and_await_store_resolved_jobs_and_resume_without_a_definition() {
    for mode in ["sleep", "await"] {
        let env = setup::<Engine>(Arc::new(Script::default())).await;
        let run = start::<Engine>(&env, mode).await;
        let now = env.clock.now();
        worker(&env).run_once().await.unwrap();
        let row = run_row(&env, run).await;
        assert_eq!(row["state"], "waiting");
        assert_eq!(row["seq"], 2);
        assert_eq!(
            row["wake_at"]
                .as_str()
                .unwrap()
                .parse::<wrapt_core::time::Timestamp>()
                .unwrap(),
            plus(now, 30)
        );
        if mode == "await" {
            assert_eq!(row["waiting_for"], "review.decided");
            assert_eq!(row["timeout_step"], "third");
            assert_eq!(row["resume"], finish_job("default", 3)[0]);
        }
        let report = drain_until_idle(&env.jobs, &env.db, DrainOptions::new())
            .await
            .unwrap();
        assert_eq!(report.pending.len(), 1);
        drain(&env).await;
        let row = run_row(&env, run).await;
        assert_eq!(row["state"], "completed");
        for field in ["waiting_for", "timeout_step", "wake_at", "resume"] {
            assert!(row[field].is_null());
        }
        assert!(row["data"]["signal"].is_null());
    }
}

#[tokio::test]
async fn await_consumes_oldest_early_signal_and_step_loads_only_its_consumed_seq() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "await").await;
    for (name, value) in [
        ("unrelated", 0),
        ("review.decided", 1),
        ("review.decided", 2),
    ] {
        sqlx::query("INSERT INTO jobs.workflow_signal (id,run_id,name,payload,actor,received_at) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(SignalId::new().as_uuid()).bind(run.as_uuid()).bind(name).bind(json!(value))
            .bind(json!(env.cx.actor())).bind(env.clock.now()).execute(env.test.admin()).await.unwrap();
    }
    worker(&env).run_once().await.unwrap();
    let row = run_row(&env, run).await;
    assert_eq!(row["state"], "running");
    assert_eq!(row["step"], "finish");
    assert!(row["resume"].is_null());
    assert_eq!(run_jobs(&env, run).await.len(), 2);
    drain(&env).await;
    assert_eq!(run_row(&env, run).await["data"]["signal"], 1);
    let seqs: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT consumed_seq FROM jobs.workflow_signal ORDER BY received_at, id",
    )
    .fetch_all(env.test.admin())
    .await
    .unwrap();
    assert_eq!(seqs, vec![None, Some(2), None]);
}

#[tokio::test]
async fn completion_cancels_pending_deadline_and_begin_enforces_expired_deadline() {
    for offset in [100, 0] {
        let script = Arc::new(Script::default());
        let env = setup::<Engine>(script.clone()).await;
        let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
        let run = env
            .jobs
            .workflows()
            .start_with::<Flow<Engine>>(
                &mut tx,
                "W-1",
                &json!({}),
                StartOptions {
                    deadline: Some(plus(env.clock.now(), offset)),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        // Serve the step alone: the deadline handler belongs to G3.
        let deadline_id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM jobs.job WHERE kind='jobs.workflow_deadline'")
                .fetch_one(env.test.admin())
                .await
                .unwrap();
        sqlx::query("UPDATE jobs.job SET run_at=$2 WHERE id=$1")
            .bind(deadline_id)
            .bind(plus(env.clock.now(), 200))
            .execute(env.test.admin())
            .await
            .unwrap();
        worker(&env).run_once().await.unwrap();
        let row = run_row(&env, run).await;
        assert_eq!(
            row["state"],
            if offset == 0 { "failed" } else { "completed" }
        );
        if offset == 0 {
            assert_eq!(row["error"], "deadline_exceeded");
        }
        assert_eq!(
            script.calls.load(Ordering::SeqCst),
            usize::from(offset != 0)
        );
        let state: String = sqlx::query_scalar("SELECT state FROM jobs.job WHERE id=$1")
            .bind(deadline_id)
            .fetch_one(env.test.admin())
            .await
            .unwrap();
        assert_eq!(state, "cancelled");
    }
}
