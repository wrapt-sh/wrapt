//! Retention of tunnel and preview history (retention plan D1, keys `console_tunnel_days` and
//! `console_preview_days`, 365 days each on `last_seen_at`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{THREAD, World};
use wrapt_config::RetentionConfig;
use wrapt_console::retention_logs::purge_logs;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_testkit::system_ctx;

const DAY: i64 = 86_400;

fn at(w: &World, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        w.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(days * DAY))
            .unwrap(),
    )
}

/// A tunnel registered 500 days ago and last seen `seen` days ago.
async fn tunnel(w: &World, sandbox: &str, seen: i64) {
    sqlx::query(
        "INSERT INTO console.tunnel (sandbox_id, machine_id, thread_id, thread_key, registered_at, \
           last_seen_at) VALUES ($1, 'machine-1', $2, 'TH-1', $3, $4)",
    )
    .bind(sandbox)
    .bind(THREAD)
    .bind(at(w, -500))
    .bind(at(w, -seen))
    .execute(w.test.admin())
    .await
    .unwrap();
}

/// A preview of `port`, first seen 500 days ago, last seen `seen` days ago, last opened `access`
/// days ago (or never).
async fn preview(w: &World, port: i32, seen: i64, access: Option<i64>) {
    sqlx::query(
        "INSERT INTO console.preview (thread_id, thread_key, sandbox_id, machine_id, port, process, \
           first_seen_at, last_seen_at, last_access_at) \
         VALUES ($1, 'TH-1', 'th-1', 'machine-1', $2, 'vite', $3, $4, $5)",
    )
    .bind(THREAD)
    .bind(port)
    .bind(at(w, -500))
    .bind(at(w, -seen))
    .bind(access.map(|d| at(w, -d)))
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn tunnels(w: &World) -> Vec<String> {
    sqlx::query_scalar("SELECT sandbox_id FROM console.tunnel ORDER BY sandbox_id")
        .fetch_all(w.test.admin())
        .await
        .unwrap()
}

async fn previews(w: &World) -> Vec<i32> {
    sqlx::query_scalar("SELECT port FROM console.preview ORDER BY port")
        .fetch_all(w.test.admin())
        .await
        .unwrap()
}

async fn run(w: &World, cfg: &RetentionConfig) -> wrapt_console::retention_logs::Report {
    purge_logs(w.test.db(), &system_ctx(w.clock.clone()), cfg)
        .await
        .unwrap()
}

#[tokio::test]
async fn tunnels_go_365_days_after_they_were_last_seen_and_a_heartbeat_keeps_them() {
    let w = World::new().await;
    tunnel(&w, "old", 366).await;
    tunnel(&w, "edge", 364).await;
    // Registered 500 days ago but still heartbeating: stays.
    tunnel(&w, "live", 0).await;
    let report = run(&w, &RetentionConfig::approved()).await;
    assert_eq!(report.tunnels.deleted, 1, "{report:?}");
    assert_eq!(tunnels(&w).await, ["edge", "live"]);
}

#[tokio::test]
async fn previews_go_365_days_after_last_seen_unless_opened_since() {
    let w = World::new().await;
    preview(&w, 3000, 366, None).await; // goes
    preview(&w, 3001, 400, Some(500)).await; // opened long ago too: goes
    preview(&w, 3002, 364, None).await; // stays
    preview(&w, 3003, 400, Some(10)).await; // opened 10 days ago: stays
    preview(&w, 3004, 1, None).await; // live: stays
    let report = run(&w, &RetentionConfig::approved()).await;
    assert_eq!(report.previews.deleted, 2, "{report:?}");
    assert_eq!(previews(&w).await, [3002, 3003, 3004]);
}

#[tokio::test]
async fn each_key_decides_its_own_table_and_zero_keeps_it() {
    let w = World::new().await;
    tunnel(&w, "old", 1000).await;
    preview(&w, 3000, 1000, None).await;
    let cfg = RetentionConfig {
        console_tunnel_days: 0,
        ..RetentionConfig::approved()
    };
    let report = run(&w, &cfg).await;
    assert!(report.tunnels.kept && !report.previews.kept);
    assert_eq!(tunnels(&w).await, ["old"]);
    assert!(previews(&w).await.is_empty());
    let cfg = RetentionConfig {
        console_preview_days: 0,
        ..RetentionConfig::approved()
    };
    preview(&w, 3001, 1000, None).await;
    let report = run(&w, &cfg).await;
    assert!(report.previews.kept && !report.tunnels.kept);
    assert!(tunnels(&w).await.is_empty());
    assert_eq!(previews(&w).await, [3001]);
}
