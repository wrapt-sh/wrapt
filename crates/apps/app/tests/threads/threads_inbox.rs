//! The Threads Inbox items in the composed app (plan AG6a D18, G9): the events the lifecycle jobs
//! and the handover emit reach the right person's Inbox through the shell's registry, and the
//! events named in `resolve_on` close them. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, TestApp, app_with, authenticate, http_app, load_fixture_people, send, sign_in,
};
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

async fn call(
    app: &HttpApp,
    br: &Browser,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &br.cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &br.csrf)
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string());
    }
    let req = match body {
        Some(json) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = send(app, req, None).await;
    let status = res.status();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

async fn setup() -> (TestApp, HttpApp, Browser, Browser) {
    let t = app_with(vec![]).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    load_fixture_people(&t).await;
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.enabled', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
    // The control plane's announce (OS4b): threads need an enabled runner profile.
    sqlx::query("WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING")
        .execute(t.test.admin())
        .await
        .unwrap();
    // A Claude account: a thread for a person with none is refused (OS5b-1).
    support::claude_account(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    (t, app, maya, tom)
}

async fn drain_events(t: &TestApp) {
    let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.blocked.is_empty(), "{report:?}");
}

async fn run_job(t: &TestApp, kind: &str) {
    let mut tx = wrapt_db::Tx::begin(
        t.test.db(),
        wrapt_threads::SCHEMA,
        &wrapt_core::Ctx::system("test", t.clock.clone()),
    )
    .await
    .unwrap();
    t.app
        .jobs
        .enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
    assert!(report.completed >= 1, "{kind}: {report:?}");
}

/// `(recipient handle is not needed) type, state, resolved_reason, title` of the items of `user`.
async fn items(t: &TestApp, user: UserId, type_id: &str) -> Vec<(String, Option<String>, String)> {
    sqlx::query_as(
        "SELECT state, resolved_reason, title FROM shell.inbox_item
         WHERE recipient_id = $1 AND type_id = $2 ORDER BY created_at",
    )
    .bind(user.as_uuid())
    .bind(type_id)
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_thread_waiting_for_a_reply_reaches_its_owner_and_a_status_change_closes_it() {
    let (t, app, maya, _tom) = setup().await;
    let (status, created) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/threads",
        Some(&json!({"goal": "Summarise the week"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let key = created["key"].as_str().unwrap().to_owned();
    drain_events(&t).await;

    // The agent finished a turn six minutes ago and nobody typed since.
    sqlx::query(
        "UPDATE threads.thread SET status = 'idle', waiting_reason = 'reply', idle_since = $1",
    )
    .bind(wrapt_core::time::Clock::now(t.clock.as_ref()))
    .execute(t.test.admin())
    .await
    .unwrap();
    t.clock.advance(jiff::SignedDuration::from_mins(6));
    run_job(&t, "threads.waiting").await;
    drain_events(&t).await;

    let mine = items(&t, MAYA, "threads.waiting_for_reply").await;
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_eq!(mine[0].0, "open");
    assert_eq!(
        mine[0].2,
        format!("{key} \"Summarise the week\" is waiting for your reply")
    );
    assert!(items(&t, TOM, "threads.waiting_for_reply").await.is_empty());

    // A status change (the owner suspends it) closes the item.
    let (status, body) = call(
        &app,
        &maya,
        "POST",
        &format!("/api/v1/threads/{key}:suspend"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drain_events(&t).await;
    let mine = items(&t, MAYA, "threads.waiting_for_reply").await;
    assert_eq!(mine[0].0, "resolved", "{mine:?}");
    assert_eq!(mine[0].1.as_deref(), Some("threads.thread.status_changed"));
}

#[tokio::test]
async fn a_handover_request_reaches_the_new_owner_and_declining_closes_it() {
    let (t, app, maya, tom) = setup().await;
    let (status, created) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/threads",
        Some(&json!({"goal": "Summarise the week"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let key = created["key"].as_str().unwrap().to_owned();
    let (status, body) = call(
        &app,
        &maya,
        "POST",
        &format!("/api/v1/threads/{key}:handover"),
        Some(&json!({"to": TOM.to_string()})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drain_events(&t).await;
    let theirs = items(&t, TOM, "threads.handover_requested").await;
    assert_eq!(theirs.len(), 1, "{theirs:?}");
    assert_eq!(theirs[0].0, "open");
    assert!(
        items(&t, MAYA, "threads.handover_requested")
            .await
            .is_empty()
    );

    let (status, body) = call(
        &app,
        &tom,
        "POST",
        &format!("/api/v1/threads/{key}:handoverDecline"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drain_events(&t).await;
    let theirs = items(&t, TOM, "threads.handover_requested").await;
    assert_eq!(theirs[0].0, "resolved", "{theirs:?}");
    assert_eq!(
        theirs[0].1.as_deref(),
        Some("threads.thread.handover_declined")
    );
}
