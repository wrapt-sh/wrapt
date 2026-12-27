//! The public flag payload routes through the composed server (DT10 A12, plan D11):
//! unauthenticated `GET /flags/v1/{client_key}.json` and `/flags/v1/{client_key}/{version}.json`
//! with their `Cache-Control`, the strong `ETag`, `304` on `If-None-Match`, CORS and the
//! `OPTIONS` preflight, exactly as DT9's fake flags server answers; a revoked or unknown client
//! and an unknown version are `404`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{
    APP_ORIGIN, MAYA, TestApp, authenticate, body_text, build_on, config, grant_platform_roles,
    http_app_with_extensions, load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_core::time::Clock;
use wrapt_testkit::TestDb;

const LATEST_CC: &str = "public, max-age=30, stale-while-revalidate=300, stale-if-error=86400";
const IMMUTABLE_CC: &str = "public, max-age=31536000, immutable";

struct World {
    /// Keeps the database and the application alive.
    _t: TestApp,
    app: wrapt_http::HttpApp,
    cookie: String,
    csrf: String,
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let cx = wrapt_core::Ctx::system("ab.flags_delivery.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &cx)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let (app, _tasks) = http_app_with_extensions(&t);
    let mut start = wrapt_identity::StartSession::new(MAYA, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    World {
        _t: t,
        app,
        cookie,
        csrf,
    }
}

struct Reply {
    status: u16,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

impl World {
    /// A signed-in call to the API.
    async fn api(&self, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &self.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &self.csrf)
                .header("idempotency-key", uuid::Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let text = body_text(response).await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// An anonymous request: no cookie, no token.
    async fn public(&self, method: &str, uri: &str, headers: &[(&str, &str)]) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let response = send(&self.app, b.body(Body::empty()).unwrap(), None).await;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        Reply {
            status,
            headers,
            body: body_text(response).await,
        }
    }
}

fn etag_of(body: &str) -> String {
    let digest = Sha256::digest(body.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{}\"", &hex[..32])
}

async fn setup(w: &World) -> String {
    let (s, b) = w
        .api(
            "POST",
            "/api/v1/analytics/properties",
            Some(json!({
                "slug": "shop", "name": "Fictional shop", "kind": "web",
                "timezone": "Europe/Berlin", "hosts": [{"host": "www.shop.example"}],
                "internal_networks": ["192.0.2.0/24"],
            })),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w
        .api(
            "POST",
            "/api/v1/ab/flags",
            Some(json!({
                "key": "new-checkout", "description": "The new checkout",
                "flag_type": "boolean", "default_value": false, "browser_visible": true,
            })),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w
        .api(
            "POST",
            "/api/v1/ab/sdk-clients",
            Some(json!({"property": "shop", "environment": "production", "kind": "browser"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let key = b["client_key"].as_str().unwrap().to_owned();
    // A second compiled version: a rule.
    let (s, b) = w
        .api(
            "PATCH",
            "/api/v1/ab/flags/new-checkout/rules/production",
            Some(json!({"rules": [{"kind": "force", "value": true}], "reason": "Roll out"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    key
}

#[tokio::test]
async fn both_urls_answer_with_their_headers_etag_and_not_modified() {
    let w = world().await;
    let key = setup(&w).await;

    // The latest object.
    let latest = w.public("GET", &format!("/flags/v1/{key}.json"), &[]).await;
    assert_eq!(latest.status, 200, "{}", latest.body);
    assert_eq!(latest.header("cache-control"), Some(LATEST_CC));
    assert_eq!(latest.header("content-type"), Some("application/json"));
    assert_eq!(latest.header("access-control-allow-origin"), Some("*"));
    assert_eq!(latest.header("access-control-expose-headers"), Some("ETag"));
    let etag = latest.header("etag").unwrap().to_owned();
    assert_eq!(
        etag,
        etag_of(&latest.body),
        "a strong ETag of the served bytes"
    );
    let doc: Value = serde_json::from_str(&latest.body).unwrap();
    assert_eq!(doc["format"], json!(1));
    assert_eq!(doc["client_key"], json!(key));
    assert_eq!(doc["kind"], json!("browser"));
    assert_eq!(doc["payload_version"], json!("2"));
    assert_eq!(
        doc["features"]["new-checkout"]["rules"],
        json!([{"force": true}])
    );

    // The immutable version objects: the same bytes for the newest, the older one still served.
    let v2 = w
        .public("GET", &format!("/flags/v1/{key}/2.json"), &[])
        .await;
    assert_eq!(v2.status, 200);
    assert_eq!(v2.header("cache-control"), Some(IMMUTABLE_CC));
    assert_eq!(v2.body, latest.body);
    assert_eq!(v2.header("etag"), Some(etag.as_str()));
    let v1 = w
        .public("GET", &format!("/flags/v1/{key}/1.json"), &[])
        .await;
    assert_eq!(v1.status, 200);
    assert_eq!(v1.header("cache-control"), Some(IMMUTABLE_CC));
    assert_ne!(v1.header("etag"), Some(etag.as_str()));
    assert_eq!(
        serde_json::from_str::<Value>(&v1.body).unwrap()["payload_version"],
        json!("1")
    );

    // If-None-Match with the current ETag is a 304 without a body, with the validators.
    for uri in [
        format!("/flags/v1/{key}.json"),
        format!("/flags/v1/{key}/2.json"),
    ] {
        let not_modified = w.public("GET", &uri, &[("if-none-match", &etag)]).await;
        assert_eq!(not_modified.status, 304, "{uri}");
        assert!(not_modified.body.is_empty());
        assert_eq!(not_modified.header("etag"), Some(etag.as_str()));
        assert!(not_modified.header("cache-control").is_some());
        assert_eq!(
            not_modified.header("access-control-allow-origin"),
            Some("*")
        );
    }
    // Another ETag gets the body.
    let stale = w
        .public(
            "GET",
            &format!("/flags/v1/{key}.json"),
            &[("if-none-match", "\"0123456789abcdef0123456789abcdef\"")],
        )
        .await;
    assert_eq!(stale.status, 200);

    // The preflight.
    for uri in [
        format!("/flags/v1/{key}.json"),
        format!("/flags/v1/{key}/2.json"),
    ] {
        let preflight = w
            .public(
                "OPTIONS",
                &uri,
                &[
                    ("origin", "https://www.shop.example"),
                    ("access-control-request-method", "GET"),
                    ("access-control-request-headers", "if-none-match"),
                ],
            )
            .await;
        assert_eq!(preflight.status, 204, "{uri}");
        assert_eq!(preflight.header("access-control-allow-origin"), Some("*"));
        assert_eq!(
            preflight.header("access-control-allow-methods"),
            Some("GET, OPTIONS")
        );
        assert!(
            preflight
                .header("access-control-allow-headers")
                .unwrap()
                .contains("If-None-Match")
        );
    }
}

#[tokio::test]
async fn unknown_clients_and_versions_and_revoked_clients_are_not_found() {
    let w = world().await;
    let key = setup(&w).await;
    for uri in [
        "/flags/v1/sdk-0000000000000000.json".to_owned(),
        "/flags/v1/sdk-0000000000000000/1.json".to_owned(),
        format!("/flags/v1/{key}/99.json"),
        format!("/flags/v1/{key}/0.json"),
        format!("/flags/v1/{key}/latest.json"),
        format!("/flags/v1/{key}"),
    ] {
        let r = w.public("GET", &uri, &[]).await;
        assert_eq!(r.status, 404, "{uri}");
        assert_eq!(r.header("access-control-allow-origin"), Some("*"), "{uri}");
    }

    // Revoking the key ends delivery for both forms.
    let (s, b) = w
        .api(
            "POST",
            &format!("/api/v1/ab/sdk-clients/{key}:revoke"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    for uri in [
        format!("/flags/v1/{key}.json"),
        format!("/flags/v1/{key}/1.json"),
        format!("/flags/v1/{key}/2.json"),
    ] {
        assert_eq!(w.public("GET", &uri, &[]).await.status, 404, "{uri}");
    }
}

#[tokio::test]
async fn the_admin_route_returns_the_latest_payload_to_admins_only() {
    let w = world().await;
    let key = setup(&w).await;
    let (s, b) = w
        .api(
            "GET",
            &format!("/api/v1/ab/sdk-clients/{key}/payload"),
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["format"], json!(1));
    assert_eq!(b["payload_version"], json!("2"));
    let (s, _) = w
        .api(
            "GET",
            "/api/v1/ab/sdk-clients/sdk-0000000000000000/payload",
            None,
        )
        .await;
    assert_eq!(s, 404);
    // Anonymous callers are refused.
    let r = w
        .public("GET", &format!("/api/v1/ab/sdk-clients/{key}/payload"), &[])
        .await;
    assert_eq!(r.status, 401);
}
