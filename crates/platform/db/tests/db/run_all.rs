//! `run_all` against a real server: roles, schemas, history tables, locking, connection state and
//! non-superuser bootstrap (plan T7). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures_util::FutureExt;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row, query, query_scalar, raw_sql};
use wrapt_db::Schema;
use wrapt_db::migrate::{
    MigrateError, MigrationOrder, MigrationPlan, MigrationReport, MigratorSpec, RunOptions,
    prepare_roles, run_all, run_all_with,
};
use wrapt_testkit::TestDb;

const A: &str = "fx_dbtest_a";
const B: &str = "fx_dbtest_b";
const CRATE_A: &str = "wrapt-fixture-dbtest-a";
const CRATE_B: &str = "wrapt-fixture-dbtest-b";

const A1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_dbtest_a.item (id int PRIMARY KEY, label text NOT NULL);\n\
    CREATE SEQUENCE fx_dbtest_a.item_seq;";
const A2: &str = "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_a.extra (id int PRIMARY KEY);";
const A3_NO_TX: &str =
    "-- no-transaction\nCREATE INDEX CONCURRENTLY item_label_idx ON fx_dbtest_a.item (label)";
const B1: &str = "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_b.thing (id int PRIMARY KEY);";

fn order_of(pairs: &[(&str, &str)]) -> MigrationOrder {
    let mut text = String::new();
    for (schema, krate) in pairs {
        text.push_str(&format!(
            "[[migrator]]\nschema = \"{schema}\"\ncrate = \"{krate}\"\npath = \"crates/fixtures/{krate}\"\n"
        ));
    }
    MigrationOrder::from_toml(&text).unwrap()
}

fn spec(schema: &str, krate: &str, migrations: &[(i64, &str)]) -> MigratorSpec {
    MigratorSpec::from_migrations(Schema::parse(schema).unwrap(), krate, migrations)
}

fn plan_ab(a: &[(i64, &str)], b: &[(i64, &str)]) -> MigrationPlan {
    MigrationPlan::new(
        &order_of(&[(A, CRATE_A), (B, CRATE_B)]),
        [spec(B, CRATE_B, b), spec(A, CRATE_A, a)], // deliberately not in declared order
    )
    .unwrap()
}

fn applied<'r>(report: &'r MigrationReport, schema: &str) -> &'r [i64] {
    &report
        .migrators
        .iter()
        .find(|m| m.schema == schema)
        .unwrap()
        .applied
}

async fn exec(conn: &mut PgConnection, sql: &str) {
    raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(&mut *conn)
        .await
        .unwrap();
}

async fn db_error_code(conn: &mut PgConnection, sql: &str) -> String {
    let err = raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(&mut *conn)
        .await
        .unwrap_err();
    err.as_database_error().unwrap().code().unwrap().to_string()
}

async fn scalar_bool(conn: &mut PgConnection, sql: &str) -> bool {
    query_scalar(AssertSqlSafe(sql.to_owned()))
        .fetch_one(&mut *conn)
        .await
        .unwrap()
}

/// `(current_user = session_user, lock_timeout, statement_timeout, advisory locks held)`.
async fn state(conn: &mut PgConnection) -> (bool, String, String, i64) {
    let row = query(
        "SELECT current_user = session_user, current_setting('lock_timeout'), \
         current_setting('statement_timeout'), \
         (SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid())",
    )
    .fetch_one(conn)
    .await
    .unwrap();
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

#[tokio::test]
async fn bootstraps_roles_schemas_and_history_tables_in_declared_order() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let report = run_all(&mut conn, &plan_ab(&[(1, A1), (2, A2)], &[(1, B1)]))
        .await
        .unwrap();

    // Report order is the declared order, whatever order the specs were given in.
    let schemas: Vec<_> = report.migrators.iter().map(|m| m.schema.as_str()).collect();
    assert_eq!(schemas, [A, B]);
    assert_eq!(applied(&report, A), [1, 2]);
    assert_eq!(applied(&report, B), [1]);
    assert_eq!(report.migrators[0].crate_name, CRATE_A);

    // Schemas are owned by harness_migrator.
    for schema in [A, B] {
        let owner: String = query_scalar(
            "SELECT pg_get_userbyid(nspowner)::text FROM pg_namespace WHERE nspname = $1",
        )
        .bind(schema)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(owner, "harness_migrator");
    }
    // The three kinds of role.
    let rows = query("SELECT rolname::text, rolcanlogin, rolcreaterole, rolsuper FROM pg_roles WHERE rolname IN ('harness_migrator', 'harness_app', 'harness_fx_dbtest_a', 'harness_fx_dbtest_b') ORDER BY rolname")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    let roles: Vec<(String, bool, bool, bool)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    assert_eq!(
        roles,
        [
            ("harness_app".to_owned(), false, false, false),
            ("harness_fx_dbtest_a".to_owned(), false, false, false),
            ("harness_fx_dbtest_b".to_owned(), false, false, false),
            ("harness_migrator".to_owned(), false, true, false),
        ]
    );
    // History tables: one per schema, none in public.
    assert!(
        scalar_bool(
            &mut conn,
            "SELECT to_regclass('fx_dbtest_a._sqlx_migrations') IS NOT NULL"
        )
        .await
    );
    assert!(
        scalar_bool(
            &mut conn,
            "SELECT to_regclass('fx_dbtest_b._sqlx_migrations') IS NOT NULL"
        )
        .await
    );
    assert!(
        scalar_bool(
            &mut conn,
            "SELECT to_regclass('public._sqlx_migrations') IS NULL"
        )
        .await
    );
    let n: i64 = query_scalar("SELECT count(*) FROM fx_dbtest_a._sqlx_migrations WHERE success")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn ownership_and_privileges_follow_the_role_model() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    run_all(&mut conn, &plan_ab(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap();

    // Objects created by migrations are owned by harness_migrator.
    let owners: Vec<String> = query_scalar(
        "SELECT tableowner::text FROM pg_tables WHERE schemaname IN ('fx_dbtest_a', 'fx_dbtest_b')",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(owners.len(), 4); // item, thing and the two history tables
    assert!(owners.iter().all(|o| o == "harness_migrator"), "{owners:?}");
    let seq_owner: String = query_scalar(
        "SELECT sequenceowner::text FROM pg_sequences WHERE schemaname = 'fx_dbtest_a'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(seq_owner, "harness_migrator");

    // The schema role can DML its own tables, only SELECT its history table, and cannot touch the
    // other schema.
    let mut c = db.connect_admin().await.unwrap();
    exec(&mut c, "SET ROLE harness_fx_dbtest_a").await;
    exec(
        &mut c,
        "INSERT INTO fx_dbtest_a.item (id, label) VALUES (1, 'one')",
    )
    .await;
    exec(&mut c, "UPDATE fx_dbtest_a.item SET label = 'uno'").await;
    exec(&mut c, "SELECT nextval('fx_dbtest_a.item_seq')").await;
    exec(&mut c, "DELETE FROM fx_dbtest_a.item").await;
    exec(&mut c, "SELECT * FROM fx_dbtest_a._sqlx_migrations").await;
    for write in [
        "INSERT INTO fx_dbtest_a._sqlx_migrations (version, description, success, checksum, execution_time) VALUES (9, 'x', true, '\\x00', 0)",
        "UPDATE fx_dbtest_a._sqlx_migrations SET success = false",
        "DELETE FROM fx_dbtest_a._sqlx_migrations",
        "TRUNCATE fx_dbtest_a._sqlx_migrations",
    ] {
        assert_eq!(db_error_code(&mut c, write).await, "42501", "{write}");
    }
    assert_eq!(
        db_error_code(&mut c, "SELECT * FROM fx_dbtest_b.thing").await,
        "42501"
    );
    assert_eq!(
        db_error_code(&mut c, "CREATE TABLE fx_dbtest_a.nope (id int)").await,
        "42501"
    );

    // harness_app has no privileges of its own, reaches each schema role through SET ROLE only,
    // and cannot become harness_migrator.
    let mut app = db.db().pool().acquire().await.unwrap();
    let session_user: String = query_scalar("SELECT session_user::text")
        .fetch_one(&mut *app)
        .await
        .unwrap();
    assert_eq!(session_user, "harness_app");
    assert_eq!(
        db_error_code(&mut app, "SELECT * FROM fx_dbtest_a.item").await,
        "42501"
    );
    assert_eq!(
        db_error_code(&mut app, "SET ROLE harness_migrator").await,
        "42501"
    );
    exec(&mut app, "SET ROLE harness_fx_dbtest_a").await;
    exec(&mut app, "SELECT * FROM fx_dbtest_a.item").await;
    exec(&mut app, "RESET ROLE").await;
    exec(&mut app, "SET ROLE harness_fx_dbtest_b").await;
    exec(&mut app, "SELECT * FROM fx_dbtest_b.thing").await;
    drop(app);

    let members = query("SELECT m.inherit_option, m.set_option FROM pg_auth_members m \
        JOIN pg_roles r ON r.oid = m.roleid JOIN pg_roles a ON a.oid = m.member \
        WHERE a.rolname = 'harness_app' AND r.rolname IN ('harness_fx_dbtest_a', 'harness_fx_dbtest_b')")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(members.len(), 2);
    for m in members {
        assert!(!m.get::<bool, _>(0), "inherit must be false");
        assert!(m.get::<bool, _>(1), "set must be true");
    }
    assert!(
        !scalar_bool(
            &mut conn,
            "SELECT pg_has_role('harness_app', 'harness_migrator', 'MEMBER')"
        )
        .await
    );
}

#[tokio::test]
async fn a_second_run_applies_nothing_and_a_new_migration_is_applied_alone() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let first = run_all(&mut conn, &plan_ab(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap();
    assert_eq!(applied(&first, A), [1]);

    let mut conn2 = db.connect_admin().await.unwrap();
    let second = run_all(&mut conn2, &plan_ab(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap();
    assert!(
        second.migrators.iter().all(|m| m.applied.is_empty()),
        "{second:?}"
    );

    let third = run_all(&mut conn2, &plan_ab(&[(1, A1), (2, A2)], &[(1, B1)]))
        .await
        .unwrap();
    assert_eq!(applied(&third, A), [2]);
    assert!(applied(&third, B).is_empty());
}

#[tokio::test]
async fn a_no_transaction_migration_runs_through_run_all() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let report = run_all(&mut conn, &plan_ab(&[(1, A1), (2, A3_NO_TX)], &[(1, B1)]))
        .await
        .unwrap();
    assert_eq!(applied(&report, A), [1, 2]);
    assert!(scalar_bool(&mut conn, "SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE schemaname = 'fx_dbtest_a' AND indexname = 'item_label_idx')").await);
    let valid = scalar_bool(
        &mut conn,
        "SELECT indisvalid FROM pg_index WHERE indexrelid = 'fx_dbtest_a.item_label_idx'::regclass",
    )
    .await;
    assert!(valid);
}

#[tokio::test]
async fn two_concurrent_runs_on_one_database_apply_each_migration_once() {
    let db = TestDb::empty().await.unwrap();
    let plan = plan_ab(&[(1, A1), (2, A2), (3, A3_NO_TX)], &[(1, B1)]);
    let mut c1 = db.connect_admin().await.unwrap();
    let mut c2 = db.connect_admin().await.unwrap();
    let (r1, r2) = tokio::join!(run_all(&mut c1, &plan), run_all(&mut c2, &plan));
    let (r1, r2) = (r1.unwrap(), r2.unwrap());

    for (schema, all) in [(A, vec![1, 2, 3]), (B, vec![1])] {
        let mut both: Vec<i64> = applied(&r1, schema)
            .iter()
            .chain(applied(&r2, schema))
            .copied()
            .collect();
        both.sort_unstable();
        assert_eq!(both, all, "{schema}");
    }
    let n: i64 = query_scalar("SELECT count(*) FROM fx_dbtest_a._sqlx_migrations")
        .fetch_one(&mut c1)
        .await
        .unwrap();
    assert_eq!(n, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eight_concurrent_bootstraps_on_eight_empty_databases() {
    let control = TestDb::empty().await.unwrap();
    let run = uuid_tag();
    let mut dbs = Vec::new();
    let mut tasks = tokio::task::JoinSet::new();
    let mut roles = Vec::new();
    for i in 0..8 {
        let db = TestDb::empty().await.unwrap();
        let schema = format!("fx_dbrace_{run}_{i}");
        let krate = format!("wrapt-fixture-dbrace-{i}");
        roles.push(format!("harness_{schema}"));
        let order = order_of(&[(&schema, &krate)]);
        let sql =
            format!("SET lock_timeout = '5s';\nCREATE TABLE {schema}.t (id int PRIMARY KEY);");
        let plan = MigrationPlan::new(&order, [spec(&schema, &krate, &[(1, &sql)])]).unwrap();
        let mut conn = db.connect_admin().await.unwrap();
        dbs.push(db);
        tasks.spawn(async move { run_all(&mut conn, &plan).await.map(|r| r.migrators.len()) });
    }
    while let Some(joined) = tasks.join_next().await {
        assert_eq!(joined.unwrap().unwrap(), 1);
    }

    // Drop the databases first, then the roles: PostgreSQL refuses to drop a role that grants or
    // default privileges in a live database still name.
    drop(dbs);
    let mut server = control.connect_server().await.unwrap();
    for role in roles {
        exec(&mut server, &format!("DROP ROLE \"{role}\"")).await;
    }
}

fn uuid_tag() -> String {
    // The random tail of a UUIDv7: unique per run.
    uuid::Uuid::now_v7().simple().to_string()[20..].to_owned()
}

#[tokio::test]
async fn a_failing_first_migration_leaves_no_lock_and_a_secured_history_table() {
    let db = TestDb::empty().await.unwrap();
    let mut failed = db.connect_admin().await.unwrap();
    let before = state(&mut failed).await;
    let failing_b =
        "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_b.thing (id int);\nSELECT 1 / 0;";
    let err = run_all(
        &mut failed,
        &plan_ab(&[(1, A1), (2, A2)], &[(1, failing_b)]),
    )
    .await
    .unwrap_err();

    let text = err.to_string();
    assert!(
        text.contains(B) && text.contains(CRATE_B) && text.contains('1'),
        "{text}"
    );
    assert!(matches!(
        &err,
        MigrateError::Migration { schema, crate_name, version: Some(1), .. }
            if schema == B && crate_name == CRATE_B
    ));
    assert!(!text.contains("postgres://"));

    // The failed connection is left clean and stays open.
    assert_eq!(state(&mut failed).await, before);

    let mut other = db.connect_admin().await.unwrap();
    // The first spec's migrations are committed; the failed one is not recorded and its table is
    // rolled back.
    let n: i64 = query_scalar("SELECT count(*) FROM fx_dbtest_a._sqlx_migrations")
        .fetch_one(&mut other)
        .await
        .unwrap();
    assert_eq!(n, 2);
    let n: i64 = query_scalar("SELECT count(*) FROM fx_dbtest_b._sqlx_migrations")
        .fetch_one(&mut other)
        .await
        .unwrap();
    assert_eq!(n, 0);
    assert!(
        scalar_bool(
            &mut other,
            "SELECT to_regclass('fx_dbtest_b.thing') IS NULL"
        )
        .await
    );
    // The second spec's history table exists and its role can only read it.
    assert!(scalar_bool(&mut other, "SELECT has_table_privilege('harness_fx_dbtest_b', 'fx_dbtest_b._sqlx_migrations', 'SELECT')").await);
    for privilege in ["INSERT", "UPDATE", "DELETE", "TRUNCATE"] {
        let sql = format!(
            "SELECT has_table_privilege('harness_fx_dbtest_b', 'fx_dbtest_b._sqlx_migrations', '{privilege}')"
        );
        assert!(!scalar_bool(&mut other, &sql).await, "{privilege}");
    }

    // With the failed connection still open, a second run on another connection completes: no
    // advisory lock leaked.
    let fixed = plan_ab(&[(1, A1), (2, A2)], &[(1, B1)]);
    let report = tokio::time::timeout(Duration::from_secs(10), run_all(&mut other, &fixed))
        .await
        .expect("second run_all must not wait for a leaked lock")
        .unwrap();
    assert_eq!(applied(&report, B), [1]);
    assert_eq!(state(&mut other).await, before);
    drop(failed);
}

/// A schema of functions belongs to the migrator and gives nobody a right by itself.
#[tokio::test]
async fn a_function_schema_is_created_and_closed() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let order = MigrationOrder::from_toml(&format!(
        "[[migrator]]\nschema = \"{A}\"\ncrate = \"{CRATE_A}\"\npath = \"crates/fixtures/a\"\n\
         api = [\"fx_dbtest_a_api_v1\"]\n"
    ))
    .unwrap();
    let functions = "SET lock_timeout = '5s';\n\
        CREATE FUNCTION fx_dbtest_a_api_v1.items() RETURNS bigint LANGUAGE sql SECURITY DEFINER \
        SET search_path = pg_catalog, pg_temp AS 'SELECT count(*) FROM fx_dbtest_a.item';";
    let plan = MigrationPlan::new(&order, [spec(A, CRATE_A, &[(1, A1), (2, functions)])]).unwrap();
    for _ in 0..2 {
        run_all(&mut conn, &plan).await.unwrap();
    }
    let owner: String = query_scalar(
        "SELECT nspowner::regrole::text FROM pg_namespace WHERE nspname = 'fx_dbtest_a_api_v1'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(owner, "harness_migrator");
    exec(&mut conn, "SET ROLE harness_fx_dbtest_a").await;
    let call = "SELECT fx_dbtest_a_api_v1.items()";
    assert_eq!(db_error_code(&mut conn, call).await, "42501");
}

#[tokio::test]
async fn a_schema_owned_by_another_role_is_an_error() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    exec(&mut conn, "CREATE SCHEMA fx_dbtest_a").await; // owned by the superuser, not harness_migrator
    let before = state(&mut conn).await;
    let err = run_all(&mut conn, &plan_ab(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, MigrateError::ForeignSchema { schema, crate_name, .. }
        if schema == A && crate_name == CRATE_A),
        "{err}"
    );
    assert!(err.to_string().contains("harness_migrator"));
    assert_eq!(state(&mut conn).await, before, "clean after the failure");
}

#[tokio::test]
async fn the_connection_is_clean_after_success() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let before = state(&mut conn).await;
    assert!(before.0 && before.3 == 0);
    run_all(&mut conn, &plan_ab(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap();
    let after = state(&mut conn).await;
    assert_eq!(after, before);
    assert_eq!(after.1, "0");
    assert_eq!(after.2, "0");
    // run_all on an empty plan only bootstraps the two shared roles.
    let empty = MigrationPlan::new(&order_of(&[]), []).unwrap();
    run_all(&mut conn, &empty).await.unwrap();
    assert_eq!(state(&mut conn).await, before);
}

async fn role_oids(conn: &mut PgConnection, schema: &str) -> i64 {
    query_scalar(AssertSqlSafe(format!(
        "SELECT sum(oid::int8)::int8 FROM pg_roles WHERE rolname IN ('harness_migrator', 'harness_app', 'harness_{schema}')"
    )))
    .fetch_one(conn)
    .await
    .unwrap()
}

async fn make_migrator_may_create(db: &TestDb, conn: &mut PgConnection) {
    // Provisioning (GO1): harness_migrator has CREATEROLE (run_all gives it) and CREATE on the db.
    let empty = MigrationPlan::new(&order_of(&[]), []).unwrap();
    run_all(conn, &empty).await.unwrap();
    exec(
        conn,
        &format!(
            "GRANT CREATE ON DATABASE \"{}\" TO harness_migrator",
            db.name()
        ),
    )
    .await;
}

#[tokio::test]
async fn non_superuser_bootstrap_works_twice_with_create_on_the_database() {
    let db = TestDb::empty().await.unwrap();
    let mut admin = db.connect_admin().await.unwrap();
    make_migrator_may_create(&db, &mut admin).await;

    let run = uuid_tag();
    let (sa, sb) = (format!("fx_dbns_{run}_a"), format!("fx_dbns_{run}_b"));
    let order = order_of(&[(&sa, "wrapt-fixture-dbns-a"), (&sb, "wrapt-fixture-dbns-b")]);
    let ma = format!("SET lock_timeout = '5s';\nCREATE TABLE {sa}.t (id int PRIMARY KEY);");
    let mb = format!("SET lock_timeout = '5s';\nCREATE TABLE {sb}.t (id int PRIMARY KEY);");
    let plan = MigrationPlan::new(
        &order,
        [
            spec(&sa, "wrapt-fixture-dbns-a", &[(1, &ma)]),
            spec(&sb, "wrapt-fixture-dbns-b", &[(1, &mb)]),
        ],
    )
    .unwrap();

    let mut conn = db.connect_admin().await.unwrap();
    exec(&mut conn, "SET SESSION AUTHORIZATION harness_migrator").await;
    assert!(
        !scalar_bool(
            &mut conn,
            "SELECT rolsuper FROM pg_roles WHERE rolname = current_user"
        )
        .await
    );
    let first = run_all(&mut conn, &plan).await.unwrap();
    assert_eq!(applied(&first, &sa), [1]);

    let roles_before = role_oids(&mut conn, &sa).await;
    let second = run_all(&mut conn, &plan).await.unwrap();
    assert!(second.migrators.iter().all(|m| m.applied.is_empty()));
    assert_eq!(
        role_oids(&mut conn, &sa).await,
        roles_before,
        "existing roles untouched"
    );
    drop(conn);

    // Schema owner is harness_migrator even though the session user created them.
    let owner: String = query_scalar(AssertSqlSafe(format!(
        "SELECT pg_get_userbyid(nspowner)::text FROM pg_namespace WHERE nspname = '{sa}'"
    )))
    .fetch_one(&mut admin)
    .await
    .unwrap();
    assert_eq!(owner, "harness_migrator");

    // Roles are cluster-wide: drop the database first, then the roles this test made.
    let mut server = db.connect_server().await.unwrap();
    drop(admin);
    drop(db);
    for s in [sa, sb] {
        exec(&mut server, &format!("DROP ROLE \"harness_{s}\"")).await;
    }
}

#[tokio::test]
async fn non_superuser_bootstrap_without_create_names_the_missing_privilege() {
    let db = TestDb::empty().await.unwrap();
    let mut admin = db.connect_admin().await.unwrap();
    let empty = MigrationPlan::new(&order_of(&[]), []).unwrap();
    run_all(&mut admin, &empty).await.unwrap(); // roles exist; harness_migrator has no CREATE
    assert!(
        !scalar_bool(
            &mut admin,
            &format!(
                "SELECT has_database_privilege('harness_migrator', '{}', 'CREATE')",
                db.name()
            )
        )
        .await
    );

    let schema = format!("fx_dbnc_{}", uuid_tag());
    let krate = "wrapt-fixture-dbnc";
    let sql = format!("SET lock_timeout = '5s';\nCREATE TABLE {schema}.t (id int);");
    let plan = MigrationPlan::new(
        &order_of(&[(&schema, krate)]),
        [spec(&schema, krate, &[(1, &sql)])],
    )
    .unwrap();

    let mut conn = db.connect_admin().await.unwrap();
    exec(&mut conn, "SET SESSION AUTHORIZATION harness_migrator").await;
    let before = state(&mut conn).await;
    let err = run_all(&mut conn, &plan).await.unwrap_err();
    assert!(
        matches!(err, MigrateError::MissingPrivilege { .. }),
        "{err}"
    );
    let text = err.to_string();
    assert!(
        text.contains("CREATE on database") && text.contains(db.name()),
        "{text}"
    );
    assert_eq!(state(&mut conn).await, before);
    drop(conn);

    let mut server = db.connect_server().await.unwrap();
    drop(admin);
    drop(db);
    exec(
        &mut server,
        &format!("DROP ROLE IF EXISTS \"harness_{schema}\""),
    )
    .await;
}

#[tokio::test]
async fn wrapt_app_cannot_become_the_migrator_even_after_a_failed_run() {
    // Regression guard for the role model: SET ROLE harness_migrator is refused for harness_app.
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let _ = run_all(&mut conn, &plan_ab(&[(1, A1)], &[(1, "SELECT 1/0")]))
        .await
        .unwrap_err();
    let mut app = db.db().pool().acquire().await.unwrap();
    assert_eq!(
        db_error_code(&mut app, "SET ROLE harness_migrator").await,
        "42501"
    );
    let _ = Connection::ping(&mut *app).await;
}

#[tokio::test]
async fn timeouts_set_by_one_migration_do_not_leak_into_the_next() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let leaky = "SET lock_timeout = '1s'; SET statement_timeout = '60s';\n\
        CREATE TABLE fx_dbtest_a.leaky (id int PRIMARY KEY);";
    let seen = "-- no-transaction\nCREATE TABLE fx_dbtest_a.seen AS \
        SELECT current_setting('statement_timeout') AS v, current_setting('lock_timeout') AS l";
    let report = run_all(&mut conn, &plan_ab(&[(1, leaky), (2, seen)], &[(1, B1)]))
        .await
        .unwrap();
    assert_eq!(applied(&report, A), [1, 2]);
    let row = query("SELECT v, l FROM fx_dbtest_a.seen")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), "0");
    assert_eq!(row.get::<String, _>(1), "5s");
}

#[tokio::test]
async fn an_invalid_index_after_a_no_transaction_migration_fails_the_run() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let dup = "CREATE TABLE fx_dbtest_a.dup (n int NOT NULL);\n\
        INSERT INTO fx_dbtest_a.dup VALUES (1), (1);";
    let uniq = "-- no-transaction\n\
        CREATE UNIQUE INDEX CONCURRENTLY dup_n_idx ON fx_dbtest_a.dup (n)";
    let plan = plan_ab(&[(1, dup), (2, uniq)], &[(1, B1)]);

    let err = run_all(&mut conn, &plan).await.unwrap_err();
    let text = err.to_string();
    assert!(
        matches!(&err, MigrateError::InvalidIndex { version: 2, index, .. } if index == "dup_n_idx"),
        "{err:?}"
    );
    assert!(
        text.contains(A) && text.contains(CRATE_A) && text.contains("2"),
        "{text}"
    );
    assert!(
        scalar_bool(
            &mut conn,
            "SELECT EXISTS (SELECT 1 FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
             WHERE c.relname = 'dup_n_idx' AND NOT i.indisvalid)"
        )
        .await
    );

    // sqlx records nothing for a failed migration: there is no history row to clean up.
    assert!(
        !scalar_bool(
            &mut conn,
            "SELECT EXISTS (SELECT 1 FROM fx_dbtest_a._sqlx_migrations WHERE version = 2)"
        )
        .await
    );
    // The operator's fix: drop the index, remove the duplicate, re-run.
    exec(&mut conn, "DROP INDEX fx_dbtest_a.dup_n_idx").await;
    exec(
        &mut conn,
        "DELETE FROM fx_dbtest_a.dup WHERE ctid = (SELECT max(ctid) FROM fx_dbtest_a.dup)",
    )
    .await;
    let report = run_all(&mut conn, &plan).await.unwrap();
    assert_eq!(applied(&report, A), [2]);
}

#[tokio::test]
async fn the_advisory_lock_wait_is_bounded_and_names_the_holder() {
    let db = TestDb::empty().await.unwrap();
    let mut holder = db.connect_admin().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let plan = plan_ab(&[(1, A1)], &[(1, B1)]);

    let holder_pid: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut holder)
        .await
        .unwrap();
    exec(
        &mut holder,
        "SELECT pg_advisory_lock(1212240467, 1296648018)",
    )
    .await;

    let opts = RunOptions {
        lock_wait: Duration::from_secs(1),
    };
    let err = run_all_with(&mut conn, &plan, opts).await.unwrap_err();
    match &err {
        MigrateError::LockTimeout {
            waited,
            holder_pids,
        } => {
            assert!(*waited >= Duration::from_secs(1));
            assert_eq!(holder_pids, &[holder_pid]);
        }
        other => panic!("expected LockTimeout, got {other:?}"),
    }
    assert!(err.to_string().contains(&holder_pid.to_string()));

    exec(&mut holder, "SELECT pg_advisory_unlock_all()").await;
    run_all(&mut conn, &plan).await.unwrap();
}

// Applied history is validated on every run, whether or not anything is pending (a binary that
// runs the migrate step must know every applied version, as sqlx's own `Migrator::run` demands).

fn migration_error(err: MigrateError, schema: &str, krate: &str) -> (Option<i64>, String) {
    match err {
        MigrateError::Migration {
            schema: s,
            crate_name,
            version,
            source,
        } => {
            assert_eq!((s.as_str(), crate_name.as_str()), (schema, krate));
            (version, format!("{source:?}"))
        }
        other => panic!("expected MigrateError::Migration, got {other:?}"),
    }
}

#[tokio::test]
async fn a_changed_checksum_fails_the_run_even_with_nothing_pending() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let plan = plan_ab(&[(1, A1), (2, A2)], &[(1, B1)]);
    run_all(&mut conn, &plan).await.unwrap();
    exec(
        &mut conn,
        "UPDATE fx_dbtest_a._sqlx_migrations SET checksum = '\\x00' WHERE version = 1",
    )
    .await;
    let err = run_all(&mut conn, &plan).await.unwrap_err();
    let (version, source) = migration_error(err, A, CRATE_A);
    assert_eq!(version, Some(1));
    assert!(source.contains("VersionMismatch(1)"), "{source}");
}

#[tokio::test]
async fn a_row_that_did_not_succeed_fails_the_run_even_with_nothing_pending() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let plan = plan_ab(&[(1, A1)], &[(1, B1)]);
    run_all(&mut conn, &plan).await.unwrap();
    exec(
        &mut conn,
        "UPDATE fx_dbtest_b._sqlx_migrations SET success = false WHERE version = 1",
    )
    .await;
    let err = run_all(&mut conn, &plan).await.unwrap_err();
    let (version, source) = migration_error(err, B, CRATE_B);
    assert_eq!(version, Some(1));
    assert!(source.contains("Dirty(1)"), "{source}");
}

#[tokio::test]
async fn an_applied_version_the_plan_does_not_know_fails_the_run_even_with_nothing_pending() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    run_all(&mut conn, &plan_ab(&[(1, A1), (2, A2)], &[(1, B1)]))
        .await
        .unwrap();
    // An older binary: it embeds only migration 1 of crate A, nothing is pending.
    let err = run_all(&mut conn, &plan_ab(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap_err();
    let (version, source) = migration_error(err, A, CRATE_A);
    assert_eq!(version, Some(2));
    assert!(source.contains("VersionMissing(2)"), "{source}");
}

#[tokio::test]
async fn the_five_second_lock_timeout_is_in_force_before_the_bootstrap_and_history_steps() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let plan = plan_ab(&[(1, A1)], &[(1, B1)]);
    run_all(&mut conn, &plan).await.unwrap();

    // Another session holds ACCESS EXCLUSIVE on a history table, so the history steps of the next
    // run (which run before any migration, hence before the per-migration baseline) must wait for
    // it. With the session's default `lock_timeout = 0` they would wait forever.
    let mut holder = db.connect_admin().await.unwrap();
    exec(&mut holder, "BEGIN").await;
    exec(
        &mut holder,
        "LOCK TABLE fx_dbtest_a._sqlx_migrations IN ACCESS EXCLUSIVE MODE",
    )
    .await;
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(30), run_all(&mut conn, &plan))
        .await
        .expect("the run must give up after the lock timeout instead of waiting forever");
    let err = result.unwrap_err();
    assert!(
        started.elapsed() >= Duration::from_secs(4) && started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    match &err {
        MigrateError::History { source, .. } => assert_eq!(
            source
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some("55P03"),
            "{source}"
        ),
        other => panic!("expected a History lock timeout, got {other:?}"),
    }
    exec(&mut holder, "ROLLBACK").await;
    // The failed run left the connection clean, and the run works once the lock is gone.
    assert_eq!(state(&mut conn).await.1, "0");
    run_all(&mut conn, &plan).await.unwrap();
}

#[tokio::test]
async fn an_invalid_index_that_was_already_there_stops_a_no_transaction_migration_before_it_runs() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let dup = "CREATE TABLE fx_dbtest_a.dup (n int NOT NULL);\n\
        INSERT INTO fx_dbtest_a.dup VALUES (1), (1);";
    run_all(&mut conn, &plan_ab(&[(1, dup)], &[(1, B1)]))
        .await
        .unwrap();
    // A failed unique CREATE INDEX CONCURRENTLY, outside any migration, leaves an invalid index.
    let err = raw_sql("CREATE UNIQUE INDEX CONCURRENTLY dup_n_idx ON fx_dbtest_a.dup (n)")
        .execute(&mut conn)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("23505")
    );

    // A pending, unrelated no-transaction migration succeeds on its own; it must not be blamed.
    let unrelated = "-- no-transaction\nCREATE TABLE fx_dbtest_a.unrelated (id int PRIMARY KEY)";
    let plan = plan_ab(&[(1, dup), (2, unrelated)], &[(1, B1)]);
    let err = run_all(&mut conn, &plan).await.unwrap_err();
    assert!(
        matches!(&err, MigrateError::InvalidIndexBeforeMigration { schema, crate_name, index }
            if schema == A && crate_name == CRATE_A && index == "dup_n_idx"),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(
        text.contains("dup_n_idx") && text.contains("drop it before migrating"),
        "{text}"
    );
    assert!(!text.contains("re-run applies"), "{text}");
    // Nothing was applied.
    assert!(
        !scalar_bool(
            &mut conn,
            "SELECT EXISTS (SELECT 1 FROM fx_dbtest_a._sqlx_migrations WHERE version = 2)"
        )
        .await
    );
    assert!(
        scalar_bool(
            &mut conn,
            "SELECT to_regclass('fx_dbtest_a.unrelated') IS NULL"
        )
        .await
    );

    exec(&mut conn, "DROP INDEX fx_dbtest_a.dup_n_idx").await;
    let report = run_all(&mut conn, &plan).await.unwrap();
    assert_eq!(applied(&report, A), [2]);
}

#[tokio::test]
async fn every_history_is_validated_before_anything_is_applied() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    // B is applied; A has nothing yet.
    run_all(&mut conn, &plan_ab(&[], &[(1, B1)])).await.unwrap();
    exec(
        &mut conn,
        "UPDATE fx_dbtest_b._sqlx_migrations SET checksum = '\\x00' WHERE version = 1",
    )
    .await;

    // A (first in plan order) has a pending migration; B's history is broken.
    let err = run_all(&mut conn, &plan_ab(&[(1, A1)], &[(1, B1)]))
        .await
        .unwrap_err();
    let (version, source) = migration_error(err, B, CRATE_B);
    assert_eq!(version, Some(1));
    assert!(source.contains("VersionMismatch(1)"), "{source}");

    let rows: i64 = query_scalar("SELECT count(*) FROM fx_dbtest_a._sqlx_migrations")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(rows, 0, "A's migration was applied before B was validated");
    assert!(
        !scalar_bool(
            &mut conn,
            "SELECT to_regclass('fx_dbtest_a.item') IS NOT NULL"
        )
        .await,
        "A's table exists"
    );
}

#[tokio::test]
async fn a_createrole_role_that_cannot_switch_to_the_migrator_is_told_so_before_anything_is_created()
 {
    let db = TestDb::empty().await.unwrap();
    let mut admin = db.connect_admin().await.unwrap();
    // harness_migrator exists; the connected role below is not a member of it.
    run_all(&mut admin, &MigrationPlan::new(&order_of(&[]), []).unwrap())
        .await
        .unwrap();

    let run = uuid_tag();
    let who = format!("fx_dbcr_{run}");
    let schema = format!("fx_dbcrs_{run}");
    let krate = "wrapt-fixture-dbcr";
    exec(&mut admin, &format!("CREATE ROLE \"{who}\" CREATEROLE")).await;
    // Roles are cluster-wide, so the role goes even when an assertion below fails: the body runs
    // under `catch_unwind`, the cleanup follows, then the panic continues. Armed only now, since
    // `DROP OWNED BY` fails for a role that was never created.
    let outcome = AssertUnwindSafe(async {
        exec(
            &mut admin,
            &format!("GRANT CREATE ON DATABASE \"{}\" TO \"{who}\"", db.name()),
        )
        .await;
        let sql = format!("SET lock_timeout = '5s';\nCREATE TABLE {schema}.t (id int);");
        let plan = MigrationPlan::new(
            &order_of(&[(&schema, krate)]),
            [spec(&schema, krate, &[(1, &sql)])],
        )
        .unwrap();

        let mut conn = db.connect_admin().await.unwrap();
        exec(&mut conn, &format!("SET SESSION AUTHORIZATION \"{who}\"")).await;
        let err = run_all(&mut conn, &plan).await.unwrap_err();
        let text = err.to_string();
        match &err {
            MigrateError::MissingPrivilege {
                privilege,
                role,
                remedy,
            } => {
                assert_eq!(privilege, "SET ROLE harness_migrator");
                assert_eq!(role, &who);
                assert_eq!(
                    remedy,
                    &format!("GRANT harness_migrator TO \"{who}\" WITH SET TRUE")
                );
            }
            other => panic!("expected MissingPrivilege, got {other}"),
        }
        assert!(text.contains("SET ROLE harness_migrator"), "{text}");
        assert!(
            text.contains(&format!(
                "GRANT harness_migrator TO \"{who}\" WITH SET TRUE"
            )),
            "{text}"
        );
        assert!(!text.contains("ADR-0003"), "{text}");
        drop(conn);
        assert!(
            !scalar_bool(
                &mut admin,
                &format!("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = '{schema}')")
            )
            .await,
            "a schema was created before the check"
        );
        assert!(
            !scalar_bool(
                &mut admin,
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'harness_{schema}')"
                )
            )
            .await,
            "a role was created before the check"
        );
    })
    .catch_unwind()
    .await;

    // Drop the role first, from the maintenance connection: `DROP OWNED BY` there revokes the role's
    // privileges on shared objects such as the test database, which still exists. Then a caught
    // panic continues with `db` alive, so its `Drop` runs while panicking and the test kit keeps
    // the database of the failed test for inspection. Only on success is the database closed.
    // `DROP OWNED BY` there does not reach objects inside the test database, so first hand any the
    // role made there (the failure this test guards against) to the current user, on the
    // test-database connection; they stay in the kept database.
    exec(
        &mut admin,
        &format!("REASSIGN OWNED BY \"{who}\" TO CURRENT_USER"),
    )
    .await;
    drop(admin);
    let mut server = db.connect_server().await.unwrap();
    exec(&mut server, &format!("DROP OWNED BY \"{who}\"")).await;
    exec(&mut server, &format!("DROP ROLE IF EXISTS \"{who}\"")).await;
    drop(server);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    db.close().await.unwrap();
}

// ---- append-only schemas (plan D2) ----

const LEDGER: &str = "fx_ledger";
const CRATE_LEDGER: &str = "wrapt-fixture-ledger";
const LEDGER_ROLE: &str = "harness_fx_ledger";
const LEDGER1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_ledger.entry (id int NOT NULL, at date NOT NULL, PRIMARY KEY (id, at)) PARTITION BY RANGE (at);\n\
    CREATE TABLE fx_ledger.entry_default PARTITION OF fx_ledger.entry DEFAULT;\n\
    CREATE SEQUENCE fx_ledger.entry_seq;";

fn ledger_order(privileges: &str) -> MigrationOrder {
    MigrationOrder::from_toml(&format!(
        "[[migrator]]\nschema = \"{LEDGER}\"\ncrate = \"{CRATE_LEDGER}\"\npath = \"crates/fixtures/ledger\"\nprivileges = \"{privileges}\"\n\n\
         [[migrator]]\nschema = \"{A}\"\ncrate = \"{CRATE_A}\"\npath = \"crates/fixtures/a\"\n"
    ))
    .unwrap()
}

fn ledger_plan(privileges: &str, ledger: &[(i64, &str)]) -> MigrationPlan {
    MigrationPlan::new(
        &ledger_order(privileges),
        [
            spec(LEDGER, CRATE_LEDGER, ledger),
            spec(A, CRATE_A, &[(1, A1)]),
        ],
    )
    .unwrap()
}

async fn has(conn: &mut PgConnection, kind: &str, object: &str, privilege: &str) -> bool {
    scalar_bool(
        conn,
        &format!("SELECT has_{kind}_privilege('{LEDGER_ROLE}', '{object}', '{privilege}')"),
    )
    .await
}

async fn assert_append_only(conn: &mut PgConnection) {
    for table in ["fx_ledger.entry", "fx_ledger.entry_default"] {
        for p in ["SELECT", "INSERT"] {
            assert!(has(conn, "table", table, p).await, "{table} {p}");
        }
        for p in ["UPDATE", "DELETE", "TRUNCATE"] {
            assert!(!has(conn, "table", table, p).await, "{table} {p}");
        }
    }
    for p in ["USAGE", "SELECT"] {
        assert!(has(conn, "sequence", "fx_ledger.entry_seq", p).await, "{p}");
    }
    assert!(!has(conn, "sequence", "fx_ledger.entry_seq", "UPDATE").await);
}

#[tokio::test]
async fn an_append_only_schema_gets_select_and_insert_only() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    run_all(&mut conn, &ledger_plan("append-only", &[(1, LEDGER1)]))
        .await
        .unwrap();
    assert_append_only(&mut conn).await;

    // A DML schema in the same plan keeps full DML.
    for p in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
        assert!(
            scalar_bool(
                &mut conn,
                &format!(
                    "SELECT has_table_privilege('harness_fx_dbtest_a', 'fx_dbtest_a.item', '{p}')"
                )
            )
            .await,
            "{p}"
        );
    }
    for p in ["USAGE", "SELECT", "UPDATE"] {
        assert!(
            scalar_bool(
                &mut conn,
                &format!("SELECT has_sequence_privilege('harness_fx_dbtest_a', 'fx_dbtest_a.item_seq', '{p}')")
            )
            .await,
            "{p}"
        );
    }

    // A second run changes nothing: not the default ACLs, not the grants.
    let acls = "SELECT coalesce(string_agg(defaclobjtype::text || defaclacl::text, ';' ORDER BY defaclnamespace, defaclobjtype), '') \
                FROM pg_default_acl";
    let before: String = query_scalar(acls).fetch_one(&mut conn).await.unwrap();
    let report = run_all(&mut conn, &ledger_plan("append-only", &[(1, LEDGER1)]))
        .await
        .unwrap();
    assert!(applied(&report, LEDGER).is_empty());
    let after: String = query_scalar(acls).fetch_one(&mut conn).await.unwrap();
    assert_eq!(before, after);
    assert_append_only(&mut conn).await;
    db.close().await.unwrap();
}

#[tokio::test]
async fn a_dml_schema_declared_append_only_later_loses_update_and_delete_for_new_tables() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    // First bootstrapped as DML.
    run_all(&mut conn, &ledger_plan("dml", &[(1, LEDGER1)]))
        .await
        .unwrap();
    assert!(has(&mut conn, "table", "fx_ledger.entry", "UPDATE").await);

    // Then declared append-only: objects created afterwards have no UPDATE or DELETE.
    let second = "SET lock_timeout = '5s';\n\
        CREATE TABLE fx_ledger.late (id int PRIMARY KEY);\n\
        CREATE SEQUENCE fx_ledger.late_seq;";
    run_all(
        &mut conn,
        &ledger_plan("append-only", &[(1, LEDGER1), (2, second)]),
    )
    .await
    .unwrap();
    for p in ["SELECT", "INSERT"] {
        assert!(has(&mut conn, "table", "fx_ledger.late", p).await, "{p}");
    }
    for p in ["UPDATE", "DELETE"] {
        assert!(!has(&mut conn, "table", "fx_ledger.late", p).await, "{p}");
    }
    assert!(!has(&mut conn, "sequence", "fx_ledger.late_seq", "UPDATE").await);
    assert!(has(&mut conn, "sequence", "fx_ledger.late_seq", "USAGE").await);
    db.close().await.unwrap();
}

/// `(name, schema, oid)` of the platform extensions that exist.
async fn extensions(conn: &mut PgConnection) -> Vec<(String, String, i64)> {
    query(
        "SELECT e.extname::text, n.nspname::text, e.oid::int8 FROM pg_extension e \
         JOIN pg_namespace n ON n.oid = e.extnamespace \
         WHERE e.extname IN ('pg_trgm', 'unaccent') ORDER BY e.extname",
    )
    .fetch_all(conn)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect()
}

#[tokio::test]
async fn the_bootstrap_installs_the_platform_extensions_once() {
    assert_eq!(wrapt_db::migrate::EXTENSIONS, ["pg_trgm", "unaccent"]);
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    assert!(extensions(&mut conn).await.is_empty());
    let plan = plan_ab(&[(1, A1)], &[(1, B1)]);
    run_all(&mut conn, &plan).await.unwrap();
    let first = extensions(&mut conn).await;
    let names: Vec<_> = first
        .iter()
        .map(|(n, s, _)| (n.as_str(), s.as_str()))
        .collect();
    assert_eq!(names, [("pg_trgm", "public"), ("unaccent", "public")]);
    run_all(&mut conn, &plan).await.unwrap();
    assert_eq!(
        extensions(&mut conn).await,
        first,
        "a second run changes nothing"
    );
}

// ---- retiring schemas (ADR-0003, "Retiring a schema") ----

const RA: &str = "fx_ret_a";
const RB: &str = "fx_ret_b";
const CRATE_RA: &str = "wrapt-fixture-ret-a";
const CRATE_RB: &str = "wrapt-fixture-ret-b";
const RA1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_ret_a.item (id int PRIMARY KEY);\n\
    CREATE SEQUENCE fx_ret_a.item_seq;";
const RB1: &str = "SET lock_timeout = '5s';\nCREATE TABLE fx_ret_b.thing (id int PRIMARY KEY);";

fn retired_toml(schema: &str) -> String {
    format!("\n[[retired]]\nschema = \"{schema}\"\nreason = \"Removed in a test.\"\n")
}

fn ret_order(live: &[(&str, &str)], retired: &[&str]) -> MigrationOrder {
    let mut text = String::new();
    for (schema, krate) in live {
        text.push_str(&format!(
            "[[migrator]]\nschema = \"{schema}\"\ncrate = \"{krate}\"\npath = \"crates/fixtures/{krate}\"\n"
        ));
    }
    for schema in retired {
        text.push_str(&retired_toml(schema));
    }
    MigrationOrder::from_toml(&text).unwrap()
}

fn ret_plan(retired: &[&str]) -> MigrationPlan {
    MigrationPlan::new(
        &ret_order(&[(RA, CRATE_RA)], retired),
        [spec(RA, CRATE_RA, &[(1, RA1)])],
    )
    .unwrap()
}

async fn count(conn: &mut PgConnection, sql: &str) -> i64 {
    query_scalar(AssertSqlSafe(sql.to_owned()))
        .fetch_one(&mut *conn)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_retired_schema_is_dropped_and_its_role_loses_every_privilege() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    // The state before the removal: both schemas live, the old role granted on fx_ret_a.
    let both = MigrationPlan::new(
        &ret_order(&[(RA, CRATE_RA), (RB, CRATE_RB)], &[]),
        [
            spec(RA, CRATE_RA, &[(1, RA1)]),
            spec(RB, CRATE_RB, &[(1, RB1)]),
        ],
    )
    .unwrap();
    run_all(&mut conn, &both).await.unwrap();
    exec(
        &mut conn,
        "GRANT SELECT, INSERT ON fx_ret_a.item TO harness_fx_ret_b; \
         GRANT USAGE ON SEQUENCE fx_ret_a.item_seq TO harness_fx_ret_b; \
         GRANT USAGE ON SCHEMA fx_ret_a TO harness_fx_ret_b",
    )
    .await;
    let holds = "SELECT count(*) FROM pg_shdepend d WHERE d.deptype = 'a' \
        AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
        AND d.refobjid = (SELECT oid FROM pg_roles WHERE rolname = 'harness_fx_ret_b')";
    assert!(count(&mut conn, holds).await > 0, "set-up grants exist");
    let default_acls = "SELECT count(*) FROM pg_default_acl d \
        WHERE d.defaclnamespace = (SELECT oid FROM pg_namespace WHERE nspname = 'fx_ret_b')";
    assert!(count(&mut conn, default_acls).await > 0);

    // The binary no longer registers fx_ret_b; the order retires it.
    let report = run_all(&mut conn, &ret_plan(&[RB])).await.unwrap();
    assert_eq!(report.retired, [RB]);
    assert!(
        !scalar_bool(
            &mut conn,
            "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'fx_ret_b')"
        )
        .await
    );
    assert_eq!(count(&mut conn, default_acls).await, 0);
    assert_eq!(
        count(&mut conn, holds).await,
        0,
        "no privilege left in this database"
    );
    // The role is cluster-wide and stays.
    assert!(
        scalar_bool(
            &mut conn,
            "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'harness_fx_ret_b')"
        )
        .await
    );
    // fx_ret_a and its history are intact.
    assert_eq!(
        count(&mut conn, "SELECT count(*) FROM fx_ret_a._sqlx_migrations").await,
        1
    );
    exec(&mut conn, "INSERT INTO fx_ret_a.item VALUES (1)").await;

    // A second run has nothing to do.
    let again = run_all(&mut conn, &ret_plan(&[RB])).await.unwrap();
    assert!(again.retired.is_empty());
    assert!(again.migrators.iter().all(|m| m.applied.is_empty()));
}

#[tokio::test]
async fn retiring_a_schema_and_role_that_never_existed_is_a_no_op() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let report = run_all(&mut conn, &ret_plan(&["fx_ret_never"]))
        .await
        .unwrap();
    assert!(report.retired.is_empty());
    assert_eq!(applied(&report, RA), [1]);
    assert!(
        !scalar_bool(
            &mut conn,
            "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'harness_fx_ret_never')"
        )
        .await
    );
}

#[tokio::test]
async fn a_retired_schema_owned_by_another_role_is_not_dropped() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    exec(
        &mut conn,
        "CREATE SCHEMA fx_ret_foreign; CREATE TABLE fx_ret_foreign.keep (id int)",
    )
    .await;
    let before = state(&mut conn).await;
    let err = run_all(&mut conn, &ret_plan(&["fx_ret_foreign"]))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, MigrateError::ForeignRetiredSchema { schema, owner }
        if schema == "fx_ret_foreign" && owner != "harness_migrator"),
        "{err}"
    );
    assert!(err.to_string().contains("fx_ret_foreign"));
    assert_eq!(
        count(&mut conn, "SELECT count(*) FROM fx_ret_foreign.keep").await,
        0
    );
    assert_eq!(state(&mut conn).await, before, "clean after the failure");
}

#[tokio::test]
async fn a_held_lock_on_a_retired_table_fails_the_run_naming_the_schema() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let both = MigrationPlan::new(
        &ret_order(&[(RA, CRATE_RA), (RB, CRATE_RB)], &[]),
        [
            spec(RA, CRATE_RA, &[(1, RA1)]),
            spec(RB, CRATE_RB, &[(1, RB1)]),
        ],
    )
    .unwrap();
    run_all(&mut conn, &both).await.unwrap();
    let mut holder = db.connect_admin().await.unwrap();
    exec(
        &mut holder,
        "BEGIN; LOCK TABLE fx_ret_b.thing IN ACCESS SHARE MODE",
    )
    .await;
    let err = run_all(&mut conn, &ret_plan(&[RB])).await.unwrap_err();
    assert!(
        matches!(&err, MigrateError::Retire { schema, .. } if schema == RB),
        "{err}"
    );
    assert!(err.to_string().contains(RB));
}

// ---- retiring beside objects harness_migrator cannot manage (2026-10-27) ----

const RC: &str = "fx_ret_c";
const CRATE_RC: &str = "wrapt-fixture-ret-c";
/// A live schema whose monthly partitions are created at runtime, as `threads.event`.
const RC1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_ret_c.event (id int NOT NULL, at timestamptz NOT NULL) PARTITION BY RANGE (at);\n\
    CREATE TABLE fx_ret_c.event_default PARTITION OF fx_ret_c.event DEFAULT;";

/// `fx_ret_a` and `fx_ret_c` live; `fx_ret_b` live as well, or retired.
fn plan_with_c(retire_b: bool) -> MigrationPlan {
    let mut live = vec![(RA, CRATE_RA), (RC, CRATE_RC)];
    let mut specs = vec![
        spec(RA, CRATE_RA, &[(1, RA1)]),
        spec(RC, CRATE_RC, &[(1, RC1)]),
    ];
    let retired: &[&str] = if retire_b {
        &[RB]
    } else {
        live.insert(1, (RB, CRATE_RB));
        specs.push(spec(RB, CRATE_RB, &[(1, RB1)]));
        &[]
    };
    MigrationPlan::new(&ret_order(&live, retired), specs).unwrap()
}

/// Every ACL entry `harness_fx_ret_b` holds in this database.
const RB_HOLDS: &str = "SELECT count(*) FROM pg_shdepend d WHERE d.deptype = 'a' \
    AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
    AND d.refobjid = (SELECT oid FROM pg_roles WHERE rolname = 'harness_fx_ret_b')";

/// The owner's development database on 2026-10-27, in miniature: the role of the schema about to
/// be retired holds grants on two live schemas, and one of them has a partition that was created
/// at runtime by another role, on which harness_migrator holds no privilege at all.
async fn retired_role_beside_a_foreign_partition(conn: &mut PgConnection) {
    run_all(&mut *conn, &plan_with_c(false)).await.unwrap();
    exec(
        conn,
        "GRANT USAGE ON SCHEMA fx_ret_a, fx_ret_c TO harness_fx_ret_b; \
         GRANT SELECT, INSERT ON fx_ret_a.item TO harness_fx_ret_b; \
         GRANT USAGE ON SEQUENCE fx_ret_a.item_seq TO harness_fx_ret_b; \
         GRANT INSERT ON fx_ret_c.event TO harness_fx_ret_b; \
         CREATE TABLE fx_ret_c.event_p202610 PARTITION OF fx_ret_c.event \
             FOR VALUES FROM ('2026-10-01 00:00:00+00') TO ('2026-11-01 00:00:00+00'); \
         ALTER TABLE fx_ret_c.event_p202610 OWNER TO harness_fx_ret_c",
    )
    .await;
    assert!(
        !scalar_bool(
            conn,
            "SELECT has_table_privilege('harness_migrator', 'fx_ret_c.event_p202610', \
                 'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') \
             OR pg_has_role('harness_migrator', 'harness_fx_ret_c', 'USAGE')"
        )
        .await,
        "harness_migrator can do nothing with the partition"
    );
    assert!(count(conn, RB_HOLDS).await > 0, "set-up grants exist");
}

async fn partition_owner(conn: &mut PgConnection) -> String {
    query_scalar(
        "SELECT pg_get_userbyid(relowner)::text FROM pg_class \
         WHERE oid = 'fx_ret_c.event_p202610'::regclass",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap()
}

#[tokio::test]
async fn retiring_passes_over_a_live_partition_the_migrator_has_no_privilege_on() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    retired_role_beside_a_foreign_partition(&mut conn).await;

    // A schema-wide `REVOKE ALL ON ALL TABLES IN SCHEMA fx_ret_c` fails here with "permission
    // denied for table event_p202610"; the retirement revokes only what the role holds.
    let report = run_all(&mut conn, &plan_with_c(true)).await.unwrap();
    assert_eq!(report.retired, [RB]);
    assert_eq!(
        count(&mut conn, RB_HOLDS).await,
        0,
        "harness_fx_ret_b holds nothing in this database"
    );
    assert_eq!(partition_owner(&mut conn).await, "harness_fx_ret_c");

    let again = run_all(&mut conn, &plan_with_c(true)).await.unwrap();
    assert!(again.retired.is_empty());
    assert!(again.migrators.iter().all(|m| m.applied.is_empty()));
}

#[tokio::test]
async fn a_grant_the_migrator_cannot_revoke_stays_with_a_warning_naming_the_object() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    retired_role_beside_a_foreign_partition(&mut conn).await;
    exec(
        &mut conn,
        "GRANT SELECT ON fx_ret_c.event_p202610 TO harness_fx_ret_b",
    )
    .await;

    let (log, guard) = capture_warnings();
    let report = run_all(&mut conn, &plan_with_c(true)).await;
    drop(guard);
    assert_eq!(report.unwrap().retired, [RB]);

    // Everything harness_migrator could revoke is gone; the grant on the partition it cannot
    // manage stays, and the run did not fail on it.
    assert_eq!(
        count(&mut conn, RB_HOLDS).await,
        1,
        "only the foreign grant"
    );
    assert!(
        scalar_bool(
            &mut conn,
            "SELECT has_table_privilege('harness_fx_ret_b', 'fx_ret_c.event_p202610', 'SELECT')"
        )
        .await
    );
    assert_eq!(partition_owner(&mut conn).await, "harness_fx_ret_c");

    let log = log.text();
    let line = log
        .lines()
        .find(|l| l.contains("fx_ret_c.event_p202610"))
        .unwrap_or_else(|| panic!("a warning names the partition: {log}"));
    for part in [
        "WARN",
        "harness_fx_ret_b",
        "harness_fx_ret_c",
        "REVOKE ALL ON TABLE",
    ] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(
        log.lines()
            .any(|l| l.contains("WARN") && l.contains("still holds privileges")),
        "the closing warning reports what is left: {log}"
    );
}

/// Warnings logged on this thread, as text (`#[tokio::test]` runs the test on one thread).
#[derive(Clone, Default)]
struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

fn capture_warnings() -> (Log, tracing::subscriber::DefaultGuard) {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

// ---- partitions the connecting role created at runtime (2026-10-27) ----

/// The owner of a relation.
async fn owner_of(conn: &mut PgConnection, table: &str) -> String {
    query_scalar(AssertSqlSafe(format!(
        "SELECT pg_get_userbyid(relowner)::text FROM pg_class WHERE oid = '{table}'::regclass"
    )))
    .fetch_one(&mut *conn)
    .await
    .unwrap()
}

/// The table privileges `role` holds on `table`, each checked alone (a list given to
/// `has_table_privilege` is true when any one of them is held).
async fn table_privileges(conn: &mut PgConnection, role: &str, table: &str) -> Vec<&'static str> {
    let mut held = Vec::new();
    for p in [
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "TRUNCATE",
        "REFERENCES",
        "TRIGGER",
    ] {
        if scalar_bool(
            conn,
            &format!("SELECT has_table_privilege('{role}', '{table}', '{p}')"),
        )
        .await
        {
            held.push(p);
        }
    }
    held
}

/// `fx_ret_c` (live, with its partitioned `event`) as an early threads sweep left it: the DDL
/// pool's login role (the test superuser here, the Compose superuser in development) created a monthly partition without switching to harness_migrator, and wrote a
/// row into it. A second partition belongs to the schema role, which the migrate step must leave
/// alone: only what the connecting role itself created is handed over.
async fn partition_created_by_the_login_role(conn: &mut PgConnection) {
    run_all(&mut *conn, &plan_with_c(false)).await.unwrap();
    exec(
        conn,
        "CREATE TABLE fx_ret_c.event_p202610 PARTITION OF fx_ret_c.event \
             FOR VALUES FROM ('2026-10-01 00:00:00+00') TO ('2026-11-01 00:00:00+00'); \
         INSERT INTO fx_ret_c.event VALUES (1, '2026-10-05 12:00:00+00'); \
         CREATE TABLE fx_ret_c.event_p202611 PARTITION OF fx_ret_c.event \
             FOR VALUES FROM ('2026-11-01 00:00:00+00') TO ('2026-12-01 00:00:00+00'); \
         ALTER TABLE fx_ret_c.event_p202611 OWNER TO harness_fx_ret_c",
    )
    .await;
    let login: String = query_scalar("SELECT session_user::text")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(owner_of(conn, "fx_ret_c.event_p202610").await, login);
    assert!(
        table_privileges(conn, "harness_fx_ret_c", "fx_ret_c.event_p202610")
            .await
            .is_empty(),
        "the schema role holds nothing on the login role's partition"
    );
}

#[tokio::test]
async fn a_partition_the_connecting_role_created_is_handed_to_harness_migrator() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    partition_created_by_the_login_role(&mut conn).await;

    let report = run_all(&mut conn, &plan_with_c(false)).await.unwrap();
    assert_eq!(report.adopted, ["fx_ret_c.event_p202610"]);
    assert_eq!(
        owner_of(&mut conn, "fx_ret_c.event_p202610").await,
        "harness_migrator"
    );
    // The schema role gets what a partition created by harness_migrator gets through the
    // schema's default privileges, and nothing more.
    assert_eq!(
        table_privileges(&mut conn, "harness_fx_ret_c", "fx_ret_c.event_p202610").await,
        ["SELECT", "INSERT", "UPDATE", "DELETE"]
    );
    let rows: i64 = query_scalar("SELECT count(*) FROM fx_ret_c.event_p202610")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(rows, 1, "the partition keeps its rows");
    // A partition another role owns is not the connecting role's to hand over.
    assert_eq!(
        owner_of(&mut conn, "fx_ret_c.event_p202611").await,
        "harness_fx_ret_c"
    );
    assert!(state(&mut conn).await.0, "the role is reset");

    let again = run_all(&mut conn, &plan_with_c(false)).await.unwrap();
    assert!(again.adopted.is_empty(), "{:?}", again.adopted);
}

#[tokio::test]
async fn a_partition_of_an_append_only_schema_is_handed_over_with_select_and_insert_only() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    let plan = ledger_plan("append-only", &[(1, LEDGER1)]);
    run_all(&mut conn, &plan).await.unwrap();
    exec(
        &mut conn,
        "CREATE TABLE fx_ledger.entry_p202610 PARTITION OF fx_ledger.entry \
             FOR VALUES FROM ('2026-10-01') TO ('2026-11-01')",
    )
    .await;

    run_all(&mut conn, &plan).await.unwrap();
    assert_eq!(
        owner_of(&mut conn, "fx_ledger.entry_p202610").await,
        "harness_migrator"
    );
    assert_eq!(
        table_privileges(&mut conn, LEDGER_ROLE, "fx_ledger.entry_p202610").await,
        ["SELECT", "INSERT"]
    );
}

#[tokio::test]
async fn a_partition_held_by_another_session_is_left_for_the_next_run_with_a_warning() {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    partition_created_by_the_login_role(&mut conn).await;
    let login = owner_of(&mut conn, "fx_ret_c.event_p202610").await;
    let mut holder = db.connect_admin().await.unwrap();
    exec(
        &mut holder,
        "BEGIN; LOCK TABLE fx_ret_c.event_p202610 IN ACCESS SHARE MODE",
    )
    .await;

    // The lock outlasts the run's 5 s lock_timeout: the run still succeeds.
    let (log, guard) = capture_warnings();
    let report = run_all(&mut conn, &plan_with_c(false)).await;
    drop(guard);
    assert!(report.unwrap().adopted.is_empty());
    assert_eq!(owner_of(&mut conn, "fx_ret_c.event_p202610").await, login);
    let log = log.text();
    let line = log
        .lines()
        .find(|l| l.contains("fx_ret_c.event_p202610"))
        .unwrap_or_else(|| panic!("a warning names the partition: {log}"));
    for part in ["WARN", "55P03", "OWNER TO harness_migrator"] {
        assert!(line.contains(part), "{part}: {line}");
    }

    exec(&mut holder, "ROLLBACK").await;
    let report = run_all(&mut conn, &plan_with_c(false)).await.unwrap();
    assert_eq!(report.adopted, ["fx_ret_c.event_p202610"]);
    assert_eq!(
        owner_of(&mut conn, "fx_ret_c.event_p202610").await,
        "harness_migrator"
    );
}

#[tokio::test]
async fn a_run_that_logs_in_as_wrapt_migrator_hands_over_nothing() {
    // Production may run the migrate step and the DDL pool as harness_migrator itself (GO1):
    // its partitions are already where they belong, and nothing is locked or granted again.
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    run_all(&mut conn, &plan_with_c(false)).await.unwrap();
    exec(
        &mut conn,
        "SET SESSION AUTHORIZATION harness_migrator; \
         CREATE TABLE fx_ret_c.event_p202610 PARTITION OF fx_ret_c.event \
             FOR VALUES FROM ('2026-10-01 00:00:00+00') TO ('2026-11-01 00:00:00+00')",
    )
    .await;
    let report = run_all(&mut conn, &plan_with_c(false)).await.unwrap();
    assert!(report.adopted.is_empty(), "{:?}", report.adopted);
    assert_eq!(
        owner_of(&mut conn, "fx_ret_c.event_p202610").await,
        "harness_migrator"
    );
}

/// Who runs the bootstrap: the superuser, `harness_migrator` itself (a server of one's own), or
/// another login that may create roles and become the migrator (a managed Postgres).
#[derive(Debug, Clone, Copy)]
enum By {
    Superuser,
    Migrator,
    Login,
}

/// On a cluster without the two groups of the plugin interface, whoever runs the first bootstrap and
/// whoever runs the later ones, each with a new schema: the groups are made, and afterwards the
/// migrator decides who is a member. The roles of the server are renamed in a transaction that
/// never commits, because the cluster of the tests has them already.
#[tokio::test]
async fn the_groups_of_the_plugin_interface_come_from_every_bootstrap() {
    for order in [
        &[By::Migrator, By::Migrator][..],
        &[By::Superuser, By::Migrator],
        &[By::Migrator, By::Superuser, By::Migrator],
        &[By::Login, By::Migrator, By::Login],
        &[By::Migrator, By::Login],
    ] {
        let db = TestDb::empty().await.unwrap();
        let mut conn = db.connect_admin().await.unwrap();
        // The cluster has the other roles.
        run_all(&mut conn, &MigrationPlan::new(&order_of(&[]), []).unwrap())
            .await
            .unwrap();
        let run = uuid_tag();
        let (login, plugin) = (format!("fx_dbg_{run}"), format!("fx_dbg_{run}_plugin"));
        exec(
            &mut conn,
            &format!(
                "BEGIN; ALTER ROLE wrapt_api_user RENAME TO \"fx_dbg_{run}_a\"; \
                 ALTER ROLE wrapt_foundation RENAME TO \"fx_dbg_{run}_f\"; \
                 CREATE ROLE \"{login}\" CREATEROLE; \
                 GRANT harness_migrator TO \"{login}\" WITH INHERIT FALSE, SET TRUE; \
                 GRANT CREATE ON DATABASE \"{0}\" TO harness_migrator, \"{login}\"",
                db.name()
            ),
        )
        .await;
        for (n, by) in order.iter().enumerate() {
            let schema = format!("fx_dbg_{run}_{n}");
            let plan = MigrationPlan::new(
                &order_of(&[(&schema, "wrapt-fixture-dbg")]),
                [spec(&schema, "wrapt-fixture-dbg", &[])],
            )
            .unwrap();
            let who = match by {
                By::Superuser => "RESET SESSION AUTHORIZATION".to_owned(),
                By::Migrator => "SET SESSION AUTHORIZATION harness_migrator".to_owned(),
                By::Login => format!("SET SESSION AUTHORIZATION \"{login}\""),
            };
            exec(&mut conn, &who).await;
            prepare_roles(&mut conn, &plan).await.unwrap_or_else(|e| {
                panic!(
                    "{order:?}, run {n}: {e}: {:?}",
                    std::error::Error::source(&e)
                )
            });
            assert!(
                scalar_bool(
                    &mut conn,
                    &format!("SELECT pg_has_role('harness_{schema}', 'wrapt_api_user', 'USAGE')")
                )
                .await,
                "{order:?}, run {n}"
            );
        }
        exec(
            &mut conn,
            &format!(
                "SET SESSION AUTHORIZATION harness_migrator; CREATE ROLE \"{plugin}\"; \
                 GRANT wrapt_api_user, wrapt_foundation TO \"{plugin}\" WITH INHERIT TRUE, SET FALSE"
            ),
        )
        .await;
        for group in ["wrapt_api_user", "wrapt_foundation"] {
            let member = format!("SELECT pg_has_role('{plugin}', '{group}', 'USAGE')");
            assert!(scalar_bool(&mut conn, &member).await, "{order:?}, {group}");
        }
        exec(&mut conn, "ROLLBACK").await;
    }
}
