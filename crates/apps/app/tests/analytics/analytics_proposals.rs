//! `product.propose_event` and the C8 handler `product.event_definition` through the composed app
//! (plan DT6 I1, PRD-07 PA-FR-12): an agent's proposal is held for review under every grant, the
//! definition is created only when a person approves it and **as that person** (the registry
//! refuses agent contexts, so an agent's own write stays refused), and a revert deprecates it.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::integrations::{Api, Session};
use support::{TOM, session_cx};
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics_api::{AnalyticsError, EventStatus, NewEventDefinition, RegistryService};
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role, Scope, ScopeSet};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::ToolError;

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

/// Tom's thread agent with `list` scopes on the `product-write` toolset.
fn agent(api: &Api, list: &[&str]) -> Ctx {
    agent_in(api, "product-write", list)
}

fn agent_in(api: &Api, toolset: &str, list: &[&str]) -> Ctx {
    let info = AgentInfo {
        kind: AgentKind::Thread,
        reference: "TH-1".parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".to_owned(),
    };
    let scope = AgentScope::new(
        info.grant_id,
        info.reference.clone(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_toolsets([toolset]);
    let principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(list))
        .with_agent(scope);
    let clock: Arc<dyn Clock> = api.t.clock.clone();
    Ctx::builder(
        Actor::Agent {
            user_id: TOM,
            agent: info,
        },
        principal,
        clock,
    )
    .build()
    .unwrap()
}

async fn propose(api: &Api, cx: &Ctx, args: Value) -> Result<Value, ToolError> {
    api.t
        .app
        .platform
        .tools
        .call(cx, "product_propose_event", args)
        .await
        .map(|out| out.value)
}

fn service(api: &Api) -> wrapt_analytics::Service {
    let p = &api.t.app.platform;
    wrapt_analytics::service(AnalyticsDeps {
        db: p.db.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        clickhouse: p.clickhouse.clone(),
        archive: None,
        jobs: wrapt_jobs::LateJobs::new(),
    })
}

/// The analytics property that gives the namespace `toucan` its meaning.
async fn world() -> Api {
    let api = Api::new(&[]).await;
    sqlx::query(
        "INSERT INTO analytics.property
             (id, slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
         OVERRIDING SYSTEM VALUE
         VALUES (1, 'web', 'Fictional property', 'web', 'toucan', 'UTC', 1,
                 '2026-07-01T00:00:00Z', '2026-07-01T00:00:00Z', '01930000-0000-7000-8000-00000000de01')",
    )
    .execute(api.t.test.admin())
    .await
    .unwrap();
    // The web tools read the property through the directory, which needs its consent policy.
    sqlx::query(
        "INSERT INTO analytics.consent_policy
             (property_id, version, default_mode, modes, created_at)
         VALUES (1, 1, 'full', '{}', '2026-07-01T00:00:00Z')",
    )
    .execute(api.t.test.admin())
    .await
    .unwrap();
    api
}

fn event(name: &str) -> Value {
    json!({
        "namespace": "toucan", "name": name, "description": "A workspace was created",
        "source": "app", "reason": "Needed to measure activation",
        "idempotency_key": uuid::Uuid::now_v7().to_string(),
        "properties": [{"name": "plan", "value_type": "string", "required": true}],
    })
}

async fn review(api: &Api, who: &Session, verb: &str, key: &str, body: Option<Value>) -> Value {
    let (status, current, _) = api
        .call_with(
            Some(who),
            "GET",
            &format!("/api/v1/review/proposals/{key}"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{current}");
    let etag = format!("\"{}\"", current["version"]);
    let (status, done, _) = api
        .call_with(
            Some(who),
            "POST",
            &format!("/api/v1/review/proposals/{key}:{verb}"),
            Some(&body.unwrap_or_else(|| json!({}))),
            &[("if-match", etag.as_str())],
        )
        .await;
    assert!(status < 300, "{verb}: {status} {done}");
    done
}

#[tokio::test]
async fn an_agents_event_is_proposed_applied_as_the_approving_user_and_reverted() {
    let api = world().await;
    let cx = agent(&api, &["product:read", "product:write", "review:write"]);
    let svc = service(&api);
    let reader = session_cx(&api.t, TOM, Role::Member, 60);

    // Proposed, never applied, under the agent's own grant: the registry has nothing yet.
    let out = propose(&api, &cx, event("workspace_created"))
        .await
        .unwrap();
    assert_eq!(out["status"], "proposed", "{out}");
    let key = out["proposal"].as_str().unwrap().to_owned();
    assert!(key.starts_with("PC-"));
    assert_eq!(
        RegistryService::get_definition(&svc, &reader, "toucan", "workspace_created")
            .await
            .unwrap_err(),
        AnalyticsError::NotFound
    );
    // The agent's own write is still refused: only a person's context writes the registry.
    let direct = RegistryService::create_definition(
        &svc,
        &cx,
        serde_json::from_value::<NewEventDefinition>(json!({
            "namespace": "toucan", "name": "agent_direct_write"
        }))
        .unwrap(),
    )
    .await
    .unwrap_err();
    assert_eq!(direct, AnalyticsError::AgentWriteUnavailable);

    // A replay of the same request returns the same proposal (the key is the idempotency key).
    let again = propose(&api, &cx, {
        let mut args = event("workspace_created");
        args["idempotency_key"] = json!("k1");
        args
    })
    .await
    .unwrap();
    let again2 = propose(&api, &cx, {
        let mut args = event("workspace_created");
        args["idempotency_key"] = json!("k1");
        args
    })
    .await
    .unwrap();
    assert_eq!(again["proposal"], again2["proposal"]);

    // The reviewer sees the diff.
    let (status, got, _) = api
        .call_with(
            Some(&api.tom),
            "GET",
            &format!("/api/v1/review/proposals/{key}"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["state"], "pending", "{got}");
    assert_eq!(got["kind"], "product.event_definition");
    assert_eq!(got["diff"]["class"], "entity_create", "{got}");

    // A person approves: the event is created, in the approver's name, as a person's write.
    let done = review(&api, &api.tom, "approve", &key, None).await;
    assert_eq!(done["state"], "applied", "{done}");
    let made = RegistryService::get_definition(&svc, &reader, "toucan", "workspace_created")
        .await
        .unwrap();
    assert_eq!(made.description, "A workspace was created");
    assert_eq!(made.properties.len(), 1);
    assert_eq!(made.owner_id, Some(TOM.as_uuid()));
    let actor: Value = sqlx::query_scalar(
        "SELECT actor FROM events.outbox WHERE type = 'product.event_definition.created'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(actor["type"], "user", "{actor}");

    // Reverting deprecates it.
    let reverted = review(&api, &api.tom, "revert", &key, None).await;
    assert_eq!(reverted["state"], "reverted", "{reverted}");
    let after = RegistryService::get_definition(&svc, &reader, "toucan", "workspace_created")
        .await
        .unwrap();
    assert_eq!(after.status, EventStatus::Deprecated);
}

#[tokio::test]
async fn a_proposal_the_registry_would_refuse_is_refused_at_submit() {
    let api = world().await;
    let cx = agent(&api, &["product:read", "product:write", "review:write"]);
    // A bad name, a reserved name, a status argument, an unknown member.
    for args in [
        event("Bad-Name"),
        event("onlyone"),
        event("experiment_exposure"),
        {
            let mut a = event("workspace_created");
            a["status"] = json!("active");
            a
        },
        {
            let mut a = event("workspace_created");
            a["colour"] = json!("red");
            a
        },
    ] {
        let err = propose(&api, &cx, args.clone()).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed, "{args}: {err}");
    }
    // An event that is already defined is refused at submit, before a reviewer's time is spent.
    let svc = service(&api);
    let admin = session_cx(&api.t, TOM, Role::Member, 60);
    RegistryService::create_definition(
        &svc,
        &admin,
        serde_json::from_value::<NewEventDefinition>(
            json!({"namespace": "toucan", "name": "workspace_created"}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let err = propose(&api, &cx, event("workspace_created"))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed, "{err}");
    assert!(err.message.contains("already defined"), "{err}");
    // Without the write scope the tool is not offered.
    let read_only = agent(&api, &["product:read"]);
    let err = propose(&api, &read_only, event("another_event"))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound, "{err}");
}

#[tokio::test]
async fn a_direct_grant_cannot_apply_the_proposal_itself() {
    let api = Api::new(&[]).await;
    // Even a grant whose policy would apply writes directly gets a proposal: the kind is a floor.
    let cx = agent(&api, &["product:read", "product:write", "review:write"]);
    let out = propose(&api, &cx, event("workspace_created"))
        .await
        .unwrap();
    assert_eq!(out["status"], "proposed", "{out}");
    let list = sqlx::query_scalar::<_, String>(
        "SELECT state FROM shell.proposal WHERE kind = 'product.event_definition'",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(list, ["pending"]);
}

#[tokio::test]
async fn web_define_event_files_the_same_proposal_in_the_properties_namespace() {
    let api = world().await;
    let cx = agent_in(
        &api,
        "web-write",
        &["web:read", "web:write", "review:write"],
    );
    let svc = service(&api);
    let reader = session_cx(&api.t, TOM, Role::Member, 60);
    let call = |args: Value| {
        let tools = api.t.app.platform.tools.clone();
        let cx = cx.clone();
        async move {
            tools
                .call(&cx, "web_define_event", args)
                .await
                .map(|o| o.value)
        }
    };
    let args = |name: &str| {
        json!({
            "property": "web", "name": name, "description": "A webinar sign-up",
            "reason": "Landing page needs a conversion event", "confidence": 0.8,
            "idempotency_key": "web-k1",
            "properties": [{"name": "webinar", "value_type": "string"}],
        })
    };
    let out = call(args("webinar_registered")).await.unwrap();
    assert_eq!(out["status"], "proposed", "{out}");
    let key = out["proposal"].as_str().unwrap().to_owned();
    assert!(key.starts_with("PC-"));
    // Nothing is written until a person approves; a replay answers the same proposal.
    assert_eq!(
        RegistryService::get_definition(&svc, &reader, "toucan", "webinar_registered")
            .await
            .unwrap_err(),
        AnalyticsError::NotFound
    );
    assert_eq!(
        call(args("webinar_registered")).await.unwrap()["proposal"],
        key.as_str()
    );
    let (status, got, _) = api
        .call_with(
            Some(&api.tom),
            "GET",
            &format!("/api/v1/review/proposals/{key}"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["kind"], "web.event_definition");
    let fields = got["diff"]["fields"].to_string();
    assert!(
        fields.contains("\"toucan\"") && fields.contains("\"web\""),
        "{got}"
    );
    let done = review(&api, &api.tom, "approve", &key, None).await;
    assert_eq!(done["state"], "applied", "{done}");
    let made = RegistryService::get_definition(&svc, &reader, "toucan", "webinar_registered")
        .await
        .unwrap();
    assert_eq!(made.owner_id, Some(TOM.as_uuid()));
    // An unknown property, a bad name and a namespace argument are refused at submit.
    let mut unknown = args("webinar_registered");
    unknown["property"] = json!("nope");
    assert_eq!(call(unknown).await.unwrap_err().code, ErrorCode::NotFound);
    let mut bad = args("Bad-Name");
    bad["idempotency_key"] = json!("web-k2");
    assert_eq!(
        call(bad).await.unwrap_err().code,
        ErrorCode::ValidationFailed
    );
    let mut ns = args("webinar_attended");
    ns["idempotency_key"] = json!("web-k3");
    ns["namespace"] = json!("other");
    assert_eq!(
        call(ns).await.unwrap_err().code,
        ErrorCode::ValidationFailed
    );
}

#[tokio::test]
async fn web_define_event_needs_the_web_write_scope() {
    let api = world().await;
    let cx = agent_in(&api, "web-write", &["web:read", "review:write"]);
    let err = api
        .t
        .app
        .platform
        .tools
        .call(
            &cx,
            "web_define_event",
            json!({"property": "web", "name": "webinar_registered", "idempotency_key": "k"}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound, "{err}");
}

// ---- The C8 commit fence and operation ledger (review finding 3, ADR-0090 "Exactly once") ----

mod ledger {
    use super::*;
    use wrapt_analytics::{LateProductTools, apply_handlers};
    use wrapt_shell_api::{
        Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, ProposalClass, ProposalId,
        ProposalState, ProposalView, RevertCall, Settled,
    };

    fn handler(api: &Api) -> Arc<dyn ApplyHandler> {
        let late = LateProductTools::new();
        late.set(service(api));
        apply_handlers(&late)
            .into_iter()
            .find(|h| h.kind() == "product.event_definition")
            .unwrap()
    }

    fn view(cx: &Ctx, name: &str) -> ProposalView {
        ProposalView {
            id: ProposalId::new(),
            key: "PC-1".parse().unwrap(),
            kind: "product.event_definition".into(),
            class: ProposalClass::EntityCreate,
            state: ProposalState::Pending,
            target: None,
            base_version: None,
            payload: json!({"namespace": "toucan", "name": name, "description": "A workspace",
                            "source": "app", "properties": []}),
            edits: None,
            validated: None,
            applied: None,
            proposer: cx.actor().clone(),
            created_by: cx.actor().user_id(),
        }
    }

    async fn apply(
        h: &dyn ApplyHandler,
        cx: &Ctx,
        v: &ProposalView,
        n: u64,
    ) -> Result<Applied, ApplyError> {
        h.apply(
            cx,
            &ApplyCall {
                view: v,
                edits: None,
                attempt: Attempt(n),
            },
        )
        .await
    }

    async fn revert(
        h: &dyn ApplyHandler,
        cx: &Ctx,
        v: &ProposalView,
        done: &Applied,
        n: u64,
    ) -> Result<wrapt_shell_api::Reverted, ApplyError> {
        h.revert(
            cx,
            &RevertCall {
                view: v,
                applied: done,
                attempt: Attempt(n),
            },
        )
        .await
    }

    fn person(api: &Api) -> Ctx {
        session_cx(&api.t, TOM, Role::Member, 60)
    }

    #[tokio::test]
    async fn settling_before_the_commit_fences_a_late_apply_which_then_changes_nothing() {
        let api = world().await;
        let (h, cx) = (handler(&api), person(&api));
        let v = view(&cx, "workspace_created");
        // The reconciler settles attempt 1 before it committed: durably fenced, no effect.
        assert_eq!(
            h.settle(v.id, wrapt_shell_api::Operation::Apply, Attempt(1))
                .await
                .unwrap(),
            Settled::NotApplied
        );
        // The stalled attempt wakes up late and changes nothing.
        assert_eq!(
            apply(&*h, &cx, &v, 1).await.unwrap_err(),
            ApplyError::Fenced
        );
        assert_eq!(
            RegistryService::get_definition(&service(&api), &cx, "toucan", "workspace_created")
                .await
                .unwrap_err(),
            AnalyticsError::NotFound
        );
        // The next generation applies.
        apply(&*h, &cx, &v, 2).await.unwrap();
    }

    #[tokio::test]
    async fn settling_after_the_commit_returns_the_recorded_result_and_a_retry_replays_it() {
        let api = world().await;
        let (h, cx) = (handler(&api), person(&api));
        let v = view(&cx, "workspace_created");
        let first = apply(&*h, &cx, &v, 1).await.unwrap();
        // The response was lost: settlement finds the committed result, not `NotApplied`.
        assert_eq!(
            h.settle(v.id, wrapt_shell_api::Operation::Apply, Attempt(1))
                .await
                .unwrap(),
            Settled::Applied(first.clone())
        );
        // A retry returns the same result without writing again.
        assert_eq!(apply(&*h, &cx, &v, 2).await.unwrap(), first);
        let events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events.outbox WHERE type = 'product.event_definition.created'",
        )
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
        assert_eq!(events, 1);
    }

    #[tokio::test]
    async fn a_revert_whose_response_was_lost_is_not_a_conflict_and_a_late_one_is_fenced() {
        let api = world().await;
        let (h, cx) = (handler(&api), person(&api));
        let v = view(&cx, "workspace_created");
        let done = apply(&*h, &cx, &v, 1).await.unwrap();
        let first = revert(&*h, &cx, &v, &done, 1).await.unwrap();
        // The retry would otherwise meet the moved version and report a conflict.
        assert_eq!(revert(&*h, &cx, &v, &done, 2).await.unwrap(), first);
        assert_eq!(
            h.settle(v.id, wrapt_shell_api::Operation::Revert, Attempt(2))
                .await
                .unwrap(),
            Settled::Reverted(first)
        );
        // A second definition: settle the revert first, and the late revert changes nothing.
        let v2 = view(&cx, "workspace_deleted");
        let done2 = apply(&*h, &cx, &v2, 1).await.unwrap();
        assert_eq!(
            h.settle(v2.id, wrapt_shell_api::Operation::Revert, Attempt(5))
                .await
                .unwrap(),
            Settled::NotApplied
        );
        assert_eq!(
            revert(&*h, &cx, &v2, &done2, 5).await.unwrap_err(),
            ApplyError::Fenced
        );
        let kept =
            RegistryService::get_definition(&service(&api), &cx, "toucan", "workspace_deleted")
                .await
                .unwrap();
        assert_ne!(kept.status, EventStatus::Deprecated);
    }
}
