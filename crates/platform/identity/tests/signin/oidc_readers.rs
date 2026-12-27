//! Reader support for `sign_in_method = 'oidc'`: a generic OIDC
//! session and its desktop sign-in carry the registry provider, are read by every reader of this
//! release, and the previous release's decoding of them is pinned and documented. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::web::{origin_env, post_form, query_param, send};
use support::{MAYA, TOM, cookie_headers, cookie_pair, seeds};
use uuid::Uuid;
use wrapt_core::Clock as _;
use wrapt_identity::{Authentication, SignInMethod, StartSession};

const ORIGIN: &str = "http://localhost:5173";
const REDIRECT: &str = "http://127.0.0.1:43111/cb";
const PROVIDER: Uuid = Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_c001);

fn s256(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
}

/// The previous release's `SignInMethod::from_stored`, frozen.
fn previous_from_stored(name: &str) -> Option<&'static str> {
    match name {
        "google" => Some("google"),
        "dev" => Some("dev"),
        "password" => Some("password"),
        _ => None,
    }
}

async fn insert_provider(f: &support::Fixture) {
    sqlx::query(
        "INSERT INTO identity.auth_provider \
         (id, slug, kind, display_name, issuer_url, client_id, created_at, updated_at) \
         VALUES ($1, 'acme', 'oidc', 'Acme', 'https://idp.example', 'client-1', now(), now())",
    )
    .bind(PROVIDER)
    .execute(f.test.admin())
    .await
    .unwrap();
}

#[test]
fn the_method_has_a_stored_name_and_serializes_to_it() {
    assert_eq!(SignInMethod::Oidc.as_str(), "oidc");
    assert_eq!(SignInMethod::Oidc.to_string(), "oidc");
    assert_eq!(
        serde_json::to_value(SignInMethod::Oidc).unwrap(),
        json!("oidc")
    );
}

#[tokio::test]
async fn an_oidc_session_authenticates_and_is_listed_with_its_method_and_provider() {
    let (f, _router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    insert_provider(&f).await;
    let mut start = StartSession::new(TOM, SignInMethod::Oidc);
    start.auth_time = Some(f.clock.now());
    start.provider_id = Some(PROVIDER);
    let s = f.identity.start_session(start).await.unwrap();
    let (method, provider): (String, Option<Uuid>) =
        sqlx::query_as("SELECT sign_in_method, provider_id FROM identity.session WHERE id = $1")
            .bind(s.info.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!((method.as_str(), provider), ("oidc", Some(PROVIDER)));

    let auth = support::authenticate(&f.identity, &cookie_headers(&s.set_cookie))
        .await
        .unwrap();
    let Authentication::Session { principal, session } = auth else {
        panic!("not a session");
    };
    assert_eq!(principal.user_id, TOM);
    let cx = support::member_cx(&f, TOM);
    let list = f
        .identity
        .sessions()
        .list_mine(&cx, Some(&session))
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].sign_in_method, SignInMethod::Oidc);
}

#[tokio::test]
async fn a_session_without_a_provider_stores_null() {
    let (f, _router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let s = support::sign_in(&f, TOM).await;
    let provider: Option<Uuid> =
        query_scalar("SELECT provider_id FROM identity.session WHERE id = $1")
            .bind(s.info.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(provider, None);
}

#[tokio::test]
async fn a_desktop_login_approved_by_an_oidc_session_starts_an_oidc_session_of_the_same_provider() {
    let (f, router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    insert_provider(&f).await;
    let mut start = StartSession::new(MAYA, SignInMethod::Oidc);
    start.auth_time = Some(f.clock.now());
    start.provider_id = Some(PROVIDER);
    let browser = f.identity.start_session(start).await.unwrap();
    let cookie = cookie_pair(&browser.set_cookie).to_owned();

    let verifier = format!("verifier-0001-{}", "v".repeat(40));
    let binding = format!("binding-0001-{}", "b".repeat(40));
    let consent = json!({
        "state": "state-0123456789_abcdef-XYZ",
        "redirect_uri": REDIRECT,
        "code_challenge": s256(&verifier),
        "binding_hash": s256(&binding),
        "decision": "allow",
    });
    let approve = Request::builder()
        .method(Method::POST)
        .uri("/auth/desktop/authorize")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &browser.info.csrf_token)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(consent.to_string()))
        .unwrap();
    let r = send(&router, approve).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    let code = query_param(body["redirect"].as_str().unwrap(), "code").unwrap();

    let (method, provider): (String, Option<Uuid>) =
        sqlx::query_as("SELECT sign_in_method, provider_id FROM identity.desktop_login")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!((method.as_str(), provider), ("oidc", Some(PROVIDER)));

    let r = send(
        &router,
        post_form(
            "/auth/desktop/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", REDIRECT),
            ],
            &[],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let ticket = serde_json::from_str::<Value>(&r.body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    let redeem = Request::builder()
        .method(Method::POST)
        .uri("/auth/desktop/session")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(
            json!({ "ticket": ticket, "binding": binding }).to_string(),
        ))
        .unwrap();
    let r = send(&router, redeem).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let set_cookie = r.set_cookie("wrapt_session").expect("a session cookie");
    let auth = support::authenticate(&f.identity, &cookie_headers(&set_cookie))
        .await
        .unwrap();
    let Authentication::Session { session, .. } = auth else {
        panic!("not a session");
    };
    let (method, provider): (String, Option<Uuid>) =
        sqlx::query_as("SELECT sign_in_method, provider_id FROM identity.session WHERE id = $1")
            .bind(session.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!((method.as_str(), provider), ("oidc", Some(PROVIDER)));
}

/// The previous release (N-1) on the new schema, with a live `oidc` session and desktop row present.
///
/// Result, documented in the ADR-0120 note: the widened checks and the added columns do not stop the
/// previous binary from running. It resolves the cookie of an `oidc` session (resolution never reads
/// the method) and its own writes (frozen below) still insert. What it cannot do is decode the stored
/// method: `/me/sessions` for that person answers an internal error and a desktop redemption of an
/// `oidc` row fails, which is why an admin must disable OIDC providers and revoke `oidc` sessions
/// before a rollback past this release.
#[tokio::test]
async fn the_previous_release_still_runs_beside_oidc_rows_and_cannot_decode_the_method() {
    let (f, _router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    insert_provider(&f).await;
    let mut start = StartSession::new(TOM, SignInMethod::Oidc);
    start.auth_time = Some(f.clock.now());
    start.provider_id = Some(PROVIDER);
    let oidc_session = f.identity.start_session(start).await.unwrap();

    // The previous release's session INSERT (frozen: no provider_id column) still works.
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.session \
         (id, id_hash, user_id, created_at, last_seen_at, idle_expires_at, expires_at, auth_time, \
          csrf_secret, ip, user_agent, sign_in_method) \
         VALUES ($1, $2, $3, now(), now(), now() + interval '1 day', now() + interval '1 day', now(), \
                 $4, NULL, NULL, 'google')",
    )
    .bind(id)
    .bind(Sha256::digest(id.as_bytes()).to_vec())
    .bind(MAYA.as_uuid())
    .bind(Sha256::digest(b"csrf").to_vec())
    .execute(f.test.admin())
    .await
    .unwrap();

    // The previous release's decoding of what is stored.
    let stored: Vec<String> =
        query_scalar("SELECT sign_in_method FROM identity.session ORDER BY 1")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    let decoded: Vec<Option<&str>> = stored.iter().map(|m| previous_from_stored(m)).collect();
    assert_eq!(decoded, [Some("google"), None]);

    // Resolution does not decode the method: the cookie of the oidc session still authenticates.
    assert!(
        support::authenticate(&f.identity, &cookie_headers(&oidc_session.set_cookie))
            .await
            .is_ok()
    );
}
