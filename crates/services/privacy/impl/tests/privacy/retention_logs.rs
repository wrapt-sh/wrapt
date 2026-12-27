//! Retention of the sweep history (retention plan D1, key `privacy_sweep_days`, 365).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{World, builder};
use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_privacy::retention_logs::purge_logs;

const DAY: i64 = 86_400;

async fn world() -> World {
    builder().build().await
}

/// One `privacy.sweep` row created `days` ago, in `status`.
async fn sweep(w: &World, n: u128, status: &str, days: i64) {
    let at = wrapt_core::time::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(-days * DAY))
            .unwrap(),
    );
    sqlx::query(
        "INSERT INTO privacy.sweep (run_id, module, status, created_at) VALUES ($1, 'alpha', $2, $3)",
    )
    .bind(Uuid::from_u128(n))
    .bind(status)
    .bind(at)
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn ids(w: &World) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT run_id FROM privacy.sweep ORDER BY run_id")
        .fetch_all(w.test.admin())
        .await
        .unwrap()
}

fn all(n: &[u128]) -> Vec<Uuid> {
    n.iter().map(|n| Uuid::from_u128(*n)).collect()
}

#[tokio::test]
async fn sweep_history_goes_after_365_days_and_younger_rows_stay() {
    let w = world().await;
    sweep(&w, 1, "done", 366).await;
    sweep(&w, 2, "failed", 400).await;
    sweep(&w, 3, "done", 364).await;
    sweep(&w, 4, "pending", 1).await;
    sweep(&w, 5, "running", 0).await;
    let report = purge_logs(&w.db, &w.system(), &RetentionConfig::approved())
        .await
        .unwrap();
    assert_eq!(report.sweeps.deleted, 2, "{report:?}");
    assert_eq!(ids(&w).await, all(&[3, 4, 5]));
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_the_history() {
    let w = world().await;
    sweep(&w, 1, "done", 1000).await;
    let cfg = RetentionConfig {
        privacy_sweep_days: 0,
        ..RetentionConfig::approved()
    };
    let report = purge_logs(&w.db, &w.system(), &cfg).await.unwrap();
    assert!(report.sweeps.kept);
    assert_eq!(ids(&w).await, all(&[1]));
}
