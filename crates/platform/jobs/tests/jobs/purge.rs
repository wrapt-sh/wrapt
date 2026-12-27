//! The `jobs.purge` retention job (plan D10, T9).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use sqlx::query;
use support::fixtures::{Guard, WEnv, fast, wenv_with};
use wrapt_jobs::purge::{purge_job, purge_schedule};
use wrapt_jobs::{JobDraft, Jobs, Misfire, Overlap, WorkerConfig};

const DAY: i64 = 86_400;

/// A worker that serves only the purge's queue, so the kept `available` rows stay untouched.
fn only_maintenance() -> WorkerConfig {
    WorkerConfig {
        queues: vec!["maintenance".to_owned()],
        ..fast()
    }
}

async fn env() -> WEnv {
    wenv_with(|b| {
        let (spec, handler) = purge_job();
        b.job_kind(spec, handler).schedule(purge_schedule())
    })
    .await
}

/// Inserts `n` jobs in `state` that finished `days` days ago.
async fn finished(w: &WEnv, state: &str, days: i64, n: i64) {
    let at = support::fixtures::plus(w.clock(), -days * DAY);
    query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, max_attempts, run_at, \
           actor, correlation_id, created_at, updated_at, finished_at) \
         SELECT gen_random_uuid(), 'default', 'fx.ok', '{}', $1, 1, 3, $2, '{}', \
           gen_random_uuid(), $2, $2, $2 FROM generate_series(1, $3)",
    )
    .bind(state)
    .bind(at)
    .bind(n)
    .execute(w.admin())
    .await
    .unwrap();
}

async fn count(w: &WEnv, state: &str, days_ago: i64) -> i64 {
    let at = support::fixtures::plus(w.clock(), -days_ago * DAY);
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE state = $1 AND finished_at = $2 AND kind = 'fx.ok'",
    )
    .bind(state)
    .bind(at)
    .fetch_one(w.admin())
    .await
    .unwrap()
}

#[test]
fn the_kind_and_the_schedule_are_the_documented_ones() {
    let (spec, _) = purge_job();
    assert_eq!((spec.kind, spec.queue), ("jobs.purge", "maintenance"));
    let s = purge_schedule();
    assert_eq!(
        (s.name, s.kind, s.cron, s.timezone),
        ("jobs.purge", "jobs.purge", "17 3 * * *", "UTC")
    );
    assert_eq!((s.misfire, s.overlap), (Misfire::RunOnce, Overlap::Skip));
    assert_eq!(s.queue, None);
}

#[tokio::test]
async fn the_schedule_validates_in_a_registry_and_is_stored_by_the_reconcile() {
    let w = env().await;
    let (cron, tz, kind, enabled): (String, String, String, bool) = sqlx::query_as(
        "SELECT cron, timezone, kind, enabled FROM jobs.schedule WHERE name = 'jobs.purge'",
    )
    .fetch_one(w.admin())
    .await
    .unwrap();
    assert_eq!(
        (cron.as_str(), tz.as_str(), kind.as_str(), enabled),
        ("17 3 * * *", "UTC", "jobs.purge", true)
    );
    // A registry without the kind refuses the schedule.
    let (_, _) = purge_job();
    let e = Jobs::builder(w.clock().clone())
        .schedule(purge_schedule())
        .build();
    assert!(e.is_err());
}

#[tokio::test]
async fn it_deletes_old_finished_jobs_in_batches_and_keeps_the_rest() {
    let w = env().await;
    // More than two batches of each group that must go.
    finished(&w, "completed", 8, 1050).await;
    finished(&w, "completed", 40, 10).await;
    finished(&w, "discarded", 31, 1020).await;
    finished(&w, "cancelled", 31, 5).await;
    // Kept: too young for their state's retention.
    finished(&w, "completed", 6, 7).await;
    finished(&w, "discarded", 29, 4).await;
    finished(&w, "cancelled", 29, 3).await;
    finished(&w, "completed", 0, 2).await;
    // Kept: not finished.
    for state in ["available", "retryable"] {
        query(
            "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, max_attempts, run_at, \
               actor, correlation_id, created_at, updated_at) \
             SELECT gen_random_uuid(), 'default', 'fx.ok', '{}', $1, 0, 3, now() - interval '90 days', \
               '{}', gen_random_uuid(), now() - interval '90 days', now() - interval '90 days' \
             FROM generate_series(1, 3)",
        )
        .bind(state)
        .execute(w.admin())
        .await
        .unwrap();
    }
    let purge = w.enqueue(JobDraft::new("jobs.purge", &json!({}))).await;
    let report = w
        .worker_with(&Guard::trusting(), only_maintenance())
        .run_once()
        .await
        .unwrap();
    assert_eq!((report.claimed, report.completed), (1, 1));
    assert_eq!(w.row(purge).await.state, "completed");

    assert_eq!(count(&w, "completed", 8).await, 0);
    assert_eq!(count(&w, "completed", 40).await, 0);
    assert_eq!(count(&w, "discarded", 31).await, 0);
    assert_eq!(count(&w, "cancelled", 31).await, 0);
    assert_eq!(count(&w, "completed", 6).await, 7);
    assert_eq!(count(&w, "discarded", 29).await, 4);
    assert_eq!(count(&w, "cancelled", 29).await, 3);
    assert_eq!(count(&w, "completed", 0).await, 2);
    assert_eq!(w.count_state("available").await, 3);
    assert_eq!(w.count_state("retryable").await, 3);
    // The purge job itself is among the rows that were kept.
    assert_eq!(w.count_state("completed").await, 7 + 2 + 1);
}

#[tokio::test]
async fn the_cutoffs_follow_the_injected_clock() {
    let w = env().await;
    finished(&w, "completed", 3, 2).await;
    finished(&w, "discarded", 20, 2).await;
    w.enqueue(JobDraft::new("jobs.purge", &json!({}))).await;
    let worker = w.worker_with(&Guard::trusting(), only_maintenance());
    worker.run_once().await.unwrap();
    assert_eq!(w.count_state("completed").await, 2 + 1);
    assert_eq!(w.count_state("discarded").await, 2);
    // Nine days later the completed ones are over seven days old, the discarded ones still not
    // over thirty.
    support::fixtures::advance(w.clock(), 9 * DAY);
    w.enqueue(JobDraft::new("jobs.purge", &json!({}))).await;
    worker.run_once().await.unwrap();
    assert_eq!(w.count_state("discarded").await, 2);
    assert_eq!(w.count_state("completed").await, 1);
    support::fixtures::advance(w.clock(), 2 * DAY);
    w.enqueue(JobDraft::new("jobs.purge", &json!({}))).await;
    worker.run_once().await.unwrap();
    assert_eq!(w.count_state("discarded").await, 0);
}

#[tokio::test]
async fn it_deletes_rate_buckets_idle_for_a_day_and_keeps_the_rest() {
    let w = env().await;
    for (key, days) in [("old", 2), ("recent", 0)] {
        let at = support::fixtures::plus(w.clock(), -days * DAY);
        query(
            "INSERT INTO jobs.rate_bucket (key, tokens, per_minute, updated_at) \
             VALUES ($1, 1, 60, $2)",
        )
        .bind(key)
        .bind(at)
        .execute(w.admin())
        .await
        .unwrap();
    }
    w.enqueue(JobDraft::new("jobs.purge", &json!({}))).await;
    let report = w
        .worker_with(&Guard::trusting(), only_maintenance())
        .run_once()
        .await
        .unwrap();
    assert_eq!((report.claimed, report.completed), (1, 1));
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM jobs.rate_bucket ORDER BY key")
        .fetch_all(w.admin())
        .await
        .unwrap();
    assert_eq!(keys, ["recent"]);
}
