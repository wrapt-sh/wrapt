//! The first-run gate through the assembled app (ADR-0109 §4): a pending person is refused on
//! every operation of the OpenAPI document except the allow-list, with a PAT and on `/mcp`, and
//! the CLI login and the step-up sign-in behave as the ADR says. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use support::{
    MAYA, TOM, TestApp, authenticate, body_json, body_text, build_on, config, get_with,
    grant_platform_roles, http_app, load_fixture_people, pending_user, send, session_cx, sign_in,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_http::HttpApp;
use wrapt_http::onboarding_gate::ALLOW_LIST;
use wrapt_http::ratelimit::RateQuota;
use wrapt_identity::{CreatePat, SignInMethod, StartSession};
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_testkit::TestDb;

const REDIRECT: &str = "http://127.0.0.1:43111/callback";
const STATE: &str = "state-0123456789_abcdef-XYZ";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

struct Browser {
    cookie: String,
    csrf: String,
}

async fn setup() -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    // The walk below makes hundreds of calls with one session: lift the rate limits.
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.session = RateQuota::new(100_000, 1, 100_000);
    cfg.http.rate_limits.token = RateQuota::new(100_000, 1, 100_000);
    cfg.http.rate_limits.expensive = RateQuota::new(100_000, 1, 100_000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    // The company instance: Google and Granola are required (the start-up backfill).
    support::require_google_and_granola(&t).await;
    let app = http_app(&t);
    (t, app)
}

async fn browser(t: &TestApp, app: &HttpApp, user: wrapt_core::id::UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn request(b: &Browser, method: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, &b.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &b.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap()
}

/// The code of a problem document, or an empty string.
async fn code_of(res: axum::http::Response<Body>) -> String {
    let text = body_text(res).await;
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v["code"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// ADR-0109 §4's table, with the plan's additions (the step-up sign-in and the realtime upgrade).
fn adr_table() -> BTreeSet<(&'static str, &'static str)> {
    [
        ("GET", "/api/v1/bootstrap"),
        ("GET", "/api/v1/me"),
        ("GET", "/auth/login"),
        ("GET", "/auth/callback"),
        ("POST", "/auth/logout"),
        ("POST", "/auth/invite/preview"),
        ("POST", "/auth/invite/start"),
        ("GET", "/auth/invite/retry"),
        ("GET", "/api/v1/onboarding"),
        ("POST", "/api/v1/onboarding:complete"),
        ("POST", "/api/v1/onboarding/steps/{id}:tick"),
        ("GET", "/api/v1/integrations/catalog"),
        ("GET", "/api/v1/integrations/connections"),
        ("POST", "/api/v1/integrations/connections:connect"),
        ("POST", "/api/v1/integrations/connections/{id}:connect"),
        ("POST", "/api/v1/integrations/connections/{id}:disconnect"),
        ("GET", "/api/v1/integrations/oauth/callback"),
        ("GET", "/auth/google"),
        ("GET", "/api/v1/ws"),
        // OS6a (ADR-0120 section 3): a password session's step-up, never credential issuance.
        ("POST", "/auth/password/step-up"),
        // OS6h (ADR-0120 section 3): a passkey session confirms with its passkey on the connect
        // step, like the password step-up. Managing passkeys (`/me/passkeys`,
        // `/auth/passkey/register/*`) is NOT allowed here: finish onboarding first.
        ("POST", "/auth/passkey/step-up/start"),
        ("POST", "/auth/passkey/step-up/finish"),
        // OS6b (ADR-0120 section 3): a generic OIDC provider's start and callback.
        ("GET", "/auth/oidc/{slug}"),
        ("GET", "/auth/oidc/{slug}/callback"),
        // OS6g-5 (ADR-0109 section 4, option A): a pending person may
        // use the email link to confirm it is them, and for nothing else. The request is a
        // dedicated route whose only target is the caller; `/auth/magic-link/request` stays off.
        ("POST", "/auth/magic-link/step-up"),
        ("GET", "/auth/magic-link/confirm"),
        ("POST", "/auth/magic-link/confirm"),
    ]
    .into_iter()
    .collect()
}

#[test]
fn the_allow_list_is_the_adr_table() {
    let actual: BTreeSet<_> = ALLOW_LIST.iter().copied().collect();
    assert_eq!(actual, adr_table());
}

#[tokio::test]
async fn every_operation_of_the_openapi_document_is_refused_for_a_pending_session_but_the_allow_list()
 {
    let (t, app) = setup().await;
    let doc = serde_json::to_value(wrapt_app::http::static_document().await.unwrap()).unwrap();
    pending_user(&t, TOM).await;
    let tom = browser(&t, &app, TOM).await;

    let allowed: BTreeSet<(String, String)> = ALLOW_LIST
        .iter()
        .map(|(m, p)| ((*m).to_owned(), (*p).to_owned()))
        .collect();
    let mut seen_allowed = BTreeSet::new();
    let mut refused = 0;
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, _) in item.as_object().unwrap() {
            let method = method.to_uppercase();
            if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method.as_str()) {
                continue;
            }
            let uri = fill(path);
            let res = send(&app, request(&tom, &method, &uri), None).await;
            let status = res.status();
            let code = code_of(res).await;
            if allowed.contains(&(method.clone(), path.clone())) {
                assert_ne!(
                    code, "onboarding_required",
                    "{method} {path} is on the allow-list"
                );
                // `onboarding:complete` finishes a person with nothing required: gate them again.
                pending_user(&t, TOM).await;
                seen_allowed.insert((method, path.clone()));
            } else {
                assert_eq!(
                    (status, code.as_str()),
                    (StatusCode::FORBIDDEN, "onboarding_required"),
                    "{method} {path} must be refused for a pending person"
                );
                refused += 1;
            }
        }
    }
    assert!(
        refused > 100,
        "the document has many operations ({refused})"
    );
    // Every allow-listed API operation that exists in the document was walked.
    for (m, p) in ALLOW_LIST {
        if p.starts_with("/api/v1/") && *p != "/api/v1/ws" {
            assert!(
                seen_allowed.contains(&((*m).to_owned(), (*p).to_owned())),
                "{m} {p} is not an operation of the document"
            );
        }
    }
}

/// A concrete URI for an OpenAPI path: every `{name}` becomes a plausible value.
fn fill(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}').unwrap() + open;
        out.push_str("abc1");
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

#[tokio::test]
async fn a_pat_and_mcp_are_refused_for_a_pending_person_and_a_settled_one_is_untouched() {
    let (t, app) = setup().await;
    // A token issued while Tom was onboarded; the gate still refuses it once he is pending.
    let token = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&t, TOM, Role::Member, 60),
            CreatePat {
                name: "ci".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    let bearer = |method: &str, uri: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };
    let before = send(&app, bearer("GET", "/api/v1/inbox/items"), None).await;
    assert_eq!(before.status(), StatusCode::OK);

    pending_user(&t, TOM).await;
    for (method, uri) in [
        ("GET", "/api/v1/inbox/items"),
        ("GET", "/api/v1/tasks"),
        ("POST", "/mcp"),
    ] {
        let res = send(&app, bearer(method, uri), None).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(code_of(res).await, "onboarding_required", "{method} {uri}");
    }
    // Maya, who is settled, is untouched.
    let maya = browser(&t, &app, MAYA).await;
    let ok = send(&app, request(&maya, "GET", "/api/v1/inbox/items"), None).await;
    assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_dev_seeded_users_and_bootstrap_admins_are_not_gated() {
    let (t, app) = setup().await;
    for user in [MAYA, TOM] {
        let b = browser(&t, &app, user).await;
        let res = send(&app, request(&b, "GET", "/api/v1/inbox/items"), None).await;
        assert_eq!(res.status(), StatusCode::OK);
        let me = send(&app, request(&b, "GET", "/api/v1/me"), None).await;
        assert_eq!(me.status(), StatusCode::OK);
    }
}

fn authorize_uri() -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("response_type", "code"),
            ("redirect_uri", REDIRECT),
            ("state", STATE),
            ("code_challenge", CHALLENGE),
            ("code_challenge_method", "S256"),
        ])
        .finish();
    format!("/auth/cli/authorize?{query}")
}

#[tokio::test]
async fn the_cli_login_is_refused_while_pending_and_works_after_onboarding() {
    let (t, app) = setup().await;
    pending_user(&t, TOM).await;
    let tom = browser(&t, &app, TOM).await;

    let page = send(&app, get_with(&authorize_uri(), &tom.cookie), None).await;
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    assert_eq!(code_of(page).await, "onboarding_required");
    let consent = |b: &Browser| {
        Request::builder()
            .method("POST")
            .uri("/auth/cli/authorize")
            .header(header::COOKIE, &b.cookie)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &b.csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"state": STATE, "redirect_uri": REDIRECT, "code_challenge": CHALLENGE,
                       "decision": "allow"})
                .to_string(),
            ))
            .unwrap()
    };
    let post = send(&app, consent(&tom), None).await;
    assert_eq!(post.status(), StatusCode::FORBIDDEN);
    assert_eq!(code_of(post).await, "onboarding_required");

    // The checklist is done (the shell's `onboarding:complete` calls this).
    t.app
        .platform
        .identity
        .mark_onboarded(&session_cx(&t, TOM, Role::Member, 60))
        .await
        .unwrap();

    let page = send(&app, get_with(&authorize_uri(), &tom.cookie), None).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(body_text(page).await.contains("id=\"consent\""));
    let allowed = send(&app, consent(&tom), None).await;
    assert_eq!(allowed.status(), StatusCode::OK);
    let redirect = body_json(allowed).await["redirect"]
        .as_str()
        .unwrap()
        .to_owned();
    let code = url::Url::parse(&redirect)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("code_verifier", VERIFIER),
            ("redirect_uri", REDIRECT),
        ])
        .finish();
    let token = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/v1/auth/token")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(token.status(), StatusCode::OK);
    assert!(body_json(token).await["access_token"].is_string());
}

#[tokio::test]
async fn a_pending_person_with_a_stale_sign_in_can_step_up_and_then_connect() {
    let (t, app) = setup().await;
    pending_user(&t, TOM).await;
    // A session whose sign-in is older than the step-up window.
    let mut start = StartSession::new(TOM, SignInMethod::Dev);
    start.auth_time = Some(wrapt_core::time::Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    ));
    let stale = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = stale.set_cookie.split(';').next().unwrap().to_owned();
    let stale = Browser {
        cookie,
        csrf: stale.info.csrf_token,
    };
    let connect = |b: &Browser| {
        let mut req = request(b, "POST", "/api/v1/integrations/connections:connect");
        *req.body_mut() = Body::from(
            json!({"provider": "granola", "scope_kind": "user", "secrets": {"api_key": "grn_example"}})
                .to_string(),
        );
        req
    };

    // The connection change asks for a fresh sign-in, which the gate lets through to the handler.
    let res = send(&app, connect(&stale), None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(code_of(res).await, "step_up_required");

    // The step-up entry points are on the allow-list.
    let login = send(&app, get_with("/auth/login?step_up=1", &stale.cookie), None).await;
    assert_ne!(login.status(), StatusCode::FORBIDDEN, "login is not gated");
    assert_ne!(
        send(
            &app,
            get_with("/auth/google?step_up=1", &stale.cookie),
            None
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    // The step-up sign-in made a fresh session: the same call now reaches the connector logic.
    let fresh = t
        .app
        .platform
        .identity
        .start_session({
            let mut s = StartSession::new(TOM, SignInMethod::Dev);
            s.auth_time = Some(t.clock.now());
            s
        })
        .await
        .unwrap();
    let fresh = Browser {
        cookie: fresh.set_cookie.split(';').next().unwrap().to_owned(),
        csrf: fresh.info.csrf_token,
    };
    let res = send(&app, connect(&fresh), None).await;
    let code = code_of(res).await;
    assert_ne!(code, "onboarding_required");
    assert_ne!(code, "step_up_required");
}

#[tokio::test]
async fn a_pending_person_with_a_stale_oidc_session_steps_up_through_the_provider_and_connects() {
    use wrapt_identity::NewAuthProvider;
    let (t, app) = setup().await;
    pending_user(&t, TOM).await;
    let identity = &t.app.platform.identity;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    let provider = identity
        .create_auth_provider(
            &admin,
            NewAuthProvider::oidc("acme", "Acme", "https://idp.example", "client-1"),
        )
        .await
        .unwrap()
        .id
        .unwrap();
    identity
        .set_auth_provider_enabled(&admin, provider, true, None)
        .await
        .unwrap();
    // A session of the provider whose sign-in is older than the step-up window.
    let mut start = StartSession::new(TOM, SignInMethod::Oidc);
    start.provider_id = Some(provider);
    start.auth_time = Some(wrapt_core::time::Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    ));
    let stale = identity.start_session(start).await.unwrap();
    let cookie = stale.set_cookie.split(';').next().unwrap().to_owned();
    let stale = Browser {
        cookie,
        csrf: stale.info.csrf_token,
    };
    let connect = |b: &Browser| {
        let mut req = request(b, "POST", "/api/v1/integrations/connections:connect");
        *req.body_mut() = Body::from(
            json!({"provider": "granola", "scope_kind": "user", "secrets": {"api_key": "grn_example"}})
                .to_string(),
        );
        req
    };
    let res = send(&app, connect(&stale), None).await;
    assert_eq!(code_of(res).await, "step_up_required");

    // The sign-in page sends the pending person back to the provider of the session; the gate
    // lets the provider's start and callback through (the answers come from the handlers).
    let login = send(&app, get_with("/auth/login?step_up=1", &stale.cookie), None).await;
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        login.headers().get(header::LOCATION).unwrap(),
        "/auth/oidc/acme?step_up=1&return=%2F"
    );
    for uri in [
        "/auth/oidc/acme?step_up=1",
        "/auth/oidc/acme/callback?code=x&state=y",
    ] {
        let res = send(&app, get_with(uri, &stale.cookie), None).await;
        assert_ne!(res.status(), StatusCode::FORBIDDEN, "{uri} is not gated");
        assert_ne!(code_of(res).await, "onboarding_required", "{uri}");
    }

    // The step-up made a fresh session: the connection call reaches the connector logic.
    let mut fresh = StartSession::new(TOM, SignInMethod::Oidc);
    fresh.provider_id = Some(provider);
    fresh.auth_time = Some(t.clock.now());
    let fresh = identity.start_session(fresh).await.unwrap();
    let fresh = Browser {
        cookie: fresh.set_cookie.split(';').next().unwrap().to_owned(),
        csrf: fresh.info.csrf_token,
    };
    let code = code_of(send(&app, connect(&fresh), None).await).await;
    assert_ne!(code, "onboarding_required");
    assert_ne!(code, "step_up_required");

    // Completion: the checklist is done and the person leaves the gate.
    identity
        .mark_onboarded(&session_cx(&t, TOM, Role::Member, 60))
        .await
        .unwrap();
    let done = send(&app, request(&fresh, "GET", "/api/v1/inbox/items"), None).await;
    assert_eq!(done.status(), StatusCode::OK);
}

// --- OS6g-5: the email link as a step-up for a pending person ----------------------------------

const TOM_EMAIL: &str = "tom@wrapt.example";
const MAYA_EMAIL: &str = "maya@wrapt.example";
const MAGIC_COOKIE: &str = "wrapt_magic";

/// A transport that remembers every message: the recipient and the text.
#[derive(Default)]
struct Capture {
    sent: Mutex<Vec<(String, String)>>,
}

impl Transport for Capture {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        self.sent
            .lock()
            .unwrap()
            .push((email.to.address().to_owned(), email.text.clone()));
        Box::pin(std::future::ready(Ok(TransportReceipt {
            provider_message_id: None,
        })))
    }
}

impl Capture {
    async fn wait(&self, count: usize) -> Vec<(String, String)> {
        for _ in 0..300 {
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

/// The gate's company instance with mail on (a capturing transport) and the email link enabled.
async fn magic_setup(enable: bool) -> (TestApp, HttpApp, Arc<Capture>) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.session = RateQuota::new(100_000, 1, 100_000);
    cfg.http.rate_limits.token = RateQuota::new(100_000, 1, 100_000);
    cfg.http.rate_limits.expensive = RateQuota::new(100_000, 1, 100_000);
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let capture = Arc::new(Capture::default());
    let transport: Arc<dyn Transport> = capture.clone();
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            mail_transport: Some(transport),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    support::require_google_and_granola(&t).await;
    if enable {
        let identity = &t.app.platform.identity;
        let admin = session_cx(&t, MAYA, Role::Admin, 60);
        let list = identity.list_auth_providers(&admin).await.unwrap();
        let id = list
            .iter()
            .find(|p| p.kind == wrapt_identity::ProviderKind::MagicLink)
            .and_then(|p| p.id)
            .expect("the magic-link entry");
        identity
            .set_auth_provider_enabled(&admin, id, true, None)
            .await
            .unwrap();
    }
    let app = http_app(&t);
    (t, app, capture)
}

/// A pending Tom whose session signed in an hour ago (the step-up window has passed).
async fn stale_pending_tom(t: &TestApp) -> Browser {
    pending_user(t, TOM).await;
    let mut start = StartSession::new(TOM, SignInMethod::Dev);
    start.auth_time = Some(wrapt_core::time::Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    ));
    let stale = t.app.platform.identity.start_session(start).await.unwrap();
    Browser {
        cookie: stale.set_cookie.split(';').next().unwrap().to_owned(),
        csrf: stale.info.csrf_token,
    }
}

fn json_post(uri: &str, body: &Value, cookie: &str, csrf: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(csrf) = csrf {
        req = req.header("x-csrf-token", csrf);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

/// The `name=value` pair of the binding cookie a response sets.
fn binding_cookie(res: &axum::http::Response<Body>) -> String {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .find(|c| c.starts_with(MAGIC_COOKIE) || c.starts_with("__Host-wrapt_magic"))
        .expect("the binding cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn token_in(text: &str) -> String {
    text.split_whitespace()
        .find(|w| w.contains("#token="))
        .expect("a link in the mail")
        .trim_end_matches('.')
        .split_once("#token=")
        .unwrap()
        .1
        .to_owned()
}

fn connect(b: &Browser) -> Request<Body> {
    let mut req = request(b, "POST", "/api/v1/integrations/connections:connect");
    *req.body_mut() = Body::from(
        json!({"provider": "granola", "scope_kind": "user", "secrets": {"api_key": "grn_example"}})
            .to_string(),
    );
    req
}

#[tokio::test]
async fn a_pending_person_can_request_an_email_link_step_up_for_their_own_address() {
    let (t, app, capture) = magic_setup(true).await;
    let tom = stale_pending_tom(&t).await;
    // The body names ANOTHER address: it is ignored, the link goes to Tom's own.
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/step-up",
            &json!({"email": MAYA_EMAIL}),
            &tom.cookie,
            Some(&tom.csrf),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let mails = capture.wait(1).await;
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].0, TOM_EMAIL);
    capture.nothing_more(1).await;
}

#[tokio::test]
async fn a_pending_person_still_cannot_use_the_anonymous_email_link_request() {
    let (t, app, capture) = magic_setup(true).await;
    let tom = stale_pending_tom(&t).await;
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/request",
            &json!({"email": MAYA_EMAIL}),
            &tom.cookie,
            Some(&tom.csrf),
        ),
        None,
    )
    .await;
    let status = res.status();
    let code = code_of(res).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "onboarding_required")
    );
    capture.nothing_more(0).await;
}

#[tokio::test]
async fn a_pending_person_completes_the_email_link_and_stays_pending_and_can_then_connect() {
    let (t, app, capture) = magic_setup(true).await;
    let tom = stale_pending_tom(&t).await;
    let res = send(&app, connect(&tom), None).await;
    assert_eq!(code_of(res).await, "step_up_required");

    let res = send(
        &app,
        json_post(
            "/auth/magic-link/step-up",
            &json!({}),
            &tom.cookie,
            Some(&tom.csrf),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let jar = binding_cookie(&res);
    let token = token_in(&capture.wait(1).await[0].1);

    // The confirm page the link opens is reachable with the pending cookie.
    let page = send(
        &app,
        get_with("/auth/magic-link/confirm", &tom.cookie),
        None,
    )
    .await;
    assert_ne!(
        page.status(),
        StatusCode::FORBIDDEN,
        "the page is not gated"
    );

    // The link is opened in the same browser: the pending session and the binding cookie.
    let both = format!("{}; {jar}", tom.cookie);
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            &both,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let fresh_cookie = support::session_cookie(&res);
    assert_eq!(body_json(res).await, json!({"redirect": "/welcome"}));
    let fresh = Browser {
        csrf: authenticate(&t, &fresh_cookie).await.csrf_token.unwrap(),
        cookie: fresh_cookie,
    };

    // Still pending: nothing else opens, and onboarding did not end.
    let pending: bool =
        sqlx::query_scalar("SELECT onboarded_at IS NULL FROM identity.\"user\" WHERE id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(pending, "the link must not end onboarding");
    let res = send(&app, request(&fresh, "GET", "/api/v1/inbox/items"), None).await;
    assert_eq!(code_of(res).await, "onboarding_required");

    // The new session carries a fresh sign-in: the connection call reaches the connector logic.
    let code = code_of(send(&app, connect(&fresh), None).await).await;
    assert_ne!(code, "onboarding_required");
    assert_ne!(code, "step_up_required");
}

#[tokio::test]
async fn a_pending_person_cannot_complete_another_persons_link() {
    let (t, app, capture) = magic_setup(true).await;
    let tom = stale_pending_tom(&t).await;
    // A link for Maya, asked anonymously from the same browser.
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/request",
            &json!({"email": MAYA_EMAIL}),
            "",
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let jar = binding_cookie(&res);
    let mails = capture.wait(1).await;
    assert_eq!(mails[0].0, MAYA_EMAIL);
    let token = token_in(&mails[0].1);

    let both = format!("{}; {jar}", tom.cookie);
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            &both,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(res.headers().get_all(header::SET_COOKIE).iter().all(|c| {
        !c.to_str().unwrap().starts_with("wrapt_session=")
            && !c.to_str().unwrap().starts_with("__Host-wrapt_session=")
    }));
    assert_eq!(body_json(res).await, json!({"error": "invalid_or_expired"}));
    // The link is still live: Maya's own browser (no pending session) signs in with it.
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            &jar,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_empty_session_cookie_before_the_pending_one_does_not_lift_the_own_link_only_rule() {
    let (t, app, capture) = magic_setup(true).await;
    let tom = stale_pending_tom(&t).await;
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/request",
            &json!({"email": MAYA_EMAIL}),
            "",
            None,
        ),
        None,
    )
    .await;
    let jar = binding_cookie(&res);
    let mails = capture.wait(1).await;
    assert_eq!(mails[0].0, MAYA_EMAIL);
    let token = token_in(&mails[0].1);

    // The HTTP layer skips the empty value and authenticates Tom; identity must read the same one.
    let both = format!("wrapt_session=; {}; {jar}", tom.cookie);
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            &both,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(res.headers().get_all(header::SET_COOKIE).iter().all(|c| {
        !c.to_str().unwrap().starts_with("wrapt_session=")
            && !c.to_str().unwrap().starts_with("__Host-wrapt_session=")
    }));
    assert_eq!(body_json(res).await, json!({"error": "invalid_or_expired"}));
    // Maya's link is still live for her own browser.
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            &jar,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_step_up_answer_page_links_back_to_a_step_up_sign_in_a_pending_person_can_open() {
    let (t, app, _capture) = magic_setup(true).await;
    let tom = stale_pending_tom(&t).await;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("csrf", &tom.csrf)
        .append_pair("return", "/settings")
        .finish();
    let req = Request::builder()
        .method("POST")
        .uri("/auth/magic-link/step-up")
        .header(header::COOKIE, &tom.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let page = String::from_utf8(
        axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let href = page
        .split("href=\"")
        .map(|p| p.split('"').next().unwrap())
        .find(|h| h.starts_with("/auth/login"))
        .expect("a back link")
        .replace("&amp;", "&");
    assert!(href.starts_with("/auth/login?step_up=1"), "{href}");
    assert!(href.contains("return=%2Fsettings"), "{href}");
    let res = send(&app, get_with(&href, &tom.cookie), None).await;
    assert_ne!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_pending_token_cannot_complete_any_link_and_the_link_stays_live() {
    let (t, app, capture) = magic_setup(true).await;
    // A token issued while Tom was onboarded; the gate lets a pending token reach the confirm.
    let pat = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&t, TOM, Role::Member, 60),
            CreatePat {
                name: "ci".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    pending_user(&t, TOM).await;
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/request",
            &json!({"email": MAYA_EMAIL}),
            "",
            None,
        ),
        None,
    )
    .await;
    let jar = binding_cookie(&res);
    let token = token_in(&capture.wait(1).await[0].1);
    let mut req = json_post(
        "/auth/magic-link/confirm",
        &json!({"token": token}),
        &jar,
        None,
    );
    req.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {pat}").parse().unwrap(),
    );
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(res.headers().get_all(header::SET_COOKIE).iter().all(|c| {
        !c.to_str().unwrap().starts_with("wrapt_session=")
            && !c.to_str().unwrap().starts_with("__Host-wrapt_session=")
    }));
    assert_eq!(body_json(res).await, json!({"error": "forbidden"}));
    // Not consumed: the same link works without the token.
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/confirm",
            &json!({"token": token}),
            &jar,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn with_the_email_link_off_the_step_up_is_404_and_the_rest_is_refused_as_before() {
    let (t, app, capture) = magic_setup(false).await;
    let tom = stale_pending_tom(&t).await;
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/step-up",
            &json!({}),
            &tom.cookie,
            Some(&tom.csrf),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = send(
        &app,
        json_post(
            "/auth/magic-link/request",
            &json!({"email": MAYA_EMAIL}),
            &tom.cookie,
            Some(&tom.csrf),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(code_of(res).await, "onboarding_required");
    let res = send(&app, request(&tom, "GET", "/api/v1/inbox/items"), None).await;
    assert_eq!(code_of(res).await, "onboarding_required");
    capture.nothing_more(0).await;
}
