//! T16, end to end over a real socket: frame order, rejections, the fields of a `change`
//! frame, and who sees what (KR8 plan D2, D8, D9, D10, D11).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::server::{Server, authenticated, wire};
use support::{
    WIDGET_DELETED, WIDGET_RESTORED, WIDGET_UPDATED, restricted, scoped_token, scoped_world,
    test_config, user_id, world,
};
use wrapt_graph::Acl;

fn alice_only() -> Acl {
    restricted(&[user_id("alice").as_uuid()])
}

#[tokio::test]
async fn frames_are_handled_in_order_so_a_pong_follows_the_effects_of_the_subs_before_it() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await; // WG-1
    let server = Server::start(&world, test_config()).await;
    let mut ws = server.session("bob").await;
    ws.handshake().await;

    // a batch of `sub` frames, then a `ping`
    for (sub, topic) in [
        ("s1", "entity:WG-1"),
        ("s2", "collection:widgets"),
        ("s3", "links:WG-1"),
        ("s4", "entity:ZZ-9"),
        ("s5", "channel:thread:TH-1/output"),
    ] {
        ws.send(json!({"t": "sub", "id": sub, "topic": topic}))
            .await;
    }
    // the refusals arrive in order, before the pong that closes the batch
    assert_eq!(
        ws.sync().await,
        vec![
            "error:s4:forbidden".to_owned(),
            "error:s5:unsupported".to_owned()
        ]
    );

    // a change committed after the pong reaches every subscription of the batch
    world.update(&key, id, 2).await;
    server.publish().await;
    let seq = world.head().await;
    assert_eq!(ws.sync().await, vec![format!("change:WG-1:{seq}:s1+s2")]);
    server.stop().await;
}

#[tokio::test]
async fn rejections_arrive_before_the_welcome_in_request_order() {
    let world = Arc::new(world().await);
    let (_, _) = world.widget("One").await; // WG-1
    let (_, _) = world.widget_with("Hidden", alice_only()).await; // WG-2
    let server = Server::start(&world, test_config()).await;
    let mut ws = server.session("bob").await;
    ws.hello(
        &[
            ("ok", "collection:widgets"),
            ("nocoll", "collection:tasks"),
            ("anchored", "entity:WG-1#section"),
            ("later", "presence:WG-1"),
            ("hidden", "entity:WG-2"),
            ("ok2", "entity:WG-1"),
        ],
        None,
    )
    .await;
    let mut frames = Vec::new();
    loop {
        let frame = ws.next_frame().await.unwrap();
        let text = wire(&frame);
        let done = frame["t"] == "welcome";
        frames.push(text);
        if done {
            break;
        }
    }
    assert_eq!(
        frames[..4],
        [
            "error:nocoll:invalid_topic",
            "error:anchored:invalid_topic",
            "error:later:unsupported",
            "error:hidden:forbidden"
        ],
        "{frames:?}"
    );
    assert!(frames[4].starts_with("welcome:"), "{frames:?}");
    assert_eq!(frames.len(), 5);
    server.stop().await;
}

#[tokio::test]
async fn a_change_frame_carries_the_event_its_fields_and_the_client_key_in_version_order() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await; // WG-1
    let server = Server::start(&world, test_config()).await;
    let (mut ws, _) = server.open("bob", &[("e", "entity:WG-1")], None).await;

    for (version, client_key) in [(2, "key-2"), (3, "key-3"), (4, "key-4")] {
        world
            .emit_keyed(
                WIDGET_UPDATED,
                &key,
                id,
                version,
                &Acl::org(),
                Some(client_key),
            )
            .await;
    }
    world
        .emit_keyed(WIDGET_DELETED, &key, id, 5, &Acl::org(), None)
        .await;
    world
        .emit_keyed(WIDGET_RESTORED, &key, id, 6, &Acl::org(), None)
        .await;
    server.publish().await;
    // (a delete is also a reason to refetch: an unscoped resync may come before it; whether
    // the writer has taken an earlier identical one off the queue by then is a matter of timing)
    let frames: Vec<_> = ws
        .sync_values()
        .await
        .into_iter()
        .filter(|f| f["t"] == "change")
        .collect();
    assert_eq!(frames.len(), 5, "{frames:?}");

    let versions: Vec<u64> = frames
        .iter()
        .map(|f| f["version"].as_u64().unwrap())
        .collect();
    assert_eq!(versions, [2, 3, 4, 5, 6], "ascending, per ref");
    let seqs: Vec<u64> = frames
        .iter()
        .map(|f| f["feed_seq"].as_u64().unwrap())
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    let ops: Vec<&str> = frames.iter().map(|f| f["op"].as_str().unwrap()).collect();
    assert_eq!(
        ops,
        ["updated", "updated", "updated", "deleted", "restored"]
    );
    let keys: Vec<Option<&str>> = frames.iter().map(|f| f["client_key"].as_str()).collect();
    assert_eq!(
        keys,
        [Some("key-2"), Some("key-3"), Some("key-4"), None, None]
    );

    let first = &frames[0];
    assert_eq!(first["t"], "change");
    assert_eq!(first["subs"], json!(["e"]));
    assert_eq!(first["ref"], "WG-1");
    assert_eq!(first["event_type"], WIDGET_UPDATED);
    assert_eq!(
        first["fields"],
        json!(["note", "title"]),
        "names only, no values"
    );
    assert_eq!(first["actor"]["type"], "user");
    assert!(first["event_id"].as_str().is_some());
    assert!(first["at"].as_str().is_some_and(|at| at.ends_with('Z')));
    assert!(first.get("data").is_none(), "no snapshot in Phase 0");
    assert!(
        !first.to_string().contains("\"a\""),
        "no field values: {first}"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_merge_arrives_as_the_merged_op_on_the_losers_subscription() {
    let world = Arc::new(world().await);
    let (loser, _) = world.widget("Loser").await; // WG-1
    let (winner, _) = world.widget("Winner").await; // WG-2
    let server = Server::start(&world, test_config()).await;
    let (mut ws, _) = server.open("bob", &[("e", "entity:WG-1")], None).await;
    world.merge(loser, winner).await;
    server.publish().await;
    let frames = ws.sync_values().await;
    assert_eq!(wire(&frames[0]), "resync:graph_changed");
    assert_eq!(frames[1]["op"], "merged");
    assert_eq!(frames[1]["ref"], "WG-1");
    assert_eq!(frames[1]["event_type"], "graph.entity.merged");
    server.stop().await;
}

#[tokio::test]
async fn two_principals_on_one_collection_see_only_what_they_may() {
    let world = Arc::new(world().await);
    let (open, open_key) = world.widget("Open").await; // WG-1
    let (secret, secret_key) = world.widget_with("Secret", alice_only()).await; // WG-2
    let server = Server::start(&world, test_config()).await;
    let coll = [("c", "collection:widgets")];
    let (mut alice, _) = server.open("alice", &coll, None).await;
    let (mut bob, _) = server.open("bob", &coll, None).await;

    world.update(&open_key, open, 2).await;
    world
        .emit(WIDGET_UPDATED, &secret_key, secret, 2, &alice_only())
        .await;
    world.update(&open_key, open, 3).await;
    server.publish().await;
    let head = world.head().await;
    let (first, second, third) = (head - 2, head - 1, head);

    assert_eq!(
        alice.sync().await,
        vec![
            format!("change:WG-1:{first}:c"),
            format!("change:WG-2:{second}:c"),
            format!("change:WG-1:{third}:c"),
        ]
    );
    assert_eq!(
        bob.sync().await,
        vec![
            format!("change:WG-1:{first}:c"),
            format!("change:WG-1:{third}:c"),
        ],
        "nothing about the entity bob may not see"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_scoped_token_gets_no_frame_for_a_link_to_a_module_it_cannot_read() {
    let world = Arc::new(scoped_world().await);
    let (w1, _) = world.widget("One").await; // WG-1 (module tasks)
    let (w2, _) = world.widget("Two").await; // WG-2
    let (g1, _) = world.gadget("Gadget").await; // GD-1 (module notes)
    let server = Server::start(&world, test_config()).await;
    server
        .auth
        .set_token("pat-scoped", authenticated(scoped_token("bob")));
    let subs = [("c", "collection:widgets"), ("l", "links:WG-1")];
    let mut token = server
        .connect(None, None, Some("pat-scoped"))
        .await
        .unwrap();
    token.hello(&subs, None).await;
    let frames = token.sync().await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    let (mut member, _) = server.open("bob", &subs, None).await;

    // widget to widget: both read both ends
    world.link(w1, w2).await;
    server.publish().await;
    let first = world.head().await;
    for ws in [&mut token, &mut member] {
        assert_eq!(
            ws.sync().await,
            vec![
                "resync:graph_changed:c".to_owned(),
                format!("change:WG-1:{first}:l")
            ]
        );
    }

    // widget to gadget: the token cannot read the gadget's module
    world.link(w1, g1).await;
    server.publish().await;
    let second = world.head().await;
    let token_frames = token.sync_values().await;
    assert_eq!(
        token_frames.iter().map(wire).collect::<Vec<_>>(),
        vec!["resync:graph_changed:c+l".to_owned()],
        "only a refetch of what it holds: {token_frames:?}"
    );
    assert!(
        !token_frames.iter().any(|f| f["t"] == "change"),
        "no link frame for the scoped token"
    );
    assert_eq!(
        member.sync().await,
        vec![
            "resync:graph_changed:c".to_owned(),
            format!("change:WG-1:{second}:l")
        ]
    );
    server.stop().await;
}
