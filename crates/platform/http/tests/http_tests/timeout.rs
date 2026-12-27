//! Per-route handler timeouts (`HttpContext::with_route_timeout`, KR10b D16).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::time::Duration;

use axum::Router;
use axum::routing::get;
use serde_json::{Value, json};
use support::{Wrapt, assert_problem, authenticated, body_json, config, send, wrapt_cx};
use wrapt_core::principal::PrincipalKind;
use wrapt_http::Ctx;
use wrapt_http::testing::StaticAuthenticator;

const SESSION: &str = "fake-session-alice";
const COOKIE: &str = "__Host-workplace_session=fake-session-alice";

/// A handler that sleeps 3 s and reports how long its context allows.
async fn slow(ctx: Ctx) -> axum::Json<Value> {
    tokio::time::sleep(Duration::from_secs(3)).await;
    let window = ctx
        .deadline()
        .map(|d| d.as_jiff().duration_since(ctx.now().as_jiff()).as_millis());
    axum::Json(json!({"window_ms": window.map(|w| i64::try_from(w).unwrap())}))
}

fn app() -> Wrapt {
    let router = Router::new()
        .route("/mcp", get(slow))
        .route("/mcp/x", get(slow))
        .route("/mcpx", get(slow))
        .route("/other", get(slow));
    let mut cfg = config();
    cfg.handler_timeout_ms = 1_000;
    let auth =
        StaticAuthenticator::new().with_session(SESSION, authenticated(PrincipalKind::Session));
    wrapt_cx(router, &wrapt_http::RouteTable::new(), cfg, auth, |cx| {
        cx.with_route_timeout("/mcp", Duration::from_secs(60))
    })
}

async fn get_path(h: &Wrapt, path: &str) -> axum::response::Response {
    send(
        &h.app,
        axum::http::Request::builder()
            .uri(path)
            .header("cookie", COOKIE)
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
}

#[tokio::test(start_paused = true)]
async fn a_prefixed_route_keeps_its_longer_limit_and_deadline() {
    let h = app();
    for path in ["/mcp", "/mcp/x"] {
        let res = get_path(&h, path).await;
        assert_eq!(res.status(), 200, "{path}");
        assert_eq!(body_json(res).await["window_ms"], 60_000, "{path}");
    }
}

#[tokio::test(start_paused = true)]
async fn other_routes_keep_the_default_limit() {
    let h = app();
    let res = get_path(&h, "/other").await;
    assert_problem(503, "service_unavailable", &res);
}

#[tokio::test(start_paused = true)]
async fn the_prefix_match_is_by_path_segment() {
    let h = app();
    let res = get_path(&h, "/mcpx").await;
    assert_problem(503, "service_unavailable", &res);
}

#[tokio::test]
async fn the_ctx_deadline_follows_the_default_elsewhere() {
    async fn window(ctx: Ctx) -> axum::Json<Value> {
        let d = ctx
            .deadline()
            .unwrap()
            .as_jiff()
            .duration_since(ctx.now().as_jiff());
        axum::Json(json!({"window_ms": i64::try_from(d.as_millis()).unwrap()}))
    }
    let router = Router::new()
        .route("/other", get(window))
        .route("/mcp", get(window));
    let mut cfg = config();
    cfg.handler_timeout_ms = 1_000;
    let auth =
        StaticAuthenticator::new().with_session(SESSION, authenticated(PrincipalKind::Session));
    let h = wrapt_cx(router, &wrapt_http::RouteTable::new(), cfg, auth, |cx| {
        cx.with_route_timeout("/mcp", Duration::from_secs(60))
    });
    let res = get_path(&h, "/other").await;
    assert_eq!(body_json(res).await["window_ms"], 1_000);
    let res = get_path(&h, "/mcp").await;
    assert_eq!(body_json(res).await["window_ms"], 60_000);
}
