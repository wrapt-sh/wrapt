//! `analytics.property.project_id` and `analytics.annotation.project_id` (ADR-0112, PJ7 T1, PJ8b):
//! NOT NULL, indexed, with a foreign key to the registry and a per-project unique slug (the global
//! one is dropped); the frozen statements of the previous binary (N-1) that leave the project out
//! are refused, and the shapes it writes today (with a project) still work.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_testkit::TestDb;

/// The exact INSERT of the previous binary for a property (service.rs before PJ7). Frozen: do not edit
/// it to fit a later schema (ADR-0003).
const N1_PROPERTY: &str = "INSERT INTO analytics.property
     (slug, name, kind, namespace, timezone, cookie_domain, version, created_at, updated_at, created_by)
 VALUES ($1, $2, $3, $4, $5, $6, 1, now(), now(), NULL) RETURNING id";

/// The exact INSERT of the previous binary for an annotation (attribution/store.rs before PJ7).
const N1_ANNOTATION: &str = "INSERT INTO analytics.annotation
     (id, namespace, kind, at, ends_at, scope, ref, label, source, origin, dedupe_key,
      source_entity_id, created_by, created_at)
 VALUES ($1, $2, 'release', now(), NULL, '{\"properties\": [], \"events\": [], \"paths\": []}', NULL,
         'Fictional release', 'auto', 'app_version', $3, NULL, NULL, now())
 ON CONFLICT (dedupe_key) DO NOTHING";

const FIRST_PROJECT: Uuid = wrapt_projects_api::DEFAULT_PROJECT_ID;

/// The previous binary's property insert as main writes it (the frozen one plus the project).
const N1_PROPERTY_WITH_PROJECT: &str = "INSERT INTO analytics.property
     (slug, name, kind, namespace, timezone, cookie_domain, version, created_at, updated_at, created_by, project_id)
 VALUES ($1, $2, $3, $4, $5, $6, 1, now(), now(), NULL, $7) RETURNING id";

/// The previous binary's annotation insert as main writes it (the frozen one plus the project).
const N1_ANNOTATION_WITH_PROJECT: &str = "INSERT INTO analytics.annotation
     (id, namespace, kind, at, ends_at, scope, ref, label, source, origin, dedupe_key,
      source_entity_id, created_by, created_at, project_id)
 VALUES ($1, $2, 'release', now(), NULL, '{\"properties\": [], \"events\": [], \"paths\": []}', NULL,
         'Fictional release', 'auto', 'app_version', $3, NULL, NULL, now(), $4)
 ON CONFLICT (dedupe_key) DO NOTHING";

async fn column(test: &TestDb, table: &str) -> (String, String) {
    sqlx::query_as(
        "SELECT data_type, is_nullable FROM information_schema.columns
         WHERE table_schema = 'analytics' AND table_name = $1 AND column_name = 'project_id'",
    )
    .bind(table)
    .fetch_one(test.admin())
    .await
    .expect("project_id column")
}

#[tokio::test]
async fn the_columns_are_not_null_uuid_and_indexed() {
    let test = TestDb::new().await.unwrap();
    for table in ["property", "annotation"] {
        assert_eq!(column(&test, table).await, ("uuid".into(), "NO".into()));
        let indexes: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = 'analytics' AND tablename = $1
             AND indexdef LIKE '%(project_id)%' AND indexdef LIKE '%WHERE (project_id IS NOT NULL)%'",
        )
        .bind(table)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(indexes, 1, "{table}: one partial index on project_id");
        let fk: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_constraint WHERE conrelid = ('analytics.' || $1)::regclass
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
async fn frozen_n1_inserts_without_a_project_are_refused_and_the_ones_with_it_work() {
    let test = TestDb::new().await.unwrap();
    let refused = sqlx::query_scalar::<_, i16>(N1_PROPERTY)
        .bind("n1-site")
        .bind("N1 site")
        .bind("web")
        .bind("n1-site")
        .bind("UTC")
        .bind(Option::<String>::None)
        .fetch_one(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().code().as_deref(),
        Some("23502")
    );
    let refused = sqlx::query(N1_ANNOTATION)
        .bind(Uuid::now_v7())
        .bind("n1-site")
        .bind("release:n1")
        .execute(test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().code().as_deref(),
        Some("23502")
    );
    let id: i16 = sqlx::query_scalar(N1_PROPERTY_WITH_PROJECT)
        .bind("n1-site")
        .bind("N1 site")
        .bind("web")
        .bind("n1-site")
        .bind("UTC")
        .bind(Option::<String>::None)
        .bind(FIRST_PROJECT)
        .fetch_one(test.admin())
        .await
        .expect("N-1 property insert with a project");
    let project: Uuid =
        sqlx::query_scalar("SELECT project_id FROM analytics.property WHERE id = $1")
            .bind(id)
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(project, FIRST_PROJECT);
    let annotation = Uuid::now_v7();
    sqlx::query(N1_ANNOTATION_WITH_PROJECT)
        .bind(annotation)
        .bind("n1-site")
        .bind("release:n1")
        .bind(FIRST_PROJECT)
        .execute(test.admin())
        .await
        .expect("N-1 annotation insert with a project");
    let project: Uuid =
        sqlx::query_scalar("SELECT project_id FROM analytics.annotation WHERE id = $1")
            .bind(annotation)
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(project, FIRST_PROJECT);
}

#[tokio::test]
async fn slug_is_unique_per_project_and_the_global_index_is_gone() {
    let test = TestDb::new().await.unwrap();
    for slug in ["alpha", "beta"] {
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(Uuid::now_v7())
            .bind(slug)
            .execute(test.admin())
            .await
            .unwrap();
    }
    let alpha: Uuid = sqlx::query_scalar("SELECT id FROM projects.project WHERE slug = 'alpha'")
        .fetch_one(test.admin())
        .await
        .unwrap();
    let insert = "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
                  VALUES ($1, 'Fictional', 'web', $1, 'UTC', 1, now(), now(), $2)";
    sqlx::query(insert)
        .bind("shop")
        .bind(alpha)
        .execute(test.admin())
        .await
        .unwrap();
    let again = sqlx::query(insert)
        .bind("shop")
        .bind(alpha)
        .execute(test.admin())
        .await
        .expect_err("a duplicate slug in one project");
    let sqlx::Error::Database(db) = again else {
        panic!("{again}")
    };
    // The global key is dropped (PJ8b): the per-project index answers.
    assert_eq!(db.constraint(), Some("property_project_slug"));
    let global: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conname = 'property_slug_key'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(global, 0);
    let index: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'analytics'
         AND indexname = 'property_project_slug' AND indexdef LIKE 'CREATE UNIQUE%'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(index, 1);
}

#[tokio::test]
async fn a_project_that_does_not_exist_is_refused() {
    let test = TestDb::new().await.unwrap();
    let error = sqlx::query(
        "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
         VALUES ('ghost', 'Ghost', 'web', 'ghost', 'UTC', 1, now(), now(), $1)",
    )
    .bind(Uuid::now_v7())
    .execute(test.admin())
    .await
    .expect_err("the foreign key refuses an unknown project");
    let sqlx::Error::Database(db) = error else {
        panic!("{error}")
    };
    assert_eq!(db.constraint(), Some("property_project_fk"));
}
