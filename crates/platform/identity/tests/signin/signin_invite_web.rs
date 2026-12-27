//! The invite endpoints and the callback's invite refusals over a fake Google issuer
//! (ADR-0109 §3, plan §3.2). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use serde_json::{Value, json};
use support::web::{GoogleEnv, Resp, cookie_header, get, google_env, post_json, query_param, send};
use support::{MAYA, admin_cx, advance, seeds};
use url::Url;
use wrapt_core::principal::Role;
use wrapt_identity::{CreateInvites, InviteDelivery, invite_token_hash};

const ORIGIN: &str = "http://localhost:5173";
const RETRY_COOKIE: &str = "wrapt_invite_retry";

async fn env() -> GoogleEnv {
    let env = google_env(ORIGIN).await;
    env.f.identity.seed_users(&seeds()).await.unwrap();
    env
}

async fn invite(env: &GoogleEnv, email: &str, role: Role) -> String {
    let out = env
        .f
        .identity
        .create_invites(
            &admin_cx(&env.f, MAYA, 60),
            CreateInvites {
                emails: vec![email.to_owned()],
                role,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    out[0].issued.as_ref().unwrap().token.clone()
}

fn json_of(resp: &Resp) -> Value {
    serde_json::from_str(&resp.body).unwrap_or_else(|_| panic!("not JSON: {resp:?}"))
}

async fn preview(env: &GoogleEnv, token: &str) -> Resp {
    send(
        &env.router,
        post_json(
            "/auth/invite/preview",
            &json!({"token": token}).to_string(),
            ORIGIN,
            None,
        ),
    )
    .await
}

async fn start(env: &GoogleEnv, body: &str, cookie: Option<&str>) -> Resp {
    send(
        &env.router,
        post_json("/auth/invite/start", body, ORIGIN, cookie),
    )
    .await
}

/// Starts with `body`, plays the browser at Google as `email`, and calls back.
async fn round_trip(
    env: &GoogleEnv,
    body: &str,
    cookie: Option<&str>,
    sub: &str,
    email: &str,
    hd: Option<&str>,
) -> Resp {
    let started = start(env, body, cookie).await;
    assert_eq!(started.status, StatusCode::OK, "{started:?}");
    let url = Url::parse(json_of(&started)["authorization_url"].as_str().unwrap()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = started.set_cookie("wrapt_oidc").expect("a binding cookie");
    env.issuer.update(|s| {
        s.sub = sub.to_owned();
        s.email = email.to_owned();
        s.hd = hd.map(str::to_owned);
    });
    let code = env.issuer.approve(&url);
    let uri = format!("/auth/callback?code={code}&state={state}");
    send(&env.router, get(&uri, Some(&cookie_header(&[binding])))).await
}

#[tokio::test]
async fn preview_answers_for_a_known_token_and_a_uniform_404_otherwise() {
    let env = env().await;
    let token = invite(&env, "ada@wrapt.example", Role::Member).await;
    let ok = preview(&env, &token).await;
    assert_eq!(ok.status, StatusCode::OK, "{ok:?}");
    let body = json_of(&ok);
    assert_eq!(body["state"], "pending");
    assert_eq!(body["email"], "ada@wrapt.example");
    assert_eq!(body["role"], "member");
    assert_eq!(body["invited_by_name"], "Maya Lind");
    assert!(body["expires_at"].is_string());
    assert!(!ok.body.contains(&token));

    advance(&env.f, 25 * 3600);
    assert_eq!(json_of(&preview(&env, &token).await)["state"], "expired");

    let unknown = format!("hrn_inv_{}", "B".repeat(43));
    let a = preview(&env, &unknown).await;
    let b = preview(&env, "garbage").await;
    assert_eq!(a.status, StatusCode::NOT_FOUND);
    assert_eq!(b.status, StatusCode::NOT_FOUND);
    assert_eq!(json_of(&a)["code"], "not_found");
    assert_eq!(a.body, b.body, "unknown and malformed tokens answer alike");
}

#[tokio::test]
async fn the_invite_endpoints_need_the_apps_origin() {
    let env = env().await;
    let token = invite(&env, "ada@wrapt.example", Role::Member).await;
    let foreign = send(
        &env.router,
        post_json(
            "/auth/invite/preview",
            &json!({"token": token}).to_string(),
            "https://evil.example",
            None,
        ),
    )
    .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    let mut req = post_json("/auth/invite/start", "{}", ORIGIN, None);
    req.headers_mut().remove(http::header::ORIGIN);
    assert_eq!(send(&env.router, req).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn start_stores_the_hash_in_the_login_state_and_keeps_the_token_out_of_the_url() {
    let env = env().await;
    let token = invite(&env, "ada@wrapt.example", Role::Member).await;
    let r = start(&env, &json!({"token": token}).to_string(), None).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let url = json_of(&r)["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!url.contains(&token));
    let u = Url::parse(&url).unwrap();
    let scope = query_param(&url, "scope").unwrap();
    assert_eq!(scope, "openid email profile");
    assert_eq!(query_param(&url, "prompt"), None);
    assert_eq!(u.path(), "/authorize");
    assert!(r.set_cookie("wrapt_oidc").is_some());
    let stored: (Option<Vec<u8>>, bool) =
        sqlx::query_as("SELECT invite_hash, prompt_select FROM identity.oidc_login")
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.0.unwrap(), invite_token_hash(&token).to_vec());
    assert!(!stored.1);
}

#[tokio::test]
async fn start_refuses_what_is_not_pending() {
    let env = env().await;
    let token = invite(&env, "ada@wrapt.example", Role::Member).await;
    advance(&env.f, 25 * 3600);
    let expired = start(&env, &json!({"token": token}).to_string(), None).await;
    assert_eq!(expired.status, StatusCode::CONFLICT);
    let body = json_of(&expired);
    assert_eq!(body["code"], "conflict");
    assert_eq!(body["state"], "expired");

    let unknown = start(
        &env,
        &json!({"token": format!("hrn_inv_{}", "C".repeat(43))}).to_string(),
        None,
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    // An empty body with no retry cookie has nothing to start from.
    assert_eq!(start(&env, "{}", None).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_member_invite_signs_in_and_lands_on_welcome_a_guest_on_the_return_path() {
    let env = env().await;
    let token = invite(&env, "ada@wrapt.example", Role::Member).await;
    let cb = round_trip(
        &env,
        &json!({"token": token}).to_string(),
        None,
        "sub-ada",
        "ada@wrapt.example",
        Some("wrapt.example"),
    )
    .await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
    assert_eq!(cb.location(), "/welcome");
    assert!(cb.set_cookie("wrapt_session").is_some());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM identity.oidc_login")
            .fetch_one(env.f.test.admin())
            .await
            .unwrap(),
        0
    );

    let guest = invite(&env, "pal@elsewhere.example", Role::Guest).await;
    let cb = round_trip(
        &env,
        &json!({"token": guest}).to_string(),
        None,
        "sub-pal",
        "pal@elsewhere.example",
        None,
    )
    .await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
    assert_eq!(cb.location(), "/");
}

#[tokio::test]
async fn wrong_account_redirects_sets_the_retry_cookie_and_retry_reasks_with_the_account_chooser() {
    let env = env().await;
    let token = invite(&env, "ada@wrapt.example", Role::Member).await;
    let cb = round_trip(
        &env,
        &json!({"token": token}).to_string(),
        None,
        "sub-bob",
        "bob@wrapt.example",
        Some("wrapt.example"),
    )
    .await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
    assert_eq!(cb.location(), "/login/refused?reason=wrong_account");
    let cookie = cb.set_cookie(RETRY_COOKIE).expect("the retry cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"));
    assert!(cookie.contains("Max-Age=900"), "{cookie}");
    assert!(!cookie.contains(&token));
    assert!(cb.set_cookie("wrapt_session").is_none());
    let header = cookie_header(&[cookie]);

    let retry = send(&env.router, get("/auth/invite/retry", Some(&header))).await;
    assert_eq!(retry.status, StatusCode::OK, "{retry:?}");
    let body = json_of(&retry);
    assert_eq!(body["state"], "pending");
    assert_eq!(body["email"], "ada@wrapt.example");
    assert_eq!(body["role"], "member");
    assert_eq!(body["invited_by_name"], "Maya Lind");

    let again = start(&env, "{}", Some(&header)).await;
    assert_eq!(again.status, StatusCode::OK, "{again:?}");
    let url = json_of(&again)["authorization_url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        query_param(&url, "prompt").as_deref(),
        Some("select_account")
    );
    assert!(!url.contains(&token));
    let stored: Option<Vec<u8>> = sqlx::query_scalar("SELECT invite_hash FROM identity.oidc_login")
        .fetch_one(env.f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored.unwrap(), invite_token_hash(&token).to_vec());

    // No cookie, no retry; a cookie that expired does not work either.
    assert_eq!(
        send(&env.router, get("/auth/invite/retry", None))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    advance(&env.f, 16 * 60);
    assert_eq!(
        send(&env.router, get("/auth/invite/retry", Some(&header)))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        start(&env, "{}", Some(&header)).await.status,
        StatusCode::NOT_FOUND
    );
    // A tampered cookie does not work.
    let forged = header.replace('=', "=x");
    assert_eq!(
        send(&env.router, get("/auth/invite/retry", Some(&forged)))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_invite_family_redirects_to_the_refusal_pages() {
    let env = env().await;

    // Expired.
    let expired = invite(&env, "ada@wrapt.example", Role::Member).await;
    let started = start(&env, &json!({"token": expired}).to_string(), None).await;
    assert_eq!(started.status, StatusCode::OK);
    // The invite lapses while the person is at Google (the login state lives ten minutes).
    sqlx::query("UPDATE identity.invite SET expires_at = created_at + interval '1 second'")
        .execute(env.f.test.admin())
        .await
        .unwrap();
    advance(&env.f, 60);
    let url = Url::parse(json_of(&started)["authorization_url"].as_str().unwrap()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = started.set_cookie("wrapt_oidc").unwrap();
    env.issuer.update(|s| {
        s.sub = "sub-ada".into();
        s.email = "ada@wrapt.example".into();
    });
    let code = env.issuer.approve(&url);
    let cb = send(
        &env.router,
        get(
            &format!("/auth/callback?code={code}&state={state}"),
            Some(&cookie_header(&[binding])),
        ),
    )
    .await;
    assert_eq!(
        cb.location(),
        "/login/refused?reason=invite_expired",
        "{cb:?}"
    );
    assert!(cb.set_cookie(RETRY_COOKIE).is_some());

    // Revoked.
    let to_revoke = invite(&env, "bea@wrapt.example", Role::Member).await;
    let started = start(&env, &json!({"token": to_revoke}).to_string(), None).await;
    let id = env
        .f
        .identity
        .preview_invite(&to_revoke)
        .await
        .unwrap()
        .unwrap()
        .id;
    env.f
        .identity
        .revoke_invite(&admin_cx(&env.f, MAYA, 60), id)
        .await
        .unwrap();
    let url = Url::parse(json_of(&started)["authorization_url"].as_str().unwrap()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = started.set_cookie("wrapt_oidc").unwrap();
    env.issuer.update(|s| {
        s.sub = "sub-bea".into();
        s.email = "bea@wrapt.example".into();
    });
    let code = env.issuer.approve(&url);
    let cb = send(
        &env.router,
        get(
            &format!("/auth/callback?code={code}&state={state}"),
            Some(&cookie_header(&[binding])),
        ),
    )
    .await;
    assert_eq!(
        cb.location(),
        "/login/refused?reason=invite_revoked",
        "{cb:?}"
    );
    assert!(cb.set_cookie(RETRY_COOKIE).is_some());

    // Used: sign in with the token twice (the second login state was started before the first
    // redemption).
    let used = invite(&env, "cee@wrapt.example", Role::Member).await;
    let body = json!({"token": used}).to_string();
    let second = start(&env, &body, None).await;
    let first = round_trip(
        &env,
        &body,
        None,
        "sub-cee",
        "cee@wrapt.example",
        Some("wrapt.example"),
    )
    .await;
    assert_eq!(first.location(), "/welcome");
    let url = Url::parse(json_of(&second)["authorization_url"].as_str().unwrap()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = second.set_cookie("wrapt_oidc").unwrap();
    env.issuer.update(|s| {
        s.sub = "sub-dee".into();
        s.email = "dee@wrapt.example".into();
    });
    let code = env.issuer.approve(&url);
    let cb = send(
        &env.router,
        get(
            &format!("/auth/callback?code={code}&state={state}"),
            Some(&cookie_header(&[binding])),
        ),
    )
    .await;
    assert_eq!(cb.location(), "/login/refused?reason=invite_used", "{cb:?}");
    assert!(cb.set_cookie(RETRY_COOKIE).is_some());
}

#[tokio::test]
async fn not_invited_redirects_and_hints_only_when_the_email_has_a_pending_invite() {
    let env = env().await;
    // No token, no user, no invite for the address.
    let start_url = send(&env.router, get("/auth/google?return=%2F", None)).await;
    assert_eq!(start_url.status, StatusCode::SEE_OTHER);
    let url = Url::parse(start_url.location()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = start_url.set_cookie("wrapt_oidc").unwrap();
    env.issuer.update(|s| {
        s.sub = "sub-zed".into();
        s.email = "zed@wrapt.example".into();
    });
    let code = env.issuer.approve(&url);
    let cb = send(
        &env.router,
        get(
            &format!("/auth/callback?code={code}&state={state}"),
            Some(&cookie_header(&[binding])),
        ),
    )
    .await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
    assert_eq!(cb.location(), "/login/refused?reason=not_invited");
    assert!(cb.set_cookie(RETRY_COOKIE).is_none());

    // The address has a pending invite: the page is told so.
    let _token = invite(&env, "ada@wrapt.example", Role::Member).await;
    let start_url = send(&env.router, get("/auth/google?return=%2F", None)).await;
    let url = Url::parse(start_url.location()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = start_url.set_cookie("wrapt_oidc").unwrap();
    env.issuer.update(|s| {
        s.sub = "sub-ada".into();
        s.email = "ada@wrapt.example".into();
    });
    let code = env.issuer.approve(&url);
    let cb = send(
        &env.router,
        get(
            &format!("/auth/callback?code={code}&state={state}"),
            Some(&cookie_header(&[binding])),
        ),
    )
    .await;
    assert_eq!(
        cb.location(),
        "/login/refused?reason=not_invited&pending_invite=1"
    );
}

#[tokio::test]
async fn refusals_that_are_not_about_invites_keep_the_html_page() {
    let env = env().await;
    // Tom is suspended: today's 403 page, no redirect.
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE email = 'tom@wrapt.example'",
    )
    .execute(env.f.test.admin())
    .await
    .unwrap();
    let start_url = send(&env.router, get("/auth/google?return=%2F", None)).await;
    let url = Url::parse(start_url.location()).unwrap();
    let state = query_param(url.as_str(), "state").unwrap();
    let binding = start_url.set_cookie("wrapt_oidc").unwrap();
    env.issuer.update(|s| {
        s.sub = "sub-tom".into();
        s.email = "tom@wrapt.example".into();
    });
    let code = env.issuer.approve(&url);
    let cb = send(
        &env.router,
        get(
            &format!("/auth/callback?code={code}&state={state}"),
            Some(&cookie_header(&[binding])),
        ),
    )
    .await;
    assert_eq!(cb.status, StatusCode::FORBIDDEN, "{cb:?}");
    assert!(cb.body.contains("suspended"));
}

/// With neither a ticket signing key nor a Google client secret there is no retry-cookie key; a
/// cookie forged under the constant-derived key must not open the retry endpoint.
#[tokio::test]
async fn no_secret_means_no_retry_key_and_a_forged_cookie_is_refused() {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use sha2::{Digest, Sha256};

    fn sha(data: &[u8]) -> [u8; 32] {
        Sha256::digest(data).into()
    }

    let (f, router) = support::web::bare_env().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let out = f
        .identity
        .create_invites(
            &admin_cx(&f, MAYA, 60),
            CreateInvites {
                emails: vec!["ada@wrapt.example".to_owned()],
                role: Role::Member,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    let id = out[0].issued.as_ref().unwrap().invite.id;

    // The key the old code derived from the empty secret.
    let key = sha(b"harness.invite_retry.v1");
    let mut block = [0_u8; 64];
    block[..32].copy_from_slice(&key);
    let payload = format!("{id}.4102444800");
    let mut inner: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(payload.as_bytes());
    let mut outer: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&sha(&inner));
    let mac = URL_SAFE_NO_PAD.encode(sha(&outer));
    let forged = format!("{RETRY_COOKIE}={payload}.{mac}");

    let retry = send(&router, get("/auth/invite/retry", Some(&forged))).await;
    assert_eq!(retry.status, StatusCode::NOT_FOUND, "{retry:?}");
    assert!(!retry.body.contains("ada@wrapt.example"));
}
