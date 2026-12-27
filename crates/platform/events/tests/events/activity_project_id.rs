//! `events.activity.project_id` and `acl_projects` (ADR-0112, PJ1b T1): nullable, indexed, no
//! foreign key, and the frozen statement of the previous binary (N-1) still works against the new
//! schema and leaves both null. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_testkit::TestDb;

/// The exact statement of the previous binary for the activity writer, frozen: do not edit it to fit
/// a later schema (ADR-0003 expand and contract).
const FROZEN_N1_ACTIVITY: &str = "INSERT INTO events.activity (id, event_id, occurred_at, \
     subject_id, subject_ref, related_ids, actor, actor_user_id, kind, data, summary, notable, \
     coalesce_key, visibility, acl_principals, data_class, data_classes) \
     VALUES ($1, $2, now(), $3, 'WG-1', $4, '{}'::jsonb, $5, 'widgets.widget.created', '{}'::jsonb, \
     'Created', false, NULL, 'org', $6, NULL, $7)";

#[tokio::test]
async fn the_columns_are_nullable_indexed_and_have_no_foreign_key() {
    let t = TestDb::new().await.unwrap();
    for (col, ty) in [("project_id", "uuid"), ("acl_projects", "ARRAY")] {
        let row: (String, String) = sqlx::query_as(
            "SELECT is_nullable, data_type FROM information_schema.columns \
             WHERE table_schema = 'events' AND table_name = 'activity' AND column_name = $1",
        )
        .bind(col)
        .fetch_one(t.admin())
        .await
        .unwrap();
        assert_eq!(row, ("YES".to_owned(), ty.to_owned()), "{col}");
    }
    let indexed: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'events' \
         AND tablename = 'activity' AND indexdef LIKE '%(project_id)%'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 1);
    let fks: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint c JOIN pg_attribute a ON a.attrelid = c.conrelid \
         AND a.attnum = ANY (c.conkey) WHERE c.conrelid = 'events.activity'::regclass \
         AND c.contype = 'f' AND a.attname IN ('project_id', 'acl_projects')",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(fks, 0, "a soft reference (plan decision 18)");
}

#[tokio::test]
async fn frozen_n1_activity_insert_still_works_and_leaves_the_project_null() {
    let t = TestDb::new().await.unwrap();
    let id = Uuid::now_v7();
    sqlx::query(FROZEN_N1_ACTIVITY)
        .bind(id)
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(Vec::<Uuid>::new())
        .bind(Uuid::now_v7())
        .bind(Vec::<Uuid>::new())
        .bind(Vec::<String>::new())
        .execute(t.admin())
        .await
        .unwrap();
    let row: (Option<Uuid>, Option<Vec<Uuid>>) =
        sqlx::query_as("SELECT project_id, acl_projects FROM events.activity WHERE id = $1")
            .bind(id)
            .fetch_one(t.admin())
            .await
            .unwrap();
    assert_eq!(row, (None, None));
}
