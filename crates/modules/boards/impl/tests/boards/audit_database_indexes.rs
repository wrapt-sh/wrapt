//! Structural plan tests for the database audit indexes (2026-12-01). Each test plans the audited
//! query on the empty migrated schema with sequential scans off and asserts the new index is
//! used by name. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_testkit::TestDb;
use wrapt_testkit::explain::{assert_plan_uses_index, explain};

/// Plan of `sql` with sequential scans (and bitmap scans) off, inside a transaction.
async fn plan(sql: &str) -> String {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    explain(&mut tx, sql).await
}

#[tokio::test]
async fn f11_doc_request_by_board_uses_an_index() {
    let p = plan(
        "DELETE FROM boards.doc_request WHERE doc_id = '00000000-0000-0000-0000-000000000001'",
    )
    .await;
    assert_plan_uses_index(&p, "doc_request_doc_idx");
}
