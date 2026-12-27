//! Persistence and recovery (WK2a E6, plan D6, D7): a new leader reloads every saved change,
//! clients resend what a crashed leader never saved, and a graceful shutdown flushes first.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::redundant_closure_for_method_calls,
    clippy::semicolon_if_nothing_returned,
    clippy::unwrap_used,
    clippy::expect_used
)]
use std::time::Duration;

use wrapt_notes::collab::Retire;

use crate::support::collab::{Client, Collab, eventually_async, fast, stored_text, update_rows};
use crate::support::{ADMIN, Fx, user};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leader_restart_reloads_every_saved_change() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut first = Collab::leader(&fx.deps, fast()).await;
    let mut writer = Client::new(note, user(ADMIN).as_uuid());
    writer.join(first.registry(), true, true).await;
    writer.insert(0, "alpha ").await;
    writer.insert(6, "beta ").await;
    writer.delete(0, 2).await;
    writer
        .await_persisted(writer.sent, Duration::from_secs(5))
        .await;
    first.stop().await;
    let rows_before = update_rows(&fx, note).await.len();
    assert!(rows_before > 0);

    let second = Collab::leader(&fx.deps, fast()).await;
    assert!(second.rt.held_epoch() > Some(1));
    let mut reader = Client::new(note, user(ADMIN).as_uuid());
    reader.join(second.registry(), false, false).await;
    assert_eq!(reader.text(), "pha beta ");
    assert_eq!(stored_text(&fx, note).await, "pha beta ");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crashed_leaders_unsaved_changes_are_resent_by_the_client_and_saved_by_the_next() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut cfg = fast();
    // Nothing is flushed before the crash.
    cfg.flush_interval = Duration::from_secs(60);
    let first = Collab::leader(&fx.deps, cfg).await;
    let mut client = Client::new(note, user(ADMIN).as_uuid());
    client.join(first.registry(), true, true).await;
    client.insert(0, "kept in the browser").await;
    client.delete(0, 5).await;
    client.pump_for(Duration::from_millis(100)).await;
    // Only the empty first SyncStep2 was covered; the edits wait for a flush.
    assert!(client.persisted < client.sent, "no flush has happened");
    first.registry().retire_all(Retire::Crash).await;
    client.pump_for(Duration::from_millis(100)).await;
    assert_eq!(client.socket_closes, [1012]);
    assert_eq!(stored_text(&fx, note).await, "");
    drop(first);

    // The client reconnects to the next leader and resyncs: its whole state is the SyncStep2.
    let second = Collab::leader(&fx.deps, fast()).await;
    client.socket_closes.clear();
    client.join(second.registry(), true, true).await;
    client
        .await_persisted(client.sent, Duration::from_secs(5))
        .await;
    assert_eq!(stored_text(&fx, note).await, "in the browser");
    assert_eq!(client.text(), "in the browser");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_graceful_shutdown_flushes_every_document_before_it_closes() {
    let fx = Fx::new().await;
    let note = fx.page().await;
    let mut cfg = fast();
    cfg.flush_interval = Duration::from_secs(60);
    let mut collab = Collab::leader(&fx.deps, cfg).await;
    let mut client = Client::new(note, user(ADMIN).as_uuid());
    client.join(collab.registry(), true, true).await;
    client.insert(0, "saved on the way out").await;
    client.pump_for(Duration::from_millis(100)).await;
    assert_eq!(stored_text(&fx, note).await, "");
    collab.stop().await;
    assert_eq!(stored_text(&fx, note).await, "saved on the way out");
    client.pump_for(Duration::from_millis(100)).await;
    assert_eq!(client.socket_closes, [1012], "the sockets close with 1012");
    eventually_async(Duration::from_secs(2), || async { !collab.rt.is_leader() }).await;
}
