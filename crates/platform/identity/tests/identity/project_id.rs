//! `identity.agent_grant.project_id` (ADR-0112, PJ1b T1): nullable, indexed, no foreign key, and
//! the frozen statement of the previous binary (N-1) still works and leaves it null. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_testkit::TestDb;

/// The previous binary's grant INSERT, frozen: do not edit it to fit a later schema.
const FROZEN_N1_GRANT: &str = "INSERT INTO identity.agent_grant \
     (id, on_behalf_of, subject_ref, scopes, data_classes, resource_limit, toolsets, tools, \
      policies, binding, sandbox_id, epoch, created_at, expires_at, created_by) \
     VALUES ($1, $2, 'TH-1', '{tasks:read}', '{}', NULL, '{}', NULL, '{}'::jsonb, 'sandbox', \
             'sb-1', 1, now(), now() + interval '1 hour', '{}'::jsonb)";

#[tokio::test]
async fn the_column_is_nullable_indexed_and_has_no_foreign_key() {
    let t = TestDb::new().await.unwrap();
    let nullable: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = 'identity' \
         AND table_name = 'agent_grant' AND column_name = 'project_id'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(nullable, "YES");
    let indexed: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'identity' \
         AND tablename = 'agent_grant' AND indexdef LIKE '%(project_id)%'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 1);
    let fks: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint c JOIN pg_attribute a ON a.attrelid = c.conrelid \
         AND a.attnum = ANY (c.conkey) WHERE c.conrelid = 'identity.agent_grant'::regclass \
         AND c.contype = 'f' AND a.attname = 'project_id'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(
        fks, 0,
        "identity migrates before projects: a soft reference"
    );
}

#[tokio::test]
async fn frozen_n1_grant_insert_still_works_and_leaves_the_project_null() {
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
    sqlx::query(FROZEN_N1_GRANT)
        .bind(id)
        .bind(user)
        .execute(t.admin())
        .await
        .unwrap();
    let p: Option<Uuid> = query_scalar("SELECT project_id FROM identity.agent_grant WHERE id = $1")
        .bind(id)
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(p, None);
}
