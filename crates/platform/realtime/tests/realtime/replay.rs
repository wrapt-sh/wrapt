//! Resume replay (KR8 plan T9, D8). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::{
    Stack, WIDGET_DELETED, WIDGET_UPDATED, World, change_seqs, member, restricted, test_config,
    user_id, world,
};
use uuid::Uuid;
use wrapt_core::refs::HumanKey;
use wrapt_graph::Acl;
use wrapt_realtime::RealtimeConfig;

const COLL: &[(&str, &str)] = &[("c", "collection:widgets")];

fn config(ring: usize) -> RealtimeConfig {
    let mut c = test_config();
    c.limits.ring_items = ring;
    c
}

/// `n` widgets, each updated once; returns them and publishes everything.
async fn widgets_updated(w: &World, n: usize) -> Vec<(Uuid, HumanKey)> {
    let mut all = Vec::new();
    for i in 0..n {
        all.push(w.widget(&format!("W{i}")).await);
    }
    for (id, k) in &all {
        w.update(k, *id, 2).await;
    }
    w.publish().await;
    all
}

fn seqs(from: u64, to: u64) -> Vec<u64> {
    (from..=to).collect()
}

#[tokio::test]
async fn a_resume_inside_the_ring_replays_the_matching_items_once() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    widgets_updated(&w, 6).await;
    s.caught_up().await;
    let (c, _) = s
        .connect(
            member("bob"),
            &[("c", "collection:widgets"), ("e", "entity:WG-5")],
            Some(2),
        )
        .await;
    let frames = c.frames();
    assert_eq!(change_seqs(&frames), seqs(3, 6));
    assert!(
        frames.contains(&"change:WG-5:5:c+e".to_owned()),
        "one frame per connection, both subscriptions named: {frames:?}"
    );
    s.stop().await;
}

#[tokio::test]
async fn a_resume_older_than_the_ring_reads_the_database_then_the_ring() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(3)).await;
    widgets_updated(&w, 8).await;
    s.caught_up().await;
    assert_eq!(s.tailer.ring().lock().unwrap().base(), 5);
    let (c, _) = s.connect(member("bob"), COLL, Some(2)).await;
    assert_eq!(
        change_seqs(&c.frames()),
        seqs(3, 8),
        "no duplicates, no holes"
    );
    let (c, _) = s.connect(member("bob"), COLL, Some(0)).await;
    assert_eq!(
        change_seqs(&c.frames()),
        seqs(1, 8),
        "R = 0 replays everything"
    );
    s.stop().await;
}

#[tokio::test]
async fn more_than_the_database_window_is_a_resync() {
    let w = Arc::new(world().await);
    let mut cfg = config(2);
    cfg.limits.replay_db_events = 3;
    let s = Stack::start(&w, cfg).await;
    widgets_updated(&w, 8).await;
    s.caught_up().await;
    let (c, _) = s.connect(member("bob"), COLL, Some(0)).await;
    assert_eq!(c.frames(), vec!["resync:resume_too_old"]);
    let (c, _) = s.connect(member("bob"), COLL, Some(3)).await;
    assert_eq!(
        change_seqs(&c.frames()),
        seqs(4, 8),
        "exactly the window is fine"
    );
    s.stop().await;
}

#[tokio::test]
async fn a_row_removed_from_the_database_part_is_a_resync() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(3)).await;
    widgets_updated(&w, 8).await;
    s.caught_up().await;
    w.delete_row(4).await;
    let (c, _) = s.connect(member("bob"), COLL, Some(2)).await;
    assert_eq!(c.frames(), vec!["resync:resume_too_old"]);
    s.stop().await;
}

#[tokio::test]
async fn a_row_removed_between_two_pages_is_a_resync() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(3)).await;
    widgets_updated(&w, 10).await;
    s.caught_up().await;
    s.replayer.set_page_size(2);
    let admin = w.test.admin().clone();
    s.replayer.on_db_page(Arc::new(move |page| {
        let admin = admin.clone();
        Box::pin(async move {
            if page == 1 {
                sqlx::query("DELETE FROM events.outbox WHERE feed_seq = 5")
                    .execute(&admin)
                    .await
                    .unwrap();
            }
        })
    }));
    let (c, _) = s.connect(member("bob"), COLL, Some(0)).await;
    assert_eq!(c.frames(), vec!["resync:resume_too_old"]);
    s.stop().await;
}

#[tokio::test]
async fn a_gap_in_the_database_part_or_the_ring_is_conservative() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let ws = widgets_updated(&w, 2).await;
    w.burn_sequence_value().await;
    for (id, k) in &ws {
        w.update(k, *id, 3).await;
    }
    w.publish().await;
    assert_eq!(w.feed_seqs().await, vec![1, 2, 4, 5]);
    s.caught_up().await;
    let (below, _) = s.connect(member("bob"), COLL, Some(1)).await;
    assert_eq!(below.frames(), vec!["resync:resume_too_old"]);
    let (above, _) = s.connect(member("bob"), COLL, Some(3)).await;
    assert_eq!(change_seqs(&above.frames()), vec![4, 5]);
    s.stop().await;
}

#[tokio::test]
async fn a_client_ahead_of_the_tailer_gets_no_replay_and_one_beyond_the_feed_is_invalid() {
    let w = Arc::new(world().await);
    let mut cfg = config(100);
    cfg.timings.poll_interval = Duration::from_secs(30);
    let (id, k) = w.widget("One").await;
    let s = Stack::start_with(&w, cfg, true).await;
    w.update(&k, id, 2).await;
    w.update(&k, id, 3).await;
    w.publish().await;
    s.tailer.wake();
    s.wait_position(2).await;
    w.update(&k, id, 4).await;
    w.update(&k, id, 5).await;
    w.publish().await; // head 4, the tailer is at 2
    let (c, _) = s.connect(member("bob"), COLL, Some(3)).await;
    assert!(c.frames().is_empty(), "R > P: no replay");
    let (c2, _) = s.connect(member("bob"), COLL, Some(2)).await;
    assert!(c2.frames().is_empty(), "R = P: nothing to replay");
    let (bad, _) = s.connect(member("bob"), COLL, Some(99)).await;
    assert_eq!(bad.frames(), vec!["resync:resume_invalid"]);
    s.tailer.wake();
    s.wait_position(4).await;
    assert_eq!(
        change_seqs(&c.frames()),
        vec![3, 4],
        "delivered live, 3 possibly again"
    );
    s.stop().await;
}

#[tokio::test]
async fn a_replay_that_does_not_fit_half_the_queue_is_a_resync() {
    let w = Arc::new(world().await);
    let mut cfg = config(100);
    cfg.limits.queue_frames = 4;
    let s = Stack::start(&w, cfg).await;
    widgets_updated(&w, 5).await;
    s.caught_up().await;
    let (c, _) = s.connect(member("bob"), COLL, Some(0)).await;
    assert_eq!(c.frames(), vec!["resync:resume_too_old"]);
    let (c, _) = s.connect(member("bob"), COLL, Some(3)).await;
    assert_eq!(
        change_seqs(&c.frames()),
        vec![4, 5],
        "two frames fit in half of four"
    );
    s.stop().await;
}

#[tokio::test]
async fn events_committed_during_the_database_read_arrive_after_the_replay_once() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(3)).await;
    let ws = widgets_updated(&w, 8).await;
    s.caught_up().await;
    s.replayer.set_page_size(2);
    let (w2, hub) = (Arc::clone(&w), Arc::clone(&s.hub));
    let (id, k) = ws[0];
    s.replayer.on_db_page(Arc::new(move |page| {
        let (w, hub, k) = (Arc::clone(&w2), Arc::clone(&hub), k);
        Box::pin(async move {
            if page == 0 {
                w.update(&k, id, 9).await;
                w.publish().await;
                let head = w.head().await;
                for _ in 0..1000 {
                    if hub.position() >= head {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                panic!("the tailer did not dispatch");
            }
        })
    }));
    let (c, _) = s.connect(member("bob"), COLL, Some(0)).await;
    let got = change_seqs(&c.frames());
    assert_eq!(got, seqs(1, 9), "the replay, then the new event once");
    s.stop().await;
}

// ---- folding -------------------------------------------------------------------------------

fn alice_only() -> Acl {
    restricted(&[user_id("alice").as_uuid()])
}

#[tokio::test]
async fn denied_then_restored_while_away_keeps_the_subscription() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (id, k) = w.widget("One").await;
    w.update(&k, id, 2).await; // 1: visible
    w.set_acl(id, alice_only()).await; // 2: narrowed
    w.emit(WIDGET_UPDATED, &k, id, 3, &alice_only()).await; // 3: hidden change
    w.set_acl(id, Acl::org()).await; // 4: restored
    w.publish().await;
    s.caught_up().await;
    let (c, _) = s
        .connect(member("bob"), &[("e", "entity:WG-1")], Some(0))
        .await;
    assert_eq!(
        c.frames(),
        vec!["change:WG-1:1:e", "resync:graph_changed"],
        "kept; the hidden change is not replayed; no forbidden"
    );
    w.update(&k, id, 4).await;
    w.publish().await;
    s.caught_up().await;
    assert_eq!(
        change_seqs(&c.frames()),
        vec![5],
        "live delivery on the same subscription"
    );
    s.stop().await;
}

#[tokio::test]
async fn denied_and_not_restored_replays_nothing_about_the_entity() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (id, k) = w.widget("One").await;
    w.update(&k, id, 2).await; // 1: visible when made
    w.set_acl(id, alice_only()).await; // 2
    w.emit(WIDGET_UPDATED, &k, id, 3, &alice_only()).await; // 3
    w.publish().await;
    s.caught_up().await;
    let (c, _) = s
        .connect(
            member("bob"),
            &[("e", "entity:WG-1"), ("c", "collection:widgets")],
            Some(0),
        )
        .await;
    assert_eq!(
        c.frames(),
        vec!["resync:acl_changed:e", "resync:graph_changed"],
        "no change about the entity at all, not even the one from before the narrowing"
    );
    s.stop().await;
}

#[tokio::test]
async fn a_restore_committed_but_not_published_still_hides_the_entity() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (id, k) = w.widget("One").await;
    w.update(&k, id, 2).await; // 1
    w.set_acl(id, alice_only()).await; // 2
    w.publish().await;
    s.caught_up().await;
    w.set_acl(id, Acl::org()).await; // committed, publisher paused
    let (c, _) = s
        .connect(member("bob"), &[("e", "entity:WG-1")], Some(0))
        .await;
    assert_eq!(
        c.frames(),
        vec!["resync:acl_changed:e", "resync:graph_changed"]
    );
    w.update(&k, id, 3).await;
    w.publish().await;
    s.caught_up().await;
    let frames = c.frames();
    assert_eq!(
        frames,
        vec!["resync:graph_changed", "change:WG-1:4:e"],
        "the restore's item and a later change reach the same subscription"
    );
    s.stop().await;
}

#[tokio::test]
async fn a_denial_dispatched_while_the_replay_is_assembled_leaks_nothing() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (id1, k1) = w.widget("One").await;
    let (id2, k2) = w.widget("Two").await;
    w.update(&k1, id1, 2).await; // 1
    w.update(&k1, id1, 3).await; // 2
    w.update(&k2, id2, 2).await; // 3
    w.publish().await;
    s.caught_up().await;
    let (w2, hub) = (Arc::clone(&w), Arc::clone(&s.hub));
    s.replayer.on_read_done(Arc::new(move |_| {
        let (w, hub) = (Arc::clone(&w2), Arc::clone(&hub));
        Box::pin(async move {
            w.set_acl(id1, alice_only()).await;
            w.publish().await;
            let head = w.head().await;
            for _ in 0..1000 {
                if hub.position() >= head {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the tailer did not dispatch");
        })
    }));
    let (c, _) = s.connect(member("bob"), COLL, Some(0)).await;
    assert_eq!(c.frames(), vec!["change:WG-2:3:c", "resync:graph_changed"]);
    s.stop().await;
}

// ---- links, merges, deletes -------------------------------------------------------------

#[tokio::test]
async fn a_visible_link_resyncs_the_collections_before_its_change() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (a, _) = w.widget("One").await;
    let (b, _) = w.gadget("One").await;
    w.link(a, b).await;
    w.publish().await;
    s.caught_up().await;
    let (c, _) = s
        .connect(
            member("bob"),
            &[
                ("c", "collection:widgets"),
                ("g", "collection:gadgets"),
                ("l", "links:WG-1"),
            ],
            Some(0),
        )
        .await;
    assert_eq!(
        c.frames(),
        vec!["resync:graph_changed:c+g", "change:WG-1:1:l"]
    );
    s.stop().await;
}

#[tokio::test]
async fn a_hidden_link_resyncs_the_holders_subscriptions_without_a_change() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (a, _) = w.widget("One").await;
    let (b, _) = w.gadget_with("Secret", alice_only()).await;
    w.link(a, b).await;
    w.publish().await;
    s.caught_up().await;
    let (c, _) = s
        .connect(
            member("bob"),
            &[
                ("c", "collection:widgets"),
                ("g", "collection:gadgets"),
                ("l", "links:WG-1"),
            ],
            Some(0),
        )
        .await;
    assert_eq!(c.frames(), vec!["resync:graph_changed:c+g+l"]);
    s.stop().await;
}

#[tokio::test]
async fn merges_in_a_replay() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (win, _) = w.widget("Winner").await;
    let (lose, _) = w.widget("Loser").await;
    w.merge(lose, win).await;
    w.publish().await;
    s.caught_up().await;
    let seq = w.head().await;
    let (c, _) = s
        .connect(member("bob"), &[("e", "entity:WG-2")], Some(0))
        .await;
    let frames = c.frames();
    assert_eq!(
        frames.first().map(String::as_str),
        Some("resync:graph_changed")
    );
    assert!(
        frames.iter().any(|f| f == &format!("change:WG-2:{seq}:e")),
        "{frames:?}"
    );

    // a merge the viewer may not see: a refetch, and no winner named anywhere
    let (win, _) = w.widget_with("Winner", alice_only()).await;
    let (lose, _) = w.widget_with("Loser", alice_only()).await;
    w.merge(lose, win).await;
    w.publish().await;
    s.caught_up().await;
    let from = seq;
    let (c, _) = s
        .connect(member("bob"), &[("e", "entity:WG-4")], Some(from))
        .await;
    assert_eq!(c.frames(), vec!["resync:graph_changed"]);
    s.stop().await;
}

#[tokio::test]
async fn deletes_in_a_replay() {
    let w = Arc::new(world().await);
    let s = Stack::start(&w, config(100)).await;
    let (id, k) = w.widget("One").await;
    w.emit(WIDGET_DELETED, &k, id, 2, &Acl::org()).await;
    let (id2, k2) = w.widget_with("Hidden", alice_only()).await;
    w.emit(WIDGET_DELETED, &k2, id2, 2, &alice_only()).await;
    w.publish().await;
    s.caught_up().await;
    let (c, _) = s
        .connect(
            member("bob"),
            &[("a", "entity:WG-1"), ("b", "entity:WG-2")],
            Some(0),
        )
        .await;
    assert_eq!(c.frames(), vec!["resync:graph_changed", "change:WG-1:1:a"]);
    s.stop().await;
}
