//! B5, the CLI loopback login inside KR7's stack (ADR-0012 plan D7): identity's router behind
//! `layers::apply`, identity as the authenticator, idempotency storage on, so the stack's CSRF
//! and idempotency rules are the real ones. Identity's own tests (`wrapt-identity`'s
//! `tests/cli_login.rs`) cover the endpoint logic. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::{body_json, send};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_http::{HttpApp, HttpConfig, HttpContext, RouteTable, layers};
use wrapt_identity::{
    FIXTURE_PEOPLE, Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SignInMethod, StartSession,
    TracingSink,
};
use wrapt_testkit::{TestDb, manual_clock};

const ORIGIN: &str = "http://localhost:5173";
const REDIRECT: &str = "http://127.0.0.1:43111/callback";
const STATE: &str = "state-0123456789_abcdef-XYZ";
/// The example of RFC 7636 appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const KEY: &str = "idem-key-cli-0001";

struct Stack {
    test: TestDb,
    identity: Identity,
    app: HttpApp,
    clock: Arc<ManualClock>,
}

async fn stack() -> Stack {
    let test = TestDb::new().await.unwrap();
    let clock = manual_clock();
    let identity = Identity::new(
        IdentityDeps {
            db: test.db().clone(),
            clock: clock.clone() as Arc<dyn Clock>,
            sink: Arc::new(TracingSink),
            membership: Vec::new(),
        },
        IdentityConfig::new(ORIGIN.parse().unwrap()),
        &RuntimeEnv {
            env_name: "development".to_owned(),
            listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
            in_container: false,
        },
    )
    .unwrap();
    identity.load_fixture_people(&FIXTURE_PEOPLE).await.unwrap();
    let cx = HttpContext::new(
        HttpConfig::new(ORIGIN),
        Arc::new(identity.clone()),
        clock.clone() as Arc<dyn Clock>,
    )
    .with_session_cookie(identity.session_cookie_name())
    .with_idempotency(test.db().clone(), None);
    let app = layers::apply(identity.router(), &RouteTable::new(), Arc::new(cx));
    Stack {
        test,
        identity,
        app,
        clock,
    }
}

impl Stack {
    /// A fresh browser session: the `Cookie` header value and the CSRF token.
    async fn session(&self) -> (String, String) {
        let mut start = StartSession::new(FIXTURE_PEOPLE[1].id, SignInMethod::Password);
        start.auth_time = Some(self.clock.now());
        let s = self.identity.start_session(start).await.unwrap();
        let cookie = s.set_cookie.split(';').next().unwrap().to_owned();
        (cookie, s.info.csrf_token)
    }

    async fn count(&self, table: &str) -> i64 {
        query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// A correct JSON consent post as the browser would send it, with `change` applied.
    fn consent(
        cookie: &str,
        csrf: Option<&str>,
        origin: Option<&str>,
        decision: &str,
    ) -> Request<Body> {
        let mut b = Request::builder()
            .method("POST")
            .uri("/auth/cli/authorize")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, cookie);
        if let Some(csrf) = csrf {
            b = b.header("x-csrf-token", csrf);
        }
        if let Some(origin) = origin {
            b = b.header(header::ORIGIN, origin);
        }
        let body = json!({
            "state": STATE,
            "redirect_uri": REDIRECT,
            "code_challenge": CHALLENGE,
            "decision": decision,
        });
        b.body(Body::from(body.to_string())).unwrap()
    }

    /// Approves through the stack and returns the code.
    async fn approve(&self) -> String {
        let (cookie, csrf) = self.session().await;
        let res = send(
            &self.app,
            Self::consent(&cookie, Some(&csrf), Some(ORIGIN), "allow"),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        let redirect = body_json(res).await["redirect"]
            .as_str()
            .unwrap()
            .to_owned();
        param(&redirect, "code").unwrap()
    }
}

/// The value of query parameter `name` in `url` (the values here are URL-safe).
fn param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| v.to_owned())
    })
}

fn exchange(code: &str, extra: &[(&str, &str)]) -> Request<Body> {
    let body = format!(
        "grant_type=authorization_code&code={code}&code_verifier={VERIFIER}&redirect_uri=http%3A%2F%2F127.0.0.1%3A43111%2Fcallback"
    );
    let mut b = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    for (k, v) in extra {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

async fn token_of(res: axum::response::Response) -> String {
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = body_json(res).await;
    body["access_token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_consent_page_and_the_json_post_pass_the_stack() {
    let s = stack().await;
    let (cookie, csrf) = s.session().await;
    let uri = format!(
        "/auth/cli/authorize?response_type=code&redirect_uri={}&state={STATE}&code_challenge={CHALLENGE}&code_challenge_method=S256",
        "http%3A%2F%2F127.0.0.1%3A43111%2Fcallback"
    );
    let page = send(
        &s.app,
        Request::builder()
            .uri(uri)
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(csp.contains("connect-src 'self'") && csp.contains("script-src 'nonce-"));
    let html = String::from_utf8(support::body_bytes(page).await.to_vec()).unwrap();
    assert!(html.contains(&csrf));

    // What the page's script sends.
    let res = send(
        &s.app,
        Stack::consent(&cookie, Some(&csrf), Some(ORIGIN), "allow"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let redirect = body_json(res).await["redirect"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(redirect.starts_with(REDIRECT), "{redirect}");
    assert_eq!(param(&redirect, "state").as_deref(), Some(STATE));
    assert!(param(&redirect, "code").is_some());
    assert_eq!(s.count("identity.cli_login").await, 1);

    // And a denial.
    let res = send(
        &s.app,
        Stack::consent(&cookie, Some(&csrf), Some(ORIGIN), "deny"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let redirect = body_json(res).await["redirect"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(param(&redirect, "error").as_deref(), Some("access_denied"));
    assert_eq!(s.count("identity.cli_login").await, 1);
}

#[tokio::test]
async fn a_consent_post_without_the_token_or_from_a_foreign_origin_or_as_a_form_stores_no_code() {
    let s = stack().await;
    let (cookie, csrf) = s.session().await;
    let form = |csrf: &str, origin: &str| {
        Request::builder()
            .method("POST")
            .uri("/auth/cli/authorize")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, &cookie)
            .header("x-csrf-token", csrf)
            .header(header::ORIGIN, origin)
            .body(Body::from(format!(
                "state={STATE}&redirect_uri=x&code_challenge={CHALLENGE}&decision=allow"
            )))
            .unwrap()
    };
    let cases: Vec<(&str, Request<Body>)> = vec![
        (
            "no token",
            Stack::consent(&cookie, None, Some(ORIGIN), "allow"),
        ),
        (
            "wrong token",
            Stack::consent(&cookie, Some("wrong"), Some(ORIGIN), "allow"),
        ),
        (
            "foreign origin",
            Stack::consent(&cookie, Some(&csrf), Some("http://evil.example"), "allow"),
        ),
        (
            "the API origin",
            Stack::consent(&cookie, Some(&csrf), Some("http://127.0.0.1:8080"), "allow"),
        ),
        (
            "no origin",
            Stack::consent(&cookie, Some(&csrf), None, "allow"),
        ),
        ("a form post", form(&csrf, ORIGIN)),
        ("a form post, no token", form("", "http://evil.example")),
    ];
    for (name, req) in cases {
        let res = send(&s.app, req).await;
        assert!(res.status().is_client_error(), "{name}: {}", res.status());
        assert_ne!(res.status(), StatusCode::OK, "{name}");
        assert!(res.headers().get(header::LOCATION).is_none(), "{name}");
        assert_eq!(s.count("identity.cli_login").await, 0, "{name}");
    }
}

#[tokio::test]
async fn an_exchange_carrying_a_pat_and_a_key_is_refused_and_stores_nothing() {
    let s = stack().await;
    // A first login gives a PAT to present.
    let code = s.approve().await;
    let pat = token_of(send(&s.app, exchange(&code, &[])).await).await;
    assert_eq!(s.count("identity.pat").await, 1);

    let code = s.approve().await;
    let bearer = format!("Bearer {pat}");
    let res = send(
        &s.app,
        exchange(
            &code,
            &[("authorization", &bearer), ("idempotency-key", KEY)],
        ),
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(res).await, json!({ "error": "invalid_request" }));
    assert_eq!(s.count("identity.pat").await, 1, "no PAT was created");
    assert_eq!(s.count("api.idempotency").await, 0, "nothing was stored");

    // The code was not spent: a clean exchange still works.
    let second = token_of(send(&s.app, exchange(&code, &[])).await).await;
    assert_ne!(second, pat);
    assert_eq!(s.count("identity.pat").await, 2);
    assert_eq!(s.count("api.idempotency").await, 0);
}

#[tokio::test]
async fn an_anonymous_exchange_with_a_key_succeeds_and_leaves_no_row() {
    let s = stack().await;
    let code = s.approve().await;
    let res = send(&s.app, exchange(&code, &[("idempotency-key", KEY)])).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(!res.headers().contains_key("idempotent-replayed"));
    let body = body_json(res).await;
    assert_eq!(body["token_type"], "bearer");
    assert_eq!(s.count("identity.pat").await, 1);
    assert_eq!(s.count("api.idempotency").await, 0);

    // The same key and the same code are not replayed: the code is spent.
    let res = send(&s.app, exchange(&code, &[("idempotency-key", KEY)])).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(res).await, json!({ "error": "invalid_grant" }));
    assert_eq!(s.count("identity.pat").await, 1);
    assert_eq!(s.count("api.idempotency").await, 0);
}

#[tokio::test]
async fn an_exchange_with_the_session_cookie_is_refused_in_the_stack() {
    let s = stack().await;
    let code = s.approve().await;
    let (cookie, _) = s.session().await;
    let res = send(
        &s.app,
        exchange(&code, &[("cookie", &cookie), ("idempotency-key", KEY)]),
    )
    .await;
    // The stack refuses the cookie session without its CSRF token before identity sees it;
    // either way no token exists afterwards.
    assert!(res.status().is_client_error(), "{}", res.status());
    assert_eq!(s.count("identity.pat").await, 0);
    assert_eq!(s.count("api.idempotency").await, 0);
}
