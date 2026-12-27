//! T16, end to end over a real socket: resuming after a disconnect, from the ring, from the
//! database and with a resync (KR8 plan D8).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;

use support::server::{Server, seq_of};
use support::{test_config, world};
use wrapt_realtime::RealtimeConfig;

const COLL: &[(&str, &str)] = &[("c", "collection:widgets")];

fn seqs(from: u64, to: u64) -> Vec<u64> {
    (from..=to).collect()
}

fn change_seqs(frames: &[String]) -> Vec<u64> {
    frames
        .iter()
        .filter(|f| f.starts_with("change:"))
        .map(|f| seq_of(f))
        .collect()
}

fn small_ring(ring: usize) -> RealtimeConfig {
    let mut config = test_config();
    config.limits.ring_items = ring;
    config
}

#[tokio::test]
async fn resume_within_the_buffer_replays_exactly_the_missed_changes_then_goes_live() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let (mut ws, frames) = server.open("bob", COLL, None).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert!(frames[0].starts_with("welcome:"), "{frames:?}");

    world.update_many(1, 1).await;
    server.publish().await;
    let seen = change_seqs(&ws.sync().await);
    assert_eq!(seen.len(), 1);
    let last = seen[0];
    drop(ws);

    world.update_many(2, 3).await;
    server.publish().await;
    let (mut ws, frames) = server.open("bob", COLL, Some(last)).await;
    assert_eq!(
        change_seqs(&frames),
        seqs(last + 1, last + 3),
        "exactly the three, in order: {frames:?}"
    );
    assert_eq!(frames.len(), 4, "the welcome and the three: {frames:?}");
    assert!(frames[0].starts_with("welcome:"), "the welcome comes first");

    world.update_many(5, 1).await;
    server.publish().await;
    assert_eq!(change_seqs(&ws.sync().await), vec![last + 4], "then live");
    server.stop().await;
}

#[tokio::test]
async fn resume_from_the_database_when_the_ring_no_longer_holds_the_gap() {
    let world = Arc::new(world().await);
    // A ring of 5 items: 20 changes while away leave 15 of them to the database part.
    let server = Server::start(&world, small_ring(5)).await;
    let (mut ws, _) = server.open("bob", COLL, None).await;
    world.update_many(1, 1).await;
    server.publish().await;
    let last = change_seqs(&ws.sync().await)[0];
    drop(ws);

    world.update_many(2, 20).await;
    server.publish().await;
    let base = server.realtime.hub().position();
    assert_eq!(base, last + 20);
    let (mut ws, frames) = server.open("bob", COLL, Some(last)).await;
    let got = change_seqs(&frames);
    assert_eq!(
        got,
        seqs(last + 1, last + 20),
        "the exact set, in order, no duplicates: {frames:?}"
    );
    assert!(
        ws.try_frame(std::time::Duration::from_millis(100))
            .await
            .is_none()
    );
    server.stop().await;
}

#[tokio::test]
async fn more_changes_than_the_database_window_is_a_resync() {
    let world = Arc::new(world().await);
    let mut config = small_ring(2);
    config.limits.replay_db_events = 3;
    let server = Server::start(&world, config).await;
    world.update_many(1, 8).await;
    server.publish().await;
    let (_, frames) = server.open("bob", COLL, Some(0)).await;
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert_eq!(frames[1], "resync:resume_too_old");
    // exactly the window is fine
    let (_, frames) = server.open("bob", COLL, Some(3)).await;
    assert_eq!(change_seqs(&frames), seqs(4, 8), "{frames:?}");
    server.stop().await;
}

#[tokio::test]
async fn a_row_removed_from_the_database_part_is_a_resync() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, small_ring(3)).await;
    world.update_many(1, 8).await;
    server.publish().await;
    world.delete_row(4).await;
    let (_, frames) = server.open("bob", COLL, Some(2)).await;
    assert_eq!(frames[1..], ["resync:resume_too_old"], "{frames:?}");
    server.stop().await;
}

#[tokio::test]
async fn a_gap_in_the_feed_is_a_resync_from_below_and_a_replay_from_above() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, small_ring(100)).await;
    world.update_many(1, 2).await;
    server.publish().await;
    world.burn_sequence_value().await;
    world.update_many(3, 2).await;
    server.publish().await;
    assert_eq!(world.feed_seqs().await, vec![1, 2, 4, 5]);
    let (_, below) = server.open("bob", COLL, Some(1)).await;
    assert_eq!(below[1..], ["resync:resume_too_old"], "{below:?}");
    let (_, above) = server.open("bob", COLL, Some(3)).await;
    assert_eq!(change_seqs(&above), vec![4, 5], "{above:?}");
    server.stop().await;
}
