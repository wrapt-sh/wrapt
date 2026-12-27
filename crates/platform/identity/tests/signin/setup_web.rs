//! The setup routes (OS6c, ADR-0120 section 4), driven in-process: `GET /setup`,
//! `POST /auth/setup/exchange` and `POST /auth/setup/admin`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::{Row as _, query, query_scalar};
use support::password::{PASSWORD, client};
use support::web::{Resp, get, send, shell};
use support::{Fixture, fixture, fixture_with, https_config, seeds};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, PrincipalKind, SYSTEM_USER_ID};
use wrapt_identity::{IdentityEvent, SetupState};

const ORIGIN: &str = "http://localhost:5173";
const EMAIL: &str = "ada@wrapt.example";

fn token_of(link: &str) -> String {
    link.split_once("#token=").expect("a fragment").1.to_owned()
}

async fn env() -> (Fixture, Router) {
    let f = fixture().await;
    let router = f.identity.router();
    (f, router)
}

async fn issue(f: &Fixture) -> String {
    token_of(&f.identity.instance().issue_token(false).await.unwrap().link)
}

fn post(uri: &str, body: &Value, origin: Option<&str>, cookie: Option<&str>) -> Request<Body> {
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
    req.extensions_mut().insert(client(5));
    req
}

fn exchange(token: &str) -> Request<Body> {
    post(
        "/auth/setup/exchange",
        &json!({"token": token}),
        Some(ORIGIN),
        None,
    )
}

fn admin_body() -> Value {
    json!({"email": EMAIL, "display_name": "Ada Quill", "password": PASSWORD, "preset": "personal"})
}

fn pair(set_cookie: &str) -> String {
    set_cookie.split(';').next().unwrap().to_owned()
}

/// Exchanges `token` and returns the setup cookie pair.
async fn setup_cookie(router: &Router, token: &str) -> String {
    let r = send(router, exchange(token)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{r:?}");
    pair(&r.set_cookie("wrapt_setup").expect("the setup cookie"))
}

// --- GET /setup ----------------------------------------------------------------------------------

#[tokio::test]
async fn the_page_is_served_while_pending_without_an_admin() {
    let (_f, router) = env().await;
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.header("cache-control").contains("no-store"));
    assert_eq!(r.header("referrer-policy"), "no-referrer");
    assert!(r.header("content-type").starts_with("text/html"));
    assert!(
        r.header("content-security-policy")
            .contains("script-src 'nonce-")
    );
    // The script reads the fragment and removes it from the address bar; no token is in the page.
    assert!(r.body.contains("location.hash") && r.body.contains("replaceState"));
    assert!(!r.body.contains("wsetup_"));
}

/// The page is the card of `mockup/onboarding.js` (`#onboarding/setup`): the brand, the near-black
/// primary button, the explanatory footer, and checkbox/radio rows that are not full-width.
#[tokio::test]
async fn the_page_matches_the_setup_mockup() {
    let (_f, router) = env().await;
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body = &r.body;
    // Brand, as the mockup's obBrand().
    assert!(body.contains("class=\"brand\"") && body.contains("<b>Wrapt</b>"));
    // The explanatory footer.
    assert!(body.contains(
        "The setup link works once and expires in 24 hours. After this you finish setup from the admin Home."
    ));
    // The primary button follows the mockup's tokens (near-black, 34px), not the shared blue.
    assert!(body.contains("--primary:#1a1a19") && body.contains("--primary:#ececea"));
    assert!(!body.contains("#1f4fd8"));
    assert!(body.contains("height:34px"));
    // Card: 420px wide, 28px padding, 12px radius; 20px title.
    assert!(body.contains("min(420px,100%)") && body.contains("padding:28px"));
    assert!(body.contains("border-radius:12px") && body.contains("font-size:20px"));
    // The inline controls are styled so the generic full-width input rule does not reach them.
    assert!(body.contains("label.inline"));
    assert!(body.contains("input[type=checkbox],input[type=radio]"));
}

/// A reload drops the fragment; the page then asks the server whether the setup cookie is still
/// a live session and, if so, shows the form again.
#[tokio::test]
async fn a_reload_restores_the_form_from_a_live_setup_session() {
    let (f, router) = env().await;
    let page = send(&router, get("/setup", None)).await;
    assert!(
        page.body.contains("/auth/setup/session"),
        "the page checks the session on load"
    );

    // No cookie: not a session.
    let r = send(&router, get("/auth/setup/session", None)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    let r = send(
        &router,
        get("/auth/setup/session", Some("wrapt_setup=nope")),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");

    // After the exchange the cookie is a live session; the answer carries no body.
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let r = send(&router, get("/auth/setup/session", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{r:?}");
    assert!(r.body.is_empty());

    // Once setup is complete nothing answers.
    f.identity.seed_users(&seeds()).await.unwrap();
    let r = send(&router, get("/auth/setup/session", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
}

#[tokio::test]
async fn the_page_redirects_while_pending_with_an_admin_and_is_gone_when_complete() {
    let (f, router) = env().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    // Seeding completed setup: 404.
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/");
}

// --- POST /auth/setup/exchange --------------------------------------------------------------------

#[tokio::test]
async fn the_exchange_sets_the_setup_cookie_and_answers_204() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let r = send(&router, exchange(&token)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{r:?}");
    let cookie = r.set_cookie("wrapt_setup").expect("the cookie");
    for attr in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=3600"] {
        assert!(cookie.contains(attr), "{cookie}");
    }
    assert!(!cookie.contains("Secure"), "plain on the loopback origin");
    assert!(r.body.is_empty());
    assert!(!r.body.contains(&token));
}

#[tokio::test]
async fn the_exchange_cookie_is_host_prefixed_on_https() {
    let f = fixture_with(https_config(), vec![]).await;
    let router = f.identity.router();
    let token = issue(&f).await;
    let r = send(
        &router,
        post(
            "/auth/setup/exchange",
            &json!({"token": token}),
            Some("https://wrapt.example"),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{r:?}");
    let cookie = r.set_cookie("__Host-wrapt_setup").expect("the cookie");
    assert!(cookie.contains("Secure") && cookie.contains("Path=/") && !cookie.contains("Domain"));
}

#[tokio::test]
async fn a_foreign_origin_is_refused_on_both_posts() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let r = send(
        &router,
        post(
            "/auth/setup/exchange",
            &json!({"token": token}),
            Some("https://evil.example"),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let cookie = setup_cookie(&router, &token).await;
    let r = send(
        &router,
        post(
            "/auth/setup/admin",
            &admin_body(),
            Some("https://evil.example"),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &router,
        post("/auth/setup/admin", &admin_body(), None, Some(&cookie)),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "no Origin and no fetch metadata"
    );
    let n: i64 = query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn every_bad_token_gets_one_uniform_400() {
    let (f, router) = env().await;
    let good = issue(&f).await;
    let mut answers = Vec::new();
    for bad in [
        "",
        "wsetup_",
        "garbage",
        &format!("wsetup_{}", "B".repeat(43)),
        &format!("{good}z"),
    ] {
        let r = send(&router, exchange(bad)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {r:?}");
        assert!(r.set_cookies().is_empty());
        answers.push(r.body);
    }
    // A used token answers the same.
    query("UPDATE identity.setup_token SET used_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    let r = send(&router, exchange(&good)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    answers.push(r.body);
    assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:?}");
    let body: Value = serde_json::from_str(&answers[0]).unwrap();
    assert_eq!(body, json!({"error": "invalid_or_expired"}));
    // A body that is not JSON of the right shape is a different, request-shaped error.
    let r = send(
        &router,
        post(
            "/auth/setup/exchange",
            &json!({"token": 5}),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

// --- POST /auth/setup/admin -----------------------------------------------------------------------

#[tokio::test]
async fn the_admin_post_creates_the_admin_signs_them_in_and_answers_the_redirect() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let r = send(
        &router,
        post(
            "/auth/setup/admin",
            &admin_body(),
            Some(ORIGIN),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body, json!({"redirect": "/"}));
    let session = pair(&r.set_cookie("wrapt_session").expect("the session cookie"));
    assert!(!r.body.contains(&token) && !r.body.contains(PASSWORD));
    // The session cookie is a real session of the new admin.
    assert!(session.starts_with("wrapt_session="), "{session}");
    let signed: i64 = query_scalar(
        "SELECT count(*) FROM identity.session s JOIN identity.\"user\" u ON u.id = s.user_id \
         WHERE u.email = $1 AND s.revoked_at IS NULL",
    )
    .bind(EMAIL)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(signed, 1);
    // The setup cookie is cleared, the token is burned, and the preset is kept.
    let cleared = r.set_cookie("wrapt_setup").expect("cleared");
    assert!(cleared.contains("Max-Age=0"));
    let live: i64 = query_scalar("SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(live, 0);
    // Setup stays pending with an admin: the page redirects.
    let page = send(&router, get("/setup", None)).await;
    assert_eq!(page.status, StatusCode::FOUND);
    // A second post with the same cookie is the uniform failure.
    let again = send(
        &router,
        post(
            "/auth/setup/admin",
            &admin_body(),
            Some(ORIGIN),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_admin_post_without_a_valid_setup_cookie_is_refused() {
    let (f, router) = env().await;
    issue(&f).await;
    for cookie in [None, Some("wrapt_setup=nope"), Some("other=1")] {
        let r = send(
            &router,
            post("/auth/setup/admin", &admin_body(), Some(ORIGIN), cookie),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
        assert_eq!(
            serde_json::from_str::<Value>(&r.body).unwrap(),
            json!({"error": "invalid_or_expired"})
        );
    }
}

#[tokio::test]
async fn a_weak_password_is_a_422_and_the_token_stays_usable() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let weak = json!({"email": EMAIL, "password": "short"});
    let r = send(
        &router,
        post("/auth/setup/admin", &weak, Some(ORIGIN), Some(&cookie)),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body["error"], "invalid_password");
    assert_eq!(body["code"], "password_too_short");
    let ok = send(
        &router,
        post(
            "/auth/setup/admin",
            &admin_body(),
            Some(ORIGIN),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "{ok:?}");
}

#[tokio::test]
async fn a_provider_choice_without_a_trusted_provider_is_a_422_with_a_stable_code() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let r = send(
        &router,
        post(
            "/auth/setup/admin",
            &json!({"email": EMAIL, "provider": true}),
            Some(ORIGIN),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{r:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&r.body).unwrap()["error"],
        "no_trusted_provider"
    );
}

#[tokio::test]
async fn the_admin_post_accepts_a_urlencoded_form() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("email", EMAIL),
            ("password", PASSWORD),
            ("preset", "company"),
        ])
        .finish();
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/auth/setup/admin")
        .header(
            http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(http::header::ORIGIN, ORIGIN)
        .header(http::header::COOKIE, &cookie)
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut().insert(client(6));
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/");
    assert!(r.set_cookie("wrapt_session").is_some());
}

// --- nothing answers once setup is complete -------------------------------------------------------

#[tokio::test]
async fn after_completion_every_setup_route_is_404() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    f.identity.seed_users(&seeds()).await.unwrap(); // completes setup
    let mut seen: Vec<Resp> = vec![send(&router, get("/setup", None)).await];
    seen.push(send(&router, exchange(&token)).await);
    seen.push(
        send(
            &router,
            post(
                "/auth/setup/admin",
                &admin_body(),
                Some(ORIGIN),
                Some(&cookie),
            ),
        )
        .await,
    );
    for r in &seen {
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
        assert!(r.set_cookies().is_empty());
    }
    // Other methods on the setup paths are not routes either.
    for (method, uri) in [
        (Method::GET, "/auth/setup/exchange"),
        (Method::GET, "/auth/setup/admin"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let r = send(&router, req).await;
        assert!(
            r.status == StatusCode::METHOD_NOT_ALLOWED || r.status == StatusCode::NOT_FOUND,
            "{r:?}"
        );
    }
}

// --- the token never leaks ------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_token_never_appears_in_a_body_a_header_or_a_log() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (f, router) = env().await;
    let token = issue(&f).await;
    let mut responses = vec![send(&router, get("/setup", None)).await];
    let ex = send(&router, exchange(&token)).await;
    let cookie = pair(&ex.set_cookie("wrapt_setup").unwrap());
    responses.push(ex);
    responses.push(send(&router, exchange("wsetup_wrong")).await);
    responses.push(
        send(
            &router,
            post(
                "/auth/setup/admin",
                &admin_body(),
                Some(ORIGIN),
                Some(&cookie),
            ),
        )
        .await,
    );
    let secret = cookie.split_once('=').unwrap().1.to_owned();
    for r in &responses {
        assert!(
            !r.body.contains(&token) && !r.body.contains(PASSWORD),
            "{r:?}"
        );
        for (name, value) in &r.headers {
            let v = value.to_str().unwrap_or_default();
            if name == http::header::SET_COOKIE {
                assert!(!v.contains(&token), "the cookie holds the token");
                continue;
            }
            assert!(!v.contains(&token), "{name} holds the token");
        }
    }
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let events = format!("{:?}", f.sink.events());
    for hidden in [token.as_str(), secret.as_str(), PASSWORD, EMAIL, "$argon2"] {
        assert!(!log.contains(hidden), "a log line holds {hidden}");
        assert!(!events.contains(hidden), "an event holds {hidden}");
    }
}

#[tokio::test]
async fn another_method_is_405_while_pending_and_404_once_complete() {
    let (f, router) = env().await;
    for (method, uri) in [
        (Method::PUT, "/setup"),
        (Method::GET, "/auth/setup/exchange"),
        (Method::DELETE, "/auth/setup/admin"),
    ] {
        let req = || {
            let mut r = Request::builder()
                .method(method.clone())
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            r.extensions_mut().insert(client(5));
            r
        };
        assert_eq!(
            send(&router, req()).await.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {uri}"
        );
        f.identity.seed_users(&seeds()).await.unwrap();
        assert_eq!(
            send(&router, req()).await.status,
            StatusCode::NOT_FOUND,
            "{method} {uri}"
        );
        query("UPDATE identity.instance SET setup_completed_at = NULL")
            .execute(f.test.admin())
            .await
            .unwrap();
    }
}

// --- the first admin, by password and by provider (OS6g D4) ---------------------------------------

#[tokio::test]
async fn a_password_admin_gets_a_session_and_goes_to_the_root() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let r = send(
        &router,
        post(
            "/auth/setup/admin",
            &admin_body(),
            Some(ORIGIN),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&r.body).unwrap()["redirect"],
        "/"
    );
    assert!(r.set_cookie("wrapt_session").is_some(), "a session starts");
    let cleared = r
        .set_cookie("wrapt_setup")
        .expect("the setup cookie is cleared");
    assert!(cleared.contains("Max-Age=0"));
}

#[tokio::test]
async fn a_provider_admin_gets_no_session_and_the_provider_start_path_back_to_setup() {
    let env = support::web::google_env(ORIGIN).await;
    let token = token_of(
        &env.f
            .identity
            .instance()
            .issue_token(false)
            .await
            .unwrap()
            .link,
    );
    let cookie = setup_cookie(&env.router, &token).await;
    let r = send(
        &env.router,
        post(
            "/auth/setup/admin",
            &json!({"email": EMAIL, "provider": true, "preset": "company"}),
            Some(ORIGIN),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&r.body).unwrap()["redirect"],
        "/auth/google?return=%2Fsetup"
    );
    assert!(r.set_cookie("wrapt_session").is_none(), "no session: {r:?}");
    assert!(r.set_cookie("wrapt_setup").unwrap().contains("Max-Age=0"));
    let admins: i64 = query_scalar(
        "SELECT count(*) FROM identity.\"user\" WHERE NOT is_system AND role = 'admin'",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(admins, 1);
    assert_eq!(
        env.f.identity.instance().state().await.unwrap(),
        SetupState::Pending
    );
}

#[tokio::test]
async fn the_admin_post_stores_the_local_preset_and_refuses_an_unknown_one() {
    let (f, router) = env().await;
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let unknown = json!({"email": EMAIL, "password": PASSWORD, "preset": "enterprise"});
    let r = send(
        &router,
        post("/auth/setup/admin", &unknown, Some(ORIGIN), Some(&cookie)),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{r:?}");
    let local = json!({"email": EMAIL, "password": PASSWORD, "preset": "local"});
    let r = send(
        &router,
        post("/auth/setup/admin", &local, Some(ORIGIN), Some(&cookie)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let stored: Option<String> = query_scalar("SELECT preset FROM identity.instance WHERE id")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored.as_deref(), Some("local"));

    // On a loopback Wrapt the one admin is in single-user mode at once, so the same request grants
    // every class permanently and audits it, with no restart or later preset step
    // (admin-menu-groups D5).
    let admin: Uuid = query_scalar("SELECT id FROM identity.\"user\" WHERE email = $1")
        .bind(EMAIL)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let mut held: Vec<(String, String, Uuid, bool)> = query(
        "SELECT data_class, reason, granted_by, expires_at IS NULL AS permanent \
         FROM identity.\"grant\" \
         WHERE principal_kind = 'user' AND principal_id = $1 AND revoked_at IS NULL",
    )
    .bind(admin)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| {
        (
            r.get("data_class"),
            r.get("reason"),
            r.get("granted_by"),
            r.get("permanent"),
        )
    })
    .collect();
    held.sort();
    let mut expected: Vec<(String, String, Uuid, bool)> = DataClass::ALL
        .iter()
        .map(|c| {
            (
                c.as_str().to_owned(),
                "single_user".to_owned(),
                SYSTEM_USER_ID.as_uuid(),
                true,
            )
        })
        .collect();
    expected.sort();
    assert_eq!(held, expected);
    let granted = f
        .sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, IdentityEvent::DataClassGranted { .. }))
        .count();
    assert_eq!(granted, DataClass::ALL.len());
    let classes = f
        .identity
        .principal_for(UserId::from_uuid(admin), PrincipalKind::Session)
        .await
        .unwrap()
        .expect("the admin is active")
        .data_classes;
    assert_eq!(classes, DataClassSet::ALL);
}

// --- OV1b A2: options, the local proof, the login branch and the code page ------------------------

const HOST: &str = "localhost:5173";

/// A request that is proven local: loopback peer, the public host, the public origin.
fn local(method: Method, uri: &str, body: Option<&Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(http::header::HOST, HOST)
        .header(http::header::ORIGIN, ORIGIN);
    if body.is_some() {
        b = b.header(http::header::CONTENT_TYPE, "application/json");
    }
    let mut req = b
        .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40_000,
        ))));
    req
}

#[tokio::test]
async fn options_report_local_for_a_proven_local_request_only() {
    let (_f, router) = env().await;
    let r = send(&router, local(Method::GET, "/auth/options", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        (&body["local"], &body["local_sign_in"]),
        (&json!(true), &json!(false))
    );
    let r = send(&router, get("/auth/options", None)).await;
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        (&body["local"], &body["local_sign_in"]),
        (&json!(false), &json!(false))
    );
}

#[tokio::test]
async fn the_admin_post_accepts_a_proven_local_request_without_a_cookie() {
    let (f, router) = env().await;
    let r = send(
        &router,
        local(Method::POST, "/auth/setup/admin", Some(&admin_body())),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&r.body).unwrap(),
        json!({"redirect": "/"})
    );
    assert!(r.set_cookie("wrapt_session").is_some(), "{r:?}");
    let n: i64 = query_scalar("SELECT count(*) FROM identity.\"user\" WHERE email = $1")
        .bind(EMAIL)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn a_remote_admin_post_without_a_cookie_is_still_invalid_or_expired() {
    let (f, router) = env().await;
    let r = send(
        &router,
        post("/auth/setup/admin", &admin_body(), Some(ORIGIN), None),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&r.body).unwrap(),
        json!({"error": "invalid_or_expired"})
    );
    let n: i64 = query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn login_on_a_fresh_instance_goes_to_setup_with_and_without_the_spa() {
    let (f, router) = env().await;
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/setup");
    let r = send(&router, get("/auth/login?return=%2Ftasks", None)).await;
    assert_eq!(r.location(), "/setup");
    f.identity.set_spa_shell(shell());
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/setup");
}

#[tokio::test]
async fn login_is_unchanged_once_an_admin_exists() {
    let f = fixture_with(support::password::password_config(), vec![]).await;
    let router = f.identity.router();
    let token = issue(&f).await;
    let cookie = setup_cookie(&router, &token).await;
    let r = send(
        &router,
        post(
            "/auth/setup/admin",
            &admin_body(),
            Some(ORIGIN),
            Some(&cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    // Pending with an admin: the sign-in page, not the setup.
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("/auth/password/sign-in"));
}

#[tokio::test]
async fn the_html_page_has_a_code_field_and_names_no_command() {
    let (_f, router) = env().await;
    let r = send(&router, get("/setup", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(!r.body.contains("setup-token") && !r.body.contains("--rotate"));
    assert!(r.body.contains("name=\"code\"") && r.body.contains("Setup code"));
    // The code field takes the bare code or the whole link.
    assert!(r.body.contains("#token="));
    assert!(r.body.contains("data-local=\"0\""), "a remote visitor");
    let r = send(&router, local(Method::GET, "/setup", None)).await;
    assert!(
        r.body.contains("data-local=\"1\""),
        "a proven-local visitor"
    );
}
