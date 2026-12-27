//! Helpers of the integration tests: the Postgres tools and a connection for a test database.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr
)]

use std::path::PathBuf;

use wrapt_config::Secret;
use wrapt_relocation::pgtools::{ArgvLog, PgConn, PgTools};
use wrapt_testkit::TestDb;

/// The directory of the Postgres client tools, or `None` (the test skips) when
/// `WRAPT_TEST_PG_BIN` is not set. Panics under `CI`: there the move's real dump and restore
/// tests must run (the shims in `dev/pg-tools` run the tools in a container).
pub fn pg_bin() -> Option<PathBuf> {
    let dir = std::env::var("WRAPT_TEST_PG_BIN")
        .ok()
        .filter(|v| !v.is_empty());
    if dir.is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "WRAPT_TEST_PG_BIN is not set but CI is: the real pg_dump and pg_restore tests must run in CI"
        );
        eprintln!("skipping: WRAPT_TEST_PG_BIN is not set");
    }
    dir.map(PathBuf::from)
}

/// Tools with an argv log.
pub fn tools(bin: PathBuf) -> (PgTools, ArgvLog) {
    let log = ArgvLog::default();
    (PgTools::new(Some(bin)).with_argv_log(log.clone()), log)
}

/// A connection to `db` as the test superuser, and the password in it. The lane and CI servers
/// trust the test user, so when the URL has no password a fake one is added: the tools still
/// receive `PGPASSWORD`, and the tests can look for it in argv and in errors. `role` is the role
/// the tool switches to (the migrator).
pub fn conn(db: &TestDb, role: &str) -> (PgConn, String) {
    let mut url = url::Url::parse(&db.url_with_password()).unwrap();
    let password = match url.password() {
        Some(p) => p.to_owned(),
        None => {
            url.set_password(Some("test-only-pw-4f9c2a")).unwrap();
            "test-only-pw-4f9c2a".to_owned()
        }
    };
    let conn = PgConn::from_url(&Secret::new(url.as_str()))
        .unwrap()
        .with_role(role)
        .unwrap();
    (conn, password)
}

/// Asserts no recorded argv holds the password, the host, the port or the user.
pub fn assert_argv_clean(log: &ArgvLog, password: &str) {
    assert!(!log.calls().is_empty());
    for argv in log.calls() {
        let joined = argv.join(" ");
        assert!(!joined.contains(password), "password in argv: {joined}");
        assert!(
            !joined.contains("127.0.0.1") && !joined.contains("localhost"),
            "{joined}"
        );
        assert!(
            !joined.contains("harness@") && !joined.contains("://"),
            "{joined}"
        );
    }
}

/// What the self-host Compose file's role script gives the migrator login (`CREATE` on the
/// database and on `public`), which the tests' superuser connection would otherwise bypass: the
/// restore runs as the migrator and must be able to create the schemas.
pub async fn grant_migrator_create(db: &TestDb) {
    use sqlx::{AssertSqlSafe, raw_sql};
    let mut conn = db.connect_admin().await.unwrap();
    for statement in [
        format!(
            "GRANT CREATE ON DATABASE \"{}\" TO harness_migrator",
            db.name()
        ),
        "GRANT CREATE ON SCHEMA public TO harness_migrator".to_owned(),
    ] {
        raw_sql(AssertSqlSafe(statement))
            .execute(&mut conn)
            .await
            .unwrap();
    }
}
