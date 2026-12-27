//! Decision (e) through the assembled app and the real review gate: an agent's commitments
//! answer `202 proposed` and change nothing until a person approves, a direct-write grant and a
//! direct C8 `submit` end in review all the same, descriptive edits stay direct, a token that
//! denies writes is kept, and approval applies the change.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::AgentKind;
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
};
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_http::{HttpApp, HttpContext, layers};

use crate::api_campaigns::client::{Api, Reply};
use crate::support::{TOM, send};

const DIRECT: &str = "thread-direct";
const DENY: &str = "thread-deny";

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

struct Replays;

impl wrapt_http::idempotency::ReplayGuard for Replays {
    fn may_replay<'a>(
        &'a self,
        _current: &'a Authenticated,
        stored: &'a wrapt_http::idempotency::StoredOutcome,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<bool, wrapt_http::ApiError>> + Send + 'a>,
    > {
        let declared = !stored.resource_ids.is_empty();
        Box::pin(async move { Ok(declared) })
    }
}

/// An agent acting for Tom, backed by a real grant so the gate finds its policies.
async fn agent(api: &Api, reference: &str, mode: PolicyMode) -> Authenticated {
    let creds = crate::support::mcp::agent_with_subject(
        &api.t,
        TOM,
        &format!("sandbox-{reference}"),
        reference,
        crate::support::mcp::AgentProfile {
            toolsets: &[],
            scopes: &[
                "campaigns:read",
                "campaigns:write",
                "product:read",
                "review:read",
                "review:write",
            ],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*": {"mode": mode.as_str()}}),
        },
    )
    .await;
    let info = wrapt_core::actor::AgentInfo {
        kind: AgentKind::Thread,
        reference: reference.parse().unwrap(),
        grant_id: creds.grant_id,
        provider: "claude_code".to_owned(),
    };
    let mut principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new().with(PolicyKey::Any, mode)),
    );
    principal.scopes = Some(
        [
            "campaigns:read",
            "campaigns:write",
            "product:read",
            "review:read",
            "review:write",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect(),
    );
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    }
}

struct Agents {
    app: HttpApp,
}

impl Agents {
    async fn new(api: &Api) -> Self {
        let tokens = Tokens(HashMap::from([
            (
                DIRECT.to_owned(),
                agent(api, "TH-1", PolicyMode::Direct).await,
            ),
            (DENY.to_owned(), agent(api, "TH-2", PolicyMode::Deny).await),
        ]));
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
        .with_idempotency(platform.db.clone(), Some(Arc::new(Replays)));
        Self {
            app: layers::apply(parts.router, &parts.routes, Arc::new(context)),
        }
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        version: Option<u64>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("idempotency-key", Uuid::now_v7().to_string());
        if let Some(v) = version {
            b = b.header("if-match", format!("\"{v}\""));
        }
        let request = match &body {
            Some(json) => {
                let bytes = serde_json::to_vec(json).unwrap();
                b.header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len())
                    .body(Body::from(bytes))
                    .unwrap()
            }
            None => b.body(Body::empty()).unwrap(),
        };
        let response = send(&self.app, request, None).await;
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
}

/// A planned campaign owned by Tom with a goal, ready to launch.
async fn planned(api: &Api) -> String {
    api.metric().await;
    let r = api
        .create(
            &api.tom,
            json!({
                "name": "Spring launch webinar", "type": "webinar", "slug": "spring-launch",
                "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin"],
                "goal": {"metric_key": "MET-1", "target": 100.0, "due_date": "2026-12-15"},
            }),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    let key = r.body["key"].as_str().unwrap().to_owned();
    let version = r.body["version"].as_u64().unwrap();
    let r = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[("if-match", &format!("\"{version}\""))],
            Some(json!({"not_trackable_reason": "Printed flyers only"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let r = api.act(&api.tom, &key, "plan", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.show());
    key
}

async fn read(api: &Api, key: &str) -> Reply {
    api.get(&api.tom, key, "").await
}

async fn approve(api: &Api, proposal: &str) -> (u16, Value) {
    let uri = format!("/api/v1/review/proposals/{proposal}");
    let p = api
        .call(
            &api.tom,
            "GET",
            "/api/v1/review/proposals/{key}",
            &uri,
            &[],
            None,
        )
        .await;
    assert_eq!(p.status, 200, "{}", p.show());
    let version = p.body["version"].as_u64().unwrap();
    let r = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/review/proposals/{key}:approve",
            &format!("{uri}:approve"),
            &[
                ("if-match", &format!("\"{version}\"")),
                ("idempotency-key", &Uuid::now_v7().to_string()),
            ],
            Some(json!({})),
        )
        .await;
    (r.status, r.body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_commitments_are_202_and_change_nothing_until_approved() {
    let api = Api::new().await;
    let key = planned(&api).await;
    let agents = Agents::new(&api).await;
    let uri = format!("/api/v1/campaigns/{key}");
    let before = read(&api, &key).await;
    let v = before.body["version"].as_u64().unwrap();

    // A budget change: held, with the proposal key and its review URL.
    let (status, body) = agents
        .call(
            DIRECT,
            "PATCH",
            &uri,
            Some(v),
            Some(json!({"budget_planned": {"amount_minor": 5000, "currency": "USD"}})),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["status"], "proposed");
    let budget = body["proposal"].as_str().unwrap().to_owned();
    assert_eq!(body["review_url"], format!("/review/{budget}"));
    // A goal and a lifecycle action.
    let (status, body) = agents
        .call(
            DIRECT,
            "POST",
            &format!("{uri}/goals"),
            Some(v),
            Some(json!({"metric_key": "MET-1", "target": 250.0, "due_date": "2026-12-20"})),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    let goal = body["proposal"].as_str().unwrap().to_owned();
    let (status, body) = agents
        .call(
            DIRECT,
            "POST",
            &format!("{uri}:launch"),
            Some(v),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    let launch = body["proposal"].as_str().unwrap().to_owned();

    // Nothing moved.
    let now = read(&api, &key).await;
    assert_eq!(now.body["version"], before.body["version"]);
    assert_eq!(now.body["status"], "planned");
    assert_eq!(now.body["budget_planned"], Value::Null);
    assert_eq!(now.body["goal"]["target"], 100.0);

    // Approval applies each through the module's handler.
    for p in [&budget, &goal] {
        let (s, b) = approve(&api, p).await;
        assert_eq!(s, 200, "{b}");
    }
    api.drain().await;
    let now = read(&api, &key).await;
    assert_eq!(
        now.body["budget_planned"]["amount_minor"],
        5000,
        "{}",
        now.show()
    );
    assert_eq!(now.body["goal"]["target"], 250.0);
    assert_eq!(now.body["goal"]["version"], 2);
    // The launch proposal named the version before the other two; the reviewer's approval
    // rebases it onto the current version and applies it.
    let (s, b) = approve(&api, &launch).await;
    assert_eq!(s, 200, "{b}");
    api.drain().await;
    assert_eq!(read(&api, &key).await.body["status"], "live");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_lifecycle_proposal_moves_the_campaign() {
    let api = Api::new().await;
    let key = planned(&api).await;
    let agents = Agents::new(&api).await;
    let v = read(&api, &key).await.body["version"].as_u64().unwrap();
    let (status, body) = agents
        .call(
            DIRECT,
            "POST",
            &format!("/api/v1/campaigns/{key}:launch"),
            Some(v),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    let proposal = body["proposal"].as_str().unwrap().to_owned();
    let (s, b) = approve(&api, &proposal).await;
    assert_eq!(s, 200, "{b}");
    api.drain().await;
    assert_eq!(read(&api, &key).await.body["status"], "live");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_grant_through_c8_submit_still_ends_in_review() {
    let api = Api::new().await;
    let key = planned(&api).await;
    let agents = Agents::new(&api).await;
    let before = read(&api, &key).await;
    let v = before.body["version"].as_u64().unwrap();
    for (kind, payload) in [
        (
            "campaigns.commitment",
            json!({"patch": {"budget_planned": {"amount_minor": 1, "currency": "USD"}}, "goal": null, "base_version": v}),
        ),
        (
            "campaigns.transition",
            json!({"action": "launch", "input": null, "base_version": v}),
        ),
    ] {
        let (status, body) = agents
            .call(
                DIRECT,
                "POST",
                "/api/v1/review/proposals",
                None,
                Some(json!({
                    "kind": kind, "target_ref": key, "payload": payload,
                    "idempotency_key": Uuid::now_v7().to_string(),
                })),
            )
            .await;
        assert_eq!(status, 201, "{kind}: {body}");
        assert_eq!(body["state"], "pending", "{kind}: {body}");
        assert!(body["applied"].is_null(), "{kind}: {body}");
    }
    let now = read(&api, &key).await;
    assert_eq!(now.body["version"], before.body["version"]);
    assert_eq!(now.body["status"], "planned");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn descriptive_edits_stay_direct_deletes_are_refused_and_a_deny_token_is_kept() {
    let api = Api::new().await;
    let key = planned(&api).await;
    let agents = Agents::new(&api).await;
    let uri = format!("/api/v1/campaigns/{key}");
    let v = read(&api, &key).await.body["version"].as_u64().unwrap();
    let (status, body) = agents
        .call(
            DIRECT,
            "PATCH",
            &uri,
            Some(v),
            Some(json!({"audience": "Founders"})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["audience"], "Founders");
    let (status, body) = agents.call(DIRECT, "DELETE", &uri, Some(v + 1), None).await;
    assert_eq!(
        (status, body["module_code"].as_str()),
        (403, Some("campaigns.agent_unsupported")),
        "{body}"
    );
    // The token that denies writes cannot propose either.
    let (status, body) = agents
        .call(
            DENY,
            "PATCH",
            &uri,
            Some(v + 1),
            Some(json!({"start": "2026-11-11"})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = agents
        .call(
            DENY,
            "POST",
            &format!("{uri}:launch"),
            Some(v + 1),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    // The same budget change by a person is direct.
    let r = api
        .send(
            &api.tom,
            "PATCH",
            &key,
            "",
            &[("if-match", &format!("\"{}\"", v + 1))],
            Some(json!({"budget_planned": {"amount_minor": 9, "currency": "USD"}})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    // The agent's audit rows: applied, refused, and nothing for a person.
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, outcome FROM campaigns.agent_action ORDER BY created_at, id",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("update".to_owned(), "applied".to_owned()),
            ("delete".to_owned(), "refused".to_owned()),
            ("update".to_owned(), "refused".to_owned()),
            ("act:launch".to_owned(), "refused".to_owned()),
        ]
    );
}
