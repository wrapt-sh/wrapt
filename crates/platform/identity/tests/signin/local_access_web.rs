//! The proven-local rule at the HTTP level (OV1b plan D1, task A2): `GET /auth/options` reports
//! `local`, and `POST /auth/setup/admin` accepts a proven-local request in place of a setup
//! session. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::password::PASSWORD;
use support::web::{Resp, send};
use support::{Fixture, fixture};

const ORIGIN: &str = "http://localhost:5173";
const HOST: &str = "localhost:5173";

/// A request with the given headers from `peer`.
fn request(
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    peer: &str,
    body: Option<&Value>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    let mut req = b
        .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 40_000)));
    req
}

async fn options(router: &Router, headers: &[(&str, &str)], peer: &str) -> Value {
    let r = send(
        router,
        request(Method::GET, "/auth/options", headers, peer, None),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    serde_json::from_str(&r.body).unwrap()
}

async fn env() -> (Fixture, Router) {
    let f = fixture().await;
    let router = f.identity.router();
    (f, router)
}

fn admin_post(headers: &[(&str, &str)], peer: &str) -> Request<Body> {
    let mut all = vec![("content-type", "application/json")];
    all.extend_from_slice(headers);
    request(
        Method::POST,
        "/auth/setup/admin",
        &all,
        peer,
        Some(&json!({
            "email": "ada@wrapt.example", "display_name": "Ada Quill",
            "password": PASSWORD, "preset": "personal"
        })),
    )
}

async fn admins(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system AND role = 'admin'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_loopback_peer_with_the_public_host_is_local() {
    let (_f, router) = env().await;
    let body = options(&router, &[("host", HOST)], "127.0.0.1").await;
    assert_eq!(body["local"], true, "{body}");
    assert_eq!(
        body["local_sign_in"], false,
        "local mode does not exist yet"
    );
    let body = options(&router, &[("host", HOST)], "::1").await;
    assert_eq!(body["local"], true, "{body}");
}

#[tokio::test]
async fn a_non_loopback_peer_is_not_local() {
    let (_f, router) = env().await;
    let body = options(&router, &[("host", HOST)], "192.0.2.10").await;
    assert_eq!(body["local"], false, "{body}");
}

/// The assignment's case: a loopback public origin, a matching `Host` and `Origin`, and a peer
/// that is not on this computer.
#[tokio::test]
async fn a_loopback_origin_does_not_make_a_remote_peer_local() {
    let (f, router) = env().await;
    let headers = [("host", HOST), ("origin", ORIGIN)];
    let body = options(&router, &headers, "192.0.2.10").await;
    assert_eq!(body["local"], false, "{body}");
    let r = send(&router, admin_post(&headers, "192.0.2.10")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(admins(&f).await, 0);
}

#[tokio::test]
async fn a_rebinding_host_or_forwarding_header_is_not_local() {
    let (f, router) = env().await;
    let body = options(&router, &[("host", "evil.example:5173")], "127.0.0.1").await;
    assert_eq!(body["local"], false, "{body}");
    let body = options(
        &router,
        &[("host", HOST), ("x-forwarded-for", "192.0.2.10")],
        "127.0.0.1",
    )
    .await;
    assert_eq!(body["local"], false, "{body}");
    let r = send(
        &router,
        admin_post(
            &[("host", "evil.example:5173"), ("origin", ORIGIN)],
            "127.0.0.1",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(admins(&f).await, 0);
}

#[tokio::test]
async fn a_cross_site_request_is_not_local_and_a_cross_site_post_is_refused() {
    let (f, router) = env().await;
    let body = options(
        &router,
        &[("host", HOST), ("sec-fetch-site", "cross-site")],
        "127.0.0.1",
    )
    .await;
    assert_eq!(body["local"], false, "{body}");
    let r = send(
        &router,
        admin_post(
            &[("host", HOST), ("origin", "https://evil.example")],
            "127.0.0.1",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    let r = send(
        &router,
        admin_post(
            &[
                ("host", HOST),
                ("origin", "null"),
                ("sec-fetch-site", "cross-site"),
            ],
            "127.0.0.1",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(admins(&f).await, 0);
}

#[tokio::test]
async fn a_proven_local_post_needs_the_same_origin_too() {
    let (f, router) = env().await;
    // Proven local (no Origin) but nothing says same origin: refused.
    let r = send(&router, admin_post(&[("host", HOST)], "127.0.0.1")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(admins(&f).await, 0);
}

#[tokio::test]
async fn a_proven_local_post_creates_the_admin_without_a_cookie() {
    let (f, router) = env().await;
    let r: Resp = send(
        &router,
        admin_post(&[("host", HOST), ("origin", ORIGIN)], "127.0.0.1"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.set_cookie("wrapt_session").is_some(), "{r:?}");
    assert_eq!(admins(&f).await, 1);
    // A second post finds an admin: the uniform refusal.
    let r = send(
        &router,
        admin_post(&[("host", HOST), ("origin", ORIGIN)], "127.0.0.1"),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(admins(&f).await, 1);
}
