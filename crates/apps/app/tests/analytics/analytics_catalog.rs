//! The metric catalog REST API through the composed HTTP app (DT4 A4, plan D5, D14): create,
//! read with an `ETag`, merge patch, computation fields refused, `If-Match`, certification, new
//! versions, listing, the dimension catalog and the problem `reason`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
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

const LIST: &str = "/api/v1/analytics/catalog/metrics";
const ITEM: &str = "/api/v1/analytics/catalog/metrics/{key}";
const KEY: &str = "/api/v1/analytics/catalog/metrics/MET-1";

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
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf)
                .header("idempotency-key", uuid::Uuid::now_v7().to_string());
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

    /// Sets the certifier group of the `toucan` namespace.
    async fn certifiers(&self, users: &[wrapt_core::id::UserId]) {
        let ids: Vec<_> = users.iter().map(wrapt_core::id::UserId::as_uuid).collect();
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('analytics.metric_certifiers', $1, 1, $2, now())
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
                                             version = settings.value.version + 1",
        )
        .bind(json!({"toucan": ids}))
        .bind(json!({"type": "user", "user_id": MAYA}))
        .execute(self.t.test.admin())
        .await
        .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }
}

fn spec(slug: &str) -> Value {
    json!({
        "slug": slug, "name": "Weekly active workspaces", "source": "product",
        "namespace": "toucan", "type": "unique", "unit": "account",
        "event": "workspace_created", "grain": "week",
    })
}

fn etag(version: &Value) -> String {
    format!("\"{version}\"")
}

#[tokio::test]
async fn the_catalog_lifecycle_through_http() {
    let w = world().await;
    // Create, from a spec; the creator owns the draft.
    let (status, made) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(json!({"spec": spec("weekly_active")})),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["key"], "MET-1");
    assert_eq!(made["status"], "draft");
    assert_eq!(made["current_version"], 1);
    assert_eq!(made["owner_id"], json!(TOM.as_uuid()));
    assert!(
        made["sentence"]
            .as_str()
            .unwrap()
            .starts_with("Unique accounts")
    );

    // Read it back.
    let (status, got) = w.call(&w.maya, "GET", ITEM, KEY, None, &[]).await;
    assert_eq!(status, 200, "{got}");
    assert!(
        got["yaml"]
            .as_str()
            .unwrap()
            .contains("slug: weekly_active")
    );

    // A display patch keeps the version; the response carries the new row version.
    let (status, patched) = w
        .call(
            &w.tom,
            "PATCH",
            ITEM,
            KEY,
            Some(json!({"name": "Renamed", "tags": ["growth"]})),
            &[("if-match", &etag(&made["version"]))],
        )
        .await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["name"], "Renamed");
    assert_eq!(patched["current_version"], 1);

    // A computation field is a 422 at its pointer with the hint; so is an unknown field.
    let (status, refused) = w
        .call(
            &w.tom,
            "PATCH",
            ITEM,
            KEY,
            Some(json!({"type": "count", "surprise": 1})),
            &[],
        )
        .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["reason"], "validation_failed");
    let errors = refused["errors"].as_array().unwrap();
    let computation = errors.iter().find(|e| e["pointer"] == "/type").unwrap();
    assert_eq!(computation["code"], "computation_field");
    assert!(
        computation["message"]
            .as_str()
            .unwrap()
            .contains("/versions")
    );
    assert!(errors.iter().any(|e| e["pointer"] == "/surprise"));

    // A stale If-Match is a 412 with the current metric.
    let (status, stale) = w
        .call(
            &w.tom,
            "PATCH",
            ITEM,
            KEY,
            Some(json!({"name": "Late"})),
            &[("if-match", &etag(&made["version"]))],
        )
        .await;
    assert_eq!(status, 412, "{stale}");
    assert_eq!(stale["reason"], "version_conflict");

    // Certification waits for the owner's decision: 409 until a group exists, even for an admin.
    let certify = "/api/v1/analytics/catalog/metrics/{key}:certify";
    let certify_uri = "/api/v1/analytics/catalog/metrics/MET-1:certify";
    let (status, none) = w
        .call(&w.maya, "POST", certify, certify_uri, None, &[])
        .await;
    assert_eq!(status, 409, "{none}");
    assert_eq!(none["reason"], "certifiers_not_configured");
    w.certifiers(&[MAYA]).await;
    let (status, owner) = w
        .call(&w.tom, "POST", certify, certify_uri, None, &[])
        .await;
    assert_eq!(status, 200, "{owner}");
    assert_eq!(owner["status"], "draft");
    let backfills = |w: &World| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT args FROM jobs.job WHERE kind = 'analytics.metric_daily_backfill'",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    assert!(
        backfills(&w).await.is_empty(),
        "one approval certifies nothing"
    );
    let (status, certified) = w
        .call(&w.maya, "POST", certify, certify_uri, None, &[])
        .await;
    assert_eq!(status, 200, "{certified}");
    assert_eq!(certified["status"], "certified");
    assert_eq!(certified["certified_version"], 1);
    assert_eq!(certified["certifications"].as_array().unwrap().len(), 2);
    // D19: certifying a version enqueues the backfill of its stored values.
    assert_eq!(
        backfills(&w).await,
        [json!({"key": "MET-1", "version": 1})],
        "the backfill of the certified version"
    );

    // Versions: the same computation is refused, a changed one is version 2.
    let versions = "/api/v1/analytics/catalog/metrics/{key}/versions";
    let versions_uri = "/api/v1/analytics/catalog/metrics/MET-1/versions";
    let (status, same) = w
        .call(
            &w.tom,
            "POST",
            versions,
            versions_uri,
            Some(json!({"spec": spec("weekly_active")})),
            &[],
        )
        .await;
    assert_eq!(status, 422, "{same}");
    assert_eq!(same["reason"], "no_computation_change");
    let mut changed = spec("weekly_active");
    changed["event"] = json!(["workspace_created", "workspace_joined"]);
    let (status, v2) = w
        .call(
            &w.tom,
            "POST",
            versions,
            versions_uri,
            Some(json!({"spec": changed})),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{v2}");
    assert_eq!(v2["current_version"], 2);
    assert_eq!(v2["certified_version"], 1);
    assert_eq!(v2["pending_version"], true);
    let (status, list) = w
        .call(&w.maya, "GET", versions, versions_uri, None, &[])
        .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 2);
    let one = "/api/v1/analytics/catalog/metrics/{key}/versions/{n}";
    let (status, first) = w
        .call(
            &w.maya,
            "GET",
            one,
            "/api/v1/analytics/catalog/metrics/MET-1/versions/1",
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["version"], 1);

    // Listing and the dimension catalog.
    let (status, page) = w
        .call(
            &w.maya,
            "GET",
            LIST,
            &format!("{LIST}?status=certified&limit=10"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let (status, bad) = w
        .call(
            &w.maya,
            "GET",
            LIST,
            &format!("{LIST}?limit=500"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 422, "{bad}");
    let dimensions = "/api/v1/analytics/catalog/dimensions";
    let (status, dims) = w
        .call(&w.maya, "GET", dimensions, dimensions, None, &[])
        .await;
    assert_eq!(status, 200, "{dims}");
    assert!(dims["items"].as_array().unwrap().len() > 30);

    // Deprecation by the owner.
    let deprecate = "/api/v1/analytics/catalog/metrics/{key}:deprecate";
    let (status, gone) = w
        .call(
            &w.tom,
            "POST",
            deprecate,
            "/api/v1/analytics/catalog/metrics/MET-1:deprecate",
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{gone}");
    assert_eq!(gone["status"], "deprecated");

    // Missing keys are 404 with a reason.
    let (status, missing) = w
        .call(
            &w.maya,
            "GET",
            ITEM,
            "/api/v1/analytics/catalog/metrics/MET-99",
            None,
            &[],
        )
        .await;
    assert_eq!(status, 404, "{missing}");
    assert_eq!(missing["reason"], "not_found");
}

#[tokio::test]
async fn yaml_bodies_and_validation_errors_through_http() {
    let w = world().await;
    let yaml = "slug: pass_rate\nname: Pass rate\nsource: product\nnamespace: toucan\ntype: ratio\nunit: account\nnumerator: { type: count, event: passed }\ndenominator: { type: count, event: [passed, failed] }\n";
    let (status, made) = w
        .call(&w.tom, "POST", LIST, LIST, Some(json!({"yaml": yaml})), &[])
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["spec"]["type"], "ratio");
    let mut bad = spec("broken_one");
    bad["event"] = json!("Not An Event");
    let (status, refused) = w
        .call(&w.tom, "POST", LIST, LIST, Some(json!({"spec": bad})), &[])
        .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["errors"][0]["pointer"], "/event");
    let mut quantile = spec("quantile_one");
    quantile["type"] = json!("quantile");
    let (status, refused) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(json!({"spec": quantile})),
            &[],
        )
        .await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["reason"], "unsupported_metric_type");
    assert_eq!(refused["errors"][0]["pointer"], "/type");
}

async fn pat_with(t: &TestApp, scopes: &[&str]) -> String {
    t.app
        .platform
        .identity
        .tokens()
        .create(
            &support::session_cx(t, MAYA, wrapt_core::principal::Role::Admin, 60),
            wrapt_identity::CreatePat {
                name: "fixture".to_owned(),
                scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

async fn ref_state(w: &World, token: &str, key: &str) -> String {
    let request = Request::builder()
        .uri(format!("/api/v1/refs/{key}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = send(&w.app, request, None).await;
    assert_eq!(res.status().as_u16(), 200);
    body_json(res).await["state"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_product_scoped_token_resolves_a_metric_through_the_graph() {
    let w = world().await;
    let (status, made) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(json!({"spec": spec("graph_visible")})),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let key = made["key"].as_str().unwrap().to_owned();
    let product = pat_with(&w.t, &["product:read"]).await;
    assert_eq!(ref_state(&w, &product, &key).await, "active");
    let tasks = pat_with(&w.t, &["tasks:read"]).await;
    assert_ne!(ref_state(&w, &tasks, &key).await, "active");
}

/// A fictional entity of another module, org-visible or restricted to nobody, that links to the
/// metric with `kind`. Returns its key.
async fn linked_entity(
    w: &World,
    metric: &str,
    number: i64,
    visibility: &str,
    title: &str,
) -> String {
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id,prefix,number,module,entity_type,title,visibility)
         VALUES ($1,'TH',$2,'threads','thread',$3,$4)",
    )
    .bind(id)
    .bind(number)
    .bind(title)
    .bind(visibility)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let n: i64 = metric.trim_start_matches("MET-").parse().unwrap();
    sqlx::query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via)
         SELECT $1, $2, e.id, 'about', 'user', $3, '{}'::jsonb
           FROM graph.entity e WHERE e.prefix = 'MET' AND e.number = $4",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(id)
    .bind(MAYA.as_uuid())
    .bind(n)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    format!("TH-{number}")
}

#[tokio::test]
async fn usages_list_visible_backlinks_by_name_and_key() {
    let w = world().await;
    let (status, made) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(json!({"spec": spec("used_somewhere")})),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let key = made["key"].as_str().unwrap().to_owned();
    let visible = linked_entity(&w, &key, 1, "org", "Fictional research thread").await;
    let hidden = linked_entity(&w, &key, 2, "restricted", "Fictional private thread").await;
    let uri = format!("{LIST}/{key}/usages");
    let template = "/api/v1/analytics/catalog/metrics/{key}/usages";
    let (status, usages) = w.call(&w.tom, "GET", template, &uri, None, &[]).await;
    assert_eq!(status, 200, "{usages}");
    let items = usages["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{usages}");
    assert_eq!(items[0]["key"], visible);
    assert_eq!(items[0]["title"], "Fictional research thread");
    assert_eq!(items[0]["kind"], "about");
    assert!(!usages.to_string().contains(&hidden), "{usages}");
    assert!(!usages.to_string().contains("private"), "{usages}");

    // The list row carries the same count, so a screen need not call `usages` per row: one
    // visible link, the restricted one is not counted, and a metric nothing links to has 0.
    let (status, unused) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(json!({"spec": spec("used_nowhere")})),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{unused}");
    let (status, list) = w.call(&w.tom, "GET", LIST, LIST, None, &[]).await;
    assert_eq!(status, 200, "{list}");
    let count_of = |key: &str| {
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["key"] == key)
            .unwrap()["usage_count"]
            .clone()
    };
    assert_eq!(count_of(&key), 1, "{list}");
    assert_eq!(count_of(unused["key"].as_str().unwrap()), 0, "{list}");
    // An administrator who may see the restricted thread too is not given it by the count:
    // restricted means no ACL entry, and the count follows what the caller's usages list shows.
    let (status, usages) = w.call(&w.maya, "GET", template, &uri, None, &[]).await;
    assert_eq!(status, 200, "{usages}");
    let (status, list) = w.call(&w.maya, "GET", LIST, LIST, None, &[]).await;
    assert_eq!(status, 200, "{list}");
    let maya_count = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == key)
        .unwrap()["usage_count"]
        .as_u64()
        .unwrap();
    assert_eq!(maya_count, usages["items"].as_array().unwrap().len() as u64);
    // An unknown metric is a 404, not an empty list.
    let (status, _) = w
        .call(
            &w.tom,
            "GET",
            template,
            "/api/v1/analytics/catalog/metrics/MET-999/usages",
            None,
            &[],
        )
        .await;
    assert_eq!(status, 404);
}
