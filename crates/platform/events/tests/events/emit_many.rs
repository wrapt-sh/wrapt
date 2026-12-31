//! `Events::emit_many`: one outbox statement for a batch, the same rows as repeated `emit`, and
//! all-or-nothing validation. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::Row;
use support::{WIDGET_CREATED, WIDGETS, WidgetCreated, ctx, fixture_events, subject, widget_draft};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, EventsError, Subject, Visibility};
use wrapt_testkit::TestDb;
use wrapt_testkit::statements::capture;

/// Draft `i`: every third has no optional columns, the rest fill facets, causation, a client
/// key and a trace; subjects alternate between versioned and unversioned.
fn draft(i: u128) -> EventDraft {
    let mut d = EventDraft::new(
        WIDGET_CREATED,
        Subject {
            reference: format!("WG-{}", i + 1).parse().unwrap(),
            id: Uuid::from_u128(0x100 + i),
            version: if i.is_multiple_of(2) {
                Some(wrapt_core::Version::try_from(i64::try_from(i).unwrap() + 1).unwrap())
            } else {
                None
            },
        },
        &WidgetCreated {
            title: format!("Widget {i}"),
        },
        AclSnapshot::org(),
    )
    .unwrap();
    if !i.is_multiple_of(3) {
        d = d
            .facets(
                json!({"n": i, "ok": i.is_multiple_of(2), "s": "x"})
                    .as_object()
                    .cloned()
                    .unwrap(),
            )
            .causation_id(Uuid::from_u128(0xca00 + i))
            .client_key(format!("key-{i}"))
            .traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01");
    }
    if i % 4 == 1 {
        d.acl = AclSnapshot {
            project_id: Some(Uuid::from_u128(0x9)),
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: Visibility::Restricted,
            principals: vec![Uuid::from_u128(5)],
            data_class: Some("pii".into()),
        };
    }
    d
}

fn drafts(n: u128) -> Vec<EventDraft> {
    (0..n).map(draft).collect()
}

/// Every column but the generated ones, in id order.
async fn rows(test: &TestDb) -> Vec<(Uuid, Value)> {
    sqlx::query(
        "SELECT id, to_jsonb(o) - 'id' - 'occurred_at' - 'feed_seq' - 'published_at' AS row \
         FROM events.outbox o ORDER BY id",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| (r.get("id"), r.get("row")))
    .collect()
}

async fn emit_many_in_tx(test: &TestDb, cx: &wrapt_core::Ctx, n: u128) -> (Vec<Uuid>, usize) {
    let events = fixture_events();
    let mut tx = Tx::begin(test.db(), WIDGETS, cx).await.unwrap();
    let batch = drafts(n);
    let cap = capture();
    let ids = events.emit_many(&mut tx, batch).await.unwrap();
    let outbox = cap
        .finish()
        .iter()
        .filter(|s| s.contains("event_publish("))
        .count();
    tx.commit().await.unwrap();
    (
        ids.iter().map(wrapt_events::EventId::as_uuid).collect(),
        outbox,
    )
}

#[tokio::test]
async fn a_batch_is_one_outbox_statement() {
    let test = TestDb::new().await.unwrap();
    let cx = ctx();
    for n in [5, 50] {
        let (ids, statements) = emit_many_in_tx(&test, &cx, n).await;
        assert_eq!(ids.len(), n as usize);
        assert_eq!(statements, 1, "{n} drafts");
    }
    assert_eq!(rows(&test).await.len(), 55);
}

#[tokio::test]
async fn the_rows_equal_those_of_repeated_emit_and_ids_follow_draft_order() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();

    let (ids, _) = emit_many_in_tx(&test, &cx, 12).await;
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
    let batched = rows(&test).await;
    assert_eq!(batched.iter().map(|r| r.0).collect::<Vec<_>>(), ids);

    sqlx::query("DELETE FROM events.outbox")
        .execute(test.admin())
        .await
        .unwrap();

    let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
    for d in drafts(12) {
        events.emit(&mut tx, d).await.unwrap();
    }
    tx.commit().await.unwrap();
    let single = rows(&test).await;

    assert_eq!(single.len(), 12);
    let strip = |v: &[(Uuid, Value)]| v.iter().map(|r| r.1.clone()).collect::<Vec<_>>();
    assert_eq!(strip(&batched), strip(&single));
    // Draft order is preserved: the payload titles run 0..12.
    for (i, r) in batched.iter().enumerate() {
        assert_eq!(r.1["payload"]["title"], format!("Widget {i}"));
    }
}

#[tokio::test]
async fn an_invalid_draft_fails_the_call_and_writes_nothing() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();
    let mut batch = drafts(3);
    let mut bad = widget_draft();
    bad.event_type = "widgets.widget.gone".into();
    batch.insert(2, bad);
    batch.push(draft(9));

    let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
    let cap = capture();
    let err = events.emit_many(&mut tx, batch).await.unwrap_err();
    assert!(matches!(err, EventsError::UnknownType(t) if t == "widgets.widget.gone"));
    assert!(cap.finish().is_empty(), "no statement for a refused batch");
    tx.commit().await.unwrap();
    assert!(rows(&test).await.is_empty());
}

#[tokio::test]
async fn an_empty_batch_costs_no_statement() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let cx = ctx();
    let mut tx = Tx::begin(test.db(), WIDGETS, &cx).await.unwrap();
    let cap = capture();
    assert!(
        events
            .emit_many(&mut tx, Vec::new())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(cap.finish().is_empty());
    tx.commit().await.unwrap();
    let _ = subject();
    assert!(rows(&test).await.is_empty());
}
