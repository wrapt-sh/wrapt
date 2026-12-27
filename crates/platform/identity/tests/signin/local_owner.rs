//! The local owner, local mode and the local sign-in (OV1b plan D6 and D7, task A3):
//! `POST /auth/setup/owner`, `Instance::local_mode`, `POST /auth/local/sign-in`, the step-up page of
//! a `local` session, the serialization of a sign-in against a change that ends local mode and the
//! desktop sign-in of a `local` session. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row as _, query_scalar};
use support::web::{Resp, query_param, send};
use support::{Fixture, MAYA, admin_cx, cookie_pair, fixture, seeds};
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{
    CreateInvites, CreateOutcomeKind, IdentityEvent, InviteDelivery, NewLocalAccount, NewSession,
    UserStatus,
};

const ORIGIN: &str = "http://localhost:5173";
const HOST: &str = "localhost:5173";
const LOCAL: &str = "127.0.0.1";
const REMOTE: &str = "192.0.2.10";

/// A request from `peer`; `headers` are added as given.
fn request(
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    peer: &str,
    body: Option<(&str, String)>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    let body = match body {
        Some((content_type, text)) => {
            b = b.header(header::CONTENT_TYPE, content_type);
            Body::from(text)
        }
        None => Body::empty(),
    };
    let mut req = b.body(body).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 40_000)));
    req
}

/// The headers of a same-origin browser request to this computer.
fn local_headers() -> Vec<(&'static str, &'static str)> {
    vec![("host", HOST), ("origin", ORIGIN)]
}

fn with_cookie<'a>(
    mut headers: Vec<(&'a str, &'a str)>,
    cookie: &'a str,
) -> Vec<(&'a str, &'a str)> {
    headers.push(("cookie", cookie));
    headers
}

fn owner_post(headers: &[(&str, &str)], peer: &str) -> Request<Body> {
    request(Method::POST, "/auth/setup/owner", headers, peer, None)
}

fn json_post(uri: &str, headers: &[(&str, &str)], peer: &str, body: &Value) -> Request<Body> {
    request(
        Method::POST,
        uri,
        headers,
        peer,
        Some(("application/json", body.to_string())),
    )
}

struct Env {
    f: Fixture,
    router: Router,
}

async fn env() -> Env {
    let f = fixture().await;
    let router = f.identity.router();
    Env { f, router }
}

fn json_of(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {r:?}"))
}

/// The owner post from this computer: the response, which carries the owner's session cookie.
async fn create_owner(env: &Env) -> Resp {
    let mut headers = local_headers();
    headers.push(("content-type", "application/json"));
    let r = send(&env.router, owner_post(&headers, LOCAL)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    r
}

/// The `name=value` cookie of the session an owner post set.
fn session_cookie(env: &Env, r: &Resp) -> String {
    let set = r
        .set_cookie(env.f.identity.session_cookie_name())
        .unwrap_or_else(|| panic!("no session cookie: {r:?}"));
    cookie_pair(&set).to_owned()
}

async fn owner_id(f: &Fixture) -> UserId {
    let id: uuid::Uuid = query_scalar("SELECT local_owner_id FROM identity.instance")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    UserId::from_uuid(id)
}

async fn admins(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system AND role = 'admin'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn live_sessions(f: &Fixture, method: &str) -> i64 {
    query_scalar(
        "SELECT count(*) FROM identity.session WHERE sign_in_method = $1 AND revoked_at IS NULL",
    )
    .bind(method)
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn all_sessions(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.session")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn request_ctx() -> SessionRequest<'static> {
    SessionRequest {
        presented: None,
        ip: None,
        user_agent: None,
    }
}

/// A `local` session started like the sign-in does, for tests that need a second one.
async fn local_session(f: &Fixture) -> NewSession {
    f.identity
        .instance()
        .local_sign_in(&request_ctx())
        .await
        .unwrap()
        .expect("local mode holds")
}

// --- the migration -------------------------------------------------------------------------------

#[tokio::test]
async fn the_migration_adds_the_owner_column_and_the_local_method() {
    let env = env().await;
    let present: bool = query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
         WHERE table_schema = 'identity' AND table_name = 'instance' AND column_name = 'local_owner_id')",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert!(present);
    let none: Option<uuid::Uuid> = query_scalar("SELECT local_owner_id FROM identity.instance")
        .fetch_one(env.f.test.admin())
        .await
        .unwrap();
    assert!(none.is_none());
    // A `local` session is accepted by the check (the owner post writes one).
    create_owner(&env).await;
    assert_eq!(live_sessions(&env.f, "local").await, 1);
    // Both checks are validated.
    let invalid: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conname IN \
         ('session_sign_in_method_check', 'desktop_login_sign_in_method_check') AND NOT convalidated",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(invalid, 0);
}

// --- POST /auth/setup/owner ------------------------------------------------------------------------

#[tokio::test]
async fn a_local_owner_post_creates_the_owner_with_a_local_session() {
    let env = env().await;
    let f = &env.f;
    let token = f.identity.instance().issue_token(false).await.unwrap();
    f.sink.take();
    let r = create_owner(&env).await;
    assert_eq!(json_of(&r), json!({"redirect": "/setup"}));
    assert!(
        r.set_cookie("wrapt_setup")
            .is_some_and(|c| c.contains("Max-Age=0"))
    );

    let row = sqlx::query(
        "SELECT id, role, status, email, handle, display_name, onboarded_at IS NOT NULL AS onboarded \
         FROM identity.\"user\" WHERE NOT is_system",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let id: uuid::Uuid = row.get("id");
    assert_eq!(row.get::<String, _>("role"), "admin");
    assert_eq!(row.get::<String, _>("status"), "active");
    assert_eq!(row.get::<String, _>("email"), "owner@local.invalid");
    assert_eq!(row.get::<String, _>("handle"), "@owner");
    assert_eq!(row.get::<String, _>("display_name"), "Owner");
    assert!(row.get::<bool, _>("onboarded"));
    assert_eq!(owner_id(f).await.as_uuid(), id);

    let credentials: i64 = query_scalar("SELECT count(*) FROM identity.credential")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(credentials, 0, "no credential");
    let preset: String = query_scalar("SELECT preset FROM identity.instance")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(preset, "local");
    let live_tokens: i64 =
        query_scalar("SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(live_tokens, 0, "every setup token is burned");
    let _ = token;
    assert!(f.sink.events().iter().any(
        |e| matches!(e, IdentityEvent::LocalOwnerCreated { user_id } if user_id.as_uuid() == id)
    ));
    assert_eq!(live_sessions(f, "local").await, 1);
    let setup = f.identity.instance().state().await.unwrap();
    assert_eq!(setup, wrapt_identity::SetupState::Pending);
}

#[tokio::test]
async fn a_remote_owner_post_is_refused_and_creates_nothing() {
    let env = env().await;
    let r = send(&env.router, owner_post(&local_headers(), REMOTE)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    let r = send(
        &env.router,
        request(
            Method::POST,
            "/auth/setup/owner",
            &local_headers(),
            REMOTE,
            Some(("application/json", "{}".to_owned())),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(json_of(&r), json!({"error": "not_local"}));
    assert_eq!(admins(&env.f).await, 0);
    assert_eq!(all_sessions(&env.f).await, 0);
}

#[tokio::test]
async fn a_cross_site_or_rebinding_owner_post_is_refused() {
    let env = env().await;
    let json = [("content-type", "application/json")];
    for headers in [
        vec![("host", HOST), ("origin", "https://evil.example")],
        vec![("host", "evil.example:5173"), ("origin", ORIGIN)],
        vec![("host", HOST), ("sec-fetch-site", "cross-site")],
        // No origin evidence at all: not same origin.
        vec![("host", HOST)],
    ] {
        let mut all = json.to_vec();
        all.extend(headers);
        let r = send(&env.router, owner_post(&all, LOCAL)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    }
    assert_eq!(admins(&env.f).await, 0);
}

#[tokio::test]
async fn a_second_owner_post_says_admin_exists() {
    let env = env().await;
    create_owner(&env).await;
    let mut headers = local_headers();
    headers.push(("content-type", "application/json"));
    let r = send(&env.router, owner_post(&headers, LOCAL)).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{r:?}");
    assert_eq!(json_of(&r), json!({"error": "admin_exists"}));
    assert_eq!(admins(&env.f).await, 1);
}

#[tokio::test]
async fn the_owner_post_is_not_found_once_setup_is_complete() {
    let env = env().await;
    support::complete_setup_row(&env.f).await;
    let r = send(&env.router, owner_post(&local_headers(), LOCAL)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    let r = send(&env.router, owner_post(&local_headers(), REMOTE)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    assert_eq!(admins(&env.f).await, 0);
}

#[tokio::test]
async fn a_concurrent_owner_post_and_admin_post_make_exactly_one_admin() {
    for _ in 0..4 {
        let env = env().await;
        let mut headers = local_headers();
        headers.push(("content-type", "application/json"));
        let admin = json_post(
            "/auth/setup/admin",
            &headers,
            LOCAL,
            &json!({"email": "ada@wrapt.example", "display_name": "Ada Quill",
                    "password": support::password::PASSWORD, "preset": "personal"}),
        );
        let (a, b) = tokio::join!(
            send(&env.router, owner_post(&headers, LOCAL)),
            send(&env.router, admin)
        );
        let ok = [a.status, b.status]
            .iter()
            .filter(|s| **s == StatusCode::OK)
            .count();
        assert_eq!(ok, 1, "{a:?} {b:?}");
        assert_eq!(admins(&env.f).await, 1);
    }
}

// --- local mode ------------------------------------------------------------------------------------

#[tokio::test]
async fn local_mode_holds_for_the_owner_alone() {
    let env = env().await;
    let f = &env.f;
    assert_eq!(f.identity.instance().local_mode().await.unwrap(), None);
    create_owner(&env).await;
    let owner = owner_id(f).await;
    assert_eq!(
        f.identity.instance().local_mode().await.unwrap(),
        Some(owner)
    );

    // A second active person ends it.
    f.identity.seed_users(&seeds()[..1]).await.unwrap();
    assert_eq!(f.identity.instance().local_mode().await.unwrap(), None);
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(MAYA.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    // A deactivated second person does not.
    assert_eq!(
        f.identity.instance().local_mode().await.unwrap(),
        Some(owner)
    );
}

#[tokio::test]
async fn local_mode_ends_when_the_owner_is_deactivated() {
    let env = env().await;
    create_owner(&env).await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(owner_id(&env.f).await.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_eq!(env.f.identity.instance().local_mode().await.unwrap(), None);
}

#[tokio::test]
async fn auth_options_offer_the_local_sign_in_only_in_local_mode_on_this_computer() {
    let env = env().await;
    let options = |headers: Vec<(&'static str, &'static str)>, peer: &'static str| {
        let router = env.router.clone();
        async move {
            let r = send(
                &router,
                request(Method::GET, "/auth/options", &headers, peer, None),
            )
            .await;
            json_of(&r)
        }
    };
    let body = options(vec![("host", HOST)], LOCAL).await;
    assert_eq!(body["local_sign_in"], false, "no local mode yet: {body}");
    create_owner(&env).await;
    let body = options(vec![("host", HOST)], LOCAL).await;
    assert_eq!(
        (body["local"].clone(), body["local_sign_in"].clone()),
        (json!(true), json!(true))
    );
    let body = options(vec![("host", HOST)], REMOTE).await;
    assert_eq!(
        (body["local"].clone(), body["local_sign_in"].clone()),
        (json!(false), json!(false))
    );
    env.f.identity.seed_users(&seeds()[..1]).await.unwrap();
    let body = options(vec![("host", HOST)], LOCAL).await;
    assert_eq!(
        (body["local"].clone(), body["local_sign_in"].clone()),
        (json!(true), json!(false))
    );
}

// --- POST /auth/local/sign-in ----------------------------------------------------------------------

fn sign_in_post(headers: &[(&str, &str)], peer: &str, body: &Value) -> Request<Body> {
    let mut all = headers.to_vec();
    all.push(("content-type", "application/json"));
    json_post("/auth/local/sign-in", &all, peer, body)
}

#[tokio::test]
async fn the_local_sign_in_starts_a_new_session_and_revokes_the_presented_one() {
    let env = env().await;
    let first = create_owner(&env).await;
    let cookie = session_cookie(&env, &first);
    let r = send(
        &env.router,
        sign_in_post(
            &with_cookie(local_headers(), &cookie),
            LOCAL,
            &json!({"return": "/tasks"}),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r), json!({"redirect": "/tasks"}));
    let fresh = session_cookie(&env, &r);
    assert_ne!(fresh, cookie);
    assert_eq!(
        live_sessions(&env.f, "local").await,
        1,
        "the presented one is revoked"
    );
    assert_eq!(all_sessions(&env.f).await, 2);
    let auth_fresh: bool = query_scalar(
        "SELECT count(*) FILTER (WHERE auth_time IS NOT NULL AND revoked_at IS NULL) = 1 FROM identity.session",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert!(auth_fresh, "the new session has an auth_time");
}

#[tokio::test]
async fn a_form_post_of_the_local_sign_in_redirects() {
    let env = env().await;
    create_owner(&env).await;
    let mut headers = local_headers();
    headers.push(("sec-fetch-site", "same-origin"));
    // A browser form post under `Referrer-Policy: no-referrer` sends `Origin: null`.
    let headers: Vec<_> = headers
        .into_iter()
        .filter(|(n, _)| *n != "origin")
        .collect();
    let mut headers = headers;
    headers.push(("origin", "null"));
    let r = send(
        &env.router,
        request(
            Method::POST,
            "/auth/local/sign-in",
            &headers,
            LOCAL,
            Some((
                "application/x-www-form-urlencoded",
                "return=%2Fnotes".to_owned(),
            )),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/notes");
    assert!(r.set_cookie(env.f.identity.session_cookie_name()).is_some());
}

#[tokio::test]
async fn a_foreign_return_value_falls_back_to_the_root() {
    let env = env().await;
    create_owner(&env).await;
    let r = send(
        &env.router,
        sign_in_post(
            &local_headers(),
            LOCAL,
            &json!({"return": "https://evil.example/x"}),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r), json!({"redirect": "/"}));
}

#[tokio::test]
async fn the_local_sign_in_is_refused_with_the_same_404_everywhere_else() {
    let env = env().await;
    create_owner(&env).await;
    let before = all_sessions(&env.f).await;
    let body = json!({"return": "/"});
    let cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (local_headers(), REMOTE),
        (
            vec![("host", "evil.example:5173"), ("origin", ORIGIN)],
            LOCAL,
        ),
        (
            vec![("host", HOST), ("origin", "https://evil.example")],
            LOCAL,
        ),
        (
            vec![("host", HOST), ("sec-fetch-site", "cross-site")],
            LOCAL,
        ),
        (vec![("host", HOST)], LOCAL),
    ];
    let mut answers = Vec::new();
    for (headers, peer) in &cases {
        let r = send(&env.router, sign_in_post(headers, peer, &body)).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{headers:?} {r:?}");
        assert!(r.set_cookies().is_empty(), "{r:?}");
        answers.push(r);
    }
    // Outside local mode: a second active person.
    env.f.identity.seed_users(&seeds()[..1]).await.unwrap();
    let r = send(&env.router, sign_in_post(&local_headers(), LOCAL, &body)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    answers.push(r);
    // One answer for every refusal (the page's CSP nonce differs per response).
    assert!(
        answers
            .iter()
            .all(|r| r.body.contains("There is nothing here.") && r.set_cookies().is_empty()),
        "{answers:?}"
    );
    assert_eq!(all_sessions(&env.f).await, before, "no session was started");
}

#[tokio::test]
async fn the_local_sign_in_before_any_owner_is_a_404() {
    let env = env().await;
    let r = send(
        &env.router,
        sign_in_post(&local_headers(), LOCAL, &json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
}

#[tokio::test]
async fn the_local_sign_in_is_refused_once_the_account_exists() {
    let env = env().await;
    create_owner(&env).await;
    let owner = owner_id(&env.f).await;
    let made = env
        .f
        .identity
        .create_local_account(
            &admin_cx(&env.f, owner, 60),
            &request_ctx(),
            NewLocalAccount {
                email: "ada@wrapt.example",
                display_name: Some("Ada Fictional"),
                password: "velvet-harbor-58-quartz", // gitleaks:allow
            },
        )
        .await
        .unwrap();
    assert!(
        made.set_cookie
            .starts_with(env.f.identity.session_cookie_name()),
        "{made:?}"
    );
    assert_eq!(env.f.identity.instance().local_mode().await.unwrap(), None);
    // The conversion revoked the local session and started a password one.
    assert_eq!(live_sessions(&env.f, "local").await, 0);
    assert_eq!(live_sessions(&env.f, "password").await, 1);
    let before = all_sessions(&env.f).await;
    let r = send(
        &env.router,
        sign_in_post(&local_headers(), LOCAL, &json!({"return": "/"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    assert!(r.set_cookies().is_empty(), "{r:?}");
    assert_eq!(all_sessions(&env.f).await, before, "no session was started");
    assert!(
        env.f.sink.events().iter().any(
            |e| matches!(e, IdentityEvent::LocalAccountCreated { user_id } if *user_id == owner)
        ),
        "LocalAccountCreated is recorded"
    );
}

// --- the sign-in pages -----------------------------------------------------------------------------

#[tokio::test]
async fn the_step_up_page_confirms_a_local_session_with_one_button() {
    let env = env().await;
    let first = create_owner(&env).await;
    let cookie = session_cookie(&env, &first);
    let uri = "/auth/login?step_up=1&return=%2Fadmin";
    let r = send(
        &env.router,
        request(
            Method::GET,
            uri,
            &with_cookie(vec![("host", HOST)], &cookie),
            LOCAL,
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("Confirm it is you"), "{}", r.body);
    assert!(r.body.contains("Continue on this computer"), "{}", r.body);
    assert!(
        r.body.contains("action=\"/auth/local/sign-in\""),
        "{}",
        r.body
    );
    assert!(r.body.contains("value=\"/admin\""), "{}", r.body);
    // The mockup's branded card with its explanatory copy, not the generic page.
    assert!(r.body.contains("class=\"brand\""), "{}", r.body);
    assert!(
        r.body.contains(
            "Confirm that you are using Wrapt on this computer. This keeps sensitive actions, \
             such as creating your account, behind a fresh sign-in."
        ),
        "{}",
        r.body
    );
    assert_eq!(r.body.matches("<h1>").count(), 1, "{}", r.body);
    assert!(!r.body.contains("#1f4fd8"), "{}", r.body);

    // Nothing local for a remote request, even with the cookie.
    let r = send(
        &env.router,
        request(
            Method::GET,
            uri,
            &with_cookie(vec![("host", HOST)], &cookie),
            REMOTE,
            None,
        ),
    )
    .await;
    assert!(!r.body.contains("/auth/local/sign-in"), "{}", r.body);
    assert!(!r.body.contains("Continue on this computer"), "{}", r.body);
}

#[tokio::test]
async fn the_server_sign_in_page_offers_continue_on_this_computer_only_when_local() {
    let env = env().await;
    create_owner(&env).await;
    let page = |peer: &'static str| {
        let router = env.router.clone();
        async move {
            send(
                &router,
                request(Method::GET, "/auth/login", &[("host", HOST)], peer, None),
            )
            .await
        }
    };
    let r = page(LOCAL).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("Continue on this computer"), "{}", r.body);
    let r = page(REMOTE).await;
    assert!(!r.body.contains("Continue on this computer"), "{}", r.body);
}

// --- serialization ---------------------------------------------------------------------------------

/// A local sign-in that read local mode and then waited for the instance lock must recheck it: a
/// change that ended local mode (here: clearing the owner and revoking the local sessions, as the
/// account creation of task A4 does) leaves no live `local` session.
#[tokio::test]
async fn a_local_sign_in_that_loses_the_race_leaves_no_local_session() {
    let env = env().await;
    let first = create_owner(&env).await;
    let cookie = session_cookie(&env, &first);
    let identity = env.f.identity.clone();

    let mut holder = env.f.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM identity.instance WHERE id FOR UPDATE")
        .fetch_one(&mut *holder)
        .await
        .unwrap();

    let headers = {
        let mut h = http::HeaderMap::new();
        h.insert(
            header::COOKIE,
            http::HeaderValue::from_str(&cookie).unwrap(),
        );
        h
    };
    let task = tokio::spawn(async move {
        identity
            .instance()
            .local_sign_in(&SessionRequest {
                presented: Some(&headers),
                ip: None,
                user_agent: None,
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !task.is_finished(),
        "the sign-in waits for the instance lock"
    );

    sqlx::query("UPDATE identity.instance SET local_owner_id = NULL")
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("UPDATE identity.session SET revoked_at = now() WHERE sign_in_method = 'local'")
        .execute(&mut *holder)
        .await
        .unwrap();
    holder.commit().await.unwrap();

    let outcome = task.await.unwrap().unwrap();
    assert!(outcome.is_none(), "the sign-in lost: it creates nothing");
    assert_eq!(live_sessions(&env.f, "local").await, 0);
    assert_eq!(all_sessions(&env.f).await, 1);
}

// --- the desktop sign-in ---------------------------------------------------------------------------

fn s256(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
}

const VERIFIER: &str = "verifier-0001-vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv";
const BINDING: &str = "binding-0001-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REDIRECT: &str = "http://127.0.0.1:43111/cb";
const STATE: &str = "state-0123456789_abcdef-XYZ";

/// The approving session approves a desktop login and the redirect's code comes back.
async fn desktop_code(env: &Env, session: &NewSession, cookie: &str) -> String {
    let body = json!({
        "state": STATE,
        "redirect_uri": REDIRECT,
        "code_challenge": s256(VERIFIER),
        "binding_hash": s256(BINDING),
        "decision": "allow",
    });
    let mut headers = local_headers();
    headers.push(("cookie", cookie));
    headers.push(("x-csrf-token", &session.info.csrf_token));
    let r = send(
        &env.router,
        json_post("/auth/desktop/authorize", &headers, LOCAL, &body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let redirect = json_of(&r)["redirect"].as_str().unwrap().to_owned();
    query_param(&redirect, "code").unwrap()
}

fn token_post(code: &str, peer: &str) -> Request<Body> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", VERIFIER),
            ("redirect_uri", REDIRECT),
        ])
        .finish();
    request(
        Method::POST,
        "/auth/desktop/token",
        &[("host", HOST)],
        peer,
        Some(("application/x-www-form-urlencoded", body)),
    )
}

fn desktop_session_post(ticket: &str, peer: &str) -> Request<Body> {
    json_post(
        "/auth/desktop/session",
        &local_headers(),
        peer,
        &json!({"ticket": ticket, "binding": BINDING}),
    )
}

async fn ticket(env: &Env) -> String {
    let session = local_session(&env.f).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    let code = desktop_code(env, &session, &cookie).await;
    let r = send(&env.router, token_post(&code, LOCAL)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    json_of(&r)["ticket"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_desktop_login_approved_by_a_local_session_is_redeemed_locally() {
    let env = env().await;
    create_owner(&env).await;
    let ticket = ticket(&env).await;
    let r = send(&env.router, desktop_session_post(&ticket, LOCAL)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.set_cookie(env.f.identity.session_cookie_name()).is_some());
    let method: String = query_scalar(
        "SELECT sign_in_method FROM identity.session WHERE revoked_at IS NULL ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(method, "local");
}

#[tokio::test]
async fn a_remote_redemption_of_a_local_desktop_login_is_refused() {
    let env = env().await;
    create_owner(&env).await;
    let session = local_session(&env.f).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    let code = desktop_code(&env, &session, &cookie).await;
    let r = send(&env.router, token_post(&code, REMOTE)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(json_of(&r), json!({"error": "invalid_grant"}));

    // A ticket redeemed from a remote peer is refused as well.
    let ticket = ticket(&env).await;
    let before = all_sessions(&env.f).await;
    let r = send(&env.router, desktop_session_post(&ticket, REMOTE)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(all_sessions(&env.f).await, before);
    assert_eq!(
        live_sessions(&env.f, "local").await,
        3,
        "no local session for a remote peer"
    );
}

#[tokio::test]
async fn a_redemption_after_local_mode_ended_is_refused() {
    let env = env().await;
    create_owner(&env).await;
    let session = local_session(&env.f).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    let code = desktop_code(&env, &session, &cookie).await;
    let ticket = ticket(&env).await;
    // Local mode ends: a second active person joins.
    env.f.identity.seed_users(&seeds()[..1]).await.unwrap();
    assert_eq!(env.f.identity.instance().local_mode().await.unwrap(), None);
    let r = send(&env.router, token_post(&code, LOCAL)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    let before = all_sessions(&env.f).await;
    let r = send(&env.router, desktop_session_post(&ticket, LOCAL)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(all_sessions(&env.f).await, before);
}

// --- no-account mode never comes back (OV5d, product decision O5 a) ---------------------------------------

#[tokio::test]
async fn deactivating_every_other_member_never_returns_to_no_account_mode() {
    let env = env().await;
    create_owner(&env).await;
    let owner = owner_id(&env.f).await;
    let cx = admin_cx(&env.f, owner, 60);
    env.f
        .identity
        .create_local_account(
            &cx,
            &request_ctx(),
            NewLocalAccount {
                email: "ada@wrapt.example",
                display_name: Some("Ada Fictional"),
                password: "velvet-harbor-58-quartz", // gitleaks:allow
            },
        )
        .await
        .unwrap();
    assert_eq!(env.f.identity.instance().local_mode().await.unwrap(), None);

    // A second member is invited and joins.
    let out = env
        .f
        .identity
        .create_invites(
            &cx,
            CreateInvites {
                emails: vec!["lena@wrapt.example".to_owned()],
                role: Role::Member,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    let token = out[0].issued.as_ref().expect("invited").token.clone();
    let joined = env
        .f
        .identity
        .redeem_invite_with_password(
            &token,
            Some("Lena Fictional"),
            "harbor-velvet-85-quartz", // gitleaks:allow
            &request_ctx(),
        )
        .await
        .unwrap();

    // The owner is now the only other active person; deactivating the member leaves one.
    env.f
        .identity
        .set_status(&cx, joined.user_id, UserStatus::Deactivated)
        .await
        .unwrap();
    let active: i64 = query_scalar(
        "SELECT count(*) FROM identity.\"user\" WHERE status = 'active' AND NOT is_system",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(active, 1, "only the owner is left");

    // Local mode does not return: it is derived from `local_owner_id`, which stays cleared.
    assert_eq!(env.f.identity.instance().local_mode().await.unwrap(), None);
    let owner_column: Option<uuid::Uuid> =
        query_scalar("SELECT local_owner_id FROM identity.instance")
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert!(owner_column.is_none());
    let before = all_sessions(&env.f).await;
    let r = send(
        &env.router,
        sign_in_post(&local_headers(), LOCAL, &json!({"return": "/"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    assert!(r.set_cookies().is_empty(), "{r:?}");
    assert_eq!(all_sessions(&env.f).await, before, "no session was started");

    // A new invite is not refused as `account_required`.
    let again = env
        .f
        .identity
        .create_invites(
            &cx,
            CreateInvites {
                emails: vec!["omar@wrapt.example".to_owned()],
                role: Role::Member,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    assert_eq!(again[0].kind, CreateOutcomeKind::Invited);
}
