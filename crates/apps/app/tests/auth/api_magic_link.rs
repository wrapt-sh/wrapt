//! Magic-link sign-in through the assembled app (OS6i): the admin enables the registry entry, the
//! mailed link (the app's notifier over the platform mail service, a capturing transport, never
//! real mail), the browser binding, the options, the audit rows and what the stored rows hold.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::{
    APP_ORIGIN, MAYA, TestApp, app_pool, authenticate, body_json, config, get, get_with,
    grant_platform_roles, http_app, load_fixture_people, send, session_cookie, sign_in,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_http::HttpApp;
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_testkit::TestDb;

const TOM_EMAIL: &str = "tom@wrapt.example";
const PROVIDERS: &str = "/api/v1/admin/auth-providers";

/// A transport that remembers every message's text.
#[derive(Default)]
struct Capture {
    texts: Mutex<Vec<String>>,
}

impl Transport for Capture {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        self.texts.lock().unwrap().push(email.text.clone());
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

/// The app with mail on (the capture) or off.
async fn world(mail: Option<Arc<Capture>>) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut settings = vec![];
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

struct Admin {
    cookie: String,
    csrf: String,
}

async fn admin(t: &TestApp, app: &HttpApp) -> Admin {
    let cookie = sign_in(app, MAYA).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Admin { cookie, csrf }
}

fn admin_req(a: &Admin, method: &str, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &a.cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &a.csrf)
        .body(Body::empty())
        .unwrap()
}

/// The registry id of the managed magic-link entry (listed even while it is off).
async fn entry_id(app: &HttpApp, a: &Admin) -> String {
    let res = send(app, admin_req(a, "GET", PROVIDERS), None).await;
    let status = res.status();
    let list = body_json(res).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let entry = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == "magic_link")
        .unwrap_or_else(|| panic!("no magic_link entry in {list}"))
        .clone();
    assert_eq!(entry["kind"], "magic_link");
    assert_eq!(entry["enabled"], false);
    entry["id"].as_str().unwrap().to_owned()
}

async fn set_enabled(app: &HttpApp, a: &Admin, id: &str, action: &str) -> Response<Body> {
    send(
        app,
        admin_req(a, "POST", &format!("{PROVIDERS}/{id}:{action}")),
        None,
    )
    .await
}

/// Turns password sign-in on, so turning the email link off leaves a way in (OS6g-2 guard).
async fn keep_a_way_in(app: &HttpApp, a: &Admin) {
    let list = body_json(send(app, admin_req(a, "GET", PROVIDERS), None).await).await;
    let id = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "password")
        .unwrap_or_else(|| panic!("no password entry in {list}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let res = set_enabled(app, a, &id, "enable").await;
    assert_eq!(res.status(), StatusCode::OK);
}

fn post(uri: &str, body: &Value, cookie: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        req = req.header(header::COOKIE, cookie);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

/// The `name=value` pair of the binding cookie a request response sets.
fn binding_cookie(res: &Response<Body>) -> String {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .find(|c| c.starts_with("wrapt_magic=") || c.starts_with("__Host-wrapt_magic="))
        .expect("the binding cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn link_in(text: &str) -> String {
    text.split_whitespace()
        .find(|w| w.contains("#token="))
        .expect("a link in the mail")
        .trim_end_matches('.')
        .to_owned()
}

fn token_of(link: &str) -> String {
    link.split_once("#token=").unwrap().1.to_owned()
}

async fn request_link(app: &HttpApp, cookie: Option<&str>) -> Response<Body> {
    send(
        app,
        post(
            "/auth/magic-link/request",
            &json!({"email": TOM_EMAIL}),
            cookie,
        ),
        None,
    )
    .await
}

async fn confirm(app: &HttpApp, token: &str, cookie: Option<&str>) -> Response<Body> {
    send(
        app,
        post("/auth/magic-link/confirm", &json!({"token": token}), cookie),
        None,
    )
    .await
}

#[tokio::test]
async fn the_full_flow_signs_in_in_the_same_browser_and_refuses_another() {
    let capture = Arc::new(Capture::default());
    let (t, app) = world(Some(capture.clone())).await;
    let a = admin(&t, &app).await;

    // Off by default: the options say so and the routes are not there.
    let options = body_json(send(&app, get("/auth/options"), None).await).await;
    assert_eq!(options["magic_link"], false);
    assert_eq!(
        request_link(&app, None).await.status(),
        StatusCode::NOT_FOUND
    );

    let id = entry_id(&app, &a).await;
    let res = set_enabled(&app, &a, &id, "enable").await;
    assert_eq!(res.status(), StatusCode::OK);
    let options = body_json(send(&app, get("/auth/options"), None).await).await;
    assert_eq!(options["magic_link"], true);

    let res = request_link(&app, None).await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let jar = binding_cookie(&res);
    assert_eq!(body_json(res).await, json!({"status": "accepted"}));
    let mails = capture.wait(1).await;
    assert!(mails[0].contains("browser where you asked"), "{}", mails[0]);
    let token = token_of(&link_in(&mails[0]));
    assert!(token.starts_with("wpm_"));

    // Another browser (no cookie, or a different one): wrong_browser, the link stays live.
    let res = confirm(&app, &token, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(res).await["error"], "wrong_browser");
    let other = "wrapt_magic=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let res = confirm(&app, &token, Some(other)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // The right jar signs in, and the session works.
    let res = confirm(&app, &token, Some(&jar)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let session = session_cookie(&res);
    let me = send(&app, get_with("/api/v1/me", &session), None).await;
    assert_eq!(me.status(), StatusCode::OK);
    let sessions =
        body_json(send(&app, get_with("/api/v1/me/sessions", &session), None).await).await;
    assert!(
        sessions.to_string().contains("magic_link"),
        "the session lists its method: {sessions}"
    );

    // A used link is the uniform failure.
    let res = confirm(&app, &token, Some(&jar)).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Disabling revokes the session and the routes are gone again.
    keep_a_way_in(&app, &a).await;
    let res = set_enabled(&app, &a, &id, "disable").await;
    assert_eq!(res.status(), StatusCode::OK);
    let me = send(&app, get_with("/api/v1/me", &session), None).await;
    assert_eq!(me.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        request_link(&app, None).await.status(),
        StatusCode::NOT_FOUND
    );
    let n: i64 =
        query_scalar("SELECT count(*) FROM identity.auth_provider WHERE kind = 'magic_link'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 0, "disabling deletes the row");
}

#[tokio::test]
async fn enabling_with_mail_off_is_409_mail_unavailable() {
    let (t, app) = world(None).await;
    let a = admin(&t, &app).await;
    let id = entry_id(&app, &a).await;
    let res = set_enabled(&app, &a, &id, "enable").await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let body = body_json(res).await;
    assert_eq!(body["reason"], "mail_unavailable", "{body}");
    let options = body_json(send(&app, get("/auth/options"), None).await).await;
    assert_eq!(options["magic_link"], false);
}

#[tokio::test]
async fn creating_the_managed_kind_through_the_api_is_refused() {
    let (t, app) = world(Some(Arc::new(Capture::default()))).await;
    let a = admin(&t, &app).await;
    let mut req = admin_req(&a, "POST", PROVIDERS);
    let body = json!({"slug": "other", "display_name": "Other", "kind": "magic_link"});
    *req.body_mut() = Body::from(body.to_string());
    req.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    let res = send(&app, req, None).await;
    assert!(res.status().is_client_error(), "{}", res.status());
}

#[tokio::test]
async fn audit_rows_and_stored_rows_hold_no_address_token_or_cookie() {
    let capture = Arc::new(Capture::default());
    let (t, app) = world(Some(capture.clone())).await;
    let a = admin(&t, &app).await;
    let id = entry_id(&app, &a).await;
    set_enabled(&app, &a, &id, "enable").await;

    let res = request_link(&app, None).await;
    let jar = binding_cookie(&res);
    let token = token_of(&link_in(&capture.wait(1).await[0]));
    confirm(
        &app,
        &token,
        Some("wrapt_magic=BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
    )
    .await;
    confirm(&app, &token, Some(&jar)).await;

    let actions: Vec<String> = query_scalar(
        "SELECT action FROM audit.entry WHERE action IN \
         ('magic_link.requested', 'auth.signed_in', 'auth.sign_in_failed') ORDER BY action",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(
        actions.iter().any(|a| a == "magic_link.requested"),
        "{actions:?}"
    );

    let cookie_value = jar.split_once('=').unwrap().1;
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_schema::text, table_name::text FROM information_schema.tables \
         WHERE table_schema IN ('api', 'events', 'audit', 'identity') AND table_type = 'BASE TABLE'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let mut scanned = 0;
    for (schema, table) in tables {
        // The user row holds the address by design.
        if schema == "identity"
            && matches!(table.as_str(), "user" | "user_identity" | "signup_request")
        {
            continue;
        }
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT row_to_json(x)::text FROM {schema}.\"{table}\" x"
        )))
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        for row in rows {
            scanned += 1;
            for secret in [TOM_EMAIL, token.as_str(), cookie_value] {
                assert!(
                    !row.contains(secret),
                    "{schema}.{table} holds a secret: {row}"
                );
            }
        }
    }
    assert!(scanned > 4);
}
