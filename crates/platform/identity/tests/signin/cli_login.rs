//! The server side of the CLI loopback login (ADR-0012 plan D7, task B5), on identity's own
//! router: the metadata document, the authorize page and its JSON consent post, and the token
//! exchange. The same flow inside KR7's stack is `wrapt-http`'s `tests/cli_login.rs`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::web::{Resp, get, google_env, origin_env, query_param, send};
use support::{Fixture, MAYA, TOM, ZOE, advance, bearer, cookie_pair, seeds};
use url::Url;
use wrapt_core::Clock as _;
use wrapt_core::principal::{MODULES, PrincipalKind, Scope};
use wrapt_identity::{Authentication, SessionInfo, StartSession};

const ORIGIN: &str = "http://localhost:5173";
const REDIRECT: &str = "http://127.0.0.1:43111/callback";
const STATE: &str = "state-0123456789_abcdef-XYZ";
/// The example of RFC 7636 appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const TOKEN_PATH: &str = "/api/v1/auth/token";

struct Env {
    f: Fixture,
    router: Router,
}

async fn env() -> Env {
    let (f, router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    Env { f, router }
}

/// A browser session with a fresh sign-in: the `Cookie` header value and its session info.
async fn session(f: &Fixture, user: wrapt_core::id::UserId) -> (String, SessionInfo) {
    let mut start = StartSession::new(user, wrapt_identity::SignInMethod::Password);
    start.auth_time = Some(f.clock.now());
    let s = f.identity.start_session(start).await.unwrap();
    (cookie_pair(&s.set_cookie).to_owned(), s.info)
}

fn authorize_params() -> Vec<(&'static str, String)> {
    vec![
        ("response_type", "code".to_owned()),
        ("redirect_uri", REDIRECT.to_owned()),
        ("state", STATE.to_owned()),
        ("code_challenge", CHALLENGE.to_owned()),
        ("code_challenge_method", "S256".to_owned()),
    ]
}

fn with(name: &str, value: &str) -> Vec<(&'static str, String)> {
    let mut params = authorize_params();
    for (k, v) in &mut params {
        if *k == name {
            *v = value.to_owned();
        }
    }
    params
}

fn without(name: &str) -> Vec<(&'static str, String)> {
    let mut params = authorize_params();
    params.retain(|(k, _)| *k != name);
    params
}

fn authorize_uri(params: &[(&str, String)]) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    format!("/auth/cli/authorize?{query}")
}

fn consent_body(decision: &str) -> Value {
    json!({
        "state": STATE,
        "redirect_uri": REDIRECT,
        "code_challenge": CHALLENGE,
        "decision": decision,
    })
}

struct Post<'a> {
    cookie: Option<&'a str>,
    csrf: Option<&'a str>,
    origin: Option<&'a str>,
    content_type: &'a str,
    body: String,
}

impl<'a> Post<'a> {
    fn new(cookie: &'a str, csrf: &'a str, body: &Value) -> Self {
        Self {
            cookie: Some(cookie),
            csrf: Some(csrf),
            origin: Some(ORIGIN),
            content_type: "application/json",
            body: body.to_string(),
        }
    }

    fn request(&self) -> Request<Body> {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri("/auth/cli/authorize")
            .header(header::CONTENT_TYPE, self.content_type);
        if let Some(c) = self.cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(t) = self.csrf {
            b = b.header("x-csrf-token", t);
        }
        if let Some(o) = self.origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(self.body.clone())).unwrap()
    }
}

async fn code_rows(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.cli_login")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn pat_rows(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.pat")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn json_body(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {r:?}"))
}

/// Approves as `user` and returns the code the redirect carries.
async fn approve(env: &Env, user: wrapt_core::id::UserId) -> String {
    let (cookie, info) = session(&env.f, user).await;
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &consent_body("allow")).request(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    query_param(&redirect, "code").unwrap()
}

fn token_request(fields: &[(&str, &str)], extra: &[(&str, &str)]) -> Request<Body> {
    support::web::post_form(TOKEN_PATH, fields, extra)
}

fn exchange_fields(code: &str) -> Vec<(&str, &str)> {
    vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", VERIFIER),
        ("redirect_uri", REDIRECT),
    ]
}

fn assert_oauth_error(r: &Resp, error: &str) {
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(json_body(r), json!({ "error": error }), "{r:?}");
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("pragma"), "no-cache");
}

// --- the metadata document -------------------------------------------------------------------

#[tokio::test]
async fn the_metadata_document_names_the_public_origin_not_the_request_host() {
    let env = env().await;
    let mut req = get("/.well-known/oauth-authorization-server", None);
    req.headers_mut()
        .insert(header::HOST, "127.0.0.1:8080".parse().unwrap());
    let r = send(&env.router, req).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.header("content-type").starts_with("application/json"));
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(
        json_body(&r),
        json!({
            "issuer": ORIGIN,
            "authorization_endpoint": format!("{ORIGIN}/auth/cli/authorize"),
            "token_endpoint": format!("{ORIGIN}/api/v1/auth/token"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
        })
    );
    assert!(!r.body.contains("127.0.0.1"));
}

// --- the authorize page ----------------------------------------------------------------------

#[tokio::test]
async fn invalid_parameters_render_an_error_and_never_redirect() {
    let env = env().await;
    let (cookie, _) = session(&env.f, TOM).await;
    let cases: Vec<(&str, Vec<(&str, String)>)> = vec![
        (
            "localhost",
            with("redirect_uri", "http://localhost:43111/callback"),
        ),
        (
            "other host",
            with("redirect_uri", "http://example.com:43111/callback"),
        ),
        (
            "https",
            with("redirect_uri", "https://127.0.0.1:43111/callback"),
        ),
        (
            "fragment",
            with("redirect_uri", "http://127.0.0.1:43111/callback#x"),
        ),
        (
            "query",
            with("redirect_uri", "http://127.0.0.1:43111/callback?a=b"),
        ),
        ("no port", with("redirect_uri", "http://127.0.0.1/callback")),
        (
            "port zero",
            with("redirect_uri", "http://127.0.0.1:0/callback"),
        ),
        ("no path", with("redirect_uri", "http://127.0.0.1:43111")),
        (
            "userinfo",
            with("redirect_uri", "http://user@127.0.0.1:43111/callback"),
        ),
        (
            "other loopback",
            with("redirect_uri", "http://127.0.0.2:43111/callback"),
        ),
        (
            "trick host",
            with("redirect_uri", "http://127.0.0.1.example:43111/callback"),
        ),
        (
            "backslash",
            with("redirect_uri", "http://127.0.0.1:43111\\@evil.example/"),
        ),
        ("relative", with("redirect_uri", "/callback")),
        ("short state", with("state", "short")),
        ("long state", with("state", &"s".repeat(129))),
        ("state with space", with("state", "state 0123456789abcdef")),
        ("short challenge", with("code_challenge", "abc")),
        (
            "long challenge",
            with("code_challenge", &format!("{CHALLENGE}A")),
        ),
        (
            "challenge alphabet",
            with("code_challenge", &CHALLENGE.replace('-', "+")),
        ),
        ("plain method", with("code_challenge_method", "plain")),
        ("token type", with("response_type", "token")),
        ("no redirect_uri", without("redirect_uri")),
        ("no state", without("state")),
        ("no challenge", without("code_challenge")),
        ("no method", without("code_challenge_method")),
        ("no response_type", without("response_type")),
    ];
    for (name, params) in cases {
        for cookie in [Some(cookie.as_str()), None] {
            let r = send(&env.router, get(&authorize_uri(&params), cookie)).await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{name}: {r:?}");
            assert!(
                r.headers.get(header::LOCATION).is_none(),
                "{name}: redirected {r:?}"
            );
            assert!(
                !r.body.contains("<form") && !r.body.contains("data-csrf"),
                "{name}"
            );
            assert_eq!(r.header("cache-control"), "no-store");
        }
    }
    let ipv6 = with("redirect_uri", "http://[::1]:43111/callback");
    let r = send(&env.router, get(&authorize_uri(&ipv6), Some(&cookie))).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "an IPv6 loopback is accepted: {r:?}"
    );
}

#[tokio::test]
async fn no_session_redirects_to_sign_in_with_the_return_url() {
    let env = env().await;
    let uri = authorize_uri(&authorize_params());
    let r = send(&env.router, get(&uri, None)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    let location = r.location();
    assert!(location.starts_with("/auth/login?return="), "{location}");
    assert_eq!(
        query_param(location, "return").as_deref(),
        Some(uri.as_str())
    );
}

#[tokio::test]
async fn a_stale_sign_in_asks_the_user_to_sign_in_again() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    advance(&env.f, 16 * 60);
    let uri = authorize_uri(&authorize_params());
    let r = send(&env.router, get(&uri, Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("sign in again"), "{}", r.body);
    assert!(
        r.body.contains("/auth/login?step_up=1&amp;return="),
        "{}",
        r.body
    );
    assert!(
        !r.body.contains(&info.csrf_token),
        "no token on the stale page"
    );
    assert!(!r.body.contains("data-csrf"));
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(code_rows(&env.f).await, 0);
}

#[tokio::test]
async fn a_fresh_session_gets_the_consent_page_with_its_token_and_a_nonce_policy() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    advance(&env.f, 14 * 60);
    let r = send(
        &env.router,
        get(&authorize_uri(&authorize_params()), Some(&cookie)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("referrer-policy"), "no-referrer");
    assert!(r.body.contains(&info.csrf_token));
    assert!(r.body.contains("90 days"));
    assert!(r.body.contains("Wrapt CLI"));
    assert!(r.body.contains(REDIRECT));
    assert!(r.body.contains(STATE));
    let csp = r.header("content-security-policy");
    assert!(csp.contains("connect-src 'self'"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    let script_src = csp
        .split(';')
        .map(str::trim)
        .find(|d| d.starts_with("script-src"))
        .unwrap();
    let nonce = script_src
        .strip_prefix("script-src 'nonce-")
        .and_then(|s| s.strip_suffix('\''))
        .unwrap();
    assert!(!nonce.is_empty());
    assert!(
        r.body.contains(&format!("<script nonce=\"{nonce}\">")),
        "{}",
        r.body
    );
    assert_eq!(r.body.matches("<script").count(), 1);
    assert!(!csp.contains("unsafe-inline"));
    // Other pages stay as strict as before.
    let login = send(&env.router, get("/auth/login", None)).await;
    assert!(
        !login
            .header("content-security-policy")
            .contains("script-src")
    );
    assert!(
        !login
            .header("content-security-policy")
            .contains("connect-src")
    );
}

#[tokio::test]
async fn the_login_page_passes_step_up_on_to_google() {
    let env = google_env(ORIGIN).await;
    support::complete_setup_row(&env.f).await;
    let r = send(&env.router, get("/auth/login?step_up=1&return=%2Fx", None)).await;
    // KR10a's login handler sends a step-up straight to Google (`step_up=1` first).
    assert_eq!(r.location(), "/auth/google?step_up=1&return=%2Fx");
    let r = send(&env.router, get("/auth/login?return=%2Fx", None)).await;
    assert_eq!(r.location(), "/auth/google?return=%2Fx");
}

// --- the consent post ------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::vec_init_then_push)]
async fn a_consent_post_that_fails_a_check_is_refused_and_stores_no_code() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let good = consent_body("allow");
    let csrf = info.csrf_token.as_str();
    let other_session = session(&env.f, MAYA).await;

    let mut cases: Vec<(&str, Post<'_>, StatusCode)> = vec![];
    cases.push((
        "no session",
        Post {
            cookie: None,
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::UNAUTHORIZED,
    ));
    cases.push((
        "no token",
        Post {
            csrf: None,
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::FORBIDDEN,
    ));
    cases.push((
        "wrong token",
        Post {
            csrf: Some("wrong"),
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::FORBIDDEN,
    ));
    cases.push((
        "another session's token",
        Post {
            csrf: Some(other_session.1.csrf_token.as_str()),
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::FORBIDDEN,
    ));
    cases.push((
        "foreign origin",
        Post {
            origin: Some("http://evil.example"),
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::FORBIDDEN,
    ));
    cases.push((
        "API origin",
        Post {
            origin: Some("http://127.0.0.1:8080"),
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::FORBIDDEN,
    ));
    cases.push((
        "no origin",
        Post {
            origin: None,
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::FORBIDDEN,
    ));
    cases.push((
        "form content type",
        Post {
            content_type: "application/x-www-form-urlencoded",
            body: "state=x&decision=allow".to_owned(),
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::BAD_REQUEST,
    ));
    cases.push((
        "not JSON",
        Post {
            body: "nope".to_owned(),
            ..Post::new(&cookie, csrf, &good)
        },
        StatusCode::BAD_REQUEST,
    ));
    for (name, params) in [
        (
            "localhost",
            json!({"redirect_uri": "http://localhost:43111/callback"}),
        ),
        ("bad state", json!({"state": "short"})),
        ("bad challenge", json!({"code_challenge": "abc"})),
        ("bad decision", json!({"decision": "maybe"})),
    ] {
        let mut body = good.clone();
        body.as_object_mut()
            .unwrap()
            .extend(params.as_object().unwrap().clone());
        cases.push((
            name,
            Post::new(&cookie, csrf, &body),
            StatusCode::BAD_REQUEST,
        ));
    }
    for (name, post, status) in cases {
        let r = send(&env.router, post.request()).await;
        assert_eq!(r.status, status, "{name}: {r:?}");
        assert!(r.headers.get(header::LOCATION).is_none(), "{name}");
        assert!(!r.body.contains("code="), "{name}: {}", r.body);
        assert_eq!(code_rows(&env.f).await, 0, "{name}");
    }

    // A stale sign-in is refused at the post too.
    advance(&env.f, 16 * 60);
    let r = send(&env.router, Post::new(&cookie, csrf, &good).request()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(code_rows(&env.f).await, 0);
}

#[tokio::test]
async fn allow_answers_the_loopback_redirect_with_a_code_stored_only_as_a_hash() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &consent_body("allow")).request(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.header("content-type").starts_with("application/json"));
    assert_eq!(r.header("cache-control"), "no-store");
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    let url = Url::parse(&redirect).unwrap();
    assert_eq!(
        format!(
            "{}://{}:{}{}",
            url.scheme(),
            url.host_str().unwrap(),
            url.port().unwrap(),
            url.path()
        ),
        REDIRECT
    );
    let code = query_param(&redirect, "code").unwrap();
    assert_eq!(code.len(), 43);
    assert_eq!(query_param(&redirect, "state").as_deref(), Some(STATE));
    assert_eq!(url.query_pairs().count(), 2);

    let (hash, user, session_id, challenge, redirect_uri, secs, used): (
        Vec<u8>,
        uuid::Uuid,
        uuid::Uuid,
        String,
        String,
        i64,
        bool,
    ) = sqlx::query_as(
        "SELECT code_hash, user_id, session_id, code_challenge, redirect_uri,
                EXTRACT(EPOCH FROM expires_at - created_at)::bigint, used_at IS NOT NULL
         FROM identity.cli_login",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(hash, Sha256::digest(code.as_bytes()).to_vec());
    assert_eq!(user, TOM.as_uuid());
    assert_eq!(session_id, info.id);
    assert_eq!(
        (challenge.as_str(), redirect_uri.as_str()),
        (CHALLENGE, REDIRECT)
    );
    assert_eq!((secs, used), (120, false));
}

#[tokio::test]
async fn deny_answers_access_denied_and_stores_no_code() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &consent_body("deny")).request(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    assert!(redirect.starts_with(REDIRECT));
    assert_eq!(
        query_param(&redirect, "error").as_deref(),
        Some("access_denied")
    );
    assert_eq!(query_param(&redirect, "state").as_deref(), Some(STATE));
    assert_eq!(query_param(&redirect, "code"), None);
    assert_eq!(code_rows(&env.f).await, 0);
}

// --- the token exchange ----------------------------------------------------------------------

#[tokio::test]
async fn a_valid_exchange_creates_one_cli_pat_that_authenticates() {
    let env = env().await;
    let code = approve(&env, TOM).await;
    let r = send(&env.router, token_request(&exchange_fields(&code), &[])).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("pragma"), "no-cache");
    let body = json_body(&r);
    assert_eq!(body["token_type"], "bearer");
    assert_eq!(body["expires_in"], 90 * 86_400);
    let token = body["access_token"].as_str().unwrap().to_owned();
    assert!(wrapt_identity::pat_is_well_formed(&token));
    let scope = body["scope"].as_str().unwrap();
    let expected: Vec<String> = MODULES
        .iter()
        .filter(|m| **m != "sandbox" && **m != "directory")
        .flat_map(|m| [format!("{m}:read"), format!("{m}:write")])
        .collect();
    let mut got: Vec<&str> = scope.split(' ').collect();
    got.sort_unstable();
    let mut want: Vec<&str> = expected.iter().map(String::as_str).collect();
    want.sort_unstable();
    assert_eq!(got, want);

    assert_eq!(pat_rows(&env.f).await, 1);
    let (name, user, days): (String, uuid::Uuid, i64) = sqlx::query_as(
        "SELECT name, user_id, EXTRACT(EPOCH FROM expires_at - created_at)::bigint / 86400 FROM identity.pat",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (name.as_str(), user, days),
        ("Wrapt CLI", TOM.as_uuid(), 90)
    );
    let used: bool = query_scalar("SELECT used_at IS NOT NULL FROM identity.cli_login")
        .fetch_one(env.f.test.admin())
        .await
        .unwrap();
    assert!(used);

    // The token authenticates, with the scopes of the cli preset.
    let auth = support::authenticate(&env.f.identity, &bearer(&token))
        .await
        .unwrap();
    let Authentication::Pat { principal, .. } = auth else {
        panic!("not a PAT: {auth:?}");
    };
    assert_eq!(principal.user_id, TOM);
    assert_eq!(principal.kind, PrincipalKind::Pat);
    let scopes = principal.scopes.as_ref().expect("a PAT carries scopes");
    let tasks_write: Scope = "tasks:write".parse().unwrap();
    assert!(scopes.iter().any(|s| *s == tasks_write));
    assert_eq!(scopes.len(), (MODULES.len() - 2) * 2);
    // A PAT event was recorded.
    assert!(
        env.f
            .sink
            .events()
            .iter()
            .any(|e| matches!(e, wrapt_identity::IdentityEvent::PatCreated { user_id, .. } if *user_id == TOM))
    );
}

#[tokio::test]
async fn every_failed_exchange_is_an_rfc_6749_error_and_creates_no_token() {
    let env = env().await;
    let sha = |s: &str| URL_SAFE_NO_PAD.encode(Sha256::digest(s.as_bytes()));
    assert_eq!(sha(VERIFIER), CHALLENGE);

    // A replay.
    let code = approve(&env, TOM).await;
    let first = send(&env.router, token_request(&exchange_fields(&code), &[])).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(pat_rows(&env.f).await, 1);
    let replay = send(&env.router, token_request(&exchange_fields(&code), &[])).await;
    assert_oauth_error(&replay, "invalid_grant");
    assert_eq!(pat_rows(&env.f).await, 1);

    // A wrong verifier, and the code is spent afterwards even for the right one.
    let code = approve(&env, TOM).await;
    let mut fields = exchange_fields(&code);
    fields[2] = (
        "code_verifier",
        "wrong-verifier-0123456789-0123456789-abcdefgh",
    );
    assert_oauth_error(
        &send(&env.router, token_request(&fields, &[])).await,
        "invalid_grant",
    );
    assert_oauth_error(
        &send(&env.router, token_request(&exchange_fields(&code), &[])).await,
        "invalid_grant",
    );

    // A verifier of the wrong shape.
    let code = approve(&env, TOM).await;
    let mut fields = exchange_fields(&code);
    fields[2] = ("code_verifier", "short");
    assert_oauth_error(
        &send(&env.router, token_request(&fields, &[])).await,
        "invalid_grant",
    );

    // Another redirect_uri.
    let code = approve(&env, TOM).await;
    let mut fields = exchange_fields(&code);
    fields[3] = ("redirect_uri", "http://127.0.0.1:43112/callback");
    assert_oauth_error(
        &send(&env.router, token_request(&fields, &[])).await,
        "invalid_grant",
    );

    // An unknown code and a malformed one.
    for code in ["A".repeat(43), "short".to_owned(), String::new()] {
        let r = send(&env.router, token_request(&exchange_fields(&code), &[])).await;
        assert!(
            r.status == StatusCode::BAD_REQUEST
                && matches!(
                    json_body(&r)["error"].as_str(),
                    Some("invalid_grant" | "invalid_request")
                ),
            "{r:?}"
        );
    }

    // An expired code.
    let code = approve(&env, TOM).await;
    advance(&env.f, 121);
    assert_oauth_error(
        &send(&env.router, token_request(&exchange_fields(&code), &[])).await,
        "invalid_grant",
    );
    let at_the_edge = approve(&env, TOM).await;
    advance(&env.f, 119);
    let r = send(
        &env.router,
        token_request(&exchange_fields(&at_the_edge), &[]),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "a code works for 120 seconds: {r:?}"
    );
    let pats = pat_rows(&env.f).await;
    assert_eq!(pats, 2);

    // A revoked approving session.
    let code = approve(&env, TOM).await;
    sqlx::query("UPDATE identity.session SET revoked_at = now(), revoked_reason = 'revoked' WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(
        &send(&env.router, token_request(&exchange_fields(&code), &[])).await,
        "invalid_grant",
    );

    // An approving session that has since expired by the session rules.
    let code = approve(&env, MAYA).await;
    sqlx::query("UPDATE identity.session SET expires_at = created_at WHERE user_id = $1")
        .bind(MAYA.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(
        &send(&env.router, token_request(&exchange_fields(&code), &[])).await,
        "invalid_grant",
    );

    // A deactivated user (a fresh session first).
    let victim = ZOE;
    let code = approve(&env, victim).await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(victim.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(
        &send(&env.router, token_request(&exchange_fields(&code), &[])).await,
        "invalid_grant",
    );

    assert_eq!(pat_rows(&env.f).await, pats, "no failure created a token");
}

#[tokio::test]
async fn the_grant_type_and_the_fields_are_checked() {
    let env = env().await;
    let code = approve(&env, TOM).await;
    let mut fields = exchange_fields(&code);
    fields[0] = ("grant_type", "password");
    assert_oauth_error(
        &send(&env.router, token_request(&fields, &[])).await,
        "unsupported_grant_type",
    );
    for missing in ["grant_type", "code", "code_verifier", "redirect_uri"] {
        let fields: Vec<_> = exchange_fields(&code)
            .into_iter()
            .filter(|(k, _)| *k != missing)
            .collect();
        assert_oauth_error(
            &send(&env.router, token_request(&fields, &[])).await,
            "invalid_request",
        );
    }
    // Not a form.
    let mut req = token_request(&exchange_fields(&code), &[]);
    req.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    assert_oauth_error(&send(&env.router, req).await, "invalid_request");
    assert_eq!(pat_rows(&env.f).await, 0);
    // None of that spent the code.
    let r = send(&env.router, token_request(&exchange_fields(&code), &[])).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
}

#[tokio::test]
async fn a_request_carrying_a_credential_is_refused_and_leaves_the_code_unspent() {
    let env = env().await;
    let code = approve(&env, TOM).await;
    let (cookie, _) = session(&env.f, TOM).await;
    let dev_cookie = cookie.replacen("__Host-wrapt_session=", "wrapt_session=", 1);
    let host_cookie = cookie.replacen("wrapt_session=", "__Host-wrapt_session=", 1);
    let cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        (
            "bearer",
            vec![("authorization", "Bearer hrn_pat_fictional")],
        ),
        ("basic", vec![("authorization", "Basic YTpi")]),
        ("session cookie", vec![("cookie", cookie.as_str())]),
        ("dev session cookie", vec![("cookie", dev_cookie.as_str())]),
        (
            "host session cookie",
            vec![("cookie", host_cookie.as_str())],
        ),
    ];
    for (name, extra) in cases {
        let r = send(&env.router, token_request(&exchange_fields(&code), &extra)).await;
        assert_oauth_error(&r, "invalid_request");
        assert_eq!(pat_rows(&env.f).await, 0, "{name}");
    }
    let r = send(&env.router, token_request(&exchange_fields(&code), &[])).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(pat_rows(&env.f).await, 1);
}

// --- logs ------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn logs_never_contain_the_code_the_verifier_or_the_token() {
    let env = env().await;
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (cookie, info) = session(&env.f, TOM).await;
    let r = send(
        &env.router,
        get(&authorize_uri(&authorize_params()), Some(&cookie)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &consent_body("allow")).request(),
    )
    .await;
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    let code = query_param(&redirect, "code").unwrap();
    // A failed and a successful exchange.
    let mut bad = exchange_fields(&code);
    bad[2] = (
        "code_verifier",
        "wrong-verifier-0123456789-0123456789-abcdefgh",
    );
    send(&env.router, token_request(&bad, &[])).await;
    let code = approve(&env, TOM).await;
    let r = send(&env.router, token_request(&exchange_fields(&code), &[])).await;
    let token = json_body(&r)["access_token"].as_str().unwrap().to_owned();

    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    for secret in [
        code.as_str(),
        query_param(&redirect, "code").unwrap().as_str(),
        VERIFIER,
        "wrong-verifier",
        token.as_str(),
        info.csrf_token.as_str(),
        cookie.split('=').nth(1).unwrap(),
    ] {
        assert!(!log.contains(secret), "the log contains a secret");
    }
}

#[tokio::test]
async fn the_consent_page_does_not_offer_the_sandbox_module() {
    let env = env().await;
    let (cookie, _) = session(&env.f, TOM).await;
    let r = send(
        &env.router,
        get(&authorize_uri(&authorize_params()), Some(&cookie)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("tasks"));
    assert!(!r.body.contains("sandbox"), "{}", r.body);
}
