//! Projects over a real socket (ADR-0112 "Realtime", PJ1b plan decisions 5, 14b and 15): a frame
//! about a project goes only to a principal that reaches it (live, in a replay and in an activity
//! notice), a conjunction needs every project, a module switched off in a project hides its
//! frames, `project:<slug>` carries the registry's events to members, and a membership change
//! closes the subscription and drops queued frames through real re-authentication.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use support::server::{Options, Server, after_ballast, authenticated_fp, stall_config};
use support::{
    PROJECT_MEMBER_REMOVED, PROJECT_MODULE_DISABLED, WIDGET_UPDATED, World, eventually, member,
    snapshot, test_config, world,
};
use uuid::Uuid;
use wrapt_core::principal::{ModuleOff, ProjectSet};
use wrapt_events::AclSnapshot;
use wrapt_graph::Acl;
use wrapt_realtime::authorize::AuthzError;
use wrapt_realtime::{BroadcastMessage, ProjectTopics};

const A: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_00a1);
const B: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_00b2);

/// Resolves `halcyon` to A and `orion` to B (and either id).
#[derive(Debug)]
struct Registry;

impl ProjectTopics for Registry {
    fn find<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Uuid>, AuthzError>> {
        Box::pin(async move {
            Ok(match key {
                "halcyon" => Some(A),
                "orion" => Some(B),
                other => Uuid::parse_str(other).ok().filter(|u| *u == A || *u == B),
            })
        })
    }
}

fn in_project(project: Uuid) -> AclSnapshot {
    snapshot(&Acl::org()).in_project(Some(project))
}

fn both(a: Uuid, b: Uuid) -> AclSnapshot {
    let mut s = snapshot(&Acl::org()).in_project(Some(a));
    s.also_projects = vec![b];
    s
}

/// bob: member of A; carol: workspace admin (every project); dave: isolation off; alice: member
/// of no project.
fn sign_in(server: &Server) {
    let put = |name: &str, projects: ProjectSet| {
        server.auth.set_session(
            &format!("sess-{name}"),
            authenticated_fp(member(name).with_projects(projects), "fp-1"),
        );
    };
    put("bob", ProjectSet::list([A]));
    put("carol", ProjectSet::All);
    put("dave", ProjectSet::Unscoped);
    put("alice", ProjectSet::list([]));
}

async fn start(world: &Arc<World>) -> Server {
    let server = Server::start_with(
        world,
        test_config(),
        Options {
            projects: Some(Arc::new(Registry)),
            ..Options::default()
        },
    )
    .await;
    sign_in(&server);
    server
}

/// WG-1 updated in A, WG-2 in B and WG-3 with no project (one ref each, as a replay keeps the
/// last change of a ref); published. Returns the three `change` frames as `(ref, feed_seq)`.
async fn three_changes(world: &World) -> [(String, u64); 3] {
    let mut out = Vec::new();
    for (title, acl) in [
        ("One", in_project(A)),
        ("Two", in_project(B)),
        ("Three", snapshot(&Acl::org())),
    ] {
        let (id, key) = world.widget(title).await;
        world
            .emit_snapshot(WIDGET_UPDATED, &key, id, 2, acl, None)
            .await;
        out.push(key.to_string());
    }
    world.publish_feed().await;
    let seqs = world.feed_seqs().await;
    let n = seqs.len();
    let mut result = Vec::new();
    for (i, key) in out.into_iter().enumerate() {
        result.push((key, u64::try_from(seqs[n - 3 + i]).unwrap()));
    }
    result.try_into().unwrap()
}

fn changes(frames: &[String], seqs: &[(String, u64)]) -> Vec<bool> {
    seqs.iter()
        .map(|(key, s)| frames.contains(&format!("change:{key}:{s}:c")))
        .collect()
}

#[tokio::test]
async fn a_replay_delivers_only_the_projects_the_principal_reaches() {
    let world = Arc::new(world().await);
    let seqs = three_changes(&world).await;
    let server = start(&world).await;
    let subs = [("c", "collection:widgets")];
    for (name, expected) in [
        ("bob", [true, false, false]),
        ("carol", [true, true, false]),
        ("dave", [true, true, true]),
        ("alice", [false, false, false]),
    ] {
        let (_ws, frames) = server.open(name, &subs, Some(0)).await;
        assert_eq!(changes(&frames, &seqs), expected, "{name}: {frames:?}");
    }
    server.stop().await;
}

#[tokio::test]
async fn live_delivery_applies_the_same_rule() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await;
    let server = start(&world).await;
    let subs = [("c", "collection:widgets")];
    let mut sockets = Vec::new();
    for name in ["bob", "carol", "dave", "alice"] {
        sockets.push((name, server.open(name, &subs, None).await.0));
    }
    for (version, acl) in [
        (2, in_project(A)),
        (3, in_project(B)),
        (4, snapshot(&Acl::org())),
    ] {
        world
            .emit_snapshot(WIDGET_UPDATED, &key, id, version, acl, None)
            .await;
    }
    server.publish().await;
    let seqs: Vec<u64> = world
        .feed_seqs()
        .await
        .iter()
        .map(|s| u64::try_from(*s).unwrap())
        .collect();
    let seqs: Vec<(String, u64)> = seqs[seqs.len() - 3..]
        .iter()
        .map(|s| (key.to_string(), *s))
        .collect();
    for (name, expected) in [
        ("bob", [true, false, false]),
        ("carol", [true, true, false]),
        ("dave", [true, true, true]),
        ("alice", [false, false, false]),
    ] {
        let (_, ws) = sockets.iter_mut().find(|(n, _)| *n == name).unwrap();
        let frames = ws.sync().await;
        assert_eq!(changes(&frames, &seqs), expected, "{name}: {frames:?}");
    }
    server.stop().await;
}

#[tokio::test]
async fn a_conjunction_needs_every_project_and_a_prj_token_only_its_own() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await;
    world
        .emit_snapshot(WIDGET_UPDATED, &key, id, 2, both(A, B), None)
        .await;
    world.publish_feed().await;
    let seq = world.head().await;
    let server = start(&world).await;
    server.auth.set_session(
        "sess-alice",
        authenticated_fp(
            member("alice").with_projects(ProjectSet::list([A, B])),
            "fp-1",
        ),
    );
    // a token narrowed to A (`prj:halcyon`) as identity builds it: the list holds A only
    let subs = [("c", "collection:widgets")];
    for (name, delivered) in [
        ("bob", false),
        ("alice", true),
        ("carol", true),
        ("dave", true),
    ] {
        let (_ws, frames) = server.open(name, &subs, Some(0)).await;
        assert_eq!(
            frames.contains(&format!("change:WG-1:{seq}:c")),
            delivered,
            "{name}: {frames:?}"
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn a_module_switched_off_in_a_project_hides_its_frames_there_only() {
    let world = Arc::new(world().await);
    let seqs = three_changes(&world).await;
    let server = start(&world).await;
    let off = |project| ModuleOff {
        module: "widgets".to_owned(),
        project,
    };
    server.auth.set_session(
        "sess-bob",
        authenticated_fp(
            member("bob")
                .with_projects(ProjectSet::list([A, B]))
                .with_modules_off([off(A)]),
            "fp-1",
        ),
    );
    let (_ws, frames) = server
        .open("bob", &[("c", "collection:widgets")], Some(0))
        .await;
    assert_eq!(changes(&frames, &seqs), [false, true, false], "{frames:?}");
    server.stop().await;
}

#[tokio::test]
async fn a_conjunction_checks_the_modules_switched_off_in_every_project() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await;
    world
        .emit_snapshot(WIDGET_UPDATED, &key, id, 2, both(A, B), None)
        .await;
    world.publish_feed().await;
    let seq = world.head().await;
    let server = start(&world).await;
    // widgets are off in B only; the member of A and B still must not see a frame spanning B
    server.auth.set_session(
        "sess-alice",
        authenticated_fp(
            member("alice")
                .with_projects(ProjectSet::list([A, B]))
                .with_modules_off([ModuleOff {
                    module: "widgets".to_owned(),
                    project: B,
                }]),
            "fp-1",
        ),
    );
    let (_ws, frames) = server
        .open("alice", &[("c", "collection:widgets")], Some(0))
        .await;
    assert!(
        !frames.contains(&format!("change:WG-1:{seq}:c")),
        "{frames:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn an_activity_notice_about_another_project_is_not_delivered() {
    let world = Arc::new(world().await);
    let (id, _) = world.widget("One").await;
    let server = start(&world).await;
    let mut bob = server.open("bob", &[("a", "activity:home")], None).await.0;
    let mut carol = server
        .open("carol", &[("a", "activity:home")], None)
        .await
        .0;
    for (n, project) in [("n1", A), ("n2", B)] {
        server.broadcaster.publish(BroadcastMessage::Activity {
            id: n.to_owned(),
            reference: "WG-1".to_owned(),
            kind: "activity.entry.created".to_owned(),
            notable: true,
            acl: in_project(project),
            subject_id: id,
            related_ids: Vec::new(),
        });
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let bob_frames = bob.sync().await;
    let carol_frames = carol.sync().await;
    let notices = |frames: &[String]| frames.iter().filter(|f| f.starts_with("notify:")).count();
    assert_eq!(notices(&bob_frames), 1, "{bob_frames:?}");
    assert_eq!(notices(&carol_frames), 2, "{carol_frames:?}");
    server.stop().await;
}

#[tokio::test]
async fn the_project_topic_is_for_people_who_reach_the_project() {
    let world = Arc::new(world().await);
    let server = start(&world).await;
    let sub = |topic: &'static str| [("p", topic)];
    for (name, topic, allowed) in [
        ("bob", "project:halcyon", true),
        ("bob", "project:orion", false),
        ("carol", "project:orion", true),
        ("dave", "project:halcyon", true),
        ("alice", "project:halcyon", false),
        ("carol", "project:no-such-project", false),
    ] {
        let mut ws = server.session(name).await;
        ws.hello(&sub(topic), None).await;
        let frames = ws.sync().await;
        let refused = frames.contains(&"error:p:invalid_topic".to_owned());
        assert_eq!(!refused, allowed, "{name} {topic}: {frames:?}");
    }
    server.stop().await;
}

#[tokio::test]
async fn registry_events_reach_the_subscribers_of_their_project() {
    let world = Arc::new(world().await);
    let server = start(&world).await;
    let subs = [("p", "project:halcyon")];
    let mut bob = server.open("bob", &subs, None).await.0;
    let mut carol = server.open("carol", &subs, None).await.0;
    let mut dave = server
        .open("dave", &[("p", "project:halcyon")], None)
        .await
        .0;
    world.emit_project_event(PROJECT_MODULE_DISABLED, A).await;
    world.emit_project_event(PROJECT_MEMBER_REMOVED, B).await;
    server.publish().await;
    let seqs = world.feed_seqs().await;
    let a_seq = seqs[seqs.len() - 2];
    let expected = format!("change:projects:{}:{a_seq}:p", A.hyphenated());
    for (name, ws) in [
        ("bob", &mut bob),
        ("carol", &mut carol),
        ("dave", &mut dave),
    ] {
        let frames = ws.sync().await;
        assert_eq!(frames, std::slice::from_ref(&expected), "{name}");
    }
    server.stop().await;
}

#[tokio::test]
async fn registry_events_reach_a_prj_scoped_token() {
    let world = Arc::new(world().await);
    let server = start(&world).await;
    // a personal token narrowed to project A (`prj:halcyon`) with module scopes: the registry's
    // events have no module, which must not hide them from it
    server.auth.set_session(
        "sess-bob",
        authenticated_fp(
            support::scoped_token("bob").with_projects(ProjectSet::list([A])),
            "fp-1",
        ),
    );
    let mut tok = server
        .open("bob", &[("p", "project:halcyon")], None)
        .await
        .0;
    world.emit_project_event(PROJECT_MODULE_DISABLED, A).await;
    server.publish().await;
    let seqs = world.feed_seqs().await;
    let expected = format!(
        "change:projects:{}:{}:p",
        A.hyphenated(),
        seqs[seqs.len() - 1]
    );
    let frames = tok.sync().await;
    assert_eq!(frames, [expected]);
    server.stop().await;
}

#[tokio::test]
async fn losing_the_project_closes_the_subscription_and_drops_queued_frames_on_reauthentication() {
    let world = Arc::new(world().await);
    let (id, key) = world.widget("One").await;
    let mut config = stall_config();
    config.timings.reauth_interval = Duration::from_millis(300);
    let server = Server::start_with(
        &world,
        config,
        Options {
            projects: Some(Arc::new(Registry)),
            send_buffer: Some(support::server::SMALL_BUFFER),
            ..Options::default()
        },
    )
    .await;
    sign_in(&server);
    let subs = [("c", "collection:widgets"), ("p", "project:halcyon")];
    let mut ws = server.stalled_in("bob", &subs, Some(A)).await;
    assert_eq!(server.realtime.hub().stats().subscriptions, 2);

    // frames of project A pile up behind the ballast
    world
        .emit_snapshot(WIDGET_UPDATED, &key, id, 2, in_project(A), None)
        .await;
    world.emit_project_event(PROJECT_MODULE_DISABLED, A).await;
    server.publish().await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    // bob is removed from A: the next re-authentication brings a new fingerprint
    server.auth.set_session(
        "sess-bob",
        authenticated_fp(member("bob").with_projects(ProjectSet::list([B])), "fp-2"),
    );
    eventually(|| async { server.realtime.hub().stats().subscriptions == 1 }).await;

    let frames = ws.sync_values().await;
    let after = after_ballast(&frames);
    assert!(
        after.contains(&"error:p:forbidden".to_owned()),
        "the project subscription is refused: {after:?}"
    );
    assert!(
        !after.iter().any(|f| f.starts_with("change:")),
        "nothing of project A stays queued: {after:?}"
    );

    // and what follows in A no longer arrives
    world
        .emit_snapshot(WIDGET_UPDATED, &key, id, 3, in_project(A), None)
        .await;
    world.publish_feed().await;
    server.publish().await;
    assert!(
        ws.try_frame(Duration::from_millis(400)).await.is_none(),
        "no frame about A after the removal"
    );
    server.stop().await;
}
