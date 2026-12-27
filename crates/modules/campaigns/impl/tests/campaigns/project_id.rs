//! `campaigns.campaign.project_id` (ADR-0112, PJ6 T1, contracted by PJ8a): NOT NULL, indexed, a
//! validated foreign key, the per-project slug index replacing the old one, and the frozen
//! statement of the previous binary (N-1) refused loudly (the known limit of a contract step,
//! ADR-0003). Needs `WRAPT_TEST_DATABASE_URL`.

use sqlx::query_scalar;
use uuid::Uuid;

use crate::support::{Fx, user};

/// The previous binary's insert, frozen: do not edit it to fit a later schema.
const FROZEN_N1_CAMPAIGN: &str = "INSERT INTO campaigns.campaign (id, number, slug, name, type, \
     owner_id, created_at, created_by, created_via, updated_at, updated_by, updated_via) \
     VALUES ($1, 9001, 'n1-campaign', 'Old campaign', 'webinar', $2, now(), $2, '{}', now(), $2, '{}')";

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
async fn the_column_is_not_null_indexed_and_has_a_validated_foreign_key() {
    let fx = Fx::new().await;
    assert_column(&fx.test, "campaigns", "campaign").await;
}

#[tokio::test]
async fn the_per_project_slug_index_replaces_the_old_one() {
    let fx = Fx::new().await;
    let n: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'campaigns' AND tablename = 'campaign' \
         AND indexdef LIKE 'CREATE UNIQUE INDEX%(project_id, slug)%deleted_at IS NULL%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 1);
    let old: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'campaigns' AND tablename = 'campaign' \
         AND indexdef LIKE 'CREATE UNIQUE INDEX%(slug)%deleted_at IS NULL%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(old, 0);
}

#[tokio::test]
async fn frozen_n1_insert_is_refused_because_the_project_is_required() {
    let fx = Fx::new().await;
    let error = sqlx::query(FROZEN_N1_CAMPAIGN)
        .bind(Uuid::now_v7())
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.to_string()))
            .as_deref(),
        Some("23502")
    );
}
