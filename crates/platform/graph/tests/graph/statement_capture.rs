//! The statement-capture helper records the code under test, not the pool's release check
//! (F-28). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use support::{graph_db, widgets_tx};

/// A connection returned to the pool inside a capture window runs the release check
/// `SELECT statement_timestamp() = transaction_timestamp()` in sqlx's background task on this
/// (current-thread) runtime; the capture must not count it, and must keep every other statement.
#[tokio::test]
async fn the_pools_release_check_is_not_captured() {
    let g = graph_db().await;
    let mut tx = widgets_tx(&g, "alice").await;
    let capture = wrapt_testkit::statements::capture();
    sqlx::query("SELECT 1 AS under_test, 2 AS other")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    // let the returned connection's release task run before the window closes
    tokio::time::sleep(Duration::from_millis(300)).await;
    let statements: Vec<String> = capture
        .finish()
        .iter()
        .map(|s| s.trim().to_owned())
        .collect();
    assert_eq!(
        statements,
        vec![
            "SELECT 1 AS under_test, 2 AS other".to_owned(),
            "ROLLBACK".to_owned()
        ],
        "the release check must not be captured, the code under test must be"
    );
}

/// `begin_count` counts the transactions a code path opens, one per `Tx::begin`.
#[tokio::test]
async fn begin_count_counts_opened_transactions() {
    let g = graph_db().await;
    let capture = wrapt_testkit::statements::capture();
    let tx1 = widgets_tx(&g, "alice").await;
    tx1.rollback().await.unwrap();
    let tx2 = widgets_tx(&g, "alice").await;
    tx2.rollback().await.unwrap();
    let statements = capture.finish();
    assert_eq!(
        wrapt_testkit::statements::begin_count(&statements),
        2,
        "{statements:#?}"
    );
}
