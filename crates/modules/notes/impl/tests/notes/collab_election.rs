//! Leader election and fencing (WK2a E2, plan D6): two runtimes on one database, the epoch, the
//! takeover after the leader's lock backend is terminated, the fence on the old leader's next
//! write, the graceful hand-over and the standby's `503`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::semicolon_if_nothing_returned
)]

use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt as _;
use wrapt_notes::collab::{FenceError, LeaderState};

use crate::support::Fx;
use crate::support::collab::{Collab, eventually, fast, lock_backend, terminate};

async fn epoch_row(fx: &Fx) -> Option<i64> {
    sqlx::query_scalar("SELECT epoch FROM notes.collab_leader WHERE id = 1")
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exactly_one_of_two_runtimes_leads_with_epoch_one() {
    let fx = Fx::new().await;
    let mut a = Collab::leader(&fx.deps, fast()).await;
    let mut b = Collab::start(&fx.deps, fast());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(a.rt.is_leader());
    assert!(!b.rt.is_leader());
    assert_eq!(a.rt.held_epoch(), Some(1));
    assert_eq!(b.rt.held_epoch(), None);
    assert_eq!(epoch_row(&fx).await, Some(1));
    assert_eq!(
        a.rt.watch().borrow().clone(),
        LeaderState::Leader { epoch: 1 }
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminating_the_leaders_lock_backend_makes_the_other_lead_with_a_higher_epoch() {
    let fx = Fx::new().await;
    let mut a = Collab::leader(&fx.deps, fast()).await;
    let mut b = Collab::start(&fx.deps, fast());
    let mut stepped = a.rt.subscribe_stepped_down();
    let pid = lock_backend(&fx).await.expect("the leader holds the lock");
    terminate(&fx, pid).await;
    eventually(Duration::from_secs(10), || b.rt.is_leader()).await;
    assert_eq!(b.rt.held_epoch(), Some(2));
    assert_eq!(epoch_row(&fx).await, Some(2));
    // The old leader noticed (its heartbeat failed) and stepped down.
    eventually(Duration::from_secs(10), || !a.rt.is_leader()).await;
    let end = tokio::time::timeout(Duration::from_secs(10), stepped.recv())
        .await
        .expect("a step down is announced")
        .unwrap();
    assert_eq!(end.epoch, 1);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_old_leaders_next_fenced_write_aborts_and_it_steps_down() {
    let fx = Fx::new().await;
    // The old leader's heartbeat is too slow to notice the takeover by itself.
    let mut slow = fast();
    slow.heartbeat_interval = Duration::from_secs(3600);
    let mut a = Collab::leader(&fx.deps, slow).await;
    let mut b = Collab::start(&fx.deps, fast());
    let mut stepped = a.rt.subscribe_stepped_down();
    terminate(&fx, lock_backend(&fx).await.unwrap()).await;
    eventually(Duration::from_secs(10), || b.rt.is_leader()).await;
    assert!(a.rt.is_leader(), "the old leader has not noticed yet");

    // Its next write is fenced: nothing is written and it stops leading.
    let page = fx.page().await;
    let err = a.rt.fence().begin().await.unwrap_err();
    assert!(matches!(err, FenceError::Lost), "{err}");
    assert!(!a.rt.is_leader());
    let _ = page;
    let end = tokio::time::timeout(Duration::from_secs(10), stepped.recv())
        .await
        .expect("the run loop steps down")
        .unwrap();
    assert_eq!(end.epoch, 1);
    // The new leader's writes pass.
    let tx = b.rt.fence().begin().await.unwrap();
    assert_eq!(tx.epoch(), 2);
    tx.rollback().await.unwrap();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standby_has_no_fence() {
    let fx = Fx::new().await;
    let b = Collab::start(&fx.deps, fast());
    let err = b.rt.fence().begin().await.unwrap_err();
    assert!(matches!(err, FenceError::NotLeader), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_cancellation_unlocks_and_the_standby_leads_at_once() {
    let fx = Fx::new().await;
    let mut a = Collab::leader(&fx.deps, fast()).await;
    let mut slow_poll = fast();
    slow_poll.poll_interval = Duration::from_millis(200);
    let mut b = Collab::start(&fx.deps, slow_poll);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!b.rt.is_leader());
    a.stop().await;
    assert!(!a.rt.is_leader());
    eventually(Duration::from_secs(5), || b.rt.is_leader()).await;
    assert_eq!(b.rt.held_epoch(), Some(2));
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standby_answers_the_upgrade_with_503_and_retry_after() {
    let fx = Fx::new().await;
    let a = Collab::leader(&fx.deps, fast()).await;
    let b = Collab::start(&fx.deps, fast());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let request = || Request::get("/api/v1/collab").body(Body::empty()).unwrap();
    let standby = b.rt.router().oneshot(request()).await.unwrap();
    assert_eq!(standby.status(), 503);
    assert_eq!(standby.headers().get("retry-after").unwrap(), "1");
    // The leader does not refuse it as a standby would.
    let leader = a.rt.router().oneshot(request()).await.unwrap();
    assert_ne!(leader.status(), 503);
}
