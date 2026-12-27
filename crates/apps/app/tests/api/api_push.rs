//! Web Push over HTTP (OS3f T5, ADR-0116): registering and removing a browser subscription, the
//! public VAPID key, the title setting, and that no response carries an endpoint or a key. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde_json::{Value, json};
use support::{
    MAYA, TOM, TestApp, app_with, authenticate, http_app, load_fixture_people, send, sign_in,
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
    // The shell's email consumer enqueues `shell.deliver` for a mention, which needs the queue
    // rows the startup reconcile writes.
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    (t, app, maya, tom)
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn request(
    method: &str,
    path: &str,
    br: &Browser,
    content_type: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &br.cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &br.csrf);
    }
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, content_type)
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn call(
    app: &HttpApp,
    br: &Browser,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let ct = if method == "PATCH" {
        "application/merge-patch+json"
    } else {
        "application/json"
    };
    let res = send(app, request(method, path, br, ct, &[], body), None).await;
    let status = res.status();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, json)
}

const ENDPOINT: &str = "https://push.example/send/abc";

fn bytes(len: usize, fill: u8) -> String {
    B64.encode(vec![fill; len])
}

async fn vapid(app: &HttpApp, br: &Browser) -> String {
    let (status, cfg) = call(app, br, "GET", "/api/v1/me/push-config", None).await;
    assert_eq!(status, StatusCode::OK, "{cfg}");
    cfg["vapid_public_key"].as_str().unwrap().to_owned()
}

fn body(endpoint: &str, key: &str) -> Value {
    json!({
        "endpoint": endpoint,
        "p256dh": bytes(65, 4),
        "auth": bytes(16, 9),
        "user_agent": "Firefox on Linux",
        "vapid_public_key": key,
    })
}

async fn rows(t: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM shell.push_subscription")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn push_config_has_the_public_key_only_and_the_defaults() {
    let (_t, app, maya, _tom) = setup().await;
    let (status, cfg) = call(&app, &maya, "GET", "/api/v1/me/push-config", None).await;
    assert_eq!(status, StatusCode::OK, "{cfg}");
    assert_eq!(cfg["enabled"], false);
    assert_eq!(cfg["title"], "generic");
    let key = B64
        .decode(cfg["vapid_public_key"].as_str().unwrap())
        .unwrap();
    assert_eq!(key.len(), 65);
    let mut members: Vec<&String> = cfg.as_object().unwrap().keys().collect();
    members.sort();
    assert_eq!(members, ["enabled", "title", "vapid_public_key"]);
    // The key is created once: the same one for everybody, on every call.
    assert_eq!(vapid(&app, &maya).await, cfg["vapid_public_key"]);
}

#[tokio::test]
async fn subscribing_creates_then_updates_and_turns_push_on() {
    let (t, app, maya, _tom) = setup().await;
    let key = vapid(&app, &maya).await;
    let (status, first) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/me/push-subscriptions",
        Some(&body(ENDPOINT, &key)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let (status, again) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/me/push-subscriptions",
        Some(&body(ENDPOINT, &key)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(first["id"], again["id"]);
    assert_eq!(rows(&t).await, 1);
    let text = format!("{first}{again}");
    assert!(!text.contains("push.example") && !text.contains(&bytes(16, 9)));
    let (_, cfg) = call(&app, &maya, "GET", "/api/v1/me/push-config", None).await;
    assert_eq!(cfg["enabled"], true);
    assert!(!cfg.to_string().contains("push.example"));
}

#[tokio::test]
async fn remove_takes_only_the_callers_row_and_always_answers_204() {
    let (t, app, maya, tom) = setup().await;
    let key = vapid(&app, &maya).await;
    for br in [&maya, &tom] {
        let (status, v) = call(
            &app,
            br,
            "POST",
            "/api/v1/me/push-subscriptions",
            Some(&body(ENDPOINT, &key)),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
    }
    assert_eq!(rows(&t).await, 2);
    let rm = json!({"endpoint": ENDPOINT});
    let path = "/api/v1/me/push-subscriptions:remove";
    let (status, _) = call(&app, &maya, "POST", path, Some(&rm)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(rows(&t).await, 1, "Tom's row survives");
    // Again, and for an endpoint nobody has: still 204, nothing changes.
    let (status, _) = call(&app, &maya, "POST", path, Some(&rm)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &app,
        &maya,
        "POST",
        path,
        Some(&json!({"endpoint": "https://push.example/none"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(rows(&t).await, 1);
    // Removing the last device clears nothing else: Tom is still opted in.
    let (status, _) = call(&app, &tom, "POST", path, Some(&rm)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, cfg) = call(&app, &tom, "GET", "/api/v1/me/push-config", None).await;
    assert_eq!(cfg["enabled"], true);
}

#[tokio::test]
async fn registration_refuses_bad_endpoints_and_keys() {
    let (t, app, maya, _tom) = setup().await;
    let key = vapid(&app, &maya).await;
    let path = "/api/v1/me/push-subscriptions";
    let mut cases: Vec<(&str, Value)> = vec![];
    cases.push(("http", body("http://push.example/x", &key)));
    cases.push(("loopback ip", body("https://127.0.0.1/x", &key)));
    cases.push(("localhost port", body("https://push.example:8443/x", &key)));
    let mut short = body(ENDPOINT, &key);
    short["p256dh"] = json!(bytes(64, 4));
    cases.push(("p256dh length", short));
    let mut short = body(ENDPOINT, &key);
    short["auth"] = json!(bytes(15, 9));
    cases.push(("auth length", short));
    let mut bad = body(ENDPOINT, &key);
    bad["auth"] = json!("not base64!");
    cases.push(("auth not base64url", bad));
    let mut bad = body(ENDPOINT, &key);
    bad["vapid_public_key"] = json!(bytes(64, 1));
    cases.push(("vapid length", bad));
    for (name, case) in cases {
        let (status, problem) = call(&app, &maya, "POST", path, Some(&case)).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{name}: {problem}"
        );
        assert_eq!(problem["code"], "validation_failed", "{name}");
    }
    assert_eq!(rows(&t).await, 0);
}

#[tokio::test]
async fn a_registration_with_a_rotated_key_is_a_409_and_leaves_no_row() {
    let (t, app, maya, _tom) = setup().await;
    let old = vapid(&app, &maya).await;
    // Rotate as the service does: retire the active key, make a new one active.
    let pool = t.test.admin();
    sqlx::query("UPDATE shell.push_vapid_key SET retired_at = now() WHERE retired_at IS NULL")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO shell.push_vapid_key (id, public_key, private_key, created_at) \
         VALUES (gen_random_uuid(), $1, $2, now())",
    )
    .bind(vec![7u8; 65])
    .bind(vec![8u8; 32])
    .execute(pool)
    .await
    .unwrap();
    let (status, problem) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/me/push-subscriptions",
        Some(&body(ENDPOINT, &old)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["code"], "push.key_changed");
    assert_eq!(rows(&t).await, 0);
    let (_, cfg) = call(&app, &maya, "GET", "/api/v1/me/push-config", None).await;
    assert_eq!(cfg["vapid_public_key"], bytes(65, 7));
    assert_eq!(
        cfg["enabled"], false,
        "a refused registration turns nothing on"
    );
}

#[tokio::test]
async fn the_title_setting_is_patched_and_validated() {
    let (_t, app, maya, tom) = setup().await;
    let path = "/api/v1/me/push-config";
    let (status, cfg) = call(&app, &maya, "PATCH", path, Some(&json!({"title": "item"}))).await;
    assert_eq!(status, StatusCode::OK, "{cfg}");
    assert_eq!(cfg["title"], "item");
    let (_, cfg) = call(&app, &maya, "GET", path, None).await;
    assert_eq!(cfg["title"], "item");
    let (_, other) = call(&app, &tom, "GET", path, None).await;
    assert_eq!(other["title"], "generic");
    let (status, problem) = call(&app, &maya, "PATCH", path, Some(&json!({"title": "loud"}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    // An empty patch changes nothing; push stays off.
    let (status, cfg) = call(&app, &maya, "PATCH", path, Some(&json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{cfg}");
    assert_eq!(
        (cfg["title"].as_str(), cfg["enabled"].as_bool()),
        (Some("item"), Some(false))
    );
}

#[tokio::test]
async fn push_endpoints_need_a_session() {
    let (_t, app, _maya, _tom) = setup().await;
    for (method, path) in [
        ("GET", "/api/v1/me/push-config"),
        ("PATCH", "/api/v1/me/push-config"),
        ("POST", "/api/v1/me/push-subscriptions"),
        ("POST", "/api/v1/me/push-subscriptions:remove"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let res = send(&app, req, None).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method} {path}");
    }
}

/// Delivery builds a full session principal, so a token (whatever its scopes) must not enrol or
/// read push state: all four endpoints need a browser session.
#[tokio::test]
async fn a_personal_access_token_is_refused_on_every_push_endpoint() {
    let (t, app, maya, _tom) = setup().await;
    let key = vapid(&app, &maya).await;
    let created = call(
        &app,
        &maya,
        "POST",
        "/api/v1/me/tokens",
        Some(&json!({"name": "push", "scopes": ["harness:write"]})),
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.1);
    let token = created.1["token"].as_str().unwrap().to_owned();
    let sub = body(ENDPOINT, &key);
    let rm = json!({"endpoint": ENDPOINT});
    let patch = json!({"title": "item"});
    for (method, path, payload, ct) in [
        ("GET", "/api/v1/me/push-config", None, "application/json"),
        (
            "PATCH",
            "/api/v1/me/push-config",
            Some(&patch),
            "application/merge-patch+json",
        ),
        (
            "POST",
            "/api/v1/me/push-subscriptions",
            Some(&sub),
            "application/json",
        ),
        (
            "POST",
            "/api/v1/me/push-subscriptions:remove",
            Some(&rm),
            "application/json",
        ),
    ] {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let req = if let Some(json) = payload {
            let bytes = serde_json::to_vec(json).unwrap();
            b = b
                .header(header::CONTENT_TYPE, ct)
                .header(header::CONTENT_LENGTH, bytes.len());
            b.body(Body::from(bytes)).unwrap()
        } else {
            b.body(Body::empty()).unwrap()
        };
        let res = send(&app, req, None).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method} {path}");
    }
    assert_eq!(rows(&t).await, 0, "the token enrolled nothing");
}
