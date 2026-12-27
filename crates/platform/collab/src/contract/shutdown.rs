//! A cancelled runtime leaves nothing behind (Notes `collab_shutdown`): `run` returns only after
//! the leader loop, the heartbeat, the LISTEN loop, the request dispatcher and the actors are
//! gone, and every database connection they opened is closed. Without that, dropping the test
//! database waits.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::time::Duration;

use serde_json::json;

use super::Wrapt;
use super::ops::{config_with, writer};
use super::support::{Client, Collab, fast, person};
use crate::ops::{DocOps, DocRequest};

/// Backends in the database that the wrapt's own pool does not account for.
async fn strays(h: &dyn Wrapt) -> i64 {
    let backends: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND backend_type = 'client backend'",
    )
    .fetch_one(h.admin())
    .await
    .unwrap();
    backends - i64::from(h.admin().size())
}

pub async fn a_cancelled_runtime_leaves_no_backend_and_no_task_behind(h: &dyn Wrapt) {
    let note = h.create_doc().await;
    let mut leader = Collab::leader(h, fast()).await;
    let mut standby = Collab::start(h, config_with(None));
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Everything a runtime does: an actor with a session, a queued request through the
    // dispatcher, the LISTEN connection and the standby's lock connection.
    let mut client = Client::new(note, person(1));
    client.join(leader.registry(), true, true).await;
    client.insert(0, "text").await;
    let queued = DocOps::with_runtime(standby.rt.clone());
    // The leader here has no handler: the request is refused, which still goes through the queue.
    let _ = queued
        .call(note, DocRequest::new("peek", json!({})), &writer(h))
        .await;
    assert!(
        strays(h).await > 0,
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
    h.db().pool().close().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(strays(h).await, 0, "no connection of the runtimes is left");
}
