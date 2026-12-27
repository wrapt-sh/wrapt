//! The actor hook (plan D7, T6): checked before every attempt.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::fixtures::{Guard, Mode, advance, wenv};
use wrapt_jobs::JobDraft;

#[tokio::test]
async fn a_revoked_grant_discards_the_job_without_calling_the_handler() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    let guard = Guard::new(Mode::Revoked);
    let r = w.worker(&guard).run_once().await.unwrap();
    assert_eq!((r.claimed, r.discarded), (1, 1));
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("discarded", 1));
    assert_eq!(row.last_code().as_deref(), Some("grant_revoked"));
    assert!(w.probe.runs().is_empty());
}

#[tokio::test]
async fn an_inactive_actor_discards_the_job_with_actor_inactive() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    w.worker(&Guard::new(Mode::Inactive))
        .run_once()
        .await
        .unwrap();
    let row = w.row(id).await;
    assert_eq!(row.state, "discarded");
    assert_eq!(row.last_code().as_deref(), Some("actor_inactive"));
    assert!(w.probe.runs().is_empty());
}

#[tokio::test]
async fn an_unavailable_guard_retries_with_actor_unavailable() {
    let w = wenv().await;
    let id = w.enqueue_kind("fx.ok").await;
    let guard = Guard::new(Mode::Unavailable);
    let worker = w.worker(&guard);
    let r = worker.run_once().await.unwrap();
    assert_eq!(r.retried, 1);
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("retryable", 1));
    assert_eq!(row.last_code().as_deref(), Some("actor_unavailable"));
    assert!(w.probe.runs().is_empty());
    // The identity service comes back: the retry runs.
    guard.set(Mode::Trust);
    advance(w.clock(), 20);
    assert_eq!(worker.run_once().await.unwrap().completed, 1);
}

#[tokio::test]
async fn the_hook_runs_on_every_attempt_so_a_grant_revoked_between_attempts_discards_the_second() {
    let w = wenv().await;
    let id = w
        .enqueue(JobDraft::new("fx.fail", &json!({})).max_attempts(5))
        .await;
    let guard = Guard::trusting();
    let worker = w.worker(&guard);
    assert_eq!(worker.run_once().await.unwrap().retried, 1);
    assert_eq!(guard.calls(), 1);
    guard.set(Mode::Revoked);
    advance(w.clock(), 20);
    assert_eq!(worker.run_once().await.unwrap().discarded, 1);
    assert_eq!(guard.calls(), 2);
    let row = w.row(id).await;
    assert_eq!((row.state.as_str(), row.attempt), ("discarded", 2));
    assert_eq!(row.last_code().as_deref(), Some("grant_revoked"));
    // The handler ran once (the first attempt).
    assert_eq!(w.probe.runs().len(), 1);
}
