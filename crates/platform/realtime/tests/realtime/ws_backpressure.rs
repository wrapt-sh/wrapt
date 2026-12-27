//! T16, end to end over a real socket: a client that stops reading, and the coalescing of what
//! waits for it (KR8 plan D12).
//!
//! A client "stops reading" with a small receive buffer on its side and a small send buffer on
//! the server's ([`Server::start_slow`], [`Server::slow_session`]): once a few hundred kilobytes
//! are in flight the server's writer blocks and every later frame waits in the connection's
//! queue, which is where the rules under test apply.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::Value;
use support::server::{End, Server, after_ballast, seq_of, stall_config};
use support::{eventually, test_config, world};

const COLL: &[(&str, &str)] = &[("c", "collection:widgets")];
const N: u64 = 3_000;

fn absorb(frame: &Value, refs: &mut BTreeSet<String>, last: &mut u64) {
    if frame["t"] == "change" {
        refs.insert(frame["ref"].as_str().unwrap().to_owned());
        *last = frame["feed_seq"].as_u64().unwrap();
    }
}

#[tokio::test]
async fn a_slow_consumer_is_closed_with_4008_and_resumes_without_losing_a_change() {
    let world = Arc::new(world().await);
    let mut config = test_config();
    config.limits.queue_frames = 1_000;
    let server = Server::start_slow(&world, config).await;

    // a client that keeps up
    let (mut fast, _) = server.open("bob", COLL, None).await;
    let reader = tokio::spawn(async move {
        let mut refs = BTreeSet::new();
        let mut last = 0;
        while refs.len() < usize::try_from(N).unwrap() {
            let frame = fast.next_frame().await.expect("frames until all arrive");
            absorb(&frame, &mut refs, &mut last);
        }
        refs
    });
    // a client that stops reading after its welcome
    let mut slow = server.slow_session("carol").await;
    slow.hello(COLL, None).await;
    let p = slow.welcome_seq().await;

    world.publish_many(1, N).await;
    server.caught_up().await;
    eventually(|| async { server.realtime.hub().stats().slow_consumer_closes == 1 }).await;

    let produced: BTreeSet<String> = (1..=N).map(|i| format!("WG-{i}")).collect();
    assert_eq!(
        reader.await.unwrap(),
        produced,
        "the other client got everything"
    );

    // the slow client reads what reached it, then the close
    let mut before = BTreeSet::new();
    let mut last = p;
    let end = loop {
        match slow.next_frame().await {
            Ok(frame) => absorb(&frame, &mut before, &mut last),
            Err(end) => break end,
        }
    };
    assert!(matches!(&end, End::Closed(4008, _)), "{end:?}");
    assert!(before.len() < produced.len(), "{}", before.len());

    // Reconnecting to the same server: what it missed does not fit in half the queue, so it is
    // told to refetch instead (nothing is lost silently).
    let (_, frames) = server.open("carol", COLL, Some(last)).await;
    assert_eq!(frames[1..], ["resync:resume_too_old"], "{frames:?}");

    // Another instance, with room for the replay, serves it from the database: what the client
    // saw before the close and what it gets now are exactly what was produced.
    let mut roomy = test_config();
    roomy.limits.queue_frames = 10_000;
    roomy.limits.queue_bytes = 64 << 20;
    let other = Server::start(&world, roomy).await;
    let mut slow_again = other.session("carol").await;
    slow_again.hello(COLL, Some(last)).await;
    let mut after = BTreeSet::new();
    let mut seqs = Vec::new();
    let mut last_after = last;
    while after.len() < produced.len() - before.len() {
        let frame = slow_again.next_frame().await.expect("the replay");
        let mut one = BTreeSet::new();
        absorb(&frame, &mut one, &mut last_after);
        if frame["t"] == "change" {
            seqs.push(frame["feed_seq"].as_u64().unwrap());
        }
        after.extend(one);
    }
    assert_eq!(
        slow_again.sync().await,
        Vec::<String>::new(),
        "nothing more"
    );
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "in order, no duplicates"
    );
    assert!(seqs.iter().all(|s| *s > last));
    assert!(before.is_disjoint(&after), "no ref twice");
    let all: BTreeSet<String> = before.union(&after).cloned().collect();
    assert_eq!(all, produced, "not one change lost");
    other.stop().await;
    server.stop().await;
}

// ---- coalescing ---------------------------------------------------------------------------

fn coalescing_config() -> wrapt_realtime::RealtimeConfig {
    stall_config()
}

#[tokio::test]
async fn a_link_change_and_an_entity_change_of_one_ref_both_arrive_in_either_order() {
    let world = Arc::new(world().await);
    let (x1, _) = world.widget("Link first").await; // WG-1
    let (other, _) = world.widget("Other end").await; // WG-2
    let (x3, k3) = world.widget("Entity first").await; // WG-3
    let (x5, k5) = world.widget("Control").await; // WG-4
    let _ = x5;
    let server = Server::start_slow(&world, coalescing_config()).await;
    let subs = [
        ("c", "collection:widgets"),
        ("l1", "links:WG-1"),
        ("e1", "entity:WG-1"),
        ("l3", "links:WG-3"),
        ("e3", "entity:WG-3"),
        ("e4", "entity:WG-4"),
    ];
    let mut ws = server.stalled("carol", &subs).await;

    // order 1: the link of WG-1, then a change of WG-1
    world.link(x1, other).await;
    server.publish().await;
    let link1 = world.head().await;
    world.update(&"WG-1".parse().unwrap(), x1, 2).await;
    server.publish().await;
    let change1 = world.head().await;
    // order 2: a change of WG-3, then its link
    world.update(&k3, x3, 2).await;
    server.publish().await;
    let change3 = world.head().await;
    world.link(x3, other).await;
    server.publish().await;
    let link3 = world.head().await;
    // control: two changes of one ref coalesce, so the queue is above half
    world.update(&k5, x5, 2).await;
    server.publish().await;
    world.update(&k5, x5, 3).await;
    server.publish().await;
    let control = world.head().await;

    let frames = ws.sync_values().await;
    let got = after_ballast(&frames);
    let changes: Vec<&String> = got.iter().filter(|f| f.starts_with("change:")).collect();
    assert_eq!(
        changes,
        [
            &format!("change:WG-1:{link1}:l1"),
            &format!("change:WG-1:{change1}:c+e1"),
            &format!("change:WG-3:{change3}:c+e3"),
            &format!("change:WG-3:{link3}:l3"),
            &format!("change:WG-4:{control}:c+e4"),
        ],
        "both kinds of change of one ref arrive; the two entity changes of WG-4 became one \
         ({got:?})"
    );
    server.stop().await;
}

#[tokio::test]
async fn links_that_were_queued_apart_all_reach_a_client_that_resumes_between_them() {
    let world = Arc::new(world().await);
    let (x, _) = world.widget("X").await; // WG-1
    let (a, _) = world.widget("A").await; // WG-2
    let (b, _) = world.widget("B").await; // WG-3
    let server = Server::start_slow(&world, coalescing_config()).await;
    let subs = [
        ("c", "collection:widgets"),
        ("lx", "links:WG-1"),
        ("la", "links:WG-2"),
        ("lb", "links:WG-3"),
    ];
    let mut ws = server.stalled("carol", &subs).await;

    world.link(x, a).await; // n
    server.publish().await;
    let n = world.head().await;
    world.update_many(9, 1).await; // n + 1, unrelated
    server.publish().await;
    world.link(x, b).await; // n + 2
    server.publish().await;
    assert_eq!(world.head().await, n + 2);

    // the client reads up to and including n + 1, then goes away
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut unscoped = false;
    loop {
        let frame = ws.next_frame().await.expect("frames up to n + 1");
        note(&frame, &mut seen, &mut unscoped);
        if frame["t"] == "change" && frame["feed_seq"].as_u64() == Some(n + 1) {
            break;
        }
    }
    drop(ws);

    let mut again = server.session("carol").await;
    again.hello(&subs, Some(n + 1)).await;
    let replay = again.sync_values().await;
    for frame in &replay {
        note(frame, &mut seen, &mut unscoped);
    }
    let changes: Vec<u64> = replay
        .iter()
        .filter(|f| f["t"] == "change")
        .map(|f| f["feed_seq"].as_u64().unwrap())
        .collect();
    assert_eq!(
        changes,
        [n + 2],
        "the link after the unrelated change is replayed"
    );
    for sub in ["la", "lb", "lx"] {
        assert!(
            unscoped || seen.contains(sub),
            "links subscription {sub} was never invalidated: {seen:?}"
        );
    }
    assert!(!unscoped, "the test means to see them by change frames");
    assert_eq!(seq_of(&format!("change:WG-1:{n}:x")), n);
    server.stop().await;
}

/// Adds the subscriptions a `change` or `resync` frame names; `unscoped` for a resync of all.
fn note(frame: &Value, seen: &mut BTreeSet<String>, unscoped: &mut bool) {
    match frame["t"].as_str().unwrap() {
        "change" => seen.extend(
            frame["subs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_owned()),
        ),
        "resync" => match frame["subs"].as_array() {
            Some(subs) => seen.extend(subs.iter().map(|s| s.as_str().unwrap().to_owned())),
            None => *unscoped = true,
        },
        _ => {}
    }
}
