//! Retention of the ad import runs (retention plan D1): `import_run` 180 days after the run
//! finished, finished runs only, keeping the latest completed run of each account.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_campaigns::retention_logs::{Report, purge_logs};
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_testkit::{TestDb, manual_clock};

const DAY: i64 = 86_400;
const PROJECT: &str = "01930000-0000-7000-8000-00000000de01";

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    cx: Ctx,
}

impl Fx {
    async fn new() -> Self {
        let clock = manual_clock();
        let cx = Ctx::system("campaigns.retention.tests", clock.clone());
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

    async fn account(&self, platform_account: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO campaigns.ad_account (id, project_id, connection_ref, platform, \
               platform_account_id, name, currency, timezone, created_at, updated_at) \
             VALUES ($1, $2::uuid, $3, 'meta', $4, 'Example account', 'USD', 'UTC', now(), now())",
        )
        .bind(id)
        .bind(PROJECT)
        .bind(Uuid::now_v7())
        .bind(platform_account)
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    /// A run finished `finished` days ago (`None`: not finished) covering the day `to`.
    async fn import_run(
        &self,
        account: Uuid,
        status: &str,
        finished: Option<i64>,
        to: &str,
    ) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO campaigns.import_run \
               (id, ad_account_id, kind, status, window_from, window_to, requested_at, finished_at) \
             VALUES ($1, $2, CASE $3 WHEN 'running' THEN 'backfill' WHEN 'requested' THEN 'resync'
                 ELSE 'daily' END, $3, $4::date, $4::date, $5, $6)",
        )
        .bind(id)
        .bind(account)
        .bind(status)
        .bind(to)
        .bind(self.ago(500))
        .bind(finished.map(|d| self.ago(d)))
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    async fn ids(&self) -> Vec<Uuid> {
        sqlx::query_scalar("SELECT id FROM campaigns.import_run")
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn finished_runs_go_180_days_after_they_finished() {
    let fx = Fx::new().await;
    let account = fx.account("act_1").await;
    let old_failed = fx
        .import_run(account, "failed", Some(181), "2026-01-01")
        .await;
    let old_completed = fx
        .import_run(account, "completed", Some(300), "2026-01-02")
        .await;
    let young_failed = fx
        .import_run(account, "failed", Some(179), "2026-01-03")
        .await;
    let latest = fx
        .import_run(account, "completed", Some(1), "2026-10-01")
        .await;
    let running = fx.import_run(account, "running", None, "2026-10-02").await;
    let requested = fx
        .import_run(account, "requested", None, "2026-10-03")
        .await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.import_run.deleted, 2, "{report:?}");
    let left = fx.ids().await;
    for gone in [old_failed, old_completed] {
        assert!(!left.contains(&gone));
    }
    for kept in [young_failed, latest, running, requested] {
        assert!(left.contains(&kept));
    }
}

#[tokio::test]
async fn the_latest_completed_run_of_an_account_stays_however_old() {
    // The campaign read model shows how far each account was imported (`max(window_to)` of its
    // completed runs); an idle account keeps that fact.
    let fx = Fx::new().await;
    let idle = fx.account("act_idle").await;
    let busy = fx.account("act_busy").await;
    let idle_old = fx
        .import_run(idle, "completed", Some(400), "2026-01-01")
        .await;
    let idle_latest = fx
        .import_run(idle, "completed", Some(300), "2026-02-01")
        .await;
    let busy_old = fx
        .import_run(busy, "completed", Some(400), "2026-01-01")
        .await;
    let busy_new = fx
        .import_run(busy, "completed", Some(2), "2026-10-18")
        .await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.import_run.deleted, 2, "{report:?}");
    let mut left = fx.ids().await;
    left.sort();
    let mut want = vec![idle_latest, busy_new];
    want.sort();
    assert_eq!(left, want);
    assert!(![idle_old, busy_old].iter().any(|id| left.contains(id)));
}

#[tokio::test]
async fn imported_days_stay_when_their_run_goes() {
    // `ad_spend_day.import_run_id` is ON DELETE SET NULL: the spend row survives its run.
    let fx = Fx::new().await;
    let account = fx.account("act_1").await;
    let object = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.platform_object (id, ad_account_id, platform_object_id, kind, \
           name, first_seen_at, last_seen_at) VALUES ($1, $2, '9001', 'campaign', 'Spring', \
           now(), now())",
    )
    .bind(object)
    .bind(account)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let old = fx
        .import_run(account, "failed", Some(200), "2026-01-01")
        .await;
    sqlx::query(
        "INSERT INTO campaigns.ad_spend_day (id, platform_object_id, date, version, amount_minor, \
           currency, import_run_id, created_at) \
         VALUES ($1, $2, '2026-01-01', 1, 100, 'USD', $3, now())",
    )
    .bind(Uuid::now_v7())
    .bind(object)
    .bind(old)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.import_run.deleted, 1, "{report:?}");
    let run: Option<Uuid> = sqlx::query_scalar("SELECT import_run_id FROM campaigns.ad_spend_day")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(run, None);
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_the_runs() {
    let fx = Fx::new().await;
    let account = fx.account("act_1").await;
    let old = fx
        .import_run(account, "failed", Some(900), "2026-01-01")
        .await;
    let cfg = RetentionConfig {
        campaigns_import_run_days: 0,
        ..RetentionConfig::approved()
    };
    let report = fx.run(&cfg).await;
    assert!(report.import_run.kept);
    assert_eq!(fx.ids().await, [old]);
}
