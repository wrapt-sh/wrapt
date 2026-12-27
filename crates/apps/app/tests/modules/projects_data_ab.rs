//! Projects in the data modules (ADR-0112, PJ7), the A/B tests part: experiments, flags and layers
//! scoped by project, changes decided against the target's project, property and origin-task
//! agreement, stamped events, SDK delivery by client key, the backfill job and the readiness
//! report, with isolation off and on. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, body_text, build_on, config,
    grant_platform_roles, http_app_with_extensions, load_fixture_people, send,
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
    let cx = wrapt_core::Ctx::system("ab.projects.tests", t.clock.clone());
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

    /// A task of Maya's (the origin of an experiment): its key and graph id. Its graph entity is
    /// given a project with [`Self::assign`], as Tasks does once it adopts projects.
    async fn task(&self) -> (String, Uuid) {
        let (status, made) = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/tasks",
                Some(json!({"title": "Test the pricing page"})),
            )
            .await;
        assert_eq!(status, 201, "{made}");
        (
            made["key"].as_str().unwrap().to_owned(),
            made["id"].as_str().unwrap().parse().unwrap(),
        )
    }

    async fn assign(&self, entity: Uuid, project: Uuid) {
        sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
            .bind(entity)
            .bind(project)
            .execute(self.t.test.admin())
            .await
            .unwrap();
    }

    async fn experiment(&self, task: &str, project: Option<&str>, extra: Value) -> (u16, Value) {
        let uri = match project {
            Some(p) => format!("/api/v1/ab?project={p}"),
            None => "/api/v1/ab".to_owned(),
        };
        let mut body = json!({"title": "Annual plan first",
                              "hypothesis": "If annual first then more upgrades.",
                              "origin_task": task, "surface": "web"});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            body[k] = v;
        }
        self.call(&self.maya, "POST", &uri, Some(body)).await
    }

    async fn flag(&self, key: &str, project: Option<&str>) -> (u16, Value) {
        let uri = match project {
            Some(p) => format!("/api/v1/ab/flags?project={p}"),
            None => "/api/v1/ab/flags".to_owned(),
        };
        self.call(
            &self.maya,
            "POST",
            &uri,
            Some(
                json!({"key": key, "description": "Fictional flag", "flag_type": "boolean",
                        "default_value": false, "browser_visible": true}),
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

    async fn public(&self, uri: &str) -> (u16, String) {
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        (status, body_text(response).await)
    }

    /// The project column of an experiment (`AB-n`), a flag (`FF-n`) or a layer (its key).
    async fn project_of(&self, key: &str) -> Option<Uuid> {
        let sql = if key.starts_with("AB-") {
            "SELECT project_id FROM experiments.experiment WHERE 'AB-' || number = $1"
        } else if key.starts_with("FF-") {
            "SELECT project_id FROM experiments.flag WHERE 'FF-' || number = $1"
        } else {
            "SELECT project_id FROM experiments.layer WHERE key = $1"
        };
        sqlx::query_scalar(sql)
            .bind(key)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn text(&self, sql: &'static str, key: &str) -> String {
        sqlx::query_scalar(sql)
            .bind(key)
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

fn keys(list: &Value) -> Vec<String> {
    let mut keys: Vec<String> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    keys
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
        .filter(|n| n["what"] == "ab")
        .map(|n| n["reason"].as_str().unwrap().to_owned())
        .collect()
}

const USER: &str = "00000000-0000-7000-8000-000000000001";

/// Two tasks, one per project, and the isolation switched on: returns the keys.
async fn two_projects(w: &World) -> (String, String) {
    let (task_d, id_d) = w.task().await;
    let (task_h, id_h) = w.task().await;
    w.isolate().await;
    w.assign(id_d, DEFAULT_PROJECT_ID).await;
    w.assign(id_h, w.halcyon().await).await;
    (task_d, task_h)
}

#[tokio::test]
async fn with_isolation_off_rows_are_stored_in_the_first_project_and_nothing_shows() {
    let w = world().await;
    let (task, _) = w.task().await;
    let (status, made) = w.experiment(&task, None, json!({})).await;
    assert_eq!(status, 201, "{made}");
    assert!(
        made.get("project").is_none(),
        "the API answers as before: {made}"
    );
    let (status, flag) = w.flag("pricing-default", None).await;
    assert_eq!(status, 201, "{flag}");
    assert!(flag.get("project").is_none());
    w.property("shop", "shop", "default").await;
    let (status, layer) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/ab/layers",
            Some(json!({"key": "pricing-layer", "property": "shop"})),
        )
        .await;
    assert_eq!(status, 201, "{layer}");
    assert!(layer.get("project").is_none());
    for key in ["AB-1", "FF-1", "pricing-layer"] {
        assert_eq!(w.project_of(key).await, Some(DEFAULT_PROJECT_ID), "{key}");
    }
    // A `project` parameter is ignored while isolation is off (the legacy lists).
    for uri in [
        "/api/v1/ab?project=nowhere",
        "/api/v1/ab/flags?project=nowhere",
        "/api/v1/ab/layers?project=nowhere",
    ] {
        let (status, list) = w.call(&w.maya, "GET", uri, None).await;
        assert_eq!(status, 200, "{uri}: {list}");
        assert_eq!(list["items"].as_array().unwrap().len(), 1, "{uri}");
        assert!(list["items"][0].get("project").is_none(), "{uri}");
    }
}

#[tokio::test]
async fn with_isolation_on_creates_resolve_the_project_and_lists_narrow() {
    let w = world().await;
    let (task_d, task_h) = two_projects(&w).await;
    // A workspace admin reaches two projects: the project is required.
    let (status, body) = w.experiment(&task_d, None, json!({})).await;
    assert_eq!(status, 422, "{body}");
    let (status, body) = w.flag("needs-project", None).await;
    assert_eq!(status, 422, "{body}");
    let (status, made) = w.experiment(&task_h, Some("halcyon"), json!({})).await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["project"]["slug"], "halcyon");
    assert_eq!(w.project_of("AB-1").await, Some(w.halcyon().await));
    let (status, made) = w
        .experiment(&task_d, Some("default"), json!({"title": "Default test"}))
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["project"]["slug"], "default");
    let (_, flag) = w.flag("halcyon-flag", Some("halcyon")).await;
    assert_eq!(flag["project"]["name"], "Halcyon");
    w.flag("default-flag", Some("default")).await;
    // The graph entity carries the project, too.
    let entity: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM graph.entity WHERE module = 'ab' ORDER BY id LIMIT 1",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert!(entity.is_some(), "registered in the project");

    let (_, l) = w
        .call(&w.maya, "GET", "/api/v1/ab?project=halcyon", None)
        .await;
    assert_eq!(keys(&l), ["AB-1"]);
    let (_, l) = w
        .call(&w.maya, "GET", "/api/v1/ab?project=default", None)
        .await;
    assert_eq!(keys(&l), ["AB-2"]);
    let (_, l) = w.call(&w.maya, "GET", "/api/v1/ab?project=all", None).await;
    assert_eq!(keys(&l), ["AB-1", "AB-2"]);
    let (_, l) = w
        .call(&w.maya, "GET", "/api/v1/ab/flags?project=halcyon", None)
        .await;
    assert_eq!(keys(&l), ["FF-1"]);
    let (_, l) = w
        .call(&w.maya, "GET", "/api/v1/ab/flags?project=all", None)
        .await;
    assert_eq!(keys(&l), ["FF-1", "FF-2"]);
    let (status, _) = w
        .call(&w.maya, "GET", "/api/v1/ab?project=nowhere", None)
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_member_of_another_project_does_not_see_the_experiment_flag_or_results() {
    let w = world().await;
    let (task_d, task_h) = two_projects(&w).await;
    w.experiment(&task_h, Some("halcyon"), json!({})).await;
    w.experiment(&task_d, Some("default"), json!({})).await;
    w.flag("halcyon-flag", Some("halcyon")).await;
    w.flag("default-flag", Some("default")).await;
    // Tom is a member of Default only.
    for (uri, ok) in [
        ("/api/v1/ab/AB-2", 200),
        ("/api/v1/ab/AB-1", 404),
        ("/api/v1/ab/AB-1/results", 404),
        ("/api/v1/ab/AB-1/checklist", 404),
        ("/api/v1/ab/flags/FF-2", 200),
        ("/api/v1/ab/flags/FF-1", 404),
        ("/api/v1/ab/flags/halcyon-flag", 404),
        ("/api/v1/ab/flags/FF-1/changes", 404),
    ] {
        let (status, body) = w.call(&w.tom, "GET", uri, None).await;
        assert_eq!(status, ok, "{uri}: {body}");
    }
    let (_, list) = w.call(&w.tom, "GET", "/api/v1/ab", None).await;
    assert_eq!(keys(&list), ["AB-2"], "{list}");
    let (_, list) = w.call(&w.tom, "GET", "/api/v1/ab/flags", None).await;
    assert_eq!(keys(&list), ["FF-2"], "{list}");
}

#[tokio::test]
async fn a_denied_change_leaves_the_data_unchanged() {
    let w = world().await;
    let (_, task_h) = two_projects(&w).await;
    w.experiment(&task_h, Some("halcyon"), json!({})).await;
    w.flag("halcyon-flag", Some("halcyon")).await;
    async fn title(w: &World) -> String {
        w.text(
            "SELECT title FROM experiments.experiment WHERE 'AB-' || number = $1",
            "AB-1",
        )
        .await
    }
    async fn flag_description(w: &World) -> String {
        w.text(
            "SELECT description FROM experiments.flag WHERE 'FF-' || number = $1",
            "FF-1",
        )
        .await
    }

    // Tom does not reach Halcyon: not found, for every kind of change.
    let changes: [(&str, &str, Option<Value>); 8] = [
        (
            "PATCH",
            "/api/v1/ab/AB-1",
            Some(json!({"title": "Hijacked"})),
        ),
        ("POST", "/api/v1/ab/AB-1:submit", None),
        ("POST", "/api/v1/ab/AB-1:start", None),
        (
            "POST",
            "/api/v1/ab/AB-1:stop",
            Some(json!({"reason": "business"})),
        ),
        ("POST", "/api/v1/ab/AB-1:archive", Some(json!({}))),
        (
            "PATCH",
            "/api/v1/ab/flags/FF-1",
            Some(json!({"description": "Hijacked"})),
        ),
        (
            "PATCH",
            "/api/v1/ab/flags/FF-1/rules/production",
            Some(json!({"rules": [{"kind": "force", "value": true}]})),
        ),
        (
            "POST",
            "/api/v1/ab/flags/FF-1:kill",
            Some(json!({"environment": "production", "reason": "Because"})),
        ),
    ];
    for (method, uri, body) in &changes {
        let (status, response) = w.call(&w.tom, method, uri, body.clone()).await;
        // The kill switch answers `403` to a caller who may not kill at all, before it looks at
        // any flag (so nothing about Halcyon's flag is confirmed); every other change is `404`.
        let expected = if uri.ends_with(":kill") { 403 } else { 404 };
        assert_eq!(status, expected, "{method} {uri}: {response}");
    }
    assert_eq!(title(&w).await, "Annual plan first");
    assert_eq!(flag_description(&w).await, "Fictional flag");
    let touched: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM experiments.flag_change) + (SELECT count(*) FROM experiments.experiment WHERE status <> 'draft' OR version <> 1) + (SELECT count(*) FROM experiments.flag WHERE version <> 1)",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(touched, 0, "the denied changes wrote nothing");

    // Module off in the project: not found for the admin, too.
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/projects/halcyon/modules/ab:disable",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.t.app.platform.identity.evict_cached_all();
    let (status, _) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/ab/AB-1",
            Some(json!({"title": "Off"})),
        )
        .await;
    assert_eq!(status, 404);
    let (status, _) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/ab/flags/FF-1",
            Some(json!({"description": "Off"})),
        )
        .await;
    assert_eq!(status, 404);
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/projects/halcyon/modules/ab:enable",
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
    for (method, uri, body) in [
        ("PATCH", "/api/v1/ab/AB-1", Some(json!({"title": "Late"}))),
        ("POST", "/api/v1/ab/AB-1:submit", None),
        (
            "PATCH",
            "/api/v1/ab/flags/FF-1",
            Some(json!({"description": "Late"})),
        ),
        (
            "POST",
            "/api/v1/ab/flags/FF-1:kill",
            Some(json!({"environment": "production", "reason": "Late"})),
        ),
    ] {
        let (status, response) = w.call(&w.maya, method, uri, body).await;
        assert_eq!(status, 409, "{method} {uri}: {response}");
    }
    let (status, _) = w.flag("late-flag", Some("halcyon")).await;
    assert_eq!(status, 409);
    assert_eq!(title(&w).await, "Annual plan first");
    assert_eq!(flag_description(&w).await, "Fictional flag");
    let (status, _) = w.call(&w.maya, "GET", "/api/v1/ab/AB-1", None).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn the_property_and_the_origin_task_must_belong_to_the_experiments_project() {
    let w = world().await;
    let (task_d, task_h) = two_projects(&w).await;
    w.property("site", "site-ns", "halcyon").await;
    w.property("home", "home-ns", "default").await;
    let (status, body) = w
        .experiment(&task_h, Some("default"), json!({"property": "home"}))
        .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["errors"][0]["pointer"], "/origin_task", "{body}");
    assert_eq!(
        body["errors"][0]["code"], "ab.task_in_other_project",
        "{body}"
    );
    let (status, body) = w
        .experiment(&task_d, Some("default"), json!({"property": "site"}))
        .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["errors"][0]["pointer"], "/property", "{body}");
    assert_eq!(
        body["errors"][0]["code"], "ab.property_in_other_project",
        "{body}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM experiments.experiment")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0, "the refused creates wrote nothing");
    let (status, made) = w
        .experiment(&task_d, Some("default"), json!({"property": "home"}))
        .await;
    assert_eq!(status, 201, "{made}");
    // A layer over another project's property is refused the same way.
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/ab/layers?project=default",
            Some(json!({"key": "cross-layer", "property": "site"})),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(
        body["errors"][0]["code"], "ab.property_in_other_project",
        "{body}"
    );
    let (status, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/ab/layers?project=halcyon",
            Some(json!({"key": "own-layer", "property": "site"})),
        )
        .await;
    assert_eq!(status, 201);
    // Another project's layer cannot take the experiment's slot.
    let (status, body) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/ab/AB-1",
            Some(json!({"layer": {"layer": "own-layer", "start": 0.0, "end": 0.5}})),
        )
        .await;
    assert_eq!(status, 422, "{body}");
}

#[tokio::test]
async fn sdk_evaluation_by_client_key_works_for_both_projects() {
    let w = world().await;
    w.isolate().await;
    let mut clients = Vec::new();
    for (project, property, flag) in [
        ("default", "home", "default-flag"),
        ("halcyon", "site", "halcyon-flag"),
    ] {
        w.property(property, &format!("{property}-ns"), project)
            .await;
        let (status, body) = w.flag(flag, Some(project)).await;
        assert_eq!(status, 201, "{body}");
        for kind in ["browser", "server"] {
            let (status, client) = w
                .call(
                    &w.maya,
                    "POST",
                    "/api/v1/ab/sdk-clients",
                    Some(json!({"property": property, "environment": "production", "kind": kind})),
                )
                .await;
            assert_eq!(status, 201, "{client}");
            clients.push((client["client_key"].as_str().unwrap().to_owned(), flag));
        }
    }
    for (client, flag) in &clients {
        let (status, payload) = w.public(&format!("/flags/v1/{client}.json")).await;
        assert_eq!(status, 200, "{client}: {payload}");
        assert!(
            payload.contains(flag),
            "the payload of {client} carries {flag}: {payload}"
        );
        // A client of one project never receives the other project's flags.
        for other in ["default-flag", "halcyon-flag"] {
            assert!(
                other == *flag || !payload.contains(other),
                "the payload of {client} leaks {other}: {payload}"
            );
        }
    }
    // Tom (Default only) cannot create a client for Halcyon's property.
    let (status, _) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab/sdk-clients",
            Some(json!({"property": "site", "environment": "staging", "kind": "browser"})),
        )
        .await;
    assert_eq!(status, 422);
}

/// Server keys and audiences hang off a property: a list with no `property` filter must still
/// narrow to the properties of the caller's projects.
#[tokio::test]
async fn unfiltered_client_and_audience_lists_hide_other_projects_properties() {
    let w = world().await;
    w.isolate().await;
    let mut own_keys = Vec::new();
    let mut foreign_keys = Vec::new();
    for (project, property) in [("default", "home"), ("halcyon", "site")] {
        w.property(property, &format!("{property}-ns"), project)
            .await;
        let (status, client) = w
            .call(
                &w.maya,
                "POST",
                "/api/v1/ab/sdk-clients",
                Some(json!({"property": property, "environment": "production", "kind": "server"})),
            )
            .await;
        assert_eq!(status, 201, "{client}");
        let key = client["client_key"].as_str().unwrap().to_owned();
        if project == "default" {
            own_keys.push(key);
        } else {
            foreign_keys.push(key);
        }
        let (status, body) = w
            .call(
                &w.maya,
                "POST",
                "/api/v1/ab/audiences",
                Some(
                    json!({"name": format!("{property}-audience"), "property": property,
                            "condition": {}}),
                ),
            )
            .await;
        assert_eq!(status, 201, "{body}");
    }
    // Tom is a member of Default only.
    let (status, clients) = w.call(&w.tom, "GET", "/api/v1/ab/sdk-clients", None).await;
    assert_eq!(status, 200, "{clients}");
    let listed: Vec<String> = clients["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["client_key"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, own_keys, "{clients}");
    let (status, audiences) = w.call(&w.tom, "GET", "/api/v1/ab/audiences", None).await;
    assert_eq!(status, 200, "{audiences}");
    let names: Vec<&str> = audiences["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["home-audience"], "{audiences}");
    // The properties' own catalogues are refused for the foreign property too.
    for uri in [
        "/api/v1/ab/sdk-clients?property=site",
        "/api/v1/ab/audiences?property=site",
        "/api/v1/ab/attributes?property=site",
        "/api/v1/ab/layers?property=site",
    ] {
        let (status, body) = w.call(&w.tom, "GET", uri, None).await;
        assert_eq!(status, 422, "{uri}: {body}");
    }
    let (status, attributes) = w
        .call(&w.tom, "GET", "/api/v1/ab/attributes?property=home", None)
        .await;
    assert_eq!(status, 200, "{attributes}");
    let _ = foreign_keys;
}

#[tokio::test]
async fn events_carry_the_owning_project_in_their_snapshot() {
    let w = world().await;
    let (_, task_h) = two_projects(&w).await;
    w.experiment(&task_h, Some("halcyon"), json!({})).await;
    w.flag("halcyon-flag", Some("halcyon")).await;
    let halcyon = w.halcyon().await;
    for event in ["ab.experiment.created", "ab.flag.created"] {
        let outbox: Vec<Value> =
            sqlx::query_scalar("SELECT acl::jsonb FROM events.outbox WHERE type = $1")
                .bind(event)
                .fetch_all(w.t.test.admin())
                .await
                .unwrap();
        assert_eq!(outbox.len(), 1, "{event}");
        assert_eq!(
            outbox[0]["project_id"],
            json!(halcyon.to_string()),
            "the event carries the owning project: {outbox:?}"
        );
    }
    // After delivery the activity rows keep the project, so Default's members do not read them.
    let report = wrapt_testkit::events::drain(&w.t.app.platform.events, &w.t.app.platform.db)
        .await
        .unwrap();
    assert!(report.blocked.is_empty(), "{report:?}");
    let projects: Vec<Option<Uuid>> = sqlx::query_scalar(
        "SELECT project_id FROM events.activity WHERE subject_ref IN ('AB-1', 'FF-1')",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert!(!projects.is_empty());
    assert!(projects.iter().all(|p| *p == Some(halcyon)), "{projects:?}");
}

#[tokio::test]
async fn adoption_is_reported_after_the_backfill_job_only() {
    let w = world().await;
    let user = Uuid::parse_str(USER).unwrap();
    // Pre-contract shape: the job still serves held tables and resumability, so the columns
    // are nullable again for this test.
    for table in ["flag", "layer"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE experiments.{table} ALTER COLUMN project_id DROP NOT NULL"
        )))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    }
    // Rows written by the previous binary have no project.
    sqlx::query(
        "INSERT INTO experiments.flag (id, number, key, type, default_value, created_by, updated_by, created_via, updated_via)
         VALUES ($1, 77, 'old-flag', 'boolean', 'false'::jsonb, $2, $2, '{}', '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(user)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO experiments.layer (id, key, salt, property_id) VALUES ($1, 'old-layer', '0123456789abcdef', 1)",
    )
    .bind(Uuid::now_v7())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before = not_ready(&w).await;
    assert_eq!(
        before.len(),
        1,
        "ab is not ready before the job: {before:?}"
    );

    let p = &w.t.app.platform;
    let deps = wrapt_app::modules::ab::deps(p);
    let cx = wrapt_core::Ctx::system("test", p.clock.clone());
    let report = wrapt_ab::run_project_backfill(&deps, &cx).await.unwrap();
    assert_eq!((report.experiments, report.flags, report.layers), (0, 1, 1));
    // Idempotent: a second run writes nothing.
    let again = wrapt_ab::run_project_backfill(&deps, &cx).await.unwrap();
    assert_eq!(
        (again.experiments, again.flags, again.layers, again.entities),
        (0, 0, 0, 0)
    );
    assert_eq!(w.project_of("FF-77").await, Some(DEFAULT_PROJECT_ID));
    assert_eq!(w.project_of("old-layer").await, Some(DEFAULT_PROJECT_ID));
    let after = not_ready(&w).await;
    assert!(after.is_empty(), "adopted after the job: {after:?}");
}
