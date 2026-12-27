//! `wrapt-server fixtures load` and `seed` (plan real-sign-in-tests): they refuse the
//! shared development database `harness` before any write, unless the override is set.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::path::{Path, PathBuf};

use support::app_with;
use wrapt_app::seed::{self, Dataset, SeedError};

fn people_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/people.json")
}

async fn people_rows(t: &support::TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[test]
fn the_guard_refuses_only_the_shared_database() {
    assert!(matches!(
        seed::fixtures_guard("harness", false),
        Err(SeedError::SharedDatabase { .. })
    ));
    assert!(seed::fixtures_guard("harness", true).is_ok());
    assert!(seed::fixtures_guard("harness_scratch", false).is_ok());
    assert!(seed::fixtures_guard("t_abc123", false).is_ok());
}

#[tokio::test]
async fn fixtures_load_into_the_shared_database_writes_nothing() {
    let t = app_with(vec![]).await;
    let refused = seed::load_fixtures_in(&t.app, &people_file(), "harness", false)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, SeedError::SharedDatabase { .. }),
        "{refused}"
    );
    assert_eq!(people_rows(&t).await, 0);
}

#[tokio::test]
async fn the_sample_seed_in_the_shared_database_writes_nothing() {
    let t = app_with(vec![]).await;
    let refused = seed::run_in(&t.app, Dataset::Sample, "harness", false)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, SeedError::SharedDatabase { .. }),
        "{refused}"
    );
    assert_eq!(people_rows(&t).await, 0);
}

#[tokio::test]
async fn fixtures_load_with_the_override_or_another_database_name() {
    let t = app_with(vec![]).await;
    let count = seed::load_fixtures_in(&t.app, &people_file(), "harness", true)
        .await
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(people_rows(&t).await, 2);
    // Another name needs no override; loading again is idempotent.
    seed::load_fixtures(&t.app, &people_file()).await.unwrap();
    assert_eq!(people_rows(&t).await, 2);
}

#[tokio::test]
async fn a_missing_or_malformed_file_is_a_clear_error() {
    let t = app_with(vec![]).await;
    let missing = seed::load_fixtures(&t.app, Path::new("/nonexistent/people.json"))
        .await
        .unwrap_err();
    assert!(
        matches!(missing, SeedError::FixtureFile { .. }),
        "{missing}"
    );
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, "{\"not\": \"an array\"}").unwrap();
    let malformed = seed::load_fixtures(&t.app, &bad).await.unwrap_err();
    assert!(
        matches!(malformed, SeedError::FixtureFile { .. }),
        "{malformed}"
    );
    assert_eq!(people_rows(&t).await, 0);
}
