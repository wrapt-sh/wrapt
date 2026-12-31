//! The reaper's reap step (plan D9, T9): expired leases return to the queue.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;
use wrapt_core::time::Clock;

use serde_json::json;
use sqlx::query;
use support::fixtures::{CAP_SECS, WEnv, advance, wenv};
use support::log;
use tokio::sync::oneshot;
use wrapt_jobs::{Reaper, ReaperConfig, SingletonConfig, Singletons};

fn reaper(w: &WEnv) -> Reaper {
    w.jobs().reaper(
        w.env.db.clone(),
        support::system_cx(w.clock().clone()),
        ReaperConfig::default(),
    )
}

/// Inserts a `running` job whose lease ends `lease_in` seconds from now.
async fn running(
    w: &WEnv,
    kind: &str,
    attempt: i64,
    max_attempts: i64,
    lease_in: i64,
    cancel_requested: bool,
) -> wrapt_jobs::JobId {
    let id = wrapt_jobs::JobId::new();
    let now = w.clock().now();
    let lease = support::fixtures::plus(w.clock(), lease_in);
    query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, max_attempts, run_at, \
           lease_until, worker_id, cancel_requested, actor, correlation_id, created_at, updated_at) \
         VALUES ($1, 'default', $2, '{}', 'running', $3, $4, $5, $6, 'dead-worker', $7, $8, $1, $5, $5)",
    )
    .bind(id.as_uuid())
    .bind(kind)
    .bind(attempt)
    .bind(max_attempts)
    .bind(now)
    .bind(lease)
    .bind(cancel_requested)
    .bind(json!({"type": "system", "user_id": uuid::Uuid::now_v7(), "component": "x"}))
    .execute(w.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn an_expired_job_with_attempts_left_becomes_retryable_with_lease_expired() {
    let w = wenv().await;
    let id = running(&w, "fx.ok", 1, 3, 30, false).await;
    advance(w.clock(), 31);
    let report = reaper(&w).run_once().await.unwrap();
    assert_eq!((report.reaped, report.retried), (1, 1));
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("retryable", 1));
    assert_eq!(row.run_at, w.clock().now());
    assert_eq!(row.last_code().as_deref(), Some("lease_expired"));
    assert_eq!((row.lease_until, row.worker_id), (None, None));
    assert!(row.finished_at.is_none());
}

#[tokio::test]
async fn an_expired_job_with_no_attempts_left_is_discarded_and_a_critical_kind_alerts() {
    let w = wenv().await;
    let logs = log::capture();
    let plain = running(&w, "fx.ok", 3, 3, 30, false).await;
    let critical = running(&w, "fx.critical", 3, 3, 30, false).await;
    advance(w.clock(), 31);
    let report = reaper(&w).run_once().await.unwrap();
    assert_eq!((report.reaped, report.discarded), (2, 2));
    for id in [plain, critical] {
        let row = w.row(id).await;
        assert_eq!(row.state, "discarded");
        assert_eq!(row.last_code().as_deref(), Some("lease_expired"));
        assert!(row.finished_at.is_some());
    }
    assert_eq!(
        w.jobs()
            .metrics()
            .snapshot()
            .discarded_critical_total
            .get("fx.critical"),
        Some(&1)
    );
    assert_eq!(logs.errors().len(), 1);
}

#[tokio::test]
async fn an_expired_job_whose_cancellation_was_requested_becomes_cancelled() {
    let w = wenv().await;
    let id = running(&w, "fx.ok", 1, 3, 30, true).await;
    advance(w.clock(), 31);
    let report = reaper(&w).run_once().await.unwrap();
    assert_eq!((report.reaped, report.cancelled), (1, 1));
    let row = w.row(id).await;
    assert_eq!(row.state, "cancelled");
    assert!(row.finished_at.is_some());
}

#[tokio::test]
async fn an_unexpired_job_is_left_alone() {
    let w = wenv().await;
    let id = running(&w, "fx.ok", 1, 3, 30, false).await;
    advance(w.clock(), 29);
    let report = reaper(&w).run_once().await.unwrap();
    assert_eq!(report.reaped, 0);
    let row = w.row(id).await;
    assert_eq!(row.state, "running");
    assert_eq!(row.worker_id.as_deref(), Some("dead-worker"));
    // The lease ends strictly after now: at the boundary instant it is still held.
    advance(w.clock(), 1);
    assert_eq!(reaper(&w).run_once().await.unwrap().reaped, 0);
    advance(w.clock(), 1);
    assert_eq!(reaper(&w).run_once().await.unwrap().reaped, 1);
}

/// Inserts a job in `state` on `queue` that became due `due_ago` seconds ago (negative: later).
async fn pending(w: &WEnv, queue: &str, state: &str, due_ago: i64) -> wrapt_jobs::JobId {
    let id = wrapt_jobs::JobId::new();
    let now = w.clock().now();
    let run_at = support::fixtures::plus(w.clock(), -due_ago);
    query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, max_attempts, run_at, \
           actor, correlation_id, created_at, updated_at) \
         VALUES ($1, $2, 'fx.ok', '{}', $3, 0, 3, $4, $5, $1, $6, $6)",
    )
    .bind(id.as_uuid())
    .bind(queue)
    .bind(state)
    .bind(run_at)
    .bind(json!({"type": "system", "user_id": uuid::Uuid::now_v7(), "component": "x"}))
    .bind(now)
    .execute(w.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn the_gauges_match_the_rows_after_a_pass() {
    let w = wenv().await;
    pending(&w, "default", "available", 90).await;
    pending(&w, "default", "available", 10).await;
    pending(&w, "default", "retryable", 40).await;
    // Not due yet, finished and running jobs do not count as depth.
    pending(&w, "default", "available", -60).await;
    pending(&w, "default", "completed", 500).await;
    pending(&w, "q1", "available", 5).await;
    running(&w, "fx.ok", 1, 3, 600, false).await;
    running(&w, "fx.ok", 1, 3, 600, false).await;
    let report = reaper(&w).run_once().await.unwrap();
    assert_eq!(report.reaped, 0);
    let snap = w.jobs().metrics().snapshot();
    assert_eq!(snap.queue_depth["default"], 3);
    assert_eq!(snap.queue_depth["q1"], 1);
    assert_eq!(snap.queue_depth["q2"], 0);
    assert!((snap.oldest_available_age_seconds["default"] - 90.0).abs() < 1e-6);
    assert!((snap.oldest_available_age_seconds["q1"] - 5.0).abs() < 1e-6);
    assert!(snap.oldest_available_age_seconds["q2"].abs() < 1e-6);
    assert_eq!(snap.running["default"], 2);
    assert_eq!(snap.running["q1"], 0);
    // Every registered queue has a sample, and the report says how many.
    assert_eq!(snap.queue_depth.len(), w.jobs().queues().len());
    assert_eq!(report.sampled_queues as usize, w.jobs().queues().len());
    // The age follows the injected clock.
    advance(w.clock(), 60);
    reaper(&w).run_once().await.unwrap();
    let snap = w.jobs().metrics().snapshot();
    assert!((snap.oldest_available_age_seconds["default"] - 150.0).abs() < 1e-6);
    assert_eq!(snap.queue_depth["default"], 4);
}

#[tokio::test]
async fn an_available_job_older_than_five_minutes_on_default_or_llm_logs_at_error() {
    let w = wenv().await;
    let logs = log::capture();
    pending(&w, "default", "available", 299).await;
    pending(&w, "llm", "retryable", 120).await;
    // A long backlog elsewhere is not an alert.
    pending(&w, "bulk", "available", 7200).await;
    reaper(&w).run_once().await.unwrap();
    assert!(logs.errors().is_empty(), "{:?}", logs.errors());
    advance(w.clock(), 2);
    reaper(&w).run_once().await.unwrap();
    let errors = logs.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].text.contains("default"), "{:?}", errors[0]);
    // The `llm` queue alerts too once its backlog is old enough.
    advance(w.clock(), 200);
    logs.clear();
    reaper(&w).run_once().await.unwrap();
    assert_eq!(logs.errors().len(), 2, "{:?}", logs.errors());
}

/// The jobs of a plugin wait while its program is off. The server does not run them, so their age
/// is not its alert, and its queues look as deep as its own work.
#[tokio::test]
async fn jobs_of_a_kind_this_server_does_not_run_are_no_alert() {
    let w = wenv().await;
    let logs = log::capture();
    let id = pending(&w, "default", "available", 7200).await;
    query("UPDATE jobs.job SET kind = 'plugin.work' WHERE id = $1")
        .bind(id.as_uuid())
        .execute(w.admin())
        .await
        .unwrap();
    pending(&w, "default", "available", 5).await;
    reaper(&w).run_once().await.unwrap();
    assert!(logs.errors().is_empty(), "{:?}", logs.errors());
    let snap = w.jobs().metrics().snapshot();
    assert_eq!(snap.queue_depth["default"], 1);
    assert!((snap.oldest_available_age_seconds["default"] - 5.0).abs() < 1e-6);
}

#[tokio::test]
async fn run_reaps_every_interval_and_stops_on_shutdown() {
    let w = wenv().await;
    let id = running(&w, "fx.ok", 1, 3, -10, false).await;
    let reaper = w.jobs().reaper(
        w.env.db.clone(),
        support::system_cx(w.clock().clone()),
        ReaperConfig {
            interval: Duration::from_millis(20),
        },
    );
    let (stop, rx) = oneshot::channel::<()>();
    let run = tokio::spawn(reaper.run(async move {
        let _ = rx.await;
    }));
    w.wait_for(CAP_SECS, || async { w.row(id).await.state == "retryable" })
        .await;
    // A job that expires later is reaped by a later pass.
    let later = running(&w, "fx.ok", 3, 3, -10, false).await;
    w.wait_for(CAP_SECS, || async {
        w.row(later).await.state == "discarded"
    })
    .await;
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(CAP_SECS), run)
        .await
        .expect("the reaper did not stop")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn run_as_singleton_reaps_under_the_reaper_lease() {
    let w = wenv().await;
    let id = running(&w, "fx.ok", 1, 3, -10, false).await;
    let clock = support::fixtures::clock_dyn(w.clock());
    let singletons = Singletons::new(
        w.env.db.clone(),
        support::system_cx(w.clock().clone()),
        Arc::clone(&clock),
        SingletonConfig {
            holder: "reaper-test".to_owned(),
            ttl: Duration::from_secs(600),
            heartbeat: Duration::from_secs(60),
            poll: Duration::from_millis(20),
        },
    );
    let reaper = w.jobs().reaper(
        w.env.db.clone(),
        support::system_cx(w.clock().clone()),
        ReaperConfig {
            interval: Duration::from_millis(20),
        },
    );
    let (stop, rx) = oneshot::channel::<()>();
    let run = {
        let singletons = singletons.clone();
        tokio::spawn(async move {
            reaper
                .run_as_singleton(&singletons, async move {
                    let _ = rx.await;
                })
                .await
        })
    };
    w.wait_for(CAP_SECS, || async { w.row(id).await.state == "retryable" })
        .await;
    let rows = singletons.list().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].name.as_str(), rows[0].holder.as_str()),
        ("jobs.reaper", "reaper-test")
    );
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(CAP_SECS), run)
        .await
        .expect("the reaper did not stop")
        .unwrap()
        .unwrap();
}
