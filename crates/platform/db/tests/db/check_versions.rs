//! `check_versions` against a real server, through `TestDb::db()` (the `harness_app` session)
//! (plan T12). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::{AssertSqlSafe, raw_sql};
use wrapt_db::migrate::{
    MigrationOrder, MigrationPlan, MigratorSpec, VersionCheckError, VersionProblem, check_versions,
};
use wrapt_db::{Db, Schema};
use wrapt_testkit::TestDb;

const A: &str = "fx_dbtest_a";
const B: &str = "fx_dbtest_b";
const CRATE_A: &str = "wrapt-fixture-dbtest-a";
const CRATE_B: &str = "wrapt-fixture-dbtest-b";

const A1: &str =
    "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_a.one (id int PRIMARY KEY);\n-- check";
const A2: &str =
    "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_a.two (id int PRIMARY KEY);\n-- check";
const A3: &str =
    "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_a.three (id int PRIMARY KEY);\n-- check";
const B1: &str =
    "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_b.one (id int PRIMARY KEY);\n-- check";

fn plan(a: &[(i64, &str)], b: &[(i64, &str)]) -> MigrationPlan {
    let order = MigrationOrder::from_toml(&format!(
        "[[migrator]]\nschema = \"{A}\"\ncrate = \"{CRATE_A}\"\npath = \"p/a\"\n\
         [[migrator]]\nschema = \"{B}\"\ncrate = \"{CRATE_B}\"\npath = \"p/b\"\n"
    ))
    .unwrap();
    MigrationPlan::new(
        &order,
        [
            MigratorSpec::from_migrations(Schema::new(A), CRATE_A, a),
            MigratorSpec::from_migrations(Schema::new(B), CRATE_B, b),
        ],
    )
    .unwrap()
}

fn full() -> MigrationPlan {
    plan(&[(1, A1), (2, A2)], &[(1, B1)])
}

fn problems(err: VersionCheckError) -> Vec<VersionProblem> {
    match err {
        VersionCheckError::NotReady { problems } => problems,
        other @ VersionCheckError::Database(_) => panic!("{other:?}"),
    }
}

async fn admin(test: &TestDb, sql: &str) {
    raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn passes_on_a_migrated_database() {
    let test = TestDb::with_plan(&full()).await.unwrap();
    check_versions(test.db(), &full()).await.unwrap();
}

#[tokio::test]
async fn a_database_that_was_never_migrated_is_not_migrated_for_every_crate() {
    // Roles exist (the template bootstrap created them) but the history tables do not.
    let test = TestDb::with_plan(&plan(&[], &[])).await.unwrap();
    admin(
        &test,
        "DROP TABLE fx_dbtest_a._sqlx_migrations; DROP TABLE fx_dbtest_b._sqlx_migrations",
    )
    .await;
    let err = check_versions(test.db(), &full()).await.unwrap_err();
    let message = err.to_string();
    let found = problems(err);
    assert_eq!(found.len(), 2, "both crates, together");
    assert!(
        matches!(&found[0], VersionProblem::NotMigrated { schema, crate_name }
        if schema == A && crate_name == CRATE_A)
    );
    assert!(
        matches!(&found[1], VersionProblem::NotMigrated { schema, crate_name }
        if schema == B && crate_name == CRATE_B)
    );
    assert!(
        message.contains(CRATE_A) && message.contains(CRATE_B),
        "{message}"
    );
    assert!(message.contains("cargo xtask db migrate"), "{message}");
    assert!(message.contains("wrapt-server migrate"), "{message}");
}

#[tokio::test]
async fn a_missing_role_counts_as_not_migrated() {
    // A bare database: no roles, no schemas. A pool as the superuser (the `harness_app` session
    // of `TestDb::db()` cannot even start without the role).
    let test = TestDb::empty().await.unwrap();
    let db = Db::from_pool(
        Db::pool_options(1, Duration::from_secs(5)).connect_lazy_with(test.connect_options()),
        Duration::from_secs(5),
    );
    let found = problems(check_versions(&db, &full()).await.unwrap_err());
    assert_eq!(found.len(), 2);
    assert!(
        found
            .iter()
            .all(|p| matches!(p, VersionProblem::NotMigrated { .. }))
    );
}

#[tokio::test]
async fn only_the_first_of_two_migrations_applied_is_behind_and_names_the_missing_version() {
    let test = TestDb::with_plan(&plan(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap();
    let found = problems(check_versions(test.db(), &full()).await.unwrap_err());
    assert_eq!(
        found,
        vec![VersionProblem::Behind {
            schema: A.to_owned(),
            crate_name: CRATE_A.to_owned(),
            missing: vec![2],
        }]
    );
    let message = VersionCheckError::NotReady { problems: found }.to_string();
    assert!(
        message.contains(CRATE_A) && message.contains('2'),
        "{message}"
    );
}

#[tokio::test]
async fn a_version_the_binary_does_not_know_is_fine() {
    // The database is ahead: a newer binary applied migration 3 of crate A.
    let test = TestDb::with_plan(&plan(&[(1, A1), (2, A2), (3, A3)], &[(1, B1)]))
        .await
        .unwrap();
    check_versions(test.db(), &full()).await.unwrap();
}

#[tokio::test]
async fn an_older_version_merged_after_a_newer_one_was_applied_is_behind() {
    // Applied 1 and 3; the binary embeds 1, 2 and 3: version 2 is not applied.
    let test = TestDb::with_plan(&plan(&[(1, A1), (3, A3)], &[(1, B1)]))
        .await
        .unwrap();
    let binary = plan(&[(1, A1), (2, A2), (3, A3)], &[(1, B1)]);
    let found = problems(check_versions(test.db(), &binary).await.unwrap_err());
    assert_eq!(
        found,
        vec![VersionProblem::Behind {
            schema: A.to_owned(),
            crate_name: CRATE_A.to_owned(),
            missing: vec![2],
        }]
    );
}

#[tokio::test]
async fn an_altered_checksum_is_a_mismatch() {
    let test = TestDb::with_plan(&full()).await.unwrap();
    admin(
        &test,
        "UPDATE fx_dbtest_a._sqlx_migrations SET checksum = '\\x00' WHERE version = 1",
    )
    .await;
    let found = problems(check_versions(test.db(), &full()).await.unwrap_err());
    assert_eq!(
        found,
        vec![VersionProblem::ChecksumMismatch {
            schema: A.to_owned(),
            crate_name: CRATE_A.to_owned(),
            version: 1,
        }]
    );
}

#[tokio::test]
async fn a_row_that_did_not_succeed_is_dirty() {
    let test = TestDb::with_plan(&full()).await.unwrap();
    admin(
        &test,
        "UPDATE fx_dbtest_b._sqlx_migrations SET success = false WHERE version = 1",
    )
    .await;
    let found = problems(check_versions(test.db(), &full()).await.unwrap_err());
    assert_eq!(
        found,
        vec![VersionProblem::Dirty {
            schema: B.to_owned(),
            crate_name: CRATE_B.to_owned(),
            version: 1,
        }]
    );
}

#[tokio::test]
async fn problems_of_two_crates_are_reported_together() {
    let test = TestDb::with_plan(&full()).await.unwrap();
    admin(
        &test,
        "UPDATE fx_dbtest_a._sqlx_migrations SET checksum = '\\x00' WHERE version = 2",
    )
    .await;
    admin(
        &test,
        "UPDATE fx_dbtest_b._sqlx_migrations SET success = false WHERE version = 1",
    )
    .await;
    let err = check_versions(test.db(), &full()).await.unwrap_err();
    let message = err.to_string();
    let found = problems(err);
    assert_eq!(found.len(), 2);
    assert!(matches!(
        found[0],
        VersionProblem::ChecksumMismatch { version: 2, .. }
    ));
    assert!(matches!(found[1], VersionProblem::Dirty { version: 1, .. }));
    assert!(
        message.contains(CRATE_A) && message.contains(CRATE_B),
        "{message}"
    );
}

#[tokio::test]
async fn an_unreachable_database_is_a_database_error_not_a_problem_list() {
    let test = TestDb::with_plan(&full()).await.unwrap();
    let db = Db::from_pool(
        Db::pool_options(1, Duration::from_millis(300)).connect_lazy_with(
            sqlx::postgres::PgConnectOptions::new()
                .host("127.0.0.1")
                .port(1),
        ),
        Duration::from_secs(5),
    );
    let err = check_versions(&db, &full()).await.unwrap_err();
    assert!(matches!(err, VersionCheckError::Database(_)), "{err:?}");
    drop(test);
}

#[tokio::test]
async fn a_schema_role_not_granted_to_wrapt_app_is_reported_with_the_other_problems() {
    // Roles are cluster-wide: a schema and role unique to this run, dropped at the end.
    let tag = &uuid::Uuid::now_v7().simple().to_string()[20..];
    let (schema_a, schema_b) = (format!("fx_dbrg_{tag}_a"), format!("fx_dbrg_{tag}_b"));
    let order = MigrationOrder::from_toml(&format!(
        "[[migrator]]\nschema = \"{schema_a}\"\ncrate = \"{CRATE_A}\"\npath = \"p/a\"\n\
         [[migrator]]\nschema = \"{schema_b}\"\ncrate = \"{CRATE_B}\"\npath = \"p/b\"\n"
    ))
    .unwrap();
    let sql_a =
        format!("SET lock_timeout = '5s';\nCREATE TABLE {schema_a}.t (id int PRIMARY KEY);");
    let sql_b =
        format!("SET lock_timeout = '5s';\nCREATE TABLE {schema_b}.t (id int PRIMARY KEY);");
    let plan = MigrationPlan::new(
        &order,
        [
            MigratorSpec::from_migrations(
                Schema::parse(&schema_a).unwrap(),
                CRATE_A,
                &[(1, &sql_a)],
            ),
            MigratorSpec::from_migrations(
                Schema::parse(&schema_b).unwrap(),
                CRATE_B,
                &[(1, &sql_b)],
            ),
        ],
    )
    .unwrap();

    let test = TestDb::empty().await.unwrap();
    let mut conn = test.connect_admin().await.unwrap();
    wrapt_db::migrate::run_all(&mut conn, &plan).await.unwrap();
    drop(conn);
    check_versions(test.db(), &plan).await.unwrap();

    // The role exists but is not granted to harness_app; crate B is also behind its history.
    admin(
        &test,
        &format!("REVOKE \"harness_{schema_a}\" FROM harness_app"),
    )
    .await;
    admin(
        &test,
        &format!("UPDATE \"{schema_b}\"._sqlx_migrations SET success = false WHERE version = 1"),
    )
    .await;
    let err = check_versions(test.db(), &plan).await.unwrap_err();
    let message = err.to_string();
    let found = problems(err);
    assert_eq!(
        found,
        vec![
            VersionProblem::RoleNotGranted {
                schema: schema_a.clone(),
                crate_name: CRATE_A.to_owned(),
            },
            VersionProblem::Dirty {
                schema: schema_b.clone(),
                crate_name: CRATE_B.to_owned(),
                version: 1,
            },
        ]
    );
    assert!(
        message.contains("as harness_migrator to grant the role to harness_app"),
        "{message}"
    );

    let mut server = test.connect_server().await.unwrap();
    drop(test);
    for s in [schema_a, schema_b] {
        admin_on(&mut server, &format!("DROP ROLE \"harness_{s}\"")).await;
    }
}

async fn admin_on(conn: &mut sqlx::PgConnection, sql: &str) {
    raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(conn)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_schema_whose_usage_was_never_granted_says_to_run_the_migrate_step() {
    // The migrate step got as far as creating the schema and the role but not the USAGE grant.
    // The template database is cloned per test, so the revoke stays in this test's database.
    let test = TestDb::with_plan(&full()).await.unwrap();
    admin(
        &test,
        "REVOKE USAGE ON SCHEMA fx_dbtest_a FROM harness_fx_dbtest_a",
    )
    .await;
    let err = check_versions(test.db(), &full()).await.unwrap_err();
    let message = err.to_string();
    let found = problems(err);
    assert_eq!(
        found,
        vec![VersionProblem::SchemaNotGranted {
            schema: A.to_owned(),
            crate_name: CRATE_A.to_owned(),
        }]
    );
    assert!(message.contains("cargo xtask db migrate"), "{message}");
    assert!(message.contains("USAGE"), "{message}");
}

#[tokio::test]
async fn a_revoked_select_on_the_history_table_names_the_table_and_the_grant() {
    // The schema `USAGE` is there (`to_regclass` works) but the role lost `SELECT` on its history
    // table; re-running the migrate step would not restore a revoked table privilege.
    let test = TestDb::with_plan(&full()).await.unwrap();
    admin(
        &test,
        "REVOKE SELECT ON fx_dbtest_a._sqlx_migrations FROM harness_fx_dbtest_a",
    )
    .await;
    let err = check_versions(test.db(), &full()).await.unwrap_err();
    let message = err.to_string();
    let found = problems(err);
    assert_eq!(
        found,
        vec![VersionProblem::HistoryNotReadable {
            schema: A.to_owned(),
            crate_name: CRATE_A.to_owned(),
        }]
    );
    assert!(
        message.contains("GRANT SELECT ON fx_dbtest_a._sqlx_migrations TO harness_fx_dbtest_a"),
        "{message}"
    );
    assert!(message.contains("harness_migrator"), "{message}");
}
