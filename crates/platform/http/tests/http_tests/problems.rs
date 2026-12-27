//! T4: problem+json errors, the 5xx logging allow-list and the problem pages (plan D4).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::json;
use support::{body_bytes, body_json, capture};
use tower::ServiceExt;
use uuid::Uuid;
use wrapt_core::id::RequestId;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::{DbError, Unavailable};
use wrapt_http::{ApiError, RequestInfo, ResponseResources, problems};

fn info() -> RequestInfo {
    RequestInfo::new(RequestId::new(), "/api/v1/widgets/W-1")
}

#[derive(Debug, thiserror::Error)]
#[error("title {0:?} is too long")]
struct TooLong(String);

impl HasErrorCode for TooLong {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::ValidationFailed
    }
}

/// A failure whose message and source chain carry values that must never leave the process.
#[derive(Debug, thiserror::Error)]
#[error("connect failed for postgres://fx:hunter2-fictional@db.example/x")]
struct Leaky {
    #[source]
    cause: LeakyCause,
}

#[derive(Debug, thiserror::Error)]
#[error("row for Maya Fictional <maya@fictional.example> failed")]
struct LeakyCause;

impl HasErrorCode for Leaky {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Internal
    }
}

#[tokio::test]
async fn from_code_renders_the_exact_problem() {
    let info = info();
    let res = ApiError::from_code(ErrorCode::NotFound).render(&info);
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        res.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/problem+json"
    );
    let body = body_json(res).await;
    assert_eq!(
        body,
        json!({
            "type": "/problems/not_found",
            "title": "Not found",
            "status": 404,
            "code": "not_found",
            "instance": "/api/v1/widgets/W-1",
            "request_id": info.request_id.to_string(),
        })
    );
}

#[tokio::test]
async fn a_4xx_error_displays_as_detail() {
    let res = ApiError::from(TooLong("A".repeat(3))).render(&info());
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = body_json(res).await;
    assert_eq!(body["detail"], "title \"AAA\" is too long");
    assert_eq!(body["code"], "validation_failed");
}

#[tokio::test]
async fn a_5xx_error_hides_its_sources_from_the_response_and_the_logs() {
    let (cap, _guard) = capture();
    let info = info();
    let err = Leaky { cause: LeakyCause };
    let res = ApiError::from(err).render(&info);
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let text = String::from_utf8(body_bytes(res).await.to_vec()).unwrap();
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        body["detail"],
        "An unexpected error occurred; quote the request id."
    );
    assert_eq!(body["request_id"], info.request_id.to_string());
    for secret in ["hunter2", "postgres://", "Maya", "fictional.example"] {
        assert!(!text.contains(secret), "{secret} leaked into the response");
        assert!(
            !cap.text().contains(secret),
            "{secret} leaked into the logs: {}",
            cap.text()
        );
    }
    let events = cap.events();
    let event = events
        .iter()
        .find(|e| e.level == "ERROR")
        .expect("one error event");
    assert_eq!(event.fields["request_id"], info.request_id.to_string());
    assert_eq!(event.fields["code"], "internal");
    assert_eq!(event.fields["status"], "500");
    assert!(event.fields["source_type"].contains("Leaky"), "{event:?}");
    assert!(!event.fields.contains_key("source_message"), "{event:?}");
}

#[tokio::test]
async fn an_allow_listed_source_has_its_message_logged_but_never_returned() {
    let (cap, _guard) = capture();
    let err = DbError::Unavailable {
        reason: Unavailable::PoolTimeout,
        error: sqlx::Error::PoolTimedOut,
    };
    let res = ApiError::from(err).render(&info());
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let text = String::from_utf8(body_bytes(res).await.to_vec()).unwrap();
    assert!(!text.contains("connection"), "{text}");
    let events = cap.events();
    let event = events.iter().find(|e| e.level == "ERROR").expect("logged");
    assert_eq!(
        event.fields["source_message"],
        "the database is unavailable: no connection became available in time"
    );
    assert!(event.fields["source_type"].contains("DbError"));
}

#[tokio::test]
async fn a_version_conflict_carries_the_current_version() {
    let conflict = wrapt_core::VersionConflict {
        expected: 12.try_into().unwrap(),
        actual: 13.try_into().unwrap(),
    };
    let res = ApiError::from(conflict).render(&info());
    assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED);
    let body = body_json(res).await;
    assert_eq!(body["code"], "version_conflict");
    assert_eq!(body["current_version"], 13);

    let wrapped = ApiError::from(DbError::from(conflict)).render(&info());
    assert_eq!(body_json(wrapped).await["current_version"], 13);
}

#[tokio::test]
async fn extra_headers_survive_rendering() {
    let err = ApiError::from_code(ErrorCode::RateLimited)
        .with_header(header::RETRY_AFTER, HeaderValue::from_static("7"))
        .with_header(
            HeaderName::from_static("x-extra"),
            HeaderValue::from_static("1"),
        );
    let res = err.render(&info());
    assert_eq!(res.headers().get(header::RETRY_AFTER).unwrap(), "7");
    assert_eq!(res.headers().get("x-extra").unwrap(), "1");
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn with_extension_and_with_detail_reach_the_body() {
    let err = ApiError::from_code(ErrorCode::UnknownField)
        .with_detail("no such field")
        .with_extension("valid_fields", json!(["title", "status"]));
    let body = body_json(err.render(&info())).await;
    assert_eq!(body["detail"], "no such field");
    assert_eq!(body["valid_fields"], json!(["title", "status"]));
}

#[tokio::test]
async fn with_current_adds_the_entity_and_declares_the_resource() {
    let id = Uuid::now_v7();
    let err = ApiError::from_code(ErrorCode::VersionConflict)
        .with_current(id, json!({"key": "W-1", "title": "Brass hinge"}));
    let res = err.render(&info());
    let declared = res.extensions().get::<ResponseResources>().cloned();
    assert_eq!(declared, Some(ResponseResources(vec![id])));
    let body = body_json(res).await;
    assert_eq!(
        body["current"],
        json!({"key": "W-1", "title": "Brass hinge"})
    );
}

#[tokio::test]
async fn into_response_defers_rendering_to_the_finalizer() {
    let res = ApiError::from_code(ErrorCode::Forbidden).into_response();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(
        wrapt_http::is_unrendered(&res),
        "a handler's error response waits for the problem finalizer"
    );
}

#[test]
fn every_code_has_a_description() {
    for code in ErrorCode::ALL {
        let text = problems::description(*code);
        assert!(text.len() > 20, "{code}: {text:?}");
    }
}

#[tokio::test]
async fn the_problem_index_lists_every_code_with_status_and_anchor() {
    let res = problems::router()
        .oneshot(support::get("/problems"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert_eq!(
        res.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
        "default-src 'none'; frame-ancestors 'none'"
    );
    let html = String::from_utf8(body_bytes(res).await.to_vec()).unwrap();
    assert!(!html.contains("<script"));
    assert!(!html.contains("style="));
    for code in ErrorCode::ALL {
        assert!(
            html.contains(&format!("id=\"{}\"", code.as_str())),
            "{code}"
        );
        assert!(html.contains(&code.status().to_string()), "{code}");
        assert!(html.contains(code.title()), "{code}");
    }
}

#[tokio::test]
async fn a_problem_page_is_html_with_the_csp() {
    let res = problems::router()
        .oneshot(support::get("/problems/version_conflict"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert_eq!(
        res.headers().get(header::CONTENT_SECURITY_POLICY).unwrap(),
        "default-src 'none'; frame-ancestors 'none'"
    );
    let html = String::from_utf8(body_bytes(res).await.to_vec()).unwrap();
    assert!(html.contains("version_conflict"));
    assert!(html.contains("412"));
    assert!(!html.contains("<script"));
}

#[tokio::test]
async fn an_unknown_problem_page_is_a_not_found_problem() {
    let res = problems::router()
        .oneshot(support::get("/problems/nope"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(wrapt_http::is_unrendered(&res));
}
