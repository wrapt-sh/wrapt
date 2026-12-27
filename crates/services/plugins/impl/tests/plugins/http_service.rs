//! The service tier's REST routes through the layered stack (PL8 T9, D7, D10, A10): the real
//! handlers over the real service, a fake plugin on loopback and the real database. Needs
//! `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::service::Sw;
use support::{MAYA, TOM};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{
    DataClassSet, Principal, PrincipalKind, ProjectSet, Role, Scope, ScopeSet,
    register_plugin_module,
};
use wrapt_core::{Timestamp, Version};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};
use wrapt_projects_api::{
    Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError, ResolvedProject,
};

const P1: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0001);
const DATA: &str = "acme-data";
const OTHER: &str = "acme-other";

struct Dir(Mutex<Vec<Project>>);

#[async_trait]
impl ProjectDirectory for Dir {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            .map(|p| ResolvedProject {
                project: p.clone(),
                renamed_from: None,
            }))
    }
}

struct Reply {
    status: u16,
    etag: Option<String>,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
}

fn authed(p: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(p),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: Some("csrf-fictional".to_owned()),
    }
}

struct Api {
    app: HttpApp,
    spec: Value,
}

impl Api {
    fn new(s: &Sw) -> Self {
        register_plugin_module("plugins").unwrap();
        let parts = wrapt_plugins::service_routes(
            Arc::new(s.w.plugins.clone()),
            Arc::new(s.w.plugins.clone()),
        )
        .split()
        .unwrap();
        let doc = openapi::finish(parts.openapi);
        let spec = serde_json::to_value(&doc).unwrap();
        let router = parts.router.merge(problems::router());
        let now = wrapt_core::time::Clock::now(s.w.clock.as_ref());
        let plugin = |id: &str| {
            let scopes: ScopeSet = ["notes:read".parse::<Scope>().unwrap()]
                .into_iter()
                .collect();
            Principal::new(MAYA, Role::Member, PrincipalKind::ServiceAccount)
                .with_scopes(scopes)
                .with_plugin(id)
                .with_data_classes(DataClassSet::new())
                .with_projects(ProjectSet::list([P1]))
        };
        let auth = StaticAuthenticator::new()
            .with_token(
                "admin",
                authed(
                    Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
                        .with_auth_time(now)
                        .with_projects(ProjectSet::All),
                ),
            )
            .with_token(
                "member",
                authed(
                    Principal::new(TOM, Role::Member, PrincipalKind::Session)
                        .with_auth_time(now)
                        .with_projects(ProjectSet::list([P1])),
                ),
            )
            .with_token(
                "agent",
                authed(Principal::new(MAYA, Role::Admin, PrincipalKind::Agent)),
            )
            .with_token("plugin", authed(plugin(DATA)))
            .with_token("plugin-other", authed(plugin(OTHER)));
        let cx = HttpContext::new(
            HttpConfig::new("https://wrapt.example"),
            Arc::new(auth),
            s.w.clock.clone(),
        );
        Self {
            app: layers::apply(router, &parts.routes, Arc::new(cx)),
            spec,
        }
    }

    async fn call(
        &self,
        who: Option<&str>,
        method: &str,
        uri: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-csrf-token", "csrf-fictional")
            .header(header::ORIGIN, "https://wrapt.example");
        if let Some(who) = who {
            b = b.header(header::AUTHORIZATION, format!("Bearer {who}"));
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        let req = match body {
            Some(v) => b
                .header(
                    header::CONTENT_TYPE,
                    if method == "PATCH" {
                        "application/merge-patch+json"
                    } else {
                        "application/json"
                    },
                )
                .body(Body::from(serde_json::to_vec(&v).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let res = tower::ServiceExt::oneshot(self.app.clone(), req)
            .await
            .unwrap();
        let status = res.status().as_u16();
        let etag = res
            .headers()
            .get(header::ETAG)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply { status, etag, body }
    }

    async fn get(&self, who: &str, uri: &str) -> Reply {
        self.call(Some(who), "GET", uri, None, &[]).await
    }
}

fn perms(publish: &[&str]) -> Value {
    json!({
        "scopes": ["notes:read"],
        "data_classes": ["internal", "crm.pii"],
        "events_publish": publish,
        "events_consume": [],
        "data_collections": [
            {"name": "state", "data_class": "internal"},
            {"name": "people", "data_class": "crm.pii"},
        ],
    })
}

async fn world() -> (Sw, Api) {
    let mut s = Sw::start(perms(&[])).await;
    let at: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
    s.w.plugins
        .bind_project_directory(Arc::new(Dir(Mutex::new(vec![Project {
            id: ProjectId::from_uuid(P1),
            slug: "alpha".to_owned(),
            name: "Alpha".to_owned(),
            description: String::new(),
            currency: "USD".to_owned(),
            status: ProjectStatus::Active,
            archived_at: None,
            version: Version::try_from(1).unwrap(),
            created_at: at,
            updated_at: at,
        }]))));
    s.add_plugin(DATA, perms(&["acme_data.run.finished"]), vec![P1])
        .await;
    s.add_plugin(OTHER, perms(&[]), vec![P1]).await;
    let api = Api::new(&s);
    (s, api)
}

#[tokio::test]
async fn the_admin_routes_take_an_admin_only() {
    let (_s, api) = world().await;
    let id = "acme-sync";
    let uuid = Uuid::nil();
    let routes: [(&str, String); 4] = [
        ("GET", format!("/api/v1/plugins/{id}/service")),
        ("POST", format!("/api/v1/plugins/{id}:refreshTools")),
        ("GET", format!("/api/v1/plugins/{id}/deliveries")),
        (
            "POST",
            format!("/api/v1/plugins/{id}/deliveries/{uuid}:retry"),
        ),
    ];
    for (method, uri) in &routes {
        let r = api.call(None, method, uri, None, &[]).await;
        assert_eq!(r.status, 401, "{method} {uri} unauthenticated");
        for who in ["member", "agent", "plugin", "plugin-other"] {
            let r = api.call(Some(who), method, uri, None, &[]).await;
            assert_eq!(r.status, 403, "{method} {uri} as {who}: {}", r.body);
        }
    }
    // The admin passes the gate.
    let r = api
        .get("admin", &format!("/api/v1/plugins/{id}/service"))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body["endpoint"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:")
    );
    assert!(["healthy", "unhealthy", "unknown"].contains(&r.body["status"].as_str().unwrap()));
    let r = api
        .get(
            "admin",
            &format!("/api/v1/plugins/{id}/deliveries?status=dead"),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["items"], json!([]));
    let r = api
        .get(
            "admin",
            &format!("/api/v1/plugins/{id}/deliveries?status=bogus"),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let r = api
        .call(
            Some("admin"),
            "POST",
            &format!("/api/v1/plugins/{id}:refreshTools"),
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = api
        .call(
            Some("admin"),
            "POST",
            &format!("/api/v1/plugins/{id}/deliveries/{uuid}:retry"),
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    let r = api.get("admin", "/api/v1/plugins/nope/service").await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn a_document_has_an_etag_and_if_match_answers_412_with_the_current_version() {
    let (_s, api) = world().await;
    let uri = format!("/api/v1/plugins/{DATA}/data/state/k1?project=alpha");
    let send = |body: Value, extra: Vec<(&'static str, String)>| {
        let api = &api;
        let uri = uri.clone();
        async move {
            let extra: Vec<(&str, &str)> = extra.iter().map(|(k, v)| (*k, v.as_str())).collect();
            api.call(Some("plugin"), "PATCH", &uri, Some(body), &extra)
                .await
        }
    };
    let r = send(json!({"doc": {"n": 1}}), vec![]).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.etag.as_deref(), Some("\"1\""));
    assert_eq!(r.body["doc"], json!({"n": 1}));
    let r = send(json!({"doc": {"n": 2}}), vec![("if-match", "\"1\"".into())]).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.etag.as_deref(), Some("\"2\""));
    let r = send(json!({"doc": {"n": 3}}), vec![("if-match", "\"1\"".into())]).await;
    assert_eq!(r.status, 412, "{}", r.body);
    assert_eq!(r.code(), "version_conflict");
    assert_eq!(r.body["current_version"], 2);
    // A read carries the tag and answers 304 to it.
    let got = api.get("plugin", &uri).await;
    assert_eq!((got.status, got.etag.as_deref()), (200, Some("\"2\"")));
    let again = api
        .call(
            Some("plugin"),
            "GET",
            &uri,
            None,
            &[("if-none-match", "\"2\"")],
        )
        .await;
    assert_eq!(again.status, 304);
    // The list and the delete.
    let list = api
        .get(
            "plugin",
            &format!("/api/v1/plugins/{DATA}/data/state?project=alpha"),
        )
        .await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.body["items"].as_array().unwrap().len(), 1);
    let stale = api
        .call(
            Some("plugin"),
            "DELETE",
            &uri,
            None,
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(stale.status, 412);
    let del = api
        .call(
            Some("plugin"),
            "DELETE",
            &uri,
            None,
            &[("if-match", "\"2\"")],
        )
        .await;
    assert_eq!(del.status, 204);
    assert_eq!(api.get("plugin", &uri).await.status, 404);
    // An unknown field is refused (deny_unknown_fields); a missing doc is a validation error.
    let r = send(json!({"doc": 1, "extra": true}), vec![]).await;
    assert_eq!(r.status, 400, "{}", r.body);
    let r = send(json!({}), vec![]).await;
    assert!(r.status == 400 || r.status == 422, "{}", r.body);
}

#[tokio::test]
async fn two_concurrent_first_patches_of_one_key_both_land() {
    let (_s, api) = world().await;
    // Repeat so a lost update shows up even when the race is narrow.
    for round in 0..12 {
        let uri = format!("/api/v1/plugins/{DATA}/data/state/race{round}?project=alpha");
        let (a, b) = tokio::join!(
            api.call(
                Some("plugin"),
                "PATCH",
                &uri,
                Some(json!({"doc": {"a": 1}})),
                &[]
            ),
            api.call(
                Some("plugin"),
                "PATCH",
                &uri,
                Some(json!({"doc": {"b": 2}})),
                &[]
            ),
        );
        assert!(
            matches!(a.status, 200 | 201) && matches!(b.status, 200 | 201),
            "{} {}",
            a.body,
            b.body
        );
        let r = api.call(Some("plugin"), "GET", &uri, None, &[]).await;
        assert_eq!(
            r.body["doc"],
            json!({"a": 1, "b": 2}),
            "round {round}: {}",
            r.body
        );
        assert_eq!(r.etag.as_deref(), Some("\"2\""), "round {round}");
    }
}

#[tokio::test]
async fn patching_a_document_merges_creates_when_absent_and_keeps_the_subject() {
    let (_s, api) = world().await;
    let uri = format!("/api/v1/plugins/{DATA}/data/state/merge?project=alpha");
    macro_rules! patch {
        ($body:expr, $extra:expr) => {
            api.call(Some("plugin"), "PATCH", &uri, Some($body), $extra)
        };
    }
    // Absent: creates, the patch applied to nothing (null members are dropped).
    let r = patch!(json!({"doc": {"a": 1, "b": {"c": 2}, "gone": null}}), &[]).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["doc"], json!({"a": 1, "b": {"c": 2}}));
    // Present: members merge, null removes one (RFC 7396).
    let r = patch!(
        json!({"doc": {"b": {"d": 3}, "a": null}}),
        &[("if-match", "\"1\"")]
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["doc"], json!({"b": {"c": 2, "d": 3}}));
    assert_eq!(r.etag.as_deref(), Some("\"2\""));
    // Without If-Match it still merges onto what is stored.
    let r = patch!(json!({"doc": {"e": true}}), &[]).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["doc"], json!({"b": {"c": 2, "d": 3}, "e": true}));
    // A stale version is a 412; If-Match on a missing document is a 404.
    let r = patch!(json!({"doc": {"x": 1}}), &[("if-match", "\"1\"")]).await;
    assert_eq!(
        (r.status, r.code()),
        (412, "version_conflict"),
        "{}",
        r.body
    );
    let missing = format!("/api/v1/plugins/{DATA}/data/state/none?project=alpha");
    let r = api
        .call(
            Some("plugin"),
            "PATCH",
            &missing,
            Some(json!({"doc": {"x": 1}})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.body);
    // The subject: set, kept when absent, cleared by null.
    let who = Uuid::nil();
    let r = patch!(json!({"subject_user_id": who}), &[]).await;
    assert_eq!(r.body["subject_user_id"], json!(who), "{}", r.body);
    let r = patch!(json!({"doc": {"f": 1}}), &[]).await;
    assert_eq!(r.body["subject_user_id"], json!(who), "{}", r.body);
    let r = patch!(json!({"subject_user_id": null}), &[]).await;
    assert_eq!(r.body["subject_user_id"], Value::Null, "{}", r.body);
}

#[tokio::test]
async fn data_is_refused_to_agents_other_plugins_and_members_and_open_to_admins() {
    let (_s, api) = world().await;
    let uri = format!("/api/v1/plugins/{DATA}/data/state/k?project=alpha");
    for who in ["agent", "plugin-other", "member"] {
        let r = api.get(who, &uri).await;
        assert_eq!(r.status, 403, "GET as {who}: {}", r.body);
        let r = api
            .call(Some(who), "PATCH", &uri, Some(json!({"doc": 1})), &[])
            .await;
        assert_eq!(r.status, 403, "PATCH as {who}: {}", r.body);
        let r = api.call(Some(who), "DELETE", &uri, None, &[]).await;
        assert_eq!(r.status, 403, "DELETE as {who}: {}", r.body);
        let r = api
            .get(
                who,
                &format!("/api/v1/plugins/{DATA}/data/state?project=alpha"),
            )
            .await;
        assert_eq!(r.status, 403, "list as {who}");
    }
    assert_eq!(api.call(None, "GET", &uri, None, &[]).await.status, 401);
    let r = api
        .call(
            Some("admin"),
            "PATCH",
            &uri,
            Some(json!({"doc": "by admin"})),
            &[],
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    // The class gate: the people collection needs crm.pii, which neither this token nor this admin holds.
    let people = format!("/api/v1/plugins/{DATA}/data/people/k?project=alpha");
    assert_eq!(api.get("plugin", &people).await.status, 403);
    assert_eq!(api.get("admin", &people).await.status, 403);
    // A project the token was not approved for is a 404.
    let r = api
        .get(
            "plugin",
            &format!("/api/v1/plugins/{DATA}/data/state/k?project=nope"),
        )
        .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn panel_data_serves_a_member_and_refuses_agents_and_the_plugin_token() {
    let (_s, api) = world().await;
    let doc = format!("/api/v1/plugins/{DATA}/data/state/shared?project=alpha");
    api.call(
        Some("plugin"),
        "PATCH",
        &doc,
        Some(json!({"doc": {"seen": true}})),
        &[],
    )
    .await;
    let panel = format!("/api/v1/plugins/{DATA}/panel-data/state/shared?project=alpha");
    let r = api.get("member", &panel).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["doc"], json!({"seen": true}));
    let r = api
        .call(
            Some("member"),
            "PATCH",
            &panel,
            Some(json!({"doc": {"seen": "edited"}})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = api
        .get(
            "member",
            &format!("/api/v1/plugins/{DATA}/panel-data/state?project=alpha"),
        )
        .await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 1);
    for who in ["agent", "plugin", "plugin-other"] {
        let r = api.get(who, &panel).await;
        assert_eq!(r.status, 403, "{who}: {}", r.body);
    }
    // A viewer cannot attach a person.
    let r = api
        .call(
            Some("member"),
            "PATCH",
            &panel,
            Some(json!({"doc": 1, "subject_user_id": Uuid::nil()})),
            &[],
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let r = api.call(Some("member"), "DELETE", &panel, None, &[]).await;
    assert_eq!(r.status, 204);
}

#[tokio::test]
async fn a_plugin_publishes_events_with_its_own_token_only() {
    let (_s, api) = world().await;
    let uri = format!("/api/v1/plugins/{DATA}/events");
    let body = json!({"type": "acme_data.run.finished", "data": {"run": 1}});
    let r = api
        .call(Some("plugin"), "POST", &uri, Some(body.clone()), &[])
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert!(r.body["event_id"].is_string());
    for who in ["agent", "plugin-other", "member"] {
        let r = api
            .call(Some(who), "POST", &uri, Some(body.clone()), &[])
            .await;
        assert_eq!(r.status, 403, "{who}");
    }
    let r = api
        .call(
            Some("plugin"),
            "POST",
            &uri,
            Some(json!({"type": "acme_other.x.y", "data": {}})),
            &[],
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
}

#[tokio::test]
async fn every_service_route_is_in_the_openapi_document() {
    let (_s, api) = world().await;
    let paths = api.spec["paths"].as_object().unwrap();
    for (path, methods) in [
        ("/api/v1/plugins/{id}/service", vec!["get"]),
        ("/api/v1/plugins/{id}:refreshTools", vec!["post"]),
        ("/api/v1/plugins/{id}/deliveries", vec!["get"]),
        (
            "/api/v1/plugins/{id}/deliveries/{delivery}:retry",
            vec!["post"],
        ),
        ("/api/v1/plugins/{id}/events", vec!["post"]),
        (
            "/api/v1/plugins/{id}/data/{collection}/{key}",
            vec!["get", "patch", "delete"],
        ),
        ("/api/v1/plugins/{id}/data/{collection}", vec!["get"]),
        (
            "/api/v1/plugins/{id}/panel-data/{collection}/{key}",
            vec!["get", "patch", "delete"],
        ),
        ("/api/v1/plugins/{id}/panel-data/{collection}", vec!["get"]),
    ] {
        let item = paths
            .get(path)
            .unwrap_or_else(|| panic!("{path} is not documented"));
        for m in methods {
            assert!(item.get(m).is_some(), "{m} {path}");
        }
    }
}
