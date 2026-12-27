//! Template databases (plan T9). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::time::{Duration, Instant};

use sqlx::{AssertSqlSafe, Connection, PgConnection, query_scalar, raw_sql};
use uuid::Uuid;
use wrapt_db::Schema;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec};
use wrapt_testkit::{TestDb, workspace_plan};

const SCHEMA: &str = "fx_tpl_a";
const CRATE: &str = "wrapt-fixture-tpl-a";

/// A plan whose template name nobody else has used: the migration carries a fresh UUID.
fn unique_plan() -> MigrationPlan {
    plan_with(&format!("-- run {}", Uuid::now_v7()))
}

fn plan_with(marker: &str) -> MigrationPlan {
    let order = MigrationOrder::from_toml(&format!(
        "[[migrator]]\nschema = \"{SCHEMA}\"\ncrate = \"{CRATE}\"\npath = \"crates/fixtures/tpl-a\"\n"
    ))
    .unwrap();
    let sql = format!(
        "SET lock_timeout = '5s';\nCREATE TABLE {SCHEMA}.item (id int PRIMARY KEY, label text);\n{marker}\n"
    );
    let spec = MigratorSpec::from_migrations(Schema::new(SCHEMA), CRATE, &[(1, &sql)]);
    MigrationPlan::new(&order, [spec]).unwrap()
}

async fn database_row(server: &mut PgConnection, name: &str) -> Option<(bool, bool)> {
    sqlx::query_as("SELECT datistemplate, datallowconn FROM pg_database WHERE datname = $1")
        .bind(name)
        .fetch_optional(server)
        .await
        .unwrap()
}

async fn count_items(db: &TestDb) -> i64 {
    query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {SCHEMA}.item")))
        .fetch_one(db.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn with_plan_makes_a_marked_template_and_clones_it() {
    let plan = unique_plan();
    let template = TestDb::template_name_for(&plan);
    assert_eq!(template, format!("wrapt_tpl_{}", plan.hash()));

    let first = TestDb::with_plan(&plan).await.unwrap();
    let second = TestDb::with_plan(&plan).await.unwrap();

    let mut server = first.connect_server().await.unwrap();
    assert_eq!(
        database_row(&mut server, &template).await,
        Some((true, false)),
        "IS_TEMPLATE true, ALLOW_CONNECTIONS false"
    );
    assert_eq!(first.template_name(), Some(template.as_str()));
    assert_eq!(second.template_name(), Some(template.as_str()));
    assert_ne!(first.name(), second.name());
    assert!(first.built_template(), "the first call builds");
    assert!(!second.built_template(), "the second finds it ready");

    // Both clones hold the migrated schema and its history table, and are independent.
    for db in [&first, &second] {
        assert_eq!(count_items(db).await, 0);
        let applied: i64 = query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM {SCHEMA}._sqlx_migrations WHERE success"
        )))
        .fetch_one(db.admin())
        .await
        .unwrap();
        assert_eq!(applied, 1);
    }
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {SCHEMA}.item (id) VALUES (1)"
    )))
    .execute(first.admin())
    .await
    .unwrap();
    assert_eq!(count_items(&first).await, 1);
    assert_eq!(count_items(&second).await, 0);

    // The application pool is `harness_app`, which has no privileges outside a transaction.
    let who: String = query_scalar("SELECT session_user::text")
        .fetch_one(first.db().pool())
        .await
        .unwrap();
    assert_eq!(who, "harness_app");
    sqlx::query(AssertSqlSafe(format!("SELECT * FROM {SCHEMA}.item")))
        .fetch_all(first.db().pool())
        .await
        .unwrap_err();

    first.close().await.unwrap();
    second.close().await.unwrap();
    TestDb::drop_template(&plan).await.unwrap();
    assert_eq!(database_row(&mut server, &template).await, None);
    // Dropping a template that is gone is fine.
    TestDb::drop_template(&plan).await.unwrap();
    server.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eight_concurrent_calls_build_the_template_once() {
    let plan = unique_plan();
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let plan = plan.clone();
        tasks.push(tokio::spawn(async move {
            TestDb::with_plan(&plan).await.unwrap()
        }));
    }
    let mut dbs = Vec::new();
    for task in tasks {
        dbs.push(task.await.unwrap());
    }
    let built = dbs.iter().filter(|d| d.built_template()).count();
    assert_eq!(built, 1, "exactly one call built the template");
    let names: std::collections::BTreeSet<_> = dbs.iter().map(TestDb::name).collect();
    assert_eq!(names.len(), 8, "eight distinct databases");
    for db in &dbs {
        assert_eq!(count_items(db).await, 0);
    }

    let template = TestDb::template_name_for(&plan);
    let mut server = dbs[0].connect_server().await.unwrap();
    for db in dbs {
        db.close().await.unwrap();
    }
    TestDb::drop_template(&plan).await.unwrap();
    assert_eq!(database_row(&mut server, &template).await, None);
    server.close().await.unwrap();
}

#[tokio::test]
async fn an_unmarked_leftover_template_is_rebuilt() {
    let plan = unique_plan();
    let template = TestDb::template_name_for(&plan);

    // A crashed build: the database exists, holds something else and was never marked.
    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    raw_sql(AssertSqlSafe(format!("CREATE DATABASE \"{template}\"")))
        .execute(&mut server)
        .await
        .unwrap();
    assert_eq!(
        database_row(&mut server, &template).await,
        Some((false, true))
    );

    let db = TestDb::with_plan(&plan).await.unwrap();
    assert!(db.built_template(), "an unmarked template is rebuilt");
    assert_eq!(count_items(&db).await, 0, "and the clone is migrated");
    assert_eq!(
        database_row(&mut server, &template).await,
        Some((true, false))
    );

    db.close().await.unwrap();
    TestDb::drop_template(&plan).await.unwrap();
    server.close().await.unwrap();
}

#[tokio::test]
async fn a_changed_migration_gets_another_template() {
    let a = plan_with(&format!("-- run {}", Uuid::now_v7()));
    let marker = format!("-- run {}", Uuid::now_v7());
    let b = plan_with(&marker);
    assert_ne!(a.hash(), b.hash());
    assert_ne!(TestDb::template_name_for(&a), TestDb::template_name_for(&b));

    let db_a = TestDb::with_plan(&a).await.unwrap();
    let db_b = TestDb::with_plan(&b).await.unwrap();
    assert_ne!(db_a.template_name(), db_b.template_name());
    assert!(db_a.built_template() && db_b.built_template());

    db_a.close().await.unwrap();
    db_b.close().await.unwrap();
    TestDb::drop_template(&a).await.unwrap();
    TestDb::drop_template(&b).await.unwrap();
}

#[tokio::test]
async fn a_failing_migration_leaves_no_template_behind() {
    let order = MigrationOrder::from_toml(&format!(
        "[[migrator]]\nschema = \"{SCHEMA}\"\ncrate = \"{CRATE}\"\npath = \"p\"\n"
    ))
    .unwrap();
    let sql = format!("SELECT 1/0; -- run {}", Uuid::now_v7());
    let plan = MigrationPlan::new(
        &order,
        [MigratorSpec::from_migrations(
            Schema::new(SCHEMA),
            CRATE,
            &[(1, &sql)],
        )],
    )
    .unwrap();
    let err = TestDb::with_plan(&plan).await.unwrap_err();
    assert!(err.to_string().contains("migrating the template"), "{err}");

    let control = TestDb::empty().await.unwrap();
    let mut server = control.connect_server().await.unwrap();
    assert_eq!(
        database_row(&mut server, &TestDb::template_name_for(&plan)).await,
        None
    );
    server.close().await.unwrap();
}

#[tokio::test]
async fn workspace_plan_lists_every_declared_migrator() {
    let order = MigrationOrder::declared().unwrap();
    let plan = workspace_plan().await.unwrap();
    let got: Vec<_> = plan
        .specs()
        .iter()
        .map(|s| (s.schema().name().to_owned(), s.crate_name().to_owned()))
        .collect();
    let want: Vec<_> = order
        .entries()
        .iter()
        .map(|e| (e.schema.name().to_owned(), e.crate_name.clone()))
        .collect();
    assert_eq!(got, want);
}

#[tokio::test]
async fn new_clones_the_workspace_template() {
    let db = TestDb::new().await.unwrap();
    assert!(
        db.template_name()
            .is_some_and(|n| n.starts_with("wrapt_tpl_"))
    );
    // The bootstrap ran in the template: the app role exists in the clone.
    let exists: bool =
        query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'harness_app')")
            .fetch_one(db.admin())
            .await
            .unwrap();
    assert!(exists);
}

#[tokio::test]
async fn median_clone_time_over_twenty_clones() {
    let plan = unique_plan();
    let warm = TestDb::with_plan(&plan).await.unwrap();
    let mut times = Vec::new();
    let mut dbs = vec![warm];
    for _ in 0..20 {
        let started = Instant::now();
        let db = TestDb::with_plan(&plan).await.unwrap();
        times.push(started.elapsed());
        assert!(!db.built_template());
        dbs.push(db);
    }
    times.sort();
    let median = times[times.len() / 2];
    eprintln!(
        "wrapt-testkit: median with_plan (clone from a ready template) over 20 clones: {median:?} (min {:?}, max {:?})",
        times[0],
        times[times.len() - 1]
    );
    assert!(median < Duration::from_secs(5), "{median:?}");
    for db in dbs {
        db.close().await.unwrap();
    }
    TestDb::drop_template(&plan).await.unwrap();
}
