//! Password reset (OS6a, ADR-0120 section 3): the mailed link, the admin-issued link, single use,
//! expiry, the policy, revocation, the five-token bound, the minimal page whose token travels in
//! the URL fragment only, erasure and the sweep. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use futures_core::future::BoxFuture;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{query, query_scalar};
use support::password::{
    MAYA_EMAIL, NEW_PASSWORD, ORIGIN, PASSWORD, TOM_EMAIL, client, password_config, password_env,
    sign_in_cookie, sign_in_json,
};
use support::web::{Resp, get, send};
use support::{Fixture, MAYA, TOM, ZOE, admin_cx, advance, authenticate, cx_with, seeds};
use uuid::Uuid;
use wrapt_authz::AuthzError;
use wrapt_core::Clock as _;
use wrapt_core::principal::{PrincipalKind, Role, Scope};
use wrapt_identity::password::{PasswordError, PasswordResetNotifier, ResetNotice};
use wrapt_identity::{
    Authentication, CreatePat, CreateServiceAccount, IdentityError, IdentityEvent,
};

const ZOE_EMAIL: &str = "zoe@wrapt.example";

/// Remembers every notice it is given.
#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<(Uuid, String, String)>>,
}

impl PasswordResetNotifier for Fake {
    fn notify<'a>(&'a self, notice: &'a ResetNotice) -> BoxFuture<'a, ()> {
        self.sent
            .lock()
            .unwrap()
            .push((notice.reset_id, notice.to.clone(), notice.link.clone()));
        Box::pin(async {})
    }
}

impl Fake {
    /// The links delivered so far, waiting (bounded) for `count` of them: the delivery runs after
    /// the answer, so a request never waits for the mail.
    async fn links(&self, count: usize) -> Vec<(Uuid, String, String)> {
        for _ in 0..200 {
            if self.sent.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.sent.lock().unwrap().clone()
    }

    async fn nothing_more(&self, count: usize) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(self.sent.lock().unwrap().len(), count, "an unexpected mail");
    }
}

async fn env() -> (Fixture, Router, Arc<Fake>) {
    let (f, router) = password_env().await;
    let fake = Arc::new(Fake::default());
    f.identity.set_password_reset_notifier(fake.clone());
    (f, router, fake)
}

fn token_of(link: &str) -> String {
    let (path, fragment) = link.split_once('#').expect("a fragment");
    assert!(
        path.ends_with("/auth/password/reset") && !path.contains('?'),
        "{link}"
    );
    let token = fragment.strip_prefix("token=").expect("token=");
    assert!(token.starts_with("wpr_"), "{token}");
    token.to_owned()
}

fn post(uri: &str, body: &Value, origin: Option<&str>, ip: u8) -> Request<Body> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin {
        b = b.header(http::header::ORIGIN, origin);
    }
    let mut req = b.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(client(ip));
    req
}

fn request_reset(email: &str) -> Request<Body> {
    post(
        "/auth/password/reset-request",
        &json!({"email": email}),
        Some(ORIGIN),
        3,
    )
}

fn complete(token: &str, password: &str) -> Request<Body> {
    post(
        "/auth/password/reset",
        &json!({"token": token, "password": password}),
        Some(ORIGIN),
        4,
    )
}

async fn ask(router: &Router, fake: &Fake, email: &str, count: usize) -> String {
    let r = send(router, request_reset(email)).await;
    assert!(r.status.is_success(), "{r:?}");
    let links = fake.links(count).await;
    assert_eq!(links.len(), count, "the link was delivered");
    token_of(&links[count - 1].2)
}

fn sha(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

async fn count(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

fn assert_refused(r: &Resp) {
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body, json!({"error": "invalid_or_expired"}));
}

// --- the request -----------------------------------------------------------------------------

#[tokio::test]
async fn a_known_and_an_unknown_address_get_the_identical_answer() {
    let (_f, router, fake) = env().await;
    let known = send(&router, request_reset(TOM_EMAIL)).await;
    let unknown = send(&router, request_reset("nobody@wrapt.example")).await;
    assert_eq!(known.status, StatusCode::ACCEPTED);
    assert_eq!(known.status, unknown.status);
    assert_eq!(known.body, unknown.body);
    assert_eq!(known.header("content-type"), unknown.header("content-type"));
    // A form post of a page gets one answer for both too.
    let form = |email: &str| {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("email", email)
            .finish();
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/auth/password/reset-request")
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(http::header::ORIGIN, ORIGIN)
            .body(Body::from(body))
            .unwrap();
        req.extensions_mut().insert(client(3));
        req
    };
    let a = send(&router, form(TOM_EMAIL)).await;
    let b = send(&router, form("nobody@wrapt.example")).await;
    // The pages differ only in their per-response nonce.
    let plain = |body: &str| {
        let mut out = String::new();
        let mut rest = body;
        while let Some(i) = rest.find("nonce=\"") {
            out.push_str(&rest[..i]);
            let tail = &rest[i + 7..];
            rest = &tail[tail.find('"').unwrap() + 1..];
        }
        out.push_str(rest);
        out
    };
    assert_eq!((a.status, plain(&a.body)), (b.status, plain(&b.body)));
    assert!(!a.body.contains(TOM_EMAIL));
    // Only the real person got a mail (two requests, two mails).
    assert_eq!(fake.links(2).await.len(), 2);
    fake.nothing_more(2).await;
}

#[tokio::test]
async fn with_mail_off_nothing_is_sent_and_the_answer_is_the_same() {
    let (f, router) = password_env().await; // no notifier
    let known = send(&router, request_reset(TOM_EMAIL)).await;
    let unknown = send(&router, request_reset("nobody@wrapt.example")).await;
    assert_eq!(known.status, StatusCode::ACCEPTED);
    assert_eq!((known.status, &known.body), (unknown.status, &unknown.body));
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.password_reset").await,
        0,
        "a token nobody can receive is not made"
    );
    // The same answer as with a notifier.
    let (_f2, router2, _fake) = env().await;
    let with = send(&router2, request_reset(TOM_EMAIL)).await;
    assert_eq!((known.status, &known.body), (with.status, &with.body));
}

#[tokio::test]
async fn the_link_is_delivered_and_only_the_hash_is_stored() {
    let (f, router, fake) = env().await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    let sent = fake.links(1).await;
    assert_eq!(sent[0].1, TOM_EMAIL);
    #[allow(clippy::type_complexity)]
    let (reset_id, hash, kind, created_by, created, expires, used): (
        Uuid,
        Vec<u8>,
        String,
        Option<Uuid>,
        wrapt_core::time::Timestamp,
        wrapt_core::time::Timestamp,
        Option<wrapt_core::time::Timestamp>,
    ) = sqlx::query_as(
        "SELECT id, token_hash, kind, created_by, created_at, expires_at, used_at \
         FROM identity.password_reset WHERE user_id = $1",
    )
    .bind(TOM.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(reset_id, sent[0].0);
    assert_eq!(hash, sha(&token));
    assert_eq!((kind.as_str(), created_by, used), ("mail", None, None));
    assert_eq!(
        expires.as_jiff().duration_since(created.as_jiff()),
        jiff::SignedDuration::from_secs(3_600)
    );
    let row: String =
        query_scalar("SELECT row_to_json(r)::text FROM identity.password_reset r LIMIT 1")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!row.contains(&token));
    assert!(f.sink.events().iter().any(
        |e| matches!(e, IdentityEvent::PasswordResetRequested { user_id } if *user_id == TOM)
    ));
}

#[tokio::test]
async fn a_suspended_person_gets_no_mail() {
    let (f, router, fake) = env().await;
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let r = send(&router, request_reset(TOM_EMAIL)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    fake.nothing_more(0).await;
}

// --- the completion --------------------------------------------------------------------------

#[tokio::test]
async fn a_token_works_once() {
    let (f, router, fake) = env().await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    let r = send(&router, complete(&token, NEW_PASSWORD)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, NEW_PASSWORD, 7))
            .await
            .status,
        StatusCode::OK
    );
    let again = send(&router, complete(&token, "another-long-pass-99")).await;
    assert_refused(&again);
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, "another-long-pass-99", 8))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let used: Option<wrapt_core::time::Timestamp> =
        query_scalar("SELECT used_at FROM identity.password_reset WHERE user_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(used, Some(f.clock.now()));
    assert!(
        f.sink
            .events()
            .iter()
            .any(|e| matches!(e, IdentityEvent::PasswordResetUsed { user_id } if *user_id == TOM))
    );
}

#[tokio::test]
async fn unknown_malformed_and_expired_tokens_get_the_same_refusal() {
    let (f, router, fake) = env().await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    for bad in [
        "",
        "nonsense",
        "wpr_AAAA",
        &format!("wpr_{}", "A".repeat(43)),
    ] {
        assert_refused(&send(&router, complete(bad, NEW_PASSWORD)).await);
    }
    advance(&f, 3_601);
    assert_refused(&send(&router, complete(&token, NEW_PASSWORD)).await);
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7))
            .await
            .status,
        StatusCode::OK,
        "the old password still works"
    );
}

#[tokio::test]
async fn a_token_works_until_it_expires() {
    let (f, router, fake) = env().await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    advance(&f, 3_599);
    assert_eq!(
        send(&router, complete(&token, NEW_PASSWORD)).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_token_of_a_suspended_or_deactivated_person_is_refused() {
    for status in ["suspended", "deactivated"] {
        let (f, router, fake) = env().await;
        let token = ask(&router, &fake, TOM_EMAIL, 1).await;
        query("UPDATE identity.\"user\" SET status = $2 WHERE id = $1")
            .bind(TOM.as_uuid())
            .bind(status)
            .execute(f.test.admin())
            .await
            .unwrap();
        assert_refused(&send(&router, complete(&token, NEW_PASSWORD)).await);
        let used: Option<wrapt_core::time::Timestamp> =
            query_scalar("SELECT used_at FROM identity.password_reset")
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert!(used.is_none(), "{status}: nothing was consumed");
    }
}

#[tokio::test]
async fn the_policy_applies_and_a_refusal_keeps_the_token() {
    let (_f, router, fake) = env().await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    let maya = ask(&router, &fake, MAYA_EMAIL, 2).await;
    for (token, password, code) in [
        (&token, "short-one", "password_too_short"),
        (&maya, "maya-is-the-best-1", "password_contains_email"),
    ] {
        let r = send(&router, complete(token, password)).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{r:?}");
        let body: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(body["error"], "invalid_password");
        assert_eq!(body["code"], code);
        assert!(!r.body.contains(password));
    }
    for token in [&token, &maya] {
        assert_eq!(
            send(&router, complete(token, NEW_PASSWORD)).await.status,
            StatusCode::OK,
            "the token was not used up by a refused password"
        );
    }
}

#[tokio::test]
async fn a_reset_revokes_sessions_and_session_tokens_bumps_the_version_and_clears_the_lock() {
    let (f, router, fake) = env().await;
    let (_, current) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    let (_, other) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    let (_, maya) = sign_in_cookie(&router, MAYA_EMAIL, PASSWORD).await;
    let headers = |pair: &str| {
        let mut h = http::HeaderMap::new();
        h.insert(http::header::COOKIE, pair.parse().unwrap());
        h
    };
    let Authentication::Session { principal, .. } =
        authenticate(&f.identity, &headers(&current)).await.unwrap()
    else {
        panic!("not a session");
    };
    let cx = wrapt_testkit::ctx_for((*principal).clone(), f.clock.clone());
    f.identity
        .tokens()
        .create(
            &cx,
            CreatePat {
                name: "cli".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    f.identity
        .service_accounts()
        .create(
            &wrapt_testkit::system_ctx(f.clock.clone()),
            CreateServiceAccount {
                name: "ci".to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    // Lock the account with five wrong passwords.
    for _ in 0..5 {
        let r = send(&router, sign_in_json(TOM_EMAIL, "wrong-guess-1234", 9)).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 10))
            .await
            .status,
        StatusCode::TOO_MANY_REQUESTS
    );
    // The person asks for the link, which the lock does not stop.
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    f.sink.take();

    let r = send(&router, complete(&token, NEW_PASSWORD)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");

    for pair in [&current, &other] {
        assert!(matches!(
            authenticate(&f.identity, &headers(pair)).await.unwrap(),
            Authentication::Anonymous
        ));
    }
    assert!(matches!(
        authenticate(&f.identity, &headers(&maya)).await.unwrap(),
        Authentication::Session { .. }
    ));
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.pat WHERE revoked_at IS NULL"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.service_account_token WHERE revoked_at IS NULL"
        )
        .await,
        1
    );
    let reason: String = query_scalar(
        "SELECT DISTINCT revoked_reason FROM identity.session \
         WHERE user_id = $1 AND revoked_at IS NOT NULL",
    )
    .bind(TOM.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(reason, "password_reset");
    let version: i64 = query_scalar("SELECT version FROM identity.credential WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(version, 2);
    // The lock is gone: the person signs in at once, with the new password only.
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, NEW_PASSWORD, 11))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 12))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let events = f.sink.events();
    assert!(events.iter().any(
        |e| matches!(e, IdentityEvent::SessionRevoked { reason, .. } if reason == "password_reset")
    ));
    assert!(events.iter().any(
        |e| matches!(e, IdentityEvent::PatRevoked { reason, .. } if reason == "password_reset")
    ));
}

#[tokio::test]
async fn a_reset_creates_the_first_credential_of_a_person_who_has_none() {
    let (f, router, fake) = env().await;
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.credential").await,
        2
    );
    let token = ask(&router, &fake, ZOE_EMAIL, 1).await;
    let r = send(&router, complete(&token, NEW_PASSWORD)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let version: i64 = query_scalar("SELECT version FROM identity.credential WHERE user_id = $1")
        .bind(ZOE.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(version, 1);
    assert_eq!(
        send(&router, sign_in_json(ZOE_EMAIL, NEW_PASSWORD, 7))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_completed_reset_closes_the_other_open_tokens() {
    let (_f, router, fake) = env().await;
    let first = ask(&router, &fake, TOM_EMAIL, 1).await;
    let second = ask(&router, &fake, TOM_EMAIL, 2).await;
    assert_eq!(
        send(&router, complete(&second, NEW_PASSWORD)).await.status,
        StatusCode::OK
    );
    assert_refused(&send(&router, complete(&first, "another-long-pass-99")).await);
}

#[tokio::test]
async fn at_most_five_live_tokens_per_person_and_the_oldest_goes_first() {
    let (f, router, fake) = env().await;
    let mut tokens = Vec::new();
    for n in 1..=5 {
        advance(&f, 1);
        tokens.push(ask(&router, &fake, TOM_EMAIL, n).await);
    }
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.password_reset").await,
        5
    );
    // The mailed requests stop at five (the throttle); an admin-issued link is the sixth and
    // drops the oldest.
    advance(&f, 1);
    f.identity
        .passwords()
        .issue_reset_for_cli(TOM_EMAIL)
        .await
        .unwrap();
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.password_reset").await,
        5
    );
    assert_refused(&send(&router, complete(&tokens[0], NEW_PASSWORD)).await);
    // The older ones stay valid until used or expired.
    assert_eq!(
        send(&router, complete(&tokens[1], NEW_PASSWORD))
            .await
            .status,
        StatusCode::OK
    );
}

// --- the admin link ---------------------------------------------------------------------------

#[tokio::test]
async fn an_admin_issues_a_link_that_lasts_a_day_and_the_person_uses_it() {
    let (f, router, _fake) = env().await;
    let passwords = f.identity.passwords();
    // A member is refused; a stale admin sign-in and a token are refused.
    let member = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    assert!(matches!(
        passwords.issue_reset_link(&member, ZOE).await.unwrap_err(),
        IdentityError::Authz(AuthzError::Forbidden(_))
    ));
    let stale = admin_cx(&f, MAYA, 3_600);
    assert!(matches!(
        passwords.issue_reset_link(&stale, ZOE).await.unwrap_err(),
        IdentityError::Authz(AuthzError::StepUpRequired)
    ));
    let pat = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, Some(60));
    assert!(passwords.issue_reset_link(&pat, ZOE).await.is_err());
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.password_reset").await,
        0
    );

    let admin = admin_cx(&f, MAYA, 60);
    f.sink.take();
    let issued = passwords.issue_reset_link(&admin, TOM).await.unwrap();
    assert_eq!(
        issued
            .expires_at
            .as_jiff()
            .duration_since(f.clock.now().as_jiff()),
        jiff::SignedDuration::from_secs(24 * 3_600)
    );
    let token = token_of(&issued.link);
    let (kind, created_by, hash): (String, Option<Uuid>, Vec<u8>) = sqlx::query_as(
        "SELECT kind, created_by, token_hash FROM identity.password_reset WHERE user_id = $1",
    )
    .bind(TOM.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(kind, "admin");
    assert_eq!(created_by, Some(MAYA.as_uuid()));
    assert_eq!(hash, sha(&token));
    assert!(f.sink.events().iter().any(|e| matches!(
        e,
        IdentityEvent::PasswordResetLinkIssued { user_id, admin_id }
            if *user_id == TOM && *admin_id == MAYA
    )));
    assert!(
        !format!("{:?}", f.sink.events()).contains(&token),
        "no event carries the token"
    );

    advance(&f, 23 * 3_600);
    assert_eq!(
        send(&router, complete(&token, NEW_PASSWORD)).await.status,
        StatusCode::OK
    );
    // The stored value is a hash only the person's password produced.
    let hash: String = query_scalar("SELECT hash FROM identity.credential WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(hash.starts_with("$argon2id$"));
}

#[tokio::test]
async fn an_admin_link_expires_after_a_day() {
    let (f, router, _fake) = env().await;
    let issued = f
        .identity
        .passwords()
        .issue_reset_link(&admin_cx(&f, MAYA, 60), TOM)
        .await
        .unwrap();
    advance(&f, 24 * 3_600 + 1);
    assert_refused(&send(&router, complete(&token_of(&issued.link), NEW_PASSWORD)).await);
}

#[tokio::test]
async fn the_admin_link_refuses_the_system_user_an_unknown_and_an_inactive_person() {
    let (f, _router, _fake) = env().await;
    let admin = admin_cx(&f, MAYA, 60);
    let passwords = f.identity.passwords();
    for id in [
        wrapt_core::principal::SYSTEM_USER_ID,
        wrapt_core::id::UserId::from_uuid(Uuid::from_u128(77)),
    ] {
        assert!(matches!(
            passwords.issue_reset_link(&admin, id).await.unwrap_err(),
            IdentityError::NotFound
        ));
    }
    query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(passwords.issue_reset_link(&admin, TOM).await.is_err());
}

#[tokio::test]
async fn the_cli_function_issues_a_link_for_an_address() {
    let (f, router, _fake) = env().await;
    let issued = f
        .identity
        .passwords()
        .issue_reset_for_cli(TOM_EMAIL)
        .await
        .unwrap();
    assert_eq!(
        send(&router, complete(&token_of(&issued.link), NEW_PASSWORD))
            .await
            .status,
        StatusCode::OK
    );
    assert!(matches!(
        f.identity
            .passwords()
            .issue_reset_for_cli("nobody@wrapt.example")
            .await
            .unwrap_err(),
        IdentityError::NotFound
    ));
}

// --- the flag, the origin and the page --------------------------------------------------------

#[tokio::test]
async fn with_the_flag_off_every_reset_route_is_404() {
    let mut config = password_config();
    config.password.enabled = false;
    let f = support::fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let router = f.identity.router();
    for req in [
        get("/auth/password/reset", None),
        request_reset(TOM_EMAIL),
        complete("wpr_x", NEW_PASSWORD),
    ] {
        assert_eq!(send(&router, req).await.status, StatusCode::NOT_FOUND);
    }
    let err = f
        .identity
        .passwords()
        .issue_reset_link(&admin_cx(&f, MAYA, 60), TOM)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        IdentityError::Password(PasswordError::Disabled)
    ));
    assert!(matches!(
        f.identity
            .passwords()
            .issue_reset_for_cli(TOM_EMAIL)
            .await
            .unwrap_err(),
        IdentityError::Password(PasswordError::Disabled)
    ));
}

#[tokio::test]
async fn the_post_routes_need_a_same_origin_request() {
    let (_f, router, fake) = env().await;
    for origin in [None, Some("https://evil.example")] {
        for (uri, body) in [
            ("/auth/password/reset-request", json!({"email": TOM_EMAIL})),
            (
                "/auth/password/reset",
                json!({"token": "wpr_x", "password": NEW_PASSWORD}),
            ),
        ] {
            let r = send(&router, post(uri, &body, origin, 3)).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri} {origin:?}");
        }
    }
    fake.nothing_more(0).await;
}

#[tokio::test]
async fn the_page_carries_no_token_and_reads_it_from_the_fragment() {
    let (_f, router, fake) = env().await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    // Even a token in the query string is never echoed into the page.
    for uri in [
        "/auth/password/reset".to_owned(),
        format!("/auth/password/reset?token={token}"),
    ] {
        let r = send(&router, get(&uri, None)).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(!r.body.contains(&token) && !r.body.contains("wpr_"));
        assert!(r.body.contains("location.hash"), "{}", r.body);
        let csp = r.header("content-security-policy");
        assert!(csp.contains("script-src 'nonce-"), "{csp}");
        let nonce = csp
            .split("'nonce-")
            .nth(1)
            .and_then(|s| s.split('\'').next())
            .unwrap();
        assert!(r.body.contains(&format!("<script nonce=\"{nonce}\">")));
        assert!(csp.contains("connect-src 'self'"));
        assert!(
            r.body.contains("/auth/password/reset-request") && r.body.contains("type=\"password\""),
            "both forms are on the page"
        );
    }
    // The page's script sends the token in a JSON body, and that works.
    let r = send(&router, complete(&token, NEW_PASSWORD)).await;
    assert_eq!(r.status, StatusCode::OK);
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body["redirect"], "/auth/login");
}

#[tokio::test]
async fn a_keyed_reset_post_works_like_any_other() {
    // The classifier test in wrapt-http (and the app test) cover the idempotency bypass; here
    // the route simply reads no `Idempotency-Key`.
    let (_f, router, fake) = env().await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    let mut req = complete(&token, NEW_PASSWORD);
    req.headers_mut()
        .insert("idempotency-key", "k-1".parse().unwrap());
    assert_eq!(send(&router, req).await.status, StatusCode::OK);
}

// --- erasure, the sweep and what the logs hold ------------------------------------------------

#[tokio::test]
async fn erasure_deletes_the_credential_and_the_reset_rows() {
    let (f, router, fake) = env().await;
    ask(&router, &fake, TOM_EMAIL, 1).await;
    let before = count(&f, "SELECT count(*) FROM identity.credential").await;
    let done = f
        .identity
        .privacy_erase(&[TOM.as_uuid()], &[], &[], &|_: &str| None)
        .await
        .unwrap();
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.credential WHERE user_id = '0192aaaa-0000-7000-8000-000000000002'"
        )
        .await,
        0
    );
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.password_reset").await,
        0
    );
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.credential").await,
        before - 1
    );
    let tables: Vec<String> = done.iter().map(|d| format!("{d:?}")).collect();
    assert!(
        tables.iter().any(|t| t.contains("identity.credential"))
            && tables.iter().any(|t| t.contains("identity.password_reset")),
        "{tables:?}"
    );
}

#[tokio::test]
async fn the_sweep_prunes_used_or_expired_tokens_a_day_after() {
    let (f, router, fake) = env().await;
    ask(&router, &fake, TOM_EMAIL, 1).await; // expires in an hour
    let used = ask(&router, &fake, MAYA_EMAIL, 2).await;
    send(&router, complete(&used, NEW_PASSWORD)).await;
    let live = f
        .identity
        .passwords()
        .issue_reset_link(&admin_cx(&f, MAYA, 60), ZOE)
        .await
        .unwrap();
    let system = wrapt_testkit::system_ctx(f.clock.clone());
    let none = f.identity.prune_tokens(&system).await.unwrap();
    assert_eq!(none.password_resets, 0);
    advance(&f, 24 * 3_600 + 3_601); // a day past the hour
    let report = f.identity.prune_tokens(&system).await.unwrap();
    assert_eq!(report.password_resets, 2);
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.password_reset").await,
        1
    );
    // The admin link expired only an hour ago, so its row stays for a day after expiry.
    let _ = live;
}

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
async fn events_and_logs_never_hold_a_password_a_token_or_an_address() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (f, router, fake) = env().await;
    // Sign-in (good and bad), change, reset, admin link.
    sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    send(&router, sign_in_json(TOM_EMAIL, "wrong-guess-1234", 9)).await;
    f.identity
        .passwords()
        .change(
            &cx_with(&f, MAYA, Role::Admin, PrincipalKind::Session, Some(60)),
            None,
            &wrapt_identity::password::ChangePassword {
                current: Some(PASSWORD),
                new: "violet-ferry-changed-77x",
            },
        )
        .await
        .unwrap();
    let mailed = ask(&router, &fake, TOM_EMAIL, 1).await;
    send(&router, complete(&mailed, NEW_PASSWORD)).await;
    let issued = f
        .identity
        .passwords()
        .issue_reset_link(&admin_cx(&f, MAYA, 60), ZOE)
        .await
        .unwrap();
    let admin_token = token_of(&issued.link);
    send(&router, complete(&admin_token, "zoe-picked-this-81y")).await; // gitleaks:allow

    let events = format!("{:?}", f.sink.events());
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    for secret in [
        PASSWORD,
        NEW_PASSWORD,
        "violet-ferry-changed-77x",
        "zoe-picked-this-81y",
        "wrong-guess-1234",
        mailed.as_str(),
        admin_token.as_str(),
        "$argon2",
        TOM_EMAIL,
        MAYA_EMAIL,
        ZOE_EMAIL,
    ] {
        assert!(!events.contains(secret), "an event holds {secret}");
        assert!(!log.contains(secret), "a log line holds {secret}");
    }
}

// --- the per-account request throttle (finding 1) ----------------------------------------------

fn request_reset_from(email: &str, ip: u8) -> Request<Body> {
    post(
        "/auth/password/reset-request",
        &json!({"email": email}),
        Some(ORIGIN),
        ip,
    )
}

#[tokio::test]
async fn the_sixth_request_for_one_address_issues_nothing_and_evicts_nothing() {
    let (f, router, fake) = env().await;
    let mut answers = Vec::new();
    for ip in 1..=6u8 {
        let r = send(&router, request_reset_from(TOM_EMAIL, ip)).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
        answers.push((r.status, r.body.clone()));
    }
    let unknown = send(&router, request_reset_from("nobody@wrapt.example", 9)).await;
    answers.push((unknown.status, unknown.body.clone()));
    assert!(
        answers.windows(2).all(|w| w[0] == w[1]),
        "known, unknown and throttled requests answer identically"
    );
    let links = fake.links(5).await;
    fake.nothing_more(5).await;
    assert_eq!(links.len(), 5, "at most five tokens, however many requests");
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.password_reset").await,
        5
    );
    // The extra request evicted nothing: every delivered link is still a stored token.
    for (_, _, link) in &links {
        let found: i64 = query_scalar(
            "SELECT count(*) FROM identity.password_reset WHERE token_hash = $1 AND used_at IS NULL",
        )
        .bind(sha(&token_of(link)))
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        assert_eq!(found, 1, "a link was evicted by a throttled request");
    }
}

#[tokio::test]
async fn the_reset_throttle_locks_for_a_minute_and_then_lets_a_request_through() {
    let (f, router, fake) = env().await;
    for ip in 1..=6u8 {
        send(&router, request_reset_from(TOM_EMAIL, ip)).await;
    }
    fake.nothing_more(5).await;
    advance(&f, 61);
    let r = send(&router, request_reset_from(TOM_EMAIL, 7)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(
        fake.links(6).await.len(),
        6,
        "the lock ended after a minute"
    );
}

#[tokio::test]
async fn a_sign_in_lock_does_not_block_a_reset_request() {
    let (f, router, fake) = env().await;
    for _ in 0..5 {
        let r = send(
            &router,
            support::password::sign_in_json(TOM_EMAIL, "wrong-pass-12345", 5),
        )
        .await;
        assert!(!r.status.is_success());
    }
    let locked = send(
        &router,
        support::password::sign_in_json(TOM_EMAIL, PASSWORD, 6),
    )
    .await;
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS, "{locked:?}");
    let r = send(&router, request_reset_from(TOM_EMAIL, 8)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let token = token_of(&fake.links(1).await[0].2);
    assert_eq!(
        send(&router, complete(&token, NEW_PASSWORD)).await.status,
        StatusCode::OK
    );
    // A completed reset cleared the sign-in lock.
    let again = send(
        &router,
        support::password::sign_in_json(TOM_EMAIL, NEW_PASSWORD, 6),
    )
    .await;
    assert!(
        again.status.is_success() || again.status.is_redirection(),
        "{again:?}"
    );
    let _ = f;
}

#[tokio::test]
async fn a_completed_reset_clears_the_reset_throttle() {
    let (f, router, fake) = env().await;
    for ip in 1..=6u8 {
        send(&router, request_reset_from(TOM_EMAIL, ip)).await;
    }
    let links = fake.links(5).await;
    assert_eq!(
        send(&router, complete(&token_of(&links[0].2), NEW_PASSWORD))
            .await
            .status,
        StatusCode::OK
    );
    let r = send(&router, request_reset_from(TOM_EMAIL, 7)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(fake.links(6).await.len(), 6, "the reset key was cleared");
    let _ = f;
}

// --- two resets of one person never deadlock (finding 4) ---------------------------------------

#[tokio::test]
async fn two_different_tokens_of_one_person_completed_together_leave_one_winner() {
    let (f, router, fake) = env().await;
    let a = ask(&router, &fake, TOM_EMAIL, 1).await;
    let b = ask(&router, &fake, TOM_EMAIL, 2).await;
    // Hold the credential row so both completions are inside their transactions, past whatever
    // they locked first, when it is released: the interleaving that deadlocks a token-first order.
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.credential WHERE user_id = $1 FOR UPDATE")
        .bind(TOM.as_uuid())
        .execute(&mut *hold)
        .await
        .unwrap();
    let ra = tokio::spawn({
        let router = router.clone();
        async move { send(&router, complete(&a, NEW_PASSWORD)).await }
    });
    let rb = tokio::spawn({
        let router = router.clone();
        async move { send(&router, complete(&b, "another-long-pass-99")).await }
    });
    tokio::time::sleep(Duration::from_millis(700)).await;
    hold.commit().await.unwrap();
    let (ra, rb) = (ra.await.unwrap(), rb.await.unwrap());
    let (won, lost) = if ra.status == StatusCode::OK {
        (ra, rb)
    } else {
        (rb, ra)
    };
    assert_eq!(won.status, StatusCode::OK, "{won:?}");
    assert_refused(&lost);
    let version: i64 = query_scalar(
        "SELECT version FROM identity.credential WHERE user_id = $1 AND kind = 'password'",
    )
    .bind(TOM.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(version, 2, "exactly one reset wrote the credential");
}

// --- a personal access token never outlives the reset that should have revoked it (finding 2) --

/// Tom signed in with his password: his session context and cookie header.
async fn tom_session(f: &Fixture, router: &Router) -> wrapt_core::Ctx {
    let (_, cookie) = sign_in_cookie(router, TOM_EMAIL, PASSWORD).await;
    let mut h = http::HeaderMap::new();
    h.insert(http::header::COOKIE, cookie.parse().unwrap());
    let Authentication::Session { principal, .. } = authenticate(&f.identity, &h).await.unwrap()
    else {
        panic!("not a session");
    };
    wrapt_testkit::ctx_for((*principal).clone(), f.clock.clone())
}

fn new_pat() -> CreatePat {
    CreatePat {
        name: "cli".to_owned(),
        scopes: None,
        expires_in_days: None,
    }
}

async fn live_pats(f: &Fixture) -> i64 {
    count(
        f,
        "SELECT count(*) FROM identity.pat WHERE revoked_at IS NULL",
    )
    .await
}

#[tokio::test]
async fn a_token_created_after_the_reset_revoked_its_session_is_refused() {
    let (f, router, _fake) = env().await;
    let cx = tom_session(&f, &router).await;
    // The reset holds the person's row while it revokes; the token request waits behind it and
    // wakes up when the sessions are already revoked.
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.\"user\" WHERE id = $1 FOR NO KEY UPDATE")
        .bind(TOM.as_uuid())
        .execute(&mut *hold)
        .await
        .unwrap();
    let tokens = f.identity.tokens();
    let create = tokens.create(&cx, new_pat());
    let reset = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        query("UPDATE identity.session SET revoked_at = now(), revoked_reason = 'password_reset'")
            .execute(&mut *hold)
            .await
            .unwrap();
        hold.commit().await.unwrap();
    };
    let (created, ()) = tokio::join!(create, reset);
    assert!(created.is_err(), "a token was issued for a revoked session");
    assert_eq!(live_pats(&f).await, 0);
}

#[tokio::test]
async fn a_token_being_created_when_the_reset_starts_is_revoked_by_it() {
    let (f, router, fake) = env().await;
    let cx = tom_session(&f, &router).await;
    let token = ask(&router, &fake, TOM_EMAIL, 1).await;
    let hold = support::HoldSink::new();
    let other = support::with_sink(&f, f.test.db(), hold.clone());
    let tokens = other.tokens();
    let create = tokens.create(&cx, new_pat());
    let reset = async {
        hold.wait_entered().await;
        send(&router, complete(&token, NEW_PASSWORD)).await
    };
    let release = async {
        hold.wait_entered().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        hold.release();
    };
    let (created, reset, ()) = tokio::join!(create, reset, release);
    assert_eq!(reset.status, StatusCode::OK, "{reset:?}");
    let _ = created;
    assert_eq!(live_pats(&f).await, 0, "a token survived the reset");
}
