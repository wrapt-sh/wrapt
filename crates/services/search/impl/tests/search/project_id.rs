//! `search.document.project_id` (ADR-0112, PJ1b T1): nullable, indexed, no foreign key, and the
//! frozen statement of the previous binary (N-1) still works and leaves it null. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_testkit::TestDb;

/// The previous binary's indexer INSERT, frozen (one row): do not edit it to fit a later schema.
const FROZEN_N1_DOCUMENT: &str = "INSERT INTO search.document (doc_id, entity_id, ref, module, \
     kind, part, anchor, title, subtitle, body, keywords, keyword_text, facets, lang, visibility, \
     acl_principals, data_classes, affinity, occurred_at, updated_at, source_version, doc_sha256) \
     VALUES ($1, $2, 'WG-1', 'widgets', 'widget', 'main', NULL, 'Old', NULL, '', '{}', '', \
     '{}'::jsonb, 'search.simple'::text::regconfig, 'org', '{}', '{}', '{}', NULL, now(), 1, '\\x00')";

#[tokio::test]
async fn the_column_is_nullable_indexed_and_has_no_foreign_key() {
    let t = TestDb::new().await.unwrap();
    let nullable: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = 'search' \
         AND table_name = 'document' AND column_name = 'project_id'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(nullable, "YES");
    let indexed: i64 = query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'search' \
         AND tablename = 'document' AND indexdef LIKE '%(project_id)%'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 1);
    let fks: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint c JOIN pg_attribute a ON a.attrelid = c.conrelid \
         AND a.attnum = ANY (c.conkey) WHERE c.conrelid = 'search.document'::regclass \
         AND c.contype = 'f' AND a.attname = 'project_id'",
    )
    .fetch_one(t.admin())
    .await
    .unwrap();
    assert_eq!(fks, 0, "a soft reference (plan decision 18)");
}

#[tokio::test]
async fn frozen_n1_document_insert_still_works_and_leaves_the_project_null() {
    let t = TestDb::new().await.unwrap();
    let id = Uuid::now_v7();
    sqlx::query(FROZEN_N1_DOCUMENT)
        .bind(id)
        .bind(Uuid::now_v7())
        .execute(t.admin())
        .await
        .unwrap();
    let p: Option<Uuid> = query_scalar("SELECT project_id FROM search.document WHERE doc_id = $1")
        .bind(id)
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(p, None);
    // PJ4S: the shared-projects column defaults to an empty list
    let shared: Vec<Uuid> =
        query_scalar("SELECT shared_project_ids FROM search.document WHERE doc_id = $1")
            .bind(id)
            .fetch_one(t.admin())
            .await
            .unwrap();
    assert!(shared.is_empty());
}
