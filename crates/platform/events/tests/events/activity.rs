//! The activity consumer against a real database (plan T11). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use support::{
    FXPLAT, GADGET_UPDATED, GADGETS, GadgetUpdatedV1, GadgetUpdatedV2, THING_HAPPENED,
    ThingHappened, WIDGET_CREATED, WIDGETS, WidgetCreated, ctx, gadget_v1_to_v2, subject,
};
use tokio::sync::oneshot;
use tokio::time::timeout;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_db::Tx;
use wrapt_events::consumers::{replay_parked, reset_cursor};
use wrapt_events::{
    AclSnapshot, ActivityDescriber, ActivityDraft, ActivityEntry, ActivityEntryId, ActivityNotice,
    ActivityNotifier, Emitter, Event, EventDraft, EventId, EventSpec, Events, ModuleEvents,
    NoticeKind, RunStatus, Visibility,
};
use wrapt_testkit::{TestDb, manual_clock};

const RELATED: u128 = 0x77;

// ---------------------------------------------------------------- the widgets describer

/// One entry per widget event. `merge` makes it coalesce: it keeps every change.
struct Widgets {
    merge: bool,
}

impl ActivityDescriber for Widgets {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        let title = event.payload["title"].as_str().unwrap_or("?").to_owned();
        let data = |t: &str| json!({"changes": [{"field": "title", "from": null, "to": t}]});
        match title.as_str() {
            // A draft the database cannot store (NUL in jsonb), after a good one.
            "bad" => vec![
                ActivityDraft::new("created", "fine", data("fine")),
                ActivityDraft::new("created", "bad", json!({"x": "\u{0}"})),
            ],
            _ => vec![
                ActivityDraft::new(
                    "field_changed",
                    format!("set title to {title}"),
                    data(&title),
                )
                .related([Uuid::from_u128(RELATED)])
                .notable()
                .coalesce_key("widget:title"),
            ],
        }
    }

    fn coalesce(&self, previous: &ActivityEntry, next: &ActivityDraft) -> Option<ActivityDraft> {
        if !self.merge {
            return None;
        }
        let mut changes = previous.data["changes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        changes.extend(next.data["changes"].as_array().cloned().unwrap_or_default());
        let mut merged = next.clone();
        merged.summary = format!("{} changes", changes.len());
        merged.data = json!({"changes": changes});
        Some(merged)
    }
}

struct Gadgets;

impl ActivityDescriber for Gadgets {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        vec![ActivityDraft::new(
            "updated",
            "gadget updated",
            json!({"version": event.schema_version}),
        )]
    }
}

#[derive(Default)]
struct Notes(Mutex<Vec<Vec<ActivityEntryId>>>);

impl ActivityNotifier for Notes {
    fn activity_written(&self, ids: &[ActivityEntryId]) {
        self.0.lock().unwrap().push(ids.to_vec());
    }
}

impl Notes {
    fn calls(&self) -> Vec<Vec<ActivityEntryId>> {
        self.0.lock().unwrap().clone()
    }
}

/// Records the notices `entries_written` receives (and not the ids-only hook).
#[derive(Default)]
struct Notices(Mutex<Vec<Vec<ActivityNotice>>>);

impl ActivityNotifier for Notices {
    fn activity_written(&self, _ids: &[ActivityEntryId]) {
        panic!("entries_written is overridden");
    }

    fn entries_written(&self, notices: &[ActivityNotice]) {
        self.0.lock().unwrap().push(notices.to_vec());
    }
}

impl Notices {
    fn calls(&self) -> Vec<Vec<ActivityNotice>> {
        self.0.lock().unwrap().clone()
    }
}

fn registry(merge: bool, gadget_v2: bool, platform: bool, notes: Option<Arc<Notes>>) -> Events {
    registry_with(
        merge,
        gadget_v2,
        platform,
        notes.map(|n| n as Arc<dyn ActivityNotifier>),
    )
}

fn registry_with(
    merge: bool,
    gadget_v2: bool,
    platform: bool,
    notes: Option<Arc<dyn ActivityNotifier>>,
) -> Events {
    let gadget = if gadget_v2 {
        EventSpec::new(GADGET_UPDATED)
            .version::<GadgetUpdatedV1>(1)
            .version_upcast::<GadgetUpdatedV2>(2, gadget_v1_to_v2)
            .activity()
    } else {
        EventSpec::new(GADGET_UPDATED)
            .version::<GadgetUpdatedV1>(1)
            .activity()
    };
    let mut b = Events::builder()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(WIDGET_CREATED)
                    .version::<WidgetCreated>(1)
                    .activity(),
            ],
            describer: Some(Arc::new(Widgets { merge })),
        })
        .module(ModuleEvents {
            schema: GADGETS,
            module: "gadgets",
            emitter: Emitter::Module,
            events: vec![gadget],
            describer: Some(Arc::new(Gadgets)),
        });
    if platform {
        b = b.module(ModuleEvents {
            schema: FXPLAT,
            module: "fxplat",
            emitter: Emitter::Platform,
            events: vec![EventSpec::new(THING_HAPPENED).version::<ThingHappened>(1)],
            describer: None,
        });
    }
    if let Some(notes) = notes {
        b = b.activity_notifier(notes);
    }
    b.build().unwrap()
}

/// What the newest binary knows, with a merging or plain widgets describer.
fn newest(merge: bool) -> Events {
    registry(merge, true, true, None)
}

// ---------------------------------------------------------------- actors and emitting

fn user() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0xA1))
}

fn person() -> Actor {
    Actor::User { user_id: user() }
}

fn agent(thread: &str) -> Actor {
    Actor::Agent {
        user_id: user(),
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: thread.parse().unwrap(),
            grant_id: GrantId::from_uuid(Uuid::from_u128(0xB1)),
            provider: "claude_code".into(),
        },
    }
}

fn ctx_for(actor: Actor) -> Ctx {
    let principal = Principal::new(actor.user_id(), Role::Member, PrincipalKind::Session);
    Ctx::builder(actor, principal, manual_clock())
        .build()
        .unwrap()
}

fn widget_draft(title: &str, acl: AclSnapshot) -> EventDraft {
    EventDraft::new(
        WIDGET_CREATED,
        subject(),
        &WidgetCreated {
            title: title.into(),
        },
        acl,
    )
    .unwrap()
}

/// Emits a widget event as `actor`, then moves its `occurred_at` to `minutes_ago` minutes before
/// now (the publisher numbers events by `occurred_at`, so later calls need smaller values).
async fn emit_at(
    test: &TestDb,
    events: &Events,
    actor: Actor,
    title: &str,
    acl: AclSnapshot,
    minutes_ago: i32,
) -> EventId {
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx_for(actor))
        .await
        .unwrap();
    let id = events
        .emit(&mut tx, widget_draft(title, acl))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query(
        "UPDATE events.outbox SET occurred_at = now() - make_interval(mins => $2) WHERE id = $1",
    )
    .bind(id.as_uuid())
    .bind(minutes_ago)
    .execute(test.admin())
    .await
    .unwrap();
    id
}

async fn emit_widget(test: &TestDb, events: &Events, title: &str, minutes_ago: i32) -> EventId {
    emit_at(
        test,
        events,
        person(),
        title,
        AclSnapshot::org(),
        minutes_ago,
    )
    .await
}

async fn publish(test: &TestDb, events: &Events) {
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
}

/// Publishes and runs one consumer once.
async fn run(test: &TestDb, events: &Events, name: &str) -> wrapt_events::RunOutcome {
    publish(test, events).await;
    events
        .consumer_runner(name, test.db().clone(), ctx())
        .unwrap()
        .run_once()
        .await
        .unwrap()
}

// ---------------------------------------------------------------- inspection

#[derive(Debug)]
struct Entry {
    event_id: Uuid,
    /// Whether `occurred_at` equals the outbox row's of `event_id`.
    same_time: bool,
    subject_id: Uuid,
    subject_ref: String,
    related: Vec<Uuid>,
    actor: Value,
    actor_user_id: Uuid,
    kind: String,
    data: Value,
    summary: String,
    notable: bool,
    coalesce_key: Option<String>,
    visibility: String,
    principals: Vec<Uuid>,
    data_class: Option<String>,
}

async fn entries(test: &TestDb) -> Vec<Entry> {
    sqlx::query(
        "SELECT a.event_id, a.occurred_at = o.occurred_at, a.subject_id, a.subject_ref, \
         a.related_ids, a.actor, a.actor_user_id, a.kind, a.data, a.summary, a.notable, \
         a.coalesce_key, a.visibility, a.acl_principals, a.data_class \
         FROM events.activity a LEFT JOIN events.outbox o ON o.id = a.event_id \
         ORDER BY a.occurred_at, a.id",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| Entry {
        event_id: r.get(0),
        same_time: r.get(1),
        subject_id: r.get(2),
        subject_ref: r.get(3),
        related: r.get(4),
        actor: r.get(5),
        actor_user_id: r.get(6),
        kind: r.get(7),
        data: r.get(8),
        summary: r.get(9),
        notable: r.get(10),
        coalesce_key: r.get(11),
        visibility: r.get(12),
        principals: r.get(13),
        data_class: r.get(14),
    })
    .collect()
}

async fn dead(test: &TestDb, consumer: &str) -> Vec<(String, bool)> {
    sqlx::query(
        "SELECT reason, resolved_at IS NOT NULL FROM events.dead_letter WHERE consumer = $1 \
         ORDER BY feed_seq",
    )
    .bind(consumer)
    .fetch_all(test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

fn changes(entry: &Entry) -> Vec<String> {
    entry.data["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["to"].as_str().unwrap().to_owned())
        .collect()
}

// ---------------------------------------------------------------- tests

#[tokio::test]
async fn the_platform_consumers_are_registered_first() {
    let events = newest(false);
    assert_eq!(events.consumer_names(), ["activity", "audit.domain_writes"]);
}

#[tokio::test]
async fn an_event_produces_the_describers_entry_with_subject_actor_and_acl() {
    let test = TestDb::new().await.unwrap();
    let events = newest(false);
    let principals = vec![Uuid::from_u128(0xC2), Uuid::from_u128(0xC1)];
    let acl = AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: Visibility::Restricted,
        principals: principals.clone(),
        data_class: Some("finance".into()),
    };
    let id = emit_at(&test, &events, agent("TH-1"), "alpha", acl, 1).await;
    let out = run(&test, &events, "activity").await;
    assert_eq!(
        (out.handled, out.parked, out.status),
        (1, 0, RunStatus::CaughtUp)
    );
    let all = entries(&test).await;
    assert_eq!(all.len(), 1);
    let e = &all[0];
    assert_eq!(e.event_id, id.as_uuid());
    assert!(e.same_time);
    assert_eq!(e.subject_id, subject().id);
    assert_eq!(e.subject_ref, "WG-1");
    assert_eq!(e.related, [Uuid::from_u128(RELATED)]);
    assert_eq!(e.actor, serde_json::to_value(agent("TH-1")).unwrap());
    assert_eq!(e.actor_user_id, user().as_uuid());
    assert_eq!(e.kind, "field_changed");
    assert_eq!(e.summary, "set title to alpha");
    assert!(e.notable);
    assert_eq!(e.coalesce_key.as_deref(), Some("widget:title"));
    assert_eq!(e.visibility, "restricted");
    let mut sorted = principals;
    sorted.sort_unstable();
    let mut got = e.principals.clone();
    got.sort_unstable();
    assert_eq!(got, sorted);
    assert_eq!(e.data_class.as_deref(), Some("finance"));
    assert_eq!(changes(e), ["alpha"]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_event_without_the_activity_flag_produces_no_entry() {
    let test = TestDb::new().await.unwrap();
    let events = newest(false);
    let draft = EventDraft::new(
        THING_HAPPENED,
        subject(),
        &ThingHappened { what: "w".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    events.emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    let out = run(&test, &events, "activity").await;
    assert_eq!((out.handled, out.parked), (1, 0));
    assert!(entries(&test).await.is_empty());
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_redelivery_adds_nothing_and_does_not_notify_again() {
    let test = TestDb::new().await.unwrap();
    let notes = Arc::new(Notes::default());
    let events = registry(false, true, true, Some(notes.clone()));
    emit_widget(&test, &events, "alpha", 3).await;
    emit_widget(&test, &events, "beta", 2).await;
    run(&test, &events, "activity").await;
    assert_eq!(entries(&test).await.len(), 2);
    assert_eq!(notes.calls().len(), 2);
    reset_cursor(test.db(), &ctx(), "activity", 0)
        .await
        .unwrap();
    let out = run(&test, &events, "activity").await;
    assert_eq!(out.handled, 2);
    assert_eq!(entries(&test).await.len(), 2);
    assert_eq!(notes.calls().len(), 2, "nothing written, nothing notified");
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_default_coalesce_keeps_an_entry_per_event_with_its_own_diff() {
    let test = TestDb::new().await.unwrap();
    let events = newest(false);
    emit_widget(&test, &events, "alpha", 3).await;
    emit_widget(&test, &events, "beta", 2).await;
    run(&test, &events, "activity").await;
    let all = entries(&test).await;
    assert_eq!(all.len(), 2);
    assert_eq!(changes(&all[0]), ["alpha"]);
    assert_eq!(changes(&all[1]), ["beta"]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_merging_describer_coalesces_within_five_minutes_and_not_after() {
    let test = TestDb::new().await.unwrap();
    let events = newest(true);
    emit_widget(&test, &events, "alpha", 20).await;
    emit_widget(&test, &events, "beta", 18).await;
    let newest_id = emit_widget(&test, &events, "gamma", 17).await;
    // Six minutes after the previous one: a new entry.
    let fourth = emit_widget(&test, &events, "delta", 11).await;
    run(&test, &events, "activity").await;
    let all = entries(&test).await;
    assert_eq!(all.len(), 2, "{all:#?}");
    assert_eq!(changes(&all[0]), ["alpha", "beta", "gamma"]);
    assert_eq!(all[0].summary, "3 changes");
    assert_eq!(
        all[0].event_id,
        newest_id.as_uuid(),
        "the newest event's id"
    );
    assert!(all[0].same_time, "the newest event's occurred_at");
    assert_eq!(changes(&all[1]), ["delta"]);
    assert_eq!(all[1].event_id, fourth.as_uuid());
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_full_actor_decides_not_only_the_accountable_user() {
    let test = TestDb::new().await.unwrap();
    let events = newest(true);
    emit_at(&test, &events, person(), "a", AclSnapshot::org(), 9).await;
    emit_at(&test, &events, agent("TH-1"), "b", AclSnapshot::org(), 8).await;
    emit_at(&test, &events, agent("TH-2"), "c", AclSnapshot::org(), 7).await;
    run(&test, &events, "activity").await;
    let all = entries(&test).await;
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|e| e.actor_user_id == user().as_uuid()));
    // The same agent again merges into the TH-2 entry.
    emit_at(&test, &events, agent("TH-2"), "d", AclSnapshot::org(), 6).await;
    run(&test, &events, "activity").await;
    let all = entries(&test).await;
    assert_eq!(all.len(), 3);
    assert_eq!(changes(&all[2]), ["c", "d"]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn entries_never_mix_content_written_under_different_acls() {
    let test = TestDb::new().await.unwrap();
    let events = newest(true);
    let someone = Uuid::from_u128(0xD1);
    let restricted = || AclSnapshot::restricted(vec![someone]);
    let class = |c: &str| AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        data_class: Some(c.to_owned()),
        ..AclSnapshot::org()
    };
    // org then restricted
    emit_at(&test, &events, person(), "o1", AclSnapshot::org(), 30).await;
    emit_at(&test, &events, person(), "r1", restricted(), 29).await;
    // the reverse order, 10 minutes later
    emit_at(&test, &events, person(), "r2", restricted(), 15).await;
    emit_at(&test, &events, person(), "o2", AclSnapshot::org(), 14).await;
    // two data classes
    emit_at(&test, &events, person(), "c1", class("finance"), 3).await;
    emit_at(&test, &events, person(), "c2", class("health"), 2).await;
    run(&test, &events, "activity").await;
    let all = entries(&test).await;
    assert_eq!(all.len(), 6, "{all:#?}");
    let view: Vec<(Vec<String>, &str, Option<&str>)> = all
        .iter()
        .map(|e| (changes(e), e.visibility.as_str(), e.data_class.as_deref()))
        .collect();
    assert_eq!(
        view,
        [
            (vec!["o1".to_owned()], "org", None),
            (vec!["r1".to_owned()], "restricted", None),
            (vec!["r2".to_owned()], "restricted", None),
            (vec!["o2".to_owned()], "org", None),
            (vec!["c1".to_owned()], "org", Some("finance")),
            (vec!["c2".to_owned()], "org", Some("health")),
        ]
    );
    // The same ACL still merges.
    emit_at(&test, &events, person(), "c3", class("health"), 1).await;
    run(&test, &events, "activity").await;
    let all = entries(&test).await;
    assert_eq!(all.len(), 6);
    assert_eq!(changes(&all[5]), ["c2", "c3"]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_notifier_hears_the_ids_after_the_commit() {
    let test = TestDb::new().await.unwrap();
    let notes = Arc::new(Notes::default());
    let events = registry(true, true, true, Some(notes.clone()));
    emit_widget(&test, &events, "alpha", 3).await;
    emit_widget(&test, &events, "beta", 2).await;
    run(&test, &events, "activity").await;
    let all = sqlx::query_scalar::<_, Uuid>("SELECT id FROM events.activity")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(all.len(), 1, "merged");
    let calls = notes.calls();
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|c| c.len() == 1 && c[0].as_uuid() == all[0])
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_failed_transaction_writes_nothing_and_notifies_nobody() {
    let test = TestDb::new().await.unwrap();
    let notes = Arc::new(Notes::default());
    let events = registry(false, true, true, Some(notes.clone()));
    // The first draft is fine, the second cannot be stored: the whole event rolls back.
    emit_widget(&test, &events, "bad", 2).await;
    let out = run(&test, &events, "activity").await;
    assert_eq!((out.handled, out.parked), (0, 1));
    assert!(entries(&test).await.is_empty());
    assert!(notes.calls().is_empty());
    let processed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.processed_event WHERE consumer = 'activity'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(processed, 0, "the dedupe record rolled back too");
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- rolling deploys

async fn emit_gadget_v2(test: &TestDb, events: &Events) -> EventId {
    let draft = EventDraft::new(
        GADGET_UPDATED,
        subject(),
        &GadgetUpdatedV2 { name: "n".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
    let id = events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn a_newer_version_is_parked_as_unsupported_and_written_once_after_the_upgrade() {
    let test = TestDb::new().await.unwrap();
    let upgraded = newest(false);
    let gadget = emit_gadget_v2(&test, &upgraded).await;
    publish(&test, &upgraded).await;

    // The old binary knows gadgets as v1 only.
    let old = registry(false, false, false, None);
    let runner = old
        .consumer_runner("activity", test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!((out.handled, out.parked), (0, 1));
    assert_eq!(
        dead(&test, "activity").await,
        [("unsupported".to_owned(), false)]
    );
    assert!(entries(&test).await.is_empty());

    // The upgraded binary replays at the start of `run`.
    let runner = upgraded
        .consumer_runner("activity", test.db().clone(), ctx())
        .unwrap();
    let (stop, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(runner.run(async move {
        let _ = rx.await;
    }));
    let start = std::time::Instant::now();
    while dead(&test, "activity")
        .await
        .iter()
        .any(|(_, resolved)| !resolved)
    {
        assert!(start.elapsed() < Duration::from_secs(10), "no replay");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let all = entries(&test).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].event_id, gadget.as_uuid());
    assert_eq!(all[0].data, json!({"version": 2}));

    // Replaying again adds nothing.
    let out = replay_parked(&upgraded, test.db(), &ctx(), "activity")
        .await
        .unwrap();
    assert_eq!(out.replayed, 0);
    assert_eq!(entries(&test).await.len(), 1);
    test.close().await.unwrap();
}

#[tokio::test]
async fn domain_writes_records_an_event_of_an_unknown_type_without_parking_it() {
    let test = TestDb::new().await.unwrap();
    let upgraded = newest(false);
    let draft = EventDraft::new(
        THING_HAPPENED,
        subject(),
        &ThingHappened { what: "w".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let id = upgraded.emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    // The old binary does not know `fxplat` at all.
    let old = registry(false, false, false, None);
    let out = run(&test, &old, "audit.domain_writes").await;
    assert_eq!((out.handled, out.parked), (1, 0));
    assert!(dead(&test, "audit.domain_writes").await.is_empty());
    let (action, event_id): (String, Uuid) =
        sqlx::query_as("SELECT action, event_id FROM audit.entry WHERE category = 'domain_write'")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!((action.as_str(), event_id), (THING_HAPPENED, id.as_uuid()));
    // Its history line is up to the plugin the module belongs to.
    let out = run(&test, &old, "activity").await;
    assert_eq!((out.handled, out.parked), (1, 0));
    assert!(dead(&test, "activity").await.is_empty());
    assert!(entries(&test).await.is_empty());
    test.close().await.unwrap();
}

/// A plugin that is a program of its own has a consumer for its history: only its modules, and a
/// line that another consumer wrote already is not written twice.
#[tokio::test]
async fn a_plugin_writes_the_history_of_its_own_modules() {
    let test = TestDb::new().await.unwrap();
    let server = registry(false, false, false, None);
    let widget = emit_widget(&test, &server, "a", 0).await;
    let plugin = Events::builder()
        .without_platform_consumers()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(WIDGET_CREATED)
                    .version::<WidgetCreated>(1)
                    .activity(),
            ],
            describer: Some(Arc::new(Widgets { merge: false })),
        })
        .consumer(wrapt_events::history_consumer(
            "widgets.activity",
            vec!["widgets"],
        ))
        .build()
        .unwrap();
    let out = run(&test, &plugin, "widgets.activity").await;
    assert_eq!((out.handled, out.parked), (1, 0));
    let all = entries(&test).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].event_id, widget.as_uuid());
    run(&test, &server, "activity").await;
    assert_eq!(entries(&test).await.len(), 1);
    test.close().await.unwrap();
}

const PURGED: &str = "graph.entity.purged";

/// The server beside a plugin that writes the history of the widgets itself: it does not know
/// them, and purges.
fn purging() -> Events {
    Events::builder()
        .module(ModuleEvents {
            schema: FXPLAT,
            module: "graph",
            emitter: Emitter::Platform,
            events: vec![EventSpec::new(PURGED).version::<ThingHappened>(1)],
            describer: None,
        })
        .build()
        .unwrap()
}

/// The line of a widget event that names the record `RELATED`, written but not committed.
async fn write_line(tx: &mut sqlx::PgConnection, event: EventId) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM wrapt_api_v1.activity_add($1, $2)")
        .bind(event.as_uuid())
        .bind(json!([{"kind": "linked", "summary": "linked", "data": {},
            "related_ids": [Uuid::from_u128(RELATED)]}]))
        .fetch_one(tx)
        .await
        .unwrap()
}

/// The line is there but not committed when the purge marks the record and deletes its lines.
#[tokio::test]
async fn a_line_that_is_being_written_does_not_survive_the_purge() {
    let test = TestDb::new().await.unwrap();
    let widget = emit_widget(&test, &newest(false), "a", 2).await;
    publish(&test, &newest(false)).await;
    let mut writer = test.admin().begin().await.unwrap();
    assert_eq!(write_line(&mut writer, widget).await, 1);

    let mut record = subject();
    record.id = Uuid::from_u128(RELATED);
    let draft = EventDraft::new(
        PURGED,
        record,
        &ThingHappened { what: "w".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    purging().emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    publish(&test, &purging()).await;
    let runner = purging()
        .consumer_runner("activity", test.db().clone(), ctx())
        .unwrap();
    let purge = tokio::spawn(async move { runner.run_once().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let waited = !purge.is_finished();
    writer.commit().await.unwrap();
    let out = timeout(Duration::from_secs(20), purge)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!((out.handled, out.parked), (2, 0));
    assert!(entries(&test).await.is_empty(), "the line survived");
    assert!(waited);
    test.close().await.unwrap();
}

/// The other way round: the line waits for the purge and finds the mark.
#[tokio::test]
async fn a_line_that_waited_for_the_purge_is_not_written() {
    let test = TestDb::new().await.unwrap();
    let widget = emit_widget(&test, &newest(false), "a", 2).await;
    let mut purge = test.admin().begin().await.unwrap();
    for statement in wrapt_events::activity::CLOSE_HISTORY_SQL {
        sqlx::query(statement)
            .bind(Uuid::from_u128(RELATED))
            .execute(&mut *purge)
            .await
            .unwrap();
    }
    let pool = test.admin().clone();
    let writer = tokio::spawn(async move {
        let mut tx = pool.begin().await.unwrap();
        let written = write_line(&mut tx, widget).await;
        tx.commit().await.unwrap();
        written
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let waited = !writer.is_finished();
    purge.commit().await.unwrap();
    assert_eq!(writer.await.unwrap(), 0);
    assert!(waited);
    // A transaction that cannot see the mark must not write at all.
    let mut fixed = test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *fixed)
        .await
        .unwrap();
    let tried = sqlx::query("SELECT * FROM wrapt_api_v1.activity_add($1, '[]')")
        .bind(emit_widget(&test, &newest(false), "b", 1).await.as_uuid())
        .execute(&mut *fixed)
        .await
        .unwrap_err();
    assert_eq!(tried.as_database_error().unwrap().code().unwrap(), "WP422");
    drop(fixed);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_notifier_receives_notices_with_subject_kind_notability_and_acl() {
    let test = TestDb::new().await.unwrap();
    let notices = Arc::new(Notices::default());
    let events = registry_with(true, true, true, Some(notices.clone()));
    let principals = vec![Uuid::from_u128(0xC1)];
    let acl = AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: Visibility::Restricted,
        principals,
        data_class: Some("finance".into()),
    };
    emit_at(&test, &events, person(), "alpha", acl.clone(), 3).await;
    // Same ACL and actor within five minutes: merged into the first entry.
    emit_at(&test, &events, person(), "beta", acl.clone(), 2).await;
    run(&test, &events, "activity").await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM events.activity")
        .fetch_one(test.admin())
        .await
        .unwrap();
    let calls = notices.calls();
    assert_eq!(calls.len(), 2, "one call per event");
    let (first, second) = (&calls[0][0], &calls[1][0]);
    assert_eq!(first.id.as_uuid(), id);
    assert_eq!(first.subject_ref, "WG-1");
    assert_eq!(first.subject_id, subject().id);
    assert_eq!(second.subject_id, subject().id);
    assert_eq!(first.kind, NoticeKind::Created);
    assert!(first.notable);
    assert_eq!(first.acl, acl);
    assert_eq!(second.id.as_uuid(), id);
    assert_eq!(second.kind, NoticeKind::Updated);
    assert_eq!(second.acl, acl);
    test.close().await.unwrap();
}

#[tokio::test]
async fn notices_are_not_sent_on_rollback_or_redelivery() {
    let test = TestDb::new().await.unwrap();
    let notices = Arc::new(Notices::default());
    let events = registry_with(false, true, true, Some(notices.clone()));
    emit_widget(&test, &events, "bad", 3).await;
    run(&test, &events, "activity").await;
    assert!(notices.calls().is_empty(), "rolled back: nothing");
    let events = registry_with(false, true, true, Some(notices.clone()));
    emit_widget(&test, &events, "alpha", 2).await;
    run(&test, &events, "activity").await;
    assert_eq!(notices.calls().len(), 1);
    reset_cursor(test.db(), &ctx(), "activity", 0)
        .await
        .unwrap();
    run(&test, &events, "activity").await;
    assert_eq!(notices.calls().len(), 1, "redelivery: nothing more");
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_notifier_that_only_implements_activity_written_still_hears_the_ids() {
    let test = TestDb::new().await.unwrap();
    let notes = Arc::new(Notes::default());
    let events = registry(false, true, true, Some(notes.clone()));
    emit_widget(&test, &events, "alpha", 2).await;
    run(&test, &events, "activity").await;
    assert_eq!(notes.calls().len(), 1);
    assert_eq!(notes.calls()[0].len(), 1);
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- multi-class entries

async fn stored_classes(test: &TestDb) -> Vec<(Option<String>, Vec<String>)> {
    sqlx::query("SELECT data_class, data_classes FROM events.activity ORDER BY occurred_at, id")
        .fetch_all(test.admin())
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

#[tokio::test]
async fn the_data_classes_column_exists_and_an_n_minus_one_insert_succeeds() {
    let test = TestDb::new().await.unwrap();
    // The previous binary inserts without `data_classes` and with a primary class.
    sqlx::query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, \
         actor, actor_user_id, kind, data, summary, visibility, acl_principals, data_class) \
         VALUES ($1, $2, now(), $3, 'WG-1', '{}', $4, 'k', '{}', 's', 'org', '{}', 'revenue')",
    )
    .bind(Uuid::from_u128(1))
    .bind(Uuid::from_u128(2))
    .bind(Uuid::from_u128(3))
    .bind(Uuid::from_u128(4))
    .execute(test.admin())
    .await
    .unwrap();
    assert_eq!(
        stored_classes(&test).await,
        [(Some("revenue".to_owned()), Vec::<String>::new())]
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn insert_entry_stores_the_full_set_of_a_two_class_snapshot() {
    let test = TestDb::new().await.unwrap();
    let events = newest(false);
    let two = AclSnapshot::org().with_classes(
        [
            wrapt_core::principal::DataClass::CrmPii,
            wrapt_core::principal::DataClass::Revenue,
        ]
        .into_iter()
        .collect(),
    );
    let one = AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        data_class: Some("revenue".into()),
        ..AclSnapshot::org()
    };
    emit_at(&test, &events, person(), "two", two, 3).await;
    emit_at(&test, &events, person(), "one", one, 2).await;
    emit_at(&test, &events, person(), "none", AclSnapshot::org(), 1).await;
    run(&test, &events, "activity").await;
    assert_eq!(
        stored_classes(&test).await,
        [
            (
                Some("revenue".to_owned()),
                vec!["revenue".to_owned(), "crm.pii".to_owned()]
            ),
            (Some("revenue".to_owned()), vec!["revenue".to_owned()]),
            (None, Vec::<String>::new()),
        ]
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn coalescing_does_not_merge_entries_whose_class_sets_differ() {
    #[allow(non_upper_case_globals)]
    const CrmPii: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::CrmPii;
    #[allow(non_upper_case_globals)]
    const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    let test = TestDb::new().await.unwrap();
    let events = newest(true);
    let classes = |list: &[wrapt_core::principal::DataClass]| {
        AclSnapshot::org().with_classes(list.iter().copied().collect())
    };
    // Same primary class (revenue), different sets.
    emit_at(&test, &events, person(), "a", classes(&[Revenue]), 4).await;
    emit_at(
        &test,
        &events,
        person(),
        "b",
        classes(&[Revenue, CrmPii]),
        3,
    )
    .await;
    run(&test, &events, "activity").await;
    assert_eq!(entries(&test).await.len(), 2);
    // The same set still merges.
    emit_at(
        &test,
        &events,
        person(),
        "c",
        classes(&[Revenue, CrmPii]),
        2,
    )
    .await;
    run(&test, &events, "activity").await;
    let all = entries(&test).await;
    assert_eq!(all.len(), 2);
    assert_eq!(changes(&all[1]), ["b", "c"]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_notice_carries_the_entrys_related_ids() {
    let test = TestDb::new().await.unwrap();
    let notices = Arc::new(Notices::default());
    let events = registry_with(false, true, true, Some(notices.clone()));
    emit_widget(&test, &events, "alpha", 2).await;
    run(&test, &events, "activity").await;
    let calls = notices.calls();
    assert_eq!(calls[0][0].related_ids, [Uuid::from_u128(RELATED)]);
    test.close().await.unwrap();
}
