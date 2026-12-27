//! Retention of retired Web Push keys (retention plan D2, key `shell_push_vapid_key_days`, 30
//! days after `retired_at`; the active key always stays).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fx, user};
use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_core::Timestamp;
use wrapt_shell::retention_logs::purge_logs;
use wrapt_testkit::system_ctx;

const DAY: i64 = 86_400;

fn at(fx: &Fx, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        fx.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(days * DAY))
            .unwrap(),
    )
}

/// A key created 400 days ago, retired `retired` days ago (or still active).
async fn key(fx: &Fx, n: u128, retired: Option<i64>) -> Uuid {
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO shell.push_vapid_key (id, public_key, private_key, created_at, retired_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(vec![4_u8; 65])
    .bind(vec![9_u8; 32])
    .bind(at(fx, -400))
    .bind(retired.map(|d| at(fx, -d)))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn subscription(fx: &Fx, key: Uuid) {
    sqlx::query(
        "INSERT INTO shell.push_subscription (id, user_id, endpoint, p256dh, auth, vapid_key_id, \
           created_at) VALUES ($1, $2, 'https://push.example/x', $3, $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(user(1).as_uuid())
    .bind(vec![4_u8; 65])
    .bind(vec![7_u8; 16])
    .bind(key)
    .bind(at(fx, -300))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn keys(fx: &Fx) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM shell.push_vapid_key ORDER BY id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

fn all(n: &[u128]) -> Vec<Uuid> {
    n.iter().map(|n| Uuid::from_u128(*n)).collect()
}

async fn run(fx: &Fx, cfg: &RetentionConfig) -> wrapt_shell::retention_logs::Report {
    purge_logs(fx.test.db(), &system_ctx(fx.clock.clone()), cfg)
        .await
        .unwrap()
}

#[tokio::test]
async fn retired_keys_go_30_days_after_retirement_and_the_active_key_stays() {
    let fx = Fx::new().await;
    key(&fx, 1, Some(31)).await; // goes
    key(&fx, 2, Some(400)).await; // goes
    key(&fx, 3, Some(29)).await; // stays
    key(&fx, 4, None).await; // active, created 400 days ago: stays
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.push_vapid_keys.deleted, 2, "{report:?}");
    assert_eq!(keys(&fx).await, all(&[3, 4]));
}

#[tokio::test]
async fn a_retired_key_a_subscription_still_references_stays() {
    let fx = Fx::new().await;
    let held = key(&fx, 1, Some(60)).await;
    subscription(&fx, held).await;
    key(&fx, 2, Some(60)).await;
    let report = run(&fx, &RetentionConfig::approved()).await;
    assert_eq!(report.push_vapid_keys.deleted, 1, "{report:?}");
    assert_eq!(keys(&fx).await, all(&[1]));
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_retired_keys() {
    let fx = Fx::new().await;
    key(&fx, 1, Some(500)).await;
    let cfg = RetentionConfig {
        shell_push_vapid_key_days: 0,
        ..RetentionConfig::approved()
    };
    let report = run(&fx, &cfg).await;
    assert!(report.push_vapid_keys.kept);
    assert_eq!(keys(&fx).await, all(&[1]));
}
