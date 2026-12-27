//! Retention of the Analytics bookkeeping tables (retention plan D1): `collector_seen` 30 days,
//! `archive_ledger`, `archive_missing` and `archive_pod` 90 days, `dedupe_rate` and
//! `usage_summary_day` 365 days, `tracking_alert` 180 days after it was resolved.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use wrapt_analytics::retention_logs::{Report, purge_logs};
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_testkit::{TestDb, manual_clock};

const DAY: i64 = 86_400;

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    cx: Ctx,
}

impl Fx {
    async fn new() -> Self {
        let clock = manual_clock();
        let cx = Ctx::system("analytics.retention.tests", clock.clone());
        Self {
            test: TestDb::new().await.unwrap(),
            clock,
            cx,
        }
    }

    /// The moment `days` days before the fixture's clock.
    fn ago(&self, days: i64) -> Timestamp {
        Timestamp::from_microsecond(self.clock.now().as_microsecond() - days * DAY * 1_000_000)
            .unwrap()
    }

    async fn run(&self, cfg: &RetentionConfig) -> Report {
        purge_logs(self.test.db(), &self.cx, cfg).await.unwrap()
    }

    async fn names(&self, sql: &str) -> Vec<String> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn collector_instances_go_after_30_days() {
    let fx = Fx::new().await;
    for (instance, days) in [("old-a", 31), ("old-b", 400), ("edge", 29), ("new", 0)] {
        sqlx::query(
            "INSERT INTO analytics.collector_seen (instance, state, seen_at) \
             VALUES ($1, 'accepting', $2)",
        )
        .bind(instance)
        .bind(fx.ago(days))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.collector_seen.deleted, 2, "{report:?}");
    assert_eq!(
        fx.names("SELECT instance FROM analytics.collector_seen ORDER BY 1")
            .await,
        ["edge", "new"]
    );
}

async fn ledger(fx: &Fx, days: i64, status: &str) {
    sqlx::query("INSERT INTO analytics.archive_ledger (hour, status) VALUES ($1, $2)")
        .bind(fx.ago(days))
        .bind(status)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn ledger_ages(fx: &Fx) -> Vec<i64> {
    let now = fx.clock.now().as_microsecond();
    let hours: Vec<Timestamp> =
        sqlx::query_scalar("SELECT hour FROM analytics.archive_ledger ORDER BY hour DESC")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    hours
        .iter()
        .map(|h| (now - h.as_microsecond()) / (DAY * 1_000_000))
        .collect()
}

#[tokio::test]
async fn confirmed_ledger_hours_go_after_90_days_and_open_ones_stay() {
    let fx = Fx::new().await;
    ledger(&fx, 400, "confirmed").await;
    ledger(&fx, 100, "confirmed").await;
    ledger(&fx, 200, "open").await;
    ledger(&fx, 150, "repairing").await;
    ledger(&fx, 30, "confirmed").await;
    ledger(&fx, 0, "open").await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.archive_ledger.deleted, 2, "{report:?}");
    assert_eq!(ledger_ages(&fx).await, [0, 30, 150, 200]);
}

#[tokio::test]
async fn the_latest_ledger_hour_stays_even_when_it_is_old_and_confirmed() {
    // The reconciler resumes from `max(hour)`; with no newer row the latest hour must survive.
    let fx = Fx::new().await;
    ledger(&fx, 400, "confirmed").await;
    ledger(&fx, 100, "confirmed").await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.archive_ledger.deleted, 1, "{report:?}");
    assert_eq!(ledger_ages(&fx).await, [100]);
}

async fn missing(fx: &Fx, name: &str, days: i64, loaded: bool) {
    sqlx::query(
        "INSERT INTO analytics.archive_missing \
           (batch_id, part, hour, key, min_received_at, rows, found_at, loaded_at) \
         VALUES ($1, 'events', $2, $3, $2, 10, $2, CASE WHEN $4 THEN $2 END)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(fx.ago(days))
    .bind(name)
    .bind(loaded)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn loaded_missing_parts_go_after_90_days_and_unloaded_ones_stay() {
    let fx = Fx::new().await;
    missing(&fx, "old-loaded", 100, true).await;
    missing(&fx, "old-unloaded", 400, false).await;
    missing(&fx, "young-loaded", 10, true).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.archive_missing.deleted, 1, "{report:?}");
    assert_eq!(
        fx.names("SELECT key FROM analytics.archive_missing ORDER BY 1")
            .await,
        ["old-unloaded", "young-loaded"]
    );
}

async fn pod(fx: &Fx, name: &str, closed: Option<i64>, repaired: Option<i64>) {
    sqlx::query(
        "INSERT INTO analytics.archive_pod (pod, first_seen, closed_at, repaired_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(name)
    .bind(fx.ago(500))
    .bind(closed.map(|d| fx.ago(d)))
    .bind(repaired.map(|d| fx.ago(d)))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn pods_go_90_days_after_they_closed_or_were_repaired() {
    let fx = Fx::new().await;
    pod(&fx, "closed-old", Some(100), None).await;
    pod(&fx, "closed-young", Some(10), None).await;
    pod(&fx, "repaired-old", None, Some(100)).await;
    pod(&fx, "repaired-young", None, Some(10)).await;
    pod(&fx, "live", None, None).await;
    // Closed and repaired: it goes only when both are past the horizon.
    pod(&fx, "both-old", Some(100), Some(120)).await;
    pod(&fx, "closed-old-repaired-young", Some(100), Some(10)).await;
    pod(&fx, "closed-young-repaired-old", Some(10), Some(100)).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.archive_pod.deleted, 3, "{report:?}");
    assert_eq!(
        fx.names("SELECT pod FROM analytics.archive_pod ORDER BY 1")
            .await,
        [
            "closed-old-repaired-young",
            "closed-young",
            "closed-young-repaired-old",
            "live",
            "repaired-young"
        ]
    );
}

#[tokio::test]
async fn daily_rates_and_usage_summaries_go_after_365_days() {
    let fx = Fx::new().await;
    let property: i16 = sqlx::query_scalar(
        "INSERT INTO analytics.property (slug, name, kind, namespace, project_id, created_at, updated_at) \
         VALUES ('retention', 'Retention', 'web', 'retention', \
                 '01930000-0000-7000-8000-00000000de01', now(), now()) RETURNING id",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    for (n, days) in [(1_i64, 400_i64), (2, 366), (3, 364), (4, 1)] {
        sqlx::query(
            "INSERT INTO analytics.dedupe_rate \
               (property_id, day, total_rows, unique_rows, duplicate_rows, rate, computed_at) \
             VALUES ($1, (DATE '2026-01-01' + $2::int), 10, 10, 0, 0, $3)",
        )
        .bind(property)
        .bind(i32::try_from(n).unwrap())
        .bind(fx.ago(days))
        .execute(fx.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO analytics.usage_summary_day (day, accounts, emitted_at) \
             VALUES (DATE '2026-01-01' + $1::int, 3, $2)",
        )
        .bind(i32::try_from(n).unwrap())
        .bind(fx.ago(days))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.dedupe_rate.deleted, 2, "{report:?}");
    assert_eq!(report.usage_summary_day.deleted, 2, "{report:?}");
    for table in ["dedupe_rate", "usage_summary_day"] {
        let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM analytics.{table}"
        )))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(left, 2, "{table}");
    }
}

async fn alert(fx: &Fx, event: &str, opened: i64, resolved: Option<i64>) {
    sqlx::query(
        "INSERT INTO analytics.tracking_alert \
           (id, namespace, event, kind, observed, expected, opened_at, resolved_at) \
         VALUES ($1, 'retention', $2, 'volume', 1, 10, $3, $4)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(event)
    .bind(fx.ago(opened))
    .bind(resolved.map(|d| fx.ago(d)))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn resolved_alerts_go_180_days_after_resolution_and_open_ones_stay() {
    let fx = Fx::new().await;
    alert(&fx, "old-resolved", 400, Some(181)).await;
    alert(&fx, "young-resolved", 400, Some(179)).await;
    alert(&fx, "still-open", 400, None).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.tracking_alert.deleted, 1, "{report:?}");
    assert_eq!(
        fx.names("SELECT event FROM analytics.tracking_alert ORDER BY 1")
            .await,
        ["still-open", "young-resolved"]
    );
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_a_table_and_cleanup_runs_while_the_purge_fence_is_set() {
    let fx = Fx::new().await;
    sqlx::query("INSERT INTO analytics.collector_seen (instance, state, seen_at) VALUES ('a', 'accepting', $1)")
        .bind(fx.ago(400))
        .execute(fx.test.admin())
        .await
        .unwrap();
    alert(&fx, "old-resolved", 400, Some(400)).await;
    sqlx::query("UPDATE analytics.purge_fence SET purging_since = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let cfg = RetentionConfig {
        analytics_collector_seen_days: 0,
        ..RetentionConfig::approved()
    };
    let report = fx.run(&cfg).await;
    assert!(report.collector_seen.kept);
    assert_eq!(report.tracking_alert.deleted, 1, "{report:?}");
    assert_eq!(
        fx.names("SELECT instance FROM analytics.collector_seen")
            .await,
        ["a"]
    );
}
