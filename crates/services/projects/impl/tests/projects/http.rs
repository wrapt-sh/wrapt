//! The projects REST API through the layered stack (PJ1a T6): the real handlers over the real
//! service and database. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::{Value, json};
use support::{IVY, MAYA, TOM, World, ZOE};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

struct Reply {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
    fn module_code(&self) -> &str {
        self.body["module_code"].as_str().unwrap_or("")
    }
    fn etag(&self) -> String {
        self.headers
            .get("etag")
            .expect("etag")
            .to_str()
            .unwrap()
            .to_owned()
    }
}

struct Api {
    app: HttpApp,
}

fn token(user: UserId) -> String {
    format!("tok-{}", user.as_uuid())
}

fn authed(p: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(p),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: Some("csrf-fictional".to_owned()),
    }
}

impl Api {
    fn new(w: &World, idempotency: bool) -> Self {
        let parts = wrapt_projects::routes(Arc::new(w.projects.clone()))
            .split()
            .unwrap();
        let doc = openapi::finish(parts.openapi);
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let now = wrapt_core::time::Clock::now(w.clock.as_ref());
        let mut auth = StaticAuthenticator::new();
        for (user, role) in [
            (MAYA, Role::Admin),
            (TOM, Role::Member),
            (ZOE, Role::Member),
            (IVY, Role::Guest),
        ] {
            let p = Principal::new(user, role, PrincipalKind::Session).with_auth_time(now);
            auth = auth.with_token(token(user), authed(p));
        }
        auth = auth.with_token(
            "agent",
            authed(Principal::new(MAYA, Role::Admin, PrincipalKind::Agent)),
        );
        let mut cx = HttpContext::new(
            HttpConfig::new("https://wrapt.example"),
            Arc::new(auth),
            w.clock.clone(),
        );
        if idempotency {
            cx = cx.with_idempotency(w.db.clone(), None);
        }
        Self {
            app: layers::apply(router, &parts.routes, Arc::new(cx)),
        }
    }

    async fn call(
        &self,
        who: &str,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {who}"))
            .header("x-csrf-token", "csrf-fictional")
            .header(header::ORIGIN, "https://wrapt.example");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let res = tower::ServiceExt::oneshot(self.app.clone(), req)
            .await
            .unwrap();
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        Reply {
            status,
            headers,
            body,
        }
    }

    async fn get(&self, who: &str, uri: &str) -> Reply {
        self.call(who, "GET", uri, &[], None).await
    }
    async fn post(&self, who: &str, uri: &str, body: Option<Value>) -> Reply {
        self.call(who, "POST", uri, &[], body).await
    }
}

fn maya() -> String {
    token(MAYA)
}
fn tom() -> String {
    token(TOM)
}

async fn ready_world() -> (World, Api) {
    let w = World::with(&[], true).await;
    let users = wrapt_projects::IdentityUsers::new(w.identity.clone(), w.clock.clone());
    w.projects
        .ensure_default_members(&w.system(), &users)
        .await
        .unwrap();
    let api = Api::new(&w, false);
    (w, api)
}

async fn isolated_world() -> (World, Api) {
    let (w, api) = ready_world().await;
    w.force_isolation().await;
    (w, api)
}

#[tokio::test]
async fn lists_the_callers_projects_and_all_for_admins() {
    let (_w, api) = ready_world().await;
    let r = api.get(&tom(), "/api/v1/projects").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["items"][0]["project"]["slug"], "default");
    assert_eq!(r.body["items"][0]["role"], "member");
    assert_eq!(r.body["items"][0]["modules_off"], json!([]));
    let r = api.get(&tom(), "/api/v1/projects?scope=all").await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
    let r = api.get(&maya(), "/api/v1/projects?scope=all").await;
    assert_eq!(r.status, 200);
    let r = api.get(&maya(), "/api/v1/projects?scope=none").await;
    assert_eq!((r.status, r.code()), (422, "validation_failed"));
}

#[tokio::test]
async fn reads_by_slug_or_id_with_an_etag_and_follows_old_slugs() {
    let (_w, api) = ready_world().await;
    let r = api.get(&tom(), "/api/v1/projects/default").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.etag(), "\"1\"");
    assert_eq!(r.body["name"], "Default");
    let by_id = api
        .get(&tom(), &format!("/api/v1/projects/{DEFAULT_PROJECT_ID}"))
        .await;
    assert_eq!(by_id.body, r.body);
    // Revalidation.
    let cached = api
        .call(
            &tom(),
            "GET",
            "/api/v1/projects/default",
            &[("if-none-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(cached.status, 304);
    // Unknown and malformed are the same 404.
    let r = api.get(&tom(), "/api/v1/projects/nope").await;
    assert_eq!((r.status, r.code()), (404, "not_found"));
    // Rename keeps the old link working.
    let r = api
        .call(
            &maya(),
            "PATCH",
            "/api/v1/projects/default",
            &[("if-match", "\"1\"")],
            Some(json!({"slug": "main"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.etag(), "\"2\"");
    let old = api.get(&tom(), "/api/v1/projects/default").await;
    assert_eq!(old.status, 200);
    assert_eq!(old.body["slug"], "main");
}

#[tokio::test]
async fn patch_needs_a_fresh_version_and_there_is_no_put() {
    let (_w, api) = ready_world().await;
    let stale = api
        .call(
            &maya(),
            "PATCH",
            "/api/v1/projects/default",
            &[("if-match", "\"7\"")],
            Some(json!({"description": "x"})),
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current_version"], 1);
    let put = api
        .call(
            &maya(),
            "PUT",
            "/api/v1/projects/default",
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(put.status, 405);
    let unknown = api
        .call(
            &maya(),
            "PATCH",
            "/api/v1/projects/default",
            &[],
            Some(json!({"owner": "x"})),
        )
        .await;
    assert_eq!(unknown.status, 400, "unknown members are refused");
    // A member who is not a project admin cannot edit.
    let r = api
        .call(
            &tom(),
            "PATCH",
            "/api/v1/projects/default",
            &[],
            Some(json!({"description": "x"})),
        )
        .await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
}

#[tokio::test]
async fn create_is_refused_while_isolation_is_off_and_201_after() {
    let (_w, api) = ready_world().await;
    let body = json!({"slug": "halcyon", "name": "Halcyon"});
    let r = api
        .post(&maya(), "/api/v1/projects", Some(body.clone()))
        .await;
    assert_eq!((r.status, r.code()), (409, "projects.isolation_off"));
    let (_w, api) = isolated_world().await;
    let r = api
        .post(&tom(), "/api/v1/projects", Some(body.clone()))
        .await;
    assert_eq!(r.status, 403);
    let r = api
        .post(&maya(), "/api/v1/projects", Some(body.clone()))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        r.headers.get("location").unwrap(),
        "/api/v1/projects/halcyon"
    );
    assert_eq!(r.etag(), "\"1\"");
    assert_eq!(r.body["currency"], "USD");
    let dup = api.post(&maya(), "/api/v1/projects", Some(body)).await;
    assert_eq!((dup.status, dup.module_code()), (409, "projects.taken"));
    let bad = api
        .post(
            &maya(),
            "/api/v1/projects",
            Some(json!({"slug": "Bad Slug", "name": "X"})),
        )
        .await;
    assert_eq!((bad.status, bad.code()), (422, "validation_failed"));
    assert_eq!(bad.body["errors"][0]["pointer"], "/slug");
}

#[tokio::test]
async fn archive_and_restore_are_custom_methods() {
    let (_w, api) = isolated_world().await;
    api.post(
        &maya(),
        "/api/v1/projects",
        Some(json!({"slug": "halcyon", "name": "Halcyon"})),
    )
    .await;
    let r = api
        .post(&tom(), "/api/v1/projects/halcyon:archive", None)
        .await;
    assert_eq!(r.status, 404, "a non-member cannot even see it");
    let r = api
        .post(&maya(), "/api/v1/projects/halcyon:archive", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["status"], "archived");
    // Writes to an archived project are 409.
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/halcyon/resources",
            Some(json!({"kind": "github_repo", "external_id": "acme/web"})),
        )
        .await;
    assert_eq!((r.status, r.code()), (409, "project.archived"));
    let r = api
        .post(&maya(), "/api/v1/projects/halcyon:restore", None)
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["status"], "active");
}

#[tokio::test]
async fn members_roles_and_the_last_admin() {
    let (_w, api) = ready_world().await;
    let list = api.get(&tom(), "/api/v1/projects/default/members").await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.body["items"].as_array().unwrap().len(), 4);
    // Maya is the only admin: she cannot be demoted or removed.
    let uri = format!("/api/v1/projects/default/members/{}", MAYA.as_uuid());
    let r = api
        .call(&maya(), "PATCH", &uri, &[], Some(json!({"role": "member"})))
        .await;
    assert_eq!((r.status, r.module_code()), (409, "projects.last_admin"));
    let r = api.call(&maya(), "DELETE", &uri, &[], None).await;
    assert_eq!((r.status, r.module_code()), (409, "projects.last_admin"));
    // Promote Zoe, then Maya may leave.
    let zoe = format!("/api/v1/projects/default/members/{}", ZOE.as_uuid());
    let r = api
        .call(&maya(), "PATCH", &zoe, &[], Some(json!({"role": "admin"})))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["role"], "admin");
    let r = api.call(&maya(), "DELETE", &zoe, &[], None).await;
    assert_eq!(r.status, 204);
    // Adding twice is a conflict; a bad id is 404.
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default/members",
            Some(json!({"user_id": TOM.as_uuid()})),
        )
        .await;
    assert_eq!(
        (r.status, r.module_code()),
        (409, "projects.already_member")
    );
    let r = api
        .call(
            &maya(),
            "DELETE",
            "/api/v1/projects/default/members/not-a-uuid",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 404);
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default/members",
            Some(json!({"user_id": ZOE.as_uuid(), "role": "member"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
}

#[tokio::test]
async fn modules_switch_with_custom_methods() {
    let (_w, api) = ready_world().await;
    // Off while isolation is off.
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default/modules/crm:disable",
            None,
        )
        .await;
    assert_eq!((r.status, r.code()), (409, "projects.isolation_off"));
    let (_w, api) = isolated_world().await;
    let list = api.get(&tom(), "/api/v1/projects/default/modules").await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert!(
        list.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["enabled"] == true)
    );
    let r = api
        .post(&tom(), "/api/v1/projects/default/modules/crm:disable", None)
        .await;
    assert_eq!(r.status, 403, "members cannot switch");
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default/modules/crm:disable",
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["enabled"], false);
    let listed = api.get(&tom(), "/api/v1/projects").await;
    assert_eq!(listed.body["items"][0]["modules_off"], json!(["crm"]));
    let r = api
        .post(&maya(), "/api/v1/projects/default/modules/crm:enable", None)
        .await;
    assert_eq!(r.body["enabled"], true);
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default/modules/shell:disable",
            None,
        )
        .await;
    assert_eq!((r.status, r.code()), (422, "project.module_not_switchable"));
}

#[tokio::test]
async fn a_module_setup_is_finished_over_http() {
    let (_w, api) = isolated_world().await;
    let path = "/api/v1/projects/default/modules/crm:finishSetup";
    let r = api
        .post(&tom(), path, Some(json!({"outcome": "done"})))
        .await;
    assert_eq!(r.status, 403, "members cannot finish it");
    let r = api
        .post(&maya(), path, Some(json!({"outcome": "later"})))
        .await;
    assert_eq!(r.status, 400, "{}", r.body);
    let list = api.get(&tom(), "/api/v1/projects/default/modules").await;
    let crm = |body: &serde_json::Value| {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["module"] == "crm")
            .unwrap()
            .clone()
    };
    assert!(crm(&list.body).get("setup").is_none());
    let r = api
        .post(&maya(), path, Some(json!({"outcome": "skipped"})))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["setup"], "skipped");
    let list = api.get(&tom(), "/api/v1/projects/default/modules").await;
    assert_eq!(crm(&list.body)["setup"], "skipped");
}

#[tokio::test]
async fn resources_bind_list_and_unbind() {
    let (_w, api) = ready_world().await;
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default/resources",
            Some(json!({"kind": "github_repo", "external_id": "acme/web", "label": "Web"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    let list = api.get(&tom(), "/api/v1/projects/default/resources").await;
    assert_eq!(list.body["items"].as_array().unwrap().len(), 1);
    let dup = api
        .post(
            &maya(),
            "/api/v1/projects/default/resources",
            Some(json!({"kind": "github_repo", "external_id": "acme/web"})),
        )
        .await;
    assert_eq!(dup.status, 409);
    let gone = api
        .call(
            &maya(),
            "DELETE",
            &format!("/api/v1/projects/default/resources/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(gone.status, 204);
    let list = api.get(&tom(), "/api/v1/projects/default/resources").await;
    assert_eq!(list.body["items"], json!([]));
}

#[tokio::test]
async fn change_currency_follows_the_guards() {
    // A required guard is missing: refused.
    let w = World::with(&["amounts"], true).await;
    let api = Api::new(&w, false);
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default:changeCurrency",
            Some(json!({"currency": "EUR"})),
        )
        .await;
    assert_eq!(
        (r.status, r.code()),
        (409, "projects.currency_guards_missing")
    );
    assert_eq!(r.body["modules"], json!(["amounts"]));
    // Registered and blocking: refused naming the module, unless acknowledged.
    let guard = support::FakeGuard {
        name: "amounts",
        blocks: std::sync::atomic::AtomicBool::new(true),
    };
    w.guards.register(Arc::new(guard));
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default:changeCurrency",
            Some(json!({"currency": "EUR"})),
        )
        .await;
    assert_eq!((r.status, r.code()), (409, "project.currency_has_amounts"));
    assert_eq!(r.body["module"], "amounts");
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default:changeCurrency",
            Some(json!({"currency": "EUR", "acknowledge_relabel": true})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["currency"], "EUR");
    let bad = api
        .post(
            &maya(),
            "/api/v1/projects/default:changeCurrency",
            Some(json!({"currency": "eur"})),
        )
        .await;
    assert_eq!(bad.status, 422);
}

#[tokio::test]
async fn activate_isolation_lists_what_is_not_ready_then_succeeds() {
    let (w, api) = ready_world().await;
    let r = api
        .post(&tom(), "/api/v1/projects:activateIsolation", None)
        .await;
    assert_eq!(r.status, 403);
    let r = api
        .post(&maya(), "/api/v1/projects:activateIsolation", None)
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.module_code(), "projects.isolation_not_ready");
    let not_ready = r.body["not_ready"].as_array().unwrap();
    assert!(not_ready.iter().any(|n| n["what"] == "tasks"));
    assert!(not_ready.iter().any(|n| n["what"] == "graph.entity"));
    assert!(!w.projects.isolation_on());
    w.all_ready();
    let r = api
        .post(&maya(), "/api/v1/projects:activateIsolation", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body, json!({"isolation_on": true, "activated_now": true}));
    assert!(w.projects.isolation_on());
    let again = api
        .post(&maya(), "/api/v1/projects:activateIsolation", None)
        .await;
    assert_eq!(
        again.body,
        json!({"isolation_on": true, "activated_now": false})
    );
}

#[tokio::test]
async fn agents_are_refused_everywhere() {
    let (_w, api) = ready_world().await;
    for (method, uri, body) in [
        ("GET", "/api/v1/projects", None),
        ("GET", "/api/v1/projects/default", None),
        (
            "POST",
            "/api/v1/projects",
            Some(json!({"slug": "halcyon", "name": "Halcyon"})),
        ),
        ("POST", "/api/v1/projects/default:archive", None),
        ("GET", "/api/v1/projects/default/members", None),
        ("POST", "/api/v1/projects:activateIsolation", None),
    ] {
        let r = api
            .call("agent", method, uri, &[("idempotency-key", "k-1")], body)
            .await;
        assert_eq!(
            (r.status, r.module_code()),
            (403, "projects.agent_unsupported"),
            "{method} {uri}: {}",
            r.body
        );
    }
}

#[tokio::test]
async fn a_mutation_with_an_idempotency_key_runs_once_and_a_retry_is_a_conflict() {
    let w = World::with(&[], true).await;
    w.force_isolation().await;
    let api = Api::new(&w, true);
    let body = json!({"slug": "halcyon", "name": "Halcyon"});
    let one = api
        .call(
            &maya(),
            "POST",
            "/api/v1/projects",
            &[("idempotency-key", "create-halcyon")],
            Some(body.clone()),
        )
        .await;
    assert_eq!(one.status, 201, "{}", one.body);
    let two = api
        .call(
            &maya(),
            "POST",
            "/api/v1/projects",
            &[("idempotency-key", "create-halcyon")],
            Some(body),
        )
        .await;
    // A project is not a graph entity, so its stored outcome has no resource to re-authorize and
    // the retry is answered `409` naming the completed status (the platform's default): the
    // create ran once.
    assert_eq!((two.status, two.code()), (409, "conflict"), "{}", two.body);
    assert_eq!(two.body["completed_status"], 201);
    assert_eq!(w.project_count().await, 2);
}

#[tokio::test]
async fn the_registry_is_the_resolvers_directory() {
    use wrapt_projects_api::{ProjectDirectory, ProjectsError, resolve_project};
    let (w, _api) = ready_world().await;
    let found = w.projects.find("default").await.unwrap().unwrap();
    assert_eq!(found.project.id.as_uuid(), DEFAULT_PROJECT_ID);
    let by_id = w
        .projects
        .find(&DEFAULT_PROJECT_ID.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_id.project.slug, "default");
    assert!(w.projects.find("nope").await.unwrap().is_none());
    // Isolation off: nobody names a project and everybody lands in Default.
    let p = Principal::new(TOM, Role::Member, PrincipalKind::Session);
    let r = resolve_project(&w.projects, &p, None, "tasks", true)
        .await
        .unwrap();
    assert_eq!(r.project.slug, "default");
    let e = resolve_project(&w.projects, &p, Some("nope"), "tasks", true)
        .await
        .unwrap_err();
    assert_eq!(e, ProjectsError::NotFound);
}

#[tokio::test]
async fn resources_patch_edits_only_the_base_branch_with_if_match() {
    let (_w, api) = ready_world().await;
    let r = api
        .post(
            &maya(),
            "/api/v1/projects/default/resources",
            Some(json!({"kind": "github_repo", "external_id": "acme/web"})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["version"], 1);
    assert_eq!(r.body["config"]["base_branch"], "main");
    let url = format!(
        "/api/v1/projects/default/resources/{}",
        r.body["id"].as_str().unwrap()
    );
    let ok = api
        .call(
            &maya(),
            "PATCH",
            &url,
            &[("If-Match", "\"1\"")],
            Some(json!({"config": {"base_branch": "develop"}})),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.body["config"]["base_branch"], "develop");
    assert_eq!(ok.body["version"], 2);
    let stale = api
        .call(
            &maya(),
            "PATCH",
            &url,
            &[("If-Match", "\"1\"")],
            Some(json!({"config": {"base_branch": "x"}})),
        )
        .await;
    assert_eq!(stale.status, 412);
    let other = api
        .call(
            &maya(),
            "PATCH",
            &url,
            &[],
            Some(json!({"external_id": "acme/other"})),
        )
        .await;
    assert_eq!(other.status, 422, "{}", other.body);
    let member = api
        .call(
            &tom(),
            "PATCH",
            &url,
            &[],
            Some(json!({"config": {"base_branch": "x"}})),
        )
        .await;
    assert_eq!(member.status, 403);
}
