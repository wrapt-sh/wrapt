//! Retention of the Web bookkeeping tables (retention plan D1): `company_visit_day` 90 days,
//! `session_rebuild` 365 days after it finished, `tracking_alert` 180 days after it resolved.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_testkit::{TestDb, manual_clock};
use wrapt_web::retention_logs::{Report, purge_logs};

const DAY: i64 = 86_400;
/// The system user (`identity."user"`, seeded by the identity migration).
const USER: &str = "00000000-0000-7000-8000-000000000001";

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    cx: Ctx,
}

impl Fx {
    async fn new() -> Self {
        let clock = manual_clock();
        let cx = Ctx::system("web.retention.tests", clock.clone());
        Self {
            test: TestDb::new().await.unwrap(),
            clock,
            cx,
        }
    }

    fn ago(&self, days: i64) -> Timestamp {
        Timestamp::from_microsecond(self.clock.now().as_microsecond() - days * DAY * 1_000_000)
            .unwrap()
    }

    async fn run(&self, cfg: &RetentionConfig) -> Report {
        purge_logs(self.test.db(), &self.cx, cfg).await.unwrap()
    }

    async fn column(&self, sql: &str) -> Vec<String> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }
}

async fn visit_day(fx: &Fx, day: &str, emitted_days_ago: i64) {
    sqlx::query(
        "INSERT INTO web.company_visit_day (day, \"rows\", emitted_at) \
         VALUES ($1::date, 4, $2)",
    )
    .bind(day)
    .bind(fx.ago(emitted_days_ago))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn company_visit_days_go_after_90_days() {
    let fx = Fx::new().await;
    visit_day(&fx, "2026-01-01", 91).await;
    visit_day(&fx, "2026-01-02", 400).await;
    visit_day(&fx, "2026-01-03", 89).await;
    visit_day(&fx, "2026-01-04", 1).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.company_visit_day.deleted, 2, "{report:?}");
    assert_eq!(
        fx.column("SELECT day::text FROM web.company_visit_day ORDER BY 1")
            .await,
        ["2026-01-03", "2026-01-04"]
    );
}

async fn rebuild(fx: &Fx, property: i16, status: &str, finished: Option<i64>) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO web.session_rebuild (id, property_id, from_day, to_day, status, days_total, \
           created_at, created_by, created_via, finished_at) \
         VALUES ($1, $6, '2026-01-01', '2026-01-02', $2, 2, $3, $4::uuid, '{}', $5)",
    )
    .bind(id)
    .bind(status)
    .bind(fx.ago(500))
    .bind(USER)
    .bind(finished.map(|d| fx.ago(d)))
    .bind(property)
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn finished_session_rebuilds_go_after_365_days_and_running_ones_stay() {
    let fx = Fx::new().await;
    let old_done = rebuild(&fx, 1, "done", Some(366)).await;
    let old_failed = rebuild(&fx, 1, "failed", Some(400)).await;
    let young = rebuild(&fx, 1, "done", Some(364)).await;
    let running = rebuild(&fx, 2, "running", None).await;
    let queued = rebuild(&fx, 3, "queued", None).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.session_rebuild.deleted, 2, "{report:?}");
    let left: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM web.session_rebuild")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    for gone in [old_done, old_failed] {
        assert!(!left.contains(&gone));
    }
    for kept in [young, running, queued] {
        assert!(left.contains(&kept));
    }
}

async fn alert(fx: &Fx, slug: &str, resolved: Option<i64>) {
    sqlx::query(
        "INSERT INTO web.tracking_alert \
           (id, property_id, subject_kind, subject_slug, current_count, baseline, opened_at, \
            resolved_at) \
         VALUES ($1, 1, 'goal', $2, 0, 10, $3, $4)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(slug)
    .bind(fx.ago(500))
    .bind(resolved.map(|d| fx.ago(d)))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn resolved_alerts_go_180_days_after_resolution_and_open_ones_stay() {
    let fx = Fx::new().await;
    alert(&fx, "old-resolved", Some(181)).await;
    alert(&fx, "young-resolved", Some(179)).await;
    alert(&fx, "still-open", None).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.tracking_alert.deleted, 1, "{report:?}");
    assert_eq!(
        fx.column("SELECT subject_slug FROM web.tracking_alert ORDER BY 1")
            .await,
        ["still-open", "young-resolved"]
    );
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_a_table() {
    let fx = Fx::new().await;
    visit_day(&fx, "2026-01-01", 400).await;
    alert(&fx, "old-resolved", Some(400)).await;
    let cfg = RetentionConfig {
        web_company_visit_day_days: 0,
        ..RetentionConfig::approved()
    };
    let report = fx.run(&cfg).await;
    assert!(report.company_visit_day.kept);
    assert_eq!(report.tracking_alert.deleted, 1, "{report:?}");
    assert_eq!(
        fx.column("SELECT day::text FROM web.company_visit_day")
            .await,
        ["2026-01-01"]
    );
}
