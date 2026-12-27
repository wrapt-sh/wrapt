//! T16, end to end over a real socket: what links, deletes, restores and merges tell a client
//! to refetch (KR8 plan D9), live and in a resume.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;

use support::server::{Server, wire};
use support::{restricted, test_config, user_id, world};
use wrapt_graph::Acl;

fn alice_only() -> Acl {
    restricted(&[user_id("alice").as_uuid()])
}

/// The feed position in a `welcome:<seq>` description.
fn welcome_seq(frames: &[String]) -> u64 {
    frames[0].strip_prefix("welcome:").unwrap().parse().unwrap()
}

fn subs_of(description: &str, prefix: &str) -> BTreeSet<String> {
    description
        .strip_prefix(prefix)
        .unwrap_or_else(|| panic!("{description} does not start with {prefix}"))
        .split('+')
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_link_created_and_removed_resyncs_both_lists_before_the_link_change_live_and_resumed() {
    let world = Arc::new(world().await);
    let (a, _) = world.widget("One").await;
    let (b, _) = world.gadget("One").await;
    let server = Server::start(&world, test_config()).await;
    let subs = [
        ("c", "collection:widgets"),
        ("g", "collection:gadgets"),
        ("l", "links:WG-1"),
    ];
    let (mut ws, frames) = server.open("bob", &subs, None).await;
    let p = welcome_seq(&frames);

    world.link(a, b).await;
    server.publish().await;
    let created = world.head().await;
    assert_eq!(
        ws.sync().await,
        vec![
            "resync:graph_changed:c+g".to_owned(),
            format!("change:WG-1:{created}:l")
        ],
        "the lists are told to refetch before the link change"
    );

    world.unlink(a, b).await;
    server.publish().await;
    let removed = world.head().await;
    assert_eq!(
        ws.sync().await,
        vec![
            "resync:graph_changed:c+g".to_owned(),
            format!("change:WG-1:{removed}:l")
        ]
    );

    // a resume replays both link changes, each after a resync of the lists (an identical
    // resync that is still queued is not queued twice, so one serves both)
    let (_, frames) = server.open("bob", &subs, Some(p)).await;
    assert_eq!(
        frames[1..],
        [
            "resync:graph_changed:c+g".to_owned(),
            format!("change:WG-1:{created}:l"),
            format!("change:WG-1:{removed}:l"),
        ],
        "{frames:?}"
    );
    // resuming from between them: the second change comes with its own resync
    let (_, frames) = server.open("bob", &subs, Some(created)).await;
    assert_eq!(
        frames[1..],
        [
            "resync:graph_changed:c+g".to_owned(),
            format!("change:WG-1:{removed}:l"),
        ],
        "{frames:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_client_that_leaves_after_the_resync_but_before_the_change_gets_both_again() {
    let world = Arc::new(world().await);
    let (a, _) = world.widget("One").await;
    let (b, _) = world.gadget("One").await;
    let server = Server::start(&world, test_config()).await;
    let subs = [
        ("c", "collection:widgets"),
        ("g", "collection:gadgets"),
        ("l", "links:WG-1"),
    ];
    let mut ws = server.session("bob").await;
    ws.hello(&subs, None).await;
    let p = ws.welcome_seq().await;

    world.link(a, b).await;
    server.publish().await;
    let created = world.head().await;
    let resync = ws.next_frame().await.unwrap();
    assert_eq!(support::describe(&resync), "resync:graph_changed:c+g");
    drop(ws); // before the change frame is processed: the client's position is still `p`

    let (_, frames) = server.open("bob", &subs, Some(p)).await;
    assert_eq!(
        frames[1..],
        [
            "resync:graph_changed:c+g".to_owned(),
            format!("change:WG-1:{created}:l")
        ],
        "{frames:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn deleting_and_restoring_an_entity_resyncs_its_links_before_each_change() {
    let world = Arc::new(world().await);
    let (x, _) = world.widget("Holder").await; // WG-1
    let (r, rk) = world.widget("Linked").await; // WG-2
    world.link(x, r).await;
    world.publish().await;
    let server = Server::start(&world, test_config()).await;
    let subs = [("l", "links:WG-1"), ("c", "collection:widgets")];
    let (mut ws, frames) = server.open("bob", &subs, None).await;
    let p = welcome_seq(&frames);

    world.delete_widget(&rk, r, 2, &Acl::org()).await;
    server.publish().await;
    let deleted = world.head().await;
    assert_eq!(
        ws.sync().await,
        vec![
            "resync:graph_changed".to_owned(),
            format!("change:WG-2:{deleted}:c")
        ]
    );

    // a resume that covers only the deletion
    let (_, frames) = server.open("bob", &subs, Some(p)).await;
    assert_eq!(
        frames[1..],
        [
            "resync:graph_changed".to_owned(),
            format!("change:WG-2:{deleted}:c")
        ],
        "{frames:?}"
    );

    world.restore_widget(&rk, r, 3, &Acl::org()).await;
    server.publish().await;
    let restored = world.head().await;
    assert_eq!(
        ws.sync().await,
        vec![
            "resync:graph_changed".to_owned(),
            format!("change:WG-2:{restored}:c")
        ]
    );
    // a resume that covers only the restore
    let (_, frames) = server.open("bob", &subs, Some(deleted)).await;
    assert_eq!(
        frames[1..],
        [
            "resync:graph_changed".to_owned(),
            format!("change:WG-2:{restored}:c")
        ],
        "{frames:?}"
    );
    // one that covers both: the two changes of one ref coalesce into the newer, which keeps
    // its resync before it
    let (_, frames) = server.open("bob", &subs, Some(p)).await;
    assert_eq!(
        frames[1..],
        [
            "resync:graph_changed".to_owned(),
            format!("change:WG-2:{restored}:c")
        ],
        "{frames:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_hidden_link_resyncs_the_holders_subscriptions_and_sends_no_link_change() {
    let world = Arc::new(world().await);
    let (a, _) = world.widget("Org widget").await; // WG-1
    let (b, _) = world.gadget_with("Secret", alice_only()).await; // GD-1
    let server = Server::start(&world, test_config()).await;
    let subs = [
        ("c", "collection:widgets"),
        ("g", "collection:gadgets"),
        ("lw", "links:WG-1"),
        ("lg", "links:GD-1"),
    ];
    let everything: BTreeSet<String> = ["c", "g", "lw", "lg"].map(str::to_owned).into();

    // alice reads both endpoints: the link is hidden from her all the same (the item's
    // snapshot is the conjunction), so she is told to refetch what she holds, and nothing else
    let (mut alice, frames) = server.open("alice", &subs, None).await;
    let p = welcome_seq(&frames);
    assert_eq!(frames.len(), 1, "{frames:?}");
    world.link(a, b).await;
    server.publish().await;
    let live = alice.sync().await;
    assert_eq!(live.len(), 1, "no link change frame: {live:?}");
    assert_eq!(subs_of(&live[0], "resync:graph_changed:"), everything);

    let (_, frames) = server.open("alice", &subs, Some(p)).await;
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert_eq!(subs_of(&frames[1], "resync:graph_changed:"), everything);

    // bob reads only the widget end: he holds three of the four subscriptions (the gadget's
    // links are refused to him), and is told about those only
    let bob_subs = &subs[..3];
    let (_, frames) = server.open("bob", bob_subs, Some(p)).await;
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert_eq!(
        subs_of(&frames[1], "resync:graph_changed:"),
        ["c", "g", "lw"].map(str::to_owned).into()
    );
    server.stop().await;
}

#[tokio::test]
async fn a_merge_resyncs_the_links_of_the_winner_live_and_resumed() {
    let world = Arc::new(world().await);
    let (x, _) = world.widget("Holder").await; // WG-1
    let (loser, _) = world.widget("Loser").await; // WG-2
    let (winner, _) = world.widget("Winner").await; // WG-3
    world.link(x, loser).await;
    world.publish().await;
    let server = Server::start(&world, test_config()).await;
    let subs = [
        ("lx", "links:WG-1"),
        ("lw", "links:WG-3"),
        ("c", "collection:widgets"),
    ];
    let (mut ws, frames) = server.open("bob", &subs, None).await;
    let p = welcome_seq(&frames);

    world.merge(loser, winner).await;
    server.publish().await;
    let merged = world.head().await;
    // links are repointed to the winner without link events: one refetch of everything, then
    // the merge itself on the loser's collection
    assert_eq!(
        ws.sync().await,
        vec![
            "resync:graph_changed".to_owned(),
            format!("change:WG-2:{merged}:c")
        ]
    );
    let (_, frames) = server.open("bob", &subs, Some(p)).await;
    assert_eq!(
        frames[1..],
        [
            "resync:graph_changed".to_owned(),
            format!("change:WG-2:{merged}:c")
        ],
        "{frames:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_merge_into_an_entity_the_viewer_cannot_read_never_names_the_winner() {
    let world = Arc::new(world().await);
    let (loser, _) = world.widget("Loser").await; // WG-1, org
    let (winner, wk) = world.widget_with("Winner", alice_only()).await; // WG-2
    let server = Server::start(&world, test_config()).await;
    let subs = [("e", "entity:WG-1"), ("c", "collection:widgets")];
    let (mut bob, frames) = server.open("bob", &subs, None).await;
    let p = welcome_seq(&frames);
    let (mut alice, _) = server.open("alice", &subs, None).await;

    world.merge(loser, winner).await;
    server.publish().await;

    let seen = bob.sync_values().await;
    let described: Vec<String> = seen.iter().map(support::describe).collect();
    assert_eq!(described, vec!["resync:graph_changed"], "{seen:?}");
    // alice reads both ends, but the merge's snapshot is the conjunction of the two ACLs,
    // which no one sees: she is told to refetch, and nothing more
    assert_eq!(alice.sync().await, vec!["resync:graph_changed".to_owned()]);

    // and in a resume
    let mut ws = server.session("bob").await;
    ws.hello(&subs, Some(p)).await;
    let raw = ws.sync_values().await;
    let text = serde_json::to_string(&raw).unwrap();
    assert!(
        !text.contains(&wk.to_string()),
        "the winner is named: {text}"
    );
    assert_eq!(
        raw.iter().map(wire).collect::<Vec<_>>(),
        vec![
            "error:e:forbidden".to_owned(),
            format!("welcome:{}", raw[1]["feed_seq"]),
            "resync:graph_changed".to_owned()
        ],
        "{text}"
    );
    server.stop().await;
}
