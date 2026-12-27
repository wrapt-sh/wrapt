//! Helpers for the magic-link tests (OS6i): a recording notifier, a fixture with the method
//! enabled through the registry, and requests as the SPA and the pages make them.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use futures_core::future::BoxFuture;
use http::{Method, Request};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_identity::{MagicLinkNotice, MagicLinkNotifier, ProviderKind};

use super::password::{ORIGIN, client};
use super::{Fixture, MAYA, admin_cx, base_config, fixture_with, seeds};

/// The browser-binding cookie on the loopback origin.
pub const COOKIE: &str = "wrapt_magic";
/// A well-formed cookie value (32 bytes, base64url) a test can present.
pub const BROWSER_A: &str = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE";
pub const BROWSER_B: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI";

/// Remembers every notice it is given: the link id, the address and the link.
#[derive(Default)]
pub struct Fake {
    pub sent: Mutex<Vec<(Uuid, String, String)>>,
}

impl MagicLinkNotifier for Fake {
    fn notify<'a>(&'a self, notice: &'a MagicLinkNotice) -> BoxFuture<'a, ()> {
        self.sent
            .lock()
            .unwrap()
            .push((notice.link_id, notice.to.clone(), notice.link.clone()));
        Box::pin(async {})
    }
}

impl Fake {
    /// The notices delivered so far, waiting (bounded) for `count`: the delivery runs after the
    /// answer, so a request never waits for the mail.
    pub async fn links(&self, count: usize) -> Vec<(Uuid, String, String)> {
        for _ in 0..200 {
            if self.sent.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.sent.lock().unwrap().clone()
    }

    pub async fn nothing_more(&self, count: usize) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(self.sent.lock().unwrap().len(), count, "an unexpected mail");
    }
}

/// The token of a link: `<origin>/auth/magic-link/confirm#token=wpm_...`.
pub fn token_of(link: &str) -> String {
    let (path, fragment) = link.split_once('#').expect("a fragment");
    assert!(
        path.ends_with("/auth/magic-link/confirm") && !path.contains('?'),
        "{link}"
    );
    let token = fragment.strip_prefix("token=").expect("token=");
    assert!(token.starts_with("wpm_"), "{token}");
    token.to_owned()
}

pub fn sha(text: &str) -> Vec<u8> {
    Sha256::digest(text.as_bytes()).to_vec()
}

/// Enables the registry row as an admin (the notifier must be installed first).
pub async fn enable(f: &Fixture) {
    let admin = admin_cx(f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let id = list
        .iter()
        .find(|p| p.kind == ProviderKind::MagicLink)
        .and_then(|p| p.id)
        .expect("the magic-link entry has an id");
    f.identity
        .set_auth_provider_enabled(&admin, id, true, None)
        .await
        .unwrap();
}

/// Turns password sign-in on, so turning the email link off leaves a way in (the instance guard
/// of OS6g-2 refuses to remove the last one).
pub async fn keep_a_way_in(f: &Fixture) {
    let admin = admin_cx(f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let id = list
        .iter()
        .find(|p| p.kind == ProviderKind::Password)
        .and_then(|p| p.id)
        .expect("the password entry has an id");
    f.identity
        .set_auth_provider_enabled(&admin, id, true, None)
        .await
        .unwrap();
}

/// A fixture with Maya, Tom and Zoe, a recording notifier and the method enabled.
pub async fn magic_env() -> (Fixture, Router, Arc<Fake>) {
    let f = fixture_with(base_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let fake = Arc::new(Fake::default());
    f.identity.set_magic_link_notifier(fake.clone());
    enable(&f).await;
    f.sink.take();
    let router = f.identity.router();
    (f, router, fake)
}

pub fn post(
    uri: &str,
    body: &Value,
    origin: Option<&str>,
    cookie: Option<&str>,
    ip: u8,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin {
        b = b.header(http::header::ORIGIN, origin);
    }
    if let Some(cookie) = cookie {
        b = b.header(http::header::COOKIE, cookie);
    }
    let mut req = b.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(client(ip));
    req
}

pub fn request_link(email: &str, cookie: Option<&str>, ip: u8) -> Request<Body> {
    post(
        "/auth/magic-link/request",
        &json!({"email": email}),
        Some(ORIGIN),
        cookie,
        ip,
    )
}

pub fn request_link_return(email: &str, ret: &str, cookie: Option<&str>) -> Request<Body> {
    post(
        "/auth/magic-link/request",
        &json!({"email": email, "return": ret}),
        Some(ORIGIN),
        cookie,
        3,
    )
}

pub fn confirm(token: &str, cookie: Option<&str>, ip: u8) -> Request<Body> {
    post(
        "/auth/magic-link/confirm",
        &json!({"token": token}),
        Some(ORIGIN),
        cookie,
        ip,
    )
}

/// The `Cookie` header value presenting `value` as the binding cookie.
pub fn binding(value: &str) -> String {
    format!("{COOKIE}={value}")
}

/// A session of `user` started with `method`: the `Cookie` pair and the CSRF token.
pub async fn session_of(
    f: &Fixture,
    user: wrapt_core::id::UserId,
    method: wrapt_identity::SignInMethod,
) -> (String, String) {
    let started = f
        .identity
        .start_session(wrapt_identity::StartSession::new(user, method))
        .await
        .unwrap();
    (
        started.set_cookie.split(';').next().unwrap().to_owned(),
        started.info.csrf_token,
    )
}

/// `POST /auth/magic-link/step-up` (OS6g-5): the cookie header value (the session, optionally with
/// the binding cookie), the CSRF token as the header, the origin and a JSON body.
pub fn step_up(
    cookie: Option<&str>,
    csrf: Option<&str>,
    origin: Option<&str>,
    body: &Value,
    ip: u8,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri("/auth/magic-link/step-up")
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin {
        b = b.header(http::header::ORIGIN, origin);
    }
    if let Some(cookie) = cookie {
        b = b.header(http::header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        b = b.header("x-csrf-token", csrf);
    }
    let mut req = b.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(client(ip));
    req
}
