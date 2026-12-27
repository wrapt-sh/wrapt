//! The notes loader's connection handling (plan db-timeouts-locks, P5/P6): a load cancelled
//! while it waits for the document's advisory lock never returns a connection that still has the
//! lock pending, and the read transaction carries the `Db`'s statement timeout.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use sqlx::query_scalar;
use wrapt_db::Db;
use wrapt_notes::collab::{LoadOptions, load_document};

use crate::support::Fx;

async fn one_connection_db(fx: &Fx, statement_timeout: Duration) -> Db {
    let pool = Db::pool_options(1, Duration::from_secs(10))
        .connect_with((*fx.test.admin().connect_options()).clone())
        .await
        .unwrap();
    Db::from_pool(pool, statement_timeout)
}

async fn advisory(fx: &Fx, granted: bool) -> i64 {
    query_scalar(
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted = $1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(granted)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_cancelled_while_waiting_for_the_document_lock_leaves_no_lock_behind() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    // A writer holds the exclusive document lock.
    let mut blocker = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
        .bind(note.to_string())
        .execute(&mut *blocker)
        .await
        .unwrap();

    let db = one_connection_db(&fx, Duration::from_secs(5)).await;
    let load = {
        let db = db.clone();
        tokio::spawn(async move { load_document(&db, note, &LoadOptions::default()).await })
    };
    let mut waiting = false;
    for _ in 0..100 {
        if advisory(&fx, false).await >= 1 {
            waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(waiting, "the load never started waiting for the lock");

    load.abort();
    let _ = load.await;
    blocker.rollback().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(
        advisory(&fx, true).await,
        0,
        "the abandoned load still holds the document lock"
    );
    let loaded = load_document(&db, note, &LoadOptions::default())
        .await
        .unwrap();
    assert_eq!(loaded.rows, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_read_transaction_is_bounded_by_the_dbs_statement_timeout() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    // The note table is locked, so the read inside the transaction would wait for it.
    let mut blocker = fx.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE notes.note IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();

    let db = one_connection_db(&fx, Duration::from_millis(300)).await;
    let options = LoadOptions {
        lock_timeout: Duration::from_secs(10),
        ..LoadOptions::default()
    };
    let started = Instant::now();
    let err = load_document(&db, note, &options).await.unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the read waited for the table lock: {err}"
    );
    blocker.rollback().await.unwrap();
}
