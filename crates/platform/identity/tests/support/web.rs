//! Helpers for driving the `/auth/*` router with `tower::ServiceExt::oneshot`.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::Router;
use axum::body::Body;
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use url::Url;
use wrapt_config::Secret;
use wrapt_identity::{GoogleConfig, IdentityConfig};

use super::fake_issuer::{CLIENT_ID, CLIENT_SECRET, FakeIssuer};
use super::{Fixture, base_config, dev_env, fixture_with, https_config};

/// A response, read to the end.
#[derive(Debug)]
pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Resp {
    pub fn location(&self) -> &str {
        self.headers
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_else(|| panic!("no Location header on {self:?}"))
    }

    pub fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(http::header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect()
    }

    /// The `Set-Cookie` value of the cookie called `name`.
    pub fn set_cookie(&self, name: &str) -> Option<String> {
        self.set_cookies()
            .into_iter()
            .find(|c| c.starts_with(&format!("{name}=")))
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_else(|| panic!("no {name} header on {self:?}"))
    }
}

pub async fn send(router: &Router, req: Request<Body>) -> Resp {
    let resp = router.clone().oneshot(req).await.unwrap();
    let (parts, body) = resp.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    Resp {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// A GET with the given `Cookie` header value.
pub fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(Method::GET).uri(uri);
    if let Some(c) = cookie {
        b = b.header(http::header::COOKIE, c);
    }
    b.body(Body::empty()).unwrap()
}

/// A urlencoded POST. `extra` are further headers.
pub fn post_form(uri: &str, fields: &[(&str, &str)], extra: &[(&str, &str)]) -> Request<Body> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    let mut b = Request::builder().method(Method::POST).uri(uri).header(
        http::header::CONTENT_TYPE,
        "application/x-www-form-urlencoded",
    );
    for (k, v) in extra {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

/// The `name=value` pairs of several `Set-Cookie` values as one `Cookie` header value.
pub fn cookie_header(set_cookies: &[String]) -> String {
    set_cookies
        .iter()
        .map(|c| c.split(';').next().unwrap().to_owned())
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn google_config(origin: &str, issuer: &FakeIssuer) -> IdentityConfig {
    let mut c = if origin.starts_with("https") {
        https_config()
    } else {
        base_config()
    };
    c.public_origin = Url::parse(origin).unwrap();
    c.google = GoogleConfig {
        client_id: CLIENT_ID.to_owned(),
        client_secret: Secret::new(CLIENT_SECRET),
        issuer_url: issuer.url(),
    };
    c
}

/// A fixture with the fake issuer and Google sign-in on.
pub struct GoogleEnv {
    pub f: Fixture,
    pub issuer: FakeIssuer,
    pub router: Router,
}

pub async fn google_env(origin: &str) -> GoogleEnv {
    let issuer = FakeIssuer::start().await;
    let f = fixture_with(google_config(origin, &issuer), vec![]).await;
    let router = f.identity.router();
    GoogleEnv { f, issuer, router }
}

/// A fixture whose public origin is `origin`, with no sign-in method enabled.
pub async fn origin_env(origin: &str) -> (Fixture, Router) {
    let mut c = base_config();
    c.public_origin = Url::parse(origin).unwrap();
    let f = fixture_with(c, vec![]).await;
    let router = f.identity.router();
    (f, router)
}

/// A fixture with no sign-in method enabled.
pub async fn bare_env() -> (Fixture, Router) {
    let f = fixture_with(base_config(), vec![]).await;
    let router = f.identity.router();
    (f, router)
}

pub fn unused() {
    let _ = dev_env();
}

/// The `name` attribute of the first `Set-Cookie` attribute list, lowercased attributes.
pub fn attrs(set_cookie: &str) -> Vec<String> {
    set_cookie
        .split(';')
        .skip(1)
        .map(|a| a.trim().to_owned())
        .collect()
}

/// The value of the query parameter `name` in `location`, parsed against `base`.
pub fn query_param(location: &str, name: &str) -> Option<String> {
    let url = Url::parse("http://base.example")
        .unwrap()
        .join(location)
        .unwrap();
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

/// A JSON POST from the app's own origin (`Origin` set to `origin`), with optional cookies.
pub fn post_json(uri: &str, body: &str, origin: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::ORIGIN, origin);
    if let Some(c) = cookie {
        b = b.header(http::header::COOKIE, c);
    }
    b.body(Body::from(body.to_owned())).unwrap()
}

/// [`google_env`] with the fake issuer's default person (`ada@wrapt.example`) already a member:
/// sign-in is invite-only (ADR-0109), so tests of the sign-in mechanics use someone who may
/// sign in.
pub async fn google_env_with_ada(origin: &str) -> GoogleEnv {
    let env = google_env(origin).await;
    env.f
        .identity
        .seed_users(&[wrapt_identity::SeedUser {
            id: wrapt_core::id::UserId::new(),
            email: "ada@wrapt.example",
            handle: "@ada",
            display_name: "Ada Fictional",
            role: wrapt_core::principal::Role::Member,
        }])
        .await
        .unwrap();
    env.f.sink.take();
    env
}

/// The SPA shell the composition root installs when a web directory is configured (OS6g).
pub struct StubShell;

pub const SHELL_BODY: &str = "<!doctype html><title>spa</title>";

impl wrapt_identity::SpaShell for StubShell {
    fn index(&self) -> futures_core::future::BoxFuture<'_, Option<axum::response::Response>> {
        Box::pin(async {
            let mut response = axum::response::Response::new(Body::from(SHELL_BODY));
            response.headers_mut().insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("text/html; charset=utf-8"),
            );
            response.headers_mut().insert(
                http::header::CONTENT_SECURITY_POLICY,
                http::HeaderValue::from_static("default-src 'self'"),
            );
            Some(response)
        })
    }
}

pub fn shell() -> std::sync::Arc<StubShell> {
    std::sync::Arc::new(StubShell)
}
