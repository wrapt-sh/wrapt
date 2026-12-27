//! The passkey button on the server-rendered password step-up page (OS6g-3 S3): the page offers it
//! only to a password session of a person who holds a passkey while the method is on, with one
//! nonce-guarded static script and no inline handler; in every other case it is the page it was
//! before. The routes the script calls are the ones the SPA's confirm page calls. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use support::passkey::{ORIGIN, enable_method, enabled_config, fresh_session, register};
use support::password::client;
use support::virtual_authenticator::VirtualAuthenticator;
use support::web::{Resp, get, send, shell};
use support::{
    Fixture, MAYA, TOM, advance, authenticate, cookie_headers, cookie_pair, fixture_with, seeds,
};
use webauthn_rs::prelude::RequestChallengeResponse;
use wrapt_authz::require_step_up;
use wrapt_core::Clock as _;
use wrapt_identity::{Authentication, PasswordConfig, SignInMethod};

/// The script the page must embed, byte for byte.
const SCRIPT: &str = include_str!("../../src/web/step_up_passkey.js");

/// Password sign-in on, the passkey method on.
async fn env() -> (Fixture, axum::Router) {
    let mut config = enabled_config();
    config.password = PasswordConfig {
        enabled: true,
        ..PasswordConfig::default()
    };
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    enable_method(&f).await;
    let router = f.identity.router();
    (f, router)
}

/// A password session of `user`; returns its cookie pair and CSRF token.
async fn password_session(f: &Fixture, user: wrapt_core::id::UserId) -> (String, String) {
    let session = fresh_session(f, user, SignInMethod::Password).await;
    (
        cookie_pair(&session.set_cookie).to_owned(),
        session.info.csrf_token.clone(),
    )
}

const STEP_UP: &str = "/auth/login?step_up=1&return=%2Fsettings";

fn nonce_of(page: &Resp) -> String {
    let marker = "<style nonce=\"";
    let at = page.body.find(marker).expect("a style nonce") + marker.len();
    page.body[at..].split('"').next().unwrap().to_owned()
}

fn csp(page: &Resp) -> String {
    page.header("content-security-policy").to_owned()
}

/// The page with its random nonce replaced, so two renderings compare.
fn normalised(page: &Resp) -> (String, String) {
    let nonce = nonce_of(page);
    (
        page.body.replace(&nonce, "NONCE"),
        csp(page).replace(&nonce, "NONCE"),
    )
}

fn attribute(body: &str, name: &str) -> String {
    let marker = format!("{name}=\"");
    let at = body.find(&marker).unwrap_or_else(|| panic!("{name}")) + marker.len();
    body[at..].split('"').next().unwrap().to_owned()
}

fn assert_plain_password_page(page: &Resp) {
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("action=\"/auth/password/step-up\""));
    assert!(!page.body.contains("<script"), "{}", page.body);
    assert!(!page.body.contains("id=\"passkey\""));
    assert!(!page.body.contains("Use a passkey"));
    let nonce = nonce_of(page);
    assert_eq!(
        csp(page),
        format!(
            "default-src 'none'; style-src 'nonce-{nonce}'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
        )
    );
}

#[tokio::test]
async fn a_passkey_holder_with_a_password_session_gets_the_button_and_the_static_script() {
    let (f, router) = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let (cookie, csrf) = password_session(&f, TOM).await;
    let page = send(&router, get(STEP_UP, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    // The password form is still there.
    assert!(page.body.contains("action=\"/auth/password/step-up\""));
    assert!(page.body.contains("Use a passkey"));
    assert!(page.body.contains("type=\"button\""));
    assert!(page.body.contains("class=\"secondary\""));
    assert_eq!(attribute(&page.body, "data-csrf"), csrf);
    assert_eq!(attribute(&page.body, "data-return"), "/settings");
    assert!(
        page.body
            .contains("<p id=\"passkey-error\" role=\"status\" hidden></p>")
    );
    // One script, with the page's nonce, and exactly the file.
    let nonce = nonce_of(&page);
    assert_eq!(page.body.matches("<script").count(), 1);
    assert!(
        page.body
            .contains(&format!("<script nonce=\"{nonce}\">{SCRIPT}</script>")),
        "{}",
        page.body
    );
    let policy = csp(&page);
    assert!(
        policy.contains(&format!("script-src 'nonce-{nonce}'")),
        "{policy}"
    );
    assert_eq!(
        policy.matches("nonce-").count(),
        2,
        "style and script only: {policy}"
    );
    assert!(policy.contains("connect-src 'self'"));
    assert!(!policy.contains("unsafe-inline") && !policy.contains("unsafe-eval"));
    // No inline handler of any kind.
    let lower = page.body.to_lowercase();
    for handler in [
        " onclick",
        " onload",
        " onsubmit",
        " onerror",
        "javascript:",
    ] {
        assert!(!lower.contains(handler), "{handler}");
    }
    // The script is static: it names the routes and the data- attributes, nothing of the request.
    assert!(SCRIPT.contains("/auth/passkey/step-up/start"));
    assert!(SCRIPT.contains("/auth/passkey/step-up/finish"));
    assert!(!SCRIPT.contains(&csrf));
}

#[tokio::test]
async fn the_page_is_unchanged_without_the_method_a_passkey_or_with_method_other() {
    // The method is off although the person holds a passkey.
    let (f, router) = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let (tom, _) = password_session(&f, TOM).await;
    let (maya, _) = password_session(&f, MAYA).await;
    // Another person's passkey only: Maya holds none.
    let no_passkey = send(&router, get(STEP_UP, Some(&maya))).await;
    assert_plain_password_page(&no_passkey);
    // `method=other` is the SPA's "use another way": no button for a passkey holder.
    let other = send(
        &router,
        get(
            "/auth/login?step_up=1&method=other&return=%2Fsettings",
            Some(&tom),
        ),
    )
    .await;
    assert_plain_password_page(&other);
    // The same page for both, apart from the nonce and the CSRF token of the session.
    let (a, _) = normalised(&no_passkey);
    let (b, _) = normalised(&other);
    let strip = |s: &str| {
        let at = s.find("name=\"csrf\" value=\"").unwrap() + "name=\"csrf\" value=\"".len();
        let end = at + s[at..].find('"').unwrap();
        format!("{}{}", &s[..at], &s[end..])
    };
    assert_eq!(strip(&a), strip(&b));
    assert!(a.ends_with("<button type=\"submit\">Confirm</button></form></main></body></html>"));

    // Method off (an admin turned the registry row off): the same person, the plain page.
    let (f, router) = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    sqlx::query("UPDATE identity.auth_provider SET enabled = false WHERE kind = 'passkey'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let (tom, _) = password_session(&f, TOM).await;
    let off = send(&router, get(STEP_UP, Some(&tom))).await;
    assert_plain_password_page(&off);
}

#[tokio::test]
async fn another_persons_passkey_does_not_earn_the_button() {
    let (f, router) = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let (maya, _) = password_session(&f, MAYA).await;
    let page = send(&router, get(STEP_UP, Some(&maya))).await;
    assert_plain_password_page(&page);
}

#[tokio::test]
async fn with_the_spa_shell_a_passkey_holder_is_redirected_and_other_shows_the_page_without_the_button()
 {
    let (f, router) = env().await;
    f.identity.set_spa_shell(shell());
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let (cookie, _) = password_session(&f, TOM).await;
    let r = send(&router, get(STEP_UP, Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/login/confirm?return=%2Fsettings");
    let other = send(
        &router,
        get(
            "/auth/login?step_up=1&method=other&return=%2Fsettings",
            Some(&cookie),
        ),
    )
    .await;
    assert_plain_password_page(&other);
}

fn post(uri: &str, body: &Value, cookie: &str, csrf: &str) -> Request<Body> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::ORIGIN, ORIGIN)
        .header(http::header::COOKIE, cookie)
        .header("x-csrf-token", csrf)
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(client(9));
    req
}

#[tokio::test]
async fn the_round_trip_from_the_page_confirms_with_a_fresh_sign_in() {
    let (f, router) = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let (cookie, _) = password_session(&f, TOM).await;
    advance(&f, 20 * 60);
    let page = send(&router, get(STEP_UP, Some(&cookie))).await;
    let csrf = attribute(&page.body, "data-csrf");
    let ret = attribute(&page.body, "data-return");

    // What the script does: start with the page's token, answer, finish with the return path.
    let start = send(
        &router,
        post("/auth/passkey/step-up/start", &json!({}), &cookie, &csrf),
    )
    .await;
    assert_eq!(start.status, StatusCode::OK, "{start:?}");
    let body: Value = serde_json::from_str(&start.body).unwrap();
    let options: RequestChallengeResponse =
        serde_json::from_value(body["options"].clone()).unwrap();
    let credential = serde_json::to_value(va.get(&options).unwrap()).unwrap();
    let finish = send(
        &router,
        post(
            "/auth/passkey/step-up/finish",
            &json!({"challenge_id": body["challenge_id"], "credential": credential, "return": ret}),
            &cookie,
            &csrf,
        ),
    )
    .await;
    assert_eq!(finish.status, StatusCode::OK, "{finish:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&finish.body).unwrap(),
        json!({"redirect": "/settings"})
    );
    let fresh = finish
        .set_cookies()
        .into_iter()
        .find(|c| c.contains("wrapt_session=") && !c.contains("Max-Age=0"))
        .expect("a new session cookie");
    assert_ne!(cookie_pair(&fresh), cookie);
    match authenticate(&f.identity, &cookie_headers(&fresh))
        .await
        .unwrap()
    {
        Authentication::Session { principal, .. } => {
            assert_eq!(principal.auth_time, Some(f.clock.now()));
            assert!(require_step_up(&principal, f.clock.now()).is_ok());
        }
        other => panic!("{other:?}"),
    }
}

// ---- OS6g-4 S2: a passkey session is never left on a dead-end step-up page ----

use std::sync::Arc;
use support::generic::{Multi, multi_with};
use support::magic::{Fake, enable as enable_magic};
use support::password::{PASSWORD, store_password};
use wrapt_core::id::UserId;

const OTHER: &str = "/auth/login?step_up=1&method=other&return=%2Fsettings";

/// The passkey method is the only way in: no password, no provider, no email link.
async fn passkey_only() -> (Fixture, axum::Router) {
    let f = fixture_with(enabled_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    enable_method(&f).await;
    let router = f.identity.router();
    (f, router)
}

/// Stores a passkey row for `user` straight in the table (the ceremony is not under test).
async fn give_passkey(f: &Fixture, user: UserId) {
    sqlx::query(
        "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at)
         VALUES ($1, $2, 'Laptop', $3, '{}'::jsonb, now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(user.as_uuid())
    .bind(vec![7_u8])
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn passkey_cookie(f: &Fixture, user: UserId) -> (String, String) {
    let session = fresh_session(f, user, SignInMethod::Passkey).await;
    (
        cookie_pair(&session.set_cookie).to_owned(),
        session.info.csrf_token.clone(),
    )
}

/// The page is the passkey-only one: the button and the static script, no form of any kind.
fn assert_passkey_only_page(page: &Resp, csrf: &str) {
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("id=\"passkey\""), "{}", page.body);
    assert_eq!(attribute(&page.body, "data-mode"), "only");
    assert_eq!(attribute(&page.body, "data-csrf"), csrf);
    assert_eq!(attribute(&page.body, "data-return"), "/settings");
    assert!(!page.body.contains("<form"), "{}", page.body);
    assert!(!page.body.contains("type=\"password\""));
    let nonce = nonce_of(page);
    assert_eq!(page.body.matches("<script").count(), 1);
    assert!(
        page.body
            .contains(&format!("<script nonce=\"{nonce}\">{SCRIPT}</script>")),
        "{}",
        page.body
    );
    let policy = csp(page);
    assert!(
        policy.contains(&format!("script-src 'nonce-{nonce}'")),
        "{policy}"
    );
    assert!(policy.contains("connect-src 'self'"));
    assert!(!policy.contains("unsafe-inline") && !policy.contains("unsafe-eval"));
    let lower = page.body.to_lowercase();
    for handler in [
        " onclick",
        " onload",
        " onsubmit",
        " onerror",
        "javascript:",
    ] {
        assert!(!lower.contains(handler), "{handler}");
    }
}

#[tokio::test]
async fn a_passkey_session_on_a_passkey_only_instance_gets_the_passkey_page_not_a_503() {
    let (f, router) = passkey_only().await;
    give_passkey(&f, TOM).await;
    let (cookie, csrf) = passkey_cookie(&f, TOM).await;
    // After "Use another way" (`method=other`) with the SPA served, and with no SPA at all.
    let page = send(&router, get(OTHER, Some(&cookie))).await;
    assert_passkey_only_page(&page, &csrf);
    let page = send(&router, get(STEP_UP, Some(&cookie))).await;
    assert_passkey_only_page(&page, &csrf);
    f.identity.set_spa_shell(shell());
    let page = send(&router, get(OTHER, Some(&cookie))).await;
    assert_passkey_only_page(&page, &csrf);
    // Without `method=other` the SPA's confirm page still takes the person (unchanged).
    let r = send(&router, get(STEP_UP, Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::FOUND, "{r:?}");
    assert_eq!(r.location(), "/login/confirm?return=%2Fsettings");
}

#[tokio::test]
async fn a_person_with_a_password_gets_the_list_with_the_passkey_button_beside_it() {
    let (f, router) = env().await; // password sign-in on as well
    give_passkey(&f, TOM).await;
    store_password(&f, TOM, PASSWORD).await;
    let (cookie, csrf) = passkey_cookie(&f, TOM).await;
    let page = send(&router, get(OTHER, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("type=\"password\""), "{}", page.body);
    assert!(page.body.contains("id=\"passkey\""));
    assert_eq!(attribute(&page.body, "data-mode"), "list");
    assert_eq!(attribute(&page.body, "data-csrf"), csrf);
    assert_eq!(page.body.matches("<script").count(), 1);
    assert!(page.body.contains(&format!(
        "<script nonce=\"{}\">{SCRIPT}</script>",
        nonce_of(&page)
    )));
}

/// A generic fixture with password sign-in and the passkey method on and one enabled provider.
async fn password_provider_passkey(spa: bool) -> (Multi, UserId, String, String) {
    let m = multi_with(false, |c| {
        c.passkey.enabled = true;
        c.password = PasswordConfig {
            enabled: true,
            ..PasswordConfig::default()
        };
    })
    .await;
    m.provider("acme", &m.a, true).await;
    enable_method(&m.f).await;
    if spa {
        m.f.identity.set_spa_shell(shell());
    }
    // A person whose only credential is a passkey: no password, no linked identity.
    let ada = m
        .member("ada@wrapt.example", wrapt_core::principal::Role::Member)
        .await;
    give_passkey(&m.f, ada).await;
    let (cookie, csrf) = passkey_cookie(&m.f, ada).await;
    (m, ada, cookie, csrf)
}

#[tokio::test]
async fn a_person_whose_only_credential_is_a_passkey_gets_the_passkey_page_whatever_else_is_on() {
    // Password sign-in and an OIDC provider are on, but this person has neither a password nor a
    // link: the instance's list would be a dead end for them.
    for spa in [false, true] {
        let (m, _ada, cookie, csrf) = password_provider_passkey(spa).await;
        let page = send(&m.router, get(OTHER, Some(&cookie))).await;
        assert_passkey_only_page(&page, &csrf);
    }
    let (m, _ada, cookie, csrf) = password_provider_passkey(false).await;
    let page = send(&m.router, get(STEP_UP, Some(&cookie))).await;
    assert_passkey_only_page(&page, &csrf);
}

#[tokio::test]
async fn a_person_with_a_linked_identity_keeps_the_list_with_the_passkey_button() {
    let (m, ada, cookie, _csrf) = password_provider_passkey(false).await;
    let acme: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM identity.auth_provider WHERE slug = 'acme'")
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
         VALUES ($1, 'ada-at-acme', $2, now(), now())",
    )
    .bind(acme)
    .bind(ada.as_uuid())
    .execute(m.f.test.admin())
    .await
    .unwrap();
    let page = send(&m.router, get(OTHER, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("/auth/oidc/acme"), "{}", page.body);
    assert_eq!(attribute(&page.body, "data-mode"), "list");
}

#[tokio::test]
async fn a_person_without_a_passkey_on_a_passkey_only_instance_still_gets_the_503() {
    let (f, router) = passkey_only().await;
    let (cookie, _) = passkey_cookie(&f, MAYA).await;
    let page = send(&router, get(OTHER, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::SERVICE_UNAVAILABLE, "{page:?}");
    assert!(page.body.contains("No sign-in method is enabled"));
    assert!(!page.body.contains("id=\"passkey\""));
}

#[tokio::test]
async fn an_email_link_session_on_an_email_link_only_instance_is_offered_the_email_link_form() {
    // Pins "not stuck" (ADR-0120 section 3): the generic list carries the form.
    let mut config = enabled_config();
    config.passkey.enabled = false;
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable_magic(&f).await;
    let router = f.identity.router();
    let session = fresh_session(&f, TOM, SignInMethod::MagicLink).await;
    let cookie = cookie_pair(&session.set_cookie).to_owned();
    let page = send(&router, get(STEP_UP, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("action=\"/auth/magic-link/request\""));
    assert!(!page.body.contains("id=\"passkey\""));
}

#[tokio::test]
async fn a_passkey_person_with_a_password_and_google_on_gets_the_list_not_a_google_redirect() {
    let m = multi_with(true, |c| {
        c.passkey.enabled = true;
        c.password = PasswordConfig {
            enabled: true,
            ..PasswordConfig::default()
        };
    })
    .await;
    enable_method(&m.f).await;
    let ada = m
        .member("ada@wrapt.example", wrapt_core::principal::Role::Member)
        .await;
    give_passkey(&m.f, ada).await;
    store_password(&m.f, ada, PASSWORD).await;
    let (cookie, csrf) = passkey_cookie(&m.f, ada).await;
    let page = send(&m.router, get(STEP_UP, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("id=\"passkey\""), "{}", page.body);
    assert_eq!(attribute(&page.body, "data-mode"), "list");
    assert_eq!(attribute(&page.body, "data-csrf"), csrf);
}

#[tokio::test]
async fn a_passkey_person_with_a_link_and_a_sole_provider_gets_the_list_not_a_redirect() {
    // One enabled OIDC provider and nothing else enabled: the sole-provider shortcut would
    // redirect, but this person holds a passkey too.
    let m = multi_with(false, |c| c.passkey.enabled = true).await;
    m.provider("acme", &m.a, true).await;
    enable_method(&m.f).await;
    let ada = m
        .member("ada@wrapt.example", wrapt_core::principal::Role::Member)
        .await;
    give_passkey(&m.f, ada).await;
    let acme: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM identity.auth_provider WHERE slug = 'acme'")
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
         VALUES ($1, 'ada-at-acme', $2, now(), now())",
    )
    .bind(acme)
    .bind(ada.as_uuid())
    .execute(m.f.test.admin())
    .await
    .unwrap();
    let (cookie, _csrf) = passkey_cookie(&m.f, ada).await;
    let page = send(&m.router, get(STEP_UP, Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("id=\"passkey\""), "{}", page.body);
    assert!(page.body.contains("/auth/oidc/acme"), "{}", page.body);
}
