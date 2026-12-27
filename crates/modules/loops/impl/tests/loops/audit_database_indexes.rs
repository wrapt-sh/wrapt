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
async fn f6_feedback_updates_use_the_proposal_and_target_ref_indexes() {
    let p = plan("UPDATE loops.output SET reason = reason WHERE proposal_ref = 'x'").await;
    assert_plan_uses_index(&p, "output_proposal_ref_idx");
    let p = plan("UPDATE loops.output SET reason = reason WHERE target_ref = 'x'").await;
    assert_plan_uses_index(&p, "output_target_ref_idx");
}
