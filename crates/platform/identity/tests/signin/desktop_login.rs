//! The desktop sign-in through the system browser (OS3g, ADR-0116 section 2, ADR-0009), on
//! identity's own router: the consent leg `/auth/desktop/authorize`, the code redemption
//! `/auth/desktop/token` and the ticket redemption `/auth/desktop/session`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_core::future::BoxFuture;
use http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::web::{Resp, get, origin_env, post_form, query_param, send};
use support::{
    Fixture, MAYA, TOM, ZOE, advance, bearer, cookie_headers, cookie_pair, pending_user, seeds,
    with_sink,
};
use url::Url;
use wrapt_authz::require_step_up;
use wrapt_core::Clock as _;
use wrapt_core::id::UserId;
use wrapt_core::principal::{MODULES, PrincipalKind};
use wrapt_db::Tx;
use wrapt_identity::{
    Authentication, IdentityError, IdentityEvent, IdentityEventSink, SessionInfo, SignInMethod,
    StartSession,
};

const ORIGIN: &str = "http://localhost:5173";
const LOOPBACK: &str = "http://127.0.0.1:43111/cb";
const LOOPBACK6: &str = "http://[::1]:43111/cb";
const DEEP_LINK: &str = "workplace://auth"; // legacy (ADR-0124): removed in WR3
const WRAPT_DEEP_LINK: &str = "wrapt://auth";
const STATE: &str = "state-0123456789_abcdef-XYZ";
const AUTHORIZE: &str = "/auth/desktop/authorize";
const TOKEN: &str = "/auth/desktop/token";
const SESSION: &str = "/auth/desktop/session";

fn s256(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
}

/// What the shell keeps for one pending login: the verifier and the binding stay with it, only
/// their hashes travel to the server.
#[derive(Clone)]
struct Pending {
    verifier: String,
    binding: String,
    redirect: &'static str,
    step_up: Option<&'static str>,
}

impl Pending {
    /// A pending login whose secrets are told apart by `n`.
    fn new(n: u32) -> Self {
        Self {
            verifier: format!("verifier-{n:04}-{}", "v".repeat(40)),
            binding: format!("binding-{n:04}-{}", "b".repeat(40)),
            redirect: LOOPBACK,
            step_up: None,
        }
    }

    fn challenge(&self) -> String {
        s256(&self.verifier)
    }

    fn binding_hash(&self) -> String {
        s256(&self.binding)
    }

    fn step_up(mut self, ret: &'static str) -> Self {
        self.step_up = Some(ret);
        self
    }

    fn redirect(mut self, redirect: &'static str) -> Self {
        self.redirect = redirect;
        self
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("response_type", "code".to_owned()),
            ("redirect_uri", self.redirect.to_owned()),
            ("state", STATE.to_owned()),
            ("code_challenge", self.challenge()),
            ("code_challenge_method", "S256".to_owned()),
            ("binding_hash", self.binding_hash()),
        ];
        if let Some(ret) = self.step_up {
            params.push(("step_up", "1".to_owned()));
            params.push(("return", ret.to_owned()));
        }
        params
    }

    fn consent(&self, decision: &str) -> Value {
        let mut body = json!({
            "state": STATE,
            "redirect_uri": self.redirect,
            "code_challenge": self.challenge(),
            "binding_hash": self.binding_hash(),
            "decision": decision,
        });
        if let Some(ret) = self.step_up {
            body["step_up"] = json!(true);
            body["return"] = json!(ret);
        }
        body
    }
}

fn with(
    params: Vec<(&'static str, String)>,
    name: &str,
    value: &str,
) -> Vec<(&'static str, String)> {
    params
        .into_iter()
        .map(|(k, v)| {
            if k == name {
                (k, value.to_owned())
            } else {
                (k, v)
            }
        })
        .collect()
}

fn without(mut params: Vec<(&'static str, String)>, name: &str) -> Vec<(&'static str, String)> {
    params.retain(|(k, _)| *k != name);
    params
}

fn authorize_uri(params: &[(&str, String)]) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    format!("{AUTHORIZE}?{query}")
}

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
async fn session(f: &Fixture, user: UserId) -> (String, SessionInfo) {
    let mut start = StartSession::new(user, SignInMethod::Password);
    start.auth_time = Some(f.clock.now());
    let s = f.identity.start_session(start).await.unwrap();
    (cookie_pair(&s.set_cookie).to_owned(), s.info)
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
            .uri(AUTHORIZE)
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

fn json_body(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {r:?}"))
}

async fn count(f: &Fixture, table: &str) -> i64 {
    query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM identity.{table}"
    )))
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn code_rows(f: &Fixture) -> i64 {
    count(f, "desktop_login").await
}

async fn pat_rows(f: &Fixture) -> i64 {
    count(f, "pat").await
}

/// Approves as the session `(cookie, info)` and returns the code the redirect carries.
async fn approve_in(env: &Env, cookie: &str, info: &SessionInfo, p: &Pending) -> String {
    let r = send(
        &env.router,
        Post::new(cookie, &info.csrf_token, &p.consent("allow")).request(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    query_param(&redirect, "code").unwrap()
}

/// A fresh browser session of `user` approves `p`.
async fn approve(env: &Env, user: UserId, p: &Pending) -> String {
    let (cookie, info) = session(&env.f, user).await;
    approve_in(env, &cookie, &info, p).await
}

fn token_request(fields: &[(&str, &str)], extra: &[(&str, &str)]) -> Request<Body> {
    post_form(TOKEN, fields, extra)
}

fn exchange_fields<'a>(
    code: &'a str,
    verifier: &'a str,
    redirect: &'a str,
) -> Vec<(&'a str, &'a str)> {
    vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect),
    ]
}

/// Redeems a code with the verifier and redirect URI of `p`.
async fn redeem_code(env: &Env, code: &str, p: &Pending) -> Resp {
    send(
        &env.router,
        token_request(&exchange_fields(code, &p.verifier, p.redirect), &[]),
    )
    .await
}

/// Approves and redeems the code: the ticket (and the whole token response).
async fn ticket_for(env: &Env, user: UserId, p: &Pending) -> (String, Value) {
    let code = approve(env, user, p).await;
    let r = redeem_code(env, &code, p).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body = json_body(&r);
    (body["ticket"].as_str().unwrap().to_owned(), body)
}

fn session_request(
    body: &Value,
    origin: Option<&str>,
    cookie: Option<&str>,
    content_type: &str,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(Method::POST)
        .uri(SESSION)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(o) = origin {
        b = b.header(header::ORIGIN, o);
    }
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn redeem_ticket_via(
    router: &Router,
    ticket: &str,
    binding: &str,
    cookie: Option<&str>,
) -> Resp {
    send(
        router,
        session_request(
            &json!({ "ticket": ticket, "binding": binding }),
            Some(ORIGIN),
            cookie,
            "application/json",
        ),
    )
    .await
}

async fn redeem_ticket(env: &Env, ticket: &str, binding: &str, cookie: Option<&str>) -> Resp {
    redeem_ticket_via(&env.router, ticket, binding, cookie).await
}

fn assert_oauth_error(r: &Resp, error: &str) {
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(json_body(r), json!({ "error": error }), "{r:?}");
    assert_eq!(r.header("cache-control"), "no-store");
    assert!(r.set_cookies().is_empty(), "{r:?}");
}

async fn ticket_used(f: &Fixture, ticket: &str) -> bool {
    query_scalar(
        "SELECT ticket_used_at IS NOT NULL FROM identity.desktop_login WHERE ticket_hash = $1",
    )
    .bind(Sha256::digest(ticket.as_bytes()).to_vec())
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

// --- the authorize page ----------------------------------------------------------------------

#[tokio::test]
async fn the_loopback_and_deep_link_redirects_are_accepted() {
    let env = env().await;
    let (cookie, _) = session(&env.f, TOM).await;
    for redirect in [LOOPBACK, LOOPBACK6, DEEP_LINK, WRAPT_DEEP_LINK] {
        let p = Pending::new(1).redirect(redirect);
        let r = send(&env.router, get(&authorize_uri(&p.params()), Some(&cookie))).await;
        assert_eq!(r.status, StatusCode::OK, "{redirect}: {r:?}");
        assert!(r.body.contains("data-csrf"), "{redirect}");
    }
}

#[tokio::test]
async fn invalid_parameters_render_an_error_and_never_redirect() {
    let env = env().await;
    let (cookie, _) = session(&env.f, TOM).await;
    let p = Pending::new(1);
    let base = p.params();
    let su = Pending::new(1).step_up("/settings").params();
    let mut cases: Vec<(&str, Vec<(&str, String)>)> = vec![];
    for (name, uri) in [
        ("localhost", "http://localhost:43111/cb"),
        ("other host", "http://example.com:43111/cb"),
        ("https", "https://127.0.0.1:43111/cb"),
        ("other path", "http://127.0.0.1:43111/callback"),
        ("path with slash", "http://127.0.0.1:43111/cb/"),
        ("no path", "http://127.0.0.1:43111"),
        ("fragment", "http://127.0.0.1:43111/cb#x"),
        ("query", "http://127.0.0.1:43111/cb?a=b"),
        ("no port", "http://127.0.0.1/cb"),
        ("port zero", "http://127.0.0.1:0/cb"),
        ("userinfo", "http://user@127.0.0.1:43111/cb"),
        ("other loopback", "http://127.0.0.2:43111/cb"),
        ("trick host", "http://127.0.0.1.example:43111/cb"),
        ("deep link path", "workplace://auth/x"),
        ("deep link query", "workplace://auth?x=1"),
        ("deep link host", "workplace://evil"),
        ("deep link userinfo", "workplace://user@auth"),
        ("deep link slash", "workplace://auth/"),
        ("wrapt link path", "wrapt://auth/x"),
        ("wrapt link query", "wrapt://auth?x=1"),
        ("wrapt link host", "wrapt://evil"),
        ("wrapt link userinfo", "wrapt://user@auth"),
        ("wrapt link slash", "wrapt://auth/"),
        ("other scheme", "myapp://auth"),
        ("relative", "/cb"),
        ("empty", ""),
    ] {
        cases.push((name, with(base.clone(), "redirect_uri", uri)));
    }
    cases.push(("short state", with(base.clone(), "state", "short")));
    cases.push(("long state", with(base.clone(), "state", &"s".repeat(129))));
    cases.push((
        "state with space",
        with(base.clone(), "state", "state 0123456789abcdef"),
    ));
    cases.push((
        "short challenge",
        with(base.clone(), "code_challenge", "abc"),
    ));
    cases.push((
        "challenge alphabet",
        with(
            base.clone(),
            "code_challenge",
            &format!("+{}", &p.challenge()[1..]),
        ),
    ));
    cases.push((
        "short binding hash",
        with(base.clone(), "binding_hash", "abc"),
    ));
    cases.push((
        "long binding hash",
        with(
            base.clone(),
            "binding_hash",
            &format!("{}A", p.binding_hash()),
        ),
    ));
    cases.push((
        "binding hash alphabet",
        with(
            base.clone(),
            "binding_hash",
            &format!("/{}", &p.binding_hash()[1..]),
        ),
    ));
    cases.push((
        "plain method",
        with(base.clone(), "code_challenge_method", "plain"),
    ));
    cases.push(("token type", with(base.clone(), "response_type", "token")));
    for name in [
        "redirect_uri",
        "state",
        "code_challenge",
        "binding_hash",
        "code_challenge_method",
        "response_type",
    ] {
        cases.push((name, without(base.clone(), name)));
    }
    for (name, ret) in [
        ("external return", "https://evil.example/x"),
        ("scheme-relative return", "//evil.example"),
        ("relative return", "settings"),
        ("backslash return", "/\\evil.example"),
        ("empty return", ""),
    ] {
        cases.push((name, with(su.clone(), "return", ret)));
    }
    cases.push(("step-up without return", without(su.clone(), "return")));
    cases.push(("step-up of another value", with(su.clone(), "step_up", "2")));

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
    assert_eq!(code_rows(&env.f).await, 0);
}

#[tokio::test]
async fn no_session_redirects_to_sign_in_with_the_return_url() {
    let env = env().await;
    let uri = authorize_uri(&Pending::new(1).params());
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
async fn a_pending_user_is_refused_at_the_page_and_the_post() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    pending_user(&env.f, TOM).await;
    let p = Pending::new(1);
    let r = send(&env.router, get(&authorize_uri(&p.params()), Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert!(!r.body.contains("data-csrf"));
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &p.consent("allow")).request(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(code_rows(&env.f).await, 0);
}

#[tokio::test]
async fn a_stale_sign_in_asks_the_user_to_sign_in_again() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    advance(&env.f, 16 * 60);
    for p in [Pending::new(1), Pending::new(2).step_up("/settings")] {
        let uri = authorize_uri(&p.params());
        let r = send(&env.router, get(&uri, Some(&cookie))).await;
        assert_eq!(r.status, StatusCode::OK, "{r:?}");
        assert!(r.body.contains("sign in again"), "{}", r.body);
        assert!(
            r.body.contains("/auth/login?step_up=1&amp;return="),
            "{}",
            r.body
        );
        assert!(!r.body.contains(&info.csrf_token));
        assert!(!r.body.contains("data-csrf"));
        assert_eq!(r.header("cache-control"), "no-store");
    }
    assert_eq!(code_rows(&env.f).await, 0);
}

#[tokio::test]
async fn a_fresh_session_gets_the_consent_page_with_its_token_and_a_nonce_policy() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    advance(&env.f, 14 * 60);
    let p = Pending::new(1);
    let r = send(&env.router, get(&authorize_uri(&p.params()), Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("referrer-policy"), "no-referrer");
    assert!(r.body.contains(&info.csrf_token));
    assert!(r.body.contains("Wrapt desktop app"), "{}", r.body);
    assert!(r.body.contains("90 days"));
    assert!(r.body.contains("read"), "{}", r.body);
    assert!(r.body.contains(LOOPBACK));
    assert!(r.body.contains(STATE));
    assert!(r.body.contains(&p.binding_hash()));
    assert!(!r.body.contains(&p.binding), "only the hash is on the page");
    assert!(!r.body.contains("sandbox"), "{}", r.body);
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
    assert!(r.body.contains(&format!("<script nonce=\"{nonce}\">")));
    assert_eq!(r.body.matches("<script").count(), 1);
    assert!(!csp.contains("unsafe-inline"));
    assert!(r.body.contains("/auth/desktop/authorize"));
    assert!(!r.body.contains("/auth/cli/authorize"));
}

#[tokio::test]
async fn the_step_up_consent_page_offers_no_token() {
    let env = env().await;
    let (cookie, _) = session(&env.f, TOM).await;
    let p = Pending::new(1).step_up("/settings?tab=security");
    let r = send(&env.router, get(&authorize_uri(&p.params()), Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(!r.body.contains("90 days"), "{}", r.body);
    assert!(r.body.contains("Confirm"), "{}", r.body);
    assert!(r.body.contains("data-step-up"), "{}", r.body);
    assert!(r.body.contains("/settings?tab=security"), "{}", r.body);
}

// --- the consent post ------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::vec_init_then_push)]
async fn a_consent_post_that_fails_a_check_is_refused_and_stores_no_code() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let p = Pending::new(1);
    let good = p.consent("allow");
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
            json!({"redirect_uri": "http://localhost:43111/cb"}),
        ),
        (
            "other path",
            json!({"redirect_uri": "http://127.0.0.1:43111/x"}),
        ),
        ("bad state", json!({"state": "short"})),
        ("bad challenge", json!({"code_challenge": "abc"})),
        ("bad binding hash", json!({"binding_hash": "abc"})),
        ("bad decision", json!({"decision": "maybe"})),
        ("step-up without return", json!({"step_up": true})),
        (
            "step-up with a bad return",
            json!({"step_up": true, "return": "//evil.example"}),
        ),
        (
            "step-up with an external return",
            json!({"step_up": true, "return": "https://evil.example/"}),
        ),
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

/// The columns of a stored code, in the order the test selects them.
type CodeRow = (
    Vec<u8>,
    uuid::Uuid,
    uuid::Uuid,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    bool,
    bool,
);

#[tokio::test]
async fn allow_answers_the_loopback_redirect_with_a_code_stored_only_as_a_hash() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    advance(&env.f, 30);
    let p = Pending::new(1);
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &p.consent("allow")).request(),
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
        LOOPBACK
    );
    let code = query_param(&redirect, "code").unwrap();
    assert_eq!(code.len(), 43);
    assert_eq!(query_param(&redirect, "state").as_deref(), Some(STATE));
    assert_eq!(url.query_pairs().count(), 2);

    let row: CodeRow = sqlx::query_as(
        "SELECT code_hash, user_id, session_id, code_challenge, binding_hash, redirect_uri,
                    purpose, return_path, sign_in_method,
                    EXTRACT(EPOCH FROM expires_at - created_at)::bigint,
                    used_at IS NOT NULL, ticket_hash IS NOT NULL
             FROM identity.desktop_login",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(row.0, Sha256::digest(code.as_bytes()).to_vec());
    assert_eq!((row.1, row.2), (TOM.as_uuid(), info.id));
    assert_eq!(
        (row.3.as_str(), row.4.as_str()),
        (p.challenge().as_str(), p.binding_hash().as_str())
    );
    assert_eq!(
        (
            row.5.as_str(),
            row.6.as_str(),
            row.7.as_str(),
            row.8.as_str()
        ),
        (LOOPBACK, "sign_in", "/", "password")
    );
    assert_eq!((row.9, row.10, row.11), (60, false, false));
    // The approving session's sign-in time is copied, not the approval time.
    let auth_time: Option<jiff::Timestamp> =
        query_scalar::<_, Option<wrapt_core::time::Timestamp>>(
            "SELECT auth_time FROM identity.desktop_login",
        )
        .fetch_one(env.f.test.admin())
        .await
        .unwrap()
        .map(wrapt_core::Timestamp::as_jiff);
    assert_eq!(
        auth_time,
        info.auth_time.map(wrapt_core::Timestamp::as_jiff)
    );
    assert!(env.f.sink.events().iter().any(
        |e| matches!(e, IdentityEvent::DesktopLoginApproved { user_id, .. } if *user_id == TOM)
    ));
}

#[tokio::test]
async fn the_deep_link_redirect_carries_the_code_and_the_state() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let p = Pending::new(1).redirect(DEEP_LINK);
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &p.consent("allow")).request(),
    )
    .await;
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    assert!(redirect.starts_with("workplace://auth?"), "{redirect}");
    assert_eq!(query_param(&redirect, "state").as_deref(), Some(STATE));
    assert_eq!(query_param(&redirect, "code").unwrap().len(), 43);
}

#[tokio::test]
async fn the_wrapt_deep_link_redirect_carries_the_code_and_the_state() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let p = Pending::new(1).redirect(WRAPT_DEEP_LINK);
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &p.consent("allow")).request(),
    )
    .await;
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    assert!(redirect.starts_with("wrapt://auth?"), "{redirect}");
    assert_eq!(query_param(&redirect, "state").as_deref(), Some(STATE));
    assert_eq!(query_param(&redirect, "code").unwrap().len(), 43);
    // The code redeems only with the callback it was approved for.
    let code = query_param(&redirect, "code").unwrap();
    let r = redeem_code(&env, &code, &p).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
}

#[tokio::test]
async fn a_step_up_approval_stores_its_purpose_and_its_return_path() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let p = Pending::new(1).step_up("/settings?tab=security#top");
    let code = approve_in(&env, &cookie, &info, &p).await;
    assert_eq!(code.len(), 43);
    let (purpose, ret): (String, String) =
        sqlx::query_as("SELECT purpose, return_path FROM identity.desktop_login")
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert_eq!(purpose, "step_up");
    assert_eq!(ret, "/settings?tab=security#top");
}

#[tokio::test]
async fn deny_answers_access_denied_and_stores_no_code() {
    let env = env().await;
    let (cookie, info) = session(&env.f, TOM).await;
    let p = Pending::new(1);
    let r = send(
        &env.router,
        Post::new(&cookie, &info.csrf_token, &p.consent("deny")).request(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let redirect = json_body(&r)["redirect"].as_str().unwrap().to_owned();
    assert!(redirect.starts_with(LOOPBACK));
    assert_eq!(
        query_param(&redirect, "error").as_deref(),
        Some("access_denied")
    );
    assert_eq!(query_param(&redirect, "state").as_deref(), Some(STATE));
    assert_eq!(query_param(&redirect, "code"), None);
    assert_eq!(code_rows(&env.f).await, 0);
}

// --- the token endpoint ----------------------------------------------------------------------

#[tokio::test]
async fn a_valid_redemption_returns_a_ticket_and_a_read_only_pat() {
    let env = env().await;
    let p = Pending::new(1);
    let code = approve(&env, TOM, &p).await;
    let r = redeem_code(&env, &code, &p).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("pragma"), "no-cache");
    assert!(r.set_cookies().is_empty());
    let body = json_body(&r);
    let ticket = body["ticket"].as_str().unwrap().to_owned();
    assert_eq!(ticket.len(), 43);
    assert_eq!(body["expires_in"], 60);
    assert_eq!(body["token_type"], "bearer");
    let token = body["access_token"].as_str().unwrap().to_owned();
    assert!(wrapt_identity::pat_is_well_formed(&token));
    let mut got: Vec<&str> = body["scope"].as_str().unwrap().split(' ').collect();
    got.sort_unstable();
    let expected: Vec<String> = MODULES
        .iter()
        .filter(|m| **m != "sandbox" && **m != "directory")
        .map(|m| format!("{m}:read"))
        .collect();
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
        ("Wrapt Desktop", TOM.as_uuid(), 90)
    );

    let (used, ticket_hash, ticket_secs): (bool, Vec<u8>, i64) = sqlx::query_as(
        "SELECT used_at IS NOT NULL, ticket_hash,
                EXTRACT(EPOCH FROM ticket_expires_at - used_at)::bigint
         FROM identity.desktop_login",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert!(used);
    assert_eq!(ticket_hash, Sha256::digest(ticket.as_bytes()).to_vec());
    assert_eq!(ticket_secs, 60);

    // The token authenticates, read only, with no write scope on any module.
    let auth = support::authenticate(&env.f.identity, &bearer(&token))
        .await
        .unwrap();
    let Authentication::Pat { principal, .. } = auth else {
        panic!("not a PAT: {auth:?}");
    };
    assert_eq!(
        (principal.user_id, principal.kind),
        (TOM, PrincipalKind::Pat)
    );
    let scopes = principal.scopes.as_ref().expect("a PAT carries scopes");
    assert_eq!(scopes.len(), MODULES.len() - 2);
    assert!(scopes.iter().all(|s| s.to_string().ends_with(":read")));
    assert!(scopes.iter().any(|s| s.to_string() == "inbox:read"));
    assert!(scopes.iter().any(|s| s.to_string() == "tasks:read"));
    assert!(!scopes.iter().any(|s| s.to_string().starts_with("sandbox")));
    // A PAT event and the redemption event were recorded.
    let events = env.f.sink.events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::PatCreated { user_id, .. } if *user_id == TOM))
    );
    assert!(events.iter().any(
        |e| matches!(e, IdentityEvent::DesktopLoginRedeemed { user_id, purpose, token_id, .. }
        if *user_id == TOM && purpose == "sign_in" && token_id.is_some())
    ));
}

#[tokio::test]
async fn a_step_up_redemption_returns_a_ticket_and_no_token() {
    let env = env().await;
    let p = Pending::new(1).step_up("/settings");
    let code = approve(&env, TOM, &p).await;
    let r = redeem_code(&env, &code, &p).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body = json_body(&r);
    assert_eq!(body["ticket"].as_str().unwrap().len(), 43);
    assert_eq!(body["expires_in"], 60);
    assert!(body.get("access_token").is_none(), "{body}");
    assert!(body.get("scope").is_none(), "{body}");
    assert_eq!(pat_rows(&env.f).await, 0);
}

#[tokio::test]
async fn every_failed_redemption_is_an_invalid_grant_and_creates_no_token_or_ticket() {
    let env = env().await;
    let p = Pending::new(1);

    // A replay.
    let code = approve(&env, TOM, &p).await;
    assert_eq!(redeem_code(&env, &code, &p).await.status, StatusCode::OK);
    assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");
    assert_eq!(pat_rows(&env.f).await, 1);

    // A wrong verifier, and the code is spent afterwards even for the right one.
    let code = approve(&env, TOM, &p).await;
    let wrong = Pending::new(2);
    let r = send(
        &env.router,
        token_request(&exchange_fields(&code, &wrong.verifier, LOOPBACK), &[]),
    )
    .await;
    assert_oauth_error(&r, "invalid_grant");
    assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");

    // A verifier of the wrong shape.
    let code = approve(&env, TOM, &p).await;
    let r = send(
        &env.router,
        token_request(&exchange_fields(&code, "short", LOOPBACK), &[]),
    )
    .await;
    assert_oauth_error(&r, "invalid_grant");

    // Another redirect URI, loopback or not, and the code is spent.
    for other in [
        LOOPBACK6,
        "http://127.0.0.1:43112/cb",
        DEEP_LINK,
        "http://127.0.0.1:43111/cb/",
    ] {
        let code = approve(&env, TOM, &p).await;
        let r = send(
            &env.router,
            token_request(&exchange_fields(&code, &p.verifier, other), &[]),
        )
        .await;
        assert_oauth_error(&r, "invalid_grant");
        assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");
    }

    // The CSRF case at this leg: a code of another pending login with this login's verifier.
    let theirs = Pending::new(3);
    let attackers_code = approve(&env, MAYA, &theirs).await;
    let r = send(
        &env.router,
        token_request(
            &exchange_fields(&attackers_code, &p.verifier, LOOPBACK),
            &[],
        ),
    )
    .await;
    assert_oauth_error(&r, "invalid_grant");

    // An unknown code and a malformed one.
    for code in ["A".repeat(43), "short".to_owned(), String::new()] {
        let r = redeem_code(&env, &code, &p).await;
        assert!(
            r.status == StatusCode::BAD_REQUEST
                && matches!(
                    json_body(&r)["error"].as_str(),
                    Some("invalid_grant" | "invalid_request")
                ),
            "{r:?}"
        );
    }

    // An expired code, and one at the edge of its minute.
    let code = approve(&env, TOM, &p).await;
    advance(&env.f, 61);
    assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");
    let at_the_edge = approve(&env, TOM, &p).await;
    advance(&env.f, 59);
    let r = redeem_code(&env, &at_the_edge, &p).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "a code works for 60 seconds: {r:?}"
    );
    let pats = pat_rows(&env.f).await;
    assert_eq!(pats, 2);

    // A revoked approving session.
    let code = approve(&env, TOM, &p).await;
    sqlx::query("UPDATE identity.session SET revoked_at = now(), revoked_reason = 'revoked' WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");

    // An approving session that has since expired by the session rules.
    let code = approve(&env, ZOE, &p).await;
    sqlx::query("UPDATE identity.session SET expires_at = created_at WHERE user_id = $1")
        .bind(ZOE.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");

    // A deactivated user.
    let code = approve(&env, MAYA, &p).await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(MAYA.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");

    assert_eq!(pat_rows(&env.f).await, pats, "no failure created a token");
    let tickets: i64 =
        query_scalar("SELECT count(*) FROM identity.desktop_login WHERE ticket_hash IS NOT NULL")
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        tickets, 2,
        "only the two successful redemptions issued a ticket"
    );
}

#[tokio::test]
async fn a_pending_user_gets_no_ticket_and_no_token() {
    let env = env().await;
    let p = Pending::new(1);
    let code = approve(&env, TOM, &p).await;
    pending_user(&env.f, TOM).await;
    let r = redeem_code(&env, &code, &p).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(json_body(&r), json!({"error": "onboarding_required"}));
    assert_eq!(pat_rows(&env.f).await, 0);
}

#[tokio::test]
async fn the_grant_type_and_the_fields_are_checked_and_spend_nothing() {
    let env = env().await;
    let p = Pending::new(1);
    let code = approve(&env, TOM, &p).await;
    let mut fields = exchange_fields(&code, &p.verifier, LOOPBACK);
    fields[0] = ("grant_type", "password");
    assert_oauth_error(
        &send(&env.router, token_request(&fields, &[])).await,
        "unsupported_grant_type",
    );
    for missing in ["grant_type", "code", "code_verifier", "redirect_uri"] {
        let fields: Vec<_> = exchange_fields(&code, &p.verifier, LOOPBACK)
            .into_iter()
            .filter(|(k, _)| *k != missing)
            .collect();
        assert_oauth_error(
            &send(&env.router, token_request(&fields, &[])).await,
            "invalid_request",
        );
    }
    let mut req = token_request(&exchange_fields(&code, &p.verifier, LOOPBACK), &[]);
    req.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    assert_oauth_error(&send(&env.router, req).await, "invalid_request");
    assert_eq!(pat_rows(&env.f).await, 0);
    assert_eq!(redeem_code(&env, &code, &p).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_token_request_carrying_a_credential_is_refused_and_leaves_the_code_unspent() {
    let env = env().await;
    let p = Pending::new(1);
    let code = approve(&env, TOM, &p).await;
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
        let r = send(
            &env.router,
            token_request(&exchange_fields(&code, &p.verifier, LOOPBACK), &extra),
        )
        .await;
        assert_oauth_error(&r, "invalid_request");
        assert_eq!(pat_rows(&env.f).await, 0, "{name}");
    }
    assert_eq!(redeem_code(&env, &code, &p).await.status, StatusCode::OK);
}

// --- the session endpoint --------------------------------------------------------------------

#[tokio::test]
async fn a_valid_ticket_starts_a_session_that_authenticates_and_rotates_the_old_one() {
    let env = env().await;
    // The browser sign-in is 3 minutes old when the person approves; its time is what the
    // desktop session inherits.
    let (browser_cookie, browser) = session(&env.f, TOM).await;
    advance(&env.f, 180);
    let p = Pending::new(1);
    let code = approve_in(&env, &browser_cookie, &browser, &p).await;
    let ticket = {
        let r = redeem_code(&env, &code, &p).await;
        json_body(&r)["ticket"].as_str().unwrap().to_owned()
    };
    // The webview holds an older session of its own.
    let (old_cookie, old) = session(&env.f, TOM).await;

    let r = redeem_ticket(&env, &ticket, &p.binding, Some(&old_cookie)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(r.header("cache-control"), "no-store");
    assert!(r.header("content-type").starts_with("application/json"));
    assert_eq!(json_body(&r), json!({"redirect": "/"}));
    let set_cookie = r.set_cookie("wrapt_session").expect("a session cookie");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Lax"), "{set_cookie}");

    let auth = support::authenticate(&env.f.identity, &cookie_headers(&set_cookie))
        .await
        .unwrap();
    let Authentication::Session { principal, session } = auth else {
        panic!("not a session: {auth:?}");
    };
    assert_eq!(principal.user_id, TOM);
    assert_ne!(session.id, browser.id);
    assert_eq!(
        session.auth_time.map(wrapt_core::Timestamp::as_jiff),
        browser.auth_time.map(wrapt_core::Timestamp::as_jiff),
        "the approving session's sign-in time, not now"
    );
    let method: String = query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
        .bind(session.id)
        .fetch_one(env.f.test.admin())
        .await
        .unwrap();
    assert_eq!(method, "password");
    // The webview's old session was revoked (rotation); the approving browser session is untouched.
    let (revoked, reason): (bool, Option<String>) = sqlx::query_as(
        "SELECT revoked_at IS NOT NULL, revoked_reason FROM identity.session WHERE id = $1",
    )
    .bind(old.id)
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!((revoked, reason.as_deref()), (true, Some("rotated")));
    let browser_revoked: bool =
        query_scalar("SELECT revoked_at IS NOT NULL FROM identity.session WHERE id = $1")
            .bind(browser.id)
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert!(!browser_revoked);
    assert!(ticket_used(&env.f, &ticket).await);
    let events = env.f.sink.events();
    assert!(events.iter().any(
        |e| matches!(e, IdentityEvent::DesktopLoginSessionStarted { user_id, session_id, purpose }
        if *user_id == TOM && *session_id == session.id && purpose == "sign_in")
    ));
    assert!(events.iter().any(|e| matches!(e, IdentityEvent::SignedIn { user_id, method: SignInMethod::Password } if *user_id == TOM)));
}

#[tokio::test]
async fn a_ticket_redeems_once_and_not_after_its_minute() {
    let env = env().await;
    let p = Pending::new(1);
    let (ticket, _) = ticket_for(&env, TOM, &p).await;
    assert_eq!(
        redeem_ticket(&env, &ticket, &p.binding, None).await.status,
        StatusCode::OK
    );
    let sessions = count(&env.f, "session").await;
    assert_oauth_error(
        &redeem_ticket(&env, &ticket, &p.binding, None).await,
        "invalid_grant",
    );
    assert_eq!(count(&env.f, "session").await, sessions);

    let (late, _) = ticket_for(&env, TOM, &p).await;
    advance(&env.f, 61);
    assert_oauth_error(
        &redeem_ticket(&env, &late, &p.binding, None).await,
        "invalid_grant",
    );

    let (edge, _) = ticket_for(&env, TOM, &p).await;
    advance(&env.f, 59);
    assert_eq!(
        redeem_ticket(&env, &edge, &p.binding, None).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_ticket_with_the_binding_of_another_login_is_refused_and_burned() {
    let env = env().await;
    let mine = Pending::new(1);
    let theirs = Pending::new(2);
    let (ticket, _) = ticket_for(&env, TOM, &mine).await;
    let sessions = count(&env.f, "session").await;
    // The cross-webview case: the ticket with the binding of a different pending login.
    assert_oauth_error(
        &redeem_ticket(&env, &ticket, &theirs.binding, None).await,
        "invalid_grant",
    );
    assert!(ticket_used(&env.f, &ticket).await);
    // Marked used first, so the right binding cannot redeem it afterwards.
    assert_oauth_error(
        &redeem_ticket(&env, &ticket, &mine.binding, None).await,
        "invalid_grant",
    );
    assert_eq!(count(&env.f, "session").await, sessions);
}

#[tokio::test]
async fn a_ticket_that_was_never_issued_is_refused() {
    let env = env().await;
    let p = Pending::new(1);
    let sessions = count(&env.f, "session").await;
    for ticket in ["A".repeat(43), "short".to_owned(), String::new()] {
        let r = redeem_ticket(&env, &ticket, &p.binding, None).await;
        assert_oauth_error(&r, "invalid_grant");
    }
    // A code is not a ticket.
    let code = approve(&env, TOM, &p).await;
    assert_oauth_error(
        &redeem_ticket(&env, &code, &p.binding, None).await,
        "invalid_grant",
    );
    assert_eq!(
        count(&env.f, "session").await,
        sessions + 1,
        "only the approving session"
    );
}

#[tokio::test]
async fn a_get_answers_405_and_consumes_nothing() {
    let env = env().await;
    let p = Pending::new(1);
    let (ticket, _) = ticket_for(&env, TOM, &p).await;
    // A link or a deep link can only navigate: a GET, with the values in the query.
    let query = format!("{SESSION}?ticket={ticket}&binding={}", p.binding);
    let mut req = get(&query, None);
    req.headers_mut()
        .insert(header::ORIGIN, ORIGIN.parse().unwrap());
    let r = send(&env.router, req).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{r:?}");
    assert!(r.set_cookies().is_empty());
    assert!(!ticket_used(&env.f, &ticket).await);
    assert_eq!(
        redeem_ticket(&env, &ticket, &p.binding, None).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_post_from_anywhere_but_the_instance_is_refused_and_consumes_nothing() {
    let env = env().await;
    let p = Pending::new(1);
    let (ticket, _) = ticket_for(&env, TOM, &p).await;
    let body = json!({ "ticket": ticket, "binding": p.binding });
    let (cookie, _) = session(&env.f, TOM).await;
    let sessions = count(&env.f, "session").await;

    // The attacker-link case: no Origin (a navigation or a form post), a foreign Origin, `null`,
    // the API origin, and a browser's fetch metadata alone (the exact Origin is required).
    let origin_cases: Vec<(&str, Option<&str>)> = vec![
        ("no origin", None),
        ("foreign origin", Some("http://evil.example")),
        ("null origin", Some("null")),
        ("api origin", Some("http://127.0.0.1:8080")),
        ("scheme only", Some("http://localhost")),
        ("trailing slash", Some("http://localhost:5173/")),
    ];
    for (name, origin) in origin_cases {
        let mut req = session_request(&body, origin, Some(&cookie), "application/json");
        req.headers_mut()
            .insert("sec-fetch-site", "same-origin".parse().unwrap());
        let r = send(&env.router, req).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{name}: {r:?}");
        assert!(r.set_cookies().is_empty(), "{name}");
        assert!(!ticket_used(&env.f, &ticket).await, "{name}");
    }
    // Not JSON: a form post of a page, and plain text.
    for content_type in ["application/x-www-form-urlencoded", "text/plain"] {
        let r = send(
            &env.router,
            session_request(&body, Some(ORIGIN), Some(&cookie), content_type),
        )
        .await;
        assert_oauth_error(&r, "invalid_request");
    }
    let r = send(
        &env.router,
        post_form(
            SESSION,
            &[("ticket", &ticket), ("binding", &p.binding)],
            &[("origin", ORIGIN)],
        ),
    )
    .await;
    assert_oauth_error(&r, "invalid_request");
    // Other methods.
    for method in [Method::PUT, Method::DELETE, Method::PATCH] {
        let req = Request::builder()
            .method(method)
            .uri(SESSION)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            send(&env.router, req).await.status,
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    assert!(!ticket_used(&env.f, &ticket).await);
    assert_eq!(count(&env.f, "session").await, sessions);
    // Nothing above spent the ticket: the webview's own post still works.
    let r = redeem_ticket(&env, &ticket, &p.binding, Some(&cookie)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
}

#[tokio::test]
async fn a_ticket_does_not_start_a_session_for_a_stopped_user_or_a_dead_approving_session() {
    let env = env().await;
    let p = Pending::new(1);

    let (ticket, _) = ticket_for(&env, TOM, &p).await;
    sqlx::query("UPDATE identity.session SET revoked_at = now(), revoked_reason = 'revoked' WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(
        &redeem_ticket(&env, &ticket, &p.binding, None).await,
        "invalid_grant",
    );

    let (ticket, _) = ticket_for(&env, MAYA, &p).await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(MAYA.as_uuid())
        .execute(env.f.test.admin())
        .await
        .unwrap();
    assert_oauth_error(
        &redeem_ticket(&env, &ticket, &p.binding, None).await,
        "invalid_grant",
    );
}

#[tokio::test]
async fn the_step_up_round_trip_refreshes_the_webview_session_and_the_action_then_passes() {
    let env = env().await;
    // The webview's session is 16 minutes old: a sensitive action needs a step-up.
    let (webview_cookie, _) = session(&env.f, TOM).await;
    advance(&env.f, 16 * 60);
    let stale = support::authenticate(&env.f.identity, &cookie_headers(&webview_cookie))
        .await
        .unwrap();
    let Authentication::Session { principal, .. } = stale else {
        panic!("not a session");
    };
    let err = require_step_up(&principal, env.f.clock.now()).unwrap_err();
    assert!(matches!(err, wrapt_authz::AuthzError::StepUpRequired));

    // The browser leg: the system browser signs in again (a fresh session), approves a step-up.
    let p = Pending::new(1).step_up("/settings/tokens?x=1");
    let uri = authorize_uri(&p.params());
    let (browser_cookie, browser) = session(&env.f, TOM).await;
    let page = send(&env.router, get(&uri, Some(&browser_cookie))).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    let code = approve_in(&env, &browser_cookie, &browser, &p).await;
    let r = redeem_code(&env, &code, &p).await;
    assert!(json_body(&r).get("access_token").is_none());
    let ticket = json_body(&r)["ticket"].as_str().unwrap().to_owned();

    // The webview redeems the ticket with its own cookie and ends up with a fresh session.
    let r = redeem_ticket(&env, &ticket, &p.binding, Some(&webview_cookie)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_body(&r), json!({"redirect": "/settings/tokens?x=1"}));
    let set_cookie = r.set_cookie("wrapt_session").unwrap();
    let fresh = support::authenticate(&env.f.identity, &cookie_headers(&set_cookie))
        .await
        .unwrap();
    let Authentication::Session { principal, .. } = fresh else {
        panic!("not a session");
    };
    require_step_up(&principal, env.f.clock.now()).expect("the action now passes");
    // The old webview session is gone.
    let old = support::authenticate(&env.f.identity, &cookie_headers(&webview_cookie)).await;
    assert!(!matches!(old, Ok(Authentication::Session { .. })));
    assert_eq!(pat_rows(&env.f).await, 0);
}

/// OS6b: the provider of the approving session travels through approval and redemption, so a
/// step-up from the desktop's webview session goes back to the same OIDC provider.
#[tokio::test]
async fn a_desktop_oidc_session_steps_up_through_the_same_provider() {
    let env = env().await;
    let admin = support::admin_cx(&env.f, MAYA, 60);
    let provider = env
        .f
        .identity
        .create_auth_provider(
            &admin,
            wrapt_identity::NewAuthProvider::oidc(
                "acme",
                "Acme",
                "https://idp.example",
                "client-1",
            ),
        )
        .await
        .unwrap()
        .id
        .unwrap();
    env.f
        .identity
        .set_auth_provider_enabled(&admin, provider, true, None)
        .await
        .unwrap();
    let mut start = StartSession::new(TOM, SignInMethod::Oidc);
    start.auth_time = Some(env.f.clock.now());
    start.provider_id = Some(provider);
    let browser = env.f.identity.start_session(start).await.unwrap();
    let browser_cookie = cookie_pair(&browser.set_cookie).to_owned();

    let p = Pending::new(1).step_up("/settings/tokens?x=1");
    let code = approve_in(&env, &browser_cookie, &browser.info, &p).await;
    let r = redeem_code(&env, &code, &p).await;
    let ticket = json_body(&r)["ticket"].as_str().unwrap().to_owned();
    let r = redeem_ticket(&env, &ticket, &p.binding, None).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let set_cookie = r.set_cookie("wrapt_session").unwrap();

    let row: (String, Option<uuid::Uuid>) = sqlx::query_as(
        "SELECT sign_in_method, provider_id FROM identity.session
         WHERE revoked_at IS NULL ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(env.f.test.admin())
    .await
    .unwrap();
    assert_eq!(row, ("oidc".to_owned(), Some(provider)));

    let login = send(
        &env.router,
        get(
            "/auth/login?step_up=1&return=%2Fsettings",
            Some(cookie_pair(&set_cookie)),
        ),
    )
    .await;
    assert_eq!(login.status, StatusCode::SEE_OTHER, "{login:?}");
    assert_eq!(
        login.location(),
        "/auth/oidc/acme?step_up=1&return=%2Fsettings"
    );
}

#[tokio::test]
async fn a_step_up_ticket_is_refused_with_another_users_session_or_an_old_approval() {
    let env = env().await;
    let p = Pending::new(1).step_up("/settings");
    // Another user's session in the webview.
    let (maya_cookie, maya) = session(&env.f, MAYA).await;
    let (ticket, _) = ticket_for(&env, TOM, &p).await;
    let r = redeem_ticket(&env, &ticket, &p.binding, Some(&maya_cookie)).await;
    assert_oauth_error(&r, "invalid_grant");
    let maya_revoked: bool =
        query_scalar("SELECT revoked_at IS NOT NULL FROM identity.session WHERE id = $1")
            .bind(maya.id)
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert!(
        !maya_revoked,
        "the refused redemption leaves the other session alone"
    );

    // An approval whose sign-in is 15 minutes and 20 seconds old by the time the webview redeems.
    let (cookie, info) = session(&env.f, TOM).await;
    advance(&env.f, 14 * 60 + 30);
    let code = approve_in(&env, &cookie, &info, &p).await;
    let r = redeem_code(&env, &code, &p).await;
    let ticket = json_body(&r)["ticket"].as_str().unwrap().to_owned();
    advance(&env.f, 50);
    assert_oauth_error(
        &redeem_ticket(&env, &ticket, &p.binding, None).await,
        "invalid_grant",
    );
}

#[tokio::test]
async fn a_deep_link_alone_redeems_nothing() {
    let env = env().await;
    let p = Pending::new(1).redirect(DEEP_LINK);
    let code = approve(&env, TOM, &p).await;
    // `workplace://auth?code=..&state=..` is all that arrives at the shell. The code alone is no
    // login: the token call needs the verifier, a ticket needs the binding and the instance Origin.
    let r = send(
        &env.router,
        token_request(
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", DEEP_LINK),
            ],
            &[],
        ),
    )
    .await;
    assert_oauth_error(&r, "invalid_request");
    let wrong = Pending::new(9).redirect(DEEP_LINK);
    let r = redeem_code(&env, &code, &wrong).await;
    assert_oauth_error(&r, "invalid_grant");
    assert_eq!(pat_rows(&env.f).await, 0);
    // No link-shaped request reaches the session endpoint: GET navigations are 405.
    let r = send(
        &env.router,
        get(&format!("{SESSION}?ticket={code}&state={STATE}"), None),
    )
    .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(r.set_cookies().is_empty());
}

// --- atomicity -------------------------------------------------------------------------------

/// Fails the sign-in event while `armed`, and records everything else.
struct FailSignedIn {
    armed: AtomicBool,
}

impl IdentityEventSink for FailSignedIn {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        let fail =
            self.armed.load(Ordering::SeqCst) && matches!(event, IdentityEvent::SignedIn { .. });
        Box::pin(async move {
            if fail {
                Err(IdentityError::Internal("the sink failed"))
            } else {
                Ok(())
            }
        })
    }
}

#[tokio::test]
async fn a_failure_after_the_ticket_is_consumed_rolls_the_whole_redemption_back() {
    let env = env().await;
    let p = Pending::new(1);
    let (ticket, _) = ticket_for(&env, TOM, &p).await;
    let (old_cookie, old) = session(&env.f, TOM).await;
    let sessions = count(&env.f, "session").await;

    let sink = Arc::new(FailSignedIn {
        armed: AtomicBool::new(true),
    });
    let failing = with_sink(&env.f, env.f.test.db(), sink.clone());
    let failing_router = failing.router();
    let r = redeem_ticket_via(&failing_router, &ticket, &p.binding, Some(&old_cookie)).await;
    assert!(r.status.is_server_error(), "{r:?}");
    assert!(r.set_cookies().is_empty(), "{r:?}");
    assert!(
        !ticket_used(&env.f, &ticket).await,
        "the ticket mark rolled back"
    );
    assert_eq!(
        count(&env.f, "session").await,
        sessions,
        "no session was created"
    );
    let revoked: bool =
        query_scalar("SELECT revoked_at IS NOT NULL FROM identity.session WHERE id = $1")
            .bind(old.id)
            .fetch_one(env.f.test.admin())
            .await
            .unwrap();
    assert!(!revoked, "the rotation rolled back too");

    // The failure was the sink's: the same ticket works once it is healthy.
    sink.armed.store(false, Ordering::SeqCst);
    let r = redeem_ticket_via(&failing_router, &ticket, &p.binding, Some(&old_cookie)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(count(&env.f, "session").await, sessions + 1);
}

#[tokio::test]
async fn two_concurrent_redemptions_of_one_ticket_yield_exactly_one_session() {
    let env = env().await;
    let p = Pending::new(1);
    let (ticket, _) = ticket_for(&env, TOM, &p).await;
    let sessions = count(&env.f, "session").await;
    let (a, b) = tokio::join!(
        redeem_ticket(&env, &ticket, &p.binding, None),
        redeem_ticket(&env, &ticket, &p.binding, None)
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::BAD_REQUEST],
        "{a:?} {b:?}"
    );
    assert_eq!(count(&env.f, "session").await, sessions + 1);
    let cookies = a.set_cookies().len() + b.set_cookies().len();
    assert!(cookies >= 1);
}

#[tokio::test]
async fn two_concurrent_redemptions_of_one_code_yield_exactly_one_ticket() {
    let env = env().await;
    let p = Pending::new(1);
    let code = approve(&env, TOM, &p).await;
    let (a, b) = tokio::join!(redeem_code(&env, &code, &p), redeem_code(&env, &code, &p));
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::BAD_REQUEST],
        "{a:?} {b:?}"
    );
    assert_eq!(pat_rows(&env.f).await, 1);
}

// --- audit -----------------------------------------------------------------------------------

#[tokio::test]
async fn every_success_and_refusal_is_recorded_without_a_secret() {
    let env = env().await;
    let p = Pending::new(1);
    let (cookie, info) = session(&env.f, TOM).await;
    let code = approve_in(&env, &cookie, &info, &p).await;
    let wrong = Pending::new(2);

    // token stage: a wrong verifier, then a replay of the burnt code, then an unknown code.
    let r = send(
        &env.router,
        token_request(&exchange_fields(&code, &wrong.verifier, LOOPBACK), &[]),
    )
    .await;
    assert_oauth_error(&r, "invalid_grant");
    assert_oauth_error(&redeem_code(&env, &code, &p).await, "invalid_grant");
    assert_oauth_error(
        &redeem_code(&env, &"A".repeat(43), &p).await,
        "invalid_grant",
    );

    // A good login: token, then a session with the wrong binding (burns), then a good one.
    let (ticket, body) = ticket_for(&env, TOM, &p).await;
    let token = body["access_token"].as_str().unwrap().to_owned();
    let r = redeem_ticket(&env, &ticket, &wrong.binding, None).await;
    assert_oauth_error(&r, "invalid_grant");
    let (ticket2, _) = ticket_for(&env, TOM, &p).await;
    let ok = redeem_ticket(&env, &ticket2, &p.binding, None).await;
    assert_eq!(ok.status, StatusCode::OK);
    // And an origin refusal.
    let r = send(
        &env.router,
        session_request(
            &json!({"ticket": ticket2, "binding": p.binding}),
            Some("http://evil.example"),
            None,
            "application/json",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let events = env.f.sink.events();
    let refused: Vec<(String, String)> = events
        .iter()
        .filter_map(|e| match e {
            IdentityEvent::DesktopLoginRefused { stage, reason, .. } => {
                Some((stage.clone(), reason.clone()))
            }
            _ => None,
        })
        .collect();
    let has = |stage: &str, reason: &str| refused.iter().any(|(s, r)| s == stage && r == reason);
    assert!(has("token", "verifier"), "{refused:?}");
    assert!(has("token", "used"), "{refused:?}");
    assert!(has("token", "unknown"), "{refused:?}");
    assert!(has("session", "binding"), "{refused:?}");
    assert!(has("session", "origin"), "{refused:?}");
    let count_of = |f: fn(&IdentityEvent) -> bool| events.iter().filter(|e| f(e)).count();
    assert_eq!(
        count_of(|e| matches!(e, IdentityEvent::DesktopLoginApproved { .. })),
        3
    );
    assert_eq!(
        count_of(|e| matches!(e, IdentityEvent::DesktopLoginRedeemed { .. })),
        2
    );
    assert_eq!(
        count_of(|e| matches!(e, IdentityEvent::DesktopLoginSessionStarted { .. })),
        1
    );

    // No event holds a secret.
    let dump = format!("{events:?}");
    for secret in [
        code.as_str(),
        ticket.as_str(),
        ticket2.as_str(),
        token.as_str(),
        p.verifier.as_str(),
        p.binding.as_str(),
        wrong.verifier.as_str(),
        wrong.binding.as_str(),
        p.binding_hash().as_str(),
        p.challenge().as_str(),
        info.csrf_token.as_str(),
    ] {
        assert!(!dump.contains(secret), "an event holds a secret");
    }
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
async fn logs_never_contain_a_code_a_verifier_a_binding_a_ticket_or_a_token() {
    let env = env().await;
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let p = Pending::new(1);
    let wrong = Pending::new(2);
    let (cookie, info) = session(&env.f, TOM).await;
    let r = send(&env.router, get(&authorize_uri(&p.params()), Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::OK);
    let code = approve_in(&env, &cookie, &info, &p).await;
    send(
        &env.router,
        token_request(&exchange_fields(&code, &wrong.verifier, LOOPBACK), &[]),
    )
    .await;
    let (ticket, body) = ticket_for(&env, TOM, &p).await;
    let token = body["access_token"].as_str().unwrap().to_owned();
    send(
        &env.router,
        session_request(
            &json!({"ticket": ticket, "binding": wrong.binding}),
            Some(ORIGIN),
            None,
            "application/json",
        ),
    )
    .await;
    let (ticket2, _) = ticket_for(&env, TOM, &p).await;
    let ok = redeem_ticket(&env, &ticket2, &p.binding, None).await;
    let new_cookie = ok.set_cookie("wrapt_session").unwrap();

    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    for secret in [
        code.as_str(),
        ticket.as_str(),
        ticket2.as_str(),
        token.as_str(),
        p.verifier.as_str(),
        p.binding.as_str(),
        wrong.verifier.as_str(),
        wrong.binding.as_str(),
        info.csrf_token.as_str(),
        cookie.split('=').nth(1).unwrap(),
        cookie_pair(&new_cookie).split('=').nth(1).unwrap(),
    ] {
        assert!(!log.contains(secret), "the log contains a secret");
    }
}
