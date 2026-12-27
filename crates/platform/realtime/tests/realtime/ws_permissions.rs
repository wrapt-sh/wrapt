//! T16, end to end over a real socket: what a change of permissions does to frames that are
//! queued, replayed or about to arrive (KR8 plan D8, D9, D11,
//! r4 M3, r5 M1).
//!
//! The queued-frame scenarios use a stalled client ([`Server::stalled`]): its writer is blocked,
//! so what the server produces for it waits in its queue until the test reads.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::server::{Server, after_ballast, authenticated_fp, stall_config};
use support::{
    WIDGET_UPDATED, eventually, member, restricted, snapshot, test_config, user_id, world,
};
use wrapt_core::principal::{DataClass, DataClassSet, Principal};
use wrapt_graph::{Acl, Visibility};
use wrapt_realtime::BroadcastMessage;

fn alice_only() -> Acl {
    restricted(&[user_id("alice").as_uuid()])
}

fn revenue() -> Acl {
    Acl {
        visibility: Visibility::Org,
        principals: Vec::new(),
        data_class: Some(DataClass::Revenue),
    }
}

fn rich(name: &str) -> Principal {
    member(name).with_data_classes(DataClassSet::ALL)
}

#[tokio::test]
async fn a_narrowing_removes_the_frames_queued_for_a_slow_client_and_widening_restores_delivery() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await; // WG-1
    let server = Server::start_slow(&world, stall_config()).await;
    let subs = [("c", "collection:widgets"), ("e", "entity:WG-1")];
    let mut ws = server.stalled("bob", &subs).await;

    // changes for the entity pile up behind the ballast, then its ACL is narrowed
    world.update(&key, id, 2).await;
    world.update(&key, id, 3).await;
    server.publish().await;
    world.set_acl(id, alice_only()).await;
    server.publish().await;

    let frames = ws.sync_values().await;
    assert_eq!(
        after_ballast(&frames),
        ["resync:acl_changed:e", "resync:graph_changed"],
        "the queued changes of WG-1 are gone; the entity subscription is told it lost access, \\
         everything else to refetch"
    );

    // the access comes back: the same subscription receives the next change
    world.set_acl(id, Acl::org()).await;
    server.publish().await;
    assert_eq!(ws.sync().await, ["resync:graph_changed"]);
    world.update(&key, id, 4).await;
    server.publish().await;
    let seq = world.head().await;
    assert_eq!(
        ws.sync().await,
        [format!("change:WG-1:{seq}:c+e")],
        "no re-subscribing"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_narrowing_inside_the_replay_range_hides_the_entity_even_when_it_is_readable_again() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await; // WG-1
    world.update(&key, id, 2).await; // 1
    world.set_acl(id, alice_only()).await; // 2
    // a change whose snapshot still says "org" (it was committed against the old ACL, in
    // parallel with the narrowing): visible under its own snapshot, not under the new ACL
    world.update(&key, id, 3).await; // 3
    world.publish_feed().await;
    let server = Server::start(&world, test_config()).await;
    // the restore is committed but the publisher has not published it yet: the entity is
    // readable now (the subscription is accepted), the feed says it is not
    world.set_acl(id, Acl::org()).await;
    let subs = [("e", "entity:WG-1"), ("c", "collection:widgets")];
    let (mut ws, frames) = server.open("bob", &subs, Some(0)).await;
    assert_eq!(
        frames[1..],
        ["resync:acl_changed:e", "resync:graph_changed"],
        "no change about the entity: not the one from before the narrowing, not the one whose \
         snapshot predates it"
    );
    // the restore is published: a refetch, and the next change reaches the same subscription
    server.publish().await;
    assert_eq!(ws.sync().await, ["resync:graph_changed"]);
    world.update(&key, id, 4).await;
    server.publish().await;
    let seq = world.head().await;
    assert_eq!(ws.sync().await, [format!("change:WG-1:{seq}:c+e")]);
    server.stop().await;
}

#[tokio::test]
async fn a_narrowing_followed_by_a_restore_inside_the_replay_range_keeps_the_subscription() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await; // WG-1
    world.update(&key, id, 2).await; // 1
    world.set_acl(id, alice_only()).await; // 2
    world.emit(WIDGET_UPDATED, &key, id, 3, &alice_only()).await; // 3, hidden
    world.set_acl(id, Acl::org()).await; // 4
    world.publish_feed().await;
    let server = Server::start(&world, test_config()).await;
    let (mut ws, frames) = server.open("bob", &[("e", "entity:WG-1")], Some(0)).await;
    assert_eq!(
        frames[1..],
        ["change:WG-1:1:e", "resync:graph_changed"],
        "kept; the hidden change is not replayed; no forbidden"
    );
    world.update(&key, id, 4).await;
    server.publish().await;
    assert_eq!(
        ws.sync().await,
        ["change:WG-1:5:e"],
        "live delivery on the same subscription"
    );
    server.stop().await;
}

#[tokio::test]
async fn access_restored_or_lost_with_no_other_event_resyncs_a_client_watching_the_links() {
    let world = Arc::new(world().await);
    let (x, _) = world.widget("Holder").await; // WG-1
    let (r, _) = world.widget("Linked").await; // WG-2
    world.link(x, r).await;
    world.publish_feed().await;
    let server = Server::start(&world, test_config()).await;
    let subs = [
        ("l", "links:WG-1"),
        ("c", "collection:widgets"),
        ("a", "activity:home"),
    ];
    let (mut ws, _) = server.open("bob", &subs, None).await;

    // R becomes unreadable for bob: nothing else happens, and the lists he holds refetch
    world.set_acl(r, alice_only()).await;
    server.publish().await;
    assert_eq!(ws.sync().await, ["resync:graph_changed"]);
    // and readable again
    world.set_acl(r, Acl::org()).await;
    server.publish().await;
    assert_eq!(ws.sync().await, ["resync:graph_changed"]);
    server.stop().await;
}

#[tokio::test]
async fn a_principal_that_loses_a_data_class_is_not_sent_what_was_queued_under_the_old_one() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget_with("Revenue", revenue()).await; // WG-1
    let mut config = stall_config();
    config.timings.reauth_interval = Duration::from_millis(300);
    let server = Server::start_slow(&world, config).await;
    server
        .auth
        .set_session("sess-dave", authenticated_fp(rich("dave"), "fp-1"));
    let subs = [
        ("c", "collection:widgets"),
        ("a", "activity:home"),
        ("e", "entity:WG-1"),
        ("u", "user:me"),
    ];
    let mut ws = server.stalled("dave", &subs).await;
    assert_eq!(server.realtime.hub().stats().subscriptions, 4);

    // frames of the data class and frames of none queue up behind the ballast
    world.emit(WIDGET_UPDATED, &key, id, 2, &revenue()).await;
    world.update_many(500, 1).await; // WG-500, org
    let (open_id, _) = world.widget("Open").await; // WG-2, org
    server.publish().await;
    let head = world.head().await;
    // activity notices are judged with the current ACL of the entities they name, so each
    // names a registered entity
    for (n, subject, subject_id, acl) in [
        ("n1", "WG-1", id, revenue()),
        ("n2", "WG-2", open_id, Acl::org()),
    ] {
        server.broadcaster.publish(BroadcastMessage::Activity {
            related_ids: Vec::new(),
            id: n.to_owned(),
            reference: subject.to_owned(),
            kind: "activity.entry.created".to_owned(),
            notable: true,
            acl: snapshot(&acl),
            subject_id,
        });
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    // the user's grants change: the next re-authentication brings a new fingerprint
    server
        .auth
        .set_session("sess-dave", authenticated_fp(member("dave"), "fp-2"));
    eventually(|| async { server.realtime.hub().stats().subscriptions == 3 }).await;

    let frames = ws.sync_values().await;
    assert_eq!(
        after_ballast(&frames),
        [
            format!("change:WG-500:{head}:c"),
            "notify:a:activity.entry.created:WG-2".to_owned(),
            "error:e:forbidden".to_owned(),
            "resync:graph_changed".to_owned(),
            "notify:u:identity.grant.changed".to_owned(),
        ],
        "nothing of the lost class was delivered; then the refusal, the refetch and the notice"
    );
    server.stop().await;
}
