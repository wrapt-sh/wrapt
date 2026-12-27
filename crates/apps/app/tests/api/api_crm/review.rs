//! Agent writes through the real review gate (CC4 G3, D16): a version is required,
//! a thread follows its grant, Won and Lost and every loop write are held for review, the
//! generic submission cannot be used to get around a loop's floor, and approval applies.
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

use super::fixture::World;
use crate::support::{TOM, send};

pub(super) const THREAD_DIRECT: &str = "thread-direct";
pub(super) const THREAD_REVIEW: &str = "thread-review";
pub(super) const LOOP_DIRECT: &str = "loop-direct";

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

/// A caller backed by a real grant, so the gate finds its policies and guards.
async fn agent(w: &World, kind: AgentKind, reference: &str, mode: PolicyMode) -> Authenticated {
    let creds = crate::support::mcp::agent_with_subject(
        &w.t,
        TOM,
        &format!("sandbox-{reference}").replace('/', "-"),
        reference,
        crate::support::mcp::AgentProfile {
            toolsets: &["crm", "crm-write"],
            scopes: &["crm:read", "crm:write", "review:read", "review:write"],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*": {"mode": mode.as_str()}}),
        },
    )
    .await;
    let info = wrapt_core::actor::AgentInfo {
        kind,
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
        ["crm:read", "crm:write", "review:read", "review:write"]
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

pub(super) struct Agents {
    app: HttpApp,
}

pub(super) struct Answer {
    pub(super) status: u16,
    pub(super) body: Value,
}

impl Agents {
    pub(super) async fn new(w: &World) -> Self {
        let tokens = Tokens(HashMap::from([
            (
                THREAD_DIRECT.to_owned(),
                agent(w, AgentKind::Thread, "TH-1", PolicyMode::Direct).await,
            ),
            (
                THREAD_REVIEW.to_owned(),
                agent(w, AgentKind::Thread, "TH-2", PolicyMode::Review).await,
            ),
            (
                LOOP_DIRECT.to_owned(),
                agent(w, AgentKind::LoopRun, "L-3/run-42", PolicyMode::Direct).await,
            ),
        ]));
        let readiness = wrapt_app::http::Readiness::new();
        readiness.set_ready();
        let parts = wrapt_app::http::api_router(&w.t.app, &readiness)
            .split()
            .unwrap();
        let platform = &w.t.app.platform;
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

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn call(
        &self,
        w: &World,
        token: &str,
        method: &str,
        template: &str,
        uri: &str,
        version: Option<u64>,
        body: Option<Value>,
    ) -> Answer {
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
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        if !body.is_null() && (200..=202).contains(&status) {
            w.check(method, template, status, &body);
        }
        Answer { status, body }
    }
}

async fn stage_of(w: &World, deal: &str) -> String {
    let (s, d) = w
        .get(
            &w.maya,
            "/api/v1/deals/{key}",
            &format!("/api/v1/deals/{deal}"),
        )
        .await;
    assert_eq!(s, 200, "{d}");
    d["stage"].as_str().unwrap().to_owned()
}

async fn version_of(w: &World, deal: &str) -> u64 {
    let (_, d) = w
        .get(
            &w.maya,
            "/api/v1/deals/{key}",
            &format!("/api/v1/deals/{deal}"),
        )
        .await;
    d["version"].as_u64().unwrap()
}

async fn approve(w: &World, proposal: &str) -> (u16, Value) {
    let (s, p) = w
        .get(
            &w.tom,
            "/api/v1/review/proposals/{key}",
            &format!("/api/v1/review/proposals/{proposal}"),
        )
        .await;
    assert_eq!(s, 200, "{p}");
    let version = p["version"].as_u64().unwrap();
    let r = w
        .send(
            &w.tom,
            "POST",
            "/api/v1/review/proposals/{key}:approve",
            &format!("/api/v1/review/proposals/{proposal}:approve"),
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
async fn an_agent_update_needs_the_version_it_overwrites() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let agents = Agents::new(&w).await;
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "PATCH",
            "/api/v1/deals/{key}",
            "/api/v1/deals/D-1",
            None,
            Some(json!({"source": "referral"})),
        )
        .await;
    assert_eq!(a.status, 428, "{}", a.body);
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            None,
            Some(json!({"outcome": "won"})),
        )
        .await;
    assert_eq!(a.status, 428, "{}", a.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_threads_open_stage_move_follows_its_grant() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let agents = Agents::new(&w).await;
    let moved = |stage: &'static str| json!({"stage": stage});
    // Direct: applied at once.
    let v = version_of(&w, "D-1").await;
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "POST",
            "/api/v1/deals/{key}:move",
            "/api/v1/deals/D-1:move",
            Some(v),
            Some(moved("contacted")),
        )
        .await;
    assert_eq!(a.status, 200, "{}", a.body);
    assert_eq!(stage_of(&w, "D-1").await, "contacted");
    // Review: a proposal; the board is unchanged until it is approved.
    let v = version_of(&w, "D-1").await;
    let a = agents
        .call(
            &w,
            THREAD_REVIEW,
            "POST",
            "/api/v1/deals/{key}:move",
            "/api/v1/deals/D-1:move",
            Some(v),
            Some(moved("demo")),
        )
        .await;
    assert_eq!(a.status, 202, "{}", a.body);
    assert_eq!(a.body["status"], "proposed");
    let key = a.body["proposal"].as_str().unwrap().to_owned();
    assert_eq!(a.body["review_url"], format!("/review/{key}"));
    assert_eq!(stage_of(&w, "D-1").await, "contacted");
    let (s, b) = approve(&w, &key).await;
    assert_eq!(s, 200, "{b}");
    w.drain().await;
    assert_eq!(stage_of(&w, "D-1").await, "demo");
    let (s, board) = w
        .get(
            &w.maya,
            "/api/v1/crm/pipelines/{slug}/board",
            "/api/v1/crm/pipelines/sales/board",
        )
        .await;
    assert_eq!(s, 200, "{board}");
    let demo = board["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["key"] == "demo")
        .unwrap();
    assert_eq!(demo["cards"][0]["deal"], "D-1", "{board}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn won_and_lost_are_always_proposed_and_a_stale_version_is_a_conflict() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let agents = Agents::new(&w).await;
    let v = version_of(&w, "D-1").await;
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(v),
            Some(json!({"outcome": "lost", "reason": "Building in-house"})),
        )
        .await;
    assert_eq!(a.status, 202, "{}", a.body);
    assert_eq!(stage_of(&w, "D-1").await, "inbound");
    let key = a.body["proposal"].as_str().unwrap().to_owned();
    let (s, b) = approve(&w, &key).await;
    assert_eq!(s, 200, "{b}");
    w.drain().await;
    assert_eq!(stage_of(&w, "D-1").await, "lost");
    // An old version is refused before anything is stored.
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "PATCH",
            "/api/v1/deals/{key}",
            "/api/v1/deals/D-1",
            Some(v),
            Some(json!({"source": "x"})),
        )
        .await;
    assert!(matches!(a.status, 409 | 412), "{} {}", a.status, a.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_loop_runs_writes_always_land_in_review() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let agents = Agents::new(&w).await;
    // An upsert of a new company.
    let a = agents
        .call(
            &w,
            LOOP_DIRECT,
            "POST",
            "/api/v1/companies",
            "/api/v1/companies",
            None,
            Some(json!({"name": "Tessellate AI", "website": "tessellate-ai.example"})),
        )
        .await;
    assert_eq!(a.status, 202, "{}", a.body);
    let created = a.body["proposal"].as_str().unwrap().to_owned();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.company")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
    // A change of an existing company.
    let (_, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    let a = agents
        .call(
            &w,
            LOOP_DIRECT,
            "PATCH",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-1",
            c["version"].as_u64(),
            Some(json!({"source": "annual report"})),
        )
        .await;
    assert_eq!(a.status, 202, "{}", a.body);
    let (_, same) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(same["source"], Value::Null);
    // Approval applies and the company exists.
    let (s, b) = approve(&w, &created).await;
    assert_eq!(s, 200, "{b}");
    w.drain().await;
    let (s, made) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-2")
        .await;
    assert_eq!(s, 200, "{made}");
    assert_eq!(made["name"], "Tessellate AI");
    assert_eq!(made["origin"], "loop");
    // Standalone persons and deals have no proposal kind: a loop cannot write them at all.
    let a = agents
        .call(
            &w,
            LOOP_DIRECT,
            "POST",
            "/api/v1/people",
            "/api/v1/people",
            None,
            Some(json!({"full_name": "Jonas Example"})),
        )
        .await;
    assert_eq!(a.status, 403, "{}", a.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_generic_submission_cannot_get_a_loop_around_review() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let agents = Agents::new(&w).await;
    let (_, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    let (_, d) = w
        .get(&w.maya, "/api/v1/deals/{key}", "/api/v1/deals/D-1")
        .await;
    let drafts = [
        json!({"kind": "crm.field", "target_ref": "C-1", "payload": {"changes": {"source": "annual report"}, "base_version": c["version"]}}),
        json!({"kind": "crm.deal_close", "target_ref": "D-1", "payload": {"outcome": "won", "base_version": d["version"]}}),
        json!({"kind": "crm.create", "payload": {"entity": "company", "company": {"name": "Tessellate AI"}}}),
    ];
    let mut keys = Vec::new();
    for draft in drafts {
        let mut body = draft;
        body["idempotency_key"] = json!(Uuid::now_v7().to_string());
        let a = agents
            .call(
                &w,
                LOOP_DIRECT,
                "POST",
                "/api/v1/review/proposals",
                "/api/v1/review/proposals",
                None,
                Some(body.clone()),
            )
            .await;
        assert_eq!(a.status, 201, "{} {}", body["kind"], a.body);
        assert_eq!(a.body["state"], "pending", "{}", a.body);
        keys.push(a.body["key"].as_str().unwrap().to_owned());
    }
    // Nothing changed before approval.
    let (_, c2) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(c2["source"], Value::Null);
    assert_eq!(stage_of(&w, "D-1").await, "inbound");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.company")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
    // A reviewer's approval applies the field change.
    let (s, b) = approve(&w, &keys[0]).await;
    assert_eq!(s, 200, "{b}");
    w.drain().await;
    let (_, c3) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(c3["source"], "annual report");
    assert_eq!(c3["fields"]["source"]["source"]["kind"], "loop", "{c3}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_value_edit_is_always_held_for_review() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let agents = Agents::new(&w).await;
    // REST: a direct grant still gets a proposal for the amount.
    let v = version_of(&w, "D-1").await;
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "PATCH",
            "/api/v1/deals/{key}",
            "/api/v1/deals/D-1",
            Some(v),
            Some(json!({"value_cents": 77_700})),
        )
        .await;
    assert_eq!(a.status, 202, "{}", a.body);
    assert_eq!(a.body["status"], "proposed");
    // The generic submission is held as well.
    let (_, d) = w
        .get(&w.maya, "/api/v1/deals/{key}", "/api/v1/deals/D-1")
        .await;
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "POST",
            "/api/v1/review/proposals",
            "/api/v1/review/proposals",
            None,
            Some(json!({
                "kind": "crm.field", "target_ref": "D-1",
                "payload": {"changes": {"value_cents": 88_800}, "base_version": d["version"]},
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await;
    assert_eq!(a.status, 201, "{}", a.body);
    assert_eq!(a.body["state"], "pending", "{}", a.body);
    let (_, d) = w
        .get(&w.maya, "/api/v1/deals/{key}", "/api/v1/deals/D-1")
        .await;
    assert_eq!(d["value_cents"], Value::Null, "{d}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_cannot_delete_restore_export_override_or_rename_stages() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    w.company(json!({"name": "Driftwood CMS"})).await;
    let (s, _) = w
        .call(
            &w.maya,
            "DELETE",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-2",
            None,
        )
        .await;
    assert_eq!(s, 204);
    let agents = Agents::new(&w).await;
    let (_, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    for (method, template, uri, version, body) in [
        (
            "DELETE",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-1",
            c["version"].as_u64(),
            None,
        ),
        (
            "POST",
            "/api/v1/companies/{key}:restore",
            "/api/v1/companies/C-2:restore",
            None,
            None,
        ),
        (
            "GET",
            "/api/v1/crm/export",
            "/api/v1/crm/export?entity=companies",
            None,
            None,
        ),
        (
            "POST",
            "/api/v1/crm/match-overrides",
            "/api/v1/crm/match-overrides",
            None,
            Some(
                json!({"subject_kind": "domain", "subject_key": "northwind.example", "target": "C-1"}),
            ),
        ),
        (
            "PATCH",
            "/api/v1/crm/pipelines/{slug}/stages/{key}",
            "/api/v1/crm/pipelines/sales/stages/demo",
            None,
            Some(json!({"name": "Shown"})),
        ),
    ] {
        let a = agents
            .call(&w, THREAD_DIRECT, method, template, uri, version, body)
            .await;
        // A trashed company is not even visible to an agent's restore.
        let allowed: &[u16] = if uri.ends_with(":restore") {
            &[403, 404]
        } else {
            &[403]
        };
        assert!(
            allowed.contains(&a.status),
            "{method} {uri}: {} {}",
            a.status,
            a.body
        );
    }
    let still_deleted: bool = sqlx::query_scalar(
        "SELECT deleted_at IS NOT NULL FROM crm.company WHERE name = 'Driftwood CMS'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert!(still_deleted);
    let (_, same) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(same["deleted_at"], Value::Null);
}
