//! D13: the status API through the layered HTTP stack, with a static authenticator.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{IVY, MAYA, TOM, World, ZOE};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{Principal, PrincipalKind, Role, Scope, ScopeSet};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, problems};
use wrapt_integrations_api::dto::{ConnectRequest, ScopeKind, SecretValue};

const ORIGIN: &str = "https://wrapt.example";
const ADMIN_STEP: &str = "admin-step"; // Maya, signed in just now
const ADMIN_OLD: &str = "admin-old"; // Zoe, signed in an hour ago
const MEMBER: &str = "member"; // Tom
const GUEST: &str = "guest"; // Ivy
const AGENT: &str = "agent";
const PAT_READ: &str = "pat-read"; // Maya with harness:read
const PAT_NONE: &str = "pat-none"; // Maya with tasks:read only

fn authenticated(principal: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: Some("csrf-fictional".to_owned()),
    }
}

fn scoped(role: Role, user: wrapt_core::id::UserId, scopes: &[&str]) -> Principal {
    let set: ScopeSet = scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect();
    Principal::new(user, role, PrincipalKind::Pat).with_scopes(set)
}

struct Reply {
    status: u16,
    body: Value,
    raw: String,
}

struct Api {
    app: HttpApp,
}

impl Api {
    fn new(w: &World) -> Self {
        let parts = wrapt_integrations::http::routes(w.svc.clone())
            .split()
            .unwrap();
        let router = parts.router.merge(problems::router());
        let now = w.now();
        let hour_ago = jiff::SignedDuration::from_hours(1);
        let mut step = Principal::new(MAYA, Role::Admin, PrincipalKind::Session);
        step.auth_time = Some(now);
        let mut old = Principal::new(ZOE, Role::Admin, PrincipalKind::Session);
        old.auth_time = Some(wrapt_core::time::Timestamp::from_jiff(
            now.as_jiff().checked_sub(hour_ago).unwrap(),
        ));
        let auth = StaticAuthenticator::new()
            .with_token(ADMIN_STEP, authenticated(step))
            .with_token(ADMIN_OLD, authenticated(old))
            .with_token(
                MEMBER,
                authenticated(Principal::new(TOM, Role::Member, PrincipalKind::Session)),
            )
            .with_token(
                GUEST,
                authenticated(Principal::new(IVY, Role::Guest, PrincipalKind::Session)),
            )
            .with_token(
                AGENT,
                authenticated(Principal::new(TOM, Role::Member, PrincipalKind::Agent)),
            )
            .with_token(
                PAT_READ,
                authenticated(scoped(Role::Admin, MAYA, &["harness:read"])),
            )
            .with_token(
                PAT_NONE,
                authenticated(scoped(Role::Admin, MAYA, &["tasks:read"])),
            );
        let cx = HttpContext::new(HttpConfig::new(ORIGIN), Arc::new(auth), w.clock.clone())
            .panic_on_late_render(true);
        Self {
            app: layers::apply(router, &parts.routes, Arc::new(cx)),
        }
    }

    async fn call(&self, token: &str, method: &str, uri: &str, body: Option<Value>) -> Reply {
        let b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ORIGIN, ORIGIN)
            .header("x-csrf-token", "csrf-fictional");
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
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            raw,
        }
    }

    async fn get(&self, token: &str, uri: &str) -> Reply {
        self.call(token, "GET", uri, None).await
    }

    async fn post(&self, token: &str, uri: &str, body: Value) -> Reply {
        self.call(token, "POST", uri, Some(body)).await
    }
}

const CATALOG: &str = "/api/v1/integrations/catalog";
const LIST: &str = "/api/v1/integrations/connections";
const CONNECT: &str = "/api/v1/integrations/connections:connect";

fn fake_body(account: &str, token: &str) -> Value {
    json!({"provider": "fake", "scope_kind": "org",
           "config": {"account_id": account}, "secrets": {"token": token}})
}

#[tokio::test]
async fn catalog_lists_descriptors() {
    let w = World::new().await;
    let api = Api::new(&w);
    for token in [MEMBER, ADMIN_STEP, PAT_READ] {
        let r = api.get(token, CATALOG).await;
        assert_eq!(r.status, 200, "{token}: {}", r.raw);
        let ids: Vec<&str> = r
            .body
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["fake", "github", "acme", "granola", "zoom", "mine"]);
        let fake = &r.body[0];
        assert_eq!(fake["configured"], true);
        assert_eq!(fake["auth_mode"], "api_key");
        assert_eq!(fake["required_secrets"], json!(["token"]));
    }
    assert_eq!(api.get(PAT_NONE, CATALOG).await.status, 403);
    assert_eq!(api.get("nobody", CATALOG).await.status, 401);
}

#[tokio::test]
async fn admin_lists_all_member_lists_own() {
    let w = World::new().await;
    let org = w.connect_fake("org-1").await;
    let mut secrets = std::collections::BTreeMap::new();
    secrets.insert("token".to_owned(), SecretValue::new("tom-secret"));
    let mine = wrapt_integrations_api::IntegrationsService::connect(
        &w.svc,
        &w.member(),
        ConnectRequest {
            provider: "mine".to_owned(),
            scope_kind: ScopeKind::User,
            config: json!({"account_id": "tom"}).as_object().cloned().unwrap(),
            secrets,
        },
    )
    .await
    .unwrap();
    let api = Api::new(&w);

    let admin = api.get(ADMIN_STEP, LIST).await;
    assert_eq!(admin.status, 200, "{}", admin.raw);
    let ids: Vec<&str> = admin
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&org.to_string().as_str()));

    let member = api.get(MEMBER, LIST).await;
    assert_eq!(member.status, 200, "{}", member.raw);
    let list = member.body.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], mine.id.to_string());
    assert_eq!(list[0]["owner"]["name"], "Tom Becker");
    assert_eq!(list[0]["provider_name"], "Fake mine");
    assert_eq!(list[0]["streams"][0]["stream"], "items");
}

#[tokio::test]
async fn guest_and_agent_forbidden() {
    let w = World::new().await;
    let id = w.connect_fake("org-1").await;
    let api = Api::new(&w);
    for token in [GUEST, AGENT] {
        assert_eq!(api.get(token, CATALOG).await.status, 403, "{token} catalog");
        assert_eq!(api.get(token, LIST).await.status, 403, "{token} list");
        let r = api.post(token, CONNECT, fake_body("x", "t")).await;
        assert!(
            r.status == 403 || r.status == 400,
            "{token} connect {}",
            r.status
        );
        let r = api
            .post(token, &format!("{LIST}/{id}:disconnect"), json!({}))
            .await;
        assert!(
            r.status == 403 || r.status == 404 || r.status == 400,
            "{token} disconnect {}",
            r.status
        );
    }
    assert_eq!(w.status_of(id).await, "active");
}

#[tokio::test]
async fn connect_requires_admin_and_step_up() {
    let w = World::new().await;
    let api = Api::new(&w);
    let r = api.post(MEMBER, CONNECT, fake_body("a1", "t")).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.body["code"], "forbidden");
    let r = api.post(ADMIN_OLD, CONNECT, fake_body("a1", "t")).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.body["code"], "step_up_required", "{}", r.raw);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.connection")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "nothing is stored by a refused connect");

    let r = api.post(ADMIN_STEP, CONNECT, fake_body("a1", "t")).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.body["provider"], "fake");
    assert_eq!(r.body["status"], "active");
    assert_eq!(r.body["external_account_id"], "a1");
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'integrations.connect' AND outcome = 'success'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(audit, 1);

    // reconnect with a new secret, then disconnect
    let id = r.body["id"].as_str().unwrap().to_owned();
    let r = api
        .post(
            ADMIN_STEP,
            &format!("{LIST}/{id}:connect"),
            json!({"secrets": {"token": "t2"}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let r = api
        .post(ADMIN_OLD, &format!("{LIST}/{id}:disconnect"), json!({}))
        .await;
    assert_eq!(r.body["code"], "step_up_required");
    let r = api
        .post(ADMIN_STEP, &format!("{LIST}/{id}:disconnect"), json!({}))
        .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.body["status"], "revoked");
    for action in ["integrations.reconnect", "integrations.disconnect"] {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = $1")
            .bind(action)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 1, "{action}");
    }
}

#[tokio::test]
async fn connect_validation_errors_carry_stable_codes() {
    let w = World::new().await;
    let api = Api::new(&w);
    let cases = [
        (
            json!({"provider": "nope", "scope_kind": "org"}),
            422,
            "unknown_provider",
        ),
        (
            json!({"provider": "fake", "scope_kind": "org", "config": {"bad": 1}, "secrets": {"token": "t"}}),
            422,
            "invalid_config",
        ),
        (
            json!({"provider": "fake", "scope_kind": "org", "config": {"account_id": "a"}}),
            422,
            "missing_secret",
        ),
        (
            json!({"provider": "fake", "scope_kind": "user", "config": {"account_id": "a"}, "secrets": {"token": "t"}}),
            422,
            "unsupported_scope",
        ),
    ];
    for (body, status, reason) in cases {
        let r = api.post(ADMIN_STEP, CONNECT, body).await;
        assert_eq!(r.status, status, "{reason}: {}", r.raw);
        assert_eq!(r.body["reason"], reason, "{}", r.raw);
    }
    let r = api
        .post(
            ADMIN_STEP,
            CONNECT,
            json!({"provider": "fake", "scope_kind": "org", "extra": 1}),
        )
        .await;
    assert_eq!(r.status, 400, "unknown fields are refused: {}", r.raw);
}

#[tokio::test]
async fn connect_without_key_is_409() {
    let w = World::with_config(serde_json::from_value(json!({})).unwrap()).await;
    let api = Api::new(&w);
    let r = api.post(ADMIN_STEP, CONNECT, fake_body("a1", "t")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.body["reason"], "integrations_key_missing");
    let catalog = api.get(ADMIN_STEP, CATALOG).await;
    assert_eq!(catalog.body[0]["configured"], false);
}

#[tokio::test]
async fn connect_never_echoes_secrets() {
    let w = World::new().await;
    let api = Api::new(&w);
    let secret = "s3cr3t-value-never-echoed";
    let ok = api.post(ADMIN_STEP, CONNECT, fake_body("a1", secret)).await;
    assert_eq!(ok.status, 200, "{}", ok.raw);
    assert!(!ok.raw.contains(secret));
    let id = ok.body["id"].as_str().unwrap().to_owned();
    for r in [
        api.post(ADMIN_STEP, CONNECT, fake_body("a1", secret)).await,
        api.post(
            ADMIN_STEP,
            CONNECT,
            json!({"provider": "fake", "scope_kind": "org", "config": {"bad": 1},
                   "secrets": {"token": secret, "unknown": secret}}),
        )
        .await,
        api.post(
            ADMIN_STEP,
            CONNECT,
            json!({"provider": "fake", "scope_kind": "org", "secrets": {"token": secret}, "nope": 1}),
        )
        .await,
        api.post(
            ADMIN_STEP,
            &format!("{LIST}/{id}:connect"),
            json!({"secrets": {"token": secret}}),
        )
        .await,
        api.get(ADMIN_STEP, LIST).await,
    ] {
        assert!(!r.raw.contains(secret), "echoed: {}", r.raw);
    }
    let row = format!(
        "{:?}",
        wrapt_integrations_api::dto::SecretValue::new(secret)
    );
    assert!(!row.contains(secret));
}

#[tokio::test]
async fn disconnect_unknown_is_404() {
    let w = World::new().await;
    let org = w.connect_fake("org-1").await;
    let api = Api::new(&w);
    let missing = Uuid::now_v7();
    let r = api
        .post(
            ADMIN_STEP,
            &format!("{LIST}/{missing}:disconnect"),
            json!({}),
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.raw);
    // a member cannot see an org connection: also 404, and nothing changes
    let r = api
        .post(MEMBER, &format!("{LIST}/{org}:disconnect"), json!({}))
        .await;
    assert_eq!(r.status, 404, "{}", r.raw);
    assert_eq!(w.status_of(org).await, "active");
    let r = api
        .post(
            ADMIN_STEP,
            &format!("{LIST}/not-a-uuid:disconnect"),
            json!({}),
        )
        .await;
    assert_eq!(r.status, 404, "{}", r.raw);
    let r = api
        .post(ADMIN_STEP, &format!("{LIST}/{missing}:connect"), json!({}))
        .await;
    assert_eq!(r.status, 404, "{}", r.raw);
}

#[tokio::test]
async fn webhook_path_only_for_admins() {
    let w = World::new().await;
    let id = w.connect_hooked("org-1").await;
    let token = w.webhook_token(id).await;
    let api = Api::new(&w);
    let admin = api.get(ADMIN_STEP, LIST).await;
    assert_eq!(admin.body[0]["webhook_path"], format!("/v1/fake/{token}"));
    // a member sees only their own user connections, so never an org webhook path
    let member = api.get(MEMBER, LIST).await;
    assert!(!member.raw.contains(&token));
    let mut secrets = std::collections::BTreeMap::new();
    secrets.insert("token".to_owned(), SecretValue::new("t"));
    wrapt_integrations_api::IntegrationsService::connect(
        &w.svc,
        &w.member(),
        ConnectRequest {
            provider: "mine".to_owned(),
            scope_kind: ScopeKind::User,
            config: json!({"account_id": "tom"}).as_object().cloned().unwrap(),
            secrets,
        },
    )
    .await
    .unwrap();
    let member = api.get(MEMBER, LIST).await;
    assert_eq!(member.body.as_array().unwrap().len(), 1);
    assert!(member.body[0]["webhook_path"].is_null());
}
