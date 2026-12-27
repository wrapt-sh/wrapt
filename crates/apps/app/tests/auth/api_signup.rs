//! The admin sign-up endpoints through the assembled app (OS6d T5, ADR-0120 sections 4 and 5):
//! `GET` and `PATCH /admin/signup` with `ETag` and `If-Match`, the mail-requirement rule
//! (`409 verification_unavailable`), the request queue, approve and deny, the authorization of
//! every route (admin plus a fresh sign-in; a member gets `404`; a personal access token never
//! has a fresh sign-in) and the whole path from a mailed confirmation to the approved person's
//! reset mail. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, app_pool, authenticate, body_json, config,
    grant_platform_roles, header_of, http_app, load_fixture_people, send, session_cx, sign_in,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_identity::CreatePat;
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_testkit::TestDb;

const SIGNUP: &str = "/api/v1/admin/signup";
const REQUESTS: &str = "/api/v1/admin/signup-requests";
const LENA: &str = "lena@mail.example";
const OMAR: &str = "omar@mail.example";
const PRIYA: &str = "priya@mail.example";
const GOOD: &str = "velvet-harbor-58-quartz";

/// A transport that remembers every message's text.
#[derive(Default)]
struct Capture {
    texts: Mutex<Vec<String>>,
    subjects: Mutex<Vec<String>>,
    fail: AtomicBool,
}

impl Transport for Capture {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        if self.fail.load(Ordering::SeqCst) {
            return Box::pin(std::future::ready(Err(TransportError::Permanent {
                code: wrapt_mail_api::codes::CONNECTION,
                smtp_status: None,
            })));
        }
        self.texts.lock().unwrap().push(email.text.clone());
        self.subjects.lock().unwrap().push(email.subject.clone());
        Box::pin(std::future::ready(Ok(TransportReceipt {
            provider_message_id: None,
        })))
    }
}

impl Capture {
    async fn wait(&self, count: usize) -> Vec<String> {
        for _ in 0..300 {
            if self.texts.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.texts.lock().unwrap().clone()
    }
}

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// The dev-configured app with password sign-in `password` and mail on (the capture) or off.
async fn world(password: bool, mail: Option<Arc<Capture>>) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let key = base64::engine::general_purpose::STANDARD.encode([7_u8; 32]);
    let flag = if password { "true" } else { "false" };
    let mut settings = vec![
        ("WRAPT__IDENTITY__PASSWORD__ENABLED", flag),
        ("WRAPT__IDENTITY__PROVIDER_SECRET_KEY", key.as_str()),
    ];
    if mail.is_none() {
        settings.push(("WRAPT__MAIL__TRANSPORT", "disabled"));
    }
    let cfg = config(&test, &settings);
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let transport: Option<Arc<dyn Transport>> = mail.map(|m| m as _);
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(&test).await),
            clock: Some(dyn_clock),
            mail_transport: transport,
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    let http = http_app(&t);
    (t, http)
}

/// The usual world: password on, mail on.
async fn mailed() -> (TestApp, HttpApp, Arc<Capture>) {
    let mail = Arc::new(Capture::default());
    let (t, app) = world(true, Some(mail.clone())).await;
    (t, app, mail)
}

fn req(
    who: &Browser,
    method: &str,
    path: &str,
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &who.csrf);
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

/// An anonymous `/auth` post with the app's origin.
fn auth_post(uri: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn ok(app: &HttpApp, r: Request<Body>, status: StatusCode) -> (Value, String) {
    let res = send(app, r, None).await;
    let etag = res
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let got = res.status();
    let body = body_json(res).await;
    assert_eq!(got, status, "{body}");
    (body, etag)
}

async fn problem(app: &HttpApp, r: Request<Body>, status: StatusCode, code: &str) -> Value {
    let res = send(app, r, None).await;
    assert_eq!(res.status(), status);
    assert!(header_of(&res, "content-type").starts_with("application/problem+json"));
    let body = body_json(res).await;
    assert_eq!(body["code"], code, "{body}");
    body
}

fn spec(t: &TestApp) -> Spec {
    Spec::new(&wrapt_app::http::document(&t.app).unwrap())
}

fn token_of(text: &str) -> String {
    let rest = text.split_once("#token=").expect("a fragment token").1;
    rest.chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect()
}

/// Switches the mode with the admin's tag.
async fn set_mode(app: &HttpApp, who: &Browser, mode: &str) -> Value {
    let (_, tag) = ok(app, req(who, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    ok(
        app,
        req(
            who,
            "PATCH",
            SIGNUP,
            Some(&json!({"mode": mode, "domains": ["mail.example"]})),
            &[("if-match", &tag)],
        ),
        StatusCode::OK,
    )
    .await
    .0
}

/// Files and confirms an approval-mode request for `email`; `n` is how many mails were sent
/// before (so the new one is the next).
async fn pending_request(app: &HttpApp, mail: &Capture, email: &str, n: usize) {
    let res = send(
        app,
        auth_post("/auth/signup/request", &json!({"email": email})),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let texts = mail.wait(n + 1).await;
    let token = token_of(&texts[n]);
    let res = send(
        app,
        auth_post("/auth/signup/confirm", &json!({"token": token})),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["status"], "pending");
}

async fn list(app: &HttpApp, who: &Browser, query: &str) -> Value {
    ok(
        app,
        req(who, "GET", &format!("{REQUESTS}{query}"), None, &[]),
        StatusCode::OK,
    )
    .await
    .0
}

fn id_of(page: &Value, email: &str) -> String {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["email"] == email)
        .unwrap_or_else(|| panic!("no request for {email} in {page}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

// ------------------------------------------------------------------------------ authorization

#[tokio::test]
async fn a_member_gets_404_on_every_route() {
    let (t, app, _) = mailed().await;
    let tom = browser(&t, &app, TOM).await;
    let id = uuid::Uuid::now_v7();
    for r in [
        req(&tom, "GET", SIGNUP, None, &[]),
        req(&tom, "PATCH", SIGNUP, Some(&json!({"mode": "closed"})), &[]),
        req(&tom, "GET", REQUESTS, None, &[]),
        req(
            &tom,
            "POST",
            &format!("{REQUESTS}/{id}:approve"),
            Some(&json!({"role": "member"})),
            &[],
        ),
        req(&tom, "POST", &format!("{REQUESTS}/{id}:deny"), None, &[]),
    ] {
        problem(&app, r, StatusCode::NOT_FOUND, "not_found").await;
    }
}

#[tokio::test]
async fn a_stale_sign_in_gets_step_up_required_on_every_change_but_reads_work() {
    let (t, app, _) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    ok(&app, req(&maya, "GET", REQUESTS, None, &[]), StatusCode::OK).await;
    let id = uuid::Uuid::now_v7();
    for r in [
        req(
            &maya,
            "PATCH",
            SIGNUP,
            Some(&json!({"mode": "closed"})),
            &[],
        ),
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{id}:approve"),
            Some(&json!({"role": "member"})),
            &[],
        ),
        req(&maya, "POST", &format!("{REQUESTS}/{id}:deny"), None, &[]),
    ] {
        problem(&app, r, StatusCode::FORBIDDEN, "step_up_required").await;
    }
}

#[tokio::test]
async fn an_admin_scoped_personal_access_token_may_read_but_every_change_needs_step_up() {
    let (t, app, _) = mailed().await;
    let token = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&t, MAYA, Role::Admin, 60),
            CreatePat {
                name: "signup".to_owned(),
                scopes: Some(vec!["harness:admin".parse().unwrap()]),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    let bearer = |method: &str, path: &str, body: Option<&Value>| {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        match body {
            Some(json) => {
                let bytes = serde_json::to_vec(json).unwrap();
                b = b
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len());
                b.body(Body::from(bytes)).unwrap()
            }
            None => b.body(Body::empty()).unwrap(),
        }
    };
    assert_eq!(
        send(&app, bearer("GET", SIGNUP, None), None).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        send(&app, bearer("GET", REQUESTS, None), None)
            .await
            .status(),
        StatusCode::OK
    );
    let id = uuid::Uuid::now_v7();
    for r in [
        bearer("PATCH", SIGNUP, Some(&json!({"mode": "closed"}))),
        bearer(
            "POST",
            &format!("{REQUESTS}/{id}:approve"),
            Some(&json!({"role": "member"})),
        ),
        bearer("POST", &format!("{REQUESTS}/{id}:deny"), None),
    ] {
        problem(&app, r, StatusCode::FORBIDDEN, "step_up_required").await;
    }
}

// ------------------------------------------------------------------------------ the policy

#[tokio::test]
async fn the_policy_reads_as_invite_and_changes_with_an_etag() {
    let (t, app, _) = mailed().await;
    let doc = spec(&t);
    let maya = browser(&t, &app, MAYA).await;

    let (view, etag) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    doc.check("GET", SIGNUP, 200, "application/json", &view);
    assert_eq!(view["mode"], "invite");
    assert_eq!(view["domains"], json!([]));
    assert_eq!(view["domain_role"], "member");
    assert_eq!(view["verification_available"], true);
    assert!(view["revision"].is_number());
    assert!(!etag.is_empty());

    let (changed, tag2) = ok(
        &app,
        req(
            &maya,
            "PATCH",
            SIGNUP,
            Some(&json!({
                "mode": "domain",
                "domains": ["Mail.Example", "mail.example", "corp.example"],
                "domain_role": "guest",
            })),
            &[("if-match", &etag)],
        ),
        StatusCode::OK,
    )
    .await;
    doc.check("PATCH", SIGNUP, 200, "application/json", &changed);
    assert_eq!(changed["mode"], "domain");
    assert_eq!(changed["domains"], json!(["mail.example", "corp.example"]));
    assert_eq!(changed["domain_role"], "guest");
    assert_ne!(tag2, etag);
    assert_eq!(
        changed["revision"].as_i64().unwrap(),
        view["revision"].as_i64().unwrap() + 1
    );

    // A stale tag is 412 and changes nothing; a field left out stays.
    problem(
        &app,
        req(
            &maya,
            "PATCH",
            SIGNUP,
            Some(&json!({"mode": "closed"})),
            &[("if-match", &etag)],
        ),
        StatusCode::PRECONDITION_FAILED,
        "version_conflict",
    )
    .await;
    let (kept, _tag3) = ok(
        &app,
        req(
            &maya,
            "PATCH",
            SIGNUP,
            Some(&json!({"mode": "closed"})),
            &[("if-match", &tag2)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(kept["mode"], "closed");
    assert_eq!(kept["domains"], json!(["mail.example", "corp.example"]));
    let (now, etag_now) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    // The read's tag also covers the body, so only the revision is compared.
    assert_ne!(etag_now, tag2);
    assert_eq!(now["revision"], kept["revision"]);
    assert_eq!(now["mode"], "closed");
}

#[tokio::test]
async fn bad_values_are_refused() {
    let (t, app, _) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    for body in [
        json!({"mode": "everyone"}),
        json!({"domain_role": "admin"}),
        json!({"domains": ["not a host"]}),
        json!({"unknown": 1}),
    ] {
        let res = send(&app, req(&maya, "PATCH", SIGNUP, Some(&body), &[]), None).await;
        assert!(res.status().is_client_error(), "{body}: {}", res.status());
        assert_ne!(res.status(), StatusCode::FORBIDDEN);
    }
    let (view, _) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    assert_eq!(view["mode"], "invite");
}

#[tokio::test]
async fn domain_and_approval_are_409_verification_unavailable_without_a_way_to_verify() {
    // No mail and no password sign-in, no trusted provider: nothing can verify an address.
    let (t, app) = world(false, None).await;
    let maya = browser(&t, &app, MAYA).await;
    let (view, tag) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    assert_eq!(view["verification_available"], false);
    for mode in ["domain", "approval"] {
        let body = problem(
            &app,
            req(
                &maya,
                "PATCH",
                SIGNUP,
                Some(&json!({"mode": mode, "domains": ["mail.example"]})),
                &[("if-match", &tag)],
            ),
            StatusCode::CONFLICT,
            "conflict",
        )
        .await;
        assert_eq!(body["reason"], "verification_unavailable", "{body}");
    }
    // `closed` and `invite` need nothing, and nothing was changed by the refusals.
    let (closed, _) = ok(
        &app,
        req(
            &maya,
            "PATCH",
            SIGNUP,
            Some(&json!({"mode": "closed"})),
            &[("if-match", &tag)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(closed["mode"], "closed");
}

#[tokio::test]
async fn mail_without_the_password_is_not_enough_but_a_trusted_provider_is() {
    let mail = Arc::new(Capture::default());
    let (t, app) = world(false, Some(mail)).await;
    let maya = browser(&t, &app, MAYA).await;
    let (view, tag) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    assert_eq!(view["verification_available"], false);
    problem(
        &app,
        req(
            &maya,
            "PATCH",
            SIGNUP,
            Some(&json!({"mode": "approval"})),
            &[("if-match", &tag)],
        ),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;

    // An enabled provider trusted for email is a way to verify.
    let providers = "/api/v1/admin/auth-providers";
    let (created, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            providers,
            Some(&json!({
                "slug": "acme",
                "display_name": "Acme SSO",
                "issuer_url": "http://127.0.0.1:9/realm",
                "client_id": "acme-client",
                "trusted_for_email": true,
            })),
            &[],
        ),
        StatusCode::CREATED,
    )
    .await;
    let id = created["id"].as_str().unwrap();
    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{providers}/{id}:setSecret"),
            Some(&json!({"secret": "client-secret-1"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{providers}/{id}:enable"),
            None,
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    let (view, tag) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    assert_eq!(view["verification_available"], true);
    let (approval, _) = ok(
        &app,
        req(
            &maya,
            "PATCH",
            SIGNUP,
            Some(&json!({"mode": "approval"})),
            &[("if-match", &tag)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(approval["mode"], "approval");
}

#[tokio::test]
async fn domain_and_approval_are_accepted_with_mail_and_password() {
    let (t, app, _) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    assert_eq!(set_mode(&app, &maya, "domain").await["mode"], "domain");
    assert_eq!(set_mode(&app, &maya, "approval").await["mode"], "approval");
}

// ------------------------------------------------------------------------------ the queue

#[tokio::test]
async fn the_list_filters_by_status_pages_and_never_shows_a_token_or_hash() {
    let (t, app, mail) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    let doc = spec(&t);
    set_mode(&app, &maya, "approval").await;

    pending_request(&app, &mail, LENA, 0).await;
    pending_request(&app, &mail, OMAR, 1).await;
    // A third address asks but does not confirm: it stays `unconfirmed`.
    send(
        &app,
        auth_post("/auth/signup/request", &json!({"email": PRIYA})),
        None,
    )
    .await;
    let texts = mail.wait(3).await;
    let secret_token = token_of(&texts[2]);

    let all = list(&app, &maya, "").await;
    doc.check("GET", REQUESTS, 200, "application/json", &all);
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    let pending = list(&app, &maya, "?status=pending").await;
    let mut emails: Vec<&str> = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["email"].as_str().unwrap())
        .collect();
    emails.sort_unstable();
    assert_eq!(emails, [LENA, OMAR]);
    assert!(
        pending["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "pending" && r["source"] == "mail")
    );
    let unconfirmed = list(&app, &maya, "?status=unconfirmed").await;
    assert_eq!(unconfirmed["items"].as_array().unwrap().len(), 1);
    assert_eq!(unconfirmed["items"][0]["email"], PRIYA);
    assert_eq!(
        list(&app, &maya, "?status=denied").await["items"],
        json!([])
    );

    // Paging: newest first, one at a time, no overlap.
    let first = list(&app, &maya, "?limit=2").await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    let cursor = first["next_cursor"].as_str().expect("a next cursor");
    let second = list(&app, &maya, &format!("?limit=2&cursor={cursor}")).await;
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert!(second["next_cursor"].is_null());
    let mut ids: Vec<&str> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second["items"].as_array().unwrap())
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3);

    // Bad parameters are refused.
    for q in [
        "?status=maybe",
        "?limit=0",
        "?limit=nope",
        "?cursor=zzz",
        "?x=1",
    ] {
        let res = send(
            &app,
            req(&maya, "GET", &format!("{REQUESTS}{q}"), None, &[]),
            None,
        )
        .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{q}");
    }

    // Never a token or a hash, in any field or value.
    let dump = all.to_string() + &pending.to_string() + &unconfirmed.to_string();
    assert!(!dump.contains(&secret_token));
    assert!(!dump.contains("wps_"));
    assert!(!dump.contains("hash"));
    assert!(!dump.contains("token"));
}

#[tokio::test]
async fn approve_creates_the_user_as_picked_and_deny_leaves_none() {
    let (t, app, mail) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    let doc = spec(&t);
    set_mode(&app, &maya, "approval").await;
    pending_request(&app, &mail, LENA, 0).await;
    pending_request(&app, &mail, OMAR, 1).await;
    pending_request(&app, &mail, PRIYA, 2).await;
    let page = list(&app, &maya, "?status=pending").await;
    let (lena, omar, priya) = (id_of(&page, LENA), id_of(&page, OMAR), id_of(&page, PRIYA));

    // An unknown role is not a role.
    let res = send(
        &app,
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{lena}:approve"),
            Some(&json!({"role": "owner"})),
            &[],
        ),
        None,
    )
    .await;
    assert!(res.status().is_client_error());

    let (approved, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{lena}:approve"),
            Some(&json!({"role": "guest"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    doc.check(
        "POST",
        "/api/v1/admin/signup-requests/{id}:approve",
        200,
        "application/json",
        &approved,
    );
    assert_eq!(approved["status"], "approved");
    assert_eq!(approved["role"], "guest");
    assert!(approved["user_id"].is_string());
    let role: String = sqlx::query_scalar("SELECT role FROM identity.\"user\" WHERE email = $1")
        .bind(LENA)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(role, "guest");

    // An admin role is allowed with a fresh sign-in (the endpoint's own requirement).
    let (admin, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{omar}:approve"),
            Some(&json!({"role": "admin"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(admin["role"], "admin");

    // Approving again, or approving a decided request, is a conflict.
    problem(
        &app,
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{lena}:approve"),
            Some(&json!({"role": "member"})),
            &[],
        ),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    problem(
        &app,
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{}:approve", uuid::Uuid::now_v7()),
            Some(&json!({"role": "member"})),
            &[],
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;

    // Deny is quiet, leaves no user and shows as denied.
    let res = send(
        &app,
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{priya}:deny"),
            None,
            &[],
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE email = $1")
        .bind(PRIYA)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(users, 0);
    let denied = list(&app, &maya, "?status=denied").await;
    assert_eq!(denied["items"].as_array().unwrap().len(), 1);
    assert_eq!(denied["items"][0]["id"], priya);
    let approved_rows = list(&app, &maya, "?status=approved").await;
    assert_eq!(approved_rows["items"].as_array().unwrap().len(), 2);
    assert!(approved_rows["items"][0]["email"].is_null());
    problem(
        &app,
        req(&maya, "POST", &format!("{REQUESTS}/{lena}:deny"), None, &[]),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
}

#[tokio::test]
async fn a_keyed_retry_approves_once_and_a_keyed_denial_replays_its_empty_answer() {
    let (t, app, mail) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    set_mode(&app, &maya, "approval").await;
    pending_request(&app, &mail, LENA, 0).await;
    pending_request(&app, &mail, OMAR, 1).await;
    let page = list(&app, &maya, "").await;
    let (lena, omar) = (id_of(&page, LENA), id_of(&page, OMAR));
    let path = format!("{REQUESTS}/{lena}:approve");
    let body = json!({"role": "member"});
    ok(
        &app,
        req(
            &maya,
            "POST",
            &path,
            Some(&body),
            &[("idempotency-key", "approve-1")],
        ),
        StatusCode::OK,
    )
    .await;
    // The platform never replays an entity body (ADR-0004): the retry is a conflict that names the
    // completed status, and nothing is approved twice.
    let retry = problem(
        &app,
        req(
            &maya,
            "POST",
            &path,
            Some(&body),
            &[("idempotency-key", "approve-1")],
        ),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(retry["completed_status"], 200);
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE email = $1")
        .bind(LENA)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(users, 1);
    let texts = mail.wait(3).await;
    assert_eq!(texts.len(), 3, "two confirmations and one reset: {texts:?}");

    // An empty answer replays.
    let deny = format!("{REQUESTS}/{omar}:deny");
    for _ in 0..2 {
        let res = send(
            &app,
            req(&maya, "POST", &deny, None, &[("idempotency-key", "deny-1")]),
            None,
        )
        .await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
    }
}

// ------------------------------------------------------------------------------ end to end

#[tokio::test]
async fn an_approval_request_confirmed_by_mail_and_approved_sends_the_reset_mail() {
    let (t, app, mail) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    set_mode(&app, &maya, "approval").await;

    let res = send(
        &app,
        auth_post("/auth/signup/request", &json!({"email": LENA})),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let texts = mail.wait(1).await;
    assert!(
        texts[0].contains("/auth/signup/confirm#token="),
        "{}",
        texts[0]
    );
    assert!(
        !mail.subjects.lock().unwrap()[0].is_empty(),
        "the mail has a subject"
    );
    let token = token_of(&texts[0]);

    // Confirming files the request and creates nobody, whatever password is sent.
    let res = send(
        &app,
        auth_post(
            "/auth/signup/confirm",
            &json!({"token": token, "password": GOOD}),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["status"], "pending");
    let page = list(&app, &maya, "?status=pending").await;
    let id = id_of(&page, LENA);
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE email = $1")
        .bind(LENA)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(users, 0);

    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{REQUESTS}/{id}:approve"),
            Some(&json!({"role": "member"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;

    // The approved person is mailed a link to set a password (OS6a's reset, kind `mail`).
    let texts = mail.wait(2).await;
    assert_eq!(texts.len(), 2);
    assert!(
        texts[1].contains("/auth/password/reset#token="),
        "{}",
        texts[1]
    );
    let reset = token_of(&texts[1]);
    let res = send(
        &app,
        auth_post(
            "/auth/password/reset",
            &json!({"token": reset, "password": GOOD}),
        ),
        None,
    )
    .await;
    assert!(res.status().is_success(), "{}", res.status());
}

#[tokio::test]
async fn without_a_notifier_the_confirmation_route_is_not_found_and_nothing_is_mailed() {
    let (t, app) = world(true, None).await;
    let maya = browser(&t, &app, MAYA).await;
    // Mail is off, but password sign-in is on and no provider is trusted: not available.
    let (view, _) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    assert_eq!(view["verification_available"], false);
    let res = send(
        &app,
        auth_post("/auth/signup/request", &json!({"email": LENA})),
        None,
    )
    .await;
    assert!(res.status().is_client_error());
}

#[tokio::test]
async fn a_repeat_request_is_mailed_again_with_a_working_new_link() {
    let (t, app, mail) = mailed().await;
    let maya = browser(&t, &app, MAYA).await;
    set_mode(&app, &maya, "approval").await;
    for _ in 0..2 {
        let res = send(
            &app,
            auth_post("/auth/signup/request", &json!({"email": LENA})),
            None,
        )
        .await;
        assert_eq!(res.status(), StatusCode::ACCEPTED);
    }
    // Both mails are delivered: the rotated token is a new message, not a reused key.
    let texts = mail.wait(2).await;
    assert_eq!(texts.len(), 2, "the second link was never delivered");
    assert_ne!(token_of(&texts[0]), token_of(&texts[1]));
    // The mails may arrive in either order; exactly the newest link works.
    let mut statuses = Vec::new();
    for text in &texts {
        let res = send(
            &app,
            auth_post("/auth/signup/confirm", &json!({"token": token_of(text)})),
            None,
        )
        .await;
        statuses.push(res.status());
    }
    assert_eq!(
        statuses.iter().filter(|s| **s == StatusCode::OK).count(),
        1,
        "{statuses:?}"
    );
}

#[tokio::test]
async fn enabling_a_provider_changes_what_the_policy_read_revalidates_against() {
    let mail = Arc::new(Capture::default());
    let (t, app) = world(false, Some(mail)).await;
    let maya = browser(&t, &app, MAYA).await;
    let (before, tag) = ok(&app, req(&maya, "GET", SIGNUP, None, &[]), StatusCode::OK).await;
    assert_eq!(before["verification_available"], false);

    let providers = "/api/v1/admin/auth-providers";
    let (created, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            providers,
            Some(&json!({
                "slug": "acme",
                "display_name": "Acme SSO",
                "issuer_url": "http://127.0.0.1:9/realm",
                "client_id": "acme-client",
                "trusted_for_email": true,
            })),
            &[],
        ),
        StatusCode::CREATED,
    )
    .await;
    let id = created["id"].as_str().unwrap();
    for (path, body) in [
        (
            format!("{providers}/{id}:setSecret"),
            Some(json!({"secret": "client-secret-1"})),
        ),
        (format!("{providers}/{id}:enable"), None),
    ] {
        ok(
            &app,
            req(&maya, "POST", &path, body.as_ref(), &[]),
            StatusCode::OK,
        )
        .await;
    }
    // The policy row did not change, but the answer did: the old tag must not give a 304.
    let res = send(
        &app,
        req(&maya, "GET", SIGNUP, None, &[("if-none-match", &tag)]),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["verification_available"], true);
}
