//! Health, readiness, the platform pages and the document through the assembled HTTP app (plan
//! D13, D16). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::http::StatusCode;
use serde_json::json;
use support::{app_with, body_json, get, header_of, http_app, http_app_with_readiness, send};

#[tokio::test]
async fn liveness_answers_200_without_touching_the_database() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    // A closed pool cannot answer any query: liveness must not need one.
    t.app.platform.db.pool().close().await;
    let res = send(&app, get("/api/health"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers().contains_key("x-request-id"));
    assert_eq!(body_json(res).await, json!({"status": "ok"}));
}

#[tokio::test]
async fn readiness_waits_for_the_startup_checks_then_answers_200() {
    let t = app_with(vec![]).await;
    let (app, readiness) = http_app_with_readiness(&t, false);

    let res = send(&app, get("/api/health/ready"), None).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(header_of(&res, "content-type"), "application/problem+json");
    assert_eq!(body_json(res).await["code"], "service_unavailable");

    readiness.set_ready();
    let res = send(&app, get("/api/health/ready"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    // No ClickHouse in the test configuration: readiness says so (OS3b D9).
    assert_eq!(
        body_json(res).await,
        json!({"status": "ready", "clickhouse": "not_configured"})
    );
}

#[tokio::test]
async fn readiness_is_503_when_the_pool_is_closed() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    t.app.platform.db.pool().close().await;
    let res = send(&app, get("/api/health/ready"), None).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body_json(res).await["code"], "service_unavailable");
}

#[tokio::test]
async fn health_is_anonymous_and_carries_the_standard_headers() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    for path in ["/api/health", "/api/health/ready"] {
        let res = send(&app, get(path), None).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert_eq!(header_of(&res, "cache-control"), "no-store");
        assert_eq!(header_of(&res, "x-content-type-options"), "nosniff");
    }
}

#[tokio::test]
async fn an_unknown_api_path_is_a_not_found_problem() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let res = send(&app, get("/api/v1/x"), None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&res, "content-type"), "application/problem+json");
    assert_eq!(body_json(res).await["code"], "not_found");
}

#[tokio::test]
async fn the_problem_pages_answer() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let res = send(&app, get("/problems/not_found"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_document_is_served_and_lists_the_health_paths() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let res = send(&app, get("/api/v1/openapi.json"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(header_of(&res, "content-type").starts_with("application/json"));
    let doc = body_json(res).await;
    assert_eq!(doc["openapi"], "3.1.0");
    assert!(doc["paths"]["/api/health"]["get"].is_object(), "{doc}");
    assert!(doc["paths"]["/api/health/ready"]["get"].is_object());
    // The anonymous operations declare no security requirement.
    assert_eq!(doc["paths"]["/api/health"]["get"]["security"], json!([{}]));
}

#[tokio::test]
async fn readiness_reports_a_configured_clickhouse_without_probing_it() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    // The handle is built without IO; the address is never contacted by readiness.
    let cfg = support::config(&test, &[("WRAPT__CLICKHOUSE__URL", "http://127.0.0.1:1")]);
    let t = support::build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    let app = http_app(&t);
    let res = send(&app, get("/api/health/ready"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["clickhouse"], "configured");
}
