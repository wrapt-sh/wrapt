//! `product.dashboard.project_id` and `product.saved_insight.project_id` (ADR-0112, PJ7 T1):
//! indexed, with a foreign key to the registry and a per-project unique slug; contracted by PJ8a:
//! NOT NULL, the global slug index dropped, and the frozen statements of the previous binary (N-1)
//! refused loudly (the known limit of a contract step, ADR-0003). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_testkit::TestDb;

/// The system user (`identity."user"`, seeded by the identity migration).
const USER: &str = "00000000-0000-7000-8000-000000000001";

/// The exact INSERT of the previous binary for a dashboard (dashboards.rs before PJ7). Frozen: do
/// not edit it to fit a later schema (ADR-0003).
const N1_DASHBOARD: &str = "INSERT INTO product.dashboard (id, slug, name, description, notes_md, namespace, \
     owner_id, version, created_at, updated_at, created_by, updated_by) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8, $8, $7, $7)";

/// The exact INSERT of the previous binary for a saved insight (insights.rs before PJ7).
const N1_INSIGHT: &str = "INSERT INTO product.saved_insight (id, name, kind, query, namespace, owner_id, \
     version, created_at, updated_at, created_by, updated_by) \
     VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $7, $6, $6)";

#[tokio::test]
async fn the_columns_are_not_null_uuid_and_indexed() {
    let test = TestDb::new().await.unwrap();
    for table in ["dashboard", "saved_insight"] {
        let column: (String, String) = sqlx::query_as(
            "SELECT data_type, is_nullable FROM information_schema.columns
             WHERE table_schema = 'product' AND table_name = $1 AND column_name = 'project_id'",
        )
        .bind(table)
        .fetch_one(test.admin())
        .await
        .expect("project_id column");
        assert_eq!(column, ("uuid".into(), "NO".into()), "{table}");
        let indexes: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = 'product' AND tablename = $1
             AND indexdef LIKE '%(project_id)%' AND indexdef LIKE '%WHERE (project_id IS NOT NULL)%'",
        )
        .bind(table)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(indexes, 1, "{table}: one partial index on project_id");
        let fk: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_constraint WHERE conrelid = ('product.' || $1)::regclass
             AND contype = 'f' AND confrelid = 'projects.project'::regclass",
        )
        .bind(table)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(fk, 1, "{table}: foreign key to projects.project");
    }
}

#[tokio::test]
async fn frozen_n1_inserts_are_refused_because_the_project_is_required() {
    let test = TestDb::new().await.unwrap();
    let owner: Uuid = USER.parse().unwrap();
    let error = sqlx::query(N1_DASHBOARD)
        .bind(Uuid::now_v7())
        .bind("n1-board")
        .bind("N1 board")
        .bind("")
        .bind("")
        .bind("toucan")
        .bind(owner)
        .bind(chrono_now())
        .execute(test.admin())
        .await
        .expect_err("N-1 dashboard insert");
    let sqlx::Error::Database(db) = error else {
        panic!("{error}")
    };
    assert_eq!(db.code().as_deref(), Some("23502"));
    let error = sqlx::query(N1_INSIGHT)
        .bind(Uuid::now_v7())
        .bind("N1 insight")
        .bind("trend")
        .bind(serde_json::json!({}))
        .bind("toucan")
        .bind(owner)
        .bind(chrono_now())
        .execute(test.admin())
        .await
        .expect_err("N-1 insight insert");
    let sqlx::Error::Database(db) = error else {
        panic!("{error}")
    };
    assert_eq!(db.code().as_deref(), Some("23502"));
}

fn chrono_now() -> wrapt_core::Timestamp {
    "2026-11-13T10:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn dashboard_slug_is_unique_per_project() {
    let test = TestDb::new().await.unwrap();
    let owner: Uuid = USER.parse().unwrap();
    let project = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'alpha', 'alpha')")
        .bind(project)
        .execute(test.admin())
        .await
        .unwrap();
    let insert = "INSERT INTO product.dashboard (id, slug, name, namespace, owner_id, created_at,
                   updated_at, created_by, updated_by, project_id)
                  VALUES ($1, 'main', 'Main', 'toucan', $2, now(), now(), $2, $2, $3)";
    sqlx::query(insert)
        .bind(Uuid::now_v7())
        .bind(owner)
        .bind(project)
        .execute(test.admin())
        .await
        .unwrap();
    let again = sqlx::query(insert)
        .bind(Uuid::now_v7())
        .bind(owner)
        .bind(project)
        .execute(test.admin())
        .await
        .expect_err("a duplicate slug");
    let sqlx::Error::Database(db) = again else {
        panic!("{again}")
    };
    assert_eq!(db.constraint(), Some("dashboard_project_slug"));
    let index: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'product'
         AND indexname = 'dashboard_project_slug' AND indexdef LIKE 'CREATE UNIQUE%'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(index, 1);
}

#[tokio::test]
async fn a_project_that_does_not_exist_is_refused() {
    let test = TestDb::new().await.unwrap();
    let owner: Uuid = USER.parse().unwrap();
    let error = sqlx::query(
        "INSERT INTO product.saved_insight (id, name, kind, query, namespace, owner_id, created_at,
           updated_at, created_by, updated_by, project_id)
         VALUES ($1, 'Ghost', 'trend', '{}', 'toucan', $2, now(), now(), $2, $2, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(owner)
    .bind(Uuid::now_v7())
    .execute(test.admin())
    .await
    .expect_err("the foreign key refuses an unknown project");
    let sqlx::Error::Database(db) = error else {
        panic!("{error}")
    };
    assert_eq!(db.constraint(), Some("saved_insight_project_fk"));
}
