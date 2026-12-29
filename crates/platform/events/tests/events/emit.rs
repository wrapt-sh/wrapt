//! `emit`, `emit_platform` and `dedupe` against a real database (plan T7). Needs
//! `WRAPT_TEST_DATABASE_URL`.
//!
//! A `Tx` without an actor cannot be made outside `wrapt-db` (only the startup check uses
//! one), so `NoActor` is tested on the validation function in `src/emit.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::Row;
use support::{
    FXPLAT, GADGET_UPDATED, GADGETS, GadgetUpdatedV1, THING_HAPPENED, ThingHappened, USER,
    WIDGET_CREATED, WIDGETS, ctx, fixture_events, subject, widget_draft,
};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, EventDraft, EventId, EventsError, MAX_FACETS_BYTES, MAX_PAYLOAD_BYTES, Visibility,
    dedupe,
};
use wrapt_testkit::TestDb;

async fn count(test: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn emit_writes_one_row_with_every_column() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();
    let cause = Uuid::from_u128(0xca);
    let draft = widget_draft()
        .facets(
            json!({"status": "new", "n": 2, "ok": true})
                .as_object()
                .cloned()
                .unwrap(),
        )
        .causation_id(cause)
        .client_key("idem-1")
        .traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01");
    let mut draft = draft;
    draft.acl = AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: Visibility::Restricted,
        principals: vec![Uuid::from_u128(5)],
        data_class: Some("pii".into()),
    };

    let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
    let id: EventId = events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();

    let rows = sqlx::query(
        "SELECT id, type, schema_version, module, actor, subject_ref, subject_id, \
         subject_version, payload, acl, causation_id, facets, client_key, traceparent, \
         correlation_id, feed_seq, published_at, \
         (occurred_at <= now() AND occurred_at > now() - interval '1 minute') AS recent \
         FROM events.outbox",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.get::<Uuid, _>("id"), id.as_uuid());
    assert_eq!(r.get::<String, _>("type"), WIDGET_CREATED);
    assert_eq!(r.get::<i16, _>("schema_version"), 1);
    assert_eq!(r.get::<String, _>("module"), "widgets");
    assert_eq!(
        r.get::<Value, _>("actor"),
        serde_json::to_value(cx.actor()).unwrap()
    );
    assert_eq!(r.get::<String, _>("subject_ref"), "WG-1");
    assert_eq!(
        r.get::<Uuid, _>("subject_id"),
        Uuid::parse_str(support::E1).unwrap()
    );
    assert_eq!(r.get::<Option<i64>, _>("subject_version"), Some(3));
    assert_eq!(r.get::<Value, _>("payload"), json!({"title": "A widget"}));
    assert_eq!(
        r.get::<Value, _>("acl"),
        json!({"visibility": "restricted", "principals": [Uuid::from_u128(5)], "data_class": "pii"})
    );
    assert_eq!(r.get::<Option<Uuid>, _>("causation_id"), Some(cause));
    assert_eq!(
        r.get::<Option<Value>, _>("facets"),
        Some(json!({"status": "new", "n": 2, "ok": true}))
    );
    assert_eq!(
        r.get::<Option<String>, _>("client_key").as_deref(),
        Some("idem-1")
    );
    assert_eq!(
        r.get::<Option<String>, _>("traceparent").as_deref(),
        Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
    );
    assert_eq!(
        r.get::<Uuid, _>("correlation_id"),
        cx.correlation_id().as_uuid()
    );
    assert_eq!(r.get::<Option<i64>, _>("feed_seq"), None);
    assert!(
        r.get::<Option<wrapt_core::Timestamp>, _>("published_at")
            .is_none()
    );
    assert!(r.get::<bool, _>("recent"));
}

#[tokio::test]
async fn optional_columns_default_to_null() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let mut d = widget_draft();
    d.subject.version = None;
    fixture_events().emit(&mut tx, d).await.unwrap();
    tx.commit().await.unwrap();
    let r = sqlx::query(
        "SELECT subject_version, causation_id, facets, client_key, traceparent FROM events.outbox",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(r.get::<Option<i64>, _>(0), None);
    assert_eq!(r.get::<Option<Uuid>, _>(1), None);
    assert_eq!(r.get::<Option<Value>, _>(2), None);
    assert_eq!(r.get::<Option<String>, _>(3), None);
    assert_eq!(r.get::<Option<String>, _>(4), None);
}

#[tokio::test]
async fn a_rolled_back_transaction_leaves_nothing() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    fixture_events()
        .emit(&mut tx, widget_draft())
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(count(&test).await, 0);
}

#[tokio::test]
async fn the_newest_version_is_stored() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
    let d = EventDraft::new(
        GADGET_UPDATED,
        subject(),
        &GadgetUpdatedV1 { title: "t".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    fixture_events().emit(&mut tx, d).await.unwrap();
    tx.commit().await.unwrap();
    let v: i16 = sqlx::query_scalar("SELECT schema_version FROM events.outbox")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(v, 2);
}

#[tokio::test]
async fn another_modules_type_is_not_owned() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let d = EventDraft::new(
        GADGET_UPDATED,
        subject(),
        &GadgetUpdatedV1 { title: "t".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let err = fixture_events().emit(&mut tx, d).await.unwrap_err();
    assert!(
        matches!(&err, EventsError::NotOwner { event_type, schema } if event_type == GADGET_UPDATED && schema == "fx_widgets"),
        "{err}"
    );
    tx.rollback().await.unwrap();
    assert_eq!(count(&test).await, 0);
}

#[tokio::test]
async fn an_unregistered_type_is_unknown() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let mut d = widget_draft();
    d.event_type = "widgets.widget.vanished".into();
    let err = fixture_events().emit(&mut tx, d).await.unwrap_err();
    assert!(matches!(err, EventsError::UnknownType(t) if t == "widgets.widget.vanished"));
}

fn thing() -> EventDraft {
    EventDraft::new(
        THING_HAPPENED,
        subject(),
        &ThingHappened { what: "it".into() },
        AclSnapshot::org(),
    )
    .unwrap()
}

#[tokio::test]
async fn platform_types_go_through_emit_platform_only() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let err = events.emit(&mut tx, thing()).await.unwrap_err();
    assert!(matches!(err, EventsError::PlatformEvent(_)), "{err}");
    tx.rollback().await.unwrap();
    assert_eq!(count(&test).await, 0);

    // From a widgets transaction, through the platform entry point.
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    events.emit_platform(&mut tx, thing()).await.unwrap();
    tx.commit().await.unwrap();
    let r = sqlx::query("SELECT type, module FROM events.outbox")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(r.get::<String, _>(0), THING_HAPPENED);
    assert_eq!(r.get::<String, _>(1), "fxplat");
    let _ = FXPLAT;
}

#[tokio::test]
async fn module_types_are_refused_by_emit_platform() {
    let test = TestDb::new().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let err = fixture_events()
        .emit_platform(&mut tx, widget_draft())
        .await
        .unwrap_err();
    assert!(matches!(err, EventsError::ModuleEvent(_)), "{err}");
}

#[tokio::test]
async fn refused_drafts_write_nothing() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let big = "x".repeat(MAX_PAYLOAD_BYTES);
    let nested = json!({"a": {"b": 1}});
    let long_facet = json!({"a": "y".repeat(MAX_FACETS_BYTES)});

    let mut over = widget_draft();
    over.payload = json!({"title": big});
    let mut not_object = widget_draft();
    not_object.payload = json!(["title"]);
    let mut nested_facets = widget_draft();
    nested_facets.facets = nested.as_object().cloned();
    let mut big_facets = widget_draft();
    big_facets.facets = long_facet.as_object().cloned();

    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let e = events.emit(&mut tx, over).await.unwrap_err();
    assert!(matches!(e, EventsError::PayloadTooLarge { .. }), "{e}");
    assert!(
        !e.to_string().contains("xxxxxxxx"),
        "the message leaks the payload"
    );
    let e = events.emit(&mut tx, not_object).await.unwrap_err();
    assert!(matches!(e, EventsError::PayloadNotObject(_)), "{e}");
    let e = events.emit(&mut tx, nested_facets).await.unwrap_err();
    assert!(matches!(e, EventsError::FacetsInvalid { .. }), "{e}");
    let e = events.emit(&mut tx, big_facets).await.unwrap_err();
    assert!(matches!(e, EventsError::FacetsTooLarge { .. }), "{e}");
    // The transaction is still usable: nothing reached the database.
    events.emit(&mut tx, widget_draft()).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(&test).await, 1);
}

#[tokio::test]
async fn the_actor_is_the_transactions() {
    let test = TestDb::new().await.unwrap();
    let user = UserId::from_uuid(Uuid::parse_str(USER).unwrap());
    let clock = wrapt_testkit::manual_clock();
    let principal = wrapt_core::principal::Principal::new(
        user,
        wrapt_core::principal::Role::Member,
        wrapt_core::principal::PrincipalKind::Session,
    );
    let cx = wrapt_core::Ctx::builder(Actor::User { user_id: user }, principal, clock)
        .build()
        .unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
    fixture_events()
        .emit(&mut tx, widget_draft())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let a: Value = sqlx::query_scalar("SELECT actor FROM events.outbox")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(a, json!({"type": "user", "user_id": USER}));
}

#[tokio::test]
async fn dedupe_is_true_once_per_consumer_and_event() {
    let test = TestDb::new().await.unwrap();
    let ev = EventId::new();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    assert!(dedupe(&mut tx, "widgets.tally", ev).await.unwrap());
    assert!(!dedupe(&mut tx, "widgets.tally", ev).await.unwrap());
    assert!(dedupe(&mut tx, "widgets.other", ev).await.unwrap());
    assert!(
        dedupe(&mut tx, "widgets.tally", EventId::new())
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    assert!(!dedupe(&mut tx, "widgets.tally", ev).await.unwrap());
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn dedupe_rolled_back_with_its_transaction_is_true_again() {
    let test = TestDb::new().await.unwrap();
    let ev = EventId::new();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    assert!(dedupe(&mut tx, "widgets.tally", ev).await.unwrap());
    tx.rollback().await.unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    assert!(dedupe(&mut tx, "widgets.tally", ev).await.unwrap());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn dedupe_uses_the_callers_schema() {
    let test = TestDb::new().await.unwrap();
    // gadgets has no processed_event table: the statement runs in its schema and fails there.
    let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
    let err = dedupe(&mut tx, "c", EventId::new()).await.unwrap_err();
    assert!(
        format!("{err:?}").contains("fx_gadgets.processed_event"),
        "{err:?}"
    );
}

/// Two modules (`inbox`, `comments`) share the schema `fx_widgets`.
fn shared_schema_events() -> wrapt_events::Events {
    use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
    Events::builder()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "inbox",
            emitter: Emitter::Module,
            events: vec![EventSpec::new("inbox.item.created").version::<ThingHappened>(1)],
            describer: None,
        })
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "comments",
            emitter: Emitter::Module,
            events: vec![EventSpec::new("comments.comment.created").version::<ThingHappened>(1)],
            describer: None,
        })
        .build()
        .expect("two modules on one schema build")
}

fn shared_draft(event_type: &'static str) -> EventDraft {
    EventDraft::new(
        event_type,
        subject(),
        &ThingHappened { what: "x".into() },
        AclSnapshot::org(),
    )
    .unwrap()
}

const SHARED_TYPES: [&str; 2] = ["inbox.item.created", "comments.comment.created"];

#[tokio::test]
async fn a_shared_schema_emits_the_types_of_every_module_on_it() {
    let test = TestDb::new().await.unwrap();
    let events = shared_schema_events();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    for t in SHARED_TYPES {
        events.emit(&mut tx, shared_draft(t)).await.unwrap();
    }
    tx.commit().await.unwrap();
    let modules: Vec<String> =
        sqlx::query_scalar("SELECT module FROM events.outbox ORDER BY module")
            .fetch_all(test.admin())
            .await
            .unwrap();
    assert_eq!(modules, ["comments", "inbox"]);
}

#[tokio::test]
async fn another_schemas_transaction_cannot_emit_a_shared_schema_type() {
    let test = TestDb::new().await.unwrap();
    let events = shared_schema_events();
    let mut tx = Tx::begin(test.db(), wrapt_db::Schema::new("fx_gadgets"), &ctx())
        .await
        .unwrap();
    for t in SHARED_TYPES {
        let err = events.emit(&mut tx, shared_draft(t)).await.unwrap_err();
        assert!(
            matches!(&err, EventsError::NotOwner { event_type, schema } if event_type == t && schema == "fx_gadgets"),
            "{err:?}"
        );
    }
}

#[tokio::test]
async fn emit_platform_as_writes_the_given_actor_and_keeps_the_correlation_id() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();
    let other = Actor::User {
        user_id: UserId::from_uuid(Uuid::from_u128(0xbeef)),
    };
    assert_ne!(&other, cx.actor());

    let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
    events
        .emit_platform_as(&mut tx, &other, thing())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let r = sqlx::query("SELECT actor, correlation_id, type FROM events.outbox")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(
        r.get::<Value, _>("actor"),
        serde_json::to_value(&other).unwrap()
    );
    assert_eq!(
        r.get::<Uuid, _>("correlation_id"),
        cx.correlation_id().as_uuid()
    );
    assert_eq!(r.get::<String, _>("type"), THING_HAPPENED);
}

#[tokio::test]
async fn emit_platform_as_still_refuses_module_types() {
    let test = TestDb::new().await.unwrap();
    let other = Actor::User {
        user_id: UserId::from_uuid(Uuid::from_u128(0xbeef)),
    };
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    let err = fixture_events()
        .emit_platform_as(&mut tx, &other, widget_draft())
        .await
        .unwrap_err();
    assert!(matches!(err, EventsError::ModuleEvent(_)), "{err}");
    tx.rollback().await.unwrap();
    assert_eq!(count(&test).await, 0);
}
