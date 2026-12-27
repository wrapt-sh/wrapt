//! Revenue's metrics through the composed application (DT7c J2): the dev seeder creates the
//! definitions as drafts through the real catalog (once, even run twice), the Analytics service
//! reads Revenue's build watermark (`503 revenue_unavailable` before the first publish, the build's
//! `data_through` after), and `net_new_mrr` counts movements, not MRR. Needs
//! `WRAPT_TEST_DATABASE_URL`; the query tests also `WRAPT_TEST_CLICKHOUSE_*` (they skip without
//! them and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::realtime::login;
use support::{
    MAYA, TestApp, body_json, build_on, config, grant_platform_roles, http_app, send, session_cx,
    sync_jobs,
};
use wrapt_app::seed::{self, Dataset};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::{DataClass, Role};
use wrapt_identity::GrantTarget;
use wrapt_testkit::TestDb;

const SLUGS: [&str; 4] = [
    "arpa_converted",
    "net_new_mrr",
    "new_mrr",
    "paid_conversion",
];

async fn revenue_rows(t: &TestApp) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "SELECT m.slug, m.status, u.handle, m.source
         FROM analytics.metric m JOIN identity.\"user\" u ON u.id = m.owner_id
         WHERE m.namespace = 'demo' AND m.source = 'revenue' ORDER BY m.slug",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_seed_creates_the_revenue_drafts_once_through_the_real_catalog() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    let first = revenue_rows(&t).await;
    let slugs: Vec<_> = first.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(slugs, SLUGS, "{first:?}");
    assert!(
        first
            .iter()
            .all(|r| r.1 == "draft" && r.2 == "@maya" && r.3 == "revenue"),
        "{first:?}"
    );
    let versions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.metric_version v JOIN analytics.metric m ON m.id = v.metric_id
         WHERE m.source = 'revenue'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(versions, 4);

    // A second run creates nothing and leaves a hand-made change alone.
    sqlx::query("UPDATE analytics.metric SET name = 'Renamed by hand' WHERE slug = 'new_mrr'")
        .execute(t.test.admin())
        .await
        .unwrap();
    let renamed = revenue_rows(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    assert_eq!(revenue_rows(&t).await, renamed);
    let total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM analytics.metric WHERE source = 'revenue'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(total, 4);
    // All four live in the neutral namespace `demo`, the YAML's (the seeder is not the
    // after-publish step, which follows `revenue.metrics_namespace`).
    let other: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.metric WHERE source = 'revenue' AND namespace <> 'demo'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(other, 0);
}

struct World {
    t: TestApp,
    ch: wrapt_clickhouse::ClickHouse,
    _ch: TestClickHouse,
}

async fn world(name: &str) -> Option<World> {
    let ch = TestClickHouse::require(name)?;
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
        "experiments",
    ]);
    let handle = ch.handle(dbs);
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: std::sync::Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = Box::pin(build_with(
        config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clickhouse: Some(handle.clone()),
            clock: Some(dyn_clock),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    for spec in &app.clickhouse_schemas {
        run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    let t = TestApp { test, app, clock };
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    // The seed publishes the demo source's build 1. These tests start before the first publish
    // and publish their own builds, so the seed's build stops being the current one.
    sqlx::query("UPDATE revenue.build SET is_current = false")
        .execute(t.test.admin())
        .await
        .unwrap();
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(MAYA),
            DataClass::Revenue,
            "fixture",
            None,
        )
        .await
        .unwrap();
    Some(World {
        t,
        ch: handle,
        _ch: ch,
    })
}

impl World {
    /// The `revenue_api` tables of ADR-0075 section 4, with fictional facts.
    async fn load_facts(&self, facts: &[(&str, &str, &str, i64)]) {
        let r = self.ch.databases().get("revenue_api").unwrap().to_owned();
        // The migrations create empty views; the fixture stands in for a published build.
        self.ch
            .execute(&format!("DROP VIEW IF EXISTS {r}.account_revenue_facts"))
            .await
            .unwrap();
        self.ch
            .execute(&format!(
                "CREATE TABLE IF NOT EXISTS {r}.account_revenue_facts (source_id String, \
                 stripe_customer_id String, account_ref String, company_ref String, \
                 event_ts DateTime('UTC'), \
                 kind Enum8('new' = 1, 'expansion' = 2, 'contraction' = 3, 'churn' = 4, 'reactivation' = 5), \
                 mrr_delta_cents Int64, mrr_after_cents Int64, billing_interval LowCardinality(String), \
                 plan_key LowCardinality(String), currency LowCardinality(String), inferred UInt8) \
                 ENGINE = MergeTree ORDER BY (account_ref, event_ts)"
            ))
            .await
            .unwrap();
        for (account, at, kind, delta) in facts {
            self.ch
                .execute(&format!(
                    "INSERT INTO {r}.account_revenue_facts VALUES ('src', 'cus_DT7cMetrics', \
                     'demo:{account}', '', toDateTime('{at}', 'UTC'), '{kind}', {delta}, {delta}, \
                     'month', 'pro', 'usd', 0)"
                ))
                .await
                .unwrap();
        }
    }

    async fn key(&self, slug: &str) -> String {
        sqlx::query_scalar("SELECT key FROM analytics.metric WHERE slug = $1")
            .bind(slug)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn query(&self, slug: &str, body: Value) -> (u16, Value) {
        let app = http_app(&self.t);
        let (cookie, csrf) = login(&self.t).await;
        let path = format!("/api/v1/analytics/metrics/{}:query", self.key(slug).await);
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", csrf)
            .header("idempotency-key", uuid::Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = send(&app, request, None).await;
        let status = response.status().as_u16();
        (status, body_json(response).await)
    }

    /// Publishes the next build (after the seed's) with `data_through`.
    async fn publish_build(&self, data_through: &str) {
        let number: i64 =
            sqlx::query_scalar("SELECT coalesce(max(number), 0) + 1 FROM revenue.build")
                .fetch_one(self.t.test.admin())
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO revenue.build (id, number, database, kind, status, trigger, data_through, started_at, finished_at, is_current)
             VALUES ($1, $2, $3, 'incremental', 'published', 'dirty', $4::timestamptz, $4::timestamptz, $4::timestamptz, true)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(number)
        .bind(format!("revenue_b{number}"))
        .bind(data_through)
        .execute(self.t.test.admin())
        .await
        .unwrap();
    }
}

const RANGE: fn() -> Value = || json!({"range": {"from": "2026-08-01T00:00:00Z", "to": "2026-10-01T00:00:00Z"}, "grain": "month"});

fn values(answer: &Value) -> Vec<(String, f64)> {
    answer["series"][0]["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["t"].as_str().unwrap().to_owned(),
                p["value"].as_f64().unwrap_or(0.0),
            )
        })
        .collect()
}

#[tokio::test]
async fn revenue_metrics_report_the_published_builds_data_through() {
    let Some(w) = world("rm_watermark").await else {
        return;
    };
    w.load_facts(&[("acme-1", "2026-08-12 10:00:00", "new", 5000)])
        .await;
    // Before the first publish there is no watermark.
    let (status, problem) = w.query("new_mrr", RANGE()).await;
    assert_eq!(status, 503, "{problem}");
    assert_eq!(problem["reason"], "revenue_unavailable", "{problem}");

    // After it, the answer is bounded by the build's `data_through`.
    w.publish_build("2026-09-05T12:00:00Z").await;
    let (status, answer) = w.query("new_mrr", RANGE()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["meta"]["data_class"], "revenue");
    assert_eq!(
        answer["meta"]["freshness"], "2026-09-05T12:00:00Z",
        "{answer}"
    );
    assert_eq!(values(&answer)[0].1, 5000.0, "{answer}");
}

#[tokio::test]
async fn net_new_mrr_adds_movements_so_an_unchanged_account_adds_nothing() {
    let Some(w) = world("rm_net_new").await else {
        return;
    };
    // acme-1 pays 5000 in August and the same in September: Revenue writes no movement for
    // September. acme-2 starts paying 3000 in September. Review M8: the series is net new MRR,
    // not MRR (which would read 5000 and 8000).
    w.load_facts(&[
        ("acme-1", "2026-08-12 10:00:00", "new", 5000),
        ("acme-2", "2026-09-15 10:00:00", "new", 3000),
    ])
    .await;
    w.publish_build("2026-10-01T00:00:00Z").await;
    let (status, answer) = w.query("net_new_mrr", RANGE()).await;
    assert_eq!(status, 200, "{answer}");
    let points = values(&answer);
    assert_eq!(
        points,
        [
            ("2026-08-01T00:00:00Z".to_owned(), 5000.0),
            ("2026-09-01T00:00:00Z".to_owned(), 3000.0)
        ],
        "{answer}"
    );
}
