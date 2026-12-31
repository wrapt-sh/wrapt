//! An app without ClickHouse (OS3b D9, T5, ADR-0116, ADR-0070): the start-up checks pass,
//! readiness says `not_configured`, ClickHouse-backed APIs answer a `503` problem that says the
//! feature is not configured (never `500`), and what does not need ClickHouse keeps working.
//! Needs `WRAPT_TEST_DATABASE_URL` only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{
    APP_ORIGIN, MAYA, TestApp, authenticate, body_text, build_on, config, get,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_core::Ctx;
use wrapt_testkit::TestDb;

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    cookie: String,
    csrf: String,
}

struct Reply {
    status: u16,
    body: Value,
}

impl World {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let cfg = config(&test, &[]);
        assert!(
            cfg.clickhouse.is_none(),
            "the test config has no ClickHouse"
        );
        let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
        let cx = Ctx::system("no-clickhouse", t.clock.clone());
        t.app
            .jobs
            .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        load_fixture_people(&t).await;
        let admin = support::session_cx(&t, MAYA, wrapt_core::principal::Role::Admin, 60);
        t.app
            .platform
            .identity
            .grant_data_class(
                &admin,
                wrapt_identity::GrantTarget::User(MAYA),
                wrapt_core::principal::DataClass::Revenue,
                "support",
                None,
            )
            .await
            .unwrap();
        let app = http_app(&t);
        let mut start = wrapt_identity::StartSession::new(MAYA, wrapt_identity::SignInMethod::Dev);
        start.auth_time = Some(wrapt_core::time::Clock::now(&*t.clock));
        let session = t.app.platform.identity.start_session(start).await.unwrap();
        let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
        let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
        Self {
            t,
            app,
            cookie,
            csrf,
        }
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &self.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &self.csrf)
                .header("idempotency-key", Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let text = body_text(response).await;
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        Reply { status, body }
    }
}

#[tokio::test]
async fn startup_checks_pass_and_readiness_says_not_configured() {
    let w = Box::pin(World::new()).await;
    w.t.app.startup_checks(None).await.unwrap();
    let res = send(&w.app, get("/api/health/ready"), None).await;
    assert_eq!(res.status(), 200);
    let body = support::body_json(res).await;
    assert_eq!(body["status"], "ready");
    assert_eq!(body["clickhouse"], "not_configured");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn clickhouse_backed_apis_answer_503_not_configured_never_500() {
    let w = Box::pin(World::new()).await;
    let r = w
        .call(
            "POST",
            "/api/v1/analytics/properties",
            Some(
                json!({"slug": "acme-nch", "name": "Fictional acme", "kind": "web",
                "hosts": [{"host": "www.acme-nch.example"}]}),
            ),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);

    // Postgres-only reads keep working.
    let r = w
        .call("GET", "/api/v1/analytics/watermark?property=acme-nch", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    let table: Vec<(&str, String, Option<Value>)> = vec![
        (
            "POST",
            "/api/v1/analytics:query".to_owned(),
            Some(json!({"kind": "trend",
                "series": [{"id": "A", "event": "purchase", "measure": {"type": "count"}}],
                "grain": "day", "range": {"last": "7d"}})),
        ),
        ("GET", "/api/v1/revenue/summary".to_owned(), None),
        ("GET", "/api/v1/revenue/mrr".to_owned(), None),
        ("GET", "/api/v1/revenue/movements".to_owned(), None),
        ("GET", "/api/v1/revenue/cohorts".to_owned(), None),
    ];
    let mut failures = Vec::new();
    for (method, uri, body) in table {
        let r = w.call(method, &uri, body).await;
        let detail = r.body["detail"].as_str().unwrap_or("").to_lowercase();
        let ok = r.status == 503
            && detail.contains("not configured")
            && r.body["code"].as_str().is_some();
        if !ok {
            failures.push(format!("{method} {uri} -> {} {}", r.status, r.body));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The web reports degrade to an empty answer without a store, by design (DT5b: "no analytics
/// store means no data, not a failure"); they must still never be a `500`.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn web_reports_answer_empty_without_a_store() {
    let w = Box::pin(World::new()).await;
    let r = w
        .call(
            "POST",
            "/api/v1/analytics/properties",
            Some(
                json!({"slug": "acme-web", "name": "Fictional web", "kind": "web",
                "hosts": [{"host": "www.acme-web.example"}]}),
            ),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    for report in ["overview", "events", "live"] {
        let r = w
            .call(
                "GET",
                &format!("/api/v1/web/properties/acme-web/{report}"),
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{report}: {}", r.body);
    }
    let r = w
        .call("GET", "/api/v1/web/properties/acme-web/overview", None)
        .await;
    assert_eq!(r.body["has_data"], false);
}

/// ADR-0070: manual and stored results and the date-based health checks need no ClickHouse.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn ab_manual_results_and_date_health_checks_work_without_clickhouse() {
    let w = Box::pin(World::new()).await;
    let r = w
        .call(
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "Test the pricing page"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = w
        .call(
            "POST",
            "/api/v1/ab",
            Some(json!({
                "title": "Annual plan first",
                "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
                "origin_task": r.body["key"], "surface": "web", "results_mode": "manual",
                "variants": [
                    {"key": "A", "name": "Monthly first", "description": "Today", "weight": 0.5},
                    {"key": "B", "name": "Annual first", "description": "Annual on top", "weight": 0.5}
                ],
                "metrics": [{"name": "Checkout start rate", "role": "primary"}]
            })),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let key = r.body["key"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE experiments.experiment SET status = 'running', started_at = now() - interval '3 days', planned_end_at = now() + interval '11 days', phase = 1 WHERE number = $1")
        .bind(key.trim_start_matches("AB-").parse::<i64>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();

    // The date checks run; exposures are unavailable, not an error.
    let r = w
        .call("POST", &format!("/api/v1/ab/{key}:refresh"), None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["exposures"], "unavailable");
    let r = w
        .call("GET", &format!("/api/v1/ab/{key}/results"), None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    // Manual results on a stopped experiment, then the stored results read.
    sqlx::query("UPDATE experiments.experiment SET status = 'stopped', stopped_at = now(), stop_reason = 'end_date' WHERE number = $1")
        .bind(key.trim_start_matches("AB-").parse::<i64>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let r = w
        .call(
            "PATCH",
            &format!("/api/v1/ab/{key}/manual-results"),
            Some(json!({"metrics": [{
                "metric": "Checkout start rate", "role": "primary",
                "arms": [
                    {"variant_key": "A", "units": 4812, "conversions": 196},
                    {"variant_key": "B", "units": 4790, "conversions": 221}
                ]
            }]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["kind"], "manual");
    let r = w
        .call("GET", &format!("/api/v1/ab/{key}/results"), None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
}
