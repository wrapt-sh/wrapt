//! The analytics properties admin API through the composed HTTP app (DT3a A3, WEB-FR-01 to 03,
//! plan D9): create, list, get, update, key rotation, write keys, consent policy versions,
//! authorization, audit rows and the `analytics.enabled` gate. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_core::time::Clock;
use wrapt_testkit::TestDb;

struct Browser {
    cookie: String,
    csrf: String,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    // `/analytics` is an expensive-class prefix (5/s); the test makes many calls at one instant.
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, MAYA).await;
    let tom = browser(&t, TOM).await;
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    World {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

const LIST: &str = "/api/v1/analytics/properties";
const ITEM: &str = "/api/v1/analytics/properties/{slug}";

impl World {
    async fn call_with(
        &self,
        who: Option<&Browser>,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> (u16, Value) {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(who) = who {
            b = b.header(header::COOKIE, &who.cookie);
            if method != "GET" {
                b = b
                    .header(header::ORIGIN, APP_ORIGIN)
                    .header("x-csrf-token", &who.csrf);
            }
        }
        if method != "GET" {
            b = b.header("idempotency-key", uuid::Uuid::now_v7().to_string());
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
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
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = body_json(response).await;
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        (status, body)
    }

    async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        self.call_with(Some(who), method, template, uri, body, &[])
            .await
    }

    async fn create(&self, slug: &str, host: &str) -> Value {
        let (status, made) = self
            .call(
                &self.maya,
                "POST",
                LIST,
                LIST,
                Some(json!({
                    "slug": slug, "name": format!("Fictional {slug}"), "kind": "web",
                    "timezone": "Europe/Berlin",
                    "hosts": [{"host": host}],
                    "internal_networks": ["192.0.2.0/24"],
                })),
            )
            .await;
        assert_eq!(status, 201, "{made}");
        made
    }

    async fn audit_actions(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT action FROM audit.entry WHERE action LIKE 'analytics.%' ORDER BY occurred_at, id",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn create_gives_defaults_and_a_write_key_shown_once_and_stored_hashed() {
    let w = world().await;
    let made = w.create("shop", "www.shop.example").await;
    let property = &made["property"];
    assert_eq!(property["slug"], "shop");
    assert_eq!(property["kind"], "web");
    assert_eq!(property["namespace"], "shop");
    assert_eq!(property["timezone"], "Europe/Berlin");
    assert!(property["id"].as_u64().unwrap() >= 1);
    assert_eq!(
        property["hosts"],
        json!([{"host": "www.shop.example", "environment": "production"}])
    );
    assert_eq!(property["internal_networks"], json!(["192.0.2.0/24"]));
    let keys = property["browser_keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert!(keys[0]["key"].as_str().unwrap().starts_with("hxpk_"));
    assert!(keys[0]["expires_at"].is_null());

    let policy = &property["consent_policy"];
    assert_eq!(policy["version"], 1);
    assert_eq!(policy["default_mode"], "full");
    assert_eq!(policy["modes"]["EEA"], "consent_required");
    assert_eq!(policy["modes"]["CH"], "consent_required");
    assert_eq!(policy["modes"]["UK"], "consent_required");
    assert_eq!(policy["modes"]["FR"], "exempt_measurement");

    let write = &made["write_key"];
    let secret = write["secret"].as_str().unwrap();
    assert!(secret.starts_with("hxsk_"), "{secret}");
    assert_eq!(property["write_keys"][0]["id"], write["id"]);
    assert!(property["write_keys"][0].get("secret").is_none());

    // Only the hash is stored.
    let stored: Vec<u8> = sqlx::query_scalar("SELECT hash FROM analytics.write_key")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(stored.len(), 32);
    assert_eq!(
        stored
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        sha256_hex(secret)
    );

    // Reading it again never shows the secret.
    let (status, got) = w
        .call(
            &w.maya,
            "GET",
            ITEM,
            "/api/v1/analytics/properties/shop",
            None,
        )
        .await;
    assert_eq!(status, 200, "{got}");
    assert!(!got.to_string().contains(secret));
    let (status, list) = w.call(&w.maya, "GET", LIST, LIST, None).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains(secret));
    assert_eq!(w.audit_actions().await, ["analytics.property.created"]);
}

#[tokio::test]
async fn hosts_are_unique_across_properties_and_update_changes_the_property() {
    let w = world().await;
    w.create("shop", "www.shop.example").await;
    let (status, taken) = w
        .call(
            &w.maya,
            "POST",
            LIST,
            LIST,
            Some(json!({
                "slug": "blog", "name": "Fictional blog", "kind": "web",
                "hosts": [{"host": "www.shop.example"}],
            })),
        )
        .await;
    assert_eq!(status, 409, "{taken}");
    // The failed create left nothing behind.
    let (_, list) = w.call(&w.maya, "GET", LIST, LIST, None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    let (status, blog) = w
        .call(
            &w.maya,
            "POST",
            LIST,
            LIST,
            Some(
                json!({"slug": "blog", "name": "Fictional blog", "kind": "web",
                "hosts": [{"host": "blog.shop.example", "environment": "staging"}]}),
            ),
        )
        .await;
    assert_eq!(status, 201, "{blog}");

    let uri = "/api/v1/analytics/properties/blog";
    let (status, clash) = w
        .call(
            &w.maya,
            "PATCH",
            ITEM,
            uri,
            Some(json!({"hosts": [{"host": "www.shop.example"}]})),
        )
        .await;
    assert_eq!(status, 409, "{clash}");

    let (status, updated) = w
        .call(
            &w.maya,
            "PATCH",
            ITEM,
            uri,
            Some(json!({
                "name": "Renamed blog", "timezone": "America/New_York",
                "cookie_domain": ".shop.example",
                "hosts": [{"host": "*.blog.shop.example", "environment": "production"}],
                "internal_networks": ["198.51.100.0/24", "2001:db8::/32"],
            })),
        )
        .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["name"], "Renamed blog");
    assert_eq!(updated["timezone"], "America/New_York");
    assert_eq!(updated["cookie_domain"], ".shop.example");
    assert_eq!(updated["hosts"][0]["host"], "*.blog.shop.example");
    assert_eq!(updated["internal_networks"].as_array().unwrap().len(), 2);
    assert_eq!(updated["version"], 2);

    // null clears the cookie domain; a stale If-Match is a 412.
    let (status, cleared) = w
        .call_with(
            Some(&w.maya),
            "PATCH",
            ITEM,
            uri,
            Some(json!({"cookie_domain": null})),
            &[("if-match", "\"2\"")],
        )
        .await;
    assert_eq!(status, 200, "{cleared}");
    assert!(cleared["cookie_domain"].is_null());
    let (status, stale) = w
        .call_with(
            Some(&w.maya),
            "PATCH",
            ITEM,
            uri,
            Some(json!({"name": "Late"})),
            &[("if-match", "\"2\"")],
        )
        .await;
    assert_eq!(status, 412, "{stale}");

    // Validation: time zone, host shape, CIDR.
    for (patch, pointer) in [
        (json!({"timezone": "Mars/Olympus"}), "/timezone"),
        (json!({"hosts": [{"host": "Not A Host"}]}), "/hosts/0/host"),
        (
            json!({"internal_networks": ["10.0.0.0/99"]}),
            "/internal_networks/0",
        ),
    ] {
        let (status, bad) = w.call(&w.maya, "PATCH", ITEM, uri, Some(patch)).await;
        assert_eq!(status, 422, "{bad}");
        assert_eq!(bad["errors"][0]["pointer"], pointer, "{bad}");
    }
    let (status, _) = w
        .call(
            &w.maya,
            "GET",
            ITEM,
            "/api/v1/analytics/properties/nope",
            None,
        )
        .await;
    assert_eq!(status, 404);
    assert_eq!(
        w.audit_actions().await,
        [
            "analytics.property.created",
            "analytics.property.created",
            "analytics.property.updated",
            "analytics.property.updated"
        ]
    );
}

#[tokio::test]
async fn rotating_the_browser_key_keeps_the_old_one_for_seven_days() {
    let w = world().await;
    let made = w.create("shop", "www.shop.example").await;
    let old = made["property"]["browser_keys"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let now = w.t.clock.now();
    let (status, rotated) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/properties/{slug}:rotateBrowserKey",
            "/api/v1/analytics/properties/shop:rotateBrowserKey",
            None,
        )
        .await;
    assert_eq!(status, 200, "{rotated}");
    let keys = rotated["browser_keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    let current = keys.iter().find(|k| k["expires_at"].is_null()).unwrap();
    let previous = keys.iter().find(|k| k["key"] == old.as_str()).unwrap();
    assert_ne!(current["key"], old.as_str());
    assert!(current["key"].as_str().unwrap().starts_with("hxpk_"));
    let expires: wrapt_core::Timestamp = previous["expires_at"].as_str().unwrap().parse().unwrap();
    let want = wrapt_core::Timestamp::from_jiff(
        now.as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(7 * 24))
            .unwrap(),
    );
    assert_eq!(expires, want);

    // A second rotation inside the overlap keeps the first previous key until its own expiry and
    // never extends it.
    let (status, again) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/properties/{slug}:rotateBrowserKey",
            "/api/v1/analytics/properties/shop:rotateBrowserKey",
            None,
        )
        .await;
    assert_eq!(status, 200, "{again}");
    let keys = again["browser_keys"].as_array().unwrap();
    assert_eq!(keys.len(), 3);
    let still = keys.iter().find(|k| k["key"] == old.as_str()).unwrap();
    assert_eq!(still["expires_at"], previous["expires_at"]);
    assert_eq!(keys.iter().filter(|k| k["expires_at"].is_null()).count(), 1);
}

#[tokio::test]
async fn write_keys_are_created_shown_once_and_revoked() {
    let w = world().await;
    w.create("shop", "www.shop.example").await;
    let (status, key) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/properties/{slug}/write-keys",
            "/api/v1/analytics/properties/shop/write-keys",
            Some(json!({"label": "billing service"})),
        )
        .await;
    assert_eq!(status, 201, "{key}");
    let secret = key["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("hxsk_"));
    assert_eq!(key["label"], "billing service");
    let id = key["id"].as_str().unwrap().to_owned();
    let stored: Vec<u8> = sqlx::query_scalar("SELECT hash FROM analytics.write_key WHERE id = $1")
        .bind(id.parse::<uuid::Uuid>().unwrap())
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        stored
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        sha256_hex(&secret)
    );

    let uri = format!("/api/v1/analytics/properties/shop/write-keys/{id}:revoke");
    let template = "/api/v1/analytics/properties/{slug}/write-keys/{id}:revoke";
    let (status, revoked) = w.call(&w.maya, "POST", template, &uri, None).await;
    assert_eq!(status, 200, "{revoked}");
    let info = revoked["write_keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["id"] == id.as_str())
        .unwrap();
    assert!(info["revoked_at"].is_string());
    assert!(!revoked.to_string().contains(&secret));
    // Revoking again keeps the first time.
    let (status, again) = w.call(&w.maya, "POST", template, &uri, None).await;
    assert_eq!(status, 200, "{again}");
    let info2 = again["write_keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["id"] == id.as_str())
        .unwrap();
    assert_eq!(info2["revoked_at"], info["revoked_at"]);
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            template,
            &format!(
                "/api/v1/analytics/properties/shop/write-keys/{}:revoke",
                uuid::Uuid::now_v7()
            ),
            None,
        )
        .await;
    assert_eq!(status, 404);
    let actions = w.audit_actions().await;
    assert!(actions.contains(&"analytics.write_key.created".to_owned()));
    assert!(actions.contains(&"analytics.write_key.revoked".to_owned()));
    // No audit row carries key material.
    let details: Vec<Value> =
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action LIKE 'analytics.%'")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert!(!json!(details).to_string().contains(&secret));
}

#[tokio::test]
async fn consent_policies_are_versioned_and_validated() {
    let w = world().await;
    w.create("shop", "www.shop.example").await;
    let template = "/api/v1/analytics/properties/{slug}/consent-policies";
    let uri = "/api/v1/analytics/properties/shop/consent-policies";
    let (status, v2) = w
        .call(
            &w.maya,
            "POST",
            template,
            uri,
            Some(json!({
                "default_mode": "exempt_measurement",
                "modes": {"EEA": "consent_required", "de": "consent_required", "US-CA": "consent_required", "UK": "full"},
            })),
        )
        .await;
    assert_eq!(status, 201, "{v2}");
    assert_eq!(v2["version"], 2);
    assert_eq!(v2["default_mode"], "exempt_measurement");
    assert_eq!(
        v2["modes"]["DE"], "consent_required",
        "keys are upper-cased"
    );
    assert_eq!(v2["modes"]["US-CA"], "consent_required");

    // The `default` entry sets the default mode.
    let (status, v3) = w
        .call(
            &w.maya,
            "POST",
            template,
            uri,
            Some(json!({"modes": {"default": "consent_required", "FR": "exempt_measurement"}})),
        )
        .await;
    assert_eq!(status, 201, "{v3}");
    assert_eq!(v3["version"], 3);
    assert_eq!(v3["default_mode"], "consent_required");
    assert!(v3["modes"].get("default").is_none());

    let (status, got) = w
        .call(
            &w.maya,
            "GET",
            ITEM,
            "/api/v1/analytics/properties/shop",
            None,
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(got["consent_policy"]["version"], 3);
    let versions: Vec<i32> =
        sqlx::query_scalar("SELECT version FROM analytics.consent_policy ORDER BY version")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(versions, [1, 2, 3], "old versions are kept");

    for (body, pointer) in [
        (
            json!({"default_mode": "full", "modes": {"XX": "full"}}),
            "/modes/XX",
        ),
        (
            json!({"default_mode": "full", "modes": {"US-": "full"}}),
            "/modes/US-",
        ),
        (
            json!({"default_mode": "full", "modes": {"EU": "full"}}),
            "/modes/EU",
        ),
        (json!({"modes": {"DE": "full"}}), "/default_mode"),
        (
            json!({"default_mode": "full", "modes": {"default": "consent_required"}}),
            "/modes/default",
        ),
    ] {
        let (status, bad) = w.call(&w.maya, "POST", template, uri, Some(body)).await;
        assert_eq!(status, 422, "{bad}");
        assert_eq!(bad["errors"][0]["pointer"], pointer, "{bad}");
    }
    // An unknown mode is rejected while parsing the body.
    let (status, bad) = w
        .call(
            &w.maya,
            "POST",
            template,
            uri,
            Some(json!({"default_mode": "sometimes", "modes": {}})),
        )
        .await;
    assert!(
        (400..500).contains(&status) && status != 404,
        "{status} {bad}"
    );
    let versions: Vec<i32> =
        sqlx::query_scalar("SELECT version FROM analytics.consent_policy ORDER BY version")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(versions, [1, 2, 3], "failed requests wrote nothing");
}

#[tokio::test]
async fn only_administrators_use_the_api() {
    let w = world().await;
    w.create("shop", "www.shop.example").await;
    let before = w.audit_actions().await;
    let key = uuid::Uuid::now_v7();
    let calls: Vec<(&str, &str, String, Option<Value>)> = vec![
        (
            "POST",
            LIST,
            LIST.to_owned(),
            Some(json!({"slug": "x", "name": "X", "kind": "web"})),
        ),
        ("GET", LIST, LIST.to_owned(), None),
        (
            "GET",
            ITEM,
            "/api/v1/analytics/properties/shop".to_owned(),
            None,
        ),
        (
            "PATCH",
            ITEM,
            "/api/v1/analytics/properties/shop".to_owned(),
            Some(json!({"name": "Y"})),
        ),
        (
            "POST",
            "/api/v1/analytics/properties/{slug}:rotateBrowserKey",
            "/api/v1/analytics/properties/shop:rotateBrowserKey".to_owned(),
            None,
        ),
        (
            "POST",
            "/api/v1/analytics/properties/{slug}/write-keys",
            "/api/v1/analytics/properties/shop/write-keys".to_owned(),
            Some(json!({"label": "k"})),
        ),
        (
            "POST",
            "/api/v1/analytics/properties/{slug}/write-keys/{id}:revoke",
            format!("/api/v1/analytics/properties/shop/write-keys/{key}:revoke"),
            None,
        ),
        (
            "POST",
            "/api/v1/analytics/properties/{slug}/consent-policies",
            "/api/v1/analytics/properties/shop/consent-policies".to_owned(),
            Some(json!({"default_mode": "full"})),
        ),
    ];
    for (method, template, uri, body) in calls {
        let (status, problem) = w.call(&w.tom, method, template, &uri, body.clone()).await;
        assert_eq!(status, 403, "member {method} {uri}: {problem}");
        let (status, problem) = w.call_with(None, method, template, &uri, body, &[]).await;
        assert_eq!(status, 401, "anonymous {method} {uri}: {problem}");
    }
    assert_eq!(
        w.audit_actions().await,
        before,
        "refused calls change nothing"
    );
    let (_, list) = w.call(&w.maya, "GET", LIST, LIST, None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn invalid_creates_are_422() {
    let w = world().await;
    for (body, pointer) in [
        (
            json!({"slug": "Bad Slug", "name": "N", "kind": "web"}),
            "/slug",
        ),
        (
            json!({"slug": "ok", "name": "N", "kind": "web", "timezone": "Nowhere/City"}),
            "/timezone",
        ),
        (
            json!({"slug": "ok", "name": "N", "kind": "web", "hosts": [{"host": "UPPER.example"}]}),
            "/hosts/0/host",
        ),
        (
            json!({"slug": "ok", "name": "N", "kind": "web",
                "hosts": [{"host": "a.example"}, {"host": "a.example"}]}),
            "/hosts/1/host",
        ),
        (
            json!({"slug": "ok", "name": "N", "kind": "web", "internal_networks": ["not-a-cidr"]}),
            "/internal_networks/0",
        ),
    ] {
        let (status, bad) = w.call(&w.maya, "POST", LIST, LIST, Some(body)).await;
        assert_eq!(status, 422, "{bad}");
        assert_eq!(bad["errors"][0]["pointer"], pointer, "{bad}");
    }
    let (status, bad) = w
        .call(
            &w.maya,
            "POST",
            LIST,
            LIST,
            Some(json!({"slug": "ok", "name": "", "kind": "web"})),
        )
        .await;
    assert_eq!(status, 422, "{bad}");
    let (status, bad) = w
        .call(
            &w.maya,
            "POST",
            LIST,
            LIST,
            Some(json!({"slug": "ok", "name": "N", "kind": "toaster"})),
        )
        .await;
    assert!(
        (400..500).contains(&status) && status != 404,
        "{status} {bad}"
    );
    let (_, list) = w.call(&w.maya, "GET", LIST, LIST, None).await;
    assert!(list["items"].as_array().unwrap().is_empty());
    let (status, ok) = w
        .call(
            &w.maya,
            "POST",
            LIST,
            LIST,
            Some(json!({"slug": "ok", "name": "N", "kind": "web"})),
        )
        .await;
    assert_eq!(status, 201, "{ok}");
    let (status, dup) = w
        .call(
            &w.maya,
            "POST",
            LIST,
            LIST,
            Some(json!({"slug": "ok", "name": "Other", "kind": "web"})),
        )
        .await;
    assert_eq!(status, 409, "a slug is unique: {dup}");
}

#[tokio::test]
async fn turning_the_module_off_answers_503_until_it_is_on_again() {
    let w = world().await;
    w.create("shop", "www.shop.example").await;
    let set = |all: bool| {
        let t = &w.t;
        async move {
            sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
                .bind("analytics.enabled")
                .bind(json!({"all": all, "groups": [], "users": [], "percentage": 0}))
                .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
                .execute(t.test.admin())
                .await
                .unwrap();
            t.app.platform.settings.load().await.unwrap();
        }
    };
    set(false).await;
    for (method, template, uri, body) in [
        ("GET", LIST, LIST, None),
        ("GET", ITEM, "/api/v1/analytics/properties/shop", None),
        (
            "POST",
            LIST,
            LIST,
            Some(json!({"slug": "x", "name": "X", "kind": "web"})),
        ),
    ] {
        let (status, problem) = w.call(&w.maya, method, template, uri, body).await;
        assert_eq!(status, 503, "{method} {uri}: {problem}");
        assert_eq!(problem["code"], "service_unavailable");
    }
    set(true).await;
    let (status, _) = w.call(&w.maya, "GET", LIST, LIST, None).await;
    assert_eq!(status, 200);
}
