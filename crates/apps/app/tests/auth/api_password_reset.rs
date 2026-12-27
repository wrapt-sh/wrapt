//! Password reset through the assembled app (OS6a, ADR-0120 section 3): the mailed link (the app's
//! notifier over the platform mail service), the admin-issued link (admin plus step-up, shown once,
//! never stored), the idempotency bypass, the audit rows and what the stored rows hold. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::query_scalar;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, app_pool, authenticate, body_json, body_text, config, get,
    grant_platform_roles, http_app, load_fixture_people, send, sign_in,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_testkit::TestDb;

const PASSWORD: &str = "plum-orbit-7q-lantern";
const NEW_PASSWORD: &str = "velvet-harbor-58-quartz";
const TOM_EMAIL: &str = "tom@wrapt.example";
const LINK_PATH: &str = "/api/v1/admin/users";

/// A transport that remembers every message's text.
#[derive(Default)]
struct Capture {
    texts: Mutex<Vec<String>>,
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

/// The app with password sign-in `enabled` and mail on (the capture) or off.
async fn world(enabled: bool, mail: Option<Arc<Capture>>) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let flag = if enabled { "true" } else { "false" };
    let mut settings = vec![("WRAPT__IDENTITY__PASSWORD__ENABLED", flag)];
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

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: wrapt_core::id::UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn link_request(b: &Browser, user: &str, key: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method("POST")
        .uri(format!("{LINK_PATH}/{user}/password-reset-link"))
        .header(header::COOKIE, &b.cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &b.csrf);
    if let Some(key) = key {
        req = req.header("idempotency-key", key);
    }
    req.body(Body::empty()).unwrap()
}

fn json_post(uri: &str, body: &Value, key: Option<&str>) -> Request<Body> {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = key {
        req = req.header("idempotency-key", key);
    }
    req.body(Body::from(body.to_string())).unwrap()
}

fn token_of(link: &str) -> String {
    link.split_once("#token=")
        .expect("a fragment token")
        .1
        .to_owned()
}

fn link_in(text: &str) -> String {
    text.split_whitespace()
        .find(|w| w.contains("#token="))
        .expect("a link in the mail")
        .trim_end_matches('.')
        .to_owned()
}

async fn idempotency_rows(t: &TestApp) -> i64 {
    query_scalar("SELECT count(*) FROM api.idempotency")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn resets(t: &TestApp) -> i64 {
    query_scalar("SELECT count(*) FROM identity.password_reset")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

// ------------------------------------------------------------------------------ the admin link

#[tokio::test]
async fn the_admin_link_needs_an_admin_with_a_recent_sign_in_and_never_a_token() {
    let (t, app) = world(true, None).await;
    let tom = browser(&t, &app, TOM).await;
    let maya = browser(&t, &app, MAYA).await;
    let tom_id = TOM.as_uuid().to_string();

    let res = send(&app, link_request(&tom, &tom_id, None), None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "a member");
    assert_eq!(resets(&t).await, 0);

    // A personal access token, however fresh, never passes the step-up.
    let pat = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &support::session_cx(&t, MAYA, Role::Admin, 60),
            wrapt_identity::CreatePat {
                name: "ci".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let req = Request::builder()
        .method("POST")
        .uri(format!("{LINK_PATH}/{tom_id}/password-reset-link"))
        .header(header::AUTHORIZATION, format!("Bearer {}", pat.token))
        .body(Body::empty())
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "a token");

    let res = send(
        &app,
        link_request(&maya, &uuid::Uuid::from_u128(5).to_string(), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "an unknown person");
    let res = send(&app, link_request(&maya, "not-an-id", None), None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Sixteen minutes on, the admin's sign-in is stale.
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    let res = send(&app, link_request(&maya, &tom_id, None), None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(body_text(res).await.contains("step_up_required"));
    assert_eq!(resets(&t).await, 0);
}

#[tokio::test]
async fn the_admin_link_is_shown_once_stored_nowhere_and_works_once() {
    let (t, app) = world(true, None).await;
    let maya = browser(&t, &app, MAYA).await;
    let tom_id = TOM.as_uuid().to_string();
    let res = send(&app, link_request(&maya, &tom_id, Some("link-key-1")), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    let url = body["url"].as_str().unwrap().to_owned();
    let token = token_of(&url);
    assert!(token.starts_with("wpr_"), "{token}");
    assert!(url.contains("/auth/password/reset#token="));
    assert!(body["expires_at"].is_string());
    assert_eq!(body.as_object().unwrap().len(), 2, "{body}");

    // The stored outcome has the status and no body; a keyed retry is a conflict, not a second link.
    let stored: Vec<(i64, Value)> =
        sqlx::query_as("SELECT status, response FROM api.idempotency WHERE key = 'link-key-1'")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].1["omitted"], true, "{}", stored[0].1);
    assert!(!stored[0].1.to_string().contains(&token));
    let retry = send(&app, link_request(&maya, &tom_id, Some("link-key-1")), None).await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert!(!body_text(retry).await.contains(&token));
    assert_eq!(resets(&t).await, 1, "the retry issued nothing");

    // The audit row names the admin and the person, never the token.
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action = 'password.reset_link_issued'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["user_id"], tom_id);
    assert_eq!(rows[0].1["admin_id"], MAYA.as_uuid().to_string());
    assert!(!format!("{rows:?}").contains(&token));
    let actor: String = query_scalar(
        "SELECT actor_user_id::text FROM audit.entry WHERE action = 'password.reset_link_issued'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(actor, MAYA.as_uuid().to_string());

    // The person sets a password with it, once, and signs in.
    let res = send(
        &app,
        json_post(
            "/auth/password/reset",
            &json!({"token": token, "password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = send(
        &app,
        json_post(
            "/auth/password/sign-in",
            &json!({"email": TOM_EMAIL, "password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = send(
        &app,
        json_post(
            "/auth/password/reset",
            &json!({"token": token, "password": PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let used: i64 =
        query_scalar("SELECT count(*) FROM audit.entry WHERE action IN ('password.reset_used')")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(used, 1);
}

// ------------------------------------------------------------------------------ the mailed link

#[tokio::test]
async fn the_mailed_link_is_delivered_and_the_answer_does_not_tell_who_exists() {
    let capture = Arc::new(Capture::default());
    let (t, app) = world(true, Some(capture.clone())).await;
    let known = send(
        &app,
        json_post(
            "/auth/password/reset-request",
            &json!({"email": TOM_EMAIL}),
            None,
        ),
        None,
    )
    .await;
    let known_status = known.status();
    let known_body = body_text(known).await;
    let unknown = send(
        &app,
        json_post(
            "/auth/password/reset-request",
            &json!({"email": "nobody@wrapt.example"}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(known_status, StatusCode::ACCEPTED);
    assert_eq!(unknown.status(), known_status);
    assert_eq!(body_text(unknown).await, known_body);

    let texts = capture.wait(1).await;
    assert_eq!(texts.len(), 1, "only the known address got a mail");
    let link = link_in(&texts[0]);
    let token = token_of(&link);
    let hash: Vec<u8> = query_scalar("SELECT token_hash FROM identity.password_reset")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    use sha2::Digest as _;
    assert_eq!(hash, sha2::Sha256::digest(token.as_bytes()).to_vec());

    let res = send(
        &app,
        json_post(
            "/auth/password/reset",
            &json!({"token": token, "password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let dump: Vec<String> = sqlx::query_scalar(
        "SELECT row_to_json(x)::text FROM audit.entry x WHERE action LIKE 'password.%'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let dump = dump.join("\n");
    assert!(dump.contains("password.reset_requested") && dump.contains("password.reset_used"));
    for secret in [token.as_str(), NEW_PASSWORD, TOM_EMAIL] {
        assert!(!dump.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn with_mail_off_nothing_is_sent_and_the_answer_is_the_same() {
    let (t, app) = world(true, None).await;
    let known = send(
        &app,
        json_post(
            "/auth/password/reset-request",
            &json!({"email": TOM_EMAIL}),
            None,
        ),
        None,
    )
    .await;
    let unknown = send(
        &app,
        json_post(
            "/auth/password/reset-request",
            &json!({"email": "nobody@wrapt.example"}),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(known.status(), StatusCode::ACCEPTED);
    assert_eq!(unknown.status(), StatusCode::ACCEPTED);
    assert_eq!(body_text(known).await, body_text(unknown).await);
    assert_eq!(resets(&t).await, 0);
}

// ------------------------------------------------------------------------------ the flag, the page

#[tokio::test]
async fn with_the_flag_off_every_reset_route_is_not_found() {
    let (t, app) = world(false, None).await;
    let maya = browser(&t, &app, MAYA).await;
    let res = send(
        &app,
        link_request(&maya, &TOM.as_uuid().to_string(), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = send(&app, get("/auth/password/reset"), None).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    for (uri, body) in [
        ("/auth/password/reset-request", json!({"email": TOM_EMAIL})),
        (
            "/auth/password/reset",
            json!({"token": "wpr_x", "password": NEW_PASSWORD}),
        ),
    ] {
        let res = send(&app, json_post(uri, &body, None), None).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn the_page_has_no_token_and_a_reset_post_is_never_stored_for_idempotency() {
    let (t, app) = world(true, None).await;
    let res = send(&app, get("/auth/password/reset"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let page = body_text(res).await;
    assert!(page.contains("location.hash") && !page.contains("wpr_"));

    let maya = browser(&t, &app, MAYA).await;
    let res = send(
        &app,
        link_request(&maya, &TOM.as_uuid().to_string(), None),
        None,
    )
    .await;
    let token = token_of(body_json(res).await["url"].as_str().unwrap());
    let before = idempotency_rows(&t).await;
    // Password-bearing posts with an `Idempotency-Key` store nothing.
    let res = send(
        &app,
        json_post(
            "/auth/password/reset-request",
            &json!({"email": TOM_EMAIL}),
            Some("reset-key-1"),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let res = send(
        &app,
        json_post(
            "/auth/password/reset",
            &json!({"token": token, "password": NEW_PASSWORD}),
            Some("reset-key-2"),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(idempotency_rows(&t).await, before);
    let keyed: i64 = query_scalar(
        "SELECT count(*) FROM api.idempotency WHERE key IN ('reset-key-1', 'reset-key-2')",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(keyed, 0);
}

// ------------------------------------------------------------------------------ what is stored

#[tokio::test]
async fn no_audit_event_or_idempotency_row_holds_a_password_a_token_or_the_address() {
    let capture = Arc::new(Capture::default());
    let (t, app) = world(true, Some(capture.clone())).await;
    let maya = browser(&t, &app, MAYA).await;
    let res = send(
        &app,
        link_request(&maya, &TOM.as_uuid().to_string(), Some("link-key-9")),
        None,
    )
    .await;
    let admin_token = token_of(body_json(res).await["url"].as_str().unwrap());
    send(
        &app,
        json_post(
            "/auth/password/reset-request",
            &json!({"email": TOM_EMAIL}),
            None,
        ),
        None,
    )
    .await;
    let mailed = token_of(&link_in(&capture.wait(1).await[0]));
    send(
        &app,
        json_post(
            "/auth/password/reset",
            &json!({"token": mailed, "password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;
    send(
        &app,
        json_post(
            "/auth/password/sign-in",
            &json!({"email": TOM_EMAIL, "password": "wrong-guess-1234"}), // gitleaks:allow
            None,
        ),
        None,
    )
    .await;
    send(
        &app,
        json_post(
            "/auth/password/sign-in",
            &json!({"email": TOM_EMAIL, "password": NEW_PASSWORD}),
            None,
        ),
        None,
    )
    .await;

    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_schema::text, table_name::text FROM information_schema.tables \
         WHERE table_schema IN ('api', 'events', 'audit') AND table_type = 'BASE TABLE'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let mut scanned = 0;
    for (schema, table) in tables {
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT row_to_json(x)::text FROM {schema}.\"{table}\" x"
        )))
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        for row in rows {
            scanned += 1;
            for secret in [
                admin_token.as_str(),
                mailed.as_str(),
                NEW_PASSWORD,
                "wrong-guess-1234",
                "$argon2",
                TOM_EMAIL,
            ] {
                assert!(
                    !row.contains(secret),
                    "{schema}.{table} holds a secret: {row}"
                );
            }
        }
    }
    assert!(scanned > 4);
    // The identity rows hold the hash of the token, not the token.
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT row_to_json(x)::text FROM identity.password_reset x")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    for row in rows {
        assert!(!row.contains(&admin_token) && !row.contains(&mailed));
    }
}
