//! `project_id` on revenue sources (ADR-0112, PJ7 T1, PJ8b): NOT NULL, indexed, with a foreign key
//! to the registry and a key unique per project only (PJ8h-2 dropped the global `source_key_key`;
//! the warehouse identifies a source by its separate `warehouse_id`); the frozen statement of the previous binary (N-1) that
//! leaves the project out is refused, and the shape it writes today (with a project) works.

use uuid::Uuid;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_testkit::TestDb;

/// The exact INSERT of the previous binary for a source (sources.rs before PJ7). Frozen: do not
/// edit it to fit a later schema (ADR-0003).
const N1_SOURCE: &str = "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
        reporting_timezone, seat_metadata_key, workspace_metadata_key, created_by, catalog_expanded_at)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now())";

/// The previous binary's source insert as main writes it (the frozen one plus the project).
const N1_SOURCE_WITH_PROJECT: &str = "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
        reporting_timezone, seat_metadata_key, workspace_metadata_key, created_by, catalog_expanded_at, project_id)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now(), $12)";

async fn n1_source(
    test: &TestDb,
    key: &str,
    account: &str,
    project: Option<Uuid>,
) -> sqlx::Result<Uuid> {
    let id = Uuid::now_v7();
    let query = sqlx::query(if project.is_some() {
        N1_SOURCE_WITH_PROJECT
    } else {
        N1_SOURCE
    })
    .bind(id)
    .bind(key)
    .bind("N-1 source")
    .bind(Uuid::now_v7())
    .bind(account)
    .bind("2026-01-28")
    .bind("usd")
    .bind("UTC")
    .bind("product_name")
    .bind(None::<String>)
    .bind(None::<Uuid>);
    let query = match project {
        Some(p) => query.bind(p),
        None => query,
    };
    query.execute(test.admin()).await?;
    Ok(id)
}

async fn project(test: &TestDb, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(test.admin())
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn the_column_is_not_null_uuid_indexed_and_has_a_foreign_key() {
    let test = TestDb::new().await.unwrap();
    let column: (String, String) = sqlx::query_as(
        "SELECT data_type, is_nullable FROM information_schema.columns
         WHERE table_schema = 'revenue' AND table_name = 'source' AND column_name = 'project_id'",
    )
    .fetch_one(test.admin())
    .await
    .expect("project_id column");
    assert_eq!(column, ("uuid".into(), "NO".into()));
    let partial: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'revenue' AND tablename = 'source'
         AND indexdef LIKE '%(project_id)%' AND indexdef LIKE '%WHERE (project_id IS NOT NULL)%'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(partial, 1, "one partial index on project_id");
    let fk: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conrelid = 'revenue.source'::regclass
         AND contype = 'f' AND confrelid = 'projects.project'::regclass",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(fk, 1, "foreign key to projects.project");
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_frozen_n1_insert_without_a_project_is_refused_and_the_one_with_it_works() {
    let test = TestDb::new().await.unwrap();
    let refused = n1_source(&test, "n1", "acct_N1", None)
        .await
        .expect_err("a source with no project");
    assert_eq!(
        refused.as_database_error().unwrap().code().as_deref(),
        Some("23502")
    );
    let id = n1_source(&test, "n1", "acct_N1", Some(DEFAULT_PROJECT_ID))
        .await
        .expect("N-1 insert with a project");
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM revenue.source WHERE id = $1")
        .bind(id)
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(project, DEFAULT_PROJECT_ID);
    test.close().await.unwrap();
}

#[tokio::test]
async fn keys_are_unique_per_project_only() {
    let test = TestDb::new().await.unwrap();
    let alpha = project(&test, "alpha").await;
    let insert =
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version,
            currency, reporting_timezone, project_id)
        VALUES ($1, $2, 'k', $3, $4, '2026-01-28', 'usd', 'UTC', $5)";
    sqlx::query(insert)
        .bind(Uuid::now_v7())
        .bind("same")
        .bind(Uuid::now_v7())
        .bind("acct_A")
        .bind(alpha)
        .execute(test.admin())
        .await
        .unwrap();
    // The same key in the same project: only the per-project index refuses it.
    let again = sqlx::query(insert)
        .bind(Uuid::now_v7())
        .bind("same")
        .bind(Uuid::now_v7())
        .bind("acct_B")
        .bind(alpha)
        .execute(test.admin())
        .await
        .expect_err("a duplicate key");
    let sqlx::Error::Database(db) = again else {
        panic!("{again}")
    };
    assert_eq!(db.code().as_deref(), Some("23505"));
    assert_eq!(db.constraint(), Some("source_project_key"));
    // The global unique of release 1 is gone (PJ8h-2); the same key in another project is fine.
    let global: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conname = 'source_key_key'
         AND conrelid = 'revenue.source'::regclass",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(global, 0, "source_key_key is dropped");
    let beta = project(&test, "beta").await;
    sqlx::query(insert)
        .bind(Uuid::now_v7())
        .bind("same")
        .bind(Uuid::now_v7())
        .bind("acct_C")
        .bind(beta)
        .execute(test.admin())
        .await
        .expect("the same key in another project");
    // Existing rows and the other uniques survive.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.source WHERE key = 'same'")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 2);
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'revenue'
         AND indexname IN ('source_project_key', 'source_warehouse_id_key')",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(kept, 2);
    let unique: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'revenue'
         AND indexname = 'source_project_key' AND indexdef LIKE 'CREATE UNIQUE%(project_id, key)%'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(unique, 1);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_project_that_does_not_exist_is_refused() {
    let test = TestDb::new().await.unwrap();
    let error = sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version,
            currency, reporting_timezone, project_id)
         VALUES ($1, 'ghost', 'g', $2, 'acct_G', '2026-01-28', 'usd', 'UTC', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .execute(test.admin())
    .await
    .expect_err("the foreign key refuses an unknown project");
    let sqlx::Error::Database(db) = error else {
        panic!("{error}")
    };
    assert_eq!(db.constraint(), Some("source_project_fk"));
    test.close().await.unwrap();
}
