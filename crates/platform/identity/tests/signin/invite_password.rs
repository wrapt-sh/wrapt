//! Invites beyond Google (OS6d T4, ADR-0120 section 5): the password path, the provider slug of
//! `/auth/invite/start`, `methods` in the preview, the server page and the link form. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use futures_core::future::BoxFuture;
use http::StatusCode;
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::generic::{Multi, binding_name, multi_with};
use support::password::{ORIGIN, sign_in_json};
use support::web::{Resp, cookie_header, get, post_json, query_param, send};
use wrapt_core::principal::Role;
use wrapt_identity::{
    CreateInvites, IdentityConfig, IdentityEvent, InviteDelivery, PasswordConfig, SignupMode,
    SignupNotice, SignupNotifier, UpdateSignupPolicy,
};

const GOOD: &str = "velvet-harbor-58-quartz";
const ADA: &str = "ada@elsewhere.example";

fn password_on(c: &mut IdentityConfig) {
    c.password = PasswordConfig {
        enabled: true,
        ..PasswordConfig::default()
    };
}

/// Password sign-in on, no Google, no `workspace_domains`.
async fn env() -> Multi {
    multi_with(false, |c| {
        password_on(c);
        c.workspace_domains = Vec::new();
    })
    .await
}

async fn issue(m: &Multi, email: &str, role: Role) -> (String, String) {
    let out =
        m.f.identity
            .create_invites(
                &m.admin(),
                CreateInvites {
                    emails: vec![email.to_owned()],
                    role,
                    delivery: InviteDelivery::Link,
                },
            )
            .await
            .unwrap();
    let issued = out[0].issued.as_ref().expect("an invite was issued");
    (issued.token.clone(), issued.link.clone())
}

fn json_of(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or(Value::Null)
}

async fn redeem(m: &Multi, token: &str, password: &str) -> Resp {
    send(
        &m.router,
        post_json(
            "/auth/invite/password",
            &json!({"token": token, "display_name": "Ada Fictional", "password": password})
                .to_string(),
            ORIGIN,
            None,
        ),
    )
    .await
}

async fn count(m: &Multi, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(m.f.test.admin()).await.unwrap()
}

async fn invite_state(m: &Multi) -> (i64, i64) {
    (
        count(
            m,
            "SELECT count(*) FROM identity.invite WHERE redeemed_at IS NULL AND revoked_at IS NULL",
        )
        .await,
        count(
            m,
            "SELECT count(*) FROM identity.invite WHERE redeemed_at IS NOT NULL",
        )
        .await,
    )
}

async fn credentials(m: &Multi) -> i64 {
    count(m, "SELECT count(*) FROM identity.credential").await
}

#[tokio::test]
async fn a_member_invite_is_created_and_redeemed_with_a_password_and_no_google() {
    let m = env().await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let before = m.users().await;
    m.f.sink.take();
    let r = redeem(&m, &token, GOOD).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r)["redirect"], "/welcome");
    assert!(r.set_cookie("wrapt_session").is_some(), "{r:?}");
    assert_eq!(m.users().await, before + 1);
    let (role, invited_by): (String, uuid::Uuid) =
        sqlx::query_as("SELECT role, invited_by FROM identity.\"user\" WHERE email = $1")
            .bind(ADA)
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert_eq!(role, "member");
    assert_eq!(invited_by, support::MAYA.as_uuid());
    assert_eq!(invite_state(&m).await, (0, 1));
    let events = m.f.sink.take();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::InviteRedeemed { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::UserProvisioned { .. }))
    );
    let r = send(&m.router, sign_in_json(ADA, GOOD, 9)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
}

#[tokio::test]
async fn a_guest_invite_redeems_and_lands_on_the_home_page() {
    let m = env().await;
    let (token, _) = issue(&m, ADA, Role::Guest).await;
    let r = redeem(&m, &token, GOOD).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r)["redirect"], "/");
    let role: String = query_scalar("SELECT role FROM identity.\"user\" WHERE email = $1")
        .bind(ADA)
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    assert_eq!(role, "guest");
}

#[tokio::test]
async fn a_form_body_works_like_json() {
    let m = env().await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let before = m.users().await;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([("token", token.as_str()), ("password", GOOD)])
        .finish();
    let mut req = http::Request::builder()
        .method(http::Method::POST)
        .uri("/auth/invite/password")
        .header(
            http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(http::header::ORIGIN, ORIGIN)
        .body(axum::body::Body::from(body))
        .unwrap();
    req.extensions_mut().insert(support::password::client(3));
    let r = send(&m.router, req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(m.users().await, before + 1);
}

#[tokio::test]
async fn wrong_used_revoked_and_expired_tokens_give_the_existing_refusals() {
    let m = env().await;
    let before = m.users().await;
    let unknown = format!("hrn_inv_{}", "B".repeat(43));
    for bad in [unknown.as_str(), "garbage"] {
        let r = redeem(&m, bad, GOOD).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
        assert_eq!(json_of(&r)["error"], "invite_invalid");
    }
    let (used, _) = issue(&m, "used@elsewhere.example", Role::Member).await;
    assert_eq!(redeem(&m, &used, GOOD).await.status, StatusCode::OK);
    let again = redeem(&m, &used, GOOD).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(json_of(&again)["error"], "invite_used");

    let (revoked, _) = issue(&m, "revoked@elsewhere.example", Role::Member).await;
    let id: uuid::Uuid =
        query_scalar("SELECT id FROM identity.invite WHERE email = 'revoked@elsewhere.example'")
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    m.f.identity.revoke_invite(&m.admin(), id).await.unwrap();
    let r = redeem(&m, &revoked, GOOD).await;
    assert_eq!(json_of(&r)["error"], "invite_revoked");

    let (late, _) = issue(&m, "late@elsewhere.example", Role::Member).await;
    support::advance(&m.f, 25 * 3600);
    let r = redeem(&m, &late, GOOD).await;
    assert_eq!(json_of(&r)["error"], "invite_expired");
    assert_eq!(
        m.users().await,
        before + 1,
        "only the first person was created"
    );
}

#[tokio::test]
async fn a_policy_violation_consumes_nothing() {
    let m = env().await;
    let (token, _) = issue(&m, "lindsey@elsewhere.example", Role::Member).await;
    let before = (m.users().await, credentials(&m).await);
    for weak in ["short", "my-Lindsey-passphrase", "unbelievable"] {
        let r = redeem(&m, &token, weak).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{r:?}");
        assert_eq!(json_of(&r)["error"], "invalid_password");
    }
    assert_eq!((m.users().await, credentials(&m).await), before);
    assert_eq!(invite_state(&m).await, (1, 0));
    // The token is still good.
    assert_eq!(redeem(&m, &token, GOOD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn an_address_that_became_a_user_answers_invalid_and_consumes_nothing() {
    let m = env().await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    m.member(ADA, Role::Member).await;
    let before = (m.users().await, credentials(&m).await, m.sessions().await);
    let r = redeem(&m, &token, GOOD).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(json_of(&r)["error"], "invite_invalid");
    assert!(r.set_cookie("wrapt_session").is_none());
    assert_eq!(
        (m.users().await, credentials(&m).await, m.sessions().await),
        before
    );
    assert_eq!(invite_state(&m).await, (1, 0));
}

#[tokio::test]
async fn two_concurrent_redemptions_let_exactly_one_win() {
    let m = env().await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let before = m.users().await;
    let (a, b) = tokio::join!(
        redeem(&m, &token, GOOD),
        redeem(&m, &token, "another-passphrase-77-amber")
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::BAD_REQUEST]);
    assert_eq!(m.users().await, before + 1);
    assert_eq!(credentials(&m).await, 1);
    assert_eq!(invite_state(&m).await, (0, 1));
}

#[tokio::test]
async fn a_missing_or_foreign_origin_consumes_nothing() {
    let m = env().await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let before = (m.users().await, m.sessions().await);
    let body = json!({"token": token, "password": GOOD}).to_string();
    let foreign = send(
        &m.router,
        post_json("/auth/invite/password", &body, "https://evil.example", None),
    )
    .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    let mut req = post_json("/auth/invite/password", &body, ORIGIN, None);
    req.headers_mut().remove(http::header::ORIGIN);
    assert_eq!(send(&m.router, req).await.status, StatusCode::FORBIDDEN);
    assert_eq!((m.users().await, m.sessions().await), before);
    assert_eq!(invite_state(&m).await, (1, 0));
}

#[tokio::test]
async fn the_password_path_is_not_found_when_password_sign_in_is_off() {
    let m = multi_with(false, |c| c.workspace_domains = Vec::new()).await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let r = redeem(&m, &token, GOOD).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    assert_eq!(invite_state(&m).await, (1, 0));
}

struct Mailer;

impl SignupNotifier for Mailer {
    fn notify<'a>(&'a self, _: &'a SignupNotice) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

#[tokio::test]
async fn invites_work_in_every_sign_up_mode() {
    let m = env().await;
    m.f.identity.set_signup_notifier(Arc::new(Mailer));
    for (i, mode) in [
        SignupMode::Closed,
        SignupMode::Domain,
        SignupMode::Approval,
        SignupMode::Invite,
    ]
    .into_iter()
    .enumerate()
    {
        m.f.identity
            .set_signup_policy(
                &m.admin(),
                UpdateSignupPolicy {
                    mode: Some(mode),
                    domains: Some(vec!["mail.example".to_owned()]),
                    domain_role: Some(Role::Member),
                },
                None,
            )
            .await
            .unwrap();
        let email = format!("person{i}@elsewhere.example");
        let (token, _) = issue(&m, &email, Role::Member).await;
        let r = redeem(&m, &token, GOOD).await;
        assert_eq!(r.status, StatusCode::OK, "{mode:?}: {r:?}");
    }
}

#[tokio::test]
async fn preview_lists_the_enabled_methods_and_keeps_its_old_fields() {
    let m = env().await;
    m.provider("acme", &m.a, true).await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let r = send(
        &m.router,
        post_json(
            "/auth/invite/preview",
            &json!({"token": token}).to_string(),
            ORIGIN,
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body = json_of(&r);
    for (field, value) in [
        ("state", "pending"),
        ("email", ADA),
        ("role", "member"),
        ("invited_by_name", "Maya Lind"),
    ] {
        assert_eq!(body[field], value, "{field}");
    }
    assert!(body["expires_at"].is_string());
    let methods = body["methods"].as_array().expect("methods");
    assert_eq!(methods.len(), 2, "{methods:?}");
    assert!(
        methods.contains(&json!({"kind": "oidc", "slug": "acme", "display_name": "Acme acme"}))
    );
    assert!(
        methods
            .contains(&json!({"kind": "password", "slug": "password", "display_name": "Password"}))
    );

    // A disabled method is not listed.
    let m = multi_with(false, |c| c.workspace_domains = Vec::new()).await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let r = send(
        &m.router,
        post_json(
            "/auth/invite/preview",
            &json!({"token": token}).to_string(),
            ORIGIN,
            None,
        ),
    )
    .await;
    assert_eq!(json_of(&r)["methods"], json!([]));
}

async fn start(m: &Multi, body: Value) -> Resp {
    send(
        &m.router,
        post_json("/auth/invite/start", &body.to_string(), ORIGIN, None),
    )
    .await
}

/// Plays the browser at the provider for the invitee and calls back at `callback`.
async fn finish(
    m: &Multi,
    started: &Resp,
    issuer: &support::fake_issuer::FakeIssuer,
    callback: &str,
    verified: bool,
) -> Resp {
    let url = url::Url::parse(json_of(started)["authorization_url"].as_str().unwrap()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = started
        .set_cookie(binding_name(&m.f))
        .expect("a binding cookie");
    issuer.update(|s| {
        s.sub = "acme-ada".to_owned();
        s.email = ADA.to_owned();
        s.hd = None;
        s.email_verified = verified;
    });
    let code = issuer.approve(&url);
    let uri = format!("{callback}?code={code}&state={state}");
    send(&m.router, get(&uri, Some(&cookie_header(&[binding])))).await
}

#[tokio::test]
async fn start_with_a_provider_slug_starts_that_provider_and_the_callback_redeems() {
    let m = env().await;
    m.provider("acme", &m.a, true).await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let s = start(&m, json!({"token": token, "provider": "acme"})).await;
    assert_eq!(s.status, StatusCode::OK, "{s:?}");
    let url = json_of(&s)["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(url.starts_with(&m.a.authorize_endpoint()), "{url}");
    assert!(!url.contains("hd="), "hd is Google-only: {url}");
    assert!(!url.contains(&token), "the token never reaches the URL");
    let done = finish(&m, &s, &m.a, "/auth/oidc/acme/callback", true).await;
    assert_eq!(done.status, StatusCode::SEE_OTHER, "{done:?}");
    assert_eq!(invite_state(&m).await, (0, 1));
    let role: String = query_scalar("SELECT role FROM identity.\"user\" WHERE email = $1")
        .bind(ADA)
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    assert_eq!(role, "member");
}

#[tokio::test]
async fn an_omitted_provider_takes_the_first_enabled_one_and_an_unknown_slug_is_404() {
    let m = env().await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let none = start(&m, json!({"token": token})).await;
    assert_eq!(none.status, StatusCode::SERVICE_UNAVAILABLE, "{none:?}");
    m.provider("acme", &m.a, true).await;
    let s = start(&m, json!({"token": token})).await;
    assert_eq!(s.status, StatusCode::OK, "{s:?}");
    assert!(
        json_of(&s)["authorization_url"]
            .as_str()
            .unwrap()
            .starts_with(&m.a.authorize_endpoint())
    );
    for slug in ["nope", "password"] {
        let r = start(&m, json!({"token": token, "provider": slug})).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{slug}: {r:?}");
    }
}

#[tokio::test]
async fn google_stays_the_default_and_the_only_one_with_a_hosted_domain_hint() {
    let m = multi_with(true, |c| {
        password_on(c);
        c.workspace_domains = vec!["elsewhere.example".to_owned()];
    })
    .await;
    m.provider("acme", &m.b, true).await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let google = start(&m, json!({"token": token})).await;
    let url = json_of(&google)["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(url.starts_with(&m.a.authorize_endpoint()), "{url}");
    assert!(url.contains("hd=elsewhere.example"), "{url}");
    let acme = start(&m, json!({"token": token, "provider": "acme"})).await;
    let url = json_of(&acme)["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(url.starts_with(&m.b.authorize_endpoint()), "{url}");
    assert!(!url.contains("hd="), "{url}");
}

#[tokio::test]
async fn an_unverified_email_is_still_refused_for_an_invite() {
    let m = env().await;
    m.provider("acme", &m.a, true).await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let before = m.users().await;
    let s = start(&m, json!({"token": token, "provider": "acme"})).await;
    let done = finish(&m, &s, &m.a, "/auth/oidc/acme/callback", false).await;
    assert!(done.set_cookie("wrapt_session").is_none(), "{done:?}");
    assert_eq!(m.users().await, before);
    assert_eq!(invite_state(&m).await, (1, 0));
}

#[tokio::test]
async fn the_link_form_follows_the_enabled_methods_and_works_from_the_returned_url() {
    // Password only: the server page.
    let m = env().await;
    let (token, link) = issue(&m, ADA, Role::Member).await;
    assert_eq!(
        link,
        format!("http://localhost:5173/auth/invite/accept#{token}")
    );
    let url = url::Url::parse(&link).unwrap();
    let page = send(&m.router, get(url.path(), None)).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("/auth/invite/preview"));
    assert!(page.body.contains("/auth/invite/password"));
    assert!(page.body.contains("Join with a password"));
    assert!(page.body.contains("Name<input"));
    assert!(
        !page.body.contains("hrn_inv_"),
        "the page never holds a token"
    );
    assert!(
        page.header("content-security-policy")
            .contains("script-src 'nonce-")
    );
    // The page's script posts the fragment; do the same from the returned URL.
    let fragment = url.fragment().unwrap();
    assert_eq!(redeem(&m, fragment, GOOD).await.status, StatusCode::OK);

    // Password plus an external provider: more than one method, so the server chooser.
    m.provider("acme", &m.a, true).await;
    let (token, link) = issue(&m, "second@elsewhere.example", Role::Member).await;
    assert_eq!(
        link,
        format!("http://localhost:5173/auth/invite/accept#{token}")
    );
    let page = send(&m.router, get("/auth/invite/accept", None)).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");

    // Two external providers and no password: the chooser as well.
    let two = multi_with(false, |c| c.workspace_domains = Vec::new()).await;
    two.provider("acme", &two.a, true).await;
    two.provider("globex", &two.b, true).await;
    let (token, link) = issue(&two, ADA, Role::Member).await;
    assert_eq!(
        link,
        format!("http://localhost:5173/auth/invite/accept#{token}")
    );

    // One generic provider and nothing else: the SPA page offers only Google, so the chooser.
    let one = multi_with(false, |c| c.workspace_domains = Vec::new()).await;
    one.provider("acme", &one.a, true).await;
    let (token, link) = issue(&one, ADA, Role::Member).await;
    assert_eq!(
        link,
        format!("http://localhost:5173/auth/invite/accept#{token}")
    );

    // Google configured and the password on: two methods, the chooser.
    let g = multi_with(true, password_on).await;
    let (token, link) = issue(&g, "x@wrapt.example", Role::Member).await;
    assert_eq!(
        link,
        format!("http://localhost:5173/auth/invite/accept#{token}")
    );

    // Google the only method: the SPA link, as before.
    let g = multi_with(true, |_| {}).await;
    let (token, link) = issue(&g, "x@wrapt.example", Role::Member).await;
    assert_eq!(link, format!("http://localhost:5173/invite#{token}"));

    // Nothing enabled: unchanged.
    let n = multi_with(false, |c| c.workspace_domains = Vec::new()).await;
    let (token, link) = issue(&n, ADA, Role::Member).await;
    assert_eq!(link, format!("http://localhost:5173/invite#{token}"));
}

/// An OIDC-only instance has no ticket signing key and no Google secret; the retry cookie must
/// still be set after a wrong-account callback, and the retry endpoint must open.
#[tokio::test]
async fn wrong_account_at_a_generic_provider_sets_a_retry_cookie_without_google_or_tickets() {
    let m = env().await;
    m.provider("acme", &m.a, true).await;
    let (token, _) = issue(&m, ADA, Role::Member).await;
    let s = start(&m, json!({"token": token, "provider": "acme"})).await;
    assert_eq!(s.status, StatusCode::OK, "{s:?}");
    let url = url::Url::parse(json_of(&s)["authorization_url"].as_str().unwrap()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = s.set_cookie(binding_name(&m.f)).expect("a binding cookie");
    m.a.update(|x| {
        x.sub = "acme-bob".to_owned();
        x.email = "bob@elsewhere.example".to_owned();
        x.hd = None;
        x.email_verified = true;
    });
    let code = m.a.approve(&url);
    let uri = format!("/auth/oidc/acme/callback?code={code}&state={state}");
    let cb = send(&m.router, get(&uri, Some(&cookie_header(&[binding])))).await;
    assert_eq!(
        cb.location(),
        "/login/refused?reason=wrong_account",
        "{cb:?}"
    );
    let cookie = cb
        .set_cookie("wrapt_invite_retry")
        .expect("the retry cookie");
    let retry = send(
        &m.router,
        get("/auth/invite/retry", Some(&cookie_header(&[cookie]))),
    )
    .await;
    assert_eq!(retry.status, StatusCode::OK, "{retry:?}");
    assert_eq!(json_of(&retry)["email"], ADA);
}

#[tokio::test]
async fn the_link_is_the_spa_invite_page_whenever_a_web_directory_is_served() {
    // Password only, which otherwise opens the server page.
    let m = env().await;
    m.f.identity.set_spa_shell(support::web::shell());
    let (token, link) = issue(&m, ADA, Role::Member).await;
    assert_eq!(link, format!("http://localhost:5173/invite#{token}"));
}
