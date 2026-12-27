//! Structural plan and result tests for the database audit indexes (2026-12-01, P10). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::Executor;
use uuid::Uuid;
use wrapt_testkit::TestDb;
use wrapt_testkit::explain::{assert_plan_uses_index, explain_with};
use wrapt_threads::admission::OCCUPANCY_SQL;

/// The statement before the index, kept as the oracle.
const OLD_OCCUPANCY_SQL: &str = "SELECT count(*), count(*) FILTER (WHERE t.kind = 'interactive')
         FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
         WHERE t.status <> 'queued'
           AND (s.state NOT IN ('suspended_hot', 'suspended_cold', 'terminated', 'failed')
                OR (s.desired_state = 'running' AND t.status IN ('provisioning', 'resuming')))
           AND ($1::uuid IS NULL OR t.id <> $1)";

const STATES: &[&str] = &[
    "pending",
    "claiming",
    "attaching",
    "booting",
    "ready",
    "suspending",
    "suspended_hot",
    "suspended_cold",
    "resuming",
    "terminated",
    "failed",
];
const DESIRED: &[&str] = &["running", "suspended", "cold", "finished", "purged"];
const STATUSES: &[&str] = &[
    "queued",
    "provisioning",
    "idle",
    "running",
    "suspended",
    "resuming",
    "done",
    "failed",
];

#[tokio::test]
async fn p10_occupancy_count_uses_the_live_sandbox_index() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    tx.execute("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off")
        .await
        .unwrap();
    let p = explain_with(&mut tx, OCCUPANCY_SQL, |q| q.bind(None::<Uuid>)).await;
    assert_plan_uses_index(&p, "sandbox_live_idx");
}

#[tokio::test]
async fn p10_the_count_is_the_same_as_before_for_every_state_combination() {
    let test = TestDb::new().await.unwrap();
    let mut conn = test.admin().acquire().await.unwrap();
    conn.execute("SET session_replication_role = replica")
        .await
        .unwrap();
    let user = Uuid::now_v7();
    let mut n = 0_i64;
    let mut first = None;
    for status in STATUSES {
        for kind in ["interactive", "loop_run"] {
            for desired in DESIRED {
                for state in STATES {
                    n += 1;
                    let thread = Uuid::now_v7();
                    first.get_or_insert(thread);
                    let failure = if *status == "failed" {
                        ", 'other'"
                    } else {
                        ", NULL"
                    };
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via,
                            title, owner_id, status, agent, model, kind, failure_class, platform_project_id)
                         VALUES ($1, $2, $3, $3, '{{}}', '{{}}', 'T', $3, $4, 'claude', 'claude-opus-5-5', $5 {failure}, '01930000-0000-7000-8000-00000000de01')"
                    )))
                    .bind(thread)
                    .bind(n)
                    .bind(user)
                    .bind(*status)
                    .bind(kind)
                    .execute(&mut *conn)
                    .await
                    .unwrap();
                    sqlx::query("INSERT INTO threads.sandbox (id, thread_id, desired_state, state) VALUES ($1, $2, $3, $4)")
                        .bind(format!("th-{n}"))
                        .bind(thread)
                        .bind(*desired)
                        .bind(*state)
                        .execute(&mut *conn)
                        .await
                        .unwrap();
                }
            }
        }
    }
    sqlx::query("ANALYZE threads.sandbox")
        .execute(&mut *conn)
        .await
        .unwrap();
    for except in [None, first] {
        let old: (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(OLD_OCCUPANCY_SQL.to_owned()))
            .bind(except)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        // The new text, planned the way the index serves it (no sequential scan).
        conn.execute("SET enable_seqscan = off").await.unwrap();
        let new: (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(OCCUPANCY_SQL.to_owned()))
            .bind(except)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        conn.execute("RESET enable_seqscan").await.unwrap();
        assert_eq!(old, new, "except {except:?}");
        assert!(
            old.0 > 0 && old.1 > 0 && old.1 < old.0,
            "not vacuous: {old:?}"
        );
    }
}
