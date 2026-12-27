//! Leader election and fencing (Notes `collab_election`, plan D6): two runtimes on one database,
//! the epoch, the takeover after the leader's lock backend is terminated, the fence on the old
//! leader's next write and the graceful hand-over.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::semicolon_if_nothing_returned,
    missing_docs
)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use sqlx::AssertSqlSafe;
use tower::ServiceExt as _;
use wrapt_core::auth::{AuthError, AuthFuture, Authenticator, Credentials};
use wrapt_realtime::RealtimeConfig;
use wrapt_realtime::handshake::RecheckBus;

use super::Wrapt;
use super::support::{Collab, eventually, fast, lock_backend, schema, terminate};
use crate::leader::{FenceError, LeaderState};
use crate::socket::{SocketDeps, routes};

struct Nobody;

impl Authenticator for Nobody {
    fn authenticate<'a>(&'a self, _: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async { Err(AuthError::Unauthenticated) })
    }
}

fn socket_deps() -> SocketDeps {
    SocketDeps {
        authenticator: Arc::new(Nobody),
        realtime: RealtimeConfig::default(),
        recheck: RecheckBus::new(),
        evict_cached_user: Arc::new(|_| {}),
    }
}

async fn epoch_row(h: &dyn Wrapt) -> Option<i64> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT epoch FROM {}.collab_leader WHERE id = 1",
        schema(h)
    )))
    .fetch_optional(h.admin())
    .await
    .unwrap()
}

pub async fn exactly_one_of_two_runtimes_leads_with_epoch_one(h: &dyn Wrapt) {
    let mut a = Collab::leader(h, fast()).await;
    let mut b = Collab::start(h, fast());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(a.rt.is_leader());
    assert!(!b.rt.is_leader());
    assert_eq!(a.rt.held_epoch(), Some(1));
    assert_eq!(b.rt.held_epoch(), None);
    assert_eq!(epoch_row(h).await, Some(1));
    assert_eq!(
        a.rt.watch().borrow().clone(),
        LeaderState::Leader { epoch: 1 }
    );
    a.stop().await;
    b.stop().await;
}

pub async fn terminating_the_leaders_lock_backend_makes_the_other_lead_with_a_higher_epoch(
    h: &dyn Wrapt,
) {
    let mut a = Collab::leader(h, fast()).await;
    let mut b = Collab::start(h, fast());
    let mut stepped = a.rt.subscribe_stepped_down();
    let pid = lock_backend(h).await.expect("the leader holds the lock");
    terminate(h, pid).await;
    eventually(Duration::from_secs(10), || b.rt.is_leader()).await;
    assert_eq!(b.rt.held_epoch(), Some(2));
    assert_eq!(epoch_row(h).await, Some(2));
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

pub async fn the_old_leaders_next_fenced_write_aborts_and_it_steps_down(h: &dyn Wrapt) {
    // The old leader's heartbeat is too slow to notice the takeover by itself.
    let mut slow = fast();
    slow.heartbeat_interval = Duration::from_secs(3600);
    let mut a = Collab::leader(h, slow).await;
    let mut b = Collab::start(h, fast());
    let mut stepped = a.rt.subscribe_stepped_down();
    terminate(h, lock_backend(h).await.unwrap()).await;
    eventually(Duration::from_secs(10), || b.rt.is_leader()).await;
    assert!(a.rt.is_leader(), "the old leader has not noticed yet");

    // Its next write is fenced: nothing is written and it stops leading.
    let err = a.rt.fence().begin().await.unwrap_err();
    assert!(matches!(err, FenceError::Lost), "{err}");
    assert!(!a.rt.is_leader());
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

pub async fn a_standby_has_no_fence(h: &dyn Wrapt) {
    let b = Collab::start(h, fast());
    let err = b.rt.fence().begin().await.unwrap_err();
    assert!(matches!(err, FenceError::NotLeader), "{err}");
}

pub async fn graceful_cancellation_unlocks_and_the_standby_leads_at_once(h: &dyn Wrapt) {
    let mut a = Collab::leader(h, fast()).await;
    let mut slow_poll = fast();
    slow_poll.poll_interval = Duration::from_millis(200);
    let mut b = Collab::start(h, slow_poll);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!b.rt.is_leader());
    a.stop().await;
    assert!(!a.rt.is_leader());
    eventually(Duration::from_secs(5), || b.rt.is_leader()).await;
    assert_eq!(b.rt.held_epoch(), Some(2));
    b.stop().await;
}

pub async fn a_standby_answers_the_upgrade_with_503_and_retry_after(h: &dyn Wrapt) {
    let a = Collab::leader(h, fast()).await;
    let b = Collab::start(h, fast());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let request = || Request::get("/collab").body(Body::empty()).unwrap();
    let standby = routes(b.rt.clone(), socket_deps(), "/collab")
        .oneshot(request())
        .await
        .unwrap();
    assert_eq!(standby.status(), 503);
    assert_eq!(standby.headers().get("retry-after").unwrap(), "1");
    // The leader does not refuse it as a standby would.
    let leader = routes(a.rt.clone(), socket_deps(), "/collab")
        .oneshot(request())
        .await
        .unwrap();
    assert_ne!(leader.status(), 503);
}
