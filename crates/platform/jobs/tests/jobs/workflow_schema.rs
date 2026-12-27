//! Workflow schema and insert-only derived grants (SV9 T1.1, T1.2).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{AssertSqlSafe, Row};
use support::{env, sqlstate};
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::StartupProblem;

const TABLES: [&str; 3] = ["workflow_run", "workflow_step", "workflow_signal"];

#[tokio::test]
async fn workflow_tables_columns_and_indexes_exist_without_clock_defaults() {
    let env = env().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'jobs' AND table_name LIKE 'workflow_%' ORDER BY 1",
    )
    .fetch_all(env.test.admin())
    .await
    .unwrap();
    assert_eq!(tables, ["workflow_run", "workflow_signal", "workflow_step"]);
    let columns: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT column_name::text, data_type::text, is_nullable = 'YES' \
         FROM information_schema.columns WHERE table_schema = 'jobs' AND table_name = 'job' \
         AND column_name IN ('workflow_run_id', 'step') ORDER BY 1",
    )
    .fetch_all(env.test.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        [
            ("step".into(), "text".into(), true),
            ("workflow_run_id".into(), "uuid".into(), true)
        ]
    );
    let defaults: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'jobs' \
         AND table_name LIKE 'workflow_%' AND column_default IS NOT NULL",
    )
    .fetch_one(env.test.admin())
    .await
    .unwrap();
    assert_eq!(defaults, 0);
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname::text, indexdef FROM pg_indexes WHERE schemaname = 'jobs' \
         AND (indexname LIKE 'workflow_%_idx' OR indexname = 'job_workflow_run_idx') ORDER BY 1",
    )
    .fetch_all(env.test.admin())
    .await
    .unwrap();
    let names: Vec<&str> = indexes.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "job_workflow_run_idx",
            "workflow_run_finished_idx",
            "workflow_run_live_idx",
            "workflow_run_subject_idx",
            "workflow_signal_pending_idx",
            "workflow_signal_received_idx",
            "workflow_signal_run_idx",
            "workflow_step_finished_idx"
        ]
    );
    let definition = |name: &str| &indexes.iter().find(|(n, _)| n == name).unwrap().1;
    assert!(definition("job_workflow_run_idx").contains("WHERE (workflow_run_id IS NOT NULL)"));
    assert!(definition("workflow_run_live_idx").contains("(kind, state, version)"));
    assert!(definition("workflow_run_live_idx").contains("'running'"));
    assert!(definition("workflow_run_live_idx").contains("'waiting'"));
    assert!(definition("workflow_run_subject_idx").contains("(subject_ref)"));
    assert!(definition("workflow_signal_pending_idx").contains("(run_id, name, received_at, id)"));
    assert!(definition("workflow_signal_pending_idx").contains("WHERE (consumed_at IS NULL)"));
    assert!(definition("workflow_signal_run_idx").contains("(run_id)"));
}

#[test]
fn workflow_grants_are_exactly_insert_only() {
    for table in TABLES {
        let name = format!("jobs.{table}");
        let grant = wrapt_jobs::grants::required_grants()
            .iter()
            .find(|g| g.name == name)
            .unwrap();
        assert_eq!(grant.kind, wrapt_jobs::grants::GrantKind::Table);
        assert_eq!(grant.privileges, ["INSERT"]);
    }
}

#[tokio::test]
async fn widgets_can_insert_workflow_rows_with_foreign_keys_but_cannot_read_or_mutate_them() {
    let env = env().await;
    let run = Uuid::now_v7();
    let job = Uuid::now_v7();
    let now = env.clock.now();
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    sqlx::query(
        "INSERT INTO jobs.workflow_run \
         (id, kind, version, subject_ref, state, step, seq, data, actor, correlation_id, started_at, updated_at) \
         VALUES ($1, 'widgets.workflow', 1, 'W-1', 'running', 'prepare', 1, '{}', '{}', $1, $2, $2)",
    )
    .bind(run).bind(now).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO jobs.workflow_step \
         (run_id, seq, step, attempt, state, outcome, job_id, started_at, finished_at) \
         VALUES ($1, 1, 'prepare', 1, 'committed', '{}', $2, $3, $3)",
    )
    .bind(run)
    .bind(job)
    .bind(now)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO jobs.workflow_signal (id, run_id, name, payload, actor, received_at) \
         VALUES ($1, $2, 'review.decided', '{}', '{}', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(run)
    .bind(now)
    .execute(&mut *tx)
    .await
    .unwrap();
    for table in TABLES {
        for statement in [
            format!("SELECT * FROM jobs.{table}"),
            format!(
                "UPDATE jobs.{table} SET {} = NULL",
                if table == "workflow_signal" {
                    "consumed_at"
                } else {
                    "error"
                }
            ),
            format!("DELETE FROM jobs.{table}"),
        ] {
            sqlx::query("SAVEPOINT probe")
                .execute(&mut *tx)
                .await
                .unwrap();
            let error = sqlx::query(AssertSqlSafe(statement.clone()))
                .execute(&mut *tx)
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error), "42501", "{statement}");
            sqlx::query("ROLLBACK TO SAVEPOINT probe")
                .execute(&mut *tx)
                .await
                .unwrap();
        }
    }
    tx.commit().await.unwrap();
    for table in TABLES {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT count(*) AS n FROM jobs.{table}"
        )))
        .fetch_one(env.test.admin())
        .await
        .unwrap();
        assert_eq!(row.get::<i64, _>("n"), 1);
    }
}

#[tokio::test]
async fn startup_check_reports_each_missing_workflow_insert_grant() {
    let env = env().await;
    wrapt_jobs::check_database(&env.db, &[WIDGETS])
        .await
        .unwrap();
    for table in TABLES {
        sqlx::query(AssertSqlSafe(format!(
            "REVOKE INSERT ON jobs.{table} FROM {}",
            WIDGETS.role()
        )))
        .execute(env.test.admin())
        .await
        .unwrap();
    }
    let error = wrapt_jobs::check_database(&env.db, &[WIDGETS])
        .await
        .unwrap_err();
    assert_eq!(
        error.problems,
        TABLES.map(|table| StartupProblem::MissingTablePrivilege {
            role: WIDGETS.role(),
            table: format!("jobs.{table}"),
            privilege: "INSERT".into(),
        })
    );
}
