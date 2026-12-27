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
async fn f7_identity_push_reads_use_the_seq_indexes() {
    for (table, index) in [
        ("person", "person_seq_idx"),
        ("identity_link", "identity_link_seq_idx"),
        ("account", "account_seq_idx"),
        ("account_member", "account_member_seq_idx"),
    ] {
        let p = plan(&format!("SELECT max(seq) FROM analytics.{table}")).await;
        // `max` plans a backward scan, which the helper's node match does not cover.
        assert!(
            p.contains(&format!("Index Only Scan Backward using {index}")),
            "plan did not use {index}:\n{p}"
        );
        let p = plan(&format!(
            "SELECT seq FROM analytics.{table} WHERE seq > 1 AND seq <= 5 ORDER BY seq"
        ))
        .await;
        assert_plan_uses_index(&p, index);
    }
}
