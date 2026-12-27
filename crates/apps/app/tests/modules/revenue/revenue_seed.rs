//! The Revenue development seed (DT7c K1) through the composed application: `seed::run` creates
//! the fictional source `demo`, loads the synthetic Stripe rows and publishes the fixture marts,
//! twice without a change, and the read API answers from the published build. Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the test skips without it, and fails under `CI`) and
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{MAYA, TestApp, grant_platform_roles, http_app, session_cx, sign_in, sync_jobs};
use wrapt_app::seed::{self, Dataset};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::DataClass;
use wrapt_identity::GrantTarget;
use wrapt_revenue_clickhouse::SCHEMA;
use wrapt_testkit::{TestDb, manual_clock};

async fn app(name: &str) -> Option<(TestApp, TestClickHouse)> {
    let ch = TestClickHouse::require(name)?;
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&["revenue_raw", "revenue_dict", "revenue_api"]);
    let handle = ch.handle(dbs);
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = manual_clock();
    let app = Box::pin(build_with(
        support::config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clickhouse: Some(handle),
            clock: Some(clock.clone()),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let handle = app.platform.clickhouse.clone().unwrap();
    let spec = app
        .clickhouse_schemas
        .iter()
        .copied()
        .find(|s| s.owner == SCHEMA.owner)
        .expect("the revenue schema is registered");
    run(&handle, &spec, handle.databases(), &ch.lock())
        .await
        .unwrap();
    let t = TestApp { test, app, clock };
    sync_jobs(&t).await;
    Some((t, ch))
}

async fn count(t: &TestApp, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_seed_runs_twice_and_the_reads_answer_from_the_published_fixture_build() {
    let Some((t, _ch)) = app("revenue_seed").await else {
        return;
    };
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    seed::run(&t.app, Dataset::Sample).await.unwrap();

    assert_eq!(count(&t, "SELECT count(*) FROM revenue.source").await, 1);
    assert_eq!(count(&t, "SELECT count(*) FROM revenue.build").await, 1);
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM revenue.build WHERE is_current AND status = 'published'"
        )
        .await,
        1
    );
    let ch = t.app.platform.clickhouse.clone().unwrap();
    let raw = ch.databases().get("revenue_raw").unwrap().to_owned();
    let customers: u64 = ch
        .client()
        .query_raw(&format!(
            "SELECT count() FROM {raw}.stripe_customers WHERE source_id = 'demo'"
        ))
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(customers, 10, "loaded once");

    // The ledger and the customers' state followed the publish (the after-publish steps).
    assert!(count(&t, "SELECT count(*) FROM revenue.customer_state").await > 0);

    // A revenue admin reads the demo source with the default period (the manual clock is
    // 2026-10-20). The fixture is re-based to the seed date, so MRR is not zero and the year
    // before carries movements.
    let admin = session_cx(&t, MAYA, wrapt_core::principal::Role::Admin, 60);
    t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(MAYA),
            DataClass::Revenue,
            "support",
            None,
        )
        .await
        .unwrap();
    let app = http_app(&t);
    let cookie = sign_in(&app, MAYA).await;
    let get = |path: &'static str| {
        let app = &app;
        let cookie = &cookie;
        async move {
            let res = support::send(app, support::get_with(path, cookie), None).await;
            let status = res.status();
            let body = support::body_json(res).await;
            assert_eq!(status, 200, "{body}");
            body
        }
    };
    let summary = get("/api/v1/revenue/summary?source=demo").await;
    assert_eq!(summary["source"], "demo", "{summary}");
    assert_eq!(summary["tiles"]["mrr_cents"], 34_000, "{summary}");
    assert_eq!(summary["tiles"]["active_customers"], 7, "{summary}");
    let series = summary["mrr_series"].as_array().unwrap();
    assert!(
        series.iter().any(|p| p["mrr_cents"].as_i64() > Some(0)),
        "{summary}"
    );
    let moves = summary["movement_series"].as_array().unwrap();
    assert!(
        moves
            .iter()
            .any(|b| b["new_cents"].as_i64().unwrap_or(0) > 0),
        "movements inside the default period: {summary}"
    );

    let mrr = get("/api/v1/revenue/mrr?source=demo").await;
    let items = mrr["items"].as_array().unwrap();
    assert_eq!(items.last().unwrap()["mrr_cents"], 34_000, "{mrr}");
}
