//! Notifications (KR8 plan T13, D15). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use sqlx::{PgPool, Postgres, QueryBuilder};
use support::{
    CAP, Client, Stack, WIDGET_UPDATED, WIDGETS_SCHEMA, WidgetUpdated, World, eventually, member,
    scoped_token, test_config, user_ctx, user_id, world,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_authz::{ModuleTerm, Visible, visibility_predicate};
use wrapt_core::principal::{DataClassSet, Principal, PrincipalKind, Role};
use wrapt_db::fragment;
use wrapt_events::{
    AclSnapshot, ActivityDescriber, ActivityDraft, ActivityEntryId, ActivityNotice,
    ActivityNotifier, Emitter, Event, EventDraft, EventSpec, Events, ModuleEvents, NoticeKind,
    Subject, Visibility,
};
use wrapt_realtime::broadcast::{
    BroadcastMessage, Broadcaster, LocalBroadcaster, PgBroadcaster, PgBroadcasterConfig,
};
use wrapt_realtime::hub::{UserNotice, WsHub};
use wrapt_realtime::notify::{Notifier, spawn_fan_in};
use wrapt_realtime::{RealtimeRegistry, Topic};

struct Stop(#[allow(dead_code)] watch::Sender<bool>);

impl Stop {
    fn new() -> (Self, impl std::future::Future<Output = ()> + Send + 'static) {
        let (tx, mut rx) = watch::channel(false);
        (Self(tx), async move {
            let _ = rx.wait_for(|v| *v).await;
        })
    }
}

/// One "server instance": a hub fed by a broadcaster through the fan-in.
struct Instance {
    hub: Arc<WsHub>,
    fan: JoinHandle<()>,
    _stop: Stop,
}

fn instance(registry: &Arc<RealtimeRegistry>, broadcaster: &dyn Broadcaster) -> Instance {
    let hub = Arc::new(WsHub::new(
        Arc::clone(registry),
        test_config().hub_config(),
        0,
    ));
    instance_on(hub, broadcaster)
}

fn instance_on(hub: Arc<WsHub>, broadcaster: &dyn Broadcaster) -> Instance {
    let (stop, fut) = Stop::new();
    let fan = spawn_fan_in(broadcaster, Arc::clone(&hub), fut);
    Instance {
        hub,
        fan,
        _stop: stop,
    }
}

fn connect(hub: &Arc<WsHub>, principal: Principal, subs: &[(&str, &str)]) -> Client {
    let handle = hub.connect(Arc::new(principal));
    let subs: Vec<_> = subs
        .iter()
        .map(|(id, t)| ((*id).to_owned(), Topic::parse(t).unwrap()))
        .collect();
    let p = hub.register_hello(handle.id(), subs.clone()).unwrap();
    hub.finish_replay(handle.id(), Vec::new()).unwrap();
    Client { handle, subs, p }
}

/// `notify:<sub>:<kind>:<ref>` or `resync:<reason>:<subs>`, from the queued frames.
fn lines(client: &Client) -> Vec<String> {
    client
        .handle
        .drain()
        .iter()
        .map(|f| {
            let v: serde_json::Value = serde_json::from_str(f.text()).unwrap();
            match v["t"].as_str().unwrap() {
                "notify" => format!(
                    "notify:{}:{}:{}",
                    v["sub"].as_str().unwrap(),
                    v["kind"].as_str().unwrap(),
                    v["ref"].as_str().unwrap_or("-")
                ),
                "resync" => format!(
                    "resync:{}:{}",
                    v["reason"].as_str().unwrap(),
                    v["subs"]
                        .as_array()
                        .map(|a| a
                            .iter()
                            .map(|s| s.as_str().unwrap())
                            .collect::<Vec<_>>()
                            .join("+"))
                        .unwrap_or_default()
                ),
                other => other.to_owned(),
            }
        })
        .collect()
}

/// Waits until `client` has queued `n` lines in total (accumulating `into`).
async fn wait_lines(client: &Client, into: &mut Vec<String>, n: usize) {
    let start = tokio::time::Instant::now();
    while into.len() < n {
        into.extend(lines(client));
        assert!(start.elapsed() < CAP, "only {into:?}, wanted {n}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Everything published before this call has been handled by the instance's fan-in: a marker
/// goes through the same ordered receiver.
async fn barrier(broadcaster: &dyn Broadcaster, instance: &Instance) {
    let marker = Uuid::now_v7();
    let me = user_id("dave");
    let c = connect(&instance.hub, member("dave"), &[("m", "user:me")]);
    broadcaster.publish(BroadcastMessage::User {
        user_id: me,
        kind: format!("barrier.{marker}"),
        reference: None,
        id: None,
        acl: None,
        entity_id: None,
    });
    let mut got = Vec::new();
    wait_lines(&c, &mut got, 1).await;
    instance.hub.disconnect(c.id());
}

fn notice(reference: &str, acl: AclSnapshot, notable: bool) -> ActivityNotice {
    ActivityNotice {
        related_ids: Vec::new(),
        id: ActivityEntryId::new(),
        subject_ref: reference.to_owned(),
        kind: NoticeKind::Created,
        notable,
        acl,
        subject_id: Uuid::from_u128(1),
    }
}

async fn store_row(pool: &PgPool, n: &ActivityNotice) {
    let (visibility, principals, class) = (
        match n.acl.visibility {
            Visibility::Org => "org",
            Visibility::Restricted => "restricted",
        },
        n.acl.principals.clone(),
        n.acl.data_class.clone(),
    );
    sqlx::query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, actor, \
         actor_user_id, kind, data, summary, notable, visibility, acl_principals, data_class) \
         VALUES ($1, $2, now(), $3, $4, '{}'::jsonb, $5, 'k', '{}'::jsonb, 's', $6, $7, $8, $9)",
    )
    .bind(n.id.as_uuid())
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(&n.subject_ref)
    .bind(user_id("alice").as_uuid())
    .bind(n.notable)
    .bind(visibility)
    .bind(principals)
    .bind(class)
    .execute(pool)
    .await
    .unwrap();
}

/// What `GET /api/v1/activity` would list: the visibility predicate over the stored row.
async fn sql_visible(pool: &PgPool, p: &Principal, n: &ActivityNotice) -> bool {
    let predicate =
        visibility_predicate(p, "a", Visible::Content, ModuleTerm::Fixed("widgets")).unwrap();
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT count(*) FROM events.activity a WHERE a.id = ");
    qb.push_bind(n.id.as_uuid());
    qb.push(" AND ");
    fragment::push(&mut qb, &predicate);
    qb.build_query_scalar::<i64>()
        .fetch_one(pool)
        .await
        .unwrap()
        == 1
}

// ------------------------------------------------------------------ user notices

#[tokio::test]
async fn a_user_notice_reaches_only_that_users_user_me_on_every_instance() {
    let w = world().await;
    let db = w.db();
    let mk = || async {
        let (b, task) =
            PgBroadcaster::spawn(db, PgBroadcasterConfig::default(), std::future::pending());
        b.wait_listening().await;
        (b, task)
    };
    let (b1, _t1) = mk().await;
    let (b2, _t2) = mk().await;
    let (worker, _t3) = mk().await;
    let one = instance(&w.registry, &*b1);
    let two = instance(&w.registry, &*b2);
    let alice1 = connect(
        &one.hub,
        member("alice"),
        &[("me", "user:me"), ("h", "activity:home")],
    );
    let alice2 = connect(&two.hub, member("alice"), &[("me", "user:me")]);
    let bob1 = connect(&one.hub, member("bob"), &[("me", "user:me")]);

    let notifier = Notifier::new(worker.clone());
    notifier.notify_user(
        user_id("alice"),
        UserNotice::new("inbox.item.created").about("WG-1", "i1", AclSnapshot::org()),
    );
    let (mut a1, mut a2) = (Vec::new(), Vec::new());
    wait_lines(&alice1, &mut a1, 1).await;
    wait_lines(&alice2, &mut a2, 1).await;
    assert_eq!(a1, ["notify:me:inbox.item.created:WG-1"]);
    assert_eq!(a2, ["notify:me:inbox.item.created:WG-1"]);
    barrier(&*b1, &one).await;
    assert!(lines(&bob1).is_empty(), "another user's subscription");
    assert!(
        lines(&alice1).is_empty(),
        "no other subscription, no duplicate"
    );
    drop(one.fan);
    drop(two.fan);
}

// ------------------------------------------------------------------ activity notices

#[tokio::test]
async fn activity_notices_follow_the_visibility_rule_that_serves_the_rest_feed() {
    let w = world().await;
    let b = LocalBroadcaster::default();
    let inst = instance(&w.registry, &b);
    let notifier = Notifier::new(Arc::new(b.clone()));
    let pool = w.test.admin();

    let guest = Principal::new(user_id("carol"), Role::Guest, PrincipalKind::Session);
    let people: Vec<(&str, Principal)> = vec![
        ("alice", member("alice")),
        ("bob", member("bob")),
        ("guest", guest),
        (
            "classed",
            member("carol").with_data_classes(DataClassSet::ALL),
        ),
        ("tasks-only token", scoped_token("bob")),
        ("system", Principal::system()),
    ];
    let subs = [
        ("a", "activity:WG-1"),
        ("h", "activity:home"),
        ("o", "activity:WG-2"),
    ];
    let clients: Vec<Client> = people
        .iter()
        .map(|(_, p)| connect(&inst.hub, p.clone(), &subs))
        .collect();

    let alice = user_id("alice").as_uuid();
    let acls = [
        ("org", AclSnapshot::org()),
        ("restricted to alice", AclSnapshot::restricted(vec![alice])),
        (
            "revenue",
            AclSnapshot {
                project_id: None,
                also_projects: Vec::new(),
                shared_projects: Vec::new(),
                contacts: Vec::new(),
                besides_contacts: None,
                data_classes: Vec::new(),
                visibility: Visibility::Org,
                principals: vec![],
                data_class: Some("revenue".into()),
            },
        ),
        (
            "restricted revenue",
            AclSnapshot {
                project_id: None,
                also_projects: Vec::new(),
                shared_projects: Vec::new(),
                contacts: Vec::new(),
                besides_contacts: None,
                data_classes: Vec::new(),
                visibility: Visibility::Restricted,
                principals: vec![alice],
                data_class: Some("revenue".into()),
            },
        ),
    ];
    let mut delivered_somewhere = 0;
    for (acl_name, acl) in acls {
        for notable in [false, true] {
            let n = notice("WG-1", acl.clone(), notable);
            store_row(pool, &n).await;
            notifier.notify_activity(&n);
            barrier(&b, &inst).await;
            for ((name, principal), client) in people.iter().zip(&clients) {
                let visible = sql_visible(pool, principal, &n).await;
                let got: BTreeSet<String> = lines(client).into_iter().collect();
                let mut want = BTreeSet::new();
                if visible {
                    want.insert("notify:a:activity.entry.created:WG-1".to_owned());
                    if notable {
                        want.insert("notify:h:activity.entry.created:WG-1".to_owned());
                    }
                }
                assert_eq!(got, want, "{name} / {acl_name} / notable={notable}");
                delivered_somewhere += usize::from(!got.is_empty());
            }
        }
    }
    assert!(delivered_somewhere > 10, "the cases exercise both outcomes");
}

#[tokio::test]
async fn an_updated_entry_notifies_with_the_updated_kind() {
    let w = world().await;
    let b = LocalBroadcaster::default();
    let inst = instance(&w.registry, &b);
    let c = connect(&inst.hub, member("bob"), &[("a", "activity:WG-1")]);
    let mut n = notice("WG-1", AclSnapshot::org(), false);
    n.kind = NoticeKind::Updated;
    Notifier::new(Arc::new(b.clone())).notify_activity(&n);
    let mut got = Vec::new();
    wait_lines(&c, &mut got, 1).await;
    assert_eq!(got, ["notify:a:activity.entry.updated:WG-1"]);
}

#[tokio::test]
async fn late_notices_are_judged_by_the_entrys_own_snapshot_not_by_later_acl_changes() {
    let w = Arc::new(world().await);
    let (id, key) = w.widget("One").await;
    let reference = key.to_string();
    let s = Stack::start(&w, test_config()).await;
    let b = LocalBroadcaster::default();
    let inst = instance_on(Arc::clone(&s.hub), &b);
    let notifier = Notifier::new(Arc::new(b.clone()));
    let pool = w.test.admin();
    let bob = member("bob");
    let c = connect(
        &s.hub,
        bob.clone(),
        &[
            ("a", &format!("activity:{reference}")),
            ("h", "activity:home"),
        ],
    );
    let alice = user_id("alice").as_uuid();

    // The entity is narrowed to alice and the tailer dispatches it; bob is told to refetch.
    w.set_acl(id, support::restricted(&[alice])).await;
    w.publish().await;
    s.caught_up().await;
    let mut seen = Vec::new();
    wait_lines(&c, &mut seen, 1).await;
    assert_eq!(seen, ["resync:graph_changed:"]);

    // An entry written while bob could read the entity: still delivered (and still listed by
    // the REST feed, which filters by the row's own snapshot).
    let early = notice(&reference, AclSnapshot::org(), true);
    store_row(pool, &early).await;
    assert!(sql_visible(pool, &bob, &early).await);
    notifier.notify_activity(&early);
    let mut got = Vec::new();
    wait_lines(&c, &mut got, 2).await;
    got.sort();
    assert_eq!(
        got,
        [
            format!("notify:a:activity.entry.created:{reference}"),
            format!("notify:h:activity.entry.created:{reference}"),
        ]
    );

    // An entry whose own snapshot excludes bob: never, although it arrives late.
    let hidden = notice(&reference, AclSnapshot::restricted(vec![alice]), true);
    store_row(pool, &hidden).await;
    assert!(!sql_visible(pool, &bob, &hidden).await);
    notifier.notify_activity(&hidden);
    barrier(&b, &inst).await;
    assert!(lines(&c).is_empty());

    // After a feed gap (an unscoped resync purges what was queued) the early entry is still
    // delivered when its notice arrives late.
    w.burn_sequence_value().await;
    w.update(&key, id, 3).await;
    w.publish().await;
    s.caught_up().await;
    eventually(|| async { !lines(&c).is_empty() }).await;
    notifier.notify_activity(&early);
    let mut again = Vec::new();
    wait_lines(&c, &mut again, 2).await;
    assert!(again.iter().all(|l| l.starts_with("notify:")), "{again:?}");

    // The entity is public again: an entry with the restricted snapshot stays hidden.
    w.set_acl(id, wrapt_graph::Acl::org()).await;
    w.publish().await;
    s.caught_up().await;
    eventually(|| async { !lines(&c).is_empty() }).await;
    notifier.notify_activity(&hidden);
    barrier(&b, &inst).await;
    assert!(lines(&c).is_empty());
    s.stop().await;
}

// ------------------------------------------------------------------ loss and plumbing

#[tokio::test]
async fn a_discontinuity_becomes_resync_notify_lost_for_notify_subscriptions_only() {
    let w = world().await;
    let b = LocalBroadcaster::default();
    let inst = instance(&w.registry, &b);
    let with = connect(
        &inst.hub,
        member("bob"),
        &[
            ("me", "user:me"),
            ("a", "activity:WG-1"),
            ("e", "entity:WG-1"),
        ],
    );
    let without = connect(&inst.hub, member("alice"), &[("e", "entity:WG-1")]);
    b.publish(BroadcastMessage::Lost {});
    let mut got = Vec::new();
    wait_lines(&with, &mut got, 1).await;
    assert_eq!(got, ["resync:notify_lost:a+me"]);
    barrier(&b, &inst).await;
    assert!(lines(&without).is_empty());
}

#[test]
fn the_ids_only_hook_publishes_nothing() {
    let b = LocalBroadcaster::default();
    let mut rx = b.subscribe();
    let notifier = Notifier::new(Arc::new(b.clone()));
    notifier.activity_written(&[ActivityEntryId::new()]);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        assert!(
            tokio::time::timeout(Duration::from_millis(50), rx.recv())
                .await
                .is_err()
        );
    });
}

#[tokio::test]
async fn notices_serialize_for_the_wire() {
    let b = LocalBroadcaster::default();
    let mut rx = b.subscribe();
    let notifier = Notifier::new(Arc::new(b.clone()));
    let n = notice("WG-1", AclSnapshot::org(), true);
    notifier.entries_written(std::slice::from_ref(&n));
    let Some(wrapt_realtime::broadcast::Received::Message(m)) = rx.recv().await else {
        panic!("a message");
    };
    assert_eq!(
        *m,
        BroadcastMessage::Activity {
            related_ids: Vec::new(),
            id: n.id.to_string(),
            reference: "WG-1".into(),
            kind: "activity.entry.created".into(),
            notable: true,
            acl: AclSnapshot::org(),
            subject_id: n.subject_id,
        }
    );
}

// ------------------------------------------------------------------ end to end

struct Describe;

impl ActivityDescriber for Describe {
    fn describe(&self, _event: &Event) -> Vec<ActivityDraft> {
        vec![ActivityDraft::new("field_changed", "changed", serde_json::json!({})).notable()]
    }
}

async fn emit_widget_event(w: &World, events: &Events, reference: &str, acl: AclSnapshot) {
    let subject = Subject {
        reference: reference.parse().unwrap(),
        id: Uuid::now_v7(),
        version: Some(wrapt_core::Version::try_from(2_i64).unwrap()),
    };
    let draft = EventDraft::new(
        WIDGET_UPDATED,
        subject,
        &WidgetUpdated {
            changes: serde_json::json!({"title": {"from": "a", "to": "b"}}),
        },
        acl,
    )
    .unwrap();
    let mut tx = wrapt_db::Tx::begin(w.db(), WIDGETS_SCHEMA, &user_ctx("alice"))
        .await
        .unwrap();
    events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_activity_consumer_notifies_a_hub_subscriber_end_to_end() {
    let w = world().await;
    let (server_b, _t1) = PgBroadcaster::spawn(
        w.db(),
        PgBroadcasterConfig::default(),
        std::future::pending(),
    );
    server_b.wait_listening().await;
    let (worker_b, _t2) = PgBroadcaster::spawn(
        w.db(),
        PgBroadcasterConfig::default(),
        std::future::pending(),
    );
    worker_b.wait_listening().await;
    let inst = instance(&w.registry, &*server_b);
    let bob = connect(
        &inst.hub,
        member("bob"),
        &[("a", "activity:WG-7"), ("h", "activity:home")],
    );
    let carol = connect(&inst.hub, scoped_token("carol"), &[("a", "activity:WG-7")]);

    let events = Events::builder()
        .module(ModuleEvents {
            schema: WIDGETS_SCHEMA,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(WIDGET_UPDATED)
                    .version::<WidgetUpdated>(1)
                    .activity(),
            ],
            describer: Some(Arc::new(Describe)),
        })
        .activity_notifier(Arc::new(Notifier::new(worker_b.clone())))
        .build()
        .unwrap();
    emit_widget_event(&w, &events, "WG-7", AclSnapshot::org()).await;
    wrapt_testkit::events::drain(&events, w.db()).await.unwrap();

    let mut got = Vec::new();
    wait_lines(&bob, &mut got, 2).await;
    got.sort();
    assert_eq!(
        got,
        [
            "notify:a:activity.entry.created:WG-7",
            "notify:h:activity.entry.created:WG-7"
        ]
    );
    barrier(&*server_b, &inst).await;
    assert!(
        lines(&carol).is_empty(),
        "a token without the module's read scope"
    );
}
