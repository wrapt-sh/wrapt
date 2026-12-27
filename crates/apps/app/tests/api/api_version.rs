//! `GET /api/v1/version` (OS3b D8): public, exact shape, in the document. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::http::StatusCode;
use serde_json::json;
use support::{
    TestApp, body_json, build_on, config, get, grant_platform_roles, header_of, http_app, send,
};
use wrapt_app::ProcessRole;
use wrapt_testkit::TestDb;

async fn app_with_release(settings: &[(&str, &str)]) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, settings);
    build_on(test, cfg, ProcessRole::Server, vec![]).await
}

#[tokio::test]
async fn the_version_is_public_and_exactly_two_fields() {
    let t = app_with_release(&[
        ("WRAPT__RELEASE__VERSION", "1.4.0"),
        ("WRAPT__RELEASE__MIN_DESKTOP_VERSION", "1.2.0"),
    ])
    .await;
    let app = http_app(&t);
    let res = send(&app, get("/api/v1/version"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    assert_eq!(
        body_json(res).await,
        json!({
            "server_version": "1.4.0",
            "min_desktop_version": "1.2.0"
        }),
        "a client that does not ask gets exactly the two fields a pre-rename desktop shell accepts"
    );
}

#[tokio::test]
async fn a_client_that_asks_gets_the_desktop_callbacks() {
    let t = app_with_release(&[]).await;
    let app = http_app(&t);
    let req = axum::http::Request::builder()
        .uri("/api/v1/version")
        .header("x-wrapt-capabilities", "other, desktop-callbacks")
        .body(axum::body::Body::empty())
        .unwrap();
    let body = body_json(send(&app, req, None).await).await;
    assert_eq!(
        body["desktop_callbacks"],
        json!(["wrapt://auth", "workplace://auth"])
    );
}

#[tokio::test]
async fn min_desktop_version_defaults_to_zero() {
    let t = app_with_release(&[]).await;
    let app = http_app(&t);
    let body = body_json(send(&app, get("/api/v1/version"), None).await).await;
    assert_eq!(body["min_desktop_version"], "0");
}

#[tokio::test]
async fn the_document_lists_it_without_security() {
    let t = app_with_release(&[]).await;
    let app = http_app(&t);
    let doc = body_json(send(&app, get("/api/v1/openapi.json"), None).await).await;
    let op = &doc["paths"]["/api/v1/version"]["get"];
    assert_eq!(op["operationId"], "version_get");
    assert_eq!(op["security"], json!([{}]));
}
