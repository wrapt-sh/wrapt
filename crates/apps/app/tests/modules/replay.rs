//! The general idempotency `ReplayGuard` through the assembled app (plan KR10b R1, D10): a
//! replay of `POST /api/v1/tasks` needs the task to be readable by the caller still. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, TestApp, app_with, authenticate, body_json, http_app, load_fixture_people, send,
    sign_in,
};
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;

struct Browser {
    cookie: String,
    csrf: String,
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
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    let maya = browser(&t, &app, MAYA).await;
    (t, app, tom, maya)
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

async fn create(app: &HttpApp, br: &Browser, key: &str, title: &str) -> Response<Body> {
    let bytes = serde_json::to_vec(&json!({ "title": title })).unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/tasks")
        .header(header::COOKIE, &br.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &br.csrf)
        .header("idempotency-key", key)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap();
    send(app, req, None).await
}

fn replayed(res: &Response<Body>) -> Option<&str> {
    res.headers()
        .get("idempotent-replayed")
        .map(|v| v.to_str().unwrap())
}

/// A conflict that carries the original status and none of the task.
async fn assert_refused(res: Response<Body>, title: &str) {
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let text = {
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    };
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["code"], "conflict", "{text}");
    assert_eq!(body["completed_status"], 201, "{text}");
    assert!(!text.contains(title), "the body leaked the task: {text}");
    assert!(!text.contains("T-1"), "the body leaked the key: {text}");
}

#[tokio::test]
async fn a_visible_task_is_replayed_with_its_stored_body() {
    let (_t, app, tom, _maya) = setup().await;
    let first = create(&app, &tom, "replay-visible", "Replay me").await;
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(replayed(&first), None);
    let first_body = body_json(first).await;

    let again = create(&app, &tom, "replay-visible", "Replay me").await;
    assert_eq!(again.status(), StatusCode::CREATED);
    assert_eq!(replayed(&again), Some("true"));
    assert!(again.headers().contains_key(header::LOCATION));
    assert_eq!(body_json(again).await, first_body);
}

#[tokio::test]
async fn a_task_made_restricted_without_the_caller_is_not_replayed() {
    let (t, app, tom, maya) = setup().await;
    let first = create(&app, &tom, "replay-restricted", "Quiet secret").await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let created = body_json(first).await;

    // The task is restricted to Maya alone: Tom's access fingerprint is unchanged, the
    // task's own ACL narrowed.
    sqlx::query("UPDATE tasks.task SET visibility = 'restricted', acl_principals = $1")
        .bind([MAYA.as_uuid()].to_vec())
        .execute(t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $1 WHERE id = $2",
    )
    .bind([MAYA.as_uuid()].to_vec())
    .bind(
        created["id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    )
    .execute(t.test.admin())
    .await
    .unwrap();

    assert_refused(
        create(&app, &tom, "replay-restricted", "Quiet secret").await,
        "Quiet secret",
    )
    .await;
    // The caller it names is not Tom's session: still its own fingerprint, its own key space.
    let other = create(&app, &maya, "replay-restricted", "Quiet secret").await;
    assert_eq!(
        replayed(&other),
        None,
        "another caller never gets the replay"
    );
}

#[tokio::test]
async fn a_deleted_task_is_not_replayed() {
    let (_t, app, tom, _maya) = setup().await;
    let first = create(&app, &tom, "replay-deleted", "Short lived").await;
    assert_eq!(first.status(), StatusCode::CREATED);
    drop(first);
    let req = Request::builder()
        .method("DELETE")
        .uri("/api/v1/tasks/T-1")
        .header(header::COOKIE, &tom.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &tom.csrf)
        .header(header::IF_MATCH, "\"1\"")
        .body(Body::empty())
        .unwrap();
    let deleted = send(&app, req, None).await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    assert_refused(
        create(&app, &tom, "replay-deleted", "Short lived").await,
        "Short lived",
    )
    .await;
}

#[tokio::test]
async fn another_users_session_with_the_same_key_does_not_get_the_stored_response() {
    let (_t, app, tom, maya) = setup().await;
    let first = create(&app, &tom, "shared-key", "Tom's task").await;
    assert_eq!(first.status(), StatusCode::CREATED);
    drop(first);

    let other = create(&app, &maya, "shared-key", "Maya's task").await;
    assert_eq!(replayed(&other), None);
    let status = other.status();
    let body = body_json(other).await;
    assert!(
        !body.to_string().contains("Tom's task"),
        "the first user's response leaked: {body}"
    );
    assert!(
        status == StatusCode::CREATED || status.is_client_error(),
        "{status} {body}"
    );
}
