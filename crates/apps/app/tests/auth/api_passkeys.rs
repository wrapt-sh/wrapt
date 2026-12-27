//! Passkey management and the admin switch through the assembled app (OS6h T7, ADR-0120 section
//! 3, plan P7 and P8): `GET /me/passkeys` (always answers), rename and remove with their problems,
//! and enabling and disabling the method through the admin provider API. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, body_text, build_on, config,
    grant_platform_roles, header_of, http_app, load_fixture_people, send, session_cookie,
    session_cx,
};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_identity::CreatePat;
use wrapt_testkit::TestDb;

const LIST: &str = "/api/v1/me/passkeys";
const PROVIDERS: &str = "/api/v1/admin/auth-providers";
const PASSWORD: &str = "plum-orbit-7q-lantern";

struct Browser {
    cookie: String,
    csrf: String,
    origin: String,
}

/// `released` sets `[identity.passkey] enabled`; `origin` overrides `identity.public_origin`.
async fn world(released: bool, origin: Option<&str>) -> (TestApp, HttpApp, String) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut settings = vec![
        (
            "WRAPT__IDENTITY__PASSKEY__ENABLED",
            if released { "true" } else { "false" },
        ),
        ("WRAPT__IDENTITY__PASSWORD__ENABLED", "true"),
    ];
    if let Some(origin) = origin {
        settings.push(("WRAPT__IDENTITY__PUBLIC_ORIGIN", origin));
        settings.push(("WRAPT__HTTP__APP_ORIGIN", origin));
    }
    let cfg = config(&test, &settings);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    (t, app, origin.unwrap_or(APP_ORIGIN).to_owned())
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId, origin: &str) -> Browser {
    let person = wrapt_identity::FIXTURE_PEOPLE
        .iter()
        .find(|p| p.id == user)
        .unwrap();
    let res = send(
        app,
        Request::builder()
            .method("POST")
            .uri("/auth/password/sign-in")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"email": person.email, "password": person.password}).to_string(),
            ))
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let cookie = session_cookie(&res);
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser {
        cookie,
        csrf,
        origin: origin.to_owned(),
    }
}

fn req(who: &Browser, method: &str, path: &str, body: Option<&Value>) -> Request<Body> {
    let b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, &who.origin)
        .header("x-csrf-token", &who.csrf);
    match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn ok(app: &HttpApp, r: Request<Body>, status: StatusCode) -> Value {
    let res = send(app, r, None).await;
    let got = res.status();
    let text = body_text(res).await;
    assert_eq!(got, status, "{text}");
    if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    }
}

async fn problem(app: &HttpApp, r: Request<Body>, status: StatusCode, code: &str) -> Value {
    let res = send(app, r, None).await;
    assert_eq!(res.status(), status);
    assert!(header_of(&res, "content-type").starts_with("application/problem+json"));
    let body = body_json(res).await;
    assert_eq!(body["code"], code, "{body}");
    body
}

/// A passkey row as a finished ceremony leaves it; the credential is a placeholder, never used.
async fn add_passkey(t: &TestApp, user: UserId, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at) \
         VALUES ($1, $2, $3, $4, '{}'::jsonb, now())",
    )
    .bind(id)
    .bind(user.as_uuid())
    .bind(name)
    .bind(id.as_bytes().to_vec())
    .execute(t.test.admin())
    .await
    .unwrap();
    id
}

async fn store_password(t: &TestApp, user: UserId) {
    let hash = t
        .app
        .platform
        .identity
        .password_hasher()
        .hash(PASSWORD)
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

async fn passkey_rows(t: &TestApp) -> i64 {
    query_scalar("SELECT count(*) FROM identity.passkey")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

fn one(id: Uuid) -> String {
    format!("{LIST}/{id}")
}

fn enable_body() -> Value {
    json!({"slug": "passkey", "display_name": "Passkeys", "kind": "passkey"})
}

async fn enable(app: &HttpApp, admin: &Browser) -> Value {
    ok(
        app,
        req(admin, "POST", PROVIDERS, Some(&enable_body())),
        StatusCode::CREATED,
    )
    .await
}

// ------------------------------------------------------------------------------ the list

#[tokio::test]
async fn the_list_always_answers_also_with_the_method_off_and_never_shows_credential_material() {
    let (t, app, origin) = world(false, None).await;
    let tom = browser(&t, &app, TOM, &origin).await;
    let body = ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    assert_eq!(
        body,
        json!({"enabled": false, "supported": true, "items": []})
    );

    // Retained credentials stay visible while the method is off.
    let id = add_passkey(&t, TOM, "Laptop").await;
    add_passkey(&t, MAYA, "Someone else").await;
    let res = send(&app, req(&tom, "GET", LIST, None), None).await;
    let text = body_text(res).await;
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["enabled"], false);
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{text}");
    assert_eq!(items[0]["id"], id.to_string());
    assert_eq!(items[0]["name"], "Laptop");
    assert!(items[0]["created_at"].is_string());
    assert!(items[0]["last_used_at"].is_null());
    let mut keys: Vec<&str> = items[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["created_at", "id", "last_used_at", "name"]);
    assert!(!text.contains("credential"), "{text}");
}

#[tokio::test]
async fn the_list_needs_credentials_and_reports_an_unsupported_origin() {
    let (t, app, origin) = world(true, Some("https://192.0.2.10")).await;
    let res = send(
        &app,
        Request::builder().uri(LIST).body(Body::empty()).unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    // An IP address is no WebAuthn origin: supported is false.
    let tom = browser(&t, &app, TOM, &origin).await;
    let body = ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    assert_eq!(body["supported"], false);
    assert_eq!(body["enabled"], false);
}

// ------------------------------------------------------------------------------ rename and remove

#[tokio::test]
async fn rename_returns_the_item_and_refuses_a_bad_name_an_unknown_and_a_foreign_id() {
    let (t, app, origin) = world(true, None).await;
    let tom = browser(&t, &app, TOM, &origin).await;
    let id = add_passkey(&t, TOM, "Laptop").await;
    let foreign = add_passkey(&t, MAYA, "Maya's key").await;

    let item = ok(
        &app,
        req(
            &tom,
            "PATCH",
            &one(id),
            Some(&json!({"name": "  Work phone "})),
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(item["id"], id.to_string());
    assert_eq!(item["name"], "Work phone");
    assert!(item.get("credential").is_none());

    // A blank name is a validation problem with the stable code.
    for name in ["   ", &"x".repeat(61)] {
        problem(
            &app,
            req(&tom, "PATCH", &one(id), Some(&json!({"name": name}))),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        )
        .await;
    }
    let body = ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    assert_eq!(body["items"][0]["name"], "Work phone");

    // Unknown, foreign and unparseable ids all name nothing.
    for path in [
        one(Uuid::now_v7()),
        one(foreign),
        format!("{LIST}/not-a-uuid"),
    ] {
        problem(
            &app,
            req(&tom, "PATCH", &path, Some(&json!({"name": "X"}))),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        problem(
            &app,
            req(&tom, "DELETE", &path, None),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    let name: String = query_scalar("SELECT name FROM identity.passkey WHERE id = $1")
        .bind(foreign)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(name, "Maya's key");
}

#[tokio::test]
async fn remove_deletes_with_204_and_keeps_the_last_sign_in_method() {
    let (t, app, origin) = world(true, None).await;
    let tom = browser(&t, &app, TOM, &origin).await;
    let only = add_passkey(&t, TOM, "Laptop").await;
    // Fixture people start with a password: take it away so the passkey is the only method.
    sqlx::query("DELETE FROM identity.credential WHERE user_id = $1 AND kind = 'password'")
        .bind(TOM.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.identity.evict_cached_user(TOM);

    // The only passkey and no other usable method: refused, nothing deleted.
    let body = problem(
        &app,
        req(&tom, "DELETE", &one(only), None),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(body["reason"], "last_sign_in_method", "{body}");
    assert_eq!(passkey_rows(&t).await, 1);

    // A usable password makes it removable.
    store_password(&t, TOM).await;
    let res = send(&app, req(&tom, "DELETE", &one(only), None), None).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(passkey_rows(&t).await, 0);
    let body = ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    assert_eq!(body["items"], json!([]));

    // One of two passkeys goes without any other method.
    let (t, app, origin) = world(true, None).await;
    let tom = browser(&t, &app, TOM, &origin).await;
    let first = add_passkey(&t, TOM, "One").await;
    add_passkey(&t, TOM, "Two").await;
    let res = send(&app, req(&tom, "DELETE", &one(first), None), None).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(passkey_rows(&t).await, 1);
}

#[tokio::test]
async fn remove_needs_a_fresh_sign_in_but_rename_and_list_do_not() {
    let (t, app, origin) = world(true, None).await;
    let tom = browser(&t, &app, TOM, &origin).await;
    let id = add_passkey(&t, TOM, "Laptop").await;
    add_passkey(&t, TOM, "Phone").await;
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));

    ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    ok(
        &app,
        req(&tom, "PATCH", &one(id), Some(&json!({"name": "Renamed"}))),
        StatusCode::OK,
    )
    .await;
    problem(
        &app,
        req(&tom, "DELETE", &one(id), None),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    assert_eq!(passkey_rows(&t).await, 2);
}

#[tokio::test]
async fn a_personal_access_token_may_list_but_not_rename_or_remove() {
    let (t, app, _) = world(true, None).await;
    let id = add_passkey(&t, TOM, "Laptop").await;
    add_passkey(&t, TOM, "Phone").await;
    let token = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&t, TOM, Role::Member, 60),
            CreatePat {
                name: "passkeys".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    let bearer = |method: &str, path: &str, body: Option<&Value>| {
        let b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        match body {
            Some(json) => {
                let bytes = serde_json::to_vec(json).unwrap();
                b.header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len())
                    .body(Body::from(bytes))
                    .unwrap()
            }
            None => b.body(Body::empty()).unwrap(),
        }
    };
    ok(&app, bearer("GET", LIST, None), StatusCode::OK).await;
    problem(
        &app,
        bearer("PATCH", &one(id), Some(&json!({"name": "X"}))),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    problem(
        &app,
        bearer("DELETE", &one(id), None),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    assert_eq!(passkey_rows(&t).await, 2);
}

// ------------------------------------------------------------------------------ the admin switch

#[tokio::test]
async fn an_admin_enables_and_disables_the_method_and_the_list_follows() {
    let (t, app, origin) = world(true, None).await;
    let maya = browser(&t, &app, MAYA, &origin).await;
    let tom = browser(&t, &app, TOM, &origin).await;

    let created = enable(&app, &maya).await;
    assert_eq!(created["kind"], "passkey");
    assert_eq!(created["slug"], "passkey");
    assert_eq!(created["enabled"], true);
    assert_eq!(created["has_secret"], false);
    let id = created["id"].as_str().unwrap().to_owned();
    let body = ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    assert_eq!(body["enabled"], true);
    assert_eq!(body["supported"], true);

    // Enabling twice is a taken slug.
    problem(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&enable_body())),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;

    // Disabling answers the provider as disabled and deletes its row; credentials stay.
    let kept = add_passkey(&t, TOM, "Laptop").await;
    let off = ok(
        &app,
        req(&maya, "POST", &format!("{PROVIDERS}/{id}:disable"), None),
        StatusCode::OK,
    )
    .await;
    assert_eq!(off["enabled"], false);
    assert_eq!(off["kind"], "passkey");
    let rows: i64 =
        query_scalar("SELECT count(*) FROM identity.auth_provider WHERE kind = 'passkey'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(rows, 0);
    let list = ok(&app, req(&maya, "GET", PROVIDERS, None), StatusCode::OK).await;
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["kind"] != "passkey"),
        "{list}"
    );
    let body = ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    assert_eq!(body["enabled"], false);
    assert_eq!(body["items"][0]["id"], kept.to_string());
}

#[tokio::test]
async fn enabling_needs_the_release_flag_and_a_usable_origin() {
    let (t, app, origin) = world(false, None).await;
    let maya = browser(&t, &app, MAYA, &origin).await;
    let body = problem(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&enable_body())),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(body["reason"], "passkey_not_released", "{body}");

    let (t, app, origin) = world(true, Some("https://192.0.2.10")).await;
    let maya = browser(&t, &app, MAYA, &origin).await;
    let body = problem(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&enable_body())),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(body["reason"], "passkey_origin_unsupported", "{body}");
    let rows: i64 =
        query_scalar("SELECT count(*) FROM identity.auth_provider WHERE kind = 'passkey'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn a_passkey_provider_has_no_issuer_or_client_and_oidc_still_needs_both() {
    let (t, app, origin) = world(true, None).await;
    let maya = browser(&t, &app, MAYA, &origin).await;
    problem(
        &app,
        req(
            &maya,
            "POST",
            PROVIDERS,
            Some(&json!({"slug": "other", "display_name": "Other", "kind": "passkey"})),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    problem(
        &app,
        req(
            &maya,
            "POST",
            PROVIDERS,
            Some(&json!({"slug": "acme", "display_name": "Acme"})),
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
}

#[tokio::test]
async fn the_switch_is_for_admins_with_a_fresh_sign_in() {
    let (t, app, origin) = world(true, None).await;
    let maya = browser(&t, &app, MAYA, &origin).await;
    let tom = browser(&t, &app, TOM, &origin).await;
    problem(
        &app,
        req(&tom, "POST", PROVIDERS, Some(&enable_body())),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    let id = enable(&app, &maya).await["id"].as_str().unwrap().to_owned();
    problem(
        &app,
        req(&tom, "POST", &format!("{PROVIDERS}/{id}:disable"), None),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    problem(
        &app,
        req(&maya, "POST", &format!("{PROVIDERS}/{id}:disable"), None),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    // Still on.
    let body = ok(&app, req(&tom, "GET", LIST, None), StatusCode::OK).await;
    assert_eq!(body["enabled"], true);
}
