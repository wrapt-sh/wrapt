//! `Events::drop_outbox_for_module`: unpublished outbox rows of one module go, nothing else does.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{ctx, fixture_events, ok, outbox_row};
use wrapt_testkit::TestDb;

const A: &str = "00000000-0000-7000-8000-0000000000d1";
const B: &str = "00000000-0000-7000-8000-0000000000d2";
const C: &str = "00000000-0000-7000-8000-0000000000d3";
const D: &str = "00000000-0000-7000-8000-0000000000d4";

async fn ids(test: &TestDb) -> Vec<String> {
    sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM events.outbox ORDER BY id")
        .fetch_all(test.admin())
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.to_string())
        .collect()
}

#[tokio::test]
async fn only_unpublished_rows_of_the_module_are_deleted_and_a_second_call_deletes_none() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    // A, B: unpublished rows of `widgets`; C: published row of `widgets`; D: unpublished `gadgets`.
    for id in [A, B, C, D] {
        ok(test.admin(), &outbox_row(id, "2026-11-02T12:00:00Z")).await;
    }
    ok(
        test.admin(),
        &format!("UPDATE events.outbox SET module = 'gadgets' WHERE id = '{D}'"),
    )
    .await;
    ok(
        test.admin(),
        &format!(
            "UPDATE events.outbox SET feed_seq = nextval('events.feed_seq'), published_at = now() \
             WHERE id = '{C}'"
        ),
    )
    .await;

    let n = events
        .drop_outbox_for_module(test.db(), &ctx(), "widgets")
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(ids(&test).await, [C, D]);

    let again = events
        .drop_outbox_for_module(test.db(), &ctx(), "widgets")
        .await
        .unwrap();
    assert_eq!(again, 0);
    assert_eq!(ids(&test).await, [C, D]);
}

#[tokio::test]
async fn undelivered_to_counts_events_after_the_consumers_cursor_and_unpublished_ones() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    // A: published at feed_seq 1; B: published at feed_seq 2; C: unpublished; D: another payload.
    for id in [A, B, C, D] {
        ok(test.admin(), &outbox_row(id, "2026-11-02T12:00:00Z")).await;
    }
    ok(
        test.admin(),
        &format!(
            "UPDATE events.outbox SET payload = '{{\"kind\": \"email\"}}' \
             WHERE id IN ('{A}', '{B}', '{C}')"
        ),
    )
    .await;
    for (id, seq) in [(A, 1), (B, 2)] {
        ok(
            test.admin(),
            &format!(
                "UPDATE events.outbox SET feed_seq = {seq}, published_at = now() WHERE id = '{id}'"
            ),
        )
        .await;
    }
    let count = |consumer: &'static str| {
        let (events, db) = (events.clone(), test.db().clone());
        async move {
            events
                .undelivered_to(
                    &db,
                    &ctx(),
                    consumer,
                    "widgets.widget.created",
                    "kind",
                    "email",
                )
                .await
                .unwrap()
        }
    };
    // A consumer that never ran has a cursor of 0: A, B and the unpublished C are waiting.
    assert_eq!(count("fx.never").await, 3);
    ok(
        test.admin(),
        "INSERT INTO events.consumer (name, last_feed_seq) VALUES ('fx.behind', 1)",
    )
    .await;
    assert_eq!(count("fx.behind").await, 2, "B and the unpublished C");
    ok(
        test.admin(),
        "INSERT INTO events.consumer (name, last_feed_seq) VALUES ('fx.caught_up', 2)",
    )
    .await;
    assert_eq!(count("fx.caught_up").await, 1, "the unpublished C");
}

#[tokio::test]
async fn undelivered_to_counts_unresolved_parked_deliveries() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    for id in [A, B] {
        ok(test.admin(), &outbox_row(id, "2026-11-02T12:00:00Z")).await;
    }
    ok(
        test.admin(),
        &format!(
            "UPDATE events.outbox SET payload = '{{\"kind\": \"email\"}}', \
             feed_seq = CASE id WHEN '{A}' THEN 1 ELSE 2 END, published_at = now()"
        ),
    )
    .await;
    // The consumer is caught up, but its delivery of A failed and was parked.
    ok(
        test.admin(),
        "INSERT INTO events.consumer (name, last_feed_seq) VALUES ('fx.parked', 2)",
    )
    .await;
    ok(
        test.admin(),
        &format!(
            "INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts) \
             VALUES ('{D}', 'fx.parked', '{A}', 1, 'failed', 'boom', 3)"
        ),
    )
    .await;
    let count = || {
        let (events, db) = (events.clone(), test.db().clone());
        async move {
            events
                .undelivered_to(
                    &db,
                    &ctx(),
                    "fx.parked",
                    "widgets.widget.created",
                    "kind",
                    "email",
                )
                .await
                .unwrap()
        }
    };
    assert_eq!(count().await, 1, "the parked, unresolved delivery of A");
    ok(
        test.admin(),
        "UPDATE events.dead_letter SET resolved_at = now()",
    )
    .await;
    assert_eq!(count().await, 0, "resolved: delivered");
}
