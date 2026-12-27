//! Derived grants and the startup check (plan T2).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query;
use support::{env, sqlstate};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_fixture_gadgets::SCHEMA as GADGETS;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_jobs::StartupProblem;

fn raw_insert() -> sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments> {
    query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, run_at, actor, correlation_id, created_at, updated_at) \
         VALUES ($1, 'default', 'fx.ok', '{}', 'available', now(), '{}', $1, now(), now())",
    )
    .bind(Uuid::now_v7())
}

async fn denied(tx: &mut Tx, sql: &'static str) {
    // A failed statement aborts the transaction, so each probe runs in its own savepoint.
    query("SAVEPOINT probe").execute(&mut **tx).await.unwrap();
    let e = query(sql).execute(&mut **tx).await.unwrap_err();
    assert_eq!(sqlstate(&e), "42501", "{sql}");
    query("ROLLBACK TO SAVEPOINT probe")
        .execute(&mut **tx)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_module_role_can_insert_and_select_jobs_but_nothing_else() {
    let env = env().await;
    let mut tx = Tx::begin(&env.db, WIDGETS, &env.cx).await.unwrap();
    raw_insert().execute(&mut *tx).await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs.job")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(n, 1);
    denied(&mut tx, "UPDATE jobs.job SET attempt = 1").await;
    denied(&mut tx, "DELETE FROM jobs.job").await;
    denied(&mut tx, "SELECT * FROM jobs.queue").await;
    denied(&mut tx, "UPDATE jobs.queue SET paused = true").await;
    denied(&mut tx, "SELECT * FROM jobs.schedule").await;
    denied(&mut tx, "SELECT * FROM jobs.singleton").await;
    denied(&mut tx, "SELECT * FROM jobs.reconcile").await;
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn check_database_passes_for_a_module_with_the_grants() {
    let env = env().await;
    env.jobs.check_database(&env.db, &[WIDGETS]).await.unwrap();
}

#[tokio::test]
async fn check_database_reports_every_missing_privilege_at_once() {
    let env = env().await;
    let err = env
        .jobs
        .check_database(&env.db, &[WIDGETS, GADGETS])
        .await
        .unwrap_err();
    let role = GADGETS.role();
    assert_eq!(
        err.problems,
        [
            StartupProblem::MissingSchemaPrivilege {
                role: role.clone(),
                schema: "jobs".to_owned(),
                privilege: "USAGE".to_owned(),
            },
            StartupProblem::MissingTablePrivilege {
                role: role.clone(),
                table: "jobs.job".to_owned(),
                privilege: "SELECT".to_owned(),
            },
            StartupProblem::MissingTablePrivilege {
                role: role.clone(),
                table: "jobs.job".to_owned(),
                privilege: "INSERT".to_owned(),
            },
            StartupProblem::MissingTablePrivilege {
                role: role.clone(),
                table: "jobs.workflow_run".to_owned(),
                privilege: "INSERT".to_owned(),
            },
            StartupProblem::MissingTablePrivilege {
                role: role.clone(),
                table: "jobs.workflow_step".to_owned(),
                privilege: "INSERT".to_owned(),
            },
            StartupProblem::MissingTablePrivilege {
                role,
                table: "jobs.workflow_signal".to_owned(),
                privilege: "INSERT".to_owned(),
            },
        ]
    );
    assert!(err.to_string().contains("6 problem(s)"));
}

#[tokio::test]
async fn a_module_without_a_role_is_reported() {
    let env = env().await;
    let ghost = wrapt_db::Schema::new("fx_ghost");
    let err = env
        .jobs
        .check_database(&env.db, std::slice::from_ref(&ghost))
        .await
        .unwrap_err();
    assert_eq!(err.problems, [StartupProblem::RoleMissing(ghost.role())]);
}

/// PF-27: the statements `check_database` issues do not depend on the number of modules.
#[tokio::test]
async fn check_database_statements_do_not_grow_with_the_number_of_modules() {
    let env = env().await;
    let few = [WIDGETS];
    let many: Vec<wrapt_db::Schema> = (0..22).map(|_| WIDGETS).collect();
    // Warm the pool so connection setup is outside both windows.
    env.jobs.check_database(&env.db, &few).await.unwrap();

    let window = wrapt_testkit::statements::capture();
    env.jobs.check_database(&env.db, &few).await.unwrap();
    let with_few = window.finish().len();

    let window = wrapt_testkit::statements::capture();
    env.jobs.check_database(&env.db, &many).await.unwrap();
    let with_many = window.finish().len();

    assert_eq!(with_few, with_many, "1 module {with_few}, 22 {with_many}");
}
