//! Creating the local owner's account and the guards that keep local mode safe, through the
//! assembled app (OV1b plan D8, task A4): `POST /api/v1/me/account:create`, the `409
//! account_required` refusals of the admission paths and the idempotency bypass. The owner and
//! the sessions come from identity's own functions (`create_local_owner`), not from the
//! development sign-in. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::{
    APP_ORIGIN, MAYA, TestApp, authenticate, body_json, build_on, config, grant_platform_roles,
    http_app, load_fixture_people, send, session_cx,
};
use wrapt_app::ProcessRole;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_identity::password::SessionRequest;
use wrapt_testkit::TestDb;

const GOOD: &str = "velvet-harbor-58-quartz";
const EMAIL: &str = "ada@wrapt.example";
const CREATE: &str = "/api/v1/me/account:create";

async fn world(settings: &[(&str, &str)]) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    // A fresh local instance has password sign-in off: development.toml turns it on for people
    // running from source, so these tests switch it off the way a new installation has it.
    let mut all = vec![("WRAPT__IDENTITY__PASSWORD__ENABLED", "false")];
    all.extend_from_slice(settings);
    let cfg = config(&test, &all);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let app = http_app(&t);
    (t, app)
}

struct Browser {
    user: UserId,
    cookie: String,
    csrf: String,
}

/// The local owner (made the way `POST /auth/setup/owner` makes it) with its `local` session.
async fn owner(t: &TestApp) -> Browser {
    let made = t
        .app
        .platform
        .identity
        .instance()
        .create_local_owner(&SessionRequest {
            presented: None,
            ip: None,
            user_agent: None,
        })
        .await
        .unwrap();
    let session = made.session.expect("a local session");
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser {
        user: made.user_id,
        cookie,
        csrf,
    }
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

fn account_body(email: &str, password: &str) -> Value {
    json!({"email": email, "display_name": "Ada Fictional", "password": password})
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

async fn count(t: &TestApp, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(t.test.admin()).await.unwrap()
}

async fn problem_code(res: axum::response::Response) -> Value {
    let body = body_json(res).await;
    body["code"].clone()
}

// ------------------------------------------------------------------------------ account:create

#[tokio::test]
async fn the_owner_creates_the_account_and_signs_in_with_it() {
    let (t, app) = world(&[]).await;
    let b = owner(&t).await;
    assert_eq!(
        t.app
            .platform
            .identity
            .instance()
            .local_mode()
            .await
            .unwrap(),
        Some(b.user)
    );

    let res = send(
        &app,
        api(&b, "POST", CREATE, &account_body(EMAIL, GOOD), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let cookies: Vec<_> = res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect();
    assert!(
        cookies.iter().any(|c| c.contains("wrapt_session=")),
        "{cookies:?}"
    );

    // Local mode is off, no local session is live and the owner has a real address and name.
    assert_eq!(
        t.app
            .platform
            .identity
            .instance()
            .local_mode()
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM identity.session WHERE sign_in_method = 'local' AND revoked_at IS NULL"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM identity.session WHERE sign_in_method = 'password' AND revoked_at IS NULL"
        )
        .await,
        1
    );
    let (email, name): (String, String) =
        sqlx::query_as("SELECT email, display_name FROM identity.\"user\" WHERE id = $1")
            .bind(b.user.as_uuid())
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!((email.as_str(), name.as_str()), (EMAIL, "Ada Fictional"));
    let owner_id: Option<uuid::Uuid> = query_scalar("SELECT local_owner_id FROM identity.instance")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert!(owner_id.is_none());

    // The old local cookie no longer works; the password signs in (the row was turned on).
    let res = send(&app, api(&b, "GET", "/api/v1/me", &json!({}), None), None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let res = send(&app, password_sign_in(EMAIL, GOOD), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM identity.auth_provider WHERE kind = 'password' AND enabled"
        )
        .await,
        1
    );

    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action IN ('local_account.created', 'auth_provider.enabled')",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(
        rows.iter().any(|(a, _)| a == "local_account.created"),
        "{rows:?}"
    );
    let dump = format!("{rows:?}");
    assert!(!dump.contains(GOOD) && !dump.contains(EMAIL), "{dump}");

    // Local mode is gone for good: a second creation is a 404.
    let again = send(
        &app,
        api(
            &Browser {
                user: b.user,
                cookie: b.cookie.clone(),
                csrf: b.csrf.clone(),
            },
            "POST",
            CREATE,
            &account_body("other@wrapt.example", GOOD),
            None,
        ),
        None,
    )
    .await;
    assert!(
        matches!(
            again.status(),
            StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED
        ),
        "{:?}",
        again.status()
    );
}

#[tokio::test]
async fn a_stale_session_needs_a_step_up() {
    let (t, app) = world(&[]).await;
    let b = owner(&t).await;
    t.clock.advance(jiff::SignedDuration::from_mins(20));
    let res = send(
        &app,
        api(&b, "POST", CREATE, &account_body(EMAIL, GOOD), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(problem_code(res).await, "step_up_required");
    assert_eq!(
        t.app
            .platform
            .identity
            .instance()
            .local_mode()
            .await
            .unwrap(),
        Some(b.user)
    );
}

#[tokio::test]
async fn a_token_is_refused() {
    let (t, app) = world(&[]).await;
    let b = owner(&t).await;
    let token = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&t, b.user, Role::Admin, 60),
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
        .uri(CREATE)
        .header(header::AUTHORIZATION, format!("Bearer {}", token.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(account_body(EMAIL, GOOD).to_string()))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        t.app
            .platform
            .identity
            .instance()
            .local_mode()
            .await
            .unwrap(),
        Some(b.user)
    );
}

#[tokio::test]
async fn anyone_else_gets_not_found_and_so_does_a_second_person() {
    let (t, app) = world(&[]).await;
    let b = owner(&t).await;
    // Another admin: a second active person, so local mode is off and nobody may create it.
    load_fixture_people(&t).await;
    assert_eq!(
        t.app
            .platform
            .identity
            .instance()
            .local_mode()
            .await
            .unwrap(),
        None
    );
    for who in [&b, &other_session(&t, MAYA).await] {
        let res = send(
            &app,
            api(who, "POST", CREATE, &account_body(EMAIL, GOOD), None),
            None,
        )
        .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
    let owner_email: String = query_scalar("SELECT email FROM identity.\"user\" WHERE id = $1")
        .bind(b.user.as_uuid())
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(owner_email, "owner@local.invalid");
}

/// A fresh password-method session of `user`, started by identity, for a browser.
async fn other_session(t: &TestApp, user: UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Password);
    start.auth_time = Some(wrapt_core::time::Clock::now(&*t.clock));
    let s = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = s.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { user, cookie, csrf }
}

#[tokio::test]
async fn a_taken_address_is_a_conflict_and_a_weak_password_is_unprocessable() {
    let (t, app) = world(&[]).await;
    let b = owner(&t).await;
    // An address taken by someone who is not active (so local mode still holds).
    sqlx::query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'taken@wrapt.example', '@taken', 'Taken', 'member', 'deactivated', now(), now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let res = send(
        &app,
        api(
            &b,
            "POST",
            CREATE,
            &account_body("Taken@Wrapt.example", GOOD),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let body = body_json(res).await;
    assert!(body.to_string().contains("email_unavailable"), "{body}");

    let res = send(
        &app,
        api(&b, "POST", CREATE, &account_body(EMAIL, "short"), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_json(res).await.to_string();
    assert!(
        text.contains("password_too_short") && !text.contains("\"short\""),
        "{text}"
    );

    let res = send(
        &app,
        api(
            &b,
            "POST",
            CREATE,
            &account_body("not-an-address", GOOD),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_json(res).await.to_string().contains("/email"));

    // Nothing changed.
    assert_eq!(
        t.app
            .platform
            .identity
            .instance()
            .local_mode()
            .await
            .unwrap(),
        Some(b.user)
    );
    assert_eq!(
        count(&t, "SELECT count(*) FROM identity.credential").await,
        0
    );
}

#[tokio::test]
async fn account_create_is_never_stored_under_an_idempotency_key() {
    let (t, app) = world(&[]).await;
    let b = owner(&t).await;
    let rows = || count(&t, "SELECT count(*) FROM api.idempotency");
    let before = rows().await;
    let res = send(
        &app,
        api(
            &b,
            "POST",
            CREATE,
            &account_body(EMAIL, GOOD),
            Some("k-account-1"),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(rows().await, before, "no request digest was stored");
}

// ------------------------------------------------------------------------------ the guards

#[tokio::test]
async fn invites_and_sign_up_modes_need_the_account_first() {
    let (t, app) = world(&[]).await;
    let b = owner(&t).await;

    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/admin/invites",
            &json!({"emails": ["lena@wrapt.example"], "role": "member", "send_email": false}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(problem_code(res).await, "account_required");
    assert_eq!(count(&t, "SELECT count(*) FROM identity.invite").await, 0);

    // Sign-up to `invite` is refused, to `closed` is allowed.
    let tag = |res: &axum::response::Response| {
        res.headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    };
    let res = send(
        &app,
        api(&b, "GET", "/api/v1/admin/signup", &json!({}), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let etag = tag(&res);
    let patch = |mode: &str, etag: &str| {
        let mut r = api(
            &b,
            "PATCH",
            "/api/v1/admin/signup",
            &json!({"mode": mode}),
            None,
        );
        r.headers_mut().insert("if-match", etag.parse().unwrap());
        r
    };
    let res = send(&app, patch("invite", &etag), None).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(problem_code(res).await, "account_required");
    let res = send(&app, patch("closed", &etag), None).await;
    assert_eq!(res.status(), StatusCode::OK);

    // After the account exists, both work.
    let res = send(
        &app,
        api(&b, "POST", CREATE, &account_body(EMAIL, GOOD), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = send(&app, password_sign_in(EMAIL, GOOD), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = support::session_cookie(&res);
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let signed = Browser {
        user: b.user,
        cookie,
        csrf,
    };
    // This test is about the account guard; the first-invite checklist (OV5d, which a fresh
    // loopback instance cannot pass) has its own tests, so the phase is marked done here.
    sqlx::query("UPDATE identity.instance SET first_invite_at = now()")
        .execute(t.test.admin())
        .await
        .unwrap();
    let res = send(
        &app,
        api(
            &signed,
            "POST",
            "/api/v1/admin/invites",
            &json!({"emails": ["lena@wrapt.example"], "role": "member", "send_email": false}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK, "{:?}", res.status());
}

#[tokio::test]
async fn the_owner_sets_a_password_only_through_account_create() {
    for enabled in ["false", "true"] {
        let (t, app) = world(&[("WRAPT__IDENTITY__PASSWORD__ENABLED", enabled)]).await;
        let b = owner(&t).await;
        let res = send(
            &app,
            api(
                &b,
                "POST",
                "/api/v1/me/password:change",
                &json!({"new_password": GOOD}),
                None,
            ),
            None,
        )
        .await;
        assert_eq!(
            res.status(),
            StatusCode::CONFLICT,
            "password enabled={enabled}"
        );
        assert_eq!(problem_code(res).await, "account_required");
        assert_eq!(
            count(&t, "SELECT count(*) FROM identity.credential").await,
            0
        );
        assert_eq!(
            t.app
                .platform
                .identity
                .instance()
                .local_mode()
                .await
                .unwrap(),
            Some(b.user)
        );
    }
}
