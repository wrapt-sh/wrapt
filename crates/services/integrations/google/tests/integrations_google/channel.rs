//! Push channels (SV3b D8): `events.watch` after a run, renewal, retry after an error.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};
use support::*;
use url::Url;
use wrapt_integrations_api::sdk::{ConnCtx, SyncMode};

const NOW: &str = "2026-11-02T09:00:00Z";
const PATH: &str = "/v1/google/tok";
const SECRET: &str = "s3cret-webhook-secret";
const WATCH: &str = "/events/watch";

async fn world() -> World {
    World::with_settings(|s| {
        s.push_base_url = Some(Url::parse("https://wrapt.example/").unwrap());
    })
    .await
}

fn with_push(w: &World, cx: &mut ConnCtx) -> Arc<PushTokens> {
    let tokens = PushTokens::new(w.tokens.clone(), PATH, SECRET);
    cx.tokens = tokens.clone();
    tokens
}

fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn a_run_creates_a_channel_and_stores_it() {
    let w = world().await;
    let mut cx = w.conn_ctx_at(NOW);
    with_push(&w, &mut cx);
    let page = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let watches = w.fake.watches();
    assert_eq!(watches.len(), 1);
    let body = &watches[0];
    assert!(uuid::Uuid::parse_str(body["id"].as_str().unwrap()).is_ok());
    assert_eq!(body["type"], "web_hook");
    assert_eq!(body["address"], "https://wrapt.example/v1/google/tok");
    assert_eq!(body["token"], SECRET);
    assert_eq!(body["params"]["ttl"], "604800");
    let cursor = page.cursor.unwrap();
    let channel = &cursor["channel"];
    assert_eq!(channel["id"], body["id"]);
    assert!(channel["resource_id"].as_str().is_some());
    assert_eq!(channel["expires_at"], "2026-11-09T09:00:00Z");
    assert_eq!(channel["secret_digest"], digest(SECRET));
    assert_eq!(
        channel["address_digest"],
        digest("https://wrapt.example/v1/google/tok")
    );
    assert!(
        !cursor.to_string().contains(SECRET),
        "the secret is never stored"
    );
    assert!(cursor.get("channel_retry_at").is_none_or(Value::is_null));
}

#[tokio::test]
async fn a_healthy_channel_is_left_alone() {
    let w = world().await;
    let mut cx = w.conn_ctx_at(NOW);
    with_push(&w, &mut cx);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let mut cx = w.conn_ctx_at("2026-11-03T09:00:00Z");
    with_push(&w, &mut cx);
    w.sync(&cx, SyncMode::Incremental, first.cursor, 10)
        .await
        .unwrap();
    assert_eq!(w.fake.watches().len(), 1);
    assert!(w.fake.stopped_channels().is_empty());
}

#[tokio::test]
async fn a_channel_expiring_within_48_hours_is_renewed_and_the_old_one_stopped() {
    let w = world().await;
    let mut cx = w.conn_ctx_at(NOW);
    with_push(&w, &mut cx);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let old = first.cursor.clone().unwrap()["channel"].clone();
    let mut cx = w.conn_ctx_at("2026-11-07T10:00:00Z");
    with_push(&w, &mut cx);
    let second = w
        .sync(&cx, SyncMode::Incremental, first.cursor, 10)
        .await
        .unwrap();
    assert_eq!(w.fake.watches().len(), 2);
    let new = second.cursor.unwrap()["channel"].clone();
    assert_ne!(new["id"], old["id"]);
    assert_eq!(new["expires_at"], "2026-11-14T10:00:00Z");
    let stopped = w.fake.stopped_channels();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["id"], old["id"]);
    assert_eq!(stopped[0]["resourceId"], old["resource_id"]);
}

#[tokio::test]
async fn a_changed_secret_recreates_the_channel() {
    let w = world().await;
    let mut cx = w.conn_ctx_at(NOW);
    with_push(&w, &mut cx);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let old = first.cursor.clone().unwrap()["channel"].clone();
    let mut cx = w.conn_ctx_at("2026-11-02T10:00:00Z");
    let tokens = with_push(&w, &mut cx);
    tokens.set_secret("another-secret-value");
    let second = w
        .sync(&cx, SyncMode::Incremental, first.cursor, 10)
        .await
        .unwrap();
    let watches = w.fake.watches();
    assert_eq!(watches.len(), 2);
    assert_eq!(watches[1]["token"], "another-secret-value");
    let new = second.cursor.unwrap()["channel"].clone();
    assert_eq!(new["secret_digest"], digest("another-secret-value"));
    assert_eq!(w.fake.stopped_channels()[0]["id"], old["id"]);
}

#[tokio::test]
async fn a_watch_error_sets_the_retry_time_and_the_run_succeeds() {
    let w = world().await;
    let mut cx = w.conn_ctx_at(NOW);
    with_push(&w, &mut cx);
    w.fake.fail_watch_next(1, 400);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    assert!(first.done);
    assert_eq!(count_requests(&w.fake, WATCH), 1);
    let cursor = first.cursor.clone().unwrap();
    assert!(cursor.get("channel").is_none_or(Value::is_null));
    assert_eq!(cursor["channel_retry_at"], "2026-11-02T10:00:00Z");
    assert!(cursor["sync_token"].is_string());

    // Before the retry time: no attempt.
    let mut cx = w.conn_ctx_at("2026-11-02T09:30:00Z");
    with_push(&w, &mut cx);
    let second = w
        .sync(&cx, SyncMode::Incremental, first.cursor, 10)
        .await
        .unwrap();
    assert_eq!(count_requests(&w.fake, WATCH), 1);
    assert_eq!(
        second.cursor.clone().unwrap()["channel_retry_at"],
        "2026-11-02T10:00:00Z"
    );

    // After it: a new attempt that succeeds and clears the retry time.
    let mut cx = w.conn_ctx_at("2026-11-02T10:01:00Z");
    with_push(&w, &mut cx);
    let third = w
        .sync(&cx, SyncMode::Incremental, second.cursor, 10)
        .await
        .unwrap();
    assert_eq!(count_requests(&w.fake, WATCH), 2);
    let cursor = third.cursor.unwrap();
    assert!(cursor["channel"]["id"].is_string());
    assert!(cursor.get("channel_retry_at").is_none_or(Value::is_null));
}

#[tokio::test]
async fn without_a_push_base_url_no_watch_is_made() {
    let w = World::new().await;
    let mut cx = w.conn_ctx_at(NOW);
    with_push(&w, &mut cx);
    let page = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    assert_eq!(count_requests(&w.fake, WATCH), 0);
    assert!(
        page.cursor
            .unwrap()
            .get("channel")
            .is_none_or(Value::is_null)
    );
}

#[tokio::test]
async fn without_a_webhook_endpoint_no_watch_is_made() {
    let w = world().await;
    let cx = w.conn_ctx_at(NOW); // the plain token source: webhook() is None
    w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    assert_eq!(count_requests(&w.fake, WATCH), 0);
}
