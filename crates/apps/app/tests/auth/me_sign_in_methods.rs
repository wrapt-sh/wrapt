//! A person's sign-in methods through the assembled app (OS6g-2, ADR-0120 section 3):
//! `GET /me/sign-in-methods`, `DELETE /me/sign-in-methods/{id}` (step-up, `409
//! last_sign_in_method`, another person's id is `404`), `POST /me/sign-in-methods/{slug}:link`
//! (CSRF, step-up, never a GET), the additive `provider_name` of `GET /me/sessions` and the
//! instance guard `409 last_sign_in_method_instance` on provider disable. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
use sqlx::query;
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config,
    grant_platform_roles, header_of, http_app, load_fixture_people, send, sign_in,
};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_core::id::UserId;
use wrapt_core::time::Clock;
use wrapt_http::HttpApp;
use wrapt_identity::{SignInMethod, StartSession};
use wrapt_testkit::TestDb;

const METHODS: &str = "/api/v1/me/sign-in-methods";

struct Browser {
    cookie: String,
    csrf: String,
}

async fn world() -> (TestApp, HttpApp) {
    world_with(&[]).await
}

async fn world_with(settings: &[(&str, &str)]) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, settings);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    (t, app)
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// Removes every password credential, after the browsers signed in with them: the tests of the
/// last way in are about people whose only ways in are linked providers.
async fn drop_passwords(t: &TestApp) {
    query("DELETE FROM identity.credential WHERE kind = 'password'")
        .execute(t.test.admin())
        .await
        .unwrap();
}

fn req(who: &Browser, method: &str, path: &str, csrf: bool) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, APP_ORIGIN);
    if csrf {
        b = b.header("x-csrf-token", &who.csrf);
    }
    b.body(Body::empty()).unwrap()
}

async fn ok(app: &HttpApp, r: Request<Body>, status: StatusCode) -> Value {
    let res = send(app, r, None).await;
    let got = res.status();
    let body = body_json(res).await;
    assert_eq!(got, status, "{body}");
    body
}

async fn problem(app: &HttpApp, r: Request<Body>, status: StatusCode, code: &str) -> Value {
    let res = send(app, r, None).await;
    assert_eq!(res.status(), status);
    assert!(header_of(&res, "content-type").starts_with("application/problem+json"));
    let body = body_json(res).await;
    assert_eq!(body["code"], code, "{body}");
    body
}

/// An enabled generic provider row (no discovery happens in these tests).
async fn provider(t: &TestApp, slug: &str, order: i64) -> Uuid {
    let id = Uuid::now_v7();
    query(
        "INSERT INTO identity.auth_provider
             (id, slug, kind, display_name, issuer_url, client_id, enabled, display_order,
              created_at, updated_at)
         VALUES ($1, $2, 'oidc', $3, 'https://idp.example/realm', 'client-1', true, $4, now(), now())",
    )
    .bind(id)
    .bind(slug)
    .bind(format!("Acme {slug}"))
    .bind(order)
    .execute(t.test.admin())
    .await
    .unwrap();
    id
}

async fn link(t: &TestApp, user: UserId, provider: Uuid, subject: &str) -> String {
    query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
         VALUES ($1, $2, $3, now(), now())",
    )
    .bind(provider)
    .bind(subject)
    .bind(user.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query_scalar(
        "SELECT id::text FROM identity.user_identity WHERE provider_id = $1 AND user_id = $2",
    )
    .bind(provider)
    .bind(user.as_uuid())
    .fetch_one(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_list_has_the_documented_shape_and_names_providers() {
    let (t, app) = world().await;
    let a = provider(&t, "acme-a", 100).await;
    provider(&t, "acme-b", 110).await;
    link(&t, TOM, a, "tom-at-a").await;
    let tom = browser(&t, &app, TOM).await;

    let body = ok(&app, req(&tom, "GET", METHODS, false), StatusCode::OK).await;
    // The fixture people have a password, and the development config turns the method on.
    assert_eq!(body["password"]["set"], true, "{body}");
    assert_eq!(body["password"]["enabled"], true);
    let identities = body["identities"].as_array().unwrap();
    assert_eq!(identities.len(), 1, "{body}");
    assert_eq!(identities[0]["provider_name"], "Acme acme-a");
    assert!(Uuid::parse_str(identities[0]["id"].as_str().unwrap()).is_ok());
    assert!(identities[0]["linked_at"].is_string());
    assert!(
        identities[0].get("subject").is_none(),
        "the provider's subject is never returned"
    );
    let linkable = body["linkable"].as_array().unwrap();
    assert_eq!(linkable.len(), 1);
    assert_eq!(linkable[0]["slug"], "acme-b");
    assert_eq!(linkable[0]["display_name"], "Acme acme-b");

    // Another person's list shows nothing of Tom's identity.
    let maya = browser(&t, &app, MAYA).await;
    let body = ok(&app, req(&maya, "GET", METHODS, false), StatusCode::OK).await;
    assert!(body["identities"].as_array().unwrap().is_empty(), "{body}");
}

#[tokio::test]
async fn unlink_needs_a_fresh_sign_in_keeps_the_last_method_and_hides_other_peoples_ids() {
    let (t, app) = world().await;
    let a = provider(&t, "acme-a", 100).await;
    let b = provider(&t, "acme-b", 110).await;
    let tom_a = link(&t, TOM, a, "tom-at-a").await;
    let tom_b = link(&t, TOM, b, "tom-at-b").await;
    let maya_a = link(&t, MAYA, a, "maya-at-a").await;
    let tom = browser(&t, &app, TOM).await;
    drop_passwords(&t).await;

    // CSRF is required on a change.
    problem(
        &app,
        req(&tom, "DELETE", &format!("{METHODS}/{tom_a}"), false),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    // Another person's id and a malformed one are 404.
    problem(
        &app,
        req(&tom, "DELETE", &format!("{METHODS}/{maya_a}"), true),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    problem(
        &app,
        req(&tom, "DELETE", &format!("{METHODS}/nonsense"), true),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;

    // Two methods: one can go, then the last cannot.
    let res = send(
        &app,
        req(&tom, "DELETE", &format!("{METHODS}/{tom_a}"), true),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let body = problem(
        &app,
        req(&tom, "DELETE", &format!("{METHODS}/{tom_b}"), true),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(body["reason"], "last_sign_in_method", "{body}");

    // A stale sign-in: step_up_required.
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    problem(
        &app,
        req(&tom, "DELETE", &format!("{METHODS}/{tom_b}"), true),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    // Reads still work.
    ok(&app, req(&tom, "GET", METHODS, false), StatusCode::OK).await;
}

#[tokio::test]
async fn link_is_a_csrf_protected_post_that_needs_a_fresh_sign_in_and_a_known_provider() {
    let (t, app) = world().await;
    provider(&t, "acme-a", 100).await;
    let tom = browser(&t, &app, TOM).await;
    let path = format!("{METHODS}/acme-a:link");

    // Never a GET.
    let res = send(&app, req(&tom, "GET", &path, false), None).await;
    assert!(
        res.status() == StatusCode::NOT_FOUND || res.status() == StatusCode::METHOD_NOT_ALLOWED,
        "{}",
        res.status()
    );
    assert!(res.headers().get(header::LOCATION).is_none());
    // CSRF is required.
    problem(
        &app,
        req(&tom, "POST", &path, false),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    // An unknown provider, the password row and a person's own password are not links.
    for slug in ["nobody", "password"] {
        problem(
            &app,
            req(&tom, "POST", &format!("{METHODS}/{slug}:link"), true),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    // A stale sign-in.
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    problem(
        &app,
        req(&tom, "POST", &path, true),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    let intents: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.link_login")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(intents, 0, "no refusal stores an intent");
}

#[tokio::test]
async fn a_session_without_a_provider_has_no_provider_name_and_one_through_a_provider_has() {
    let (t, app) = world().await;
    let a = provider(&t, "acme-a", 100).await;
    let tom = browser(&t, &app, TOM).await;
    let body = ok(
        &app,
        req(&tom, "GET", "/api/v1/me/sessions", false),
        StatusCode::OK,
    )
    .await;
    let items = body["items"].as_array().unwrap();
    assert!(
        items.iter().all(|s| s.get("provider_name").is_none()),
        "absent for a password sign-in: {body}"
    );
    // A session recorded through the provider names it.
    query(
        "UPDATE identity.session SET sign_in_method = 'oidc', provider_id = $1 WHERE user_id = $2",
    )
    .bind(a)
    .bind(TOM.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    let body = ok(
        &app,
        req(&tom, "GET", "/api/v1/me/sessions", false),
        StatusCode::OK,
    )
    .await;
    assert_eq!(body["items"][0]["provider_name"], "Acme acme-a", "{body}");
}

#[tokio::test]
async fn disabling_the_last_way_in_is_409_with_its_reason_and_the_contract_is_documented() {
    // Password sign-in is off here, so the one provider is the only way in; the session is
    // started in process because the password route does not exist.
    let (t, app) = world_with(&[("WRAPT__IDENTITY__PASSWORD__ENABLED", "false")]).await;
    let a = provider(&t, "acme-a", 100).await;
    let mut start = StartSession::new(MAYA, SignInMethod::Password);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let maya = Browser {
        cookie: session.set_cookie.split(';').next().unwrap().to_owned(),
        csrf: session.info.csrf_token,
    };
    let r = send(
        &app,
        req(
            &maya,
            "POST",
            &format!("/api/v1/admin/auth-providers/{a}:disable"),
            true,
        ),
        None,
    )
    .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let body = body_json(r).await;
    assert_eq!(body["reason"], "last_sign_in_method_instance", "{body}");

    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let sessions = &spec.document()["components"]["schemas"]["SessionSummary"];
    assert!(
        sessions["properties"].get("provider_name").is_some(),
        "provider_name is documented"
    );
    assert!(
        !sessions["required"]
            .as_array()
            .map(|r| r.iter().any(|x| x == "provider_name"))
            .unwrap_or(false),
        "and optional"
    );
}
