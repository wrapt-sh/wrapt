//! Retention of the page-creation idempotency ledger (retention plan D1, key
//! `notes_create_request_days`, 30 days on `created_at`). It runs while the plugin is fenced for
//! its purge, like the rest of Notes housekeeping.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_notes::retention_logs::purge_logs;

use crate::support::Fx;

const DAY: i64 = 86_400;

fn at(fx: &Fx, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        fx.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(days * DAY))
            .unwrap(),
    )
}

async fn request(fx: &Fx, key: &str, days_ago: i64) {
    sqlx::query(
        "INSERT INTO notes.create_request (actor_key, idempotency_key, note_id, request_hash, \
           created_at) VALUES ('user:probe', $1, $2, '\\x00', $3)",
    )
    .bind(key)
    .bind(Uuid::now_v7())
    .bind(at(fx, -days_ago))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn keys(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar("SELECT idempotency_key FROM notes.create_request ORDER BY 1")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

async fn run(fx: &Fx, cfg: &RetentionConfig) -> wrapt_notes::retention_logs::Report {
    let clock: std::sync::Arc<dyn Clock> = fx.clock.clone();
    purge_logs(
        fx.test.db(),
        &Ctx::system("notes.retention_logs", clock),
        cfg,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn create_requests_go_after_30_days_and_younger_ones_stay() {
    let fx = Fx::new().await;
    request(&fx, "old-1", 31).await;
    request(&fx, "old-2", 400).await;
    request(&fx, "edge", 29).await;
    request(&fx, "new", 0).await;
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.create_requests.deleted, 2, "{report:?}");
    assert_eq!(keys(&fx).await, ["edge", "new"]);
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_the_ledger() {
    let fx = Fx::new().await;
    request(&fx, "old", 400).await;
    let cfg = RetentionConfig {
        notes_create_request_days: 0,
        ..RetentionConfig::approved()
    };
    let report = run(&fx, &cfg).await;
    assert!(report.create_requests.kept);
    assert_eq!(keys(&fx).await, ["old"]);
}

#[tokio::test]
async fn cleanup_runs_while_the_purge_fence_is_set() {
    let fx = Fx::new().await;
    request(&fx, "old", 400).await;
    request(&fx, "new", 0).await;
    sqlx::query("UPDATE notes.purge_fence SET purging_since = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.create_requests.deleted, 1, "{report:?}");
    assert_eq!(keys(&fx).await, ["new"]);
}
