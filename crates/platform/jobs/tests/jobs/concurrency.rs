//! Cluster-wide queue limits, lease loss and lowered limits (plan T8).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;
use sqlx::query;
use support::fixtures::{Guard, Probe, WEnv, fast, fixtures, wenv};
use tokio::sync::oneshot;
use wrapt_core::time::Clock;
use wrapt_jobs::metrics::Outcome;
use wrapt_jobs::{JobDraft, Jobs, ReaperConfig, WorkerConfig};

fn on(queue: &str) -> WorkerConfig {
    WorkerConfig {
        queues: vec![queue.to_owned()],
        ..fast()
    }
}

async fn started(w: &WEnv, n: usize) {
    w.started(n).await;
}

#[tokio::test]
async fn four_workers_never_exceed_a_queue_limit_and_every_job_completes_exactly_once() {
    let w = wenv().await;
    let mut ids = Vec::new();
    for _ in 0..48 {
        ids.push(
            w.enqueue(JobDraft::new("fx.record", &json!({})).queue("q1"))
                .await,
        );
    }
    let guard = Guard::trusting();
    let mut stops = Vec::new();
    let mut runs = Vec::new();
    for _ in 0..4 {
        let worker = w.worker_on(w.extra_db(), &guard, on("q1"));
        let (tx, rx) = oneshot::channel::<()>();
        stops.push(tx);
        runs.push(tokio::spawn(worker.run(async move {
            let _ = rx.await;
        })));
    }
    w.wait_for(20, || async { w.count_state("completed").await == 48 })
        .await;
    for tx in stops {
        tx.send(()).unwrap();
    }
    for r in runs {
        r.await.unwrap().unwrap();
    }
    assert!(w.probe.max_in_flight.load(Ordering::SeqCst) <= 3);
    assert!(w.probe.max_in_flight.load(Ordering::SeqCst) >= 1);
    for id in ids {
        assert_eq!(w.probe.calls_of(id), 1, "{id}");
        let row = w.row(id).await;
        assert_eq!((row.state.as_str(), row.attempt), ("completed", 1));
    }
    assert_eq!(w.probe.runs().len(), 48);
}

#[tokio::test]
async fn queue_limits_are_independent() {
    let w = wenv().await;
    for _ in 0..4 {
        w.enqueue(JobDraft::new("fx.hold", &json!({})).queue("q1"))
            .await;
    }
    let other = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).queue("q2"))
        .await;
    let (tx, rx) = oneshot::channel::<()>();
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            queues: vec!["q1".to_owned(), "q2".to_owned()],
            ..fast()
        },
    );
    let run = tokio::spawn(worker.run(async move {
        let _ = rx.await;
    }));
    // q1 is full at three; q2 is unaffected.
    w.wait_for(5, || async { w.row(other).await.state == "completed" })
        .await;
    started(&w, 4).await; // three holds and the q2 job
    tokio::time::sleep(Duration::from_millis(100)).await;
    let running: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE queue = 'q1' AND state = 'running'",
    )
    .fetch_one(w.admin())
    .await
    .unwrap();
    assert_eq!(running, 3);
    assert_eq!(w.count_state("available").await, 1);
    tx.send(()).unwrap();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_paused_queue_claims_nothing_until_it_is_resumed() {
    let w = wenv().await;
    let id = w
        .enqueue(JobDraft::new("fx.ok", &json!({})).queue("q1"))
        .await;
    query("UPDATE jobs.queue SET paused = true WHERE name = 'q1'")
        .execute(w.admin())
        .await
        .unwrap();
    let worker = w.worker_with(&Guard::trusting(), on("q1"));
    assert_eq!(worker.run_once().await.unwrap().claimed, 0);
    assert_eq!(w.row(id).await.state, "available");
    query("UPDATE jobs.queue SET paused = false WHERE name = 'q1'")
        .execute(w.admin())
        .await
        .unwrap();
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
}

#[tokio::test]
async fn a_lease_lost_to_the_reaper_is_run_again_and_the_first_worker_records_nothing() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.hold").await;

    // Worker A has its own handle with a frozen clock and a long lease: it neither heartbeats
    // nor fences itself during the test, like a worker that is stuck but alive.
    let clock_a = wrapt_testkit::manual_clock();
    let probe_a = Arc::new(Probe::default());
    let jobs_a = fixtures(Jobs::builder(clock_a.clone()), &probe_a)
        .build()
        .unwrap();
    let worker_a = jobs_a.worker(
        w.extra_db(),
        support::system_cx(clock_a.clone()),
        Guard::trusting(),
        WorkerConfig {
            lease: Duration::from_secs(60),
            queues: vec!["default".to_owned()],
            ..fast()
        },
    );
    let a = tokio::spawn(async move { worker_a.run_once().await });
    support::fixtures::eventually(support::fixtures::CAP_SECS, || async {
        probe_a.started.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(probe_a.started.load(Ordering::SeqCst), 1);

    // The lease ends; the reaper (on the real timeline of the other handle) returns the job.
    support::fixtures::advance(w.clock(), 61);
    let reaper = w.jobs().reaper(
        w.env.db.clone(),
        support::system_cx(w.clock().clone()),
        ReaperConfig::default(),
    );
    let reaped = reaper.run_once().await.unwrap();
    assert_eq!((reaped.reaped, reaped.retried), (1, 1));
    assert_eq!(
        w.row(id).await.last_code().as_deref(),
        Some("lease_expired")
    );

    // Worker B takes it (attempt 2).
    let b = {
        let worker_b = w.worker_with(&Guard::trusting(), on("default"));
        tokio::spawn(async move { worker_b.run_once().await })
    };
    started(&w, 1).await;
    assert_eq!(w.row(id).await.attempt, 2);

    // Both handlers now finish with Ok; only B's outcome is recorded.
    w.probe.release.notify_waiters();
    probe_a.release.notify_waiters();
    let a_report = a.await.unwrap().unwrap();
    let b_report = b.await.unwrap().unwrap();
    assert_eq!((a_report.lease_lost, a_report.completed), (1, 0));
    assert_eq!((b_report.lease_lost, b_report.completed), (0, 1));
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("completed", 2));
    assert_eq!(
        jobs_a.metrics().snapshot().attempts_total[&("fx.hold".to_owned(), Outcome::LeaseLost)],
        1
    );
    assert_eq!(
        w.jobs().metrics().snapshot().attempts_total[&("fx.hold".to_owned(), Outcome::Completed)],
        1
    );
    let completed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE state = 'completed'")
            .fetch_one(w.admin())
            .await
            .unwrap();
    assert_eq!(completed, 1);
    assert_eq!(probe_a.calls_of(id) + w.probe.calls_of(id), 2);
}

#[tokio::test]
async fn a_limit_lowered_below_the_running_count_claims_nothing_until_jobs_finish() {
    for lowered in [1_i64, 0] {
        let w = wenv().await;
        for _ in 0..3 {
            w.enqueue(JobDraft::new("fx.hold", &json!({})).queue("q1"))
                .await;
        }
        let first = w.worker_with(&Guard::trusting(), on("q1"));
        let first = tokio::spawn(async move { first.run_once().await });
        started(&w, 3).await;
        query("UPDATE jobs.queue SET max_concurrency = $1 WHERE name = 'q1'")
            .bind(lowered)
            .execute(w.admin())
            .await
            .unwrap();
        let waiting = w
            .enqueue(JobDraft::new("fx.ok", &json!({})).queue("q1"))
            .await;
        let second = w.worker_on(w.extra_db(), &Guard::trusting(), on("q1"));
        // Three running, limit lowered: no claim and no error.
        assert_eq!(
            second.run_once().await.unwrap().claimed,
            0,
            "limit {lowered}"
        );
        assert_eq!(w.row(waiting).await.state, "available");
        w.probe.release.notify_waiters();
        first.await.unwrap().unwrap();
        assert_eq!(w.count_state("completed").await, 3);
        // Now the new limit applies.
        let report = second.run_once().await.unwrap();
        assert_eq!(
            report.claimed,
            u32::try_from(lowered).unwrap(),
            "limit {lowered}"
        );
        let _ = w.clock().now();
    }
}
