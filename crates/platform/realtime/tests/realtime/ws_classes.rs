//! Multi-class entities over a real socket (ADR-0009 "As built (multi-class-entities)", ADR-0005):
//! a frame or an activity notice about an entity with several data classes goes only to a
//! principal who holds every one of them, live, in a replay and after a principal swap; and an
//! activity notice is judged with the current ACL of the entities it names (plan D8).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::server::{Server, after_ballast, authenticated_fp, stall_config};
use support::{eventually, narrowed_token, restricted, scoped_world, test_config, user_id};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_events::AclSnapshot;
use wrapt_graph::Acl;
use wrapt_realtime::BroadcastMessage;

fn two() -> DataClassSet {
    [DataClass::Revenue, DataClass::CrmPii]
        .into_iter()
        .collect()
}

fn two_class_snapshot() -> AclSnapshot {
    AclSnapshot::org().with_classes(two())
}

fn activity(
    id: &str,
    reference: &str,
    subject_id: Uuid,
    related_ids: &[Uuid],
    acl: AclSnapshot,
) -> BroadcastMessage {
    BroadcastMessage::Activity {
        id: id.to_owned(),
        reference: reference.to_owned(),
        kind: "activity.entry.created".to_owned(),
        notable: false,
        acl,
        subject_id,
        related_ids: related_ids.to_vec(),
    }
}

/// Sessions: `narrow` (a token with `dc:revenue` only) and `wide` (both `dc:` scopes) hold both
/// classes as a person.
fn sign_in(server: &Server) {
    server.auth.set_session(
        "sess-bob",
        authenticated_fp(narrowed_token("bob", &[DataClass::Revenue]), "fp-1"),
    );
    server.auth.set_session(
        "sess-carol",
        authenticated_fp(
            narrowed_token("carol", &[DataClass::Revenue, DataClass::CrmPii]),
            "fp-1",
        ),
    );
}

#[tokio::test]
async fn a_token_narrowed_to_one_class_gets_no_frame_and_no_notice_for_a_two_class_entity() {
    let world = Arc::new(scoped_world().await);
    let (id, key) = world.widget_classes("Thread", two()).await; // WG-1
    let server = Server::start(&world, test_config()).await;
    sign_in(&server);
    let subs = [("c", "collection:widgets"), ("a", "activity:home")];
    let (mut narrow, _) = server.open("bob", &subs, None).await;
    let (mut wide, _) = server.open("carol", &subs, None).await;

    world.update_classes(&key, id, 2, two()).await;
    server.publish().await;
    let seq = world.head().await;
    assert_eq!(wide.sync().await, [format!("change:WG-1:{seq}:c")]);
    assert_eq!(narrow.sync().await, Vec::<String>::new(), "no change frame");

    let mut notice = activity("n1", "WG-1", id, &[], two_class_snapshot());
    if let BroadcastMessage::Activity { notable, .. } = &mut notice {
        *notable = true;
    }
    server.broadcaster.publish(notice);
    assert_eq!(
        wide.until("notify:a:activity.entry.created:WG-1")
            .await
            .len(),
        0
    );
    assert_eq!(
        narrow.sync().await,
        Vec::<String>::new(),
        "no activity notice"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_replay_applies_the_same_rule() {
    let world = Arc::new(scoped_world().await);
    let (id, key) = world.widget_classes("Thread", two()).await; // WG-1
    world.update_classes(&key, id, 2, two()).await;
    world.publish_feed().await;
    let server = Server::start(&world, test_config()).await;
    sign_in(&server);
    let subs = [("c", "collection:widgets")];
    let (_, narrow) = server.open("bob", &subs, Some(0)).await;
    let (_, wide) = server.open("carol", &subs, Some(0)).await;
    assert!(
        !narrow.iter().any(|f| f.starts_with("change:")),
        "narrowed: {narrow:?}"
    );
    assert!(
        wide.iter().any(|f| f.starts_with("change:WG-1:")),
        "wide: {wide:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_principal_that_loses_one_class_of_a_two_class_entity_is_not_sent_what_was_queued() {
    let world = Arc::new(scoped_world().await);
    let (id, key) = world.widget_classes("Thread", two()).await; // WG-1
    let mut config = stall_config();
    config.timings.reauth_interval = Duration::from_millis(300);
    let server = Server::start_slow(&world, config).await;
    server.auth.set_session(
        "sess-dave",
        authenticated_fp(
            narrowed_token("dave", &[DataClass::Revenue, DataClass::CrmPii]),
            "fp-1",
        ),
    );
    let subs = [("c", "collection:widgets"), ("e", "entity:WG-1")];
    let mut ws = server.stalled("dave", &subs).await;

    world.update_classes(&key, id, 2, two()).await;
    world.update_many(500, 1).await; // WG-500, org
    server.publish().await;
    let head = world.head().await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    // the token loses `dc:crm.pii`: the next re-authentication brings a new fingerprint
    server.auth.set_session(
        "sess-dave",
        authenticated_fp(narrowed_token("dave", &[DataClass::Revenue]), "fp-2"),
    );
    eventually(|| async { server.realtime.hub().stats().subscriptions == 1 }).await;

    let frames = ws.sync_values().await;
    assert_eq!(
        after_ballast(&frames),
        [
            format!("change:WG-500:{head}:c"),
            "error:e:forbidden".to_owned(),
            "resync:graph_changed".to_owned(),
        ],
        "the queued change of the two-class entity is gone"
    );
    server.stop().await;
}

fn alice_only() -> Acl {
    restricted(&[user_id("alice").as_uuid()])
}

fn listing(principals: &[&str]) -> AclSnapshot {
    AclSnapshot::restricted(principals.iter().map(|n| user_id(n).as_uuid()).collect())
}

/// Two members in the subject's ACL, both watching `activity:WG-1`.
async fn delayed() -> (
    Arc<support::World>,
    Server,
    support::server::Ws,
    support::server::Ws,
    (Uuid, Uuid),
) {
    let world = Arc::new(support::world().await);
    let (subject, _) = world
        .widget_with(
            "Subject",
            restricted(&[user_id("alice").as_uuid(), user_id("bob").as_uuid()]),
        )
        .await; // WG-1
    let (other, _) = world
        .widget_with(
            "Other",
            restricted(&[user_id("alice").as_uuid(), user_id("bob").as_uuid()]),
        )
        .await; // WG-2
    let server = Server::start(&world, test_config()).await;
    let (alice, _) = server.open("alice", &[("a", "activity:WG-1")], None).await;
    let (bob, _) = server.open("bob", &[("a", "activity:WG-1")], None).await;
    (world, server, alice, bob, (subject, other))
}

const DELIVERED: &str = "notify:a:activity.entry.created:WG-1";

#[tokio::test]
async fn a_delayed_notice_is_not_delivered_to_a_member_removed_since() {
    let (world, server, mut alice, mut bob, (subject, _)) = delayed().await;
    // the notice lists bob (it was judged when the event happened); bob is removed before it is
    // published, and the graph event has not been published yet either
    world.set_acl(subject, alice_only()).await;
    server.broadcaster.publish(activity(
        "n1",
        "WG-1",
        subject,
        &[],
        listing(&["alice", "bob"]),
    ));
    assert_eq!(alice.until(DELIVERED).await.len(), 0, "a remaining member");
    assert_eq!(bob.sync().await, Vec::<String>::new(), "the removed member");
    server.stop().await;
}

#[tokio::test]
async fn a_delayed_notice_is_not_delivered_when_a_related_entity_was_hidden_since() {
    let (world, server, mut alice, mut bob, (subject, other)) = delayed().await;
    world.set_acl(other, alice_only()).await;
    server.broadcaster.publish(activity(
        "n1",
        "WG-1",
        subject,
        &[other],
        listing(&["alice", "bob"]),
    ));
    assert_eq!(alice.until(DELIVERED).await.len(), 0);
    assert_eq!(bob.sync().await, Vec::<String>::new());
    server.stop().await;
}

#[tokio::test]
async fn a_delayed_notice_is_dropped_when_the_subject_or_a_related_entity_was_deleted() {
    let (world, server, mut alice, mut bob, (subject, other)) = delayed().await;
    // a related entity in the trash
    let mut tx = world.widgets_tx().await;
    world.graph.delete(&mut tx, other).await.unwrap();
    tx.commit().await.unwrap();
    server.broadcaster.publish(activity(
        "n1",
        "WG-1",
        subject,
        &[other],
        listing(&["alice", "bob"]),
    ));
    // a notice about an unknown entity is dropped too
    server.broadcaster.publish(activity(
        "n2",
        "WG-1",
        Uuid::now_v7(),
        &[],
        listing(&["alice", "bob"]),
    ));
    assert_eq!(alice.sync().await, Vec::<String>::new());
    assert_eq!(bob.sync().await, Vec::<String>::new());

    // the subject deleted
    let mut tx = world.widgets_tx().await;
    world.graph.delete(&mut tx, subject).await.unwrap();
    tx.commit().await.unwrap();
    server.broadcaster.publish(activity(
        "n3",
        "WG-1",
        subject,
        &[],
        listing(&["alice", "bob"]),
    ));
    assert_eq!(alice.sync().await, Vec::<String>::new());
    assert_eq!(bob.sync().await, Vec::<String>::new());
    server.stop().await;
}

#[tokio::test]
async fn a_notice_for_live_entities_is_delivered_and_a_failed_lookup_raises_a_discontinuity() {
    let (world, server, mut alice, mut bob, (subject, _)) = delayed().await;
    let n = activity("ok", "WG-1", subject, &[], listing(&["alice", "bob"]));
    server.broadcaster.publish(n);
    assert_eq!(alice.until(DELIVERED).await.len(), 0);
    assert_eq!(bob.until(DELIVERED).await.len(), 0);

    // the lookup fails: the notice is not delivered, the subscribers are told to refetch
    sqlx::query("ALTER TABLE graph.entity RENAME TO entity_unavailable")
        .execute(world.test.admin())
        .await
        .unwrap();
    server.broadcaster.publish(activity(
        "lost",
        "WG-1",
        subject,
        &[],
        listing(&["alice", "bob"]),
    ));
    assert_eq!(alice.until("resync:notify_lost:a").await.len(), 0);
    assert_eq!(bob.until("resync:notify_lost:a").await.len(), 0);
    sqlx::query("ALTER TABLE graph.entity_unavailable RENAME TO entity")
        .execute(world.test.admin())
        .await
        .unwrap();
    assert_eq!(
        alice.sync().await,
        Vec::<String>::new(),
        "nothing was delivered"
    );
    server.stop().await;
}
