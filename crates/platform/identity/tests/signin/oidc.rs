//! Google sign-in against a local fake issuer (plan D11, task F): the authorization request, the
//! callback's checks, the binding cookie and step-up.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use support::fake_issuer::{AuthTime, FakeIssuer, Key, TokenSpec, closed_port_url};
use support::web::{
    GoogleEnv, Resp, attrs, cookie_header, get, google_config, google_env_with_ada as google_env,
    query_param, send,
};
use support::{Fixture, authenticate, cookie_headers, fixture_with};
use url::Url;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_identity::{Authentication, IdentityEvent, SignInMethod};

const HTTP_ORIGIN: &str = "http://localhost:5173";
const HTTPS_ORIGIN: &str = "https://wrapt.example";

/// A started sign-in: what the browser holds after `/auth/google`.
struct Begun {
    authorize: Url,
    state: String,
    set_cookie: String,
    cookie: String,
}

async fn begin(env: &GoogleEnv, ret: &str, step_up: bool) -> Begun {
    let mut uri = format!("/auth/google?return={}", urlencode(ret));
    if step_up {
        uri.push_str("&step_up=1");
    }
    let response = send(&env.router, get(&uri, None)).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{response:?}");
    let authorize = Url::parse(response.location()).unwrap();
    let state = query_param(response.location(), "state").unwrap();
    let name = binding_name(&env.f);
    let set_cookie = response.set_cookie(name).expect("a binding cookie");
    let cookie = cookie_header(std::slice::from_ref(&set_cookie));
    Begun {
        authorize,
        state,
        set_cookie,
        cookie,
    }
}

fn binding_name(f: &Fixture) -> &'static str {
    if f.identity.config().public_origin.scheme() == "https" {
        "__Host-wrapt_oidc"
    } else {
        "wrapt_oidc"
    }
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn callback(env: &GoogleEnv, code: &str, state: &str, cookie: Option<&str>) -> Resp {
    let uri = format!(
        "/auth/callback?code={}&state={}",
        urlencode(code),
        urlencode(state)
    );
    send(&env.router, get(&uri, cookie)).await
}

/// A whole successful browser round trip; returns the callback response.
async fn sign_in(env: &GoogleEnv, ret: &str, step_up: bool) -> Resp {
    let b = begin(env, ret, step_up).await;
    let code = env.issuer.approve(&b.authorize);
    callback(env, &code, &b.state, Some(&b.cookie)).await
}

async fn session_count(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM identity.session")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn login_rows(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM identity.oidc_login")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn clock_secs(f: &Fixture) -> i64 {
    f.clock.now().as_jiff().as_second()
}

fn assert_no_leaks(resp: &Resp, code: &str) {
    assert!(!resp.body.contains(code), "the code leaked");
    assert!(!resp.body.contains("ada@wrapt.example"), "an email leaked");
    assert!(!resp.body.contains("google-sub-1"), "a subject leaked");
}

#[tokio::test]
async fn the_whole_sign_in_ends_with_a_session_and_a_redirect_to_return() {
    let env = google_env(HTTP_ORIGIN).await;
    support::complete_setup_row(&env.f).await;
    // The login page sends Google-only deployments straight to Google.
    let login = send(&env.router, get("/auth/login?return=%2Ftasks", None)).await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    assert_eq!(login.location(), "/auth/google?return=%2Ftasks");

    let b = begin(&env, "/tasks?view=board#top", false).await;
    assert_eq!(login_rows(&env.f).await, 1);
    let code = env.issuer.approve(&b.authorize);
    let cb = callback(&env, &code, &b.state, Some(&b.cookie)).await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
    assert_eq!(cb.location(), "/tasks?view=board#top");
    assert_eq!(login_rows(&env.f).await, 0, "the login row is single use");

    let cookies = cb.set_cookies();
    assert_eq!(cookies.len(), 4, "{cookies:?}");
    let session = cb.set_cookie("wrapt_session").expect("the session cookie");
    assert!(session.contains("HttpOnly") && session.contains("SameSite=Lax"));
    // One-release shims (ADR-0113, ADR-0124): both old session cookies are cleared so they cannot
    // shadow the new one.
    let workplace = cb
        .set_cookie("workplace_session")
        .expect("the Workplace-generation session cookie is cleared");
    assert!(workplace.starts_with("workplace_session=;"), "{workplace}");
    let legacy = cb
        .set_cookie("harness_session")
        .expect("the old session cookie is cleared");
    assert!(legacy.starts_with("harness_session=;"), "{legacy}");
    let cleared = cb
        .set_cookie("wrapt_oidc")
        .expect("the binding cookie is cleared");
    assert!(cleared.starts_with("wrapt_oidc=;"), "{cleared}");
    assert!(attrs(&cleared).contains(&"Max-Age=0".to_owned()));

    let auth = authenticate(&env.f.identity, &cookie_headers(&session))
        .await
        .unwrap();
    let Authentication::Session { principal, .. } = auth else {
        panic!("a session was expected");
    };
    assert_eq!(principal.role, Role::Member);
    assert!(env.f.sink.events().iter().any(|e| matches!(
        e,
        IdentityEvent::SignedIn {
            method: SignInMethod::Google,
            ..
        }
    )));
    assert_eq!(env.issuer.token_hits(), 1);
}

#[tokio::test]
async fn the_authorization_request_carries_pkce_hd_and_the_auth_time_claim() {
    let env = google_env(HTTP_ORIGIN).await;
    let b = begin(&env, "/", false).await;
    let q = |k: &str| query_param(b.authorize.as_str(), k);
    assert!(
        b.authorize
            .as_str()
            .starts_with(&env.issuer.authorize_endpoint())
    );
    assert_eq!(q("response_type").as_deref(), Some("code"));
    assert_eq!(q("client_id").as_deref(), Some("client-id.example"));
    assert_eq!(
        q("redirect_uri").as_deref(),
        Some("http://localhost:5173/auth/callback")
    );
    assert_eq!(q("scope").as_deref(), Some("openid email profile"));
    assert_eq!(q("code_challenge_method").as_deref(), Some("S256"));
    assert_eq!(q("code_challenge").unwrap().len(), 43);
    assert_eq!(q("hd").as_deref(), Some("wrapt.example"));
    assert!(q("state").unwrap().len() >= 32 && q("nonce").unwrap().len() >= 32);
    let claims: serde_json::Value = serde_json::from_str(&q("claims").unwrap()).unwrap();
    assert_eq!(
        claims,
        serde_json::json!({"id_token": {"auth_time": {"essential": true}}})
    );
    assert!(q("max_age").is_none() && q("prompt").is_none());

    // The row stores hashes, the nonce and the verifier, never the state or binding value.
    let (state_hash, binding_hash, step_up): (Vec<u8>, Vec<u8>, bool) =
        sqlx::query_as("SELECT state_hash, binding_hash, step_up FROM identity.oidc_login")
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert_eq!(state_hash.len(), 32);
    assert_eq!(binding_hash.len(), 32);
    assert!(!step_up);
    let (ttl,): (f64,) = sqlx::query_as(
        "SELECT extract(epoch FROM expires_at - created_at)::float8 FROM identity.oidc_login",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert!((ttl - 600.0).abs() < 0.001);
}

#[tokio::test]
async fn step_up_asks_google_for_a_fresh_sign_in() {
    let env = google_env(HTTP_ORIGIN).await;
    let b = begin(&env, "/settings", true).await;
    let q = |k: &str| query_param(b.authorize.as_str(), k);
    assert_eq!(q("max_age").as_deref(), Some("0"));
    assert_eq!(q("prompt").as_deref(), Some("login"));
    assert!(q("claims").is_some());
}

#[tokio::test]
async fn binding_cookie_attributes_for_http_and_https_origins() {
    let env = google_env(HTTP_ORIGIN).await;
    let b = begin(&env, "/", false).await;
    assert!(b.set_cookie.starts_with("wrapt_oidc="));
    let mut a = attrs(&b.set_cookie);
    a.sort();
    assert_eq!(a, ["HttpOnly", "Max-Age=600", "Path=/", "SameSite=Lax"]);

    let env = google_env(HTTPS_ORIGIN).await;
    let b = begin(&env, "/", false).await;
    assert!(b.set_cookie.starts_with("__Host-wrapt_oidc="));
    let mut a = attrs(&b.set_cookie);
    a.sort();
    assert_eq!(
        a,
        [
            "HttpOnly",
            "Max-Age=600",
            "Path=/",
            "SameSite=Lax",
            "Secure"
        ]
    );
    assert!(!b.set_cookie.to_lowercase().contains("domain"));

    // The callback clears it with the same name, path and Secure flag, and sets the session.
    let code = env.issuer.approve(&b.authorize);
    let cb = callback(&env, &code, &b.state, Some(&b.cookie)).await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
    let cleared = cb.set_cookie("__Host-wrapt_oidc").unwrap();
    let mut a = attrs(&cleared);
    a.sort();
    assert_eq!(
        a,
        ["HttpOnly", "Max-Age=0", "Path=/", "SameSite=Lax", "Secure"]
    );
    assert!(cb.set_cookie("__Host-wrapt_session").is_some());
}

#[tokio::test]
async fn bad_state_and_binding_are_refused_without_a_session() {
    let env = google_env(HTTP_ORIGIN).await;

    // An unknown state.
    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    let r = callback(&env, &code, "not-the-state", Some(&b.cookie)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.set_cookie("wrapt_oidc").unwrap().contains("Max-Age=0"));
    assert_no_leaks(&r, &code);

    // No binding cookie, then a wrong one (each consumes the row, so start again each time).
    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    let r = callback(&env, &code, &b.state, None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.set_cookie("wrapt_oidc").unwrap().contains("Max-Age=0"));

    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    let r = callback(&env, &code, &b.state, Some("wrapt_oidc=AAAAAAAA")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // A cookie from another sign-in does not bind this one.
    let other = begin(&env, "/", false).await;
    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    let r = callback(&env, &code, &b.state, Some(&other.cookie)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Missing code, and Google's own error parameter.
    let b = begin(&env, "/", false).await;
    let r = send(
        &env.router,
        get(
            &format!("/auth/callback?state={}", urlencode(&b.state)),
            Some(&b.cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let b = begin(&env, "/", false).await;
    let r = send(
        &env.router,
        get(
            &format!(
                "/auth/callback?error=access_denied&state={}",
                urlencode(&b.state)
            ),
            Some(&b.cookie),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.set_cookie("wrapt_oidc").unwrap().contains("Max-Age=0"));

    assert_eq!(session_count(&env.f).await, 0);
    assert_eq!(
        env.issuer.token_hits(),
        0,
        "nothing reached the token endpoint"
    );
}

#[tokio::test]
async fn a_login_row_is_single_use() {
    let env = google_env(HTTP_ORIGIN).await;
    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    let first = callback(&env, &code, &b.state, Some(&b.cookie)).await;
    assert_eq!(first.status, StatusCode::SEE_OTHER);
    let again = callback(&env, &code, &b.state, Some(&b.cookie)).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(session_count(&env.f).await, 1);
    assert_eq!(env.issuer.token_hits(), 1);
}

#[tokio::test]
async fn an_expired_login_row_is_refused() {
    let env = google_env(HTTP_ORIGIN).await;
    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    support::advance(&env.f, 601);
    let r = callback(&env, &code, &b.state, Some(&b.cookie)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(session_count(&env.f).await, 0);
    assert_eq!(login_rows(&env.f).await, 0);
    // Expired rows are also deleted when the next sign-in starts.
    let b = begin(&env, "/", false).await;
    support::advance(&env.f, 601);
    let _again = begin(&env, "/", false).await;
    assert_eq!(login_rows(&env.f).await, 1, "{}", b.state);
}

#[tokio::test]
async fn token_problems_refuse_the_sign_in_without_a_session() {
    let env = google_env(HTTP_ORIGIN).await;
    let future = clock_secs(&env.f) + 120;
    type Tweak = Box<dyn Fn(&mut TokenSpec)>;
    let cases: Vec<(&str, Tweak, StatusCode)> = vec![
        (
            "wrong nonce",
            Box::new(|s| s.nonce = Some("other-nonce".into())),
            StatusCode::FORBIDDEN,
        ),
        (
            "bad signature",
            Box::new(|s| {
                s.sign_with = Key::Other;
                s.kid = Some(Key::Main.kid().to_owned());
            }),
            StatusCode::FORBIDDEN,
        ),
        (
            "wrong audience",
            Box::new(|s| s.aud = Some("someone-else.example".into())),
            StatusCode::FORBIDDEN,
        ),
        (
            "wrong issuer",
            Box::new(|s| s.iss = Some("https://evil.example".into())),
            StatusCode::FORBIDDEN,
        ),
        (
            "expired token",
            Box::new(|s| s.exp_in = -3600),
            StatusCode::FORBIDDEN,
        ),
        (
            "unverified email",
            Box::new(|s| s.email_verified = false),
            StatusCode::FORBIDDEN,
        ),
        (
            "foreign domain",
            Box::new(|s| s.hd = Some("evil.example".into())),
            StatusCode::FORBIDDEN,
        ),
        (
            "no domain",
            Box::new(|s| s.hd = None),
            StatusCode::FORBIDDEN,
        ),
        (
            "auth_time in the future",
            Box::new(move |s| s.auth_time = AuthTime::At(future)),
            StatusCode::FORBIDDEN,
        ),
        (
            "unknown key",
            Box::new(|s| s.kid = Some("no-such-key".into())),
            StatusCode::FORBIDDEN,
        ),
    ];
    for (name, tweak, status) in cases {
        env.issuer.update(|s| *s = TokenSpec::default());
        env.issuer.update(|s| tweak(s));
        let b = begin(&env, "/", false).await;
        let code = env.issuer.approve(&b.authorize);
        let r = callback(&env, &code, &b.state, Some(&b.cookie)).await;
        assert_eq!(r.status, status, "{name}: {r:?}");
        assert!(
            r.set_cookie("wrapt_oidc").unwrap().contains("Max-Age=0"),
            "{name}"
        );
        assert!(r.set_cookie("wrapt_session").is_none(), "{name}");
        assert_no_leaks(&r, &code);
        assert_eq!(session_count(&env.f).await, 0, "{name}");
    }
}

#[tokio::test]
async fn a_small_auth_time_skew_is_accepted() {
    let env = google_env(HTTP_ORIGIN).await;
    let soon = clock_secs(&env.f) + 30;
    env.issuer.update(|s| s.auth_time = AuthTime::At(soon));
    let r = sign_in(&env, "/", false).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(session_count(&env.f).await, 1);
}

async fn step_up_passes(env: &GoogleEnv, resp: &Resp) -> bool {
    let session = resp.set_cookie("wrapt_session").expect("a session");
    let auth = authenticate(&env.f.identity, &cookie_headers(&session))
        .await
        .unwrap();
    let p = auth.principal().unwrap();
    wrapt_authz::require_step_up(p, env.f.clock.now()).is_ok()
}

#[tokio::test]
async fn a_token_without_auth_time_signs_in_but_cannot_step_up() {
    let env = google_env(HTTP_ORIGIN).await;
    let r = sign_in(&env, "/", false).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(!step_up_passes(&env, &r).await);
    let missing: bool = sqlx::query_scalar("SELECT auth_time IS NULL FROM identity.session")
        .fetch_one(env.f.test.admin())
        .await
        .unwrap();
    assert!(missing, "the creation time never stands in for auth_time");
}

#[tokio::test]
async fn step_up_with_a_fresh_auth_time_passes_and_a_stale_one_does_not() {
    let env = google_env(HTTP_ORIGIN).await;
    let fresh = clock_secs(&env.f) - 30;
    env.issuer.update(|s| s.auth_time = AuthTime::At(fresh));
    let r = sign_in(&env, "/settings", true).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/settings");
    assert!(step_up_passes(&env, &r).await);

    // Sixteen minutes old: the session exists, the page says Google did not report a fresh
    // sign-in and links to the return path.
    let stale = clock_secs(&env.f) - 16 * 60;
    env.issuer.update(|s| s.auth_time = AuthTime::At(stale));
    let r = sign_in(&env, "/settings", true).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(
        r.body.contains("did not report a fresh sign-in"),
        "{}",
        r.body
    );
    assert!(r.body.contains("href=\"/settings\""));
    assert!(!step_up_passes(&env, &r).await);
    assert!(r.set_cookie("wrapt_oidc").unwrap().contains("Max-Age=0"));

    // No claim at all is the same.
    env.issuer.update(|s| s.auth_time = AuthTime::Absent);
    let r = sign_in(&env, "/settings", true).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!step_up_passes(&env, &r).await);
    assert_eq!(session_count(&env.f).await, 3);
}

#[tokio::test]
async fn an_unreachable_issuer_is_a_503_and_is_not_cached() {
    // Discovery fails: nothing is stored.
    let f = {
        let mut cfg = google_config(HTTP_ORIGIN, &FakeIssuer::start().await);
        cfg.google.issuer_url = closed_port_url();
        fixture_with(cfg, vec![]).await
    };
    let router = f.identity.router();
    let r = send(&router, get("/auth/google?return=%2F", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(r.set_cookies().is_empty());
    assert_eq!(login_rows(&f).await, 0);

    // A failed discovery is retried, not remembered.
    let env = google_env(HTTP_ORIGIN).await;
    env.issuer.set_down(true);
    let r = send(&env.router, get("/auth/google?return=%2F", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    env.issuer.set_down(false);
    let r = send(&env.router, get("/auth/google?return=%2F", None)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn an_issuer_that_goes_away_during_the_exchange_is_a_503() {
    let env = google_env(HTTP_ORIGIN).await;
    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    let GoogleEnv { f, issuer, router } = env;
    drop(issuer); // the server stops
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let uri = format!(
        "/auth/callback?code={}&state={}",
        urlencode(&code),
        urlencode(&b.state)
    );
    let r = send(&router, get(&uri, Some(&b.cookie))).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{r:?}");
    assert!(r.set_cookie("wrapt_oidc").unwrap().contains("Max-Age=0"));
    assert_eq!(session_count(&f).await, 0);
}

#[tokio::test]
async fn discovery_and_keys_are_cached_and_refetched_once_for_an_unknown_key() {
    let env = google_env(HTTP_ORIGIN).await;
    assert_eq!(
        sign_in(&env, "/", false).await.status,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        sign_in(&env, "/", false).await.status,
        StatusCode::SEE_OTHER
    );
    assert_eq!(env.issuer.discovery_hits(), 1, "discovery is cached");
    assert_eq!(env.issuer.jwks_hits(), 1, "the keys are cached");

    // The issuer rotates its key: the unknown key id triggers one refetch and the retry works.
    env.issuer.set_jwks(vec![Key::Other]);
    env.issuer.update(|s| s.sign_with = Key::Other);
    let r = sign_in(&env, "/", false).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(env.issuer.jwks_hits(), 2);

    // A key that is not there even after the refetch is refused, with one refetch only.
    env.issuer.update(|s| s.kid = Some("ghost".into()));
    let r = sign_in(&env, "/", false).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(env.issuer.jwks_hits(), 3);
}

#[tokio::test]
async fn an_existing_session_is_rotated_by_the_sign_in() {
    let env = google_env(HTTP_ORIGIN).await;
    env.f.identity.seed_users(&support::seeds()).await.unwrap();
    let old = support::sign_in(&env.f, support::TOM).await;
    let b = begin(&env, "/", false).await;
    let code = env.issuer.approve(&b.authorize);
    let cookie = format!(
        "{}; {}",
        b.cookie,
        cookie_header(std::slice::from_ref(&old.set_cookie))
    );
    let r = callback(&env, &code, &b.state, Some(&cookie)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    let old_state = authenticate(&env.f.identity, &cookie_headers(&old.set_cookie))
        .await
        .unwrap();
    assert!(
        matches!(old_state, Authentication::Anonymous),
        "the presented session is revoked"
    );
}
