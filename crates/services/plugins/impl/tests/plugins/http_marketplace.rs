//! The marketplace and install REST API through the layered stack (PL3b T6): the real handlers
//! over the real service, a real database and local git fixtures. Needs
//! `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::market::{Fixture, IndexOpts, Release};
use support::{IVY, MAYA, TOM, World};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{
    Principal, PrincipalKind, Role, Scope, ScopeSet, register_plugin_module,
};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};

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

fn world_setup(w: &World) {
    w.policy
        .allow_local
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

#[tokio::test]
async fn an_admin_adds_a_marketplace_and_installs_a_plugin_with_a_reviewed_plan() {
    let w = World::new().await;
    world_setup(&w);
    let api = Api::new(&w);
    let fx = Fixture::new();
    let theme = fx.release(Release::content("acme-theme", "1.0.0"));
    fx.publish(
        &IndexOpts::signed("example-market", &fx.key),
        vec![fx.entry(&[&theme])],
    );
    let source = json!({"url": fx.market_url()});

    let r = api
        .post("admin", "/api/v1/marketplaces:preview", Some(source))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["id"], "example-market");
    let fp = r.body["keys"][0]["fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(fp, fx.key.fingerprint);
    assert_eq!(r.body["plugins"][0]["id"], "acme-theme");

    // Without the approved fingerprints the add is refused and names them.
    let r = api
        .post(
            "admin",
            "/api/v1/marketplaces",
            Some(json!({"url": fx.market_url()})),
        )
        .await;
    assert_eq!(
        (r.status, r.module_code()),
        (409, "marketplace_keys_not_approved"),
        "{}",
        r.body
    );
    assert_eq!(r.body["details"]["fingerprints"], json!([fp]), "{}", r.body);

    let r = api
        .post(
            "admin",
            "/api/v1/marketplaces",
            Some(json!({"url": fx.market_url(), "approved_fingerprints": [fp]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["trust"], "verified");

    let r = api.get("token-read", "/api/v1/marketplaces").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "example-market")
    );
    let r = api
        .get("member", "/api/v1/marketplaces/example-market")
        .await;
    assert_eq!(
        (r.status, r.body["id"].as_str()),
        (200, Some("example-market"))
    );
    let r = api
        .get("member", "/api/v1/marketplaces/example-market/plugins")
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["items"][0]["id"], "acme-theme");
    assert_eq!(
        api.get("admin", "/api/v1/marketplaces/nope").await.status,
        404
    );

    let r = api
        .post(
            "admin",
            "/api/v1/marketplaces/example-market:refresh",
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    let want = json!({"marketplace": "example-market", "id": "acme-theme"});
    let r = api
        .post("admin", "/api/v1/plugins:plan", Some(want.clone()))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["version"], "1.0.0");
    let digest = r.body["plan_digest"].as_str().unwrap().to_owned();

    let r = api
        .post("admin", "/api/v1/plugins:install", Some(want.clone()))
        .await;
    assert_eq!(
        (r.status, r.code(), r.module_code()),
        (409, "conflict", "permission_review_required"),
        "{}",
        r.body
    );
    assert_eq!(r.body["details"]["plan_digest"], digest, "{}", r.body);

    let mut approved = want.clone();
    approved["approve"] = json!(digest);
    let r = api
        .post("admin", "/api/v1/plugins:install", Some(approved))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["outcome"], "installed");
    assert_eq!(r.body["plugin"]["id"], "acme-theme");
    assert_eq!(
        api.get("member", "/api/v1/plugins/acme-theme").await.status,
        200
    );

    // Nothing newer: the upgrade is refused, or answers with the plan to approve.
    let r = api
        .post(
            "admin",
            "/api/v1/plugins/acme-theme:upgrade",
            Some(json!({})),
        )
        .await;
    assert!(r.status == 409 || r.status == 200, "{}", r.body);

    // A marketplace with an installed plugin is in use.
    let r = api
        .post("admin", "/api/v1/marketplaces/example-market:remove", None)
        .await;
    assert_eq!(
        (r.status, r.module_code()),
        (409, "marketplace_in_use"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn members_agents_and_read_tokens_cannot_change_marketplaces_or_install() {
    let w = World::new().await;
    world_setup(&w);
    let api = Api::new(&w);
    let fx = Fixture::new();
    let theme = fx.release(Release::content("acme-theme", "1.0.0"));
    fx.publish(
        &IndexOpts::unsigned("example-market"),
        vec![fx.entry(&[&theme])],
    );
    let body = json!({"url": fx.market_url()});
    let plan = json!({"marketplace": "example-market", "id": "acme-theme"});
    for who in ["member", "guest", "agent", "token-read"] {
        for (uri, b) in [
            ("/api/v1/marketplaces:preview", body.clone()),
            ("/api/v1/marketplaces", body.clone()),
            ("/api/v1/marketplaces/example-market:refresh", json!({})),
            ("/api/v1/plugins:plan", plan.clone()),
            ("/api/v1/plugins:install", plan.clone()),
            ("/api/v1/plugins/acme-theme:upgrade", json!({})),
        ] {
            let r = api.post(who, uri, Some(b)).await;
            assert_eq!((r.status, r.code()), (403, "forbidden"), "{who} {uri}");
        }
        let r = api
            .post(who, "/api/v1/marketplaces/example-market:remove", None)
            .await;
        assert_eq!(r.status, 403, "{who}");
    }
    assert_eq!(api.get("guest", "/api/v1/marketplaces").await.status, 403);
    assert_eq!(api.get("agent", "/api/v1/marketplaces").await.status, 200);
    let r = api
        .call(None, "POST", "/api/v1/plugins:plan", Some(plan))
        .await;
    assert_eq!(r.status, 401);
    // PUT does not exist for the custom methods.
    let r = api
        .call(
            Some("admin"),
            "PUT",
            "/api/v1/plugins/acme-theme:upgrade",
            Some(json!({})),
        )
        .await;
    assert!(r.status == 404 || r.status == 405, "{}", r.status);
    // The other paths of the plugins API still resolve next to the new ones.
    assert_eq!(api.get("member", "/api/v1/plugins").await.status, 200);
}

#[tokio::test]
async fn the_openapi_document_has_the_marketplace_and_install_paths() {
    let w = World::new().await;
    let api = Api::new(&w);
    let paths = api.spec["paths"].as_object().unwrap();
    for p in [
        "/api/v1/marketplaces",
        "/api/v1/marketplaces:preview",
        "/api/v1/marketplaces/{id}",
        "/api/v1/marketplaces/{id}/plugins",
        "/api/v1/marketplaces/{id}/pending-builds",
        "/api/v1/marketplaces/{id}/usage",
        "/api/v1/marketplaces/{id}:refresh",
        "/api/v1/marketplaces/{id}:remove",
        "/api/v1/plugins:plan",
        "/api/v1/plugins:install",
        "/api/v1/plugins/{id}:upgrade",
    ] {
        assert!(paths.contains_key(p), "missing {p}");
    }
    assert!(api.spec["paths"]["/api/v1/plugins/{id}:upgrade"]["put"].is_null());
}

#[tokio::test]
async fn the_content_of_a_plugin_is_an_admin_read() {
    let w = World::new().await;
    world_setup(&w);
    let api = Api::new(&w);
    let fx = Fixture::new();
    let theme = fx.release(Release::content("acme-theme", "1.0.0"));
    fx.publish(
        &IndexOpts::signed("example-market", &fx.key),
        vec![fx.entry(&[&theme])],
    );
    let r = api
        .post(
            "admin",
            "/api/v1/marketplaces",
            Some(json!({"url": fx.market_url(), "approved_fingerprints": [fx.key.fingerprint]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let want = json!({"marketplace": "example-market", "id": "acme-theme"});
    let plan = api
        .post("admin", "/api/v1/plugins:plan", Some(want.clone()))
        .await;
    let mut approved = want;
    approved["approve"] = plan.body["plan_digest"].clone();
    let r = api
        .post("admin", "/api/v1/plugins:install", Some(approved))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    let uri = "/api/v1/plugins/acme-theme/content";
    for who in ["admin", "token-read", "token-admin"] {
        let r = api.get(who, uri).await;
        assert_eq!(r.status, 200, "{who}: {}", r.body);
        assert_eq!(r.body["plugin_id"], "acme-theme");
        assert_eq!(r.body["shadowed"], false);
        assert_eq!(r.body["state"], "enabled");
        assert_eq!(
            r.body["pieces"]["tokens"][0]["declarations"][0]["name"],
            "--accent"
        );
        assert_eq!(r.body["unmet"], json!([]));
    }
    for who in ["member", "guest", "agent"] {
        assert_eq!(api.get(who, uri).await.status, 403, "{who}");
    }
    assert_eq!(api.call(None, "GET", uri, None).await.status, 401);
    // A native plugin and an unknown id have no content.
    for id in ["meetings", "nope"] {
        let r = api
            .get("admin", &format!("/api/v1/plugins/{id}/content"))
            .await;
        assert_eq!(r.status, 404, "{id}");
    }
    assert_eq!(
        api.spec["paths"]["/api/v1/plugins/{id}/content"]["get"]["operationId"],
        "plugins_content"
    );
}

#[tokio::test]
async fn pending_builds_and_usage_are_admin_reads_with_the_documented_fields() {
    let w = World::new().await;
    world_setup(&w);
    let api = Api::new(&w);
    let fx = Fixture::new();
    let theme = fx.release(Release::content("acme-theme", "1.0.0"));
    let native = fx.release(
        Release::content("acme-mod", "1.0.0")
            .repo("mod")
            .tier("native")
            .kind("module")
            .prefixes(&["ACM"]),
    );
    fx.publish(
        &IndexOpts::signed("example-market", &fx.key),
        vec![fx.entry(&[&theme]), fx.entry(&[&native])],
    );
    let r = api
        .post(
            "admin",
            "/api/v1/marketplaces",
            Some(json!({"url": fx.market_url(), "approved_fingerprints": [fx.key.fingerprint]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let pending = "/api/v1/marketplaces/example-market/pending-builds";
    let usage = "/api/v1/marketplaces/example-market/usage";
    let r = api.get("admin", pending).await;
    assert_eq!((r.status, r.body["items"].clone()), (200, json!([])));
    let r = api.get("admin", usage).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body,
        json!({"first_party": false, "plugins": [], "pending_builds": 0, "removable": true})
    );

    for id in ["acme-theme", "acme-mod"] {
        let plan_body = json!({"marketplace": "example-market", "id": id});
        let r = api
            .post("admin", "/api/v1/plugins:plan", Some(plan_body.clone()))
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body["name"], format!("Plugin {id}"));
        let steps = r.body["build_steps"].as_array().unwrap().len();
        assert_eq!(steps > 0, id == "acme-mod", "{}", r.body);
        let digest = r.body["plan_digest"].clone();
        let r = api
            .post(
                "admin",
                "/api/v1/plugins:install",
                Some(json!({"marketplace": "example-market", "id": id, "approve": digest})),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
    }
    let r = api.get("admin", pending).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let item = &r.body["items"][0];
    for k in [
        "plugin_id",
        "name",
        "version",
        "marketplace",
        "commit",
        "sha256",
        "requested_at",
        "instructions",
    ] {
        assert!(!item[k].is_null(), "missing {k}: {item}");
    }
    assert_eq!(item["plugin_id"], "acme-mod");
    assert_eq!(item["name"], "Plugin acme-mod");
    assert!(item["instructions"].as_array().unwrap().len() > 1);
    let r = api.get("admin", usage).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["removable"], false);
    assert_eq!(r.body["pending_builds"], 1);
    assert_eq!(
        r.body["plugins"],
        json!([{"plugin_id": "acme-theme", "name": "Plugin acme-theme", "version": "1.0.0", "state": "enabled"}])
    );
    let r = api
        .get("token-admin", "/api/v1/marketplaces/example-market/usage")
        .await;
    assert_eq!(r.status, 200, "{}", r.body);

    // Unknown marketplace: 404. Not an admin session or token: 403.
    for uri in [
        "/api/v1/marketplaces/nope/pending-builds",
        "/api/v1/marketplaces/nope/usage",
    ] {
        assert_eq!(api.get("admin", uri).await.status, 404, "{uri}");
    }
    for who in ["member", "guest", "agent", "token-read"] {
        for uri in [pending, usage] {
            let r = api.get(who, uri).await;
            assert_eq!((r.status, r.code()), (403, "forbidden"), "{who} {uri}");
        }
    }
    assert_eq!(api.call(None, "GET", usage, None).await.status, 401);
}
