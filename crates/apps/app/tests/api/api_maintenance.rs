//! KR11 A6: maintenance refuses API writes while reads and the admin escape hatch work.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::realtime::login;
use support::settings::{MAINTENANCE, SettingsApi, with_header};
use support::{app_with, body_json, header_of, http_app, load_fixture_people, send};

#[tokio::test]
async fn read_only_refuses_writes_allows_reads_and_can_be_ended_by_an_admin() {
    let api = SettingsApi::new().await;
    api.t
        .app
        .platform
        .graph
        .sync_registry(
            api.t.test.db(),
            &wrapt_core::Ctx::system("test", api.t.clock.clone()),
        )
        .await
        .unwrap();
    let create = || {
        with_header(
            api.maya.request(
                "POST",
                "/api/v1/loops",
                Some(json!({"name": "Before maintenance", "definition": {"instructions": "Say hello."}})),
            ),
            "content-type",
            "application/json",
        )
    };
    let created = send(&api.app, create(), None).await;
    assert_eq!(created.status(), 201);
    let key = body_json(created).await["loop"]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("/api/v1/loops/{key}");
    api.check(
        api.maya.request(
            "PATCH",
            MAINTENANCE,
            Some(json!({"value": {"read_only": true}})),
        ),
        200,
    )
    .await;

    for request in [
        create(),
        api.maya
            .request("PATCH", &path, Some(json!({"name": "Refused change"}))),
    ] {
        let response = send(&api.app, request, None).await;
        assert_eq!(response.status(), 503);
        assert_eq!(header_of(&response, "retry-after"), "60");
        assert_eq!(
            header_of(&response, "content-type"),
            "application/problem+json"
        );
        let problem = body_json(response).await;
        assert_eq!(problem["code"], "service_unavailable");
        assert_eq!(problem["detail"], "Read-only maintenance");
        assert!(problem["request_id"].is_string());
    }
    for path in ["/api/v1/loops", "/api/v1/bootstrap"] {
        let response = send(&api.app, api.maya.request("GET", path, None), None).await;
        assert_eq!(response.status(), 200);
    }
    let kept = body_json(send(&api.app, api.maya.request("GET", &path, None), None).await).await;
    assert_eq!(kept["loop"]["name"], "Before maintenance");
    assert_eq!(kept["loop"]["version"], 1);
    api.check(
        api.maya.request(
            "PATCH",
            MAINTENANCE,
            Some(json!({"value": {"read_only": false}})),
        ),
        200,
    )
    .await;
    let response = send(&api.app, create(), None).await;
    assert_eq!(response.status(), 201);
    let response = send(
        &api.app,
        with_header(
            api.maya
                .request("PATCH", &path, Some(json!({"name": "After maintenance"}))),
            "if-match",
            "\"1\"",
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["name"], "After maintenance");
}

fn request(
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
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap()
}

#[tokio::test]
async fn post_queries_read_methods_and_identity_routes_still_work_in_maintenance() {
    // refs:resolve is GET, so exercise the real POST :query route of the widgets fixture.
    let t = app_with(vec![
        support::widgets(),
        support::gadgets(),
        support::widgets_http(),
    ])
    .await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let (cookie, csrf) = login(&t).await;
    let patch = request(
        "PATCH",
        MAINTENANCE,
        &cookie,
        &csrf,
        Some(json!({"value": {"read_only": true}})),
    );
    assert_eq!(send(&app, patch, None).await.status(), 200);
    let query = request(
        "POST",
        "/api/v1/widgets:query",
        &cookie,
        &csrf,
        Some(json!({})),
    );
    let response = send(&app, query, None).await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["items"], json!([]));
    for (method, status) in [("GET", 200), ("HEAD", 200), ("OPTIONS", 405)] {
        let response = send(
            &app,
            request(method, "/api/v1/threads", &cookie, &csrf, None),
            None,
        )
        .await;
        assert_eq!(response.status(), status, "{method}");
    }
    support::sign_in(&app, support::MAYA).await;
    let response = send(
        &app,
        request(
            "POST",
            "/api/v1/auth/token",
            &cookie,
            &csrf,
            Some(json!({})),
        ),
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        400,
        "identity validates the token request"
    );
}
