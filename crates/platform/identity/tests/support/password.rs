//! Helpers for the password sign-in tests: an enabled configuration, a fixture with seeded people,
//! stored credentials, and requests as the sign-in page and the SPA make them.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use http::{Method, Request};
use sqlx::query;
use wrapt_core::id::UserId;
use wrapt_identity::{IdentityConfig, PasswordConfig};

use super::web::{Resp, send};
use super::{Fixture, MAYA, TOM, base_config, fixture_with, seeds};

pub const ORIGIN: &str = "http://localhost:5173";
pub const TOM_EMAIL: &str = "tom@wrapt.example";
pub const MAYA_EMAIL: &str = "maya@wrapt.example";
pub const PASSWORD: &str = "plum-orbit-7q-lantern";
pub const NEW_PASSWORD: &str = "velvet-harbor-58-quartz";

pub fn password_config() -> IdentityConfig {
    let mut c = base_config();
    c.password = PasswordConfig {
        enabled: true,
        ..PasswordConfig::default()
    };
    c
}

/// A fixture with password sign-in on, Maya (admin) and Tom (member) seeded, and `PASSWORD` set
/// for both.
pub async fn password_env() -> (Fixture, Router) {
    let f = fixture_with(password_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    store_password(&f, TOM, PASSWORD).await;
    store_password(&f, MAYA, PASSWORD).await;
    let router = f.identity.router();
    (f, router)
}

/// Writes a credential for `user` straight into the table (version 1).
pub async fn store_password(f: &Fixture, user: UserId, password: &str) {
    let hash = f.identity.password_hasher().hash(password).await.unwrap();
    store_hash(f, user, &hash).await;
}

pub async fn store_hash(f: &Fixture, user: UserId, hash: &str) {
    query(
        "INSERT INTO identity.credential (user_id, kind, hash, version, created_at) \
         VALUES ($1, 'password', $2, 1, now()) \
         ON CONFLICT (user_id, kind) DO UPDATE SET hash = $2, version = 1",
    )
    .bind(user.as_uuid())
    .bind(hash)
    .execute(f.test.admin())
    .await
    .unwrap();
}

pub fn client(last: u8) -> ConnectInfo<SocketAddr> {
    ConnectInfo(SocketAddr::from(([192, 0, 2, last], 40_000)))
}

/// A form POST of the sign-in page from `ip`.
pub fn sign_in_form(email: &str, password: &str, ip: u8) -> Request<Body> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("email", email),
            ("password", password),
            ("return", "/tasks"),
        ])
        .finish();
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/auth/password/sign-in")
        .header(
            http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(http::header::ORIGIN, ORIGIN)
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut().insert(client(ip));
    req
}

/// A JSON POST of the SPA, from `ip`.
pub fn sign_in_json(email: &str, password: &str, ip: u8) -> Request<Body> {
    let body = serde_json::json!({"email": email, "password": password, "return": "/tasks"});
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/auth/password/sign-in")
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::ORIGIN, ORIGIN)
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(client(ip));
    req
}

/// A JSON step-up POST with a session cookie pair and CSRF token.
pub fn step_up_json(
    password: &str,
    cookie: &str,
    csrf: Option<&str>,
    origin: Option<&str>,
) -> Request<Body> {
    let body = serde_json::json!({"password": password, "return": "/settings"});
    let mut b = Request::builder()
        .method(Method::POST)
        .uri("/auth/password/step-up")
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::COOKIE, cookie);
    if let Some(csrf) = csrf {
        b = b.header("x-csrf-token", csrf);
    }
    if let Some(origin) = origin {
        b = b.header(http::header::ORIGIN, origin);
    }
    let mut req = b.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(client(9));
    req
}

/// Signs `email` in through the JSON route and returns the session cookie pair.
pub async fn sign_in_cookie(router: &Router, email: &str, password: &str) -> (Resp, String) {
    let r = send(router, sign_in_json(email, password, 7)).await;
    let cookie = r
        .set_cookie("wrapt_session")
        .map(|c| c.split(';').next().unwrap().to_owned())
        .unwrap_or_default();
    (r, cookie)
}

pub async fn user_count(f: &Fixture, table: &str) -> i64 {
    let sql = match table {
        "identity.session" => "SELECT count(*) FROM identity.session",
        "identity.pat" => "SELECT count(*) FROM identity.pat",
        "identity.credential" => "SELECT count(*) FROM identity.credential",
        _ => panic!("add {table} to user_count"),
    };
    sqlx::query_scalar(sql)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}
