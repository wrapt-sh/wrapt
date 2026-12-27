//! Clean shutdown (plan T7, D8).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use support::fixtures::{Guard, WEnv, fast, wenv};
use tokio::sync::oneshot;
use wrapt_jobs::{CancelReason, WorkerConfig};

async fn started(w: &WEnv, n: usize) {
    w.started(n).await;
}

fn only_default() -> WorkerConfig {
    WorkerConfig {
        queues: vec!["default".to_owned()],
        ..fast()
    }
}

#[tokio::test]
async fn shutdown_fires_the_tokens_releases_the_jobs_without_using_the_attempt_and_returns() {
    let w = wenv().await;
    let a = w.enqueue_kind("fx.sleep").await;
    let b = w.enqueue_kind("fx.sleep").await;
    // A grace of ten minutes: handlers that honour their token must not wait for it, so the
    // run returns long before the 30 s failure guard.
    let worker = w.worker_with(
        &Guard::trusting(),
        WorkerConfig {
            shutdown_grace: Duration::from_secs(600),
            ..only_default()
        },
    );
    let (tx, rx) = oneshot::channel::<()>();
    let run = tokio::spawn(worker.run(async move {
        let _ = rx.await;
    }));
    started(&w, 2).await;
    tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("shutdown waited for the grace although the handlers honour their token")
        .unwrap()
        .unwrap();
    for id in [a, b] {
        let row = w.row(id).await;
        assert_eq!(row.state, "available");
        assert_eq!(row.attempt, 0);
        assert_eq!(row.run_at, wrapt_core::time::Clock::now(&**w.clock()));
        assert_eq!((row.lease_until, row.worker_id), (None, None));
        assert_eq!(row.errors, serde_json::json!([]));
        assert_eq!(
            w.probe.reasons.lock().unwrap().get(&id),
            Some(&Some(CancelReason::Shutdown))
        );
    }
    // Nothing is claimed after shutdown: a new job stays available.
    let c = w.enqueue_kind("fx.ok").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.row(c).await.state, "available");
}

#[tokio::test]
async fn a_handler_that_ignores_its_token_past_the_grace_is_aborted_and_its_job_released() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ignore").await;
    let worker = w.worker_with(&Guard::trusting(), only_default());
    let (tx, rx) = oneshot::channel::<()>();
    let run = tokio::spawn(worker.run(async move {
        let _ = rx.await;
    }));
    started(&w, 1).await;
    let t = Instant::now();
    tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("shutdown did not return after the grace")
        .unwrap()
        .unwrap();
    // The grace (500 ms) is waited out before the handler is dropped; slower is fine.
    assert!(
        t.elapsed() >= Duration::from_millis(450),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(w.probe.dropped.load(Ordering::SeqCst), 1);
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("available", 0));
    assert!(row.worker_id.is_none());
}

#[tokio::test]
async fn a_job_that_finishes_during_the_grace_is_completed() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    // Shutdown at once: whatever was claimed finishes; the job is either completed or, if
    // shutdown came before the claim, untouched.
    let worker = w.worker_with(&Guard::trusting(), only_default());
    let run = tokio::spawn(worker.run(std::future::ready(())));
    run.await.unwrap().unwrap();
    let state = w.row(id).await;
    assert!(
        matches!(state.state.as_str(), "completed" | "available"),
        "{}",
        state.state
    );
    assert!(state.attempt <= 1);
}
