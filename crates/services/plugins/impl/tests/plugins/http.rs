//! The plugins REST API through the layered stack (PL1b): the real handlers over the real service
//! and database; routes, error codes, scopes and the OpenAPI document. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{IVY, MAYA, RecordingPurge, TOM, World};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{
    Principal, PrincipalKind, Role, Scope, ScopeSet, register_plugin_module,
};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};
use wrapt_plugins_api::PurgeBlocker;

struct Reply {
    status: u16,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
    fn module_code(&self) -> &str {
        self.body["module_code"].as_str().unwrap_or("")
    }
}

struct Api {
    app: HttpApp,
    spec: Value,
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
    fn new(w: &World) -> Self {
        register_plugin_module("plugins").unwrap();
        let parts = wrapt_plugins::routes(
            Arc::new(w.plugins.clone()),
            Arc::new(w.plugins.clone()),
            Arc::new(w.plugins.clone()),
        )
        .split()
        .unwrap();
        let doc = openapi::finish(parts.openapi);
        let spec = serde_json::to_value(&doc).unwrap();
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let now = wrapt_core::time::Clock::now(w.clock.as_ref());
        let scoped = |scope: &str| {
            let scopes: ScopeSet = [scope.parse::<Scope>().unwrap()].into_iter().collect();
            Principal::new(MAYA, Role::Admin, PrincipalKind::Pat).with_scopes(scopes)
        };
        let auth = StaticAuthenticator::new()
            .with_token(
                "admin",
                authed(
                    Principal::new(MAYA, Role::Admin, PrincipalKind::Session).with_auth_time(now),
                ),
            )
            .with_token(
                "member",
                authed(
                    Principal::new(TOM, Role::Member, PrincipalKind::Session).with_auth_time(now),
                ),
            )
            .with_token(
                "guest",
                authed(
                    Principal::new(IVY, Role::Guest, PrincipalKind::Session).with_auth_time(now),
                ),
            )
            .with_token(
                "agent",
                authed(Principal::new(MAYA, Role::Admin, PrincipalKind::Agent)),
            )
            .with_token("token-read", authed(scoped("plugins:read")))
            .with_token("token-admin", authed(scoped("plugins:admin")));
        let cx = HttpContext::new(
            HttpConfig::new("https://wrapt.example"),
            Arc::new(auth),
            w.clock.clone(),
        );
        Self {
            app: layers::apply(router, &parts.routes, Arc::new(cx)),
            spec,
        }
    }

    async fn call(&self, who: Option<&str>, method: &str, uri: &str, body: Option<Value>) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-csrf-token", "csrf-fictional")
            .header(header::ORIGIN, "https://wrapt.example");
        if let Some(who) = who {
            b = b.header(header::AUTHORIZATION, format!("Bearer {who}"));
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
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply { status, body }
    }

    async fn get(&self, who: &str, uri: &str) -> Reply {
        self.call(Some(who), "GET", uri, None).await
    }
    async fn post(&self, who: &str, uri: &str, body: Option<Value>) -> Reply {
        self.call(Some(who), "POST", uri, body).await
    }
}

#[tokio::test]
async fn lists_and_reads_plugins() {
    let w = World::new().await;
    let api = Api::new(&w);
    let r = api.get("admin", "/api/v1/plugins").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let items = r.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 16);
    assert!(items.iter().all(|p| p["state"] == "enabled"));
    let r = api.get("member", "/api/v1/plugins/ab-tests").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["id"], "ab-tests");
    assert_eq!(r.body["requires"], json!(["analytics"]));
    assert_eq!(r.body["core"], false);
    assert_eq!(api.get("admin", "/api/v1/plugins/nope").await.status, 404);
}

#[tokio::test]
async fn unauthenticated_calls_are_401_and_the_other_principals_follow_the_matrix() {
    let w = World::new().await;
    let api = Api::new(&w);
    let r = api.call(None, "GET", "/api/v1/plugins", None).await;
    assert_eq!(r.status, 401);
    let r = api
        .call(None, "POST", "/api/v1/plugins/meetings:disable", None)
        .await;
    assert_eq!(r.status, 401);
    // Reads: guests are refused, agents and read tokens may.
    assert_eq!(api.get("guest", "/api/v1/plugins").await.status, 403);
    assert_eq!(api.get("agent", "/api/v1/plugins").await.status, 200);
    assert_eq!(api.get("token-read", "/api/v1/plugins").await.status, 200);
    // Changes: only an admin session or a plugins:admin token; agents never.
    for who in ["member", "guest", "agent", "token-read"] {
        for uri in [
            "/api/v1/plugins/meetings:enable",
            "/api/v1/plugins/meetings:disable",
            "/api/v1/plugins/meetings:remove",
        ] {
            let r = api.post(who, uri, None).await;
            assert_eq!((r.status, r.code()), (403, "forbidden"), "{who} {uri}");
        }
        let r = api
            .post(
                who,
                "/api/v1/plugins/meetings:purge",
                Some(json!({"confirm": "meetings"})),
            )
            .await;
        assert_eq!(r.status, 403, "{who}");
    }
    assert_eq!(w.state_of("meetings").await, "enabled");
    let r = api
        .post("token-admin", "/api/v1/plugins/meetings:disable", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn enable_disable_remove_and_purge_over_http() {
    let w = World::new().await;
    w.purges.register(RecordingPurge::new("meetings"));
    let api = Api::new(&w);

    let r = api
        .post("admin", "/api/v1/plugins/meetings:disable", None)
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "disabled");
    let r = api
        .post("admin", "/api/v1/plugins/meetings:enable", None)
        .await;
    assert_eq!((r.status, r.body["state"].as_str()), (200, Some("enabled")));
    let r = api
        .post("admin", "/api/v1/plugins/meetings:remove", None)
        .await;
    assert_eq!(
        (r.status, r.body["state"].as_str()),
        (200, Some("maintenance"))
    );
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:purge",
            Some(json!({"confirm": "meetings"})),
        )
        .await;
    assert_eq!(
        (r.status, r.body["state"].as_str()),
        (200, Some("purged")),
        "{}",
        r.body
    );
    assert_eq!(
        w.audit_actions().await,
        vec![
            "plugins.disable",
            "plugins.enable",
            "plugins.remove",
            "plugins.purge"
        ]
    );
}

#[tokio::test]
async fn refusals_carry_stable_codes() {
    let w = World::new().await;
    let api = Api::new(&w);
    let code = |r: &Reply| (r.status, r.code().to_owned(), r.module_code().to_owned());

    w.add_fixture_fixed().await;
    let r = api
        .post(
            "admin",
            &format!("/api/v1/plugins/{}:remove", support::FIXTURE_FIXED),
            None,
        )
        .await;
    assert_eq!(
        code(&r),
        (409, "conflict".into(), "plugin_not_removable".into())
    );
    let r = api
        .post("admin", "/api/v1/plugins/shell:disable", None)
        .await;
    assert_eq!(code(&r), (409, "conflict".into(), "plugin_core".into()));
    let r = api
        .post("admin", "/api/v1/plugins/analytics:disable", None)
        .await;
    assert_eq!(
        code(&r),
        (409, "conflict".into(), "plugin_required_by".into())
    );
    assert_eq!(
        r.body["required_by"],
        json!(["ab-tests", "product-analytics", "revenue", "web-analytics"])
    );
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:purge",
            Some(json!({"confirm": "meetings"})),
        )
        .await;
    assert_eq!(
        code(&r),
        (409, "conflict".into(), "plugin_not_in_maintenance".into())
    );
    let r = api
        .post("admin", "/api/v1/plugins/nope:disable", None)
        .await;
    assert_eq!(r.status, 404);

    w.set_state("meetings", wrapt_plugins_api::PluginState::Maintenance)
        .await;
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:purge",
            Some(json!({"confirm": "meeting"})),
        )
        .await;
    assert_eq!((r.status, r.code()), (422, "validation_failed"));
    assert_eq!(r.body["errors"][0]["pointer"], "/confirm");
    let r = api
        .post("admin", "/api/v1/plugins/meetings:purge", Some(json!({})))
        .await;
    assert_eq!(r.status, 400, "a body without confirm");
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:purge",
            Some(json!({"confirm": "meetings", "x": 1})),
        )
        .await;
    assert_eq!(r.status, 400, "unknown fields are refused");

    *w.safeguards.blockers.lock().unwrap() = vec![PurgeBlocker::OpenPrivacyRequest { count: 1 }];
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:purge",
            Some(json!({"confirm": "meetings"})),
        )
        .await;
    assert_eq!(
        code(&r),
        (409, "conflict".into(), "privacy_request_open".into())
    );
    w.safeguards.blockers.lock().unwrap().clear();
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:purge",
            Some(json!({"confirm": "meetings"})),
        )
        .await;
    assert_eq!(
        code(&r),
        (409, "conflict".into(), "plugin_purge_unsupported".into())
    );
}

#[tokio::test]
async fn the_openapi_document_has_the_plugins_paths() {
    let w = World::new().await;
    let api = Api::new(&w);
    let paths = api.spec["paths"].as_object().unwrap();
    for p in [
        "/api/v1/plugins",
        "/api/v1/plugins/{id}",
        "/api/v1/plugins/{id}:enable",
        "/api/v1/plugins/{id}:disable",
        "/api/v1/plugins/{id}:remove",
        "/api/v1/plugins/{id}:purge",
    ] {
        assert!(paths.contains_key(p), "missing {p}");
    }
    assert_eq!(
        api.spec["paths"]["/api/v1/plugins"]["get"]["operationId"],
        "plugins_list"
    );
}

#[tokio::test]
async fn availability_is_readable_by_guests_and_carries_only_id_and_state() {
    let w = World::new().await;
    let api = Api::new(&w);
    w.set_state("meetings", wrapt_plugins_api::PluginState::Disabled)
        .await;
    for who in ["guest", "member", "admin", "token-read"] {
        let r = api.get(who, "/api/v1/plugins/availability").await;
        assert_eq!(r.status, 200, "{who}: {}", r.body);
        let items = r.body["items"].as_array().unwrap();
        assert_eq!(items.len(), 16, "{who}");
        for item in items {
            let keys: Vec<&str> = item
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys.len(), 2, "{item}");
            assert!(keys.contains(&"id") && keys.contains(&"state"), "{item}");
        }
        let meetings = items.iter().find(|i| i["id"] == "meetings").unwrap();
        assert_eq!(meetings["state"], "disabled");
    }
    // The full list stays closed to guests; an agent and an unauthenticated caller get nothing.
    assert_eq!(api.get("guest", "/api/v1/plugins").await.status, 403);
    assert_eq!(
        api.get("agent", "/api/v1/plugins/availability")
            .await
            .status,
        403
    );
    let r = api
        .call(None, "GET", "/api/v1/plugins/availability", None)
        .await;
    assert_eq!(r.status, 401);
    // The static route is not read as a plugin id.
    assert_eq!(
        api.get("member", "/api/v1/plugins/availability")
            .await
            .status,
        200
    );
    assert!(api.spec["paths"]["/api/v1/plugins/availability"]["get"].is_object());
}

#[tokio::test]
async fn preferences_belong_to_the_caller_and_are_validated() {
    let w = World::new().await;
    let api = Api::new(&w);
    let put = |who: &'static str, key: &str, value: Value| {
        let uri = format!("/api/v1/me/plugin-prefs/notes/{key}");
        let api = &api;
        async move {
            api.call(Some(who), "POST", &uri, Some(json!({"value": value})))
                .await
        }
    };
    let r = put("member", "sidebar.width", json!({"px": 280})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["key"], "sidebar.width");
    assert_eq!(r.body["value"], json!({"px": 280}));
    assert_eq!(put("admin", "sidebar.width", json!(1)).await.status, 200);
    // A guest keeps their own too.
    assert_eq!(put("guest", "density", json!("compact")).await.status, 200);

    let r = api.get("member", "/api/v1/me/plugin-prefs/notes").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let items = r.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["value"], json!({"px": 280}));
    let r = api.get("guest", "/api/v1/me/plugin-prefs/notes").await;
    assert_eq!(r.body["items"][0]["key"], "density");
    assert_eq!(
        api.get("admin", "/api/v1/me/plugin-prefs/notes").await.body["items"][0]["value"],
        json!(1)
    );

    // Deleting removes only the caller's row, and a missing key is a success.
    let del = |who: &'static str, key: &'static str| {
        let api = &api;
        async move {
            api.call(
                Some(who),
                "DELETE",
                &format!("/api/v1/me/plugin-prefs/notes/{key}"),
                None,
            )
            .await
        }
    };
    assert_eq!(del("member", "sidebar.width").await.status, 204);
    assert_eq!(del("member", "sidebar.width").await.status, 204);
    assert!(
        api.get("member", "/api/v1/me/plugin-prefs/notes")
            .await
            .body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        api.get("admin", "/api/v1/me/plugin-prefs/notes").await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Validation: key shape, value size.
    for bad in ["Bad", "a%20b", "x%2Fy"] {
        let r = put("member", bad, json!(1)).await;
        assert_eq!(r.status, 422, "{bad}: {}", r.body);
    }
    let r = put("member", &"a".repeat(65), json!(1)).await;
    assert_eq!(r.status, 422);
    let r = put("member", "big", json!("x".repeat(16 * 1024))).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["pointer"], "/value");
    let r = put("member", "big", json!("x".repeat(16 * 1024 - 2))).await;
    assert_eq!(r.status, 200);

    // An unknown plugin is 404 on all three calls; agents are refused; no credential is 401.
    let r = api
        .call(
            Some("member"),
            "POST",
            "/api/v1/me/plugin-prefs/nope/k",
            Some(json!({"value": 1})),
        )
        .await;
    assert_eq!(r.status, 404);
    assert_eq!(
        api.get("member", "/api/v1/me/plugin-prefs/nope")
            .await
            .status,
        404
    );
    let r = api
        .call(
            Some("member"),
            "DELETE",
            "/api/v1/me/plugin-prefs/nope/k",
            None,
        )
        .await;
    assert_eq!(r.status, 404);
    assert_eq!(
        api.get("agent", "/api/v1/me/plugin-prefs/notes")
            .await
            .status,
        403
    );
    assert_eq!(
        api.call(None, "GET", "/api/v1/me/plugin-prefs/notes", None)
            .await
            .status,
        401
    );
}

// Foundation plugins: cascade bodies, enable bodies and their problems ----------------------------

#[tokio::test]
async fn foundation_changes_take_an_optional_body_and_answer_the_new_problems() {
    let w = crate::foundation::world().await;
    let api = Api::new(&w);
    let uri = |id: &str, action: &str| format!("/api/v1/plugins/{id}:{action}");

    // No body at all behaves as today: the foundation is required by its dependents.
    let r = api.post("admin", &uri("fnd", "disable"), None).await;
    assert_eq!((r.status, r.module_code()), (409, "plugin_required_by"));
    assert_eq!(r.body["required_by"], json!(["a", "b"]));

    // A cascade that is not what the server sees now: 409 with the current list.
    let r = api
        .post(
            "admin",
            &uri("fnd", "disable"),
            Some(json!({"cascade": {"expected": ["a"]}})),
        )
        .await;
    assert_eq!(
        (r.status, r.module_code()),
        (409, "plugin_dependents_changed")
    );
    assert_eq!(r.body["dependents"], json!(["a", "b"]));
    assert_eq!(w.state_of("fnd").await, "enabled");

    // A cascade on a plugin that is not a foundation: 422.
    let r = api
        .post(
            "admin",
            &uri("a", "disable"),
            Some(json!({"cascade": {"expected": []}})),
        )
        .await;
    assert_eq!(
        (r.status, r.module_code()),
        (422, "plugin_cascade_unsupported")
    );
    assert_eq!(w.state_of("a").await, "enabled");

    // The matching cascade works, and the views carry the new fields.
    let r = api
        .post(
            "admin",
            &uri("fnd", "disable"),
            Some(json!({"cascade": {"expected": ["b", "a"]}})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "disabled");
    assert_eq!(r.body["foundation"], true);
    let a = api.get("admin", "/api/v1/plugins/a").await;
    assert_eq!(a.body["cascade_from"], "fnd");
    assert!(a.body.get("foundation").is_none(), "{}", a.body);
    assert!(a.body.get("optional").is_none(), "{}", a.body);
    let c = api.get("admin", "/api/v1/plugins/c").await;
    assert_eq!(c.body["optional"], json!(["fnd"]));
    assert!(c.body.get("cascade_from").is_none(), "{}", c.body);
    let meetings = api.get("admin", "/api/v1/plugins/meetings").await;
    for key in ["foundation", "cascade_from"] {
        assert!(meetings.body.get(key).is_none(), "{key}: {}", meetings.body);
    }
    // Its manifest names optional plugins, so they are listed.
    assert!(
        meetings.body["optional"]
            .as_array()
            .is_some_and(|o| !o.is_empty())
    );

    // Enable with a stale set of requirements: 409 with what is off now.
    let r = api
        .post(
            "admin",
            &uri("b", "enable"),
            Some(json!({"with_requirements": ["fnd"]})),
        )
        .await;
    assert_eq!(
        (r.status, r.module_code()),
        (409, "plugin_requirements_changed")
    );
    assert_eq!(r.body["requires"], json!(["a", "fnd"]));
    // The right set enables the chain.
    let r = api
        .post(
            "admin",
            &uri("b", "enable"),
            Some(json!({"with_requirements": ["a", "fnd"]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(w.state_of("fnd").await, "enabled");
    // An empty JSON object is a valid body too.
    let r = api
        .post("admin", &uri("a", "enable"), Some(json!({})))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    // Purge order.
    let r = api
        .post(
            "admin",
            &uri("fnd", "remove"),
            Some(json!({"cascade": {"expected": ["a", "b"]}})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "maintenance");
    let r = api
        .post(
            "admin",
            &uri("fnd", "purge"),
            Some(json!({"confirm": "fnd"})),
        )
        .await;
    assert_eq!(
        (r.status, r.module_code()),
        (409, "plugin_dependents_not_purged")
    );
    assert_eq!(r.body["dependents"], json!(["a", "b"]));

    // Other principals stay refused.
    let r = api
        .post(
            "member",
            &uri("fnd", "enable"),
            Some(json!({"restore": ["a"]})),
        )
        .await;
    assert_eq!(r.status, 403);
}

#[tokio::test]
async fn the_openapi_document_describes_the_optional_foundation_bodies_and_fields() {
    let w = World::new().await;
    let api = Api::new(&w);
    let schemas = &api.spec["components"]["schemas"];
    for name in [
        "PluginChangeRequest",
        "CascadeRequest",
        "PluginEnableRequest",
    ] {
        assert!(schemas[name].is_object(), "missing {name}");
    }
    let view = &schemas["PluginView"];
    let required: Vec<&str> = view["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for key in ["foundation", "optional", "cascade_from"] {
        assert!(view["properties"][key].is_object(), "{key}");
        assert!(!required.contains(&key), "{key} must be optional");
    }
    for action in ["disable", "remove", "enable"] {
        let op = &api.spec["paths"][format!("/api/v1/plugins/{{id}}:{action}")]["post"];
        let body = &op["requestBody"];
        assert!(body.is_object(), "{action} has a body");
        assert_ne!(body["required"], true, "{action}: the body is optional");
    }
}

#[tokio::test]
async fn disable_with_a_json_null_body_is_a_plain_disable() {
    let w = World::new().await;
    let api = Api::new(&w);
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:disable",
            Some(Value::Null),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "disabled");
    assert_eq!(w.state_of("meetings").await, "disabled");
}

#[tokio::test]
async fn enable_with_a_json_null_body_is_a_plain_enable() {
    let w = World::new().await;
    let api = Api::new(&w);
    api.post("admin", "/api/v1/plugins/meetings:disable", None)
        .await;
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/meetings:enable",
            Some(Value::Null),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "enabled");
    assert_eq!(w.state_of("meetings").await, "enabled");
}
