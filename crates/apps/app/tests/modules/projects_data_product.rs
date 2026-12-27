//! Projects in the data modules (ADR-0112, PJ7), the Product part: dashboards and saved insights
//! scoped by project, mutations decided against the target's project, cards and namespaces that
//! must agree with the project, the backfill job and the readiness report, with isolation off and
//! on. Needs `WRAPT_TEST_DATABASE_URL`.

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

    async fn dashboard(&self, slug: &str, namespace: &str, project: Option<&str>) -> (u16, Value) {
        self.dashboard_with(slug, namespace, project, json!([]))
            .await
    }

    async fn dashboard_with(
        &self,
        slug: &str,
        namespace: &str,
        project: Option<&str>,
        cards: Value,
    ) -> (u16, Value) {
        let uri = match project {
            Some(p) => format!("/api/v1/product/dashboards?project={p}"),
            None => "/api/v1/product/dashboards".to_owned(),
        };
        self.call(
            &self.maya,
            "POST",
            &uri,
            Some(
                json!({"slug": slug, "name": format!("Fictional {slug}"), "namespace": namespace,
                        "cards": cards}),
            ),
        )
        .await
    }

    async fn insight(&self, name: &str, namespace: &str, project: Option<&str>) -> (u16, Value) {
        let uri = match project {
            Some(p) => format!("/api/v1/product/insights?project={p}"),
            None => "/api/v1/product/insights".to_owned(),
        };
        self.call(
            &self.maya,
            "POST",
            &uri,
            Some(
                json!({"name": name, "kind": "funnel", "namespace": namespace,
                        "query": funnel(namespace)}),
            ),
        )
        .await
    }

    async fn property(&self, slug: &str, namespace: &str, project: &str) {
        let (status, body) = self
            .call(
                &self.maya,
                "POST",
                &format!("/api/v1/analytics/properties?project={project}"),
                Some(
                    json!({"slug": slug, "name": slug, "kind": "web", "namespace": namespace,
                            "hosts": [{"host": format!("{slug}.example")}]}),
                ),
            )
            .await;
        assert_eq!(status, 201, "{body}");
    }

    async fn project_of(&self, table: &str, key: &str, value: &str) -> Option<Uuid> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT project_id FROM product.{table} WHERE {key} = $1"
        )))
        .bind(value)
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
    }

    async fn dashboard_name(&self, slug: &str) -> String {
        sqlx::query_scalar("SELECT name FROM product.dashboard WHERE slug = $1")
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

fn funnel(namespace: &str) -> Value {
    json!({
        "kind": "funnel",
        "steps": [{"event": "signed_up"}, {"event": "repo_connected"}],
        "window": "30d", "unit": "account", "order": "ordered",
        "range": {"last": "30d"}, "namespace": namespace,
    })
}

fn names(list: &Value) -> Vec<String> {
    let mut names: Vec<String> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

async fn not_ready(w: &World) -> Vec<String> {
    let (status, body) = w
        .call(&w.maya, "POST", "/api/v1/projects:activateIsolation", None)
        .await;
    assert_eq!(status, 409, "{body}");
    body["not_ready"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["what"] == "product")
        .map(|n| n["reason"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn with_isolation_off_rows_are_stored_in_the_first_project_and_nothing_shows() {
    let w = world().await;
    let (status, made) = w.dashboard("main", "toucan", None).await;
    assert_eq!(status, 201, "{made}");
    assert!(
        made.get("project").is_none(),
        "the API answers as before: {made}"
    );
    assert_eq!(
        w.project_of("dashboard", "slug", "main").await,
        Some(DEFAULT_PROJECT_ID)
    );
    let (status, made) = w.insight("Funnel", "toucan", None).await;
    assert_eq!(status, 201, "{made}");
    assert!(made.get("project").is_none());
    assert_eq!(
        w.project_of("saved_insight", "name", "Funnel").await,
        Some(DEFAULT_PROJECT_ID)
    );
    // A `project` parameter is ignored while isolation is off (the legacy lists).
    let (_, list) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/product/dashboards?project=nowhere",
            None,
        )
        .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(list["items"][0].get("project").is_none());
    let (_, list) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/product/insights?project=nowhere",
            None,
        )
        .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn with_isolation_on_creates_resolve_the_project_and_lists_narrow() {
    let w = world().await;
    w.dashboard("legacy", "toucan", None).await;
    w.isolate().await;
    // A workspace admin reaches two projects: the project is required.
    let (status, body) = w.dashboard("one", "toucan", None).await;
    assert_eq!(status, 422, "{body}");
    let (status, made) = w.dashboard("one", "toucan", Some("halcyon")).await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["project"]["slug"], "halcyon");
    assert_eq!(
        w.project_of("dashboard", "slug", "one").await,
        Some(w.halcyon().await)
    );
    let (status, _) = w.insight("Halcyon funnel", "toucan", None).await;
    assert_eq!(status, 422);
    let (status, made) = w.insight("Halcyon funnel", "toucan", Some("halcyon")).await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["project"]["name"], "Halcyon");
    w.insight("Default funnel", "toucan", Some("default")).await;

    async fn list(w: &World, project: &str) -> Value {
        let uri = format!("/api/v1/product/dashboards?project={project}");
        w.call(&w.maya, "GET", &uri, None).await.1
    }
    let names_of = |l: &Value| -> Vec<String> {
        l["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["slug"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names_of(&list(&w, "halcyon").await), ["one"]);
    assert_eq!(names_of(&list(&w, "default").await), ["legacy"]);
    let mut all = names_of(&list(&w, "all").await);
    all.sort();
    assert_eq!(all, ["legacy", "one"]);
    let (_, l) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/product/insights?project=halcyon",
            None,
        )
        .await;
    assert_eq!(names(&l), ["Halcyon funnel"]);
    let (_, l) = w
        .call(&w.maya, "GET", "/api/v1/product/insights?project=all", None)
        .await;
    assert_eq!(names(&l), ["Default funnel", "Halcyon funnel"]);
    let (status, _) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/product/dashboards?project=nowhere",
            None,
        )
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_member_of_another_project_does_not_see_the_dashboard_or_insight() {
    let w = world().await;
    w.isolate().await;
    w.dashboard("site", "toucan", Some("halcyon")).await;
    w.dashboard("home", "toucan", Some("default")).await;
    let (_, made) = w.insight("Halcyon only", "toucan", Some("halcyon")).await;
    let id = made["id"].as_str().unwrap().to_owned();
    w.insight("Default only", "toucan", Some("default")).await;
    // Tom is a member of Default only.
    let (status, _) = w
        .call(&w.tom, "GET", "/api/v1/product/dashboards/home", None)
        .await;
    assert_eq!(status, 200);
    let (status, body) = w
        .call(&w.tom, "GET", "/api/v1/product/dashboards/site", None)
        .await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = w
        .call(
            &w.tom,
            "GET",
            &format!("/api/v1/product/insights/{id}"),
            None,
        )
        .await;
    assert_eq!(status, 404);
    let (_, list) = w
        .call(&w.tom, "GET", "/api/v1/product/dashboards", None)
        .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
    let (_, list) = w
        .call(&w.tom, "GET", "/api/v1/product/insights", None)
        .await;
    assert_eq!(names(&list), ["Default only"]);
}

#[tokio::test]
async fn a_denied_change_leaves_the_data_unchanged() {
    let w = world().await;
    w.isolate().await;
    w.dashboard("site", "toucan", Some("halcyon")).await;
    let (_, made) = w.insight("Halcyon only", "toucan", Some("halcyon")).await;
    let id = made["id"].as_str().unwrap().to_owned();
    // Tom does not reach Halcyon: not found, for every kind of change.
    let (status, _) = w
        .call(
            &w.tom,
            "PATCH",
            "/api/v1/product/dashboards/site",
            Some(json!({"name": "Hijacked"})),
        )
        .await;
    assert_eq!(status, 404);
    let (status, _) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/product/dashboards/site:archive",
            None,
        )
        .await;
    assert_eq!(status, 404);
    let (status, _) = w
        .call(
            &w.tom,
            "PATCH",
            &format!("/api/v1/product/insights/{id}"),
            Some(json!({"name": "Hijacked"})),
        )
        .await;
    assert_eq!(status, 404);
    let (status, _) = w
        .call(
            &w.tom,
            "POST",
            &format!("/api/v1/product/insights/{id}:archive"),
            None,
        )
        .await;
    assert_eq!(status, 404);
    assert_eq!(w.dashboard_name("site").await, "Fictional site");
    let archived: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM product.dashboard WHERE archived_at IS NOT NULL)
              + (SELECT count(*) FROM product.saved_insight WHERE archived_at IS NOT NULL)",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(archived, 0);

    // Module off in the project: not found for the admin, too.
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/projects/halcyon/modules/product:disable",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.t.app.platform.identity.evict_cached_all();
    let (status, _) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/product/dashboards/site",
            Some(json!({"name": "Off"})),
        )
        .await;
    assert_eq!(status, 404);
    assert_eq!(w.dashboard_name("site").await, "Fictional site");
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/projects/halcyon/modules/product:enable",
            None,
        )
        .await;
    assert_eq!(status, 200);
    w.t.app.platform.identity.evict_cached_all();

    // Archived project: 409 project.archived on changes; reading stays allowed.
    let (status, body) = w
        .call(&w.maya, "POST", "/api/v1/projects/halcyon:archive", None)
        .await;
    assert_eq!(status, 200, "{body}");
    w.t.app.platform.identity.evict_cached_all();
    let (status, body) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/product/dashboards/site",
            Some(json!({"name": "Late"})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    let (status, _) = w
        .call(
            &w.maya,
            "PATCH",
            &format!("/api/v1/product/insights/{id}"),
            Some(json!({"name": "Late"})),
        )
        .await;
    assert_eq!(status, 409);
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/product/dashboards/site:archive",
            None,
        )
        .await;
    assert_eq!(status, 409);
    assert_eq!(w.dashboard_name("site").await, "Fictional site");
    let (status, _) = w
        .call(&w.maya, "GET", "/api/v1/product/dashboards/site", None)
        .await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn cards_inherit_the_dashboard_project() {
    let w = world().await;
    w.isolate().await;
    let (_, mine) = w.insight("Mine", "toucan", Some("halcyon")).await;
    let (_, theirs) = w.insight("Theirs", "toucan", Some("default")).await;
    let card = |i: &Value| json!([{"kind": "insight", "insight_id": i["id"]}]);
    let (status, body) = w
        .dashboard_with("cross", "toucan", Some("halcyon"), card(&theirs))
        .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(
        body["errors"][0]["pointer"], "/cards/0/insight_id",
        "{body}"
    );
    let (status, body) = w
        .dashboard_with("same", "toucan", Some("halcyon"), card(&mine))
        .await;
    assert_eq!(status, 201, "{body}");
    // The same check on a patch: the dashboard keeps its cards when the new ones are refused.
    let (status, _) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/product/dashboards/same",
            Some(json!({"cards": card(&theirs)})),
        )
        .await;
    assert_eq!(status, 422);
    let (_, kept) = w
        .call(&w.maya, "GET", "/api/v1/product/dashboards/same", None)
        .await;
    assert_eq!(kept["cards"], card(&mine));
}

#[tokio::test]
async fn an_insight_or_dashboard_over_another_projects_namespace_is_refused() {
    let w = world().await;
    w.isolate().await;
    w.property("site", "site-ns", "halcyon").await;
    let (status, body) = w.insight("Cross", "site-ns", Some("default")).await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["errors"][0]["pointer"], "/namespace", "{body}");
    assert_eq!(
        body["errors"][0]["code"], "namespace_in_other_project",
        "{body}"
    );
    let (status, body) = w.dashboard("cross", "site-ns", Some("default")).await;
    assert_eq!(status, 422, "{body}");
    let count: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM product.dashboard) + (SELECT count(*) FROM product.saved_insight)",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(count, 0, "the refused creates wrote nothing");
    let (status, body) = w.insight("Own", "site-ns", Some("halcyon")).await;
    assert_eq!(status, 201, "{body}");
    // A patch to another project's namespace is refused too.
    w.dashboard("own", "toucan", Some("default")).await;
    let (status, _) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/product/dashboards/own",
            Some(json!({"namespace": "site-ns"})),
        )
        .await;
    assert_eq!(status, 422);
}

#[tokio::test]
async fn adoption_is_reported_after_the_backfill_job_only() {
    let w = world().await;
    // Rows written by the previous binary have no project (pre-contract shape: the job still
    // serves held tables and resumability, so the columns are nullable again for this test).
    for table in ["dashboard", "saved_insight"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE product.{table} ALTER COLUMN project_id DROP NOT NULL"
        )))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO product.dashboard (id, slug, name, namespace, owner_id, created_at, updated_at, created_by, updated_by)
         VALUES ($1, 'old', 'Old', 'toucan', $2, now(), now(), $2, $2)",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::parse_str("00000000-0000-7000-8000-000000000001").unwrap())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO product.saved_insight (id, name, kind, query, namespace, owner_id, created_at, updated_at, created_by, updated_by)
         VALUES ($1, 'Old', 'funnel', '{}', 'toucan', $2, now(), now(), $2, $2)",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::parse_str("00000000-0000-7000-8000-000000000001").unwrap())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before = not_ready(&w).await;
    assert_eq!(
        before.len(),
        1,
        "product is not ready before the job: {before:?}"
    );

    let p = &w.t.app.platform;
    let deps = wrapt_app::modules::product::deps(p);
    let cx = wrapt_core::Ctx::system("test", p.clock.clone());
    let report = wrapt_product::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    assert_eq!((report.dashboards, report.insights), (1, 1));
    // Idempotent: a second run writes nothing.
    let again = wrapt_product::run_project_backfill(&deps, &cx)
        .await
        .unwrap();
    assert_eq!(
        (again.dashboards, again.insights, again.entities),
        (0, 0, 0)
    );
    assert_eq!(
        w.project_of("dashboard", "slug", "old").await,
        Some(DEFAULT_PROJECT_ID)
    );
    let after = not_ready(&w).await;
    assert!(after.is_empty(), "adopted after the job: {after:?}");
}
