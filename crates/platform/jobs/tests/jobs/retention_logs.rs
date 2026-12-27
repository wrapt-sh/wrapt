//! Retention of finished workflow runs with their steps and signals (retention plan D1, key
//! `jobs_workflow_run_days`). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query;
use support::fixtures::{WEnv, plus, wenv};
use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_jobs::retention::purge_logs;
use wrapt_testkit::system_ctx;

const DAY: i64 = 86_400;

fn config() -> RetentionConfig {
    RetentionConfig::approved()
}

async fn run(w: &WEnv, n: u128, state: &str, finished_days_ago: Option<i64>) -> Uuid {
    let id = Uuid::from_u128(n);
    let started = plus(w.clock(), -400 * DAY);
    let finished = finished_days_ago.map(|d| plus(w.clock(), -d * DAY));
    query(
        "INSERT INTO jobs.workflow_run (id, kind, version, subject_ref, state, step, seq, data, \
           actor, correlation_id, started_at, updated_at, finished_at) \
         VALUES ($1, 'fx.flow', 1, 'WG-1', $2, 'start', 1, '{}', '{}', gen_random_uuid(), $3, $3, $4)",
    )
    .bind(id)
    .bind(state)
    .bind(started)
    .bind(finished)
    .execute(w.admin())
    .await
    .unwrap();
    id
}

async fn step(w: &WEnv, run: Uuid, finished_days_ago: i64) {
    let at = plus(w.clock(), -finished_days_ago * DAY);
    query(
        "INSERT INTO jobs.workflow_step (run_id, seq, step, attempt, state, job_id, started_at, \
           finished_at) VALUES ($1, 1, 'start', 1, 'committed', gen_random_uuid(), $2, $2)",
    )
    .bind(run)
    .bind(at)
    .execute(w.admin())
    .await
    .unwrap();
}

async fn signal(w: &WEnv, run: Uuid, received_days_ago: i64) {
    let at = plus(w.clock(), -received_days_ago * DAY);
    query(
        "INSERT INTO jobs.workflow_signal (id, run_id, name, payload, actor, received_at) \
         VALUES (gen_random_uuid(), $1, 'go', '{}', '{}', $2)",
    )
    .bind(run)
    .bind(at)
    .execute(w.admin())
    .await
    .unwrap();
}

async fn runs(w: &WEnv) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM jobs.workflow_run ORDER BY id")
        .fetch_all(w.admin())
        .await
        .unwrap()
}

async fn count(w: &WEnv, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM jobs.{table}"
    )))
    .fetch_one(w.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn finished_runs_past_30_days_go_with_their_steps_and_signals() {
    let w = wenv().await;
    let cx = system_ctx(w.clock().clone());
    let old_done = run(&w, 1, "completed", Some(31)).await;
    let old_failed = run(&w, 2, "failed", Some(45)).await;
    let old_cancelled = run(&w, 3, "cancelled", Some(60)).await;
    for r in [old_done, old_failed, old_cancelled] {
        step(&w, r, 40).await;
        signal(&w, r, 40).await;
    }
    let young = run(&w, 4, "completed", Some(29)).await;
    step(&w, young, 29).await;
    signal(&w, young, 29).await;

    let report = purge_logs(&w.env.db, &cx, &config()).await.unwrap();
    assert_eq!(report.runs.deleted, 3, "{report:?}");
    assert_eq!(report.steps.deleted, 3, "{report:?}");
    assert_eq!(report.signals.deleted, 3, "{report:?}");
    assert_eq!(runs(&w).await, [young]);
    assert_eq!(count(&w, "workflow_step").await, 1);
    assert_eq!(count(&w, "workflow_signal").await, 1);
}

#[tokio::test]
async fn live_runs_stay_however_old() {
    let w = wenv().await;
    let cx = system_ctx(w.clock().clone());
    let running = run(&w, 1, "running", None).await;
    let waiting = run(&w, 2, "waiting", None).await;
    step(&w, running, 200).await;
    signal(&w, waiting, 200).await;
    // A live run must stay even if a bad row carries a finished_at.
    let odd = run(&w, 3, "waiting", Some(100)).await;

    let report = purge_logs(&w.env.db, &cx, &config()).await.unwrap();
    assert_eq!(report.runs.deleted, 0, "{report:?}");
    assert_eq!(runs(&w).await, [running, waiting, odd]);
    assert_eq!(count(&w, "workflow_step").await, 1);
    assert_eq!(count(&w, "workflow_signal").await, 1);
}

#[tokio::test]
async fn a_finished_run_keeps_a_signal_that_arrived_later_and_its_parent() {
    let w = wenv().await;
    let cx = system_ctx(w.clock().clone());
    let old = run(&w, 1, "completed", Some(50)).await;
    step(&w, old, 50).await;
    // A signal that reached the finished run 5 days ago is younger than the horizon: the run
    // stays until it has aged too (the foreign key forbids deleting the parent first).
    signal(&w, old, 5).await;

    let report = purge_logs(&w.env.db, &cx, &config()).await.unwrap();
    assert_eq!(report.runs.deleted, 0, "{report:?}");
    assert_eq!(runs(&w).await, [old]);
    assert_eq!(count(&w, "workflow_signal").await, 1);

    // Later, once the signal is past the horizon too, everything goes.
    support::fixtures::advance(w.clock(), 30 * DAY);
    let cx = system_ctx(w.clock().clone());
    purge_logs(&w.env.db, &cx, &config()).await.unwrap();
    assert!(runs(&w).await.is_empty());
    assert_eq!(count(&w, "workflow_step").await, 0);
    assert_eq!(count(&w, "workflow_signal").await, 0);
}

#[tokio::test]
async fn horizon_zero_keeps_everything() {
    let w = wenv().await;
    let cx = system_ctx(w.clock().clone());
    let old = run(&w, 1, "completed", Some(500)).await;
    step(&w, old, 500).await;
    signal(&w, old, 500).await;
    let cfg = RetentionConfig {
        jobs_workflow_run_days: 0,
        ..config()
    };
    let report = purge_logs(&w.env.db, &cx, &cfg).await.unwrap();
    assert!(report.runs.kept && report.steps.kept && report.signals.kept);
    assert_eq!(runs(&w).await, [old]);
    assert_eq!(count(&w, "workflow_step").await, 1);
    assert_eq!(count(&w, "workflow_signal").await, 1);
}

#[test]
fn the_kind_and_the_schedule_are_the_documented_ones() {
    let (spec, _) = wrapt_jobs::retention::retention_job(config());
    assert_eq!(
        (spec.kind, spec.queue),
        ("jobs.retention_logs", "maintenance")
    );
    let s = wrapt_jobs::retention::retention_schedule();
    assert_eq!(
        (s.name, s.kind),
        ("jobs.retention_logs", "jobs.retention_logs")
    );
    assert_eq!(s.cron, "47 3 * * *");
}
