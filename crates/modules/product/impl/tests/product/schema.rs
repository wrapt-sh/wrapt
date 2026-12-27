//! The product schema as migrated: the CHECKs, unique keys and foreign keys refuse what they
//! guard (plan DT6 D9). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::PgPool;
use wrapt_testkit::TestDb;

/// The system user (`identity."user"`, seeded by the identity migration).
const USER: &str = "00000000-0000-7000-8000-000000000001";

fn id(n: u32) -> String {
    format!("01a16ac7-0000-7000-8000-{n:012}")
}

async fn exec(pool: &PgPool, sql: String) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await?;
    Ok(())
}

async fn insight(
    pool: &PgPool,
    n: u32,
    name: &str,
    kind: &str,
    query: &str,
) -> Result<(), sqlx::Error> {
    exec(
        pool,
        format!(
            "INSERT INTO product.saved_insight (id, name, kind, query, namespace, owner_id, \
             created_at, updated_at, created_by, updated_by, project_id) VALUES ('{}', '{name}', '{kind}', \
             '{query}', 'toucan', '{USER}', now(), now(), '{USER}', '{USER}', '01930000-0000-7000-8000-00000000de01')",
            id(n)
        ),
    )
    .await
}

async fn dashboard(pool: &PgPool, n: u32, slug: &str, namespace: &str) -> Result<(), sqlx::Error> {
    exec(
        pool,
        format!(
            "INSERT INTO product.dashboard (id, slug, name, namespace, owner_id, created_at, \
             updated_at, created_by, updated_by, project_id) VALUES ('{}', '{slug}', 'Name', '{namespace}', \
             '{USER}', now(), now(), '{USER}', '{USER}', '01930000-0000-7000-8000-00000000de01')",
            id(n)
        ),
    )
    .await
}

async fn card(
    pool: &PgPool,
    dashboard: u32,
    position: i32,
    kind: &str,
    metric: &str,
    insight: &str,
) -> Result<(), sqlx::Error> {
    exec(
        pool,
        format!(
            "INSERT INTO product.dashboard_card (dashboard_id, position, kind, metric_key, \
             insight_id) VALUES ('{}', {position}, '{kind}', {metric}, {insight})",
            id(dashboard)
        ),
    )
    .await
}

fn refused(result: Result<(), sqlx::Error>) -> bool {
    result.is_err_and(|e| matches!(e, sqlx::Error::Database(_)))
}

#[tokio::test]
async fn insights_refuse_a_bad_kind_name_namespace_and_query() {
    let t = TestDb::new().await.unwrap();
    let pool = t.admin();
    insight(pool, 1, "Funnel", "funnel", "{}").await.unwrap();
    for kind in ["funnel2", ""] {
        assert!(refused(insight(pool, 2, "X", kind, "{}").await), "{kind}");
    }
    assert!(refused(insight(pool, 3, "", "trend", "{}").await));
    assert!(refused(insight(pool, 4, "X", "trend", "[]").await));
    assert!(refused(
        exec(
            pool,
            format!(
                "UPDATE product.saved_insight SET namespace = 'Bad Space' WHERE id = '{}'",
                id(1)
            )
        )
        .await
    ));
}

#[tokio::test]
async fn dashboards_refuse_a_bad_slug_and_a_duplicate_slug() {
    let t = TestDb::new().await.unwrap();
    let pool = t.admin();
    dashboard(pool, 1, "product-health", "toucan")
        .await
        .unwrap();
    assert!(refused(
        dashboard(pool, 2, "product-health", "toucan").await
    ));
    for slug in ["Upper", "1abc", "has space", "under_score", ""] {
        assert!(refused(dashboard(pool, 3, slug, "toucan").await), "{slug}");
    }
    assert!(refused(dashboard(pool, 4, "ok", "Bad").await));
}

#[tokio::test]
async fn cards_hold_exactly_one_of_a_metric_key_or_an_insight() {
    let t = TestDb::new().await.unwrap();
    let pool = t.admin();
    dashboard(pool, 1, "board", "toucan").await.unwrap();
    insight(pool, 2, "Funnel", "funnel", "{}").await.unwrap();
    let ins = format!("'{}'", id(2));
    card(pool, 1, 0, "metric", "'MET-12'", "NULL")
        .await
        .unwrap();
    card(pool, 1, 1, "insight", "NULL", &ins).await.unwrap();
    // Both, neither, the wrong one for the kind.
    assert!(refused(card(pool, 1, 2, "metric", "'MET-1'", &ins).await));
    assert!(refused(card(pool, 1, 3, "metric", "NULL", "NULL").await));
    assert!(refused(
        card(pool, 1, 4, "insight", "'MET-1'", "NULL").await
    ));
    assert!(refused(card(pool, 1, 5, "metric", "NULL", &ins).await));
    // A malformed key, an unknown kind.
    assert!(refused(card(pool, 1, 6, "metric", "'met-1'", "NULL").await));
    assert!(refused(card(pool, 1, 7, "chart", "'MET-1'", "NULL").await));
    // A position is unique per dashboard and at most 23.
    assert!(refused(card(pool, 1, 0, "metric", "'MET-2'", "NULL").await));
    assert!(refused(
        card(pool, 1, 24, "metric", "'MET-2'", "NULL").await
    ));
    assert!(refused(
        card(pool, 1, -1, "metric", "'MET-2'", "NULL").await
    ));
    card(pool, 1, 23, "metric", "'MET-2'", "NULL")
        .await
        .unwrap();
    // An insight that does not exist, a dashboard that does not exist.
    let ghost = format!("'{}'", id(99));
    assert!(refused(card(pool, 1, 8, "insight", "NULL", &ghost).await));
    assert!(refused(
        card(pool, 77, 0, "metric", "'MET-3'", "NULL").await
    ));
}

#[tokio::test]
async fn the_purge_delete_order_names_every_data_table_of_the_schema() {
    let test = TestDb::new().await.unwrap();
    let mut tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'product' AND table_type = 'BASE TABLE' \
           AND table_name NOT IN ('purge_fence', '_sqlx_migrations')",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let mut ordered: Vec<String> = wrapt_product::DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    tables.sort();
    ordered.sort();
    assert_eq!(ordered, tables);
}
