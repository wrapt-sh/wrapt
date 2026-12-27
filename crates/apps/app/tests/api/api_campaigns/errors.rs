//! Error bodies: module codes, status mapping, visibility, the kill switch, agents and the
//! methods the module does not have.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
};
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_http::{HttpApp, HttpContext, layers};

use crate::api_campaigns::client::Api;
use crate::support::{TOM, send};

#[tokio::test]
async fn module_codes_ride_on_the_platform_problem() {
    let api = Api::new().await;
    let tom = &api.tom;
    let r = api
        .create(tom, json!({"name": "One", "slug": "taken-slug"}))
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    // Slug taken.
    let r = api
        .create(tom, json!({"name": "Two", "slug": "taken-slug"}))
        .await;
    assert_eq!((r.status, r.code()), (409, "conflict"), "{}", r.show());
    assert_eq!(r.body["module_code"], "campaigns.slug_taken");
    // Invalid input keeps the platform's field errors.
    let r = api.create(tom, json!({"name": ""})).await;
    assert_eq!(
        (r.status, r.code()),
        (422, "validation_failed"),
        "{}",
        r.show()
    );
    assert_eq!(r.body["errors"][0]["pointer"], "/name");
    // Planning a draft without channels fails the channels guard.
    let r = api
        .create(tom, json!({"name": "Bare", "start": "2026-11-10"}))
        .await;
    let key = r.body["key"].as_str().unwrap().to_owned();
    let r = api.act(tom, &key, "plan", json!({})).await;
    assert_eq!(
        (
            r.status,
            r.body["module_code"].as_str(),
            r.body["guard"].as_str()
        ),
        (409, Some("campaigns.guard_failed"), Some("channels")),
        "{}",
        r.show()
    );
    // Launching a draft is not a transition.
    let r = api.act(tom, &key, "launch", json!({})).await;
    assert_eq!(
        (r.status, r.body["module_code"].as_str()),
        (409, Some("campaigns.invalid_transition")),
        "{}",
        r.show()
    );
    // A goal after launch needs a reason; an unknown metric is unprocessable.
    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/goals",
            &[],
            Some(json!({"metric_key": "MET-404", "target": 1.0, "due_date": "2026-12-31"})),
        )
        .await;
    assert_eq!(
        (r.status, r.body["module_code"].as_str()),
        (422, Some("campaigns.unknown_metric")),
        "{}",
        r.show()
    );
    // Unknown fields are refused with the valid ones listed (ADR-0004).
    let r = api.create(tom, json!({"name": "X", "colour": "red"})).await;
    assert_eq!((r.status, r.code()), (400, "unknown_field"), "{}", r.show());
}

#[tokio::test]
async fn only_an_administrator_deletes_and_no_put_exists() {
    let api = Api::new().await;
    let r = api.create(&api.tom, json!({"name": "Doomed"})).await;
    let key = r.body["key"].as_str().unwrap().to_owned();
    let r = api
        .send(&api.tom, "DELETE", &key, "", &[("if-match", "\"1\"")], None)
        .await;
    assert_eq!(r.status, 403, "{}", r.show());
    assert_eq!(r.body["module_code"], "campaigns.not_admin");
    let r = api
        .send(
            &api.maya,
            "DELETE",
            &key,
            "",
            &[("if-match", "\"1\"")],
            None,
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.show());
    let r = api.get(&api.maya, &key, "").await;
    assert_eq!(r.status, 404);
    // The document has no PUT, so the raw request goes around the spec check.
    let status = api
        .raw(
            &api.maya,
            "PUT",
            "/api/v1/campaigns/MC-1",
            json!({"name": "x"}),
        )
        .await;
    assert_eq!(status, 405);
}

#[tokio::test]
async fn a_restricted_campaign_is_not_found_for_a_non_member() {
    let api = Api::new().await;
    let r = api
        .create(
            &api.tom,
            json!({"name": "Quiet launch", "visibility": "restricted"}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    let key = r.body["key"].as_str().unwrap().to_owned();
    assert_eq!(api.get(&api.tom, &key, "").await.status, 200);
    for suffix in [
        "",
        "/goals",
        "/links",
        "/spend",
        "/tasks",
        "/readouts",
        ":headline",
    ] {
        let r = api.get(&api.ann, &key, suffix).await;
        assert_eq!(
            (r.status, r.code()),
            (404, "not_found"),
            "GET {suffix}: {}",
            r.show()
        );
    }
    let r = api.act(&api.ann, &key, "plan", json!({})).await;
    assert_eq!(r.status, 404, "{}", r.show());
    // The list does not show it either.
    let r = api
        .call(
            &api.ann,
            "GET",
            "/api/v1/campaigns",
            "/api/v1/campaigns",
            &[],
            None,
        )
        .await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 0);
    // Joining the team opens it.
    let r = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"team": [crate::api_campaigns::client::ANN]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(api.get(&api.ann, &key, "").await.status, 200);
}

#[tokio::test]
async fn the_kill_switch_answers_503_and_a_guest_cannot_create() {
    let api = Api::new().await;
    let r = api.create(&api.gus, json!({"name": "Guest idea"})).await;
    assert_eq!((r.status, r.code()), (403, "forbidden"), "{}", r.show());
    api.gate(false).await;
    let r = api.create(&api.tom, json!({"name": "Off"})).await;
    assert_eq!(
        (r.status, r.code()),
        (503, "service_unavailable"),
        "{}",
        r.show()
    );
    let r = api
        .call(
            &api.tom,
            "GET",
            "/api/v1/campaigns",
            "/api/v1/campaigns",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 503, "{}", r.show());
    api.gate(true).await;
    assert_eq!(
        api.create(&api.tom, json!({"name": "On"})).await.status,
        201
    );
}

// ---- Agents: an If-Match version is required ---------------------------------------------------

struct Tokens(HashMap<String, Authenticated>);

impl Authenticator for Tokens {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        let result = match &credentials.authorization {
            Some(Authorization::Bearer(token)) => {
                self.0.get(token).cloned().ok_or(AuthError::Unauthenticated)
            }
            _ => Err(AuthError::Unauthenticated),
        };
        Box::pin(async move { result })
    }
}

fn agent_app(api: &Api) -> HttpApp {
    let mut principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            Uuid::now_v7().into(),
            "TH-1".parse().unwrap(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Direct)),
    );
    principal.scopes = Some(
        ["campaigns:read", "campaigns:write"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect(),
    );
    let tokens = Tokens(HashMap::from([(
        "agent".to_owned(),
        Authenticated {
            principal: Arc::new(principal),
            credential_id: Uuid::now_v7(),
            access_fingerprint: "fp-fictional".to_owned(),
            csrf_token: None,
        },
    )]));
    let readiness = wrapt_app::http::Readiness::new();
    readiness.set_ready();
    let parts = wrapt_app::http::api_router(&api.t.app, &readiness)
        .split()
        .unwrap();
    let platform = &api.t.app.platform;
    let context = HttpContext::new(
        platform.http.clone(),
        Arc::new(tokens),
        platform.clock.clone(),
    )
    .with_idempotency(platform.db.clone(), None);
    layers::apply(parts.router, &parts.routes, Arc::new(context))
}

async fn as_agent(
    app: &HttpApp,
    method: &str,
    uri: &str,
    version: Option<u64>,
    body: Value,
) -> (u16, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, "Bearer agent")
        .header("idempotency-key", Uuid::now_v7().to_string());
    if let Some(v) = version {
        b = b.header("if-match", format!("\"{v}\""));
    }
    let bytes = serde_json::to_vec(&body).unwrap();
    let request = b
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap();
    let response = send(app, request, None).await;
    let status = response.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn an_agent_must_send_if_match_and_may_edit_descriptions_directly() {
    let api = Api::new().await;
    let r = api.create(&api.tom, json!({"name": "Agent target"})).await;
    let key = r.body["key"].as_str().unwrap().to_owned();
    let app = agent_app(&api);
    let uri = format!("/api/v1/campaigns/{key}");
    let (status, body) = as_agent(&app, "PATCH", &uri, None, json!({"audience": "Founders"})).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (428, Some("precondition_required")),
        "{body}"
    );
    let (status, body) = as_agent(
        &app,
        "PATCH",
        &uri,
        Some(1),
        json!({"audience": "Founders"}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["audience"], "Founders");
}
