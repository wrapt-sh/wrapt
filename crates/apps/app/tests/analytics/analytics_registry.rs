//! The event registry REST API through the composed HTTP app (DT6b I2, PRD-07 PA-FR-07 to
//! PA-FR-13): create, read with an `ETag`, patch with `If-Match`, properties, `:deprecate`,
//! strict mode, tracking plan versions, the merged event catalog list, metric warnings and
//! authorization both ways. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send,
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
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    // The prefix table is filled by startup in the real app.
    let system = wrapt_core::Ctx::system("analytics.catalog.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    // Queues are filled by startup in the real app; certification enqueues a job (plan DT4 D19).
    t.app
        .jobs
        .sync(t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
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

const EVENTS: &str = "/api/v1/analytics/catalog/events";
const ITEM: &str = "/api/v1/analytics/catalog/events/{namespace}/{name}";
const PLAN: &str = "/api/v1/analytics/catalog/events/{namespace}/plan";

impl World {
    async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> (u16, Value) {
        self.call_keyed(who, method, template, uri, body, extra, None)
            .await
    }

    /// Like `call`, with a fixed `Idempotency-Key` so a test can repeat one request.
    #[allow(clippy::too_many_arguments)]
    async fn call_keyed(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
        key: Option<&str>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf)
                .header(
                    "idempotency-key",
                    key.map_or_else(|| uuid::Uuid::now_v7().to_string(), str::to_owned),
                );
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
        // A 304 has no body.
        let text = support::body_text(response).await;
        let body: Value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        (status, body)
    }
}

fn etag(version: &Value) -> String {
    format!("\"{version}\"")
}

async fn property(w: &World) {
    sqlx::query(
        "INSERT INTO analytics.property
             (id, slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
         OVERRIDING SYSTEM VALUE
         VALUES (1, 'web', 'Fictional property', 'web', 'toucan', 'UTC', 1, now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

fn event(name: &str) -> Value {
    json!({
        "namespace": "toucan", "name": name, "description": "A fictional event", "status": "active",
        "task": "T-7",
        "properties": [{"name": "plan", "value_type": "string", "required": true,
                        "allowed_values": ["team", "business"]}],
    })
}

fn uri(name: &str) -> String {
    format!("{EVENTS}/toucan/{name}")
}

#[tokio::test]
async fn the_registry_lifecycle_through_http() {
    let w = world().await;
    property(&w).await;
    // Tom (a member) defines an event: 201 with a Location and an ETag.
    let (status, made) = w
        .call(
            &w.tom,
            "POST",
            EVENTS,
            EVENTS,
            Some(event("workspace_created")),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["status"], "active");
    assert_eq!(made["owner_id"], json!(TOM.as_uuid()));
    assert_eq!(made["plan_version"], 1);
    assert_eq!(made["properties"][0]["name"], "plan");
    // The same event again conflicts; a bad name is a 422 at /name.
    let (status, again) = w
        .call(
            &w.tom,
            "POST",
            EVENTS,
            EVENTS,
            Some(event("workspace_created")),
            &[],
        )
        .await;
    assert_eq!(status, 409, "{again}");
    let (status, bad) = w
        .call(
            &w.tom,
            "POST",
            EVENTS,
            EVENTS,
            Some(event("Workspace")),
            &[],
        )
        .await;
    assert_eq!(status, 422, "{bad}");
    assert_eq!(bad["errors"][0]["pointer"], "/name");

    // Read it back with its ETag; the same ETag in If-None-Match answers 304.
    let item = uri("workspace_created");
    let (status, got) = w.call(&w.maya, "GET", ITEM, &item, None, &[]).await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["name"], "workspace_created");
    let (status, _) = w
        .call(
            &w.maya,
            "GET",
            ITEM,
            &item,
            None,
            &[("if-none-match", &etag(&got["version"]))],
        )
        .await;
    assert_eq!(status, 304);

    // A patch with If-Match changes the description; a stale one is a 412 with the current row.
    let (status, patched) = w
        .call(
            &w.tom,
            "PATCH",
            ITEM,
            &item,
            Some(json!({"description": "Changed"})),
            &[("if-match", &etag(&got["version"]))],
        )
        .await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["description"], "Changed");
    let (status, stale) = w
        .call(
            &w.tom,
            "PATCH",
            ITEM,
            &item,
            Some(json!({"description": "Late"})),
            &[("if-match", &etag(&got["version"]))],
        )
        .await;
    assert_eq!(status, 412, "{stale}");
    assert_eq!(stale["reason"], "version_conflict");
    // An unknown field is refused.
    let (status, _) = w
        .call(
            &w.tom,
            "PATCH",
            ITEM,
            &item,
            Some(json!({"surprise": 1})),
            &[],
        )
        .await;
    assert_eq!(status, 400, "an unknown field is a malformed body");

    // Properties: put one, a mismatched name is a 422, delete it.
    let prop = "/api/v1/analytics/catalog/events/{namespace}/{name}/properties/{property}";
    let prop_uri = format!("{item}/properties/seats");
    let (status, with) = w
        .call(
            &w.tom,
            "PATCH",
            prop,
            &prop_uri,
            Some(json!({"name": "seats", "value_type": "number"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{with}");
    assert_eq!(with["properties"].as_array().unwrap().len(), 2);
    let (status, mismatch) = w
        .call(
            &w.tom,
            "PATCH",
            prop,
            &prop_uri,
            Some(json!({"name": "other", "value_type": "number"})),
            &[],
        )
        .await;
    assert_eq!(status, 422, "{mismatch}");
    assert_eq!(mismatch["errors"][0]["code"], "name_mismatch");
    let (status, without) = w.call(&w.tom, "DELETE", prop, &prop_uri, None, &[]).await;
    assert_eq!(status, 200, "{without}");
    assert_eq!(without["properties"].as_array().unwrap().len(), 1);
    let (status, _) = w.call(&w.tom, "DELETE", prop, &prop_uri, None, &[]).await;
    assert_eq!(status, 404);

    // Deprecating: another member cannot; the owner can; the plan keeps every change.
    let deprecate = "/api/v1/analytics/catalog/events/{namespace}/{name}:deprecate";
    let deprecate_uri = format!("{item}:deprecate");
    let (status, ok) = w
        .call(
            &w.tom,
            "POST",
            deprecate,
            &deprecate_uri,
            Some(json!({})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{ok}");
    assert_eq!(ok["status"], "deprecated");
    assert!(ok["deprecated_at"].is_string());
    let versions = "/api/v1/analytics/catalog/events/{namespace}/plan/versions";
    let versions_uri = format!("{EVENTS}/toucan/plan/versions");
    let (status, list) = w
        .call(&w.maya, "GET", versions, &versions_uri, None, &[])
        .await;
    assert_eq!(status, 200, "{list}");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 5, "{list:?}");
    assert_eq!(list[0]["change"], "event_deprecated:workspace_created");
    let one = "/api/v1/analytics/catalog/events/{namespace}/plan/versions/{n}";
    let (status, first) = w
        .call(&w.maya, "GET", one, &format!("{versions_uri}/1"), None, &[])
        .await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["events"][0]["name"], "workspace_created");
    let (status, _) = w
        .call(
            &w.maya,
            "GET",
            one,
            &format!("{versions_uri}/99"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn deprecation_authorization_and_strict_mode_go_both_ways() {
    let w = world().await;
    property(&w).await;
    // Maya (admin) owns this event.
    let (status, made) = w
        .call(
            &w.maya,
            "POST",
            EVENTS,
            EVENTS,
            Some(event("quality_check_failed")),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let item = uri("quality_check_failed");
    let deprecate = "/api/v1/analytics/catalog/events/{namespace}/{name}:deprecate";
    let deprecate_uri = format!("{item}:deprecate");
    // Tom is neither the owner nor an admin.
    let (status, denied) = w
        .call(
            &w.tom,
            "POST",
            deprecate,
            &deprecate_uri,
            Some(json!({})),
            &[],
        )
        .await;
    assert_eq!(status, 403, "{denied}");
    // Strict mode: Tom is refused, Maya may.
    let plan_uri = format!("{EVENTS}/toucan/plan");
    let (status, denied) = w
        .call(
            &w.tom,
            "PATCH",
            PLAN,
            &plan_uri,
            Some(json!({"strict": true})),
            &[],
        )
        .await;
    assert_eq!(status, 403, "{denied}");
    let (status, plan) = w
        .call(
            &w.maya,
            "PATCH",
            PLAN,
            &plan_uri,
            Some(json!({"strict": true})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{plan}");
    assert_eq!(plan["strict"], true);
    assert_eq!(plan["version"], 2);
    let (status, read) = w.call(&w.tom, "GET", PLAN, &plan_uri, None, &[]).await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["strict"], true);
    // Strict mode needs definitions.
    let (status, none) = w
        .call(
            &w.maya,
            "PATCH",
            PLAN,
            &format!("{EVENTS}/nowhere/plan"),
            Some(json!({"strict": true})),
            &[],
        )
        .await;
    assert_eq!(status, 409, "{none}");
}

#[tokio::test]
async fn the_list_merges_the_registry_and_metrics_warn_about_deprecated_events() {
    let w = world().await;
    property(&w).await;
    let (status, _) = w
        .call(
            &w.tom,
            "POST",
            EVENTS,
            EVENTS,
            Some(event("workspace_created")),
            &[],
        )
        .await;
    assert_eq!(status, 201);
    // Without ClickHouse the list is the registry with no volumes.
    let (status, list) = w
        .call(
            &w.tom,
            "GET",
            EVENTS,
            &format!("{EVENTS}?namespace=toucan"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{list}");
    let rows = list.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{list}");
    assert_eq!(rows[0]["event"], "workspace_created");
    assert_eq!(rows[0]["registered"], true);
    assert_eq!(rows[0]["status"], "active");
    assert_eq!(rows[0]["property_count"], 1);
    assert_eq!(rows[0]["volume_7d"], 0);
    assert!(rows[0]["first_seen"].is_null());
    // A metric reading the event; the registry refuses one reading an unknown event.
    let metrics = "/api/v1/analytics/catalog/metrics";
    let spec = |slug: &str, event: &str| {
        json!({"spec": {
            "slug": slug, "name": "Weekly active workspaces", "source": "product",
            "namespace": "toucan", "type": "unique", "unit": "account",
            "event": event, "grain": "week",
        }})
    };
    let (status, made) = w
        .call(
            &w.tom,
            "POST",
            metrics,
            metrics,
            Some(spec("weekly_active", "workspace_created")),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["warnings"], json!([]));
    let (status, refused) = w
        .call(
            &w.tom,
            "POST",
            metrics,
            metrics,
            Some(spec("unknown_one", "workspace_deleted")),
            &[],
        )
        .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["errors"][0]["code"], "unknown_event");
    assert_eq!(refused["errors"][0]["pointer"], "/event");
    // Deprecating the event puts a warning on the metric and lists it as a dependant.
    let item = uri("workspace_created");
    let deprecate = "/api/v1/analytics/catalog/events/{namespace}/{name}:deprecate";
    let (status, _) = w
        .call(
            &w.tom,
            "POST",
            deprecate,
            &format!("{item}:deprecate"),
            Some(json!({})),
            &[],
        )
        .await;
    assert_eq!(status, 200);
    let metric_uri = format!("{metrics}/MET-1");
    let (status, metric) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/analytics/catalog/metrics/{key}",
            &metric_uri,
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{metric}");
    assert_eq!(metric["warnings"][0]["code"], "event_deprecated");
    assert_eq!(metric["warnings"][0]["event"], "workspace_created");
    let (status, detail) = w.call(&w.tom, "GET", ITEM, &item, None, &[]).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["dependent_metrics"][0]["key"], "MET-1");
}

/// The two registry mutations that used `PUT` are `PATCH` (ADR-0004: no `PUT`), so the
/// idempotency layer covers them: the same credential, key and body twice is one change, never
/// a second definition change or plan version.
#[tokio::test]
async fn a_repeated_property_or_strict_mutation_with_one_key_changes_once() {
    let w = world().await;
    property(&w).await;
    let (status, made) = w
        .call(
            &w.tom,
            "POST",
            EVENTS,
            EVENTS,
            Some(event("workspace_created")),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let item = uri("workspace_created");
    let prop = "/api/v1/analytics/catalog/events/{namespace}/{name}/properties/{property}";
    let prop_uri = format!("{item}/properties/seats");
    let body = json!({"name": "seats", "value_type": "number"});
    let (status, first) = w
        .call_keyed(
            &w.tom,
            "PATCH",
            prop,
            &prop_uri,
            Some(body.clone()),
            &[],
            Some("property-seats-1"),
        )
        .await;
    assert_eq!(status, 200, "{first}");
    let (status, replay) = w
        .call_keyed(
            &w.tom,
            "PATCH",
            prop,
            &prop_uri,
            Some(body),
            &[],
            Some("property-seats-1"),
        )
        .await;
    // A replay is the stored answer or the replay rule's `409 conflict`; never a second change.
    assert!(matches!(status, 200 | 409), "{status} {replay}");
    let (status, read) = w.call(&w.tom, "GET", ITEM, &item, None, &[]).await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["plan_version"], first["plan_version"], "{read}");
    assert_eq!(read["version"], first["version"], "{read}");
    assert_eq!(read["properties"].as_array().unwrap().len(), 2);

    // Strict mode: one key twice is one plan version.
    let plan_uri = format!("{EVENTS}/toucan/plan");
    let strict = json!({"strict": true});
    let (status, plan) = w
        .call_keyed(
            &w.maya,
            "PATCH",
            PLAN,
            &plan_uri,
            Some(strict.clone()),
            &[],
            Some("strict-on-1"),
        )
        .await;
    assert_eq!(status, 200, "{plan}");
    let (status, replay) = w
        .call_keyed(
            &w.maya,
            "PATCH",
            PLAN,
            &plan_uri,
            Some(strict),
            &[],
            Some("strict-on-1"),
        )
        .await;
    assert!(matches!(status, 200 | 409), "{status} {replay}");
    let versions = "/api/v1/analytics/catalog/events/{namespace}/plan/versions";
    let (status, list) = w
        .call(
            &w.maya,
            "GET",
            versions,
            &format!("{plan_uri}/versions"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{list}");
    let list = list.as_array().unwrap();
    // Created, the property, strict on: three versions.
    assert_eq!(list.len(), 3, "{list:?}");
    assert_eq!(
        list.iter().filter(|v| v["change"] == "strict_on").count(),
        1,
        "{list:?}"
    );
}
