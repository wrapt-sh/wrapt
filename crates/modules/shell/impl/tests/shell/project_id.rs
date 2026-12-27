//! `shell.inbox_item.project_id` (ADR-0112, PJ1b T1): nullable, indexed, no foreign key, and the
//! frozen statement of the previous binary (N-1) still works and leaves it null. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_testkit::TestDb;

/// The previous binary's inbox INSERT, frozen: do not edit it to fit a later schema.
const FROZEN_N1_ITEM: &str = "INSERT INTO shell.inbox_item \
       (id, recipient_id, type_id, class, severity, subject_ref, subject_id, source_ref, \
        source_event_id, actor, title, body_md, group_key, dedupe_key, primary_action, \
        lifecycle, state, due_at, overflow, created_at, updated_at) \
     VALUES ($1, $2, 'tasks.assigned', 'assignment', 'info', NULL, NULL, NULL, NULL, \
             '{}'::jsonb, 'Old item', '', NULL, NULL, 'open', 'event', 'open', NULL, false, \
             now(), now())";

#[tokio::test]
async fn the_column_is_nullable_indexed_and_has_no_foreign_key() {
    let t = TestDb::new().await.unwrap();
    let nullable: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = 'shell' \
         AND table_name = 'inbox_item' AND column_name = 'project_id'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(nullable, "YES");
    let indexed: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'shell' \
         AND tablename = 'inbox_item' AND indexdef LIKE '%(project_id)%'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 1);
    let fks: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint c JOIN pg_attribute a ON a.attrelid = c.conrelid \
         AND a.attnum = ANY (c.conkey) WHERE c.conrelid = 'shell.inbox_item'::regclass \
         AND c.contype = 'f' AND a.attname = 'project_id'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(fks, 0, "a soft reference (plan decision 18)");
}

#[tokio::test]
async fn frozen_n1_item_insert_still_works_and_leaves_the_project_null() {
    let t = TestDb::new().await.unwrap();
    let user = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, \
         created_at, updated_at) VALUES ($1, 'ada@acme.example', '@ada', 'Ada', 'member', \
         'active', now(), now())",
    )
    .bind(user)
    .execute(t.admin())
    .await
    .unwrap();
    let id = Uuid::now_v7();
    sqlx::query(FROZEN_N1_ITEM)
        .bind(id)
        .bind(user)
        .execute(t.admin())
        .await
        .unwrap();
    let p: Option<Uuid> = query_scalar("SELECT project_id FROM shell.inbox_item WHERE id = $1")
        .bind(id)
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(p, None);
}
