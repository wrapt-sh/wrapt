//! The `/auth/passkey/*` routes (OS6h plan T4, T5, P3, P6, P10, P16): the method off is `404`, the
//! `Origin` and the CSRF token are required, sign-in sets the session cookies like the password
//! path, every sign-in failure answers the same body, and the step-up entry point sends a person
//! with a passkey to the SPA's confirm page. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::Router;
use axum::body::Body;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::passkey::{ORIGIN, env, fresh_session, register, session_cx};
use support::password::client;
use support::virtual_authenticator::VirtualAuthenticator;
use support::web::{Resp, get, query_param, send, shell};
use support::{
    Fixture, MAYA, TOM, advance, authenticate, cookie_headers, cookie_pair, fixture_with,
    https_config, pending_user, seeds,
};
use uuid::Uuid;
use webauthn_rs::prelude::{CreationChallengeResponse, RequestChallengeResponse};
use wrapt_authz::require_step_up;
use wrapt_core::Clock as _;
use wrapt_identity::{Authentication, SignInMethod};

fn post(
    uri: &str,
    body: &Value,
    origin: Option<&str>,
    cookie: Option<&str>,
    csrf: Option<&str>,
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
    if let Some(csrf) = csrf {
        b = b.header("x-csrf-token", csrf);
    }
    let mut req = b.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(client(ip));
    req
}

fn json_of(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("not JSON: {r:?}"))
}

async fn web() -> (Fixture, Router) {
    let f = env().await;
    let router = f.identity.router();
    (f, router)
}

/// Starts a sign-in through the route and answers it with `va`.
async fn start_sign_in(router: &Router, va: &mut VirtualAuthenticator, ip: u8) -> (Uuid, Value) {
    let r = send(
        router,
        post(
            "/auth/passkey/authenticate/start",
            &json!({}),
            Some(ORIGIN),
            None,
            None,
            ip,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body = json_of(&r);
    let options: RequestChallengeResponse =
        serde_json::from_value(body["options"].clone()).unwrap();
    let id: Uuid = body["challenge_id"].as_str().unwrap().parse().unwrap();
    let credential = serde_json::to_value(va.get(&options).unwrap()).unwrap();
    (id, credential)
}

fn finish_sign_in(id: Uuid, credential: &Value, ret: Option<&str>, ip: u8) -> Request<Body> {
    let mut body = json!({"challenge_id": id, "credential": credential});
    if let Some(ret) = ret {
        body["return"] = ret.into();
    }
    post(
        "/auth/passkey/authenticate/finish",
        &body,
        Some(ORIGIN),
        None,
        None,
        ip,
    )
}

#[tokio::test]
async fn every_route_is_404_while_the_method_is_off() {
    let f = fixture_with(https_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let router = f.identity.router();
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    for path in [
        "/auth/passkey/authenticate/start",
        "/auth/passkey/authenticate/finish",
        "/auth/passkey/register/start",
        "/auth/passkey/register/finish",
        "/auth/passkey/step-up/start",
        "/auth/passkey/step-up/finish",
    ] {
        let r = send(
            &router,
            post(
                path,
                &json!({}),
                Some(ORIGIN),
                Some(&cookie),
                Some(&session.info.csrf_token),
                1,
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {r:?}");
    }
}

#[tokio::test]
async fn a_missing_or_foreign_origin_is_refused() {
    let (_f, router) = web().await;
    for origin in [None, Some("https://evil.example")] {
        let r = send(
            &router,
            post(
                "/auth/passkey/authenticate/start",
                &json!({}),
                origin,
                None,
                None,
                1,
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{origin:?}: {r:?}");
    }
}

#[tokio::test]
async fn sign_in_sets_the_session_cookies_and_answers_the_redirect() {
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;

    let (id, credential) = start_sign_in(&router, &mut va, 1).await;
    let r = send(&router, finish_sign_in(id, &credential, Some("/tasks"), 1)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r), json!({"redirect": "/tasks"}));
    let cookies = r.set_cookies();
    assert!(
        cookies
            .iter()
            .any(|c| c.contains("wrapt_session=") && c.contains("HttpOnly")),
        "{cookies:?}"
    );
    let session = r
        .set_cookies()
        .into_iter()
        .find(|c| c.contains("wrapt_session=") && !c.contains("Max-Age=0"))
        .unwrap();
    let headers = cookie_headers(&session);
    match authenticate(&f.identity, &headers).await.unwrap() {
        Authentication::Session { principal, .. } => assert_eq!(principal.user_id, TOM),
        other => panic!("{other:?}"),
    }

    // A foreign return is dropped.
    let (id, credential) = start_sign_in(&router, &mut va, 1).await;
    let r = send(
        &router,
        finish_sign_in(id, &credential, Some("https://evil.example/"), 1),
    )
    .await;
    assert_eq!(json_of(&r), json!({"redirect": "/"}));
}

#[tokio::test]
async fn a_person_who_has_not_finished_onboarding_goes_to_the_welcome_page() {
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    pending_user(&f, TOM).await;
    let (id, credential) = start_sign_in(&router, &mut va, 1).await;
    let r = send(&router, finish_sign_in(id, &credential, Some("/tasks"), 1)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r), json!({"redirect": "/welcome"}));
}

#[tokio::test]
async fn the_start_options_carry_no_conditional_hint() {
    let (_f, router) = web().await;
    let r = send(
        &router,
        post(
            "/auth/passkey/authenticate/start",
            &json!({}),
            Some(ORIGIN),
            None,
            None,
            1,
        ),
    )
    .await;
    let body = json_of(&r);
    assert!(body["options"].get("mediation").is_none(), "{body}");
    assert_eq!(r.header("cache-control"), "no-store");
}

#[tokio::test]
async fn every_sign_in_failure_answers_the_same_status_and_body() {
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let mut answers: Vec<(StatusCode, String)> = Vec::new();

    // Replay.
    let (id, credential) = start_sign_in(&router, &mut va, 2).await;
    let r = send(&router, finish_sign_in(id, &credential, None, 2)).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = send(&router, finish_sign_in(id, &credential, None, 2)).await;
    answers.push((r.status, r.body));
    // Unknown challenge.
    let (_, credential) = start_sign_in(&router, &mut va, 2).await;
    let r = send(
        &router,
        finish_sign_in(Uuid::now_v7(), &credential, None, 2),
    )
    .await;
    answers.push((r.status, r.body));
    // Expired.
    let (id, credential) = start_sign_in(&router, &mut va, 2).await;
    advance(&f, 301);
    let r = send(&router, finish_sign_in(id, &credential, None, 2)).await;
    answers.push((r.status, r.body));
    // Another origin.
    let r = send(
        &router,
        post(
            "/auth/passkey/authenticate/start",
            &json!({}),
            Some(ORIGIN),
            None,
            None,
            2,
        ),
    )
    .await;
    let body = json_of(&r);
    let options: RequestChallengeResponse =
        serde_json::from_value(body["options"].clone()).unwrap();
    let credential =
        serde_json::to_value(va.get_for_origin(&options, "https://evil.example").unwrap()).unwrap();
    let id: Uuid = body["challenge_id"].as_str().unwrap().parse().unwrap();
    let r = send(&router, finish_sign_in(id, &credential, None, 2)).await;
    answers.push((r.status, r.body));
    // A credential nobody holds.
    let mut stranger = VirtualAuthenticator::new(ORIGIN);
    {
        // The stranger registers for a different person on a different server, then asks this one.
        let other = env().await;
        register(&other, MAYA, &mut stranger).await;
    }
    let (id, credential) = start_sign_in(&router, &mut stranger, 2).await;
    let r = send(&router, finish_sign_in(id, &credential, None, 2)).await;
    answers.push((r.status, r.body));

    for answer in &answers {
        assert_eq!(answer.0, StatusCode::BAD_REQUEST, "{answers:?}");
        assert_eq!(answer.1, answers[0].1, "{answers:?}");
    }
    assert_eq!(
        json_of(&Resp {
            status: answers[0].0,
            headers: http::HeaderMap::new(),
            body: answers[0].1.clone(),
        }),
        json!({"error": "passkey_failed"})
    );
}

#[tokio::test]
async fn a_malformed_body_is_a_bad_request_and_a_locked_address_gets_retry_after() {
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let r = send(
        &router,
        post(
            "/auth/passkey/authenticate/finish",
            &json!({"challenge_id": "not-a-uuid"}),
            Some(ORIGIN),
            None,
            None,
            3,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(json_of(&r), json!({"error": "invalid_request"}));

    let (_, credential) = start_sign_in(&router, &mut va, 3).await;
    for _ in 0..20 {
        let r = send(
            &router,
            finish_sign_in(Uuid::now_v7(), &credential, None, 3),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let (id, valid) = start_sign_in(&router, &mut va, 3).await;
    let r = send(&router, finish_sign_in(id, &valid, None, 3)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{r:?}");
    let wait: i64 = r.header("retry-after").parse().unwrap();
    assert!(wait >= 1);
    assert_eq!(json_of(&r), json!({"error": "try_again_later"}));
}

// --- registration ---------------------------------------------------------------------------

#[tokio::test]
async fn registration_needs_the_session_the_token_and_a_fresh_sign_in() {
    let (f, router) = web().await;
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    let csrf = session.info.csrf_token.clone();
    let start = |cookie: Option<&str>, csrf: Option<&str>, origin: Option<&str>| {
        post(
            "/auth/passkey/register/start",
            &json!({}),
            origin,
            cookie,
            csrf,
            4,
        )
    };

    // No session, no token, a wrong token, a foreign origin.
    let r = send(&router, start(None, None, Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{r:?}");
    let r = send(&router, start(Some(&cookie), None, Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    let r = send(&router, start(Some(&cookie), Some("wrong"), Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    let r = send(
        &router,
        start(Some(&cookie), Some(&csrf), Some("https://evil.example")),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");

    // A stale sign-in needs a step-up first.
    advance(&f, 20 * 60);
    let r = send(&router, start(Some(&cookie), Some(&csrf), Some(ORIGIN))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(json_of(&r), json!({"error": "step_up_required"}));
}

#[tokio::test]
async fn the_registration_ceremony_over_the_routes_stores_a_passkey() {
    let (f, router) = web().await;
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    let csrf = session.info.csrf_token.clone();
    let mut va = VirtualAuthenticator::new(ORIGIN);

    let r = send(
        &router,
        post(
            "/auth/passkey/register/start",
            &json!({}),
            Some(ORIGIN),
            Some(&cookie),
            Some(&csrf),
            4,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body = json_of(&r);
    let options: CreationChallengeResponse =
        serde_json::from_value(body["options"].clone()).unwrap();
    let id = body["challenge_id"].as_str().unwrap().to_owned();
    let credential = serde_json::to_value(va.create(&options).unwrap()).unwrap();
    let r = send(
        &router,
        post(
            "/auth/passkey/register/finish",
            &json!({"challenge_id": id, "name": "Work laptop", "credential": credential}),
            Some(ORIGIN),
            Some(&cookie),
            Some(&csrf),
            4,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let created = json_of(&r);
    assert_eq!(created["name"], "Work laptop");
    assert!(created["id"].is_string());
    let rows: i64 = query_scalar("SELECT count(*) FROM identity.passkey WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);

    // A response made for another origin is `origin_mismatch`, `422`.
    let r = send(
        &router,
        post(
            "/auth/passkey/register/start",
            &json!({}),
            Some(ORIGIN),
            Some(&cookie),
            Some(&csrf),
            4,
        ),
    )
    .await;
    let body = json_of(&r);
    let options: CreationChallengeResponse =
        serde_json::from_value(body["options"].clone()).unwrap();
    let mut other = VirtualAuthenticator::new(ORIGIN);
    let credential = serde_json::to_value(
        other
            .create_for_origin(&options, "https://evil.example")
            .unwrap(),
    )
    .unwrap();
    let r = send(
        &router,
        post(
            "/auth/passkey/register/finish",
            &json!({"challenge_id": body["challenge_id"], "credential": credential}),
            Some(ORIGIN),
            Some(&cookie),
            Some(&csrf),
            4,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{r:?}");
    assert_eq!(json_of(&r), json!({"error": "origin_mismatch"}));
}

// --- step-up ---------------------------------------------------------------------------------

async fn step_up_start(
    router: &Router,
    cookie: &str,
    csrf: Option<&str>,
    va: &mut VirtualAuthenticator,
) -> (Resp, Option<(Value, Value)>) {
    let r = send(
        router,
        post(
            "/auth/passkey/step-up/start",
            &json!({}),
            Some(ORIGIN),
            Some(cookie),
            csrf,
            5,
        ),
    )
    .await;
    if r.status != StatusCode::OK {
        return (r, None);
    }
    let body = json_of(&r);
    let options: RequestChallengeResponse =
        serde_json::from_value(body["options"].clone()).unwrap();
    let credential = serde_json::to_value(va.get(&options).unwrap()).unwrap();
    let id = body["challenge_id"].clone();
    (r, Some((id, credential)))
}

#[tokio::test]
async fn the_step_up_routes_rotate_the_session_and_refresh_the_sign_in() {
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let old = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cookie = cookie_pair(&old.set_cookie).to_owned();
    let csrf = old.info.csrf_token.clone();
    advance(&f, 20 * 60);

    // The token is required on both routes.
    let (r, _) = step_up_start(&router, &cookie, None, &mut va).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");

    let (_, started) = step_up_start(&router, &cookie, Some(&csrf), &mut va).await;
    let (id, credential) = started.unwrap();
    let finish = |csrf: Option<&str>| {
        post(
            "/auth/passkey/step-up/finish",
            &json!({"challenge_id": id, "credential": credential, "return": "/settings"}),
            Some(ORIGIN),
            Some(&cookie),
            csrf,
            5,
        )
    };
    let r = send(&router, finish(None)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    let r = send(&router, finish(Some(&csrf))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r), json!({"redirect": "/settings"}));
    let fresh = r
        .set_cookies()
        .into_iter()
        .find(|c| c.contains("wrapt_session=") && !c.contains("Max-Age=0"))
        .expect("a new session cookie");
    assert_ne!(cookie_pair(&fresh), cookie);
    let headers = cookie_headers(&fresh);
    match authenticate(&f.identity, &headers).await.unwrap() {
        Authentication::Session { principal, .. } => {
            assert!(require_step_up(&principal, f.clock.now()).is_ok());
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        authenticate(&f.identity, &cookie_headers(&old.set_cookie))
            .await
            .unwrap(),
        Authentication::Anonymous
    ));
}

#[tokio::test]
async fn a_step_up_without_a_passkey_is_409_no_passkey_and_without_a_session_401() {
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let (r, _) = step_up_start(
        &router,
        cookie_pair(&session.set_cookie),
        Some(&session.info.csrf_token),
        &mut va,
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{r:?}");
    assert_eq!(json_of(&r), json!({"error": "no_passkey"}));
    let r = send(
        &router,
        post(
            "/auth/passkey/step-up/start",
            &json!({}),
            Some(ORIGIN),
            None,
            None,
            5,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{r:?}");
    let _ = session_cx;
}

// --- the step-up entry point (P16) ----------------------------------------------------------

async fn confirm_env() -> (Fixture, Router, String) {
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    f.identity.set_spa_shell(shell());
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    advance(&f, 20 * 60);
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    (f, router, cookie)
}

#[tokio::test]
async fn the_step_up_entry_point_sends_a_person_with_a_passkey_to_the_confirm_page() {
    let (_f, router, cookie) = confirm_env().await;
    let r = send(
        &router,
        get(
            "/auth/login?step_up=1&return=%2Fsettings%3Ftab%3Dsecurity",
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(
        r.location(),
        "/login/confirm?return=%2Fsettings%3Ftab%3Dsecurity"
    );
    // A foreign return is dropped, never carried over.
    let r = send(
        &router,
        get(
            "/auth/login?step_up=1&return=https%3A%2F%2Fevil.example%2F",
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert!(!r.location().contains("evil"), "{}", r.location());
    assert!(r.location().starts_with("/login/confirm"));
}

#[tokio::test]
async fn the_fallback_other_ways_to_confirm_skips_the_redirect() {
    let (_f, router, cookie) = confirm_env().await;
    let r = send(
        &router,
        get(
            "/auth/login?step_up=1&method=other&return=%2Fsettings",
            Some(&cookie),
        ),
    )
    .await;
    assert_ne!(
        r.headers
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(|l| l.starts_with("/login/confirm")),
        Some(true),
        "{r:?}"
    );
}

#[tokio::test]
async fn the_redirect_needs_the_shell_the_method_a_session_and_a_passkey() {
    // No shell: the server page as before.
    let (f, router) = web().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    let no_shell = send(
        &router,
        get("/auth/login?step_up=1&return=%2Fx", Some(&cookie)),
    )
    .await;
    assert!(
        !no_shell
            .headers
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|l| l.starts_with("/login/confirm")),
        "{no_shell:?}"
    );

    // Shell but no cookie, or a person with no passkey.
    f.identity.set_spa_shell(shell());
    let anonymous = send(&router, get("/auth/login?step_up=1&return=%2Fx", None)).await;
    assert!(
        !anonymous
            .headers
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|l| l.starts_with("/login/confirm")),
        "{anonymous:?}"
    );
    let maya = fresh_session(&f, MAYA, SignInMethod::Dev).await;
    let none_held = send(
        &router,
        get(
            "/auth/login?step_up=1&return=%2Fx",
            Some(cookie_pair(&maya.set_cookie)),
        ),
    )
    .await;
    assert!(
        !none_held
            .headers
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|l| l.starts_with("/login/confirm")),
        "{none_held:?}"
    );

    // Without step_up the SPA login redirect is unchanged.
    let plain = send(&router, get("/auth/login?return=%2Fx", Some(&cookie))).await;
    assert_eq!(plain.location(), "/login?return=%2Fx");

    // The method off: no redirect either.
    let off = fixture_with(https_config(), vec![]).await;
    off.identity.seed_users(&seeds()).await.unwrap();
    off.identity.set_spa_shell(shell());
    let session = fresh_session(&off, TOM, SignInMethod::Dev).await;
    let r = send(
        &off.identity.router(),
        get(
            "/auth/login?step_up=1&return=%2Fx",
            Some(cookie_pair(&session.set_cookie)),
        ),
    )
    .await;
    assert!(
        !r.headers
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|l| l.starts_with("/login/confirm")),
        "{r:?}"
    );
}

/// The CLI and desktop pages send a stale session to `/auth/login?step_up=1&return=<their own
/// path>`; the redirect keeps that path whole, so the confirm page can continue the flow.
#[tokio::test]
async fn the_cli_and_desktop_return_paths_survive_the_redirect() {
    let (_f, router, cookie) = confirm_env().await;
    let cli = "/auth/cli/authorize?response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A43111%2Fcallback&state=state-0123456789_abcdef-XYZ&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
    // The real CLI authorize page of a stale session names the sign-in-again link.
    let page = send(&router, get(cli, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    let href = page
        .body
        .split("href=\"")
        .map(|s| s.split('"').next().unwrap())
        .find(|h| h.starts_with("/auth/login?step_up=1"))
        .expect("the sign-in-again link")
        .replace("&amp;", "&");
    let r = send(&router, get(&href, Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert!(r.location().starts_with("/login/confirm?return="));
    assert_eq!(query_param(r.location(), "return").as_deref(), Some(cli));

    let desktop = "/auth/desktop/authorize?state=abc&code_challenge=xyz";
    let r = send(
        &router,
        get(
            &format!(
                "/auth/login?step_up=1&return={}",
                url::form_urlencoded::byte_serialize(desktop.as_bytes()).collect::<String>()
            ),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(
        query_param(r.location(), "return").as_deref(),
        Some(desktop)
    );
}
