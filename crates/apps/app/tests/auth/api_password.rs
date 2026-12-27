//! Password sign-in through the assembled app (OS6a, ADR-0120 section 3): `GET /me/password` and
//! `POST /me/password:change`, the idempotency bypass for password-bearing requests, the first-run
//! gate's allow-list and the audit rows. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, body_text, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, pending_user, send, session_cookie,
    sign_in,
};
use wrapt_app::ProcessRole;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_testkit::TestDb;

const PASSWORD: &str = "plum-orbit-7q-lantern";
const NEW_PASSWORD: &str = "velvet-harbor-58-quartz";
const TOM_EMAIL: &str = "tom@wrapt.example";

async fn setup(enabled: bool) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let flag = if enabled { "true" } else { "false" };
    let cfg = config(&test, &[("WRAPT__IDENTITY__PASSWORD__ENABLED", flag)]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    (t, app)
}

/// Fixture people start with a password credential; the tests of the first password and of a
/// stored one want to choose, so this takes it away.
async fn drop_password(t: &TestApp, user: wrapt_core::id::UserId) {
    sqlx::query("DELETE FROM identity.credential WHERE user_id = $1 AND kind = 'password'")
        .bind(user.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.identity.evict_cached_user(user);
}

async fn store_password(t: &TestApp, user: wrapt_core::id::UserId, password: &str) {
    drop_password(t, user).await;
    let hash = t
        .app
        .platform
        .identity
        .password_hasher()
        .hash(password)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO identity.credential (user_id, kind, hash, version, created_at) \
         VALUES ($1, 'password', $2, 1, now())",
    )
    .bind(user.as_uuid())
    .bind(hash)
    .execute(t.test.admin())
    .await
    .unwrap();
}

struct Browser {
    cookie: String,
    csrf: String,
}

async fn dev_browser(t: &TestApp, app: &HttpApp, user: wrapt_core::id::UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn api(b: &Browser, method: &str, uri: &str, body: &Value, key: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, &b.cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &b.csrf)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = key {
        req = req.header("idempotency-key", key);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

fn password_sign_in(email: &str, password: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/auth/password/sign-in")
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"email": email, "password": password}).to_string(),
        ))
        .unwrap()
}

async fn idempotency_rows(t: &TestApp) -> i64 {
    query_scalar("SELECT count(*) FROM api.idempotency")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_first_password_is_set_then_changed_through_the_api() {
    let (t, app) = setup(true).await;
    let b = dev_browser(&t, &app, TOM).await;
    drop_password(&t, TOM).await;
    let res = send(
        &app,
        api(&b, "GET", "/api/v1/me/password", &json!({}), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let status = body_json(res).await;
    assert_eq!(status["set"], false);

    // A short password is a validation problem with a stable code, never the password back.
    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/password:change",
            &json!({"new_password": "short"}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(res).await;
    assert!(
        text.contains("password_too_short") && text.contains("/new_password"),
        "{text}"
    );
    assert!(!text.contains("\"short\""), "{text}");

    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/password:change",
            &json!({"new_password": PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = send(
        &app,
        api(&b, "GET", "/api/v1/me/password", &json!({}), None),
        None,
    )
    .await;
    let status = body_json(res).await;
    assert_eq!(status["set"], true);
    assert!(status["changed_at"].is_string());
    assert!(status.get("hash").is_none());

    // The new password signs in.
    let res = send(&app, password_sign_in(TOM_EMAIL, PASSWORD), None).await;
    assert_eq!(res.status(), StatusCode::OK);

    // A change needs the current password.
    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/password:change",
            &json!({"new_password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_text(res).await.contains("/current_password"));
    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/password:change",
            &json!({"current_password": "wrong-current-12", "new_password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(res).await;
    assert!(
        text.contains("incorrect") && !text.contains("wrong-current-12"),
        "{text}"
    );
    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/password:change",
            &json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    // The caller's own session survives; the one the password sign-in started was revoked.
    let res = send(&app, api(&b, "GET", "/api/v1/me", &json!({}), None), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = send(&app, password_sign_in(TOM_EMAIL, NEW_PASSWORD), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = send(&app, password_sign_in(TOM_EMAIL, PASSWORD), None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // The audit rows hold hashes and codes, never the address or a password.
    let rows: Vec<(String, Value)> =
        sqlx::query_as("SELECT action, details FROM audit.entry WHERE action LIKE 'password.%'")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert!(rows.iter().any(|(a, _)| a == "password.changed"));
    assert!(rows.iter().any(|(a, _)| a == "password.sign_in_failed"));
    let dump = format!("{rows:?}");
    for secret in [PASSWORD, NEW_PASSWORD, "wrong-current-12", TOM_EMAIL] {
        assert!(!dump.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn a_token_cannot_set_a_password_and_the_flag_off_is_not_found() {
    let (t, app) = setup(true).await;
    let token = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &support::session_cx(&t, TOM, Role::Member, 60),
            wrapt_identity::CreatePat {
                name: "ci".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/me/password:change")
        .header(header::AUTHORIZATION, format!("Bearer {}", token.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"new_password": PASSWORD}).to_string()))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let (t, app) = setup(false).await;
    let b = dev_browser(&t, &app, TOM).await;
    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/password:change",
            &json!({"new_password": PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = send(&app, password_sign_in(TOM_EMAIL, PASSWORD), None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn too_many_wrong_current_passwords_answer_429_with_retry_after() {
    let (t, app) = setup(true).await;
    store_password(&t, TOM, PASSWORD).await;
    let b = dev_browser(&t, &app, TOM).await;
    let body = json!({"current_password": "wrong-current-12", "new_password": NEW_PASSWORD});
    for _ in 0..5 {
        let res = send(
            &app,
            api(&b, "POST", "/api/v1/me/password:change", &body, None),
            None,
        )
        .await;
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let res = send(
        &app,
        api(&b, "POST", "/api/v1/me/password:change", &body, None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.headers().get(header::RETRY_AFTER).unwrap(), "60");
}

#[tokio::test]
async fn password_bodies_are_never_stored_under_an_idempotency_key() {
    let (t, app) = setup(true).await;
    let b = dev_browser(&t, &app, TOM).await;
    drop_password(&t, TOM).await;
    let body = json!({"new_password": PASSWORD});
    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/password:change",
            &body,
            Some("pw-key-1"),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(idempotency_rows(&t).await, 0, "the change stored nothing");

    // A password session steps up with a key header: still nothing stored.
    let res = send(&app, password_sign_in(TOM_EMAIL, PASSWORD), None).await;
    let cookie = session_cookie(&res);
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/auth/password/step-up")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &csrf)
        .header("idempotency-key", "pw-key-2")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"password": PASSWORD}).to_string()))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(idempotency_rows(&t).await, 0, "the step-up stored nothing");
    // Not even the digest of the request: the sign-in with a key stores nothing either.
    let req = Request::builder()
        .method("POST")
        .uri("/auth/password/sign-in")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("idempotency-key", "pw-key-3")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"email": TOM_EMAIL, "password": PASSWORD}).to_string(),
        ))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(idempotency_rows(&t).await, 0);
    let _ = MAYA;
}

#[tokio::test]
async fn a_pending_person_reaches_the_step_up_but_not_the_other_routes() {
    let (t, app) = setup(true).await;
    store_password(&t, TOM, PASSWORD).await;
    let res = send(&app, password_sign_in(TOM_EMAIL, PASSWORD), None).await;
    let cookie = session_cookie(&res);
    pending_user(&t, TOM).await;
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let b = Browser {
        cookie: cookie.clone(),
        csrf: csrf.clone(),
    };

    let step = |password: &str| {
        Request::builder()
            .method("POST")
            .uri("/auth/password/step-up")
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"password": password}).to_string()))
            .unwrap()
    };
    let res = send(&app, step("not-the-right-one-1"), None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_ne!(
        body_json(res).await["code"],
        "onboarding_required",
        "the route is reachable"
    );

    // Credential issuance and the password change are not.
    for (method, uri, body) in [
        (
            "POST",
            "/api/v1/me/password:change",
            json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD}),
        ),
        ("POST", "/api/v1/me/tokens", json!({"name": "x"})),
        (
            "POST",
            "/auth/password/sign-in",
            json!({"email": TOM_EMAIL, "password": PASSWORD}),
        ),
    ] {
        let res = send(&app, api(&b, method, uri, &body, None), None).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(body_json(res).await["code"], "onboarding_required", "{uri}");
    }
    // The correct password steps up and the new session is still a pending person's.
    let res = send(&app, step(PASSWORD), None).await;
    assert_eq!(res.status(), StatusCode::OK);
}

struct NoMail;

impl wrapt_identity::SignupNotifier for NoMail {
    fn notify<'a>(
        &'a self,
        _notice: &'a wrapt_identity::SignupNotice,
    ) -> futures_core::future::BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// OS6d: the sign-up request and confirmation, and the invite password route T4 adds, carry a
/// password or a token: through the complete app stack no idempotency row is ever stored for them,
/// not even for a signed-in caller who sends a key.
#[tokio::test]
async fn signup_and_invite_password_bodies_are_never_stored_under_an_idempotency_key() {
    let (t, app) = setup(true).await;
    t.app
        .platform
        .identity
        .set_signup_notifier(std::sync::Arc::new(NoMail));
    sqlx::query(
        "INSERT INTO identity.signup_policy (mode, domains, updated_at) \
         VALUES ('domain', ARRAY['mail.example'], now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let b = dev_browser(&t, &app, TOM).await;
    let post = |uri: &str, body: Value, key: &str| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::COOKIE, &b.cookie)
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &b.csrf)
            .header("idempotency-key", key.to_owned())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let res = send(
        &app,
        post(
            "/auth/signup/request",
            json!({"email": "lena@mail.example"}),
            "su-key-1",
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    assert_eq!(idempotency_rows(&t).await, 0, "the request stored nothing");
    for (uri, key) in [
        ("/auth/signup/confirm", "su-key-2"),
        ("/auth/invite/password", "su-key-3"),
    ] {
        let _ = send(
            &app,
            post(
                uri,
                json!({"token": "wps_x", "password": PASSWORD, "display_name": "Lena"}),
                key,
            ),
            None,
        )
        .await;
        assert_eq!(idempotency_rows(&t).await, 0, "{uri} stored nothing");
    }
}
