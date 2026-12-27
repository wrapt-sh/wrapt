//! The local owner edits their own name and time zone, through the assembled app
//! (local-profile-edit plan, tests A1 to A9): `PATCH /api/v1/me`. The owner and the sessions come
//! from identity's own functions (`create_local_owner`), as in `api_local_account.rs`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send, session_cx,
};
use wrapt_app::ProcessRole;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_identity::password::SessionRequest;
use wrapt_testkit::TestDb;

const GOOD: &str = "velvet-harbor-58-quartz";
const EMAIL: &str = "ada@wrapt.example";
const ME: &str = "/api/v1/me";

async fn world() -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    // A fresh local instance has password sign-in off, as a new installation has it.
    let cfg = config(&test, &[("WRAPT__IDENTITY__PASSWORD__ENABLED", "false")]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let app = http_app(&t);
    (t, app)
}

#[derive(Clone)]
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

/// A fresh password-method session of `user`, started by identity, for a browser.
async fn other_session(t: &TestApp, user: UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Password);
    start.auth_time = Some(wrapt_core::time::Clock::now(&*t.clock));
    let s = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = s.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { user, cookie, csrf }
}

fn api(b: &Browser, method: &str, uri: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, &b.cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &b.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn patch(b: &Browser, body: &Value) -> Request<Body> {
    api(b, "PATCH", ME, body)
}

/// The profile columns of `user`.
async fn row(t: &TestApp, user: UserId) -> (String, String) {
    sqlx::query_as("SELECT display_name, timezone FROM identity.\"user\" WHERE id = $1")
        .bind(user.as_uuid())
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn profile_audits(t: &TestApp) -> Vec<Value> {
    query_scalar("SELECT details FROM audit.entry WHERE action = 'user.profile_changed'")
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

/// Asserts a `422` with the field error `pointer`/`code` and returns nothing.
async fn assert_invalid(app: &HttpApp, b: &Browser, body: Value, pointer: &str, code: &str) {
    let res = send(app, patch(b, &body), None).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "validation_failed", "{body}: {problem}");
    assert_eq!(
        problem["errors"][0]["pointer"], pointer,
        "{body}: {problem}"
    );
    assert_eq!(problem["errors"][0]["code"], code, "{body}: {problem}");
}

#[tokio::test]
async fn the_local_owner_saves_name_and_time_zone() {
    let (t, app) = world().await;
    let b = owner(&t).await;
    assert_eq!(
        row(&t, b.user).await,
        ("Owner".to_owned(), "UTC".to_owned())
    );

    let res = send(
        &app,
        patch(
            &b,
            &json!({"display_name": "Ada Fictional", "timezone": "europe/berlin"}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let me = body_json(res).await;
    assert_eq!(me["user"]["display_name"], "Ada Fictional");
    assert_eq!(me["user"]["timezone"], "Europe/Berlin");
    assert_eq!(
        row(&t, b.user).await,
        ("Ada Fictional".to_owned(), "Europe/Berlin".to_owned())
    );

    let res = send(&app, api(&b, "GET", ME, &json!({})), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let me = body_json(res).await;
    assert_eq!(me["user"]["display_name"], "Ada Fictional");
    assert_eq!(me["user"]["timezone"], "Europe/Berlin");

    let audits = profile_audits(&t).await;
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["fields"], json!(["display_name", "timezone"]));
    let dump = audits[0].to_string();
    assert!(
        !dump.contains("Ada Fictional") && !dump.contains("Europe/Berlin"),
        "{dump}"
    );

    // A name with spaces around it is stored trimmed.
    let res = send(
        &app,
        patch(&b, &json!({"display_name": "  Ada L.  "})),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(row(&t, b.user).await.0, "Ada L.");
    assert_eq!(profile_audits(&t).await.len(), 2);
}

#[tokio::test]
async fn outside_local_mode_the_profile_is_refused() {
    let (t, app) = world().await;
    let b = owner(&t).await;
    let res = send(
        &app,
        api(
            &b,
            "POST",
            "/api/v1/me/account:create",
            &json!({"email": EMAIL, "display_name": "Ada Fictional", "password": GOOD}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let cookie = support::session_cookie(&res);
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let signed = Browser {
        user: b.user,
        cookie,
        csrf,
    };
    let before = row(&t, b.user).await;

    let res = send(
        &app,
        patch(
            &signed,
            &json!({"display_name": "Changed", "timezone": "Europe/Berlin"}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "conflict", "{problem}");
    assert_eq!(problem["reason"], "profile_managed", "{problem}");
    assert_eq!(row(&t, b.user).await, before);
    assert!(profile_audits(&t).await.is_empty());
}

#[tokio::test]
async fn a_team_instance_refuses_every_person() {
    let (t, app) = world().await;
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
    for user in [MAYA, TOM] {
        let b = other_session(&t, user).await;
        let before = row(&t, user).await;
        let res = send(&app, patch(&b, &json!({"display_name": "Changed"})), None).await;
        assert_eq!(res.status(), StatusCode::CONFLICT);
        let problem = body_json(res).await;
        assert_eq!(problem["code"], "conflict", "{problem}");
        assert_eq!(problem["reason"], "profile_managed", "{problem}");
        assert_eq!(row(&t, user).await, before);
    }
    assert!(profile_audits(&t).await.is_empty());
}

#[tokio::test]
async fn invalid_values_are_refused() {
    let (t, app) = world().await;
    let b = owner(&t).await;
    let before = row(&t, b.user).await;

    let long_name = "a".repeat(101);
    for name in [
        json!(""),
        json!("   "),
        json!(long_name),
        json!("a\u{7}b"),
        Value::Null,
    ] {
        assert_invalid(
            &app,
            &b,
            json!({"display_name": name}),
            "/display_name",
            "invalid_name",
        )
        .await;
    }
    let long_zone = "a".repeat(65);
    for zone in [
        json!("Mars/Olympus"),
        json!(""),
        json!("../../etc/passwd"),
        json!(long_zone),
        json!("Etc/Unknown"),
        Value::Null,
    ] {
        assert_invalid(
            &app,
            &b,
            json!({"timezone": zone}),
            "/timezone",
            "invalid_timezone",
        )
        .await;
    }
    assert_eq!(row(&t, b.user).await, before);
    assert!(profile_audits(&t).await.is_empty());
}

#[tokio::test]
async fn a_token_is_refused() {
    let (t, app) = world().await;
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
    let before = row(&t, b.user).await;
    let req = Request::builder()
        .method("PATCH")
        .uri(ME)
        .header(header::AUTHORIZATION, format!("Bearer {}", token.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"display_name": "Changed"}).to_string()))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(res).await["code"], "forbidden");
    assert_eq!(row(&t, b.user).await, before);
    assert!(profile_audits(&t).await.is_empty());
}

#[tokio::test]
async fn another_persons_profile_is_unreachable() {
    let (t, app) = world().await;
    let b = owner(&t).await;
    let other = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
         VALUES ($1, 'other@wrapt.example', '@other', 'Other', 'member', 'deactivated', now(), now())",
    )
    .bind(other)
    .execute(t.test.admin())
    .await
    .unwrap();
    let before = row(&t, b.user).await;
    let other_user = UserId::from_uuid(other);
    let other_before = row(&t, other_user).await;

    for key in ["id", "user_id"] {
        let res = send(
            &app,
            patch(&b, &json!({key: other.to_string(), "display_name": "X"})),
            None,
        )
        .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{key}");
        assert_eq!(body_json(res).await["code"], "unknown_field", "{key}");
    }
    let res = send(
        &app,
        api(
            &b,
            "PATCH",
            &format!("/api/v1/users/{other}"),
            &json!({"display_name": "X"}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);

    assert_eq!(row(&t, b.user).await, before);
    assert_eq!(row(&t, other_user).await, other_before);
    assert!(profile_audits(&t).await.is_empty());
}

#[tokio::test]
async fn without_the_csrf_token_it_is_refused() {
    let (t, app) = world().await;
    let b = owner(&t).await;
    let before = row(&t, b.user).await;
    let req = Request::builder()
        .method("PATCH")
        .uri(ME)
        .header(header::COOKIE, &b.cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"display_name": "Changed"}).to_string()))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(row(&t, b.user).await, before);
}

#[tokio::test]
async fn an_empty_patch_changes_nothing() {
    let (t, app) = world().await;
    let b = owner(&t).await;
    let before = row(&t, b.user).await;
    let res = send(&app, patch(&b, &json!({})), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["user"]["display_name"], "Owner");
    assert_eq!(row(&t, b.user).await, before);
    assert!(profile_audits(&t).await.is_empty());
}

/// A profile update that read local mode and then waited for the instance lock must recheck it:
/// local mode ending in between leaves the row alone.
#[tokio::test]
async fn a_profile_update_that_loses_the_race_changes_nothing() {
    let (t, app) = world().await;
    let b = owner(&t).await;
    let before = row(&t, b.user).await;

    let mut holder = t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM identity.instance WHERE id FOR UPDATE")
        .fetch_one(&mut *holder)
        .await
        .unwrap();

    let req = patch(
        &b,
        &json!({"display_name": "Late", "timezone": "Europe/Berlin"}),
    );
    let task_app = app.clone();
    let task = tokio::spawn(async move { send(&task_app, req, None).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !task.is_finished(),
        "the update waits for the instance lock"
    );

    sqlx::query("UPDATE identity.instance SET local_owner_id = NULL")
        .execute(&mut *holder)
        .await
        .unwrap();
    holder.commit().await.unwrap();

    let res = task.await.unwrap();
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let problem = body_json(res).await;
    assert_eq!(problem["reason"], "profile_managed", "{problem}");
    assert_eq!(row(&t, b.user).await, before);
    assert!(profile_audits(&t).await.is_empty());
}
