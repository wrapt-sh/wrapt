//! A cancelled runtime leaves nothing behind (WK2a E6): `run` returns only after the leader
//! loop, the heartbeat, the LISTEN loop, the request dispatcher and the actors are gone, and every
//! database connection they opened is closed. Without that, dropping the test database waits.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use wrapt_notes::collab::{Caller, DocOps, DocRequest};

use crate::support::collab::{Client, Collab, fast};
use crate::support::{ADMIN, Fx, user};

/// Backends in the test database that the test's own pools do not account for.
async fn strays(fx: &Fx) -> i64 {
    let backends: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND backend_type = 'client backend'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    backends - i64::from(fx.test.admin().size())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_runtime_leaves_no_backend_and_no_task_behind() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut leader = Collab::leader(&fx.deps, fast()).await;
    let mut standby = Collab::start(&fx.deps, fast());
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Everything a runtime does: an actor with a session, a queued request through the
    // dispatcher, the LISTEN connection and the standby's lock connection.
    let mut client = Client::new(note, user(ADMIN).as_uuid());
    client.join(leader.registry(), true, true).await;
    client.insert(0, "text").await;
    let cx = fx.cx_of(ADMIN).await;
    let admin = Caller::new(cx.actor().clone(), cx.principal().clone());
    let queued = DocOps::with_runtime(standby.rt.clone());
    queued
        .call(note, DocRequest::RenderLive, &admin)
        .await
        .unwrap();
    assert!(
        strays(&fx).await > 0,
        "the runtimes hold connections while they run"
    );

    let started = tokio::time::Instant::now();
    leader.stop().await;
    standby.stop().await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "run returns promptly"
    );

    // The pool the module shares is closed by its owner; what is left would be a leak.
    fx.test.db().pool().close().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        strays(&fx).await,
        0,
        "no connection of the runtimes is left"
    );
}
