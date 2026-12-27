//! The loader's connection handling (plan db-timeouts-locks, P5/P6): a load cancelled while it
//! waits for the document's advisory lock never returns a connection that still has the lock
//! pending, and the read transaction carries the `Db`'s statement timeout.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::{Duration, Instant};

use sqlx::{PgPool, query_scalar};
use wrapt_collab::contract::Wrapt;
use wrapt_collab::loader::{LoadOptions, load_document};
use wrapt_db::{Db, Tx};
use wrapt_testkit::{manual_clock, user_ctx};

async fn one_connection_db(admin: &PgPool, statement_timeout: Duration) -> Db {
    let pool = Db::pool_options(1, Duration::from_secs(10))
        .connect_with((*admin.connect_options()).clone())
        .await
        .unwrap();
    Db::from_pool(pool, statement_timeout)
}

async fn advisory(admin: &PgPool, granted: bool) -> i64 {
    query_scalar(
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted = $1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(granted)
    .fetch_one(admin)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_load_cancelled_while_waiting_for_the_document_lock_leaves_no_lock_behind() {
    let h = support::projected().await;
    let doc = h.create_doc().await;
    let store = h.store();
    // A writer holds the exclusive document lock.
    let mut blocker = Tx::begin(h.db(), support::SCHEMA, &user_ctx(manual_clock()))
        .await
        .unwrap();
    store.lock_doc_write(&mut blocker, doc).await.unwrap();

    let db = one_connection_db(h.admin(), Duration::from_secs(5)).await;
    let load = {
        let (db, store) = (db.clone(), h.store());
        tokio::spawn(async move { load_document(&db, &*store, doc, &LoadOptions::default()).await })
    };
    let mut waiting = false;
    for _ in 0..100 {
        if advisory(h.admin(), false).await >= 1 {
            waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(waiting, "the load never started waiting for the lock");

    // Cancel the load mid-wait, then let the writer go.
    load.abort();
    let _ = load.await;
    blocker.rollback().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(
        advisory(h.admin(), true).await,
        0,
        "the abandoned load still holds the document lock"
    );
    // The pool (one connection) serves a following load.
    let loaded = load_document(&db, &*store, doc, &LoadOptions::default())
        .await
        .unwrap();
    assert_eq!(loaded.rows, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_read_transaction_is_bounded_by_the_dbs_statement_timeout() {
    let h = support::projected().await;
    let doc = h.create_doc().await;
    let store = h.store();
    // The document table is locked, so the read inside the transaction would wait for it.
    let mut blocker = h.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE collabtest.doc IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();

    let db = one_connection_db(h.admin(), Duration::from_millis(300)).await;
    let options = LoadOptions {
        lock_timeout: Duration::from_secs(10),
        ..LoadOptions::default()
    };
    let started = Instant::now();
    let err = load_document(&db, &*store, doc, &options)
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the read waited for the table lock: {err}"
    );
    blocker.rollback().await.unwrap();
}
