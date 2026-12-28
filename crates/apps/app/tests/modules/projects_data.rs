//! Projects in the data modules (ADR-0112, PJ7), the Analytics and Web part: properties,
//! annotations, the namespace owner, denied changes that leave data unchanged, stamped events,
//! the backfill job and the readiness reports, with isolation off and on. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_settings::GuardedWrite;
use wrapt_testkit::TestDb;

struct Browser {
    cookie: String,
    csrf: String,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    maya: Browser,
    tom: Browser,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    use wrapt_core::time::Clock;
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
    let app = http_app(&t);
    let maya = browser(&t, MAYA).await;
    let tom = browser(&t, TOM).await;
    World { t, app, maya, tom }
}

impl World {
    async fn call(
        &self,
        who: &Browser,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf)
                .header("idempotency-key", Uuid::now_v7().to_string());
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
        (status, body_json(response).await)
    }

    /// Switches project isolation on and creates the second project `halcyon`.
    async fn isolate(&self) {
        let platform = &self.t.app.platform;
        let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
        platform
            .settings
            .write_guarded(
                &cx,
                GuardedWrite::for_key("projects.isolation").unwrap(),
                json!(true),
            )
            .await
            .unwrap();
        platform.identity.evict_cached_all();
        let (status, body) = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/projects",
                Some(json!({"slug": "halcyon", "name": "Halcyon"})),
            )
            .await;
        assert_eq!(status, 201, "{body}");
    }

    async fn property(&self, slug: &str, namespace: &str, project: Option<&str>) -> (u16, Value) {
        let uri = match project {
            Some(p) => format!("/api/v1/analytics/properties?project={p}"),
            None => "/api/v1/analytics/properties".to_owned(),
        };
        self.call(
            &self.maya,
            "POST",
            &uri,
            Some(json!({
                "slug": slug, "name": format!("Fictional {slug}"), "kind": "web",
                "namespace": namespace, "hosts": [{"host": format!("{slug}.example")}],
            })),
        )
        .await
    }

    async fn project_of(&self, slug: &str) -> Option<Uuid> {
        sqlx::query_scalar("SELECT project_id FROM analytics.property WHERE slug = $1")
            .bind(slug)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn name_of(&self, slug: &str) -> String {
        sqlx::query_scalar("SELECT name FROM analytics.property WHERE slug = $1")
            .bind(slug)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn halcyon(&self) -> Uuid {
        sqlx::query_scalar("SELECT id FROM projects.project WHERE slug = 'halcyon'")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }
}

async fn annotation_count(w: &World, project: &str) -> usize {
    let uri = format!("/api/v1/analytics/annotations?project={project}");
    w.call(&w.maya, "GET", &uri, None).await.1["items"]
        .as_array()
        .unwrap()
        .len()
}

async fn not_ready(w: &World) -> Vec<(String, String)> {
    let (status, body) = w
        .call(&w.maya, "POST", "/api/v1/projects:activateIsolation", None)
        .await;
    assert_eq!(status, 409, "{body}");
    body["not_ready"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["what"] == "web")
        .map(|n| {
            (
                n["what"].as_str().unwrap().to_owned(),
                n["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn with_isolation_off_a_property_is_stored_in_the_first_project_and_nothing_shows() {
    let w = world().await;
    let (status, made) = w.property("shop", "shop", None).await;
    assert_eq!(status, 201, "{made}");
    assert!(
        made["property"].get("project").is_none(),
        "the API answers exactly as before: {made}"
    );
    assert_eq!(w.project_of("shop").await, Some(DEFAULT_PROJECT_ID));
    let (status, list) = w
        .call(&w.maya, "GET", "/api/v1/analytics/properties", None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(list["items"][0].get("project").is_none());
    // A `project` parameter is ignored while isolation is off (the legacy list).
    let (_, list) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/analytics/properties?project=nowhere",
            None,
        )
        .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn with_isolation_on_creates_resolve_the_project_and_lists_narrow() {
    let w = world().await;
    w.property("legacy", "legacy", None).await;
    w.isolate().await;
    // A workspace admin reaches two projects: the project is required.
    let (status, body) = w.property("one", "one", None).await;
    assert_eq!(status, 422, "{body}");
    let (status, made) = w.property("one", "one", Some("halcyon")).await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["property"]["project"]["slug"], "halcyon");
    assert_eq!(made["property"]["project"]["name"], "Halcyon");
    assert_eq!(w.project_of("one").await, Some(w.halcyon().await));
    let (_, made) = w.property("two", "two", Some("default")).await;
    assert_eq!(made["property"]["project"]["slug"], "default");

    let slugs = |list: &Value| -> Vec<String> {
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["slug"].as_str().unwrap().to_owned())
            .collect()
    };
    let (_, list) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/analytics/properties?project=halcyon",
            None,
        )
        .await;
    assert_eq!(slugs(&list), ["one"]);
    let (_, list) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/analytics/properties?project=default",
            None,
        )
        .await;
    assert_eq!(slugs(&list), ["legacy", "two"]);
    let (_, list) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/analytics/properties?project=all",
            None,
        )
        .await;
    assert_eq!(slugs(&list), ["legacy", "one", "two"]);
    let (status, _) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/analytics/properties?project=nowhere",
            None,
        )
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_namespace_belongs_to_one_project() {
    let w = world().await;
    w.isolate().await;
    let (status, _) = w.property("a", "shared", Some("default")).await;
    assert_eq!(status, 201);
    // The same project may add a property to its namespace.
    let (status, _) = w.property("b", "shared", Some("default")).await;
    assert_eq!(status, 201);
    let (status, body) = w.property("c", "shared", Some("halcyon")).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        body["reason"], "analytics.namespace_other_project",
        "{body}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics.property")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 2, "the refused create wrote nothing");
}

#[tokio::test]
async fn a_member_of_another_project_does_not_see_the_property_or_its_goals() {
    let w = world().await;
    w.isolate().await;
    w.property("site", "site", Some("halcyon")).await;
    w.property("home", "home", Some("default")).await;
    // Tom is a member of Default only.
    let (status, _) = w
        .call(&w.tom, "GET", "/api/v1/web/properties/home/goals", None)
        .await;
    assert_eq!(status, 200);
    let (status, body) = w
        .call(&w.tom, "GET", "/api/v1/web/properties/site/goals", None)
        .await;
    assert_eq!(status, 404, "{body}");
    let (status, body) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/web/properties/site/virtual-events",
            None,
        )
        .await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/web/properties/site/session-rebuilds",
            None,
        )
        .await;
    assert_eq!(status, 404);
    let (status, list) = w.call(&w.tom, "GET", "/api/v1/web/properties", None).await;
    assert_eq!(status, 200);
    let slugs: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["home"], "{list}");
}

#[tokio::test]
async fn a_change_in_an_archived_project_or_where_web_is_off_is_denied_and_changes_nothing() {
    let w = world().await;
    w.isolate().await;
    w.property("site", "site", Some("halcyon")).await;
    let goal = json!({"slug": "signup", "name": "Signup", "kind": "path",
                      "definition": {"pattern": "/signup"}});
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/web/properties/site/goals",
            Some(goal.clone()),
        )
        .await;
    assert_eq!(status, 201, "{body}");

    // Module off in the project: not found, nothing changes.
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/projects/halcyon/modules/web:disable",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.t.app.platform.identity.evict_cached_all();
    let (status, _) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/analytics/properties/site",
            Some(json!({"name": "Renamed while off"})),
        )
        .await;
    assert_eq!(status, 404);
    assert_eq!(w.name_of("site").await, "Fictional site");
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/projects/halcyon/modules/web:enable",
            None,
        )
        .await;
    assert_eq!(status, 200);
    w.t.app.platform.identity.evict_cached_all();

    // Archived: 409 project.archived on every kind of change.
    let (status, body) = w
        .call(&w.maya, "POST", "/api/v1/projects/halcyon:archive", None)
        .await;
    assert_eq!(status, 200, "{body}");
    w.t.app.platform.identity.evict_cached_all();
    let (status, body) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/analytics/properties/site",
            Some(json!({"name": "Renamed"})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(w.name_of("site").await, "Fictional site");
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/web/properties/site/goals",
            Some(json!({"slug": "other", "name": "Other", "kind": "path",
                        "definition": {"pattern": "/other"}})),
        )
        .await;
    assert_eq!(status, 409);
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/web/properties/site/goals/signup:archive",
            None,
        )
        .await;
    assert_eq!(status, 409);
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/properties/site:rotateBrowserKey",
            None,
        )
        .await;
    assert_eq!(status, 409);
    let goals: i64 = sqlx::query_scalar("SELECT count(*) FROM web.goal WHERE archived_at IS NULL")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(goals, 1, "the denied changes left the goal as it was");
    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics.browser_key")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(keys, 1);
    // Reading stays allowed.
    let (status, _) = w
        .call(&w.maya, "GET", "/api/v1/web/properties/site/goals", None)
        .await;
    assert_eq!(status, 200);
}

/// A site belongs to Web Analytics. An app also belongs to Product Analytics, whose setup creates
/// it, so it is there while either of the two is on in its project.
#[tokio::test]
async fn an_app_is_there_while_web_or_product_is_on_and_a_site_with_web_only() {
    let w = world().await;
    w.isolate().await;
    let create = async |slug: &str, kind: &str| {
        w.call(
            &w.maya,
            "POST",
            "/api/v1/analytics/properties?project=halcyon",
            Some(json!({
                "slug": slug, "name": format!("Fictional {slug}"), "kind": kind,
                "hosts": [{"host": format!("{slug}.example")}],
            })),
        )
        .await
    };
    let switch = async |plugin: &str, to: &str| {
        let uri = format!("/api/v1/projects/halcyon/modules/{plugin}:{to}");
        let (status, body) = w.call(&w.maya, "POST", &uri, None).await;
        assert_eq!(status, 200, "{body}");
        w.t.app.platform.identity.evict_cached_all();
    };
    let listed = async || {
        let uri = "/api/v1/analytics/properties?project=halcyon";
        let (status, body) = w.call(&w.maya, "GET", uri, None).await;
        let slugs: Vec<String> = body["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| p["slug"].as_str().unwrap().to_owned())
            .collect();
        (status, slugs)
    };
    let one = async |method: &str, rest: &str, body: Option<Value>| {
        let uri = format!("/api/v1/analytics/properties/{rest}");
        w.call(&w.maya, method, &uri, body).await.0
    };
    assert_eq!(create("site", "web").await.0, 201);
    assert_eq!(create("app", "app").await.0, 201);

    // Web off, Product on: everything the setup of Product does works, and nothing of Web's.
    switch("web", "disable").await;
    assert_eq!(listed().await, (200, vec!["app".to_owned()]));
    assert_eq!(create("second", "app").await.0, 201);
    assert_eq!(create("api", "server").await.0, 201);
    let (status, body) = create("other", "web").await;
    assert_eq!(
        (status, body["reason"].as_str()),
        (404, Some("project_module_disabled")),
        "{body}"
    );
    let rename = || Some(json!({"name": "Renamed"}));
    let policy = || Some(json!({"default_mode": "consent_required", "modes": {}}));
    assert_eq!(one("GET", "app", None).await, 200);
    assert_eq!(one("PATCH", "app", rename()).await, 200);
    assert_eq!(one("POST", "app/consent-policies", policy()).await, 201);
    let label = || Some(json!({"label": "another"}));
    assert_eq!(one("POST", "app/write-keys", label()).await, 201);
    assert_eq!(one("GET", "site", None).await, 404);
    assert_eq!(one("PATCH", "site", rename()).await, 404);
    assert_eq!(one("POST", "site/write-keys", label()).await, 404);
    // The reports of Web stay off, for an app too.
    let goals = "/api/v1/web/properties/app/goals";
    assert_eq!(w.call(&w.maya, "GET", goals, None).await.0, 404);

    // Both off: nothing is there.
    switch("product", "disable").await;
    assert_eq!(listed().await.0, 404);
    assert_eq!(create("third", "app").await.0, 404);
    assert_eq!(one("GET", "app", None).await, 404);
    assert_eq!(one("PATCH", "app", rename()).await, 404);

    // Web on, Product off: as it has always been.
    switch("web", "enable").await;
    assert_eq!(listed().await.1.len(), 4);
    assert_eq!(one("PATCH", "app", rename()).await, 200);
    assert_eq!(one("PATCH", "site", rename()).await, 200);
}

#[tokio::test]
async fn annotations_take_the_request_project_and_the_namespace_must_match() {
    let w = world().await;
    w.isolate().await;
    w.property("site", "site-ns", Some("halcyon")).await;
    w.property("home", "home-ns", Some("default")).await;
    let body = |namespace: Option<&str>| {
        json!({"kind": "release", "at": "2026-11-01T10:00:00Z", "label": "Fictional release",
               "namespace": namespace})
    };
    let (status, made) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/annotations?project=halcyon",
            Some(body(Some("site-ns"))),
        )
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["project"]["slug"], "halcyon");
    let (status, refused) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/annotations?project=halcyon",
            Some(body(Some("home-ns"))),
        )
        .await;
    assert_eq!(status, 422, "{refused}");
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/annotations?project=default",
            Some(body(None)),
        )
        .await;
    assert_eq!(status, 201);
    assert_eq!(annotation_count(&w, "halcyon").await, 1);
    assert_eq!(annotation_count(&w, "default").await, 1);
    assert_eq!(annotation_count(&w, "all").await, 2);
    // The entity of the annotation is registered in its project.
    let id = made["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(project, Some(w.halcyon().await));
    // Tom, a member of Default only, does not see the other project's annotation.
    let (status, _) = w
        .call(
            &w.tom,
            "GET",
            &format!("/api/v1/analytics/annotations/{id}"),
            None,
        )
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn events_carry_the_owning_project_in_their_snapshot() {
    let w = world().await;
    w.isolate().await;
    w.property("site", "site-ns", Some("halcyon")).await;
    w.call(
        &w.maya,
        "POST",
        "/api/v1/web/properties/site/goals",
        Some(json!({"slug": "signup", "name": "Signup", "kind": "path",
                    "definition": {"pattern": "/signup"}})),
    )
    .await;
    let halcyon = w.halcyon().await;
    let outbox: Vec<Value> =
        sqlx::query_scalar("SELECT acl::jsonb FROM events.outbox WHERE type = 'web.goal.created'")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(
        outbox[0]["project_id"],
        json!(halcyon.to_string()),
        "the event carries the owning project: {outbox:?}"
    );
}

#[tokio::test]
async fn adoption_is_reported_after_the_backfill_job_only() {
    let w = world().await;
    // Pre-contract shape: the job still serves held tables and resumability, so the columns
    // are nullable again for this test.
    for table in ["property", "annotation"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE analytics.{table} ALTER COLUMN project_id DROP NOT NULL"
        )))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    // Rows written by the previous binary have no project.
    sqlx::query(
        "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, version, created_at, updated_at)
         VALUES ('old', 'Old', 'web', 'old', 'UTC', 1, now(), now())",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO analytics.annotation (id, namespace, kind, at, label, source, origin, dedupe_key, created_at)
         VALUES ($1, 'old', 'release', now(), 'Old release', 'auto', 'app_version', 'app_version:old:1', now())",
    )
    .bind(Uuid::now_v7())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before = not_ready(&w).await;
    // `analytics` is not switchable, so the gate lists `web`, which reports through the properties.
    assert_eq!(
        before.len(),
        1,
        "web is not ready before the job: {before:?}"
    );

    let p = &w.t.app.platform;
    let deps = wrapt_analytics::AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: wrapt_jobs::LateJobs::new(),
    };
    let cx = wrapt_core::Ctx::system("test", p.clock.clone());
    let report = wrapt_analytics::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    assert_eq!((report.properties, report.annotations), (1, 1));
    // Idempotent: a second run writes nothing.
    let again = wrapt_analytics::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    assert_eq!(
        (again.properties, again.annotations, again.entities),
        (0, 0, 0)
    );
    assert_eq!(w.project_of("old").await, Some(DEFAULT_PROJECT_ID));
    let after = not_ready(&w).await;
    assert!(after.is_empty(), "adopted after the job: {after:?}");
}
