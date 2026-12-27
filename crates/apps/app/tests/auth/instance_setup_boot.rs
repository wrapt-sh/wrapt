//! OS6c B4: instance setup through the assembled app. A fresh database boots into setup and the
//! link creates the first admin; an existing database is never in setup; a seeded one is complete;
//! nothing a setup leaves in the audit or event tables holds the token, the link or the address.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::{query, query_scalar};
use support::{
    APP_ORIGIN, MAYA, TestApp, app_with, body_json, body_text, build_on, config, get, get_with,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_app::cli::{run_setup_token, setup_notice};
use wrapt_http::HttpApp;
use wrapt_identity::SetupState;
use wrapt_testkit::TestDb;

const PASSWORD: &str = "plum-orbit-7q-lantern";
const EMAIL: &str = "ada@wrapt.example";
const MIGRATION: &str =
    include_str!("../../../../platform/identity/migrations/20261123120100_instance_setup.sql");

fn post(uri: &str, body: &Value, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        b = b.header(header::COOKIE, cookie);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn token_of(notice: &str) -> String {
    let rest = notice.split_once("#token=").expect("a link").1;
    rest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .next()
        .unwrap()
        .to_owned()
}

fn admin_body() -> Value {
    json!({"email": EMAIL, "display_name": "Ada Quill", "password": PASSWORD})
}

fn cookie_pair(res: &axum::http::Response<Body>, name: &str) -> String {
    res.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|c| c.starts_with(&format!("{name}=")))
        .unwrap_or_else(|| panic!("no {name} cookie"))
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// Exchanges `token`; the setup cookie pair on success, else the status.
async fn exchange(app: &HttpApp, token: &str, ip: &str) -> Result<String, StatusCode> {
    let res = send(
        app,
        post("/auth/setup/exchange", &json!({"token": token}), None),
        Some(ip),
    )
    .await;
    if res.status() == StatusCode::NO_CONTENT {
        Ok(cookie_pair(&res, "wrapt_setup"))
    } else {
        Err(res.status())
    }
}

async fn state(t: &TestApp) -> SetupState {
    t.app.platform.identity.instance().state().await.unwrap()
}

// ---------------------------------------------------------------------------------------- (a)

#[tokio::test]
async fn a_fresh_database_boots_into_setup_and_the_link_creates_the_first_admin() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    assert_eq!(state(&t).await, SetupState::Pending);
    let page = send(&app, get("/setup"), Some("203.0.113.1")).await;
    assert_eq!(page.status(), StatusCode::OK);

    let notice = setup_notice(&t.app)
        .await
        .unwrap()
        .expect("a link at start");
    let token = token_of(&notice);
    let cookie = exchange(&app, &token, "203.0.113.2").await.unwrap();
    let res = send(
        &app,
        post("/auth/setup/admin", &admin_body(), Some(&cookie)),
        Some("203.0.113.2"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let session = cookie_pair(&res, "wrapt_session");
    assert_eq!(body_json(res).await, json!({"redirect": "/"}));

    // The session opens the API as the new admin.
    let me = send(&app, get_with("/api/v1/me", &session), Some("203.0.113.2")).await;
    assert_eq!(me.status(), StatusCode::OK);
    let me = body_json(me).await;
    assert_eq!(me["user"]["email"], EMAIL, "{me}");
    assert_eq!(me["role"], "admin", "{me}");

    // The token is single use: the same setup cookie creates nothing more.
    let again = send(
        &app,
        post(
            "/auth/setup/admin",
            &json!({"email": "grace@wrapt.example", "password": PASSWORD}),
            Some(&cookie),
        ),
        Some("203.0.113.2"),
    )
    .await;
    assert!(again.status().is_client_error(), "{}", again.status());
    let admins: i64 = query_scalar(
        "SELECT count(*) FROM identity.\"user\" WHERE role = 'admin' AND NOT is_system",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(admins, 1);
    assert_eq!(
        exchange(&app, &token, "203.0.113.3").await,
        Err(StatusCode::BAD_REQUEST)
    );
}

#[tokio::test]
async fn a_token_is_refused_after_24_hours_and_a_new_one_works() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let token = token_of(&setup_notice(&t.app).await.unwrap().unwrap());
    t.clock.advance(jiff::SignedDuration::from_hours(25));
    assert_eq!(
        exchange(&app, &token, "203.0.113.4").await,
        Err(StatusCode::BAD_REQUEST)
    );
    // The expired token no longer counts as live: the next start makes a new one.
    let fresh = token_of(&setup_notice(&t.app).await.unwrap().expect("a new link"));
    assert_ne!(fresh, token);
    let cookie = exchange(&app, &fresh, "203.0.113.5").await.unwrap();
    let res = send(
        &app,
        post("/auth/setup/admin", &admin_body(), Some(&cookie)),
        Some("203.0.113.5"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
}

// ---------------------------------------------------------------------------------------- (b)

/// A database that had an active admin before the migration ran: the admin row exists and the
/// migration's backfill statement is (re-)applied, then the app starts.
async fn existing_instance() -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, onboarded_at, created_at, updated_at) \
         VALUES ($1, 'maya@wrapt.example', '@maya', 'Maya Lind', 'admin', 'active', now(), now(), now())",
    )
    .bind(MAYA.as_uuid())
    .execute(test.admin())
    .await
    .unwrap();
    query("DELETE FROM identity.instance")
        .execute(test.admin())
        .await
        .unwrap();
    let at = MIGRATION.find("-- backfill").expect("the backfill marker");
    sqlx::raw_sql(&MIGRATION[at..])
        .execute(test.admin())
        .await
        .unwrap();
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let app = http_app(&t);
    (t, app)
}

#[tokio::test]
async fn an_existing_database_is_never_in_setup() {
    let (t, app) = existing_instance().await;
    assert_eq!(state(&t).await, SetupState::Complete);

    for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
        for uri in ["/setup", "/auth/setup/exchange", "/auth/setup/admin"] {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::ORIGIN, APP_ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"token": "wsetup_x"}).to_string()))
                .unwrap();
            let res = send(&app, req, Some("203.0.113.6")).await;
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{method} {uri}");
        }
    }
    let error = run_setup_token(&t.app, false).await.unwrap_err();
    assert!(error.contains("setup is complete"), "{error}");
    assert_eq!(setup_notice(&t.app).await.unwrap(), None);

    // Normal sign-in still works.
    let cookie = support::sign_in(&app, MAYA).await;
    let me = send(&app, get_with("/api/v1/me", &cookie), None).await;
    assert_eq!(me.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_missing_instance_row_reads_as_completed() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    query("DELETE FROM identity.instance")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state(&t).await, SetupState::Complete);
    let res = send(&app, get("/setup"), Some("203.0.113.7")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(run_setup_token(&t.app, false).await.is_err());
    assert_eq!(setup_notice(&t.app).await.unwrap(), None);
}

// ---------------------------------------------------------------------------------------- (c)

#[tokio::test]
async fn a_pending_instance_seeded_with_maya_is_complete() {
    let t = app_with(vec![]).await;
    assert_eq!(state(&t).await, SetupState::Pending);
    load_fixture_people(&t).await;
    assert_eq!(state(&t).await, SetupState::Complete);
    let app = http_app(&t);
    let res = send(&app, get("/setup"), Some("203.0.113.8")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(!body_text(res).await.contains("wsetup_"));
}

// ------------------------------------------------------------------------------------ audit scan

#[tokio::test]
async fn no_audit_event_or_idempotency_row_holds_the_token_the_link_or_the_address() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let notice = setup_notice(&t.app).await.unwrap().unwrap();
    let token = token_of(&notice);
    let link = notice
        .split_whitespace()
        .find(|w| w.contains("#token="))
        .unwrap()
        .to_owned();
    let cookie = exchange(&app, &token, "203.0.113.9").await.unwrap();
    let setup_secret = cookie.split_once('=').unwrap().1.to_owned();
    let res = send(
        &app,
        post("/auth/setup/admin", &admin_body(), Some(&cookie)),
        Some("203.0.113.9"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);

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
                token.as_str(),
                link.as_str(),
                setup_secret.as_str(),
                PASSWORD,
                EMAIL,
            ] {
                assert!(
                    !row.contains(secret),
                    "{schema}.{table} holds a secret: {row}"
                );
            }
        }
    }
    assert!(scanned > 0, "the scan saw rows");
    // The setup did leave its own audit rows (so the scan above is not vacuous).
    let setup_rows: i64 =
        query_scalar("SELECT count(*) FROM audit.entry WHERE action LIKE 'setup_token.%' OR action LIKE 'instance.%'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(setup_rows >= 1, "{setup_rows}");
}
