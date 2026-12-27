//! `Db` against a real server (plan T8). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::query_scalar;
use wrapt_config::Secret;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::{Db, DbConfig, DbError, ProcessKind};
use wrapt_testkit::TestDb;

fn config_for(url: &str) -> DbConfig {
    DbConfig::new(Secret::new(url))
}

#[tokio::test]
async fn connect_works_and_connections_carry_the_idle_in_transaction_timeout() {
    let test = TestDb::empty().await.unwrap();
    let db = Db::connect_with(
        test.connect_options(),
        &DbConfig::new(Secret::new("unused")),
        ProcessKind::Server,
    )
    .await
    .unwrap();
    assert_eq!(db.statement_timeout(), Duration::from_secs(5));

    let seen: String = query_scalar("SHOW idle_in_transaction_session_timeout")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(seen, "30s");

    // It is a startup parameter, so it holds on every connection of the pool, not just the first.
    let mut conns = Vec::new();
    for _ in 0..3 {
        conns.push(db.pool().acquire().await.unwrap());
    }
    for conn in &mut conns {
        let seen: String = query_scalar("SHOW idle_in_transaction_session_timeout")
            .fetch_one(&mut **conn)
            .await
            .unwrap();
        assert_eq!(seen, "30s");
    }
}

#[tokio::test]
async fn a_worker_gets_the_worker_defaults() {
    let test = TestDb::empty().await.unwrap();
    let db = Db::connect_with(
        test.connect_options(),
        &DbConfig::new(Secret::new("unused")),
        ProcessKind::Worker,
    )
    .await
    .unwrap();
    assert_eq!(db.statement_timeout(), Duration::from_secs(60));
}

#[tokio::test]
async fn with_statement_timeout_is_a_cheap_copy_over_the_same_pool() {
    let test = TestDb::empty().await.unwrap();
    let db = Db::from_pool(test.admin().clone(), Duration::from_secs(5));
    let longer = db.with_statement_timeout(Duration::from_secs(60));
    assert_eq!(db.statement_timeout(), Duration::from_secs(5));
    assert_eq!(longer.statement_timeout(), Duration::from_secs(60));
    let one: i32 = query_scalar("SELECT 1")
        .fetch_one(longer.pool())
        .await
        .unwrap();
    assert_eq!(one, 1);
}

#[tokio::test]
async fn a_refused_connection_is_service_unavailable_and_hides_the_password() {
    // Port 1 on loopback: nothing listens there.
    let cfg = DbConfig {
        acquire_timeout_ms: 300,
        ..config_for("postgres://harness:s3cret-pw-9@127.0.0.1:1/nothing")
    };
    let err = Db::connect(&cfg, ProcessKind::Server).await.unwrap_err();
    assert_eq!(err.error_code(), ErrorCode::ServiceUnavailable);
    let shown = format!("{err} | {err:?}");
    assert!(!shown.contains("s3cret-pw-9"), "{shown}");
    assert!(!shown.contains("postgres://"), "{shown}");
}

#[tokio::test]
async fn an_unparsable_url_is_internal_and_is_not_echoed() {
    let cfg = config_for("not a url s3cret-pw-9");
    let err = Db::connect(&cfg, ProcessKind::Server).await.unwrap_err();
    assert!(matches!(err, DbError::Config { .. }));
    assert_eq!(err.error_code(), ErrorCode::Internal);
    assert!(!format!("{err} {err:?}").contains("s3cret-pw-9"));
}

#[tokio::test]
async fn pool_exhaustion_times_out_as_service_unavailable() {
    let test = TestDb::empty().await.unwrap();
    let cfg = DbConfig {
        max_connections: Some(1),
        acquire_timeout_ms: 200,
        ..DbConfig::new(Secret::new("unused"))
    };
    let db = Db::connect_with(test.connect_options(), &cfg, ProcessKind::Server)
        .await
        .unwrap();
    let held = db.pool().acquire().await.unwrap();
    let started = std::time::Instant::now();
    let err = DbError::from(db.pool().acquire().await.unwrap_err());
    assert!(started.elapsed() >= Duration::from_millis(150));
    assert_eq!(err.error_code(), ErrorCode::ServiceUnavailable);
    drop(held);
}

#[tokio::test]
async fn pool_options_install_the_release_health_check() {
    // A connection returned to the pool inside an aborted transaction must be closed (D15).
    let test = TestDb::empty().await.unwrap();
    let pool = Db::pool_options(1, Duration::from_secs(3))
        .connect_with(test.connect_options())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let pid1: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    sqlx::raw_sql("BEGIN; SELECT 1/0")
        .execute(&mut *conn)
        .await
        .unwrap_err();
    drop(conn);
    let mut conn = pool.acquire().await.unwrap();
    let pid2: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_ne!(pid1, pid2, "the poisoned connection must have been closed");
}

#[tokio::test]
async fn the_lookup_pool_is_its_own_pool_of_the_configured_size() {
    let test = TestDb::empty().await.unwrap();
    let cfg = DbConfig {
        max_connections: Some(1),
        lookup_max_connections: 2,
        lookup_acquire_timeout_ms: 200,
        ..DbConfig::new(Secret::new("unused"))
    };
    let main = Db::connect_with(test.connect_options(), &cfg, ProcessKind::Server)
        .await
        .unwrap();
    let lookup = Db::connect_lookup_with(test.connect_options(), &cfg, ProcessKind::Server)
        .await
        .unwrap();
    // The main pool is exhausted; the lookup pool still serves two connections and refuses a
    // third within its acquire timeout.
    let _held = main.pool().acquire().await.unwrap();
    let a = lookup.pool().acquire().await.unwrap();
    let b = lookup.pool().acquire().await.unwrap();
    let started = std::time::Instant::now();
    let err = DbError::from(lookup.pool().acquire().await.unwrap_err());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(err.error_code(), ErrorCode::ServiceUnavailable);
    drop((a, b));
}
