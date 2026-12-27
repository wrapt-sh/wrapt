//! The `inbox.items` consumer (plan D5): describers, `resolve_on`, test events, and replay
//! safety.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::{Map, Value, json};
use support::{
    APPROVAL, ASSIGNED, EV_ASSIGNED, EV_DONE, EV_OVERDUE, EV_RESUMED, EV_WAITING, Fx, OVERDUE,
    Payload, PayloadDescriber, SUGGESTED, fixture_registry, user,
};

fn test_facet() -> Option<Map<String, Value>> {
    let Value::Object(m) = json!({ "test": true }) else {
        unreachable!()
    };
    Some(m)
}

#[tokio::test]
async fn an_event_becomes_one_item_per_recipient() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    fx.emit(
        EV_ASSIGNED,
        &subject,
        &Payload::to(&[user(2), user(3)], "Assigned: fix the cable").group("maya"),
    )
    .await;
    let report = fx.drain().await;
    assert_eq!(report.handled["inbox.items"], 1);
    for n in [2, 3] {
        let items = fx.items_of(n).await;
        assert_eq!(items.len(), 1, "user {n}");
        assert_eq!(items[0].type_id, ASSIGNED);
        assert_eq!(items[0].title, "Assigned: fix the cable");
        assert_eq!(items[0].subject_ref.as_deref(), Some("tx:T-205"));
        assert_eq!(items[0].group_key.as_deref(), Some("tasks.assigned:maya"));
    }
    assert!(
        fx.event_types()
            .await
            .contains(&"inbox.item.created".to_owned())
    );
    assert_eq!(fx.occurrences().await, 2);
}

#[tokio::test]
async fn an_event_with_the_test_facet_creates_nothing() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-1").await;
    fx.emit_with(
        EV_ASSIGNED,
        &subject,
        &Payload::to(&[user(2)], "from a test run"),
        test_facet(),
    )
    .await;
    fx.drain().await;
    assert_eq!(fx.item_count().await, 0);
    assert_eq!(fx.occurrences().await, 0);
}

#[tokio::test]
async fn a_test_draft_from_a_describer_creates_nothing() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-1").await;
    let Value::Object(facets) = json!({ "draft_test": true }) else {
        unreachable!()
    };
    fx.emit_with(
        EV_ASSIGNED,
        &subject,
        &Payload::to(&[user(2)], "test draft"),
        Some(facets),
    )
    .await;
    fx.drain().await;
    assert_eq!(fx.item_count().await, 0);
}

#[tokio::test]
async fn a_describer_that_names_an_unregistered_type_parks_the_event() {
    let mut fixture = fixture_registry();
    fixture.builder = fixture
        .builder
        .describer(EV_RESUMED, Arc::new(PayloadDescriber("tasks.unregistered")));
    let fx = Fx::with(fixture).await;
    let subject = fx.entity("T-1").await;
    fx.emit(EV_RESUMED, &subject, &Payload::to(&[user(2)], "x"))
        .await;
    let report = fx.drain().await;
    assert_eq!(report.parked["inbox.items"], 1, "{report:?}");
    assert_eq!(fx.item_count().await, 0);
}

#[tokio::test]
async fn recipients_who_cannot_read_the_subject_get_nothing() {
    let fx = Fx::new().await;
    let secret = fx.restricted_entity("secret", &[user(2)]).await;
    fx.emit(
        EV_ASSIGNED,
        &secret,
        &Payload::to(&[user(2), user(3)], "restricted"),
    )
    .await;
    fx.drain().await;
    assert_eq!(fx.items_of(2).await.len(), 1);
    assert_eq!(fx.items_of(3).await.len(), 0);
}

#[tokio::test]
async fn a_describer_may_name_another_subject_that_resolves() {
    let fx = Fx::new().await;
    let event_subject = fx.entity("event-subject").await;
    let other = fx.entity("other").await;
    let mut p = Payload::to(&[user(2)], "about the other one");
    p.other_subject = Some("tx:other".to_owned());
    fx.emit(EV_ASSIGNED, &event_subject, &p).await;
    // a subject that does not exist produces no item and does not fail the event
    let mut q = Payload::to(&[user(3)], "about nothing");
    q.other_subject = Some("tx:nothing".to_owned());
    fx.emit(EV_ASSIGNED, &event_subject, &q).await;
    let report = fx.drain().await;
    assert_eq!(report.parked["inbox.items"], 0);
    let items = fx.items_of(2).await;
    assert_eq!(items[0].subject_ref.as_deref(), Some("tx:other"));
    let stored: uuid::Uuid = sqlx::query_scalar("SELECT subject_id FROM shell.inbox_item")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, other.id);
    assert_eq!(fx.items_of(3).await.len(), 0);
}

#[tokio::test]
async fn resolve_on_resolves_only_matching_condition_items() {
    let fx = Fx::new().await;
    let a = fx.entity("task-a").await;
    let b = fx.entity("task-b").await;
    // condition items about a (open and snoozed) and about b, an event item about a
    fx.emit(EV_OVERDUE, &a, &Payload::to(&[user(2)], "a is overdue"))
        .await;
    fx.emit(
        EV_OVERDUE,
        &a,
        &Payload::to(&[user(3)], "a is overdue for 3"),
    )
    .await;
    fx.emit(EV_OVERDUE, &b, &Payload::to(&[user(2)], "b is overdue"))
        .await;
    fx.emit(EV_ASSIGNED, &a, &Payload::to(&[user(2)], "a assigned"))
        .await;
    fx.drain().await;
    sqlx::query(
        "UPDATE shell.inbox_item SET state = 'snoozed', snoozed_until = now() + interval '1 day' \
         WHERE recipient_id = $1 AND title = 'a is overdue'",
    )
    .bind(user(2).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();

    fx.emit(EV_DONE, &a, &Payload::to(&[], "done")).await;
    fx.drain().await;

    let two = fx.items_of(2).await;
    let state = |title: &str| two.iter().find(|i| i.title == title).unwrap().state.clone();
    assert_eq!(
        state("a is overdue"),
        "resolved",
        "the snoozed one resolves too"
    );
    assert_eq!(state("b is overdue"), "open", "another subject");
    assert_eq!(
        state("a assigned"),
        "open",
        "an event item is not a condition"
    );
    assert_eq!(fx.items_of(3).await[0].state, "resolved");
    assert_eq!(
        two.iter()
            .find(|i| i.title == "a is overdue")
            .unwrap()
            .resolved_reason
            .as_deref(),
        Some("tasks.task.done")
    );
    let resolved = fx
        .event_types()
        .await
        .iter()
        .filter(|t| *t == "inbox.item.resolved")
        .count();
    assert_eq!(resolved, 2);
}

#[tokio::test]
async fn a_condition_item_about_the_same_subject_of_another_type_is_not_resolved() {
    let fx = Fx::new().await;
    let a = fx.entity("thread-a").await;
    fx.emit(EV_WAITING, &a, &Payload::to(&[user(2)], "needs approval"))
        .await;
    fx.emit(EV_OVERDUE, &a, &Payload::to(&[user(2)], "overdue"))
        .await;
    fx.drain().await;
    // `resume` resolves approvals only; EV_DONE resolves overdue only
    fx.emit(EV_RESUMED, &a, &Payload::to(&[], "resumed")).await;
    fx.drain().await;
    let items = fx.items_of(2).await;
    let of = |t: &str| items.iter().find(|i| i.type_id == t).unwrap().state.clone();
    assert_eq!(of(APPROVAL), "resolved");
    assert_eq!(of(OVERDUE), "open");
}

#[tokio::test]
async fn replaying_the_events_changes_nothing() {
    let fx = Fx::new().await;
    let a = fx.entity("task-a").await;
    // two events share a dedupe key: the second updates the first's item
    fx.emit(
        EV_ASSIGNED,
        &a,
        &Payload::to(&[user(2)], "first title").dedupe("k"),
    )
    .await;
    fx.emit(
        EV_ASSIGNED,
        &a,
        &Payload::to(&[user(2)], "second title").dedupe("k"),
    )
    .await;
    fx.emit(EV_ASSIGNED, &a, &Payload::to(&[user(3)], "plain"))
        .await;
    fx.drain().await;
    assert_eq!(fx.item_count().await, 2);
    let before = fx.items_of(2).await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].title, "second title");
    let occurrences = fx.occurrences().await;

    // a plain replay
    fx.replay("inbox.items").await;
    assert_eq!(fx.item_count().await, 2);
    assert_eq!(fx.items_of(2).await[0].title, "second title");
    assert_eq!(fx.occurrences().await, occurrences);

    // after the item was marked done
    sqlx::query("UPDATE shell.inbox_item SET state = 'done'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.replay("inbox.items").await;
    assert_eq!(fx.item_count().await, 2);
    assert!(fx.items_of(2).await.iter().all(|i| i.state == "done"));

    // with every processed_event row gone: the occurrences alone make it safe
    sqlx::query("DELETE FROM shell.processed_event")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.replay("inbox.items").await;
    assert_eq!(fx.item_count().await, 2);

    // and after retention removed the items themselves
    sqlx::query("DELETE FROM shell.inbox_item")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM shell.processed_event")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.replay("inbox.items").await;
    assert_eq!(fx.item_count().await, 0, "the occurrences are tombstones");
    assert_eq!(fx.occurrences().await, occurrences);
}

#[tokio::test]
async fn a_replayed_resolving_event_does_not_resolve_an_item_raised_after_it() {
    let fx = Fx::new().await;
    let a = fx.entity("task-a").await;
    fx.emit(EV_OVERDUE, &a, &Payload::to(&[user(2)], "overdue once"))
        .await;
    fx.drain().await;
    fx.emit(EV_DONE, &a, &Payload::to(&[], "done")).await;
    fx.drain().await;
    assert_eq!(fx.items_of(2).await[0].state, "resolved");
    // later the task is overdue again: a new open item
    fx.emit(EV_OVERDUE, &a, &Payload::to(&[user(2)], "overdue again"))
        .await;
    fx.drain().await;
    sqlx::query("DELETE FROM shell.processed_event")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.replay("inbox.items").await;
    let items = fx.items_of(2).await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].title, "overdue again");
    assert_eq!(
        items[1].state, "open",
        "the old done event must not resolve it"
    );
    let _ = SUGGESTED;
}
