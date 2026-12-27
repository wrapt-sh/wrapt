//! `begin_bounded` and `ConnGuard` against a real server (plan db-timeouts-locks, P5/P6).
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::{Connection, query_scalar};
use wrapt_config::Secret;
use wrapt_db::{ConnGuard, Db, DbConfig, ProcessKind, begin_bounded};
use wrapt_testkit::TestDb;

async fn one_conn_db(test: &TestDb) -> Db {
    let pool = Db::pool_options(1, Duration::from_secs(5))
        .connect_with(test.connect_options())
        .await
        .unwrap();
    Db::from_pool(pool, Duration::from_secs(5))
}

#[tokio::test]
async fn begin_bounded_sets_the_statement_timeout_and_cancels_a_longer_statement() {
    let test = TestDb::empty().await.unwrap();
    let mut tx = begin_bounded(test.admin(), Duration::from_millis(200))
        .await
        .unwrap();
    let seen: String = query_scalar("SHOW statement_timeout")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(seen, "200ms");
    let err = sqlx::query("SELECT pg_sleep(5)")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("57014")
    );
}

#[tokio::test]
async fn begin_bounded_never_disables_the_limit_with_a_zero_timeout() {
    let test = TestDb::empty().await.unwrap();
    let mut tx = begin_bounded(test.admin(), Duration::ZERO).await.unwrap();
    let seen: String = query_scalar("SHOW statement_timeout")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(seen, "1ms");
}

#[tokio::test]
async fn a_pool_with_the_startup_parameters_carries_the_idle_timeout() {
    let test = TestDb::empty().await.unwrap();
    let cfg = DbConfig::new(Secret::new("unused"));
    let pool = Db::pool_options(1, Duration::from_secs(5))
        .connect_with(cfg.with_startup_parameters(test.connect_options()))
        .await
        .unwrap();
    let seen: String = query_scalar("SHOW idle_in_transaction_session_timeout")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(seen, "30s");
    let _ = ProcessKind::Server;
}

async fn advisory_locks(test: &TestDb) -> i64 {
    query_scalar(
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_one(test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_guard_dropped_dirty_closes_the_connection_and_its_session_lock() {
    let test = TestDb::empty().await.unwrap();
    let db = one_conn_db(&test).await;
    let conn = db.pool().acquire().await.unwrap();
    let mut guard = ConnGuard::new(conn);
    sqlx::query("SELECT pg_advisory_lock(777)")
        .execute(&mut *guard)
        .await
        .unwrap();
    assert_eq!(advisory_locks(&test).await, 1);
    drop(guard);
    let mut gone = false;
    for _ in 0..50 {
        if advisory_locks(&test).await == 0 {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(gone, "the abandoned session still holds its advisory lock");
    // The pool has room again (a new connection is opened) and it carries no lock.
    let mut next = db.pool().acquire().await.unwrap();
    let held: bool = query_scalar("SELECT pg_try_advisory_lock(777)")
        .fetch_one(&mut *next)
        .await
        .unwrap();
    assert!(held);
}

#[tokio::test]
async fn a_released_guard_keeps_the_connection_pooled() {
    let test = TestDb::empty().await.unwrap();
    let db = one_conn_db(&test).await;
    let conn = db.pool().acquire().await.unwrap();
    let mut guard = ConnGuard::new(conn);
    let pid: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await
        .unwrap();
    guard.release();
    let mut again = db.pool().acquire().await.unwrap();
    let pid2: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *again)
        .await
        .unwrap();
    assert_eq!(pid, pid2);
    let _ = again.ping().await;
}
