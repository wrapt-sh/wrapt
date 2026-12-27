//! Retention of the Stripe bookkeeping tables (retention plan D1): `stripe_event` 90 days after it
//! was received, `fetch_request` 90 days after it was requested, served rows only. Nothing of the
//! ledger (ADR-0074) is touched.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_revenue::retention_logs::{Report, purge_logs};
use wrapt_testkit::{TestDb, manual_clock};

const DAY: i64 = 86_400;
/// The default project the contract migration seeds.
const PROJECT: &str = "01930000-0000-7000-8000-00000000de01";

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    cx: Ctx,
    source: Uuid,
}

impl Fx {
    async fn new() -> Self {
        let clock = manual_clock();
        let cx = Ctx::system("revenue.retention.tests", clock.clone());
        let test = TestDb::new().await.unwrap();
        let source = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, \
               api_version, currency, reporting_timezone, project_id) \
             VALUES ($1, 'retention', 'Retention', $2, $3, '2024-11-20.acacia', 'usd', 'UTC', \
               $4::uuid)",
        )
        .bind(source)
        .bind(Uuid::now_v7())
        .bind(format!("acct_{source}"))
        .bind(PROJECT)
        .execute(test.admin())
        .await
        .unwrap();
        Self {
            test,
            clock,
            cx,
            source,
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

async fn event(fx: &Fx, id: &str, received_days_ago: i64) {
    sqlx::query(
        "INSERT INTO revenue.stripe_event (source_id, event_id, event_type, created_at, \
           received_at, received_via) VALUES ($1, $2, 'invoice.paid', $3, $3, 'webhook')",
    )
    .bind(fx.source)
    .bind(id)
    .bind(fx.ago(received_days_ago))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn stripe_events_go_90_days_after_they_were_received() {
    let fx = Fx::new().await;
    event(&fx, "evt_old", 91).await;
    event(&fx, "evt_older", 700).await;
    event(&fx, "evt_edge", 89).await;
    event(&fx, "evt_new", 0).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.stripe_event.deleted, 2, "{report:?}");
    assert_eq!(
        fx.column("SELECT event_id FROM revenue.stripe_event ORDER BY 1")
            .await,
        ["evt_edge", "evt_new"]
    );
}

async fn fetch(fx: &Fx, object: &str, requested_days_ago: i64, requested: i64, served: i64) {
    sqlx::query(
        "INSERT INTO revenue.fetch_request \
           (source_id, kind, object_id, requested_gen, served_gen, requested_at, first_failed_at) \
         VALUES ($1, 'customer', $2, $3, $4, $5, CASE WHEN $3 > $4 THEN $5 END)",
    )
    .bind(fx.source)
    .bind(object)
    .bind(requested)
    .bind(served)
    .bind(fx.ago(requested_days_ago))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn served_fetch_requests_go_after_90_days_and_unserved_ones_stay() {
    let fx = Fx::new().await;
    fetch(&fx, "cus_served_old", 100, 3, 3).await;
    fetch(&fx, "cus_served_ahead", 100, 3, 5).await;
    fetch(&fx, "cus_served_young", 10, 3, 3).await;
    // A request that is not served, however old, is still owed to the fetch job.
    fetch(&fx, "cus_unserved_old", 400, 4, 3).await;
    fetch(&fx, "cus_never_served", 400, 1, 0).await;
    let report = fx.run(&RetentionConfig::approved()).await;
    assert_eq!(report.fetch_request.deleted, 2, "{report:?}");
    assert_eq!(
        fx.column("SELECT object_id FROM revenue.fetch_request ORDER BY 1")
            .await,
        ["cus_never_served", "cus_served_young", "cus_unserved_old"]
    );
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_a_table_and_the_ledger_is_untouched() {
    let fx = Fx::new().await;
    event(&fx, "evt_old", 700).await;
    fetch(&fx, "cus_served_old", 700, 1, 1).await;
    let cfg = RetentionConfig {
        revenue_stripe_event_days: 0,
        ..RetentionConfig::approved()
    };
    let report = fx.run(&cfg).await;
    assert!(report.stripe_event.kept);
    assert_eq!(report.fetch_request.deleted, 1, "{report:?}");
    assert_eq!(
        fx.column("SELECT event_id FROM revenue.stripe_event").await,
        ["evt_old"]
    );
    // The job reads and deletes only its two bookkeeping tables: the source stays.
    assert_eq!(
        fx.column("SELECT key FROM revenue.source").await,
        ["retention"]
    );
}
