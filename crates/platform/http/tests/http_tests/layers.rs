//! T5: the standard layer stack (plan D6).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::convert::Infallible;
use std::io::Read as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde_json::{Value, json};
use support::{
    assert_problem, authenticated, body_bytes, body_json, config, get as get_request, header_str,
    send, wrapt, wrapt_with,
};
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{ApiError, Ctx};

#[derive(Clone, Default)]
struct Counter(Arc<AtomicUsize>);

fn router(counter: &Counter) -> Router {
    async fn forbidden() -> ApiError {
        ApiError::from_code(ErrorCode::Forbidden)
    }
    async fn limited() -> ApiError {
        ApiError::from_code(ErrorCode::RateLimited)
            .with_header(header::RETRY_AFTER, HeaderValue::from_static("3"))
    }
    async fn who(_ctx: Ctx) -> &'static str {
        "ok"
    }
    async fn boom() -> &'static str {
        panic!("a fictional failure with Maya's email maya@fictional.example");
    }
    async fn sleepy() -> &'static str {
        tokio::time::sleep(Duration::from_secs(5)).await;
        "late"
    }
    async fn big() -> axum::Json<Value> {
        axum::Json(json!({"text": "x".repeat(2048)}))
    }
    async fn small() -> axum::Json<Value> {
        axum::Json(json!({"text": "y".repeat(400)}))
    }
    async fn many_errors() -> ApiError {
        let errors = (0..30)
            .map(|i| {
                FieldError::new(
                    format!("/items/{i}/title"),
                    "too_short",
                    format!("item {i} is too short"),
                )
            })
            .collect();
        ApiError::new(Problem::new(ErrorCode::ValidationFailed).detail("30 fields are invalid"))
            .with_errors(errors)
    }
    async fn cached() -> impl IntoResponse {
        ([(header::CACHE_CONTROL, "private, max-age=60")], "cached")
    }
    async fn not_modified() -> impl IntoResponse {
        (StatusCode::NOT_MODIFIED, [(header::ETAG, "\"7\"")])
    }
    async fn count(State(c): State<Counter>, body: Bytes) -> String {
        c.0.fetch_add(1, Ordering::SeqCst);
        body.len().to_string()
    }
    Router::new()
        .route("/forbidden", get(forbidden))
        .route("/limited", get(limited))
        .route("/who", get(who))
        .route("/boom", get(boom))
        .route("/sleepy", get(sleepy))
        .route("/big", get(big))
        .route("/small", get(small))
        .route("/many-errors", get(many_errors))
        .route("/cached", get(cached))
        .route("/not-modified", get(not_modified))
        .route("/count", post(count).patch(count))
        .with_state(counter.clone())
}

fn accepting(path: &str, encoding: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::ACCEPT_ENCODING, encoding)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn every_problem_source_carries_the_request_id_without_the_late_fallback() {
    // The wrapt makes the request-context layer panic on a problem nobody rendered, so a
    // pass proves the finalizer and the layers render every problem themselves.
    let h = wrapt(router(&Counter::default()));

    let cases: Vec<(&str, Request<Body>, u16, &str)> = vec![
        ("handler error", get_request("/forbidden"), 403, "forbidden"),
        ("handler 429", get_request("/limited"), 429, "rate_limited"),
        ("extractor 401", get_request("/who"), 401, "unauthenticated"),
        ("fallback 404", get_request("/nowhere"), 404, "not_found"),
        (
            "method 405",
            Request::builder()
                .method("DELETE")
                .uri("/forbidden")
                .body(Body::empty())
                .unwrap(),
            405,
            "method_not_allowed",
        ),
        ("panic 500", get_request("/boom"), 500, "internal"),
    ];
    for (name, req, status, code) in cases {
        let res = send(&h.app, req).await;
        assert_problem(status, code, &res);
        let request_id = header_str(&res, "x-request-id").to_owned();
        let body = body_json(res).await;
        assert_eq!(body["code"], code, "{name}");
        assert_eq!(body["request_id"], request_id, "{name}");
        assert!(
            body["instance"].as_str().unwrap().starts_with('/'),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_405_lists_the_allowed_methods_and_a_panic_leaks_nothing() {
    let (cap, _guard) = support::capture();
    let h = wrapt(router(&Counter::default()));
    let res = send(
        &h.app,
        Request::builder()
            .method("PUT")
            .uri("/count")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    let allow = header_str(&res, "allow").to_owned();
    assert!(allow.contains("POST") && allow.contains("PATCH"), "{allow}");
    assert_problem(405, "method_not_allowed", &res);

    let res = send(&h.app, get_request("/boom")).await;
    let text = String::from_utf8(body_bytes(res).await.to_vec()).unwrap();
    assert!(
        !text.contains("Maya") && !text.contains("fictional.example"),
        "{text}"
    );
    assert!(
        !cap.text().contains("Maya"),
        "the panic payload is never logged"
    );
}

#[tokio::test]
async fn a_layer_problem_is_rendered_with_the_request_id() {
    // A cookie-session POST without the CSRF headers: the authentication layer answers.
    let auth = StaticAuthenticator::new()
        .with_session("fake-session-alice", authenticated(PrincipalKind::Session));
    let h = wrapt_with(router(&Counter::default()), config(), auth);
    let res = send(
        &h.app,
        Request::builder()
            .method("POST")
            .uri("/count")
            .header(
                header::COOKIE,
                "__Host-workplace_session=fake-session-alice",
            )
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_problem(403, "forbidden", &res);
    let rid = header_str(&res, "x-request-id").to_owned();
    assert_eq!(body_json(res).await["request_id"], rid);
}

#[tokio::test]
async fn a_large_problem_is_compressed_whole() {
    let h = wrapt(router(&Counter::default()));
    let res = send(&h.app, accepting("/many-errors", "gzip")).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(header_str(&res, "content-encoding"), "gzip");
    let rid = header_str(&res, "x-request-id").to_owned();
    let bytes = body_bytes(res).await;
    let mut text = String::new();
    flate2::read::GzDecoder::new(&bytes[..])
        .read_to_string(&mut text)
        .unwrap();
    assert!(text.len() > 1024, "{} bytes", text.len());
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["request_id"], rid);
    assert_eq!(body["errors"].as_array().unwrap().len(), 30);
}

#[tokio::test]
async fn compression_applies_above_the_threshold_only() {
    let h = wrapt(router(&Counter::default()));
    let res = send(&h.app, accepting("/big", "gzip")).await;
    assert_eq!(header_str(&res, "content-encoding"), "gzip");
    let res = send(&h.app, accepting("/big", "br")).await;
    assert_eq!(header_str(&res, "content-encoding"), "br");
    let res = send(&h.app, accepting("/small", "gzip, br")).await;
    assert!(res.headers().get("content-encoding").is_none());
    let res = send(&h.app, get_request("/big")).await;
    assert!(res.headers().get("content-encoding").is_none());
}

#[tokio::test]
async fn security_headers_are_on_every_response() {
    let h = wrapt(router(&Counter::default()));
    for path in ["/small", "/forbidden", "/nowhere", "/not-modified"] {
        let res = send(&h.app, get_request(path)).await;
        assert_eq!(
            header_str(&res, "x-content-type-options"),
            "nosniff",
            "{path}"
        );
        assert_eq!(
            header_str(&res, "content-security-policy"),
            "default-src 'none'; frame-ancestors 'none'",
            "{path}"
        );
        assert_eq!(
            header_str(&res, "cross-origin-resource-policy"),
            "same-origin",
            "{path}"
        );
        assert_eq!(header_str(&res, "referrer-policy"), "no-referrer", "{path}");
        assert!(
            res.headers().get("strict-transport-security").is_none(),
            "{path}"
        );
    }
    let res = send(&h.app, get_request("/not-modified")).await;
    assert_eq!(res.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(header_str(&res, "etag"), "\"7\"");
}

#[tokio::test]
async fn cache_control_defaults_to_no_store_and_a_handlers_value_wins() {
    let h = wrapt(router(&Counter::default()));
    let res = send(&h.app, get_request("/small")).await;
    assert_eq!(header_str(&res, "cache-control"), "no-store");
    let res = send(&h.app, get_request("/forbidden")).await;
    assert_eq!(header_str(&res, "cache-control"), "no-store");
    let res = send(&h.app, get_request("/cached")).await;
    assert_eq!(header_str(&res, "cache-control"), "private, max-age=60");
}

#[tokio::test]
async fn hsts_is_sent_only_when_configured() {
    let mut cfg = config();
    cfg.hsts = true;
    let h = wrapt_with(router(&Counter::default()), cfg, StaticAuthenticator::new());
    let res = send(&h.app, get_request("/small")).await;
    assert!(header_str(&res, "strict-transport-security").starts_with("max-age="));
    let res = send(&h.app, get_request("/forbidden")).await;
    assert!(res.headers().contains_key("strict-transport-security"));
}

fn chunked(total: usize, chunk: usize) -> Body {
    let chunks = total.div_ceil(chunk);
    let stream = futures_util::stream::iter(
        (0..chunks).map(move |_| Ok::<_, Infallible>(Bytes::from(vec![b'a'; chunk]))),
    );
    Body::from_stream(stream)
}

#[tokio::test]
async fn a_body_over_the_limit_is_a_413_problem_and_never_reaches_the_handler() {
    let counter = Counter::default();
    let h = wrapt(router(&counter));
    let over = 1024 * 1024 + 1;

    for method in ["POST", "PATCH"] {
        // Declared Content-Length: refused before reading.
        let res = send(
            &h.app,
            Request::builder()
                .method(method)
                .uri("/count")
                .header(header::CONTENT_LENGTH, over.to_string())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(vec![b'a'; over]))
                .unwrap(),
        )
        .await;
        assert_problem(413, "payload_too_large", &res);
        assert_eq!(body_json(res).await["code"], "payload_too_large");

        // Chunked, no Content-Length: the bounded body stops the reader.
        let res = send(
            &h.app,
            Request::builder()
                .method(method)
                .uri("/count")
                .header(header::CONTENT_TYPE, "application/json")
                .body(chunked(over + 4096, 64 * 1024))
                .unwrap(),
        )
        .await;
        assert_problem(413, "payload_too_large", &res);
        let rid = header_str(&res, "x-request-id").to_owned();
        assert_eq!(body_json(res).await["request_id"], rid);
    }
    assert_eq!(counter.0.load(Ordering::SeqCst), 0, "the handler never ran");

    // A body exactly at the limit passes.
    let res = send(
        &h.app,
        Request::builder()
            .method("POST")
            .uri("/count")
            .body(Body::from(vec![b'a'; 1024 * 1024]))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_handler_past_the_timeout_is_a_503_problem() {
    let mut cfg = config();
    cfg.handler_timeout_ms = 50;
    let h = wrapt_with(router(&Counter::default()), cfg, StaticAuthenticator::new());
    let res = send(&h.app, get_request("/sleepy")).await;
    assert_problem(503, "service_unavailable", &res);
    assert!(res.headers().get(header::RETRY_AFTER).is_none());
    let rid = header_str(&res, "x-request-id").to_owned();
    let body = body_json(res).await;
    assert_eq!(body["request_id"], rid);
}
