//! The `wrapt-testkit` binary (plan T13). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Output};
use std::time::Duration;

use sqlx::{AssertSqlSafe, query_scalar, raw_sql};
use uuid::Uuid;
use wrapt_db::Db;
use wrapt_db::migrate::check_versions;
use wrapt_testkit::{TestDb, workspace_plan};

fn run(args: &[&str], database_url: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrapt-testkit"));
    cmd.args(args).env_remove("DATABASE_URL");
    if let Some(url) = database_url {
        cmd.env("DATABASE_URL", url);
    }
    cmd.output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test]
async fn migrate_with_create_database_makes_a_migrated_database_and_is_repeatable() {
    let control = TestDb::empty().await.unwrap();
    let name = format!("t_cli_{}", Uuid::now_v7().simple());
    let url = control.url_with_password_for(&name);

    let out = run(&["migrate", "--create-database"], Some(&url));
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains(&name), "{stdout}");
    assert!(!stdout.contains("postgres://") && !stderr.contains("postgres://"));

    // The database exists, has the roles, and the workspace plan's check passes.
    let exists: bool = query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(&name)
        .fetch_one(control.admin())
        .await
        .unwrap();
    assert!(exists);
    let mut server = control.connect_server().await.unwrap();
    let mut options = control.connect_options();
    options = options.database(&name);
    let db = Db::from_pool(
        Db::pool_options(2, Duration::from_secs(5)).connect_lazy_with(options),
        Duration::from_secs(5),
    );
    check_versions(&db, &workspace_plan().await.unwrap())
        .await
        .unwrap();
    let app: bool =
        query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'harness_app')")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(app);

    // A second run finds the database and has nothing to apply.
    let again = run(&["migrate", "--create-database"], Some(&url));
    assert!(again.status.success(), "{}", text(&again.stderr));

    db.pool().close().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    raw_sql(AssertSqlSafe(format!(
        "DROP DATABASE \"{name}\" WITH (FORCE)"
    )))
    .execute(&mut server)
    .await
    .unwrap();
}

#[tokio::test]
async fn without_create_database_a_missing_database_fails_without_the_password() {
    let control = TestDb::empty().await.unwrap();
    let name = format!("t_cli_{}", Uuid::now_v7().simple());
    let url = control.url_with_password_for(&name);
    let out = run(&["migrate"], Some(&url));
    assert!(!out.status.success());
    let shown = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(!shown.contains("postgres://"), "{shown}");
    let exists: bool = query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(&name)
        .fetch_one(control.admin())
        .await
        .unwrap();
    assert!(!exists, "no --create-database, no database");
}

#[test]
fn the_target_comes_only_from_database_url() {
    let out = run(&["migrate"], None);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("DATABASE_URL"),
        "{}",
        text(&out.stderr)
    );

    // No URL flag exists, so a secret cannot end up on a command line.
    let out = run(&["migrate", "--database-url", "postgres://x"], None);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("--database-url"));

    let out = run(&["migrate"], Some("not a url"));
    assert!(!out.status.success());
    assert!(
        !text(&out.stderr).contains("not a url"),
        "the value is not echoed"
    );

    let out = run(&["frobnicate"], None);
    assert!(!out.status.success());
}
