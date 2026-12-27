//! A plugin's own login role. Roles are cluster-wide, so tests that turn
//! `workplace_plugin_<id>` into a login role take one lock (on the server, as each test is a
//! process of its own), and the role goes back to `NOLOGIN` whatever the test does.

use std::future::Future;

use futures_util::FutureExt;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, raw_sql};
use wrapt_config::Secret;
use wrapt_testkit::TestDb;

const PASSWORD: &str = "dir-test-pw";
/// Tests run as processes of their own, so the lock is the server's: a session-level advisory lock
/// on a connection that stays open for the duration of the test.
const LOCK_KEY: i64 = 0x4449_5243_524d;

/// The URL of `test` that connects as the login role of `plugin`.
pub fn url(test: &TestDb, plugin: &str) -> Secret {
    let url = test.url_with_password();
    let (scheme, rest) = url.split_once("://").unwrap();
    let (_, host) = rest.rsplit_once('@').unwrap();
    let role = wrapt_db::plugin_role(plugin);
    Secret::new(format!("{scheme}://{role}:{PASSWORD}@{host}"))
}

/// One statement as the superuser, on a connection of its own. Roles belong to the cluster, so
/// it runs in the shared `postgres` database: the test's own may be gone by then.
async fn admin(options: &PgConnectOptions, sql: String) {
    let mut conn = PgConnection::connect_with(&options.clone().database("postgres"))
        .await
        .unwrap();
    raw_sql(AssertSqlSafe(sql))
        .execute(&mut conn)
        .await
        .unwrap();
}

/// Runs `body` while the role of `plugin` can log in.
pub async fn with_login<T, F, Fut>(plugin: &str, admin_options: &PgConnectOptions, body: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    // Advisory locks belong to a database: take it in the one every test shares.
    let mut lock = PgConnection::connect_with(&admin_options.clone().database("postgres"))
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(LOCK_KEY)
        .execute(&mut lock)
        .await
        .unwrap();
    let role = wrapt_db::plugin_role(plugin);
    admin(
        admin_options,
        format!("ALTER ROLE \"{role}\" LOGIN PASSWORD '{PASSWORD}'"),
    )
    .await;
    let outcome = std::panic::AssertUnwindSafe(body()).catch_unwind().await;
    admin(
        admin_options,
        format!("ALTER ROLE \"{role}\" NOLOGIN PASSWORD NULL"),
    )
    .await;
    lock.close().await.ok();
    match outcome {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
