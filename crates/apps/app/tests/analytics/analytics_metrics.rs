//! The query endpoints through the composed HTTP app (DT4 A10, plan D14):
//! a personal token calls `POST …:query` and `POST …:evaluate` without an idempotency key; the
//! calls are reads, so they pass read-only maintenance; the route deadline is 40 s, not the default 10 s, and a query past the
//! executor's limit answers `503 query_timeout`. Needs `WRAPT_TEST_DATABASE_URL` and
//! `WRAPT_TEST_CLICKHOUSE_*` (the test skips without them and fails under `CI`).
//!
//! Agent and service-account credentials are accepted on the sandbox listener only, which serves
//! `/mcp` and the internal routes and not `/api/v1`, so the REST callers are sessions and
//! personal tokens; the classification itself (`is_read_class`) is pinned in `wrapt-http`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::realtime::login;
use support::settings::MAINTENANCE;
use support::{
    TOM, TestApp, body_json, config, grant_platform_roles, header_of, http_app,
    load_fixture_people, send, session_cx,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_identity::CreatePat;
use wrapt_testkit::TestDb;

struct World {
    t: TestApp,
    _ch: TestClickHouse,
}

async fn world(name: &str) -> Option<World> {
    let ch = TestClickHouse::require(name)?;
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "experiments",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
    ]);
    let handle = ch.handle(dbs);
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: std::sync::Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let app = Box::pin(build_with(
        cfg,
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
    load_fixture_people(&t).await;
    t.app
        .platform
        .graph
        .sync_registry(
            t.test.db(),
            &Ctx::system("analytics.metrics.tests", t.clock.clone()),
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
         VALUES ('web', 'Fictional site', 'web', 'toucan', 'UTC', 1, now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    Some(World { t, _ch: ch })
}

async fn token(t: &TestApp, scopes: &[&str]) -> String {
    t.app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(t, TOM, Role::Member, 60),
            CreatePat {
                name: "fictional-stats-engine".to_owned(),
                scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

fn post(path: &str, token: &str, body: &Value) -> Request<Body> {
    // No Idempotency-Key and no CSRF: a bearer token sends neither for a read.
    Request::builder()
        .method("POST")
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn authed(
    method: &str,
    path: &str,
    cookie: &str,
    csrf: &str,
    body: Option<Value>,
) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", csrf)
        .header("idempotency-key", uuid::Uuid::now_v7().to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap()
}

const METRIC: &str = "/api/v1/analytics/metrics/MET-1:query";
const ADHOC: &str = "/api/v1/analytics:query";
const EVALUATE: &str = "/api/v1/analytics/experiments/AB-1:evaluate";

fn metric_body() -> Value {
    json!({"range": {"last": "30d"}})
}

fn adhoc_body() -> Value {
    json!({
        "kind": "trend",
        "series": [{"id": "A", "event": "purchase", "measure": {"type": "count"}}],
        "grain": "day", "range": {"last": "7d"},
    })
}

fn evaluate_body() -> Value {
    json!({
        "metrics": [{"key": "MET-1", "version": 1}], "phase": 1, "unit_type": "account",
        "as_of": "2026-10-20T13:00:00Z",
    })
}

/// Finding 1: every field a query names is authorised, not only top-level filters and the trend
/// and breakdown dimensions: funnel and retention breakdowns, step and cohort filters, metric
/// segments and filters, and the filters of a saved metric definition.
#[tokio::test]
async fn person_fields_need_the_pii_class_in_every_query_position() {
    let Some(w) = world("am_pii_fields").await else {
        return;
    };
    let app = http_app(&w.t);
    let (cookie, csrf) = login(&w.t).await;
    let created = send(
        &app,
        authed(
            "POST",
            "/api/v1/analytics/catalog/metrics",
            &cookie,
            &csrf,
            Some(json!({"spec": {
                "slug": "buys", "name": "Purchases", "source": "product", "namespace": "toucan",
                "type": "count", "unit": "account", "event": "purchase", "grain": "week",
            }})),
        ),
        None,
    )
    .await;
    assert_eq!(created.status(), 201, "{}", body_json(created).await);
    let sa = token(&w.t, &["product:read"]).await;
    let uid = || json!({"field": "user_id", "op": "is_set"});
    let funnel = |extra: Value| {
        let mut q = json!({
            "kind": "funnel", "window": "1d", "unit": "user", "order": "ordered",
            "range": {"last": "7d"},
            "steps": [
                {"event": "signup"},
                {"event": "purchase"},
            ],
        });
        for (k, v) in extra.as_object().unwrap() {
            q[k] = v.clone();
        }
        q
    };
    let retention = |extra: Value| {
        let mut q = json!({
            "kind": "retention", "cohort": "signup", "return": {"event": "purchase"},
            "period": "week", "periods": 4, "mode": "bounded", "unit": "user",
            "range": {"last": "30d"},
        });
        for (k, v) in extra.as_object().unwrap() {
            q[k] = v.clone();
        }
        q
    };
    let mut trend = adhoc_body();
    trend["series"][0]["filters"] = json!([uid()]);
    let mut funnel_step = funnel(json!({}));
    funnel_step["steps"][0]["filters"] = json!([uid()]);
    let cases = [
        ("funnel breakdown", funnel(json!({"breakdown": "user_id"}))),
        ("funnel step filter", funnel_step),
        ("funnel filter", funnel(json!({"filters": [uid()]}))),
        (
            "retention breakdown",
            retention(json!({"breakdown": "user_id"})),
        ),
        (
            "retention cohort filter",
            retention(json!({"cohort_filters": [uid()]})),
        ),
        ("retention filter", retention(json!({"filters": [uid()]}))),
        ("trend series filter", trend),
    ];
    for (name, body) in &cases {
        let response = send(&app, post(ADHOC, &sa, body), None).await;
        let status = response.status();
        assert_eq!(status, 403, "{name}: {}", body_json(response).await);
    }
    for (name, body) in [
        (
            "metric segments",
            json!({"range": {"last": "30d"}, "segments": ["user_id"]}),
        ),
        (
            "metric filters",
            json!({"range": {"last": "30d"}, "filters": [uid()]}),
        ),
    ] {
        let response = send(&app, post(METRIC, &sa, &body), None).await;
        let status = response.status();
        assert_eq!(status, 403, "{name}: {}", body_json(response).await);
    }
    // A saved definition may not carry one either.
    let saved = send(
        &app,
        authed(
            "POST",
            "/api/v1/analytics/catalog/metrics",
            &cookie,
            &csrf,
            Some(json!({"spec": {
                "slug": "by_user", "name": "By user", "source": "product", "namespace": "toucan",
                "type": "count", "unit": "account", "event": "purchase", "grain": "week",
                "filters": [uid()],
            }})),
        ),
        None,
    )
    .await;
    assert_eq!(saved.status(), 403, "{}", body_json(saved).await);
}

#[tokio::test]
async fn query_posts_are_reads_deadlines_are_forty_seconds_and_timeouts_are_503() {
    let Some(w) = world("am_reads").await else {
        return;
    };
    let app = http_app(&w.t);
    let (cookie, csrf) = login(&w.t).await;
    // A metric to query, with a window so it can be evaluated.
    let created = send(
        &app,
        authed(
            "POST",
            "/api/v1/analytics/catalog/metrics",
            &cookie,
            &csrf,
            Some(json!({"spec": {
                "slug": "buys", "name": "Purchases", "source": "product", "namespace": "toucan",
                "type": "count", "unit": "account", "event": "purchase", "grain": "week",
                "experiment": {"window": {"from": "exposure", "length": "14d"}},
            }})),
        ),
        None,
    )
    .await;
    assert_eq!(created.status(), 201, "{}", body_json(created).await);

    let sa = token(&w.t, &["product:read"]).await;
    let calls = [
        (METRIC, metric_body()),
        (ADHOC, adhoc_body()),
        (EVALUATE, evaluate_body()),
    ];
    // Reads need no idempotency key.
    for (path, body) in &calls {
        let response = send(&app, post(path, &sa, body), None).await;
        let status = response.status();
        let json = body_json(response).await;
        assert_eq!(status, 200, "{path}: {json}");
    }
    // The metric answer has its meta.
    let answer = body_json(send(&app, post(METRIC, &sa, &metric_body()), None).await).await;
    assert_eq!(answer["meta"]["version"], 1);
    assert_eq!(answer["meta"]["sampled"], false);
    assert!(answer["meta"]["data_class"].is_null());
    // A caller without the scope is refused.
    let blind = token(&w.t, &["tasks:read"]).await;
    let refused = send(&app, post(METRIC, &blind, &metric_body()), None).await;
    assert_eq!(refused.status(), 403);

    // Read-only maintenance refuses writes and lets the query posts through.
    let patch = authed(
        "PATCH",
        MAINTENANCE,
        &cookie,
        &csrf,
        Some(json!({"value": {"read_only": true}})),
    );
    assert_eq!(send(&app, patch, None).await.status(), 200);
    let write = authed(
        "POST",
        "/api/v1/analytics/catalog/metrics",
        &cookie,
        &csrf,
        Some(json!({"spec": {
            "slug": "more", "name": "More", "source": "product", "namespace": "toucan",
            "type": "count", "unit": "account", "event": "signup", "grain": "week",
        }})),
    );
    let blocked = send(&app, write, None).await;
    assert_eq!(blocked.status(), 503, "maintenance is on");
    for (path, body) in &calls {
        let response = send(&app, post(path, &sa, body), None).await;
        assert_eq!(response.status(), 200, "{path} during maintenance");
    }
    let end = authed(
        "PATCH",
        MAINTENANCE,
        &cookie,
        &csrf,
        Some(json!({"value": {"read_only": false}})),
    );
    assert_eq!(send(&app, end, None).await.status(), 200);

    // M8: a query slower than the default 10 s handler timeout still answers.
    wrapt_analytics::exec::set_test_hooks(Duration::from_secs(12), None);
    let started = Instant::now();
    let slow = send(
        &app,
        post(METRIC, &sa, &json!({"range": {"last": "7d"}})),
        None,
    )
    .await;
    assert_eq!(
        slow.status(),
        200,
        "a 12 s query is within the 40 s route deadline"
    );
    assert!(started.elapsed() >= Duration::from_secs(12));

    // A query past the executor's limit answers 503 with the reason `query_timeout`, from the
    // executor and not from the route deadline.
    wrapt_analytics::exec::set_test_hooks(Duration::from_secs(6), Some(1));
    let started = Instant::now();
    let timed_out = send(
        &app,
        post(METRIC, &sa, &json!({"range": {"last": "14d"}})),
        None,
    )
    .await;
    assert_eq!(timed_out.status(), 503);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the executor stops the query after its limit plus grace"
    );
    assert_eq!(
        header_of(&timed_out, "content-type"),
        "application/problem+json"
    );
    let problem = body_json(timed_out).await;
    assert_eq!(problem["reason"], "query_timeout", "{problem}");
    wrapt_analytics::exec::set_test_hooks(Duration::ZERO, None);
}

#[tokio::test]
async fn the_attribution_kind_is_served_and_company_reads_are_not_c3_kinds() {
    let Some(w) = world("am_attribution_kinds").await else {
        return;
    };
    let app = http_app(&w.t);
    let sa = token(&w.t, &["product:read"]).await;

    // `attribution` is a C3 kind: it answers on the ad hoc route.
    let attribution = json!({
        "kind": "attribution",
        "conversion": {"event": "signup_completed"},
        "model": "last_non_direct", "dimension": "channel",
        "range": {"last": "7d"},
    });
    let response = send(&app, post(ADHOC, &sa, &attribution), None).await;
    let status = response.status();
    let answer = body_json(response).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["kind"], "attribution");
    assert_eq!(answer["total"], 0);
    assert_eq!(answer["rows"], json!([]));

    // Company activity and journeys are ports for the Web module, never ad hoc kinds (a company
    // visibility bypass otherwise): an unknown kind is refused before anything is read.
    for kind in ["companies", "journey"] {
        let body = json!({"kind": kind, "range": {"last": "7d"}});
        let response = send(&app, post(ADHOC, &sa, &body), None).await;
        let status = response.status();
        assert!(
            status.is_client_error(),
            "kind {kind} answered {status}: {}",
            body_json(response).await
        );
    }
}
