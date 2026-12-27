//! `project_id` on the Outreach draft and send request (ADR-0112, PJ6 T1, contracted by PJ8a):
//! NOT NULL, indexed, a validated foreign key, and the frozen statements of the previous binary
//! (N-1) refused loudly (the known limit of a contract step, ADR-0003). Needs `WRAPT_TEST_DATABASE_URL`.

use sqlx::query_scalar;
use uuid::Uuid;

use crate::support::{Fx, user};

// The previous binary's inserts, frozen: do not edit them to fit a later schema.
const FROZEN_N1_REQUEST: &str = "INSERT INTO outreach.send_request (id, sender_user_id, \
     idempotency_key, request_fingerprint, to_addrs, subject, status, created_at, updated_at) \
     VALUES ($1, $2, 'user:n1:k1', 'f', '{a@x.example}', 'Old', 'sending', now(), now())";
const FROZEN_N1_DRAFT: &str = "INSERT INTO outreach.draft (id, number, on_behalf_of_user_id, \
     to_addrs, subject, submit_key, request_fingerprint, created_at, updated_at) \
     VALUES ($1, 9001, $2, '{a@x.example}', 'Old', 'draft:n1:k1', 'f', now(), now())";

async fn assert_column(t: &wrapt_testkit::TestDb, schema: &str, table: &str) {
    let nullable: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = $1 \
         AND table_name = $2 AND column_name = 'project_id'",
    )
    .bind(schema)
    .bind(table)
    .fetch_one(t.admin())
    .await
    .unwrap_or_else(|e| panic!("{table}: {e}"));
    assert_eq!(nullable, "NO", "{table}");
    let indexed: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = $1 AND tablename = $2 \
         AND indexdef LIKE '%(project_id)%'",
    )
    .bind(schema)
    .bind(table)
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 1, "{table}");
    let validated: Vec<bool> = query_scalar(
        "SELECT c.convalidated FROM pg_constraint c JOIN pg_attribute a \
         ON a.attrelid = c.conrelid AND a.attnum = ANY (c.conkey) \
         WHERE c.conrelid = ($1 || '.' || $2)::regclass AND c.contype = 'f' \
         AND a.attname = 'project_id' AND c.confrelid = 'projects.project'::regclass",
    )
    .bind(schema)
    .bind(table)
    .fetch_all(t.admin())
    .await
    .unwrap();
    assert_eq!(validated, [true], "{table}: one validated foreign key");
}

#[tokio::test]
async fn both_columns_are_not_null_indexed_and_have_a_validated_foreign_key() {
    let fx = Fx::new().await;
    assert_column(&fx.test, "outreach", "draft").await;
    assert_column(&fx.test, "outreach", "send_request").await;
}

#[tokio::test]
async fn frozen_n1_inserts_are_refused_because_the_project_is_required() {
    let fx = Fx::new().await;
    for (sql, id) in [
        (FROZEN_N1_REQUEST, Uuid::now_v7()),
        (FROZEN_N1_DRAFT, Uuid::now_v7()),
    ] {
        let error = sqlx::query(sql)
            .bind(id)
            .bind(user(1).as_uuid())
            .execute(fx.test.admin())
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23502")
        );
    }
}
