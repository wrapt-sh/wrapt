//! The feed tailer (KR8 plan T9, D7). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::{Stack, change_seqs, member, test_config, world};
use wrapt_events::feed::LISTENER_APPLICATION_NAME;

const SUB: &[(&str, &str)] = &[("e", "entity:WG-1")];

fn slow_poll() -> wrapt_realtime::RealtimeConfig {
    let mut c = test_config();
    c.timings.poll_interval = Duration::from_secs(30);
    c
}

#[tokio::test]
async fn it_starts_at_the_head_and_dispatches_new_events_in_order() {
    let w = Arc::new(world().await);
    let (id, k) = w.widget("One").await;
    w.update(&k, id, 2).await;
    w.update(&k, id, 3).await;
    w.publish().await;
    assert_eq!(w.head().await, 2);

    let s = Stack::start(&w, test_config()).await;
    assert_eq!(s.hub.position(), 2, "starts at the head, replays nothing");
    let (c, _) = s.connect(member("bob"), SUB, None).await;
    for v in 4..=6 {
        w.update(&k, id, v).await;
    }
    w.publish().await;
    s.caught_up().await;
    assert_eq!(change_seqs(&c.frames()), vec![3, 4, 5]);
    assert!(s.tailer.is_ready());
    s.stop().await;
}

#[tokio::test]
async fn an_empty_feed_starts_at_zero() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, test_config()).await;
    assert_eq!(s.hub.position(), 0);
    assert_eq!(s.tailer.ring().lock().unwrap().base(), 0);
    s.stop().await;
}

#[tokio::test]
async fn the_listener_wakes_it_well_before_the_poll_interval() {
    let w = Arc::new(world().await);
    let (id, k) = w.widget("One").await;
    let s = Stack::start(&w, slow_poll()).await;
    w.update(&k, id, 2).await;
    w.publish().await;
    tokio::time::timeout(Duration::from_secs(2), s.wait_position(1))
        .await
        .expect("woken by the notification, not by the 30 s poll");
    s.stop().await;
}

#[tokio::test]
async fn polling_alone_is_enough() {
    let w = Arc::new(world().await);
    let (id, k) = w.widget("One").await;
    let s = Stack::start_with(&w, test_config(), true).await;
    w.update(&k, id, 2).await;
    w.publish().await;
    tokio::time::timeout(Duration::from_secs(3), s.wait_position(1))
        .await
        .expect("found by polling");
    s.stop().await;
}

#[tokio::test]
async fn it_keeps_up_after_the_listener_connection_is_terminated() {
    let w = Arc::new(world().await);
    let (id, k) = w.widget("One").await;
    let s = Stack::start(&w, test_config()).await;
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE application_name = $1 AND datname = current_database()",
    )
    .bind(LISTENER_APPLICATION_NAME)
    .execute(w.test.admin())
    .await
    .unwrap();
    w.update(&k, id, 2).await;
    w.publish().await;
    tokio::time::timeout(Duration::from_secs(3), s.wait_position(1))
        .await
        .expect("delivered by the poll or the reconnected listener");
    w.update(&k, id, 3).await;
    w.publish().await;
    tokio::time::timeout(Duration::from_secs(3), s.wait_position(2))
        .await
        .unwrap();
    s.stop().await;
}

/// Three events published while the tailer sleeps, so the test decides what is in the database
/// when it reads.
async fn three_events(config: wrapt_realtime::RealtimeConfig) -> (Arc<support::World>, Stack) {
    let w = Arc::new(world().await);
    let (id, k) = w.widget("One").await;
    let s = Stack::start_with(&w, config, true).await;
    for v in 2..=4 {
        w.update(&k, id, v).await;
    }
    w.publish().await;
    assert_eq!(w.feed_seqs().await, vec![1, 2, 3]);
    (w, s)
}

#[tokio::test]
async fn a_row_removed_before_it_was_read_is_a_gap_for_connected_clients() {
    let (w, s) = three_events(slow_poll()).await;
    let (c, _) = s.connect(member("bob"), SUB, None).await;
    w.delete_row(2).await;
    s.tailer.wake();
    s.wait_position(3).await;
    assert_eq!(
        c.frames(),
        vec!["resync:graph_changed", "change:WG-1:3:e"],
        "the earlier change is purged, the gap says refetch, the later change follows"
    );
    {
        let ring = s.tailer.ring();
        let ring = ring.lock().unwrap();
        assert_eq!(ring.max_missing(), 2);
    }
    // a resume from after the gap is a plain replay; from before it is a resync
    let (after, _) = s.connect(member("bob"), SUB, Some(2)).await;
    assert_eq!(after.frames(), vec!["change:WG-1:3:e"]);
    let (before, _) = s.connect(member("bob"), SUB, Some(0)).await;
    assert_eq!(before.frames(), vec!["resync:resume_too_old"]);
    s.stop().await;
}

#[tokio::test]
async fn a_removed_acl_change_is_a_gap_too() {
    let w = Arc::new(world().await);
    let (id, k) = w.widget("One").await;
    let s = Stack::start_with(&w, slow_poll(), true).await;
    let (c, _) = s.connect(member("bob"), SUB, None).await;
    w.update(&k, id, 2).await;
    w.set_acl(
        id,
        support::restricted(&[support::user_id("alice").as_uuid()]),
    )
    .await;
    let narrowed = support::restricted(&[support::user_id("alice").as_uuid()]);
    w.emit(support::WIDGET_UPDATED, &k, id, 3, &narrowed).await;
    w.publish().await;
    w.delete_row(2).await;
    s.tailer.wake();
    s.wait_position(3).await;
    assert_eq!(
        c.frames(),
        vec!["resync:graph_changed"],
        "the earlier change is purged and the later one is hidden"
    );
    s.stop().await;
}

#[tokio::test]
async fn a_rolled_back_sequence_value_is_a_gap_too() {
    let w = Arc::new(world().await);
    let (id, k) = w.widget("One").await;
    let s = Stack::start_with(&w, slow_poll(), true).await;
    let (c, _) = s.connect(member("bob"), SUB, None).await;
    w.update(&k, id, 2).await;
    w.publish().await;
    w.burn_sequence_value().await;
    w.update(&k, id, 3).await;
    w.publish().await;
    assert_eq!(w.feed_seqs().await, vec![1, 3]);
    s.tailer.wake();
    s.wait_position(3).await;
    assert_eq!(c.frames(), vec!["resync:graph_changed", "change:WG-1:3:e"]);
    s.stop().await;
}

#[tokio::test]
async fn an_undecodable_row_is_skipped_as_a_gap_and_the_tailer_goes_on() {
    let (w, s) = three_events(slow_poll()).await;
    let (c, _) = s.connect(member("bob"), SUB, None).await;
    sqlx::query("UPDATE events.outbox SET actor = '{}'::jsonb WHERE feed_seq = 2")
        .execute(w.test.admin())
        .await
        .unwrap();
    s.tailer.wake();
    s.wait_position(3).await;
    assert_eq!(c.frames(), vec!["resync:graph_changed", "change:WG-1:3:e"]);
    s.stop().await;
}

#[tokio::test]
async fn an_undecodable_final_row_leaves_a_resume_from_before_it_a_resync() {
    let (w, s) = three_events(slow_poll()).await;
    sqlx::query("UPDATE events.outbox SET actor = '{}'::jsonb WHERE feed_seq = 3")
        .execute(w.test.admin())
        .await
        .unwrap();
    s.tailer.wake();
    // rows 1 and 2 are dispatched, row 3 is skipped as a gap and nothing follows it
    support::eventually(|| async { s.tailer.ring().lock().unwrap().max_missing() == 3 }).await;
    assert_eq!(
        s.hub.position(),
        3,
        "the hub position covers the skipped row"
    );
    let (resumed, _) = s.connect(member("bob"), SUB, Some(2)).await;
    assert_eq!(
        resumed.frames(),
        vec!["resync:resume_too_old"],
        "the hole at 3 is never delivered, so the client must reconcile"
    );
    let (current, _) = s.connect(member("bob"), SUB, Some(3)).await;
    assert!(current.frames().is_empty());
    s.stop().await;
}

#[tokio::test]
async fn the_feed_lag_is_readable() {
    let (_w, s) = three_events(test_config()).await;
    s.tailer.wake();
    s.wait_position(3).await;
    assert!(s.tailer.feed_lag_seconds() >= 0.0);
    s.stop().await;
}
