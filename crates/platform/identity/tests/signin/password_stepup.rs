//! Step-up for a password session (OS6a, ADR-0009, ADR-0120 section 3): re-entering the password
//! rotates the session and refreshes `auth_time`; it needs the session CSRF token and a same-origin
//! request; it is refused for a Google or development session. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use serde_json::Value;
use sqlx::query_scalar;
use support::password::{
    ORIGIN, PASSWORD, TOM_EMAIL, password_env, sign_in_cookie, step_up_json, user_count,
};
use support::web::{get, send};
use support::{TOM, advance, authenticate, cookie_headers};
use wrapt_authz::require_step_up;
use wrapt_core::Clock as _;
use wrapt_identity::Authentication;

async fn session_of(
    f: &support::Fixture,
    cookie: &str,
) -> (
    std::sync::Arc<wrapt_core::principal::Principal>,
    wrapt_identity::SessionInfo,
) {
    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::COOKIE, cookie.parse().unwrap());
    match authenticate(&f.identity, &headers).await.unwrap() {
        Authentication::Session { principal, session } => (principal, session),
        other => panic!("not a session: {other:?}"),
    }
}

#[tokio::test]
async fn re_entering_the_password_rotates_the_session_and_refreshes_auth_time() {
    let (f, router) = password_env().await;
    let (_, cookie) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    advance(&f, 20 * 60);
    let (principal, session) = session_of(&f, &cookie).await;
    assert!(
        require_step_up(&principal, f.clock.now()).is_err(),
        "the sign-in is stale now"
    );

    let r = send(
        &router,
        step_up_json(PASSWORD, &cookie, Some(&session.csrf_token), Some(ORIGIN)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body["redirect"], "/settings");
    let fresh = r.set_cookie("wrapt_session").expect("a new session cookie");
    let fresh_pair = fresh.split(';').next().unwrap().to_owned();
    assert_ne!(fresh_pair, cookie);
    // The old session is gone (rotated), the new one is fresh and passes the check.
    let mut old = http::HeaderMap::new();
    old.insert(http::header::COOKIE, cookie.parse().unwrap());
    assert!(matches!(
        authenticate(&f.identity, &old).await.unwrap(),
        Authentication::Anonymous
    ));
    let reason: String = query_scalar("SELECT revoked_reason FROM identity.session WHERE id = $1")
        .bind(session.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(reason, "rotated");
    let (principal, new_session) = session_of(&f, &fresh_pair).await;
    assert_ne!(new_session.id, session.id);
    assert_ne!(new_session.csrf_token, session.csrf_token);
    assert_eq!(new_session.auth_time, Some(f.clock.now()));
    assert!(require_step_up(&principal, f.clock.now()).is_ok());
    let method: String = query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
        .bind(new_session.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(method, "password");
}

#[tokio::test]
async fn a_wrong_password_changes_nothing_and_is_throttled() {
    let (f, router) = password_env().await;
    let (_, cookie) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    let (_, session) = session_of(&f, &cookie).await;
    for _ in 0..5 {
        let r = send(
            &router,
            step_up_json(
                "not-the-right-one-1",
                &cookie,
                Some(&session.csrf_token),
                Some(ORIGIN),
            ),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::FORBIDDEN,
            "not a 401: the session itself is fine"
        );
        assert!(r.set_cookies().is_empty());
        let body: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(body["error"], "invalid_credentials");
    }
    let r = send(
        &router,
        step_up_json(PASSWORD, &cookie, Some(&session.csrf_token), Some(ORIGIN)),
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        matches!(
            session_of(&f, &cookie).await.1.id,
            id if id == session.id
        ),
        "the session is still valid and unrotated"
    );
    assert_eq!(user_count(&f, "identity.session").await, 1);
}

#[tokio::test]
async fn the_csrf_token_and_the_origin_are_required() {
    let (f, router) = password_env().await;
    let (_, cookie) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    let (_, session) = session_of(&f, &cookie).await;
    let csrf = session.csrf_token.as_str();
    for (name, req) in [
        (
            "no token",
            step_up_json(PASSWORD, &cookie, None, Some(ORIGIN)),
        ),
        (
            "wrong token",
            step_up_json(PASSWORD, &cookie, Some("nope"), Some(ORIGIN)),
        ),
        (
            "no origin",
            step_up_json(PASSWORD, &cookie, Some(csrf), None),
        ),
        (
            "foreign origin",
            step_up_json(PASSWORD, &cookie, Some(csrf), Some("https://evil.example")),
        ),
    ] {
        let r = send(&router, req).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{name}: {r:?}");
        assert!(r.set_cookies().is_empty(), "{name}");
    }
    // No cookie at all: unauthenticated.
    let r = send(
        &router,
        step_up_json(PASSWORD, "wrapt_session=x", Some(csrf), Some(ORIGIN)),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(user_count(&f, "identity.session").await, 1);
}

#[tokio::test]
async fn a_google_session_cannot_step_up_with_a_password() {
    let (f, router) = password_env().await;
    let dev = f
        .identity
        .start_session(wrapt_identity::StartSession::new(
            TOM,
            wrapt_identity::SignInMethod::Google,
        ))
        .await
        .unwrap();
    let pair = dev.set_cookie.split(';').next().unwrap().to_owned();
    let r = send(
        &router,
        step_up_json(PASSWORD, &pair, Some(&dev.info.csrf_token), Some(ORIGIN)),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body["error"], "step_up_unavailable");
    assert!(r.set_cookies().is_empty());
    // The login page does not offer the password form to it either.
    let page = send(
        &router,
        get("/auth/login?step_up=1&return=%2Fx", Some(&pair)),
    )
    .await;
    assert!(!page.body.contains("/auth/password/step-up"));
    let _ = cookie_headers(&dev.set_cookie);
}

#[tokio::test]
async fn the_step_up_page_is_the_password_form_for_a_password_session() {
    let (f, router) = password_env().await;
    let (_, cookie) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    let (_, session) = session_of(&f, &cookie).await;
    let page = send(
        &router,
        get(
            "/auth/login?step_up=1&return=%2Fsettings%2Ftokens",
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("action=\"/auth/password/step-up\""));
    assert!(
        page.body
            .contains(&format!("name=\"csrf\" value=\"{}\"", session.csrf_token))
    );
    assert!(
        page.body
            .contains("name=\"return\" value=\"/settings/tokens\"")
    );
    // Without a session the ordinary sign-in page is shown.
    let page = send(&router, get("/auth/login?step_up=1", None)).await;
    assert!(page.body.contains("/auth/password/sign-in"));
    assert!(!page.body.contains("/auth/password/step-up"));
}

#[tokio::test]
async fn the_step_up_form_post_redirects() {
    let (f, router) = password_env().await;
    let (_, cookie) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    let (_, session) = session_of(&f, &cookie).await;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("password", PASSWORD),
            ("csrf", session.csrf_token.as_str()),
            ("return", "/settings"),
        ])
        .finish();
    let req = http::Request::builder()
        .method("POST")
        .uri("/auth/password/step-up")
        .header(
            http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(http::header::COOKIE, cookie.as_str())
        .header("sec-fetch-site", "same-origin")
        .header(http::header::ORIGIN, "null")
        .body(axum::body::Body::from(body))
        .unwrap();
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/settings");
    assert!(r.set_cookie("wrapt_session").is_some());
}
