//! The activity purge delete (database audit F9, 2026-12-01): it removes entries about the entity
//! and entries that list it as related, leaves others, and reaches `related_ids` through the GIN
//! index. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_events::activity::ENTRIES_OF_ENTITY_DELETE_SQL;
use wrapt_testkit::TestDb;
use wrapt_testkit::explain::{assert_plan_uses_index, explain_with};

async fn insert(test: &TestDb, n: u128, subject: u128, related: &[Uuid]) {
    sqlx::query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, \
         related_ids, actor, actor_user_id, kind, data, summary, visibility, acl_principals) \
         VALUES ($1, $2, now(), $3, 'WG-1', $4, '{}', $5, 'k', '{}', 's', 'org', '{}')",
    )
    .bind(Uuid::from_u128(n))
    .bind(Uuid::from_u128(n + 1000))
    .bind(Uuid::from_u128(subject))
    .bind(related)
    .bind(Uuid::from_u128(0xA1))
    .execute(test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn purging_an_entity_removes_its_entries_and_those_listing_it_as_related() {
    let test = TestDb::new().await.unwrap();
    let entity = Uuid::from_u128(0x77);
    insert(&test, 1, 0x77, &[]).await;
    insert(&test, 2, 0x88, &[Uuid::from_u128(0x99), entity]).await;
    insert(&test, 3, 0x88, &[Uuid::from_u128(0x99)]).await;
    sqlx::query(ENTRIES_OF_ENTITY_DELETE_SQL)
        .bind(entity)
        .execute(test.admin())
        .await
        .unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM events.activity")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(left, [Uuid::from_u128(3)]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_purge_delete_reaches_related_ids_through_the_gin_index() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan = explain_with(&mut tx, ENTRIES_OF_ENTITY_DELETE_SQL, |q| {
        q.bind(Uuid::from_u128(0x77))
    })
    .await;
    assert_plan_uses_index(&plan, "activity_related_ids_idx");
}
