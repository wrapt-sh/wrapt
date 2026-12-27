//! The metric catalog tables (plan DT4 A2, D4) on a real Postgres: enums are text plus CHECK,
//! tags are bounded, `(namespace, slug)` is unique, and the `MET` key sequence exists and is
//! the analytics role's, and the module registers the `MET` prefix.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicI64, Ordering};

use uuid::Uuid;
use wrapt_testkit::TestDb;

static NEXT: AtomicI64 = AtomicI64::new(1000);

async fn insert_metric(test: &TestDb) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO analytics.metric
         (id, key, namespace, slug, source, name, status, current_version, created_at, updated_at)
         VALUES ($1, 'MET-' || $2::text, 'toucan', $3, 'product', 'Fictional metric', 'draft', 1, now(), now())",
    )
    .bind(id)
    .bind(NEXT.fetch_add(1, Ordering::Relaxed))
    .bind(format!("m_{}", &id.simple().to_string()[20..]))
    .execute(test.admin())
    .await?;
    Ok(id)
}

async fn update_fails(test: &TestDb, assignment: &str) -> String {
    let id = insert_metric(test).await.unwrap();
    let sql = format!("UPDATE analytics.metric SET {assignment} WHERE id = $1");
    let error = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .execute(test.admin())
        .await
        .expect_err(assignment);
    match error {
        sqlx::Error::Database(db) => db.constraint().unwrap_or_default().to_owned(),
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn checks_refuse_bad_status_source_and_format() {
    let test = TestDb::new().await.unwrap();
    assert_eq!(
        update_fails(&test, "status = 'published'").await,
        "metric_status_check"
    );
    assert_eq!(
        update_fails(&test, "source = 'marketing'").await,
        "metric_source_check"
    );
    assert_eq!(
        update_fails(&test, "format = 'text'").await,
        "metric_format_check"
    );
    assert_eq!(
        update_fails(&test, "direction = 'sideways'").await,
        "metric_direction_check"
    );
    assert_eq!(update_fails(&test, "name = ''").await, "metric_name_check");
}

#[tokio::test]
async fn tags_are_bounded_to_twenty() {
    let test = TestDb::new().await.unwrap();
    assert_eq!(
        update_fails(
            &test,
            "tags = ARRAY(SELECT 't' || n FROM generate_series(1, 21) AS n)"
        )
        .await,
        "metric_tags_check"
    );
    let id = insert_metric(&test).await.unwrap();
    sqlx::query(
        "UPDATE analytics.metric SET tags = ARRAY(SELECT 't' || n FROM generate_series(1, 20) AS n)
         WHERE id = $1",
    )
    .bind(id)
    .execute(test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn certified_version_never_exceeds_current_and_precompute_is_bounded() {
    let test = TestDb::new().await.unwrap();
    assert_eq!(
        update_fails(&test, "certified_version = 2").await,
        "metric_certified_version_check"
    );
    assert_eq!(
        update_fails(
            &test,
            "precompute_segments = ARRAY(SELECT 'f' || n FROM generate_series(1, 21) AS n)"
        )
        .await,
        "metric_precompute_segments_check"
    );
}

#[tokio::test]
async fn namespace_and_slug_are_unique_together() {
    let test = TestDb::new().await.unwrap();
    let insert = |key: &'static str, namespace: &'static str| {
        let admin = test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO analytics.metric
                 (id, key, namespace, slug, source, name, status, current_version, created_at, updated_at)
                 VALUES ($1, $2, $3, 'activation_7d', 'product', 'Activation', 'draft', 1, now(), now())",
            )
            .bind(Uuid::now_v7())
            .bind(key)
            .bind(namespace)
            .execute(&admin)
            .await
        }
    };
    insert("MET-1", "toucan").await.unwrap();
    insert("MET-2", "other").await.unwrap();
    let error = insert("MET-3", "toucan").await.expect_err("duplicate slug");
    match error {
        sqlx::Error::Database(db) => assert_eq!(db.constraint(), Some("metric_namespace_slug_key")),
        other => panic!("{other}"),
    }
    let error = insert("MET-1", "third").await.expect_err("duplicate key");
    match error {
        sqlx::Error::Database(db) => assert_eq!(db.constraint(), Some("metric_key_key")),
        other => panic!("{other}"),
    }
}

#[tokio::test]
async fn versions_and_certifications_are_keyed_and_checked() {
    let test = TestDb::new().await.unwrap();
    let id = insert_metric(&test).await.unwrap();
    let version = |n: i32, hash_len: i32| {
        let admin = test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO analytics.metric_version (metric_id, version, spec, computation_hash, created_at)
                 VALUES ($1, $2, '{}'::jsonb, decode(repeat('ab', $3), 'hex'), now())",
            )
            .bind(id)
            .bind(n)
            .bind(hash_len)
            .execute(&admin)
            .await
        }
    };
    version(1, 32).await.unwrap();
    assert!(version(1, 32).await.is_err(), "pk (metric_id, version)");
    assert!(version(2, 31).await.is_err(), "hash is 32 bytes");
    assert!(version(0, 32).await.is_err(), "versions start at 1");
    version(2, 32).await.unwrap();

    let user = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at)
         VALUES ($1, 'owner@acme.example', '@owner', 'Fictional Owner', 'member', 'active', now(), now())",
    )
    .bind(user)
    .execute(test.admin())
    .await
    .unwrap();
    let certify = |role: &'static str| {
        let admin = test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO analytics.metric_certification (metric_id, version, user_id, role, at)
                 VALUES ($1, 1, $2, $3, now())",
            )
            .bind(id)
            .bind(user)
            .bind(role)
            .execute(&admin)
            .await
        }
    };
    assert!(
        certify("admin").await.is_err(),
        "role is owner or certifier"
    );
    certify("owner").await.unwrap();
    assert!(
        certify("certifier").await.is_err(),
        "pk (metric, version, user)"
    );
}

#[tokio::test]
async fn the_met_key_sequence_and_prefix_are_the_analytics_modules() {
    let test = TestDb::new().await.unwrap();
    // The registry row itself is written at startup from `module_graph()`.
    let graph = wrapt_analytics::module_graph();
    assert_eq!(graph.module, wrapt_analytics::GRAPH_MODULE);
    assert_eq!(graph.module, "product");
    let spec = graph.prefixes.first().expect("one prefix");
    assert_eq!(spec.prefix.as_str(), "MET");
    assert_eq!(spec.entity_type, "metric");
    assert_eq!(spec.route, "/product/metrics/{key}");
    let allowed: bool = sqlx::query_scalar(
        "SELECT has_sequence_privilege('harness_analytics', 'graph.key_seq_met', 'USAGE')",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(allowed);
    let first: i64 = sqlx::query_scalar("SELECT nextval('graph.key_seq_met')")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(first, 1, "MET-1 is the first key");
}
