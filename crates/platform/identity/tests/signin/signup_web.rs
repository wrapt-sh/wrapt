//! The sign-up routes (OS6d T3): `POST /auth/signup/request`, `GET` and `POST
//! /auth/signup/confirm`. Origin checks that consume nothing, uniform answers, the fragment page,
//! JSON and form bodies. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use futures_core::future::BoxFuture;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::password::{ORIGIN, client, password_env};
use support::web::{Resp, get, send};
use support::{Fixture, MAYA, admin_cx};
use wrapt_core::principal::Role;
use wrapt_identity::{SignupMode, SignupNotice, SignupNotifier, UpdateSignupPolicy};

const NEW: &str = "lena@mail.example";
const GOOD: &str = "velvet-harbor-58-quartz";

#[derive(Default)]
struct Mailer {
    sent: Mutex<Vec<String>>,
}

impl SignupNotifier for Mailer {
    fn notify<'a>(&'a self, notice: &'a SignupNotice) -> BoxFuture<'a, ()> {
        self.sent.lock().unwrap().push(notice.link.clone());
        Box::pin(async {})
    }
}

impl Mailer {
    async fn link(&self, count: usize) -> String {
        for _ in 0..200 {
            if self.sent.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.sent.lock().unwrap()[count - 1].clone()
    }
}

async fn env(mode: SignupMode) -> (Fixture, Router, Arc<Mailer>) {
    let (f, router) = password_env().await;
    let mail = Arc::new(Mailer::default());
    f.identity.set_signup_notifier(mail.clone());
    if mode != SignupMode::Invite {
        f.identity
            .set_signup_policy(
                &admin_cx(&f, MAYA, 60),
                UpdateSignupPolicy {
                    mode: Some(mode),
                    domains: Some(vec!["mail.example".to_owned()]),
                    domain_role: Some(Role::Member),
                },
                None,
            )
            .await
            .unwrap();
    }
    (f, router, mail)
}

fn token_of(link: &str) -> String {
    link.split_once("#token=").expect("a fragment").1.to_owned()
}

fn post_json(uri: &str, body: &Value, origin: Option<&str>) -> Request<Body> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin {
        b = b.header(http::header::ORIGIN, origin);
    }
    let mut req = b.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(client(5));
    req
}

fn request_for(email: &str) -> Request<Body> {
    post_json(
        "/auth/signup/request",
        &json!({"email": email}),
        Some(ORIGIN),
    )
}

fn confirm_json(token: &str, password: &str, origin: Option<&str>) -> Request<Body> {
    post_json(
        "/auth/signup/confirm",
        &json!({"token": token, "password": password}),
        origin,
    )
}

async fn count(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

fn body_json(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or(Value::Null)
}

#[tokio::test]
async fn the_default_mode_answers_403_signup_closed_and_stores_nothing() {
    let (f, router, _) = env(SignupMode::Invite).await;
    let r = send(&router, request_for(NEW)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(body_json(&r)["error"], "signup_closed");
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.signup_request").await,
        0
    );
    let (f, router, _) = env(SignupMode::Closed).await;
    let r = send(&router, request_for(NEW)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.signup_request").await,
        0
    );
}

#[tokio::test]
async fn a_request_is_202_with_one_body_whatever_the_address() {
    let (_f, router, mail) = env(SignupMode::Domain).await;
    let a = send(&router, request_for(NEW)).await;
    let b = send(&router, request_for("lena@elsewhere.example")).await;
    let c = send(&router, request_for("tom@wrapt.example")).await;
    let d = send(&router, request_for(NEW)).await;
    for r in [&a, &b, &c, &d] {
        assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
    }
    assert_eq!(a.body, b.body);
    assert_eq!(a.body, c.body);
    assert_eq!(a.body, d.body);
    // The mailed link carries the token in the fragment; the answer never carries it.
    let link = mail.link(1).await;
    let token = token_of(&link);
    assert!(token.starts_with("wps_"));
    assert!(!a.body.contains(&token));
    assert!(link.contains("/auth/signup/confirm#token="));
}

#[tokio::test]
async fn a_form_request_gets_a_page_and_without_mail_the_route_is_404() {
    let (_f, router, _) = env(SignupMode::Domain).await;
    let req = {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("email", NEW)
            .finish();
        let mut r = Request::builder()
            .method(Method::POST)
            .uri("/auth/signup/request")
            .header(http::header::ORIGIN, ORIGIN)
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(Body::from(body))
            .unwrap();
        r.extensions_mut().insert(client(5));
        r
    };
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert!(r.body.contains("Check your email"), "{}", r.body);

    // No notifier: the emailed path is not offered.
    let (f, router) = password_env().await;
    sqlx::query("INSERT INTO identity.signup_policy (mode, domains, updated_at) VALUES ('domain', ARRAY['mail.example'], now())")
        .execute(f.test.admin())
        .await
        .unwrap();
    let r = send(&router, request_for(NEW)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.signup_request").await,
        0
    );
}

#[tokio::test]
async fn a_request_without_the_apps_origin_stores_nothing() {
    let (f, router, mail) = env(SignupMode::Domain).await;
    for origin in [None, Some("https://evil.example")] {
        let r = send(
            &router,
            post_json("/auth/signup/request", &json!({"email": NEW}), origin),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{origin:?}");
    }
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.signup_request").await,
        0
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(mail.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_confirmation_without_the_apps_origin_consumes_nothing_and_makes_no_user_or_session() {
    let (f, router, mail) = env(SignupMode::Domain).await;
    send(&router, request_for(NEW)).await;
    let token = token_of(&mail.link(1).await);
    for origin in [None, Some("https://evil.example")] {
        let r = send(&router, confirm_json(&token, GOOD, origin)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{origin:?}");
        assert!(r.set_cookies().is_empty());
    }
    assert_eq!(count(&f, "SELECT count(*) FROM identity.\"user\"").await, 4);
    assert_eq!(count(&f, "SELECT count(*) FROM identity.session").await, 0);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.signup_request WHERE status = 'unconfirmed'"
        )
        .await,
        1
    );
    // The token still works with the right origin.
    let r = send(&router, confirm_json(&token, GOOD, Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
}

#[tokio::test]
async fn the_page_reads_the_token_from_the_fragment_and_never_carries_it() {
    let (_f, router, _) = env(SignupMode::Domain).await;
    let r = send(&router, get("/auth/signup/confirm", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("location.hash"), "{}", r.body);
    assert!(
        r.body.contains("password"),
        "domain mode asks for a password"
    );
    assert!(r.body.contains("<h1>Choose a password</h1>"), "{}", r.body);
    assert!(r.body.contains("Name<input"), "{}", r.body);
    assert!(r.body.contains("Create the account"), "{}", r.body);
    assert!(r.header("content-security-policy").contains("nonce-"));
    assert_eq!(r.header("cache-control"), "no-store");
    // Approval mode asks for no password.
    let (_f, router, _) = env(SignupMode::Approval).await;
    let r = send(&router, get("/auth/signup/confirm", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.body.contains("type=\"password\""), "{}", r.body);
    assert!(
        r.body.contains("<h1>Confirm your address</h1>"),
        "{}",
        r.body
    );
    // Closed: not there.
    let (_f, router, _) = env(SignupMode::Closed).await;
    let r = send(&router, get("/auth/signup/confirm", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_domain_confirmation_signs_the_person_in_with_json_or_a_form() {
    let (f, router, mail) = env(SignupMode::Domain).await;
    send(&router, request_for(NEW)).await;
    let token = token_of(&mail.link(1).await);
    // A weak password: a stable code, the token stays good.
    let r = send(&router, confirm_json(&token, "short", Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{r:?}");
    assert_eq!(body_json(&r)["error"], "invalid_password");
    assert!(!r.body.contains("\"short\""));
    let r = send(&router, confirm_json(&token, GOOD, Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.set_cookie("wrapt_session").is_some());
    assert!(body_json(&r)["redirect"].is_string());
    assert_eq!(count(&f, "SELECT count(*) FROM identity.\"user\"").await, 5);
    // Single use: the same token is invalid now.
    let r = send(&router, confirm_json(&token, GOOD, Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&r)["error"], "invalid_or_expired");

    // A form post redirects.
    send(&router, request_for("zed@mail.example")).await;
    let token = token_of(&mail.link(2).await);
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("token", &token)
        .append_pair("password", GOOD)
        .finish();
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/auth/signup/confirm")
        .header(http::header::ORIGIN, ORIGIN)
        .header(
            http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut().insert(client(5));
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert!(r.set_cookie("wrapt_session").is_some());
}

#[tokio::test]
async fn an_approval_confirmation_answers_pending_and_makes_no_user_or_session() {
    let (f, router, mail) = env(SignupMode::Approval).await;
    send(&router, request_for(NEW)).await;
    let token = token_of(&mail.link(1).await);
    let r = send(&router, confirm_json(&token, "", Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(body_json(&r)["status"], "pending");
    assert!(r.set_cookies().is_empty());
    assert_eq!(count(&f, "SELECT count(*) FROM identity.\"user\"").await, 4);
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.signup_request WHERE status = 'pending'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_bad_token_is_one_answer_and_twenty_of_them_lock_the_address() {
    let (_f, router, _) = env(SignupMode::Domain).await;
    for _ in 0..20 {
        let r = send(&router, confirm_json("wps_garbage", GOOD, Some(ORIGIN))).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&r)["error"], "invalid_or_expired");
    }
    let r = send(&router, confirm_json("wps_garbage", GOOD, Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{r:?}");
    assert!(r.headers.contains_key("retry-after"));
}
