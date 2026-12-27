//! Reader support for `sign_in_method = 'password'`: real password
//! session and desktop-login rows are read by every reader, so a release that can write them never
//! meets a reader that cannot. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::web::{origin_env, post_form, query_param, send};
use support::{MAYA, TOM, cookie_headers, cookie_pair, seeds};
use wrapt_core::Clock as _;
use wrapt_identity::{Authentication, SignInMethod, StartSession};

const ORIGIN: &str = "http://localhost:5173";
const REDIRECT: &str = "http://127.0.0.1:43111/cb";

fn s256(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
}

#[test]
fn the_method_has_a_stored_name_and_serializes_to_it() {
    assert_eq!(SignInMethod::Password.as_str(), "password");
    assert_eq!(SignInMethod::Password.to_string(), "password");
    assert_eq!(
        serde_json::to_value(SignInMethod::Password).unwrap(),
        json!("password")
    );
}

#[tokio::test]
async fn a_password_session_authenticates_and_is_listed_with_its_method() {
    let (f, _router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let mut start = StartSession::new(TOM, SignInMethod::Password);
    start.auth_time = Some(f.clock.now());
    let s = f.identity.start_session(start).await.unwrap();
    let stored: String = query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
        .bind(s.info.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, "password");

    let auth = support::authenticate(&f.identity, &cookie_headers(&s.set_cookie))
        .await
        .unwrap();
    let Authentication::Session { principal, session } = auth else {
        panic!("not a session");
    };
    assert_eq!(principal.user_id, TOM);
    // A second session of the same person with the legacy `dev` method (rows of an older
    // database still parse): the listing maps both methods.
    f.identity
        .start_session(StartSession::new(TOM, SignInMethod::Dev))
        .await
        .unwrap();
    let cx = support::member_cx(&f, TOM);
    let list = f
        .identity
        .sessions()
        .list_mine(&cx, Some(&session))
        .await
        .unwrap();
    let mut methods: Vec<SignInMethod> = list.iter().map(|s| s.sign_in_method).collect();
    methods.sort_by_key(|m| m.as_str());
    assert_eq!(methods, [SignInMethod::Dev, SignInMethod::Password]);
    assert!(
        list.iter()
            .any(|s| s.current && s.sign_in_method == SignInMethod::Password)
    );
}

#[tokio::test]
async fn a_desktop_login_approved_by_a_password_session_starts_a_password_session() {
    let (f, router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let mut start = StartSession::new(MAYA, SignInMethod::Password);
    start.auth_time = Some(f.clock.now());
    let browser = f.identity.start_session(start).await.unwrap();
    let cookie = cookie_pair(&browser.set_cookie).to_owned();

    let verifier = format!("verifier-0001-{}", "v".repeat(40));
    let binding = format!("binding-0001-{}", "b".repeat(40));
    let state = "state-0123456789_abcdef-XYZ";
    let consent = json!({
        "state": state,
        "redirect_uri": REDIRECT,
        "code_challenge": s256(&verifier),
        "binding_hash": s256(&binding),
        "decision": "allow",
    });
    let approve = Request::builder()
        .method(Method::POST)
        .uri("/auth/desktop/authorize")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &browser.info.csrf_token)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(consent.to_string()))
        .unwrap();
    let r = send(&router, approve).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    let code = query_param(body["redirect"].as_str().unwrap(), "code").unwrap();

    let stored: String = query_scalar("SELECT sign_in_method FROM identity.desktop_login")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, "password");

    let r = send(
        &router,
        post_form(
            "/auth/desktop/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", REDIRECT),
            ],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let ticket = serde_json::from_str::<Value>(&r.body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    let redeem = Request::builder()
        .method(Method::POST)
        .uri("/auth/desktop/session")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(
            json!({ "ticket": ticket, "binding": binding }).to_string(),
        ))
        .unwrap();
    let r = send(&router, redeem).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let set_cookie = r.set_cookie("wrapt_session").expect("a session cookie");
    let auth = support::authenticate(&f.identity, &cookie_headers(&set_cookie))
        .await
        .unwrap();
    let Authentication::Session { session, .. } = auth else {
        panic!("not a session");
    };
    let method: String = query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
        .bind(session.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(method, "password");
}
