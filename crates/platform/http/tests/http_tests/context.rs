//! T5 (part): the request context layer: ids, trace, client, operation and the span (plan D5).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use serde_json::{Value, json};
use support::{body_json, capture, get as get_request, header_str, send, wrapt};
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_http::{ApiError, RequestInfo};

fn router() -> Router {
    async fn info(info: RequestInfo) -> axum::Json<Value> {
        axum::Json(json!({
            "request_id": info.request_id.to_string(),
            "correlation_id": info.correlation_id.to_string(),
            "trace_id": info.trace_id,
            "client": info.client,
            "operation": info.operation.0,
            "instance": info.instance(),
        }))
    }
    async fn fail() -> ApiError {
        ApiError::from_code(ErrorCode::Forbidden)
    }
    Router::new()
        .route("/info", get(info))
        .route("/things/{id}/parts/{part}", get(info))
        .route("/fail", get(fail))
}

fn request_with(headers: &[(&str, &str)], path: &str) -> axum::http::Request<axum::body::Body> {
    let mut b = axum::http::Request::builder().uri(path);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

#[tokio::test]
async fn a_valid_request_id_is_echoed_and_used_in_problems() {
    let h = wrapt(router());
    for id in [
        Uuid::parse_str("f47ac10b-58cc-4372-a567-0e02b2c3d479").unwrap(),
        Uuid::now_v7(),
    ] {
        let res = send(
            &h.app,
            request_with(&[("x-request-id", &id.to_string())], "/fail"),
        )
        .await;
        assert_eq!(header_str(&res, "x-request-id"), id.to_string());
        let body = body_json(res).await;
        assert_eq!(body["request_id"], id.to_string());

        let res = send(
            &h.app,
            request_with(&[("x-request-id", &id.to_string())], "/info"),
        )
        .await;
        let body = body_json(res).await;
        assert_eq!(body["request_id"], id.to_string());
        assert_eq!(body["correlation_id"], id.to_string());
    }
}

#[tokio::test]
async fn an_invalid_or_missing_request_id_is_replaced_by_a_fresh_v7() {
    let h = wrapt(router());
    for headers in [
        vec![],
        vec![("x-request-id", "not-a-uuid")],
        vec![("x-request-id", "0194b3c2d5e07a3e8f1c2d3e4f5a6b7c")], // no hyphens
        vec![("x-request-id", "")],
    ] {
        let res = send(&h.app, request_with(&headers, "/info")).await;
        let echoed = header_str(&res, "x-request-id").to_owned();
        let id: Uuid = echoed.parse().unwrap();
        assert_eq!(id.get_version_num(), 7, "{headers:?}");
        let body = body_json(res).await;
        assert_eq!(body["request_id"], echoed);
    }
}

#[tokio::test]
async fn instance_is_the_path_without_the_query() {
    let h = wrapt(router());
    let res = send(&h.app, get_request("/fail?token=fake-secret&x=1")).await;
    let body = body_json(res).await;
    assert_eq!(body["instance"], "/fail");
    assert!(!body.to_string().contains("fake-secret"));
}

#[tokio::test]
async fn operation_is_the_matched_template_or_the_raw_path() {
    let h = wrapt(router());
    let res = send(&h.app, get_request("/things/42/parts/7?x=1")).await;
    let body = body_json(res).await;
    assert_eq!(body["operation"], "/things/{id}/parts/{part}");
    assert_eq!(body["instance"], "/things/42/parts/7");

    let res = send(&h.app, get_request("/nowhere/at/all")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn traceparent_is_recorded_on_the_span_and_malformed_is_ignored() {
    let (cap, _guard) = capture();
    let h = wrapt(router());
    let trace = "0af7651916cd43dd8448eb211c80319c";
    let res = send(
        &h.app,
        request_with(
            &[("traceparent", &format!("00-{trace}-b7ad6b7169203331-01"))],
            "/info",
        ),
    )
    .await;
    assert_eq!(body_json(res).await["trace_id"], trace);
    let spans: Vec<_> = cap
        .spans()
        .into_iter()
        .filter(|s| s.name == "http.request")
        .collect();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].fields["trace_id"], trace);

    let res = send(
        &h.app,
        request_with(
            &[("traceparent", "00-garbage-b7ad6b7169203331-01")],
            "/info",
        ),
    )
    .await;
    assert_eq!(body_json(res).await["trace_id"], Value::Null);
    let spans: Vec<_> = cap
        .spans()
        .into_iter()
        .filter(|s| s.name == "http.request")
        .collect();
    assert_eq!(spans.len(), 2);
    let with_trace = spans
        .iter()
        .filter(|s| s.fields.get("trace_id").is_some_and(|t| t == trace))
        .count();
    assert_eq!(
        with_trace, 1,
        "only the valid traceparent is recorded: {spans:?}"
    );
}

#[tokio::test]
async fn wrapt_client_is_recorded_and_an_overlong_one_dropped() {
    let (cap, _guard) = capture();
    let h = wrapt(router());
    let res = send(
        &h.app,
        request_with(&[("harness-client", "wrapt-cli/1.2.0")], "/info"),
    )
    .await;
    assert_eq!(body_json(res).await["client"], "wrapt-cli/1.2.0");
    assert!(cap.spans().iter().any(|s| {
        s.fields
            .get("client")
            .is_some_and(|c| c == "wrapt-cli/1.2.0")
    }));

    let long = "c".repeat(65);
    let res = send(&h.app, request_with(&[("harness-client", &long)], "/info")).await;
    assert_eq!(body_json(res).await["client"], Value::Null);
}

#[tokio::test]
async fn the_span_records_method_operation_status_and_latency_but_no_query() {
    let (cap, _guard) = capture();
    let h = wrapt(router());
    let res = send(&h.app, get_request("/things/42/parts/7?title=Brass+hinge")).await;
    assert_eq!(res.status(), StatusCode::OK);
    let spans = cap.spans();
    let span = spans.iter().find(|s| s.name == "http.request").unwrap();
    assert_eq!(span.fields["method"], "GET");
    assert_eq!(span.fields["operation"], "/things/{id}/parts/{part}");
    assert_eq!(span.fields["status"], "200");
    assert!(span.fields.contains_key("latency_ms"));
    assert!(
        !cap.text().contains("Brass"),
        "query values never reach telemetry"
    );
    assert!(
        !cap.text().contains("/42/"),
        "the raw path never reaches the span"
    );
}

const SECRET_PATH: &str = "/api/v1/users/secret.person@wrapt.example/tok-fake-4f9a1c";

fn assert_no_raw_path(cap: &support::Capture) {
    let text = cap.text();
    for needle in [
        "secret.person",
        "wrapt.example/",
        "tok-fake",
        "__wrapt_action__",
    ] {
        assert!(!text.contains(needle), "{needle} reached telemetry: {text}");
    }
}

#[tokio::test]
async fn an_unmatched_path_reports_a_fixed_operation_and_leaks_nothing_to_telemetry() {
    let (cap, _guard) = capture();
    let h = wrapt(router());
    for path in [
        SECRET_PATH,
        "/w/secret.person@wrapt.example/__wrapt_action__/tok-fake-4f9a1c",
        "/__wrapt_action__/tok-fake-4f9a1c",
    ] {
        let res = send(&h.app, get_request(path)).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let spans = cap.spans();
    let requests: Vec<_> = spans.iter().filter(|s| s.name == "http.request").collect();
    assert_eq!(requests.len(), 3);
    for span in requests {
        assert_eq!(span.fields["operation"], wrapt_http::UNMATCHED_OPERATION);
    }
    assert_no_raw_path(&cap);
}

#[tokio::test]
async fn a_405_on_a_matched_path_reports_its_template_not_the_raw_path() {
    let (cap, _guard) = capture();
    let h = wrapt(router());
    let res = send(
        &h.app,
        support::json_request(
            "POST",
            "/things/secret.person@wrapt.example/parts/7",
            &json!({}),
        ),
    )
    .await;
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    let spans = cap.spans();
    let span = spans.iter().find(|s| s.name == "http.request").unwrap();
    assert_eq!(span.fields["operation"], "/things/{id}/parts/{part}");
    assert_no_raw_path(&cap);
}

#[tokio::test]
async fn request_info_for_an_unmatched_path_carries_the_label_but_keeps_the_instance() {
    let h = wrapt(router());
    let res = send(&h.app, get_request(SECRET_PATH)).await;
    let body = body_json(res).await;
    assert_eq!(body["instance"], SECRET_PATH);
}
