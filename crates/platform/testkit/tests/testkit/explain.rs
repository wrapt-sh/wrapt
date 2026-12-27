//! `explain` against a real server (set `WRAPT_TEST_DATABASE_URL`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_testkit::TestDb;
use wrapt_testkit::explain::{
    assert_plan_lacks, assert_plan_uses_index, explain, explain_with, plan_lacks, plan_uses_index,
};

#[tokio::test]
async fn explain_shows_the_index_and_no_seq_scan() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    for stmt in [
        "CREATE TABLE plan_probe (id int PRIMARY KEY, n int NOT NULL)",
        "INSERT INTO plan_probe SELECT g, g FROM generate_series(1, 20000) g",
        "CREATE INDEX plan_probe_n_idx ON plan_probe (n)",
        "ANALYZE plan_probe",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(stmt.to_owned()))
            .execute(&mut conn)
            .await
            .unwrap();
    }

    let plan = explain(&mut conn, "SELECT id FROM plan_probe WHERE n = 777").await;
    assert!(plan_uses_index(&plan, "plan_probe_n_idx"), "{plan}");
    assert!(plan_lacks(&plan, "Seq Scan"), "{plan}");
    assert_plan_uses_index(&plan, "plan_probe_n_idx");
    assert_plan_lacks(&plan, "Seq Scan");

    let plan = explain_with(&mut conn, "SELECT id FROM plan_probe WHERE n = $1", |q| {
        q.bind(777_i32)
    })
    .await;
    assert_plan_uses_index(&plan, "plan_probe_n_idx");

    // Nothing was executed: EXPLAIN without ANALYZE reports no timing.
    assert_plan_lacks(&plan, "actual time");

    let plan = explain(&mut conn, "SELECT id FROM plan_probe WHERE n + 0 = 777").await;
    assert!(plan_lacks(&plan, "plan_probe_n_idx"), "{plan}");
    assert!(!plan_lacks(&plan, "Seq Scan"), "{plan}");

    drop(conn);
    db.close().await.unwrap();
}
