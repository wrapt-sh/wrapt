//! Retention of the agent write-call replay ledger (retention plan D1, key
//! `experiments_tool_request_days`, 30 days on `created_at`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_ab::retention_logs::purge_logs;
use wrapt_config::RetentionConfig;
use wrapt_core::time::{Clock, Timestamp};

use crate::support::Fx;

const DAY: i64 = 86_400;

fn at(fx: &Fx, days: i64) -> Timestamp {
    Timestamp::from_microsecond(fx.clock.now().as_microsecond() + days * DAY * 1_000_000).unwrap()
}

async fn request(fx: &Fx, key: &str, days_ago: i64) {
    sqlx::query(
        "INSERT INTO experiments.tool_request (actor_key, idempotency_key, tool, request_hash, \
           result, created_at) VALUES ('user:probe', $1, 'ab.start_experiment', 'h', '{}', $2)",
    )
    .bind(key)
    .bind(at(fx, -days_ago))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn keys(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar("SELECT idempotency_key FROM experiments.tool_request ORDER BY 1")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

async fn run(fx: &Fx, cfg: &RetentionConfig) -> wrapt_ab::retention_logs::Report {
    purge_logs(fx.test.db(), &fx.cx, cfg).await.unwrap()
}

#[tokio::test]
async fn tool_requests_go_after_30_days_and_younger_ones_stay() {
    let fx = Fx::new().await;
    request(&fx, "old-1", 31).await;
    request(&fx, "old-2", 400).await;
    request(&fx, "edge", 29).await;
    request(&fx, "new", 0).await;
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.tool_requests.deleted, 2, "{report:?}");
    assert_eq!(keys(&fx).await, ["edge", "new"]);
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_the_ledger() {
    let fx = Fx::new().await;
    request(&fx, "old", 400).await;
    let cfg = RetentionConfig {
        experiments_tool_request_days: 0,
        ..RetentionConfig::approved()
    };
    let report = run(&fx, &cfg).await;
    assert!(report.tool_requests.kept);
    assert_eq!(keys(&fx).await, ["old"]);
}

#[tokio::test]
async fn cleanup_runs_while_the_purge_fence_is_set() {
    // Retention does not read the fence (module documentation of the fence): a disabled or
    // purging plugin still sheds its ledger.
    let fx = Fx::new().await;
    request(&fx, "old", 400).await;
    sqlx::query("UPDATE experiments.purge_fence SET purging_since = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.tool_requests.deleted, 1, "{report:?}");
    assert!(keys(&fx).await.is_empty());
}
