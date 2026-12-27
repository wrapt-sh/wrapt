//! The Campaigns write tools (plan group C): the policy per tool (direct versus review, with the
//! `agent_action` audit and the attribution), commitments that stay proposals under a `direct`
//! grant, the three agent caller types, token policies, durable idempotency, the rate limit, the
//! 20-item ceiling and the first-write activity.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_campaigns::LateCampaigns;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_core::{Actor, Ctx, ErrorCode};
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, Toolset};

use crate::support::{Fx, member, user};

pub(crate) fn tools(fx: &Fx) -> Vec<wrapt_mcp_api::ToolSpec> {
    let late = LateCampaigns::new();
    late.set(fx.deps.clone());
    wrapt_campaigns::mcp_tools(late)
}

pub(crate) async fn call_out(
    tools: &[wrapt_mcp_api::ToolSpec],
    name: &str,
    cx: &Ctx,
    args: Value,
) -> Result<ToolOutput, ToolError> {
    let tool = tools.iter().find(|t| t.name == name).unwrap();
    (tool.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
}

pub(crate) async fn call(
    tools: &[wrapt_mcp_api::ToolSpec],
    name: &str,
    cx: &Ctx,
    args: Value,
) -> Result<Value, ToolError> {
    call_out(tools, name, cx, args).await.map(|o| o.value)
}

#[derive(Clone, Copy)]
pub(crate) enum Who {
    Thread,
    Loop,
    Pat,
}

/// A caller acting for user 1: an agent with `campaigns:write` set to `mode` (`None` means no
/// policy, the default review), or a personal access token.
pub(crate) fn caller(fx: &Fx, who: Who, mode: Option<PolicyMode>) -> Ctx {
    if matches!(who, Who::Pat) {
        let p = Principal::new(user(1), Role::Member, PrincipalKind::Pat);
        return Ctx::builder(Actor::User { user_id: user(1) }, p, fx.clock.clone())
            .build()
            .unwrap();
    }
    let kind = if matches!(who, Who::Loop) {
        AgentKind::LoopRun
    } else {
        AgentKind::Thread
    };
    let reference = if matches!(who, Who::Loop) {
        "L-3/run-42"
    } else {
        "TH-1"
    };
    let info = AgentInfo {
        kind,
        reference: reference.parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".to_owned(),
    };
    let policies = mode.map_or_else(WritePolicies::new, |m| {
        WritePolicies::new().with(PolicyKey::Scope("campaigns:write".parse().unwrap()), m)
    });
    let principal = Principal::new(user(1), Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(policies),
    );
    Ctx::builder(
        Actor::Agent {
            user_id: user(1),
            agent: info,
        },
        principal,
        fx.clock.clone(),
    )
    .build()
    .unwrap()
}

pub(crate) fn thread(fx: &Fx) -> Ctx {
    caller(fx, Who::Thread, Some(PolicyMode::Direct))
}

pub(crate) async fn audits(fx: &Fx) -> Vec<(String, String)> {
    sqlx::query("SELECT action, outcome FROM campaigns.agent_action ORDER BY created_at, id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("action"), r.get("outcome")))
        .collect()
}

fn tasks_args(key: &str, idem: &str, n: usize) -> Value {
    let tasks: Vec<Value> = (0..n)
        .map(|i| json!({"title": format!("Task {i}")}))
        .collect();
    json!({"key": key, "tasks": tasks, "idempotency_key": idem})
}

#[tokio::test]
async fn fourteen_write_tools_in_two_toolsets_with_bounded_descriptions() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let writes: Vec<_> = tools.iter().filter(|t| t.access == Access::Write).collect();
    let names: Vec<_> = writes.iter().map(|t| t.name).collect();
    assert_eq!(
        names,
        [
            "campaigns.create",
            "campaigns.update",
            "campaigns.launch",
            "campaigns.stop",
            "campaigns.add_task",
            "campaigns.create_link",
            "campaigns.record_readout",
            "campaigns.record_spend",
            "campaigns.link_lead",
            "campaigns.unlink_lead",
            "campaigns.upsert_partner",
            "campaigns.log_feedback",
            "campaigns.propose_access",
            "campaigns.import_attendees"
        ]
    );
    assert!(!names.iter().any(|n| n.contains("delete")));
    for t in &writes {
        let partner = t.name.ends_with("_lead")
            || matches!(
                t.name,
                "campaigns.upsert_partner"
                    | "campaigns.log_feedback"
                    | "campaigns.propose_access"
                    | "campaigns.import_attendees"
            );
        assert_eq!(
            t.toolset,
            if partner {
                Toolset::CampaignsPartners
            } else {
                Toolset::CampaignsWrite
            },
            "{}",
            t.name
        );
        assert_eq!(t.scopes, &["campaigns:write"]);
        assert!(t.name.len() <= 48);
        assert!(t.description.chars().count() <= 1000, "{}", t.name);
        for word in ["product:read", "direct", "review"] {
            assert!(t.description.contains(word), "{} lacks {word}", t.name);
        }
        let schema = serde_json::to_value((t.input)()).unwrap();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r == "idempotency_key"),
            "{}",
            t.name
        );
    }
}

#[tokio::test]
async fn a_missing_or_empty_idempotency_key_is_rejected_before_anything_happens() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Keys").await;
    let cx = thread(&fx);
    for args in [
        json!({"name": "x"}),
        json!({"name": "x", "idempotency_key": ""}),
    ] {
        let e = call(&tools, "campaigns.create", &cx, args)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ValidationFailed);
    }
    let e = call(
        &tools,
        "campaigns.add_task",
        &cx,
        json!({"key": c.key, "tasks": [{"title": "t"}]}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    assert!(fx.tasks.created().is_empty());
}

#[tokio::test]
async fn add_task_is_direct_and_audited_on_behalf_of_the_owner() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Tasks").await;
    let out = call_out(
        &tools,
        "campaigns.add_task",
        &thread(&fx),
        tasks_args(&c.key, "k1", 2),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["status"], "applied");
    assert_eq!(out.value["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(fx.tasks.created().len(), 2);
    assert_eq!(
        audits(&fx).await,
        [("add_task".to_owned(), "applied".to_owned())]
    );
    let row = sqlx::query("SELECT on_behalf_of, actor FROM campaigns.agent_action")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<uuid::Uuid, _>("on_behalf_of"), user(1).as_uuid());
    assert_eq!(row.get::<Value, _>("actor")["type"], "agent");
}

#[tokio::test]
async fn create_link_is_direct() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Links").await;
    let out = call_out(
        &tools,
        "campaigns.create_link",
        &thread(&fx),
        json!({"key": c.key, "idempotency_key": "l1", "links": [
            {"destination_url": "https://example.com/a", "utm_source": "linkedin", "utm_medium": "social"},
            {"destination_url": "https://example.com/b", "utm_source": "email", "utm_medium": "newsletter"}
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["links"].as_array().unwrap().len(), 2);
    assert_eq!(
        fx.service
            .links(&fx.cx(member(1)), &c.key)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        audits(&fx).await,
        [("add_link".to_owned(), "applied".to_owned())]
    );
}

#[tokio::test]
async fn a_replay_is_refused_once_the_caller_lost_the_campaign() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Replay").await;
    let args = json!({"key": c.key, "idempotency_key": "r1", "links": [
        {"destination_url": "https://example.com/a", "utm_source": "linkedin", "utm_medium": "social"}
    ]});
    let first = call(&tools, "campaigns.create_link", &thread(&fx), args.clone())
        .await
        .unwrap();
    // Within access, the replay returns the stored result.
    let again = call(&tools, "campaigns.create_link", &thread(&fx), args.clone())
        .await
        .unwrap();
    assert_eq!(first, again);
    // The campaign becomes restricted to someone else; the stored link details stay hidden.
    sqlx::query(
        "UPDATE campaigns.campaign SET visibility = 'restricted', owner_id = $1, acl_principals = ARRAY[$1]::uuid[] WHERE slug IS NOT NULL OR true",
    )
    .bind(user(2).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let e = call(&tools, "campaigns.create_link", &thread(&fx), args)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn create_without_commitments_is_direct_and_with_them_is_refused() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let cx = thread(&fx);
    let out = call_out(
        &tools,
        "campaigns.create",
        &cx,
        json!({"name": "Draft by agent", "audience": "Developers", "idempotency_key": "c1"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["state"], "draft");
    for (i, extra) in [
        json!({"goal": {"metric_key": "MET-1", "target": 1.0, "due_date": "2026-12-31"}}),
        json!({"budget_planned": {"amount_minor": 100, "currency": "USD"}}),
        json!({"seed_tasks": true}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = json!({"name": format!("Commit {i}"), "idempotency_key": format!("c-x{i}")});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let e = call(&tools, "campaigns.create", &cx, args)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ValidationFailed, "{i}");
    }
    assert_eq!(
        audits(&fx).await,
        [("create".to_owned(), "applied".to_owned()),]
    );
}

#[tokio::test]
async fn create_with_a_plan_files_one_plan_proposal_and_creates_nothing() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let cx = thread(&fx);
    let plan = json!({
        "name": "Planned by agent", "start": "2027-03-01", "end": "2027-03-31",
        "channels": ["linkedin"],
        "budget_planned": {"amount_minor": 10_000, "currency": "USD"},
        "goal": {"metric_key": "MET-1", "target": 50.0, "due_date": "2027-04-15"},
        "tasks": [{"title": "Book the room"}],
        "messages": [{"channel": "linkedin", "text": "Join us"}],
        "measurement_plan": "Registrations per channel"
    });
    // A goal inside a plan is a proposal (202), where the same goal beside the name is refused.
    let out = call_out(
        &tools,
        "campaigns.create",
        &cx,
        json!({"plan": plan, "idempotency_key": "plan1", "reason": "Quarterly plan", "confidence": 0.6}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    assert_eq!(out.value["kind"], "plan");
    assert!(out.value["proposal"].as_str().unwrap().starts_with("PC-"));
    let filed = fx.gate.filed();
    assert_eq!(filed.len(), 1);
    assert_eq!(filed[0].kind, "campaigns.plan");
    assert!(filed[0].target_ref.is_none());
    assert!(filed[0].review_required);
    assert_eq!(filed[0].payload["plan"]["name"], "Planned by agent");
    // The owner is filled in with the person the agent acts for.
    assert_eq!(filed[0].payload["plan"]["owner"], json!(user(1).as_uuid()));
    let created: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.campaign")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(created, 0);
    assert_eq!(fx.tasks.created().len(), 0);
    assert!(
        audits(&fx)
            .await
            .contains(&("create_plan".to_owned(), "proposed".to_owned()))
    );
    // A replay returns the first proposal.
    let again = call_out(
        &tools,
        "campaigns.create",
        &cx,
        json!({"plan": plan, "idempotency_key": "plan1", "reason": "Quarterly plan", "confidence": 0.6}),
    )
    .await
    .unwrap();
    assert_eq!(again.value["proposal"], out.value["proposal"]);
    assert_eq!(fx.gate.filed().len(), 1);
    // A plan does not mix with the campaign fields, and a bad plan is refused before filing.
    let mixed = call(
        &tools,
        "campaigns.create",
        &cx,
        json!({"name": "Mixed", "plan": plan, "idempotency_key": "plan2"}),
    )
    .await
    .unwrap_err();
    assert_eq!(mixed.code, ErrorCode::ValidationFailed);
    let mut bad = plan.clone();
    bad["goal"]["metric_key"] = json!("MET-404");
    let unknown = call(
        &tools,
        "campaigns.create",
        &cx,
        json!({"plan": bad, "idempotency_key": "plan3"}),
    )
    .await
    .unwrap_err();
    assert_eq!(unknown.code, ErrorCode::ValidationFailed);
    let mut past = plan.clone();
    past["start"] = json!("2020-01-01");
    let past = call(
        &tools,
        "campaigns.create",
        &cx,
        json!({"plan": past, "idempotency_key": "plan4"}),
    )
    .await
    .unwrap_err();
    assert_eq!(past.code, ErrorCode::ValidationFailed);
    assert_eq!(fx.gate.filed().len(), 1);
    // A deny policy keeps refusing.
    let denied = caller(&fx, Who::Thread, Some(PolicyMode::Deny));
    let e = call(
        &tools,
        "campaigns.create",
        &denied,
        json!({"plan": plan, "idempotency_key": "plan5"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
}

#[tokio::test]
async fn fields_with_a_goal_are_one_commitment_that_a_retry_returns_whole() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Compound").await;
    let cx = thread(&fx);
    let goal = json!({"metric_key": "MET-1", "target": 10.0, "due_date": "2026-12-31"});
    for (i, extra) in [
        json!({"name": "Renamed with goal"}),
        json!({"budget_planned": {"amount_minor": 500, "currency": "USD"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = json!({"key": c.key, "version": 1, "idempotency_key": format!("cg{i}"),
            "goal": goal});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let first = call_out(&tools, "campaigns.update", &cx, args.clone())
            .await
            .unwrap_or_else(|e| panic!("{i}: {e:?}"));
        assert_eq!(first.outcome, Outcome::Proposed, "{i}");
        // One proposal holds both; nothing changed before a person says yes.
        assert!(first.value["proposal"].as_str().unwrap().starts_with("PC-"));
        assert!(first.value.get("goal_proposal").is_none(), "{i}");
        let name = fx
            .service
            .campaign(&fx.cx(member(1)), &c.key)
            .await
            .unwrap()
            .name;
        assert_eq!(name, "Compound", "{i}");
        // The retry is the same answer, never a partial one.
        let again = call_out(&tools, "campaigns.update", &cx, args)
            .await
            .unwrap();
        assert_eq!(again.value, first.value, "{i}");
    }
}

#[tokio::test]
async fn update_of_descriptive_fields_is_direct_and_commitments_are_proposals() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Update").await;
    let cx = thread(&fx);
    let out = call_out(
        &tools,
        "campaigns.update",
        &cx,
        json!({"key": c.key, "version": c.version.get(), "name": "Renamed", "idempotency_key": "u1"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["version"], 2);
    // A commitment field is a proposal, even with a direct grant.
    for (i, patch) in [
        json!({"budget_planned": {"amount_minor": 500, "currency": "USD"}}),
        json!({"start": "2026-12-01"}),
        json!({"goal": {"metric_key": "MET-1", "target": 10.0, "due_date": "2026-12-31"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = json!({"key": c.key, "version": 2, "idempotency_key": format!("u-c{i}")});
        args.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let out = call_out(&tools, "campaigns.update", &cx, args)
            .await
            .unwrap();
        assert_eq!(out.outcome, Outcome::Proposed, "{i}");
        assert_eq!(out.value["status"], "proposed");
        assert!(out.value["proposal"].as_str().unwrap().starts_with("PC-"));
    }
    let now = fx
        .service
        .campaign(&fx.cx(member(1)), &c.key)
        .await
        .unwrap();
    assert_eq!(
        (now.version.get(), now.budget_planned.is_none(), now.start),
        (2, true, None)
    );
    assert_eq!(fx.gate.filed().len(), 3);
    assert_eq!(
        audits(&fx)
            .await
            .iter()
            .filter(|a| a.1 == "proposed")
            .count(),
        3
    );
}

/// A planned campaign owned by user 1, a stale-proof version and a `direct` thread grant.
async fn planned_with_direct_grant(fx: &Fx) -> (wrapt_campaigns_api::Campaign, Ctx) {
    (fx.planned(&member(1), "Held").await, thread(fx))
}

#[tokio::test]
async fn launch_is_a_proposal_under_a_direct_grant_and_the_campaign_is_unchanged() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let (c, cx) = planned_with_direct_grant(&fx).await;
    let out = call_out(
        &tools,
        "campaigns.launch",
        &cx,
        json!({"key": c.key, "version": c.version.get(), "idempotency_key": "launch1",
               "reason": "Everything is ready", "confidence": 0.7}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    assert_eq!(out.value["kind"], "launch");
    // Its own kind (plan decision D1), not a lifecycle transition.
    assert_eq!(fx.gate.filed()[0].kind, "campaigns.launch");
    assert!(fx.gate.filed()[0].payload.get("action").is_none());
    let now = fx
        .service
        .campaign(&fx.cx(member(1)), &c.key)
        .await
        .unwrap();
    assert_eq!((now.status, now.version), (c.status, c.version));
    assert!(fx.annotations.launched.lock().unwrap().is_empty());
    assert_eq!(fx.gate.filed().len(), 1);
    assert!(fx.gate.filed()[0].review_required);
    assert!(
        audits(&fx)
            .await
            .contains(&("act:launch".to_owned(), "proposed".to_owned()))
    );
}

#[tokio::test]
async fn stop_is_a_proposal_under_a_direct_grant_and_the_campaign_is_unchanged() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.live(&member(1), "Running").await;
    let out = call_out(
        &tools,
        "campaigns.stop",
        &thread(&fx),
        json!({"key": c.key, "version": c.version.get(), "stop_reason": "budget",
               "note": "out of money", "open_tasks": "keep", "idempotency_key": "stop1"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    let now = fx
        .service
        .campaign(&fx.cx(member(1)), &c.key)
        .await
        .unwrap();
    assert_eq!((now.status, now.version), (c.status, c.version));
    assert!(
        audits(&fx)
            .await
            .contains(&("act:stop".to_owned(), "proposed".to_owned()))
    );
}

#[tokio::test]
async fn record_spend_in_another_currency_is_refused_before_a_proposal_is_filed() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Spend").await;
    let err = call_out(
        &tools,
        "campaigns.record_spend",
        &thread(&fx),
        json!({"key": c.key, "date": "2026-11-02", "amount": {"amount_minor": 12_000, "currency": "EUR"},
               "idempotency_key": "s-eur"}),
    )
    .await
    .unwrap_err();
    assert!(format!("{err:?}").contains("currency"), "{err:?}");
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn record_spend_is_a_proposal_under_a_direct_grant_and_nothing_is_recorded() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Spend").await;
    let out = call_out(
        &tools,
        "campaigns.record_spend",
        &thread(&fx),
        json!({"key": c.key, "date": "2026-11-02", "amount": {"amount_minor": 12_000, "currency": "USD"},
               "channel": "linkedin", "idempotency_key": "s1"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    assert_eq!(out.value["kind"], "spend");
    let filed = fx.gate.filed();
    assert_eq!(filed.len(), 1);
    assert_eq!(filed[0].kind, "campaigns.spend");
    assert!(filed[0].review_required);
    let spend = fx.service.spend(&fx.cx(member(1)), &c.key).await.unwrap();
    assert!(spend.items.is_empty());
    assert!(
        audits(&fx)
            .await
            .contains(&("add_spend".to_owned(), "proposed".to_owned()))
    );
    // An invalid amount is refused before anything is filed.
    let e = call(
        &tools,
        "campaigns.record_spend",
        &thread(&fx),
        json!({"key": c.key, "date": "2026-11-02", "amount": {"amount_minor": 1, "currency": "usd"},
               "idempotency_key": "s2"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    assert_eq!(fx.gate.filed().len(), 1);
}

#[tokio::test]
async fn record_readout_and_the_lead_tools_are_direct_through_the_measurement_service() {
    let fx = Fx::new().await;
    let c = fx.live(&member(1), "Measured").await;
    fx.evaluator.set(Some(10.0));
    fx.keys.person("P-1");
    fx.days(30);
    let cx = thread(&fx);
    let on = tools(&fx);
    let out = call_out(
        &on,
        "campaigns.record_readout",
        &cx,
        json!({"key": c.key, "window": "launch_30", "text": "Good.", "idempotency_key": "r3"}),
    )
    .await
    .unwrap();
    assert_eq!(
        (out.outcome, out.value["kind"].as_str()),
        (Outcome::Applied, Some("agent_draft"))
    );
    // A draft never takes the window: the window stays ready and the stored kind is the draft.
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM campaigns.readout")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(kinds, ["agent_draft"]);
    let windows = fx
        .service
        .readouts(&fx.cx(member(1)), &c.key)
        .await
        .unwrap();
    let launch30 = windows
        .iter()
        .find(|w| w.key == wrapt_campaigns_api::WindowKey::Launch30)
        .unwrap();
    assert_eq!(launch30.state, wrapt_campaigns_api::WindowState::Ready);
    let out = call_out(
        &on,
        "campaigns.link_lead",
        &cx,
        json!({"key": c.key, "person_key": "P-1", "evidence_url": "https://evidence.example/x", "idempotency_key": "r4"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["person_key"], "P-1");
    // The same person again is `campaigns.lead_exists`.
    let e = call(
        &on,
        "campaigns.link_lead",
        &cx,
        json!({"key": c.key, "person_key": "P-1", "evidence_text": "again", "idempotency_key": "r4b"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    // A person the CRM does not know is refused.
    let e = call(
        &on,
        "campaigns.link_lead",
        &cx,
        json!({"key": c.key, "person_key": "P-99", "evidence_text": "met", "idempotency_key": "r4c"}),
    )
    .await
    .unwrap_err();
    assert_ne!(e.code, ErrorCode::ServiceUnavailable);
    // Evidence is required.
    let e = call(
        &on,
        "campaigns.link_lead",
        &cx,
        json!({"key": c.key, "person_key": "P-1", "idempotency_key": "r5"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    // A reason is required to retract.
    let e = call(
        &on,
        "campaigns.unlink_lead",
        &cx,
        json!({"key": c.key, "person_key": "P-1", "retract_reason": " ", "idempotency_key": "r5b"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
    let out = call_out(
        &on,
        "campaigns.unlink_lead",
        &cx,
        json!({"key": c.key, "person_key": "P-1", "retract_reason": "wrong person", "idempotency_key": "r6"}),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    let actions: Vec<_> = audits(&fx).await.into_iter().map(|a| a.0).collect();
    assert_eq!(actions, ["draft_readout", "add_lead", "retract_lead"]);
}

#[tokio::test]
async fn the_three_caller_types_may_write_the_direct_classes() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Callers").await;
    for (i, who) in [Who::Pat, Who::Thread, Who::Loop].into_iter().enumerate() {
        let cx = caller(&fx, who, Some(PolicyMode::Direct));
        let out = call_out(
            &tools,
            "campaigns.add_task",
            &cx,
            tasks_args(&c.key, &format!("who{i}"), 1),
        )
        .await
        .unwrap();
        assert_eq!(out.outcome, Outcome::Applied, "{i}");
    }
    assert_eq!(fx.tasks.created().len(), 3);
    // Commitments stay proposals for each of them.
    let c2 = fx.planned(&member(1), "Callers launch").await;
    for (i, who) in [Who::Pat, Who::Thread, Who::Loop].into_iter().enumerate() {
        let cx = caller(&fx, who, Some(PolicyMode::Direct));
        let out = call_out(
            &tools,
            "campaigns.launch",
            &cx,
            json!({"key": c2.key, "version": c2.version.get(), "idempotency_key": format!("lw{i}")}),
        )
        .await
        .unwrap();
        assert_eq!(out.outcome, Outcome::Proposed, "{i}");
    }
    let now = fx
        .service
        .campaign(&fx.cx(member(1)), &c2.key)
        .await
        .unwrap();
    assert_eq!(now.version, c2.version);
}

#[tokio::test]
async fn token_policies_deny_review_and_record_only_beat_the_campaign_policy() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Policies").await;
    for (i, mode) in [Some(PolicyMode::Deny), Some(PolicyMode::Review), None]
        .into_iter()
        .enumerate()
    {
        let cx = caller(&fx, Who::Thread, mode);
        let e = call(
            &tools,
            "campaigns.add_task",
            &cx,
            tasks_args(&c.key, &format!("p{i}"), 1),
        )
        .await
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{i}");
    }
    assert!(fx.tasks.created().is_empty());
    // record_only answers and changes nothing.
    let cx = caller(&fx, Who::Thread, Some(PolicyMode::RecordOnly));
    let out = call_out(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "p-rec", 1),
    )
    .await
    .unwrap();
    assert_eq!(out.outcome, Outcome::Recorded);
    assert!(fx.tasks.created().is_empty());
    // A deny token also refuses the commitments it could otherwise propose.
    let planned = fx.planned(&member(1), "Denied launch").await;
    let deny = caller(&fx, Who::Thread, Some(PolicyMode::Deny));
    let e = call(
        &tools,
        "campaigns.launch",
        &deny,
        json!({"key": planned.key, "version": planned.version.get(), "idempotency_key": "p-l"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(fx.gate.filed().is_empty());
}

#[tokio::test]
async fn a_replay_with_the_same_key_returns_the_first_result_and_writes_nothing_again() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Replay").await;
    let cx = thread(&fx);
    let first = call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "same", 2),
    )
    .await
    .unwrap();
    let again = call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "same", 2),
    )
    .await
    .unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.tasks.created().len(), 2);
    assert_eq!(audits(&fx).await.len(), 1);
    // A proposal replays to the same proposal, not a second one.
    let planned = fx.planned(&member(1), "Replay launch").await;
    let args =
        json!({"key": planned.key, "version": planned.version.get(), "idempotency_key": "lk"});
    let p1 = call(&tools, "campaigns.launch", &cx, args.clone())
        .await
        .unwrap();
    let p2 = call(&tools, "campaigns.launch", &cx, args).await.unwrap();
    assert_eq!(p1, p2);
    assert_eq!(fx.gate.filed().len(), 1);
}

#[tokio::test]
async fn the_same_key_with_another_body_is_an_idempotency_conflict() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Conflict").await;
    let cx = thread(&fx);
    call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "kc", 1),
    )
    .await
    .unwrap();
    let e = call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "kc", 2),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::IdempotencyKeyReused);
    assert_eq!(fx.tasks.created().len(), 1);
    // Another source with the same key is its own request.
    let other = caller(&fx, Who::Loop, Some(PolicyMode::Direct));
    call(
        &tools,
        "campaigns.add_task",
        &other,
        tasks_args(&c.key, "kc", 2),
    )
    .await
    .unwrap();
    assert_eq!(fx.tasks.created().len(), 3);
}

#[tokio::test]
async fn concurrent_calls_with_one_key_write_once() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let cx = thread(&fx);
    let args = json!({"name": "Once", "idempotency_key": "race"});
    let (a, b) = tokio::join!(
        call(&tools, "campaigns.create", &cx, args.clone()),
        call(&tools, "campaigns.create", &cx, args.clone())
    );
    assert_eq!(a.unwrap(), b.unwrap());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.campaign")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.agent_request")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn the_31st_write_in_a_minute_is_rate_limited_per_source_and_the_window_slides() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let cx = thread(&fx);
    for i in 0..30 {
        call(
            &tools,
            "campaigns.create",
            &cx,
            json!({"name": format!("Bulk {i}"), "idempotency_key": format!("b{i}")}),
        )
        .await
        .unwrap();
    }
    let e = call(
        &tools,
        "campaigns.create",
        &cx,
        json!({"name": "One too many", "idempotency_key": "b30"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::RateLimited);
    assert!(e.retryable());
    // A replay of an earlier write is not a new write.
    call(
        &tools,
        "campaigns.create",
        &cx,
        json!({"name": "Bulk 0", "idempotency_key": "b0"}),
    )
    .await
    .unwrap();
    // Another source has its own allowance.
    let other = caller(&fx, Who::Loop, Some(PolicyMode::Direct));
    call(
        &tools,
        "campaigns.create",
        &other,
        json!({"name": "Other source", "idempotency_key": "o1"}),
    )
    .await
    .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_secs(61));
    call(
        &tools,
        "campaigns.create",
        &cx,
        json!({"name": "One too many", "idempotency_key": "b30"}),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn the_first_agent_write_to_a_campaign_records_one_activity_entry() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Engaged").await;
    let cx = thread(&fx);
    assert_eq!(fx.event_count("campaigns.agent.engaged").await, 0);
    call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "e1", 1),
    )
    .await
    .unwrap();
    call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "e2", 1),
    )
    .await
    .unwrap();
    assert_eq!(fx.event_count("campaigns.agent.engaged").await, 1);
    let row = &fx.events("campaigns.agent.engaged").await[0];
    let payload: Value = row.get("payload");
    assert_eq!(payload["source"], "TH-1");
    assert_eq!(payload["tool"], "campaigns.add_task");
}

#[tokio::test]
async fn more_than_twenty_items_are_refused_and_there_is_no_delete() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let c = fx.draft(&member(1), "Ceilings").await;
    let cx = thread(&fx);
    let e = call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "t21", 21),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    let links: Vec<Value> = (0..21)
        .map(|i| json!({"destination_url": format!("https://example.com/{i}"), "utm_source": "a", "utm_medium": "b"}))
        .collect();
    let e = call(
        &tools,
        "campaigns.create_link",
        &cx,
        json!({"key": c.key, "links": links, "idempotency_key": "l21"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(fx.tasks.created().is_empty());
    call(
        &tools,
        "campaigns.add_task",
        &cx,
        tasks_args(&c.key, "t20", 20),
    )
    .await
    .unwrap();
    assert_eq!(fx.tasks.created().len(), 20);
}

#[tokio::test]
async fn an_unreadable_campaign_is_not_found_to_a_write_tool() {
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let secret = fx
        .service
        .create(
            &fx.cx(member(2)),
            crate::support::create(json!({"name": "Secret", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let e = call(
        &tools,
        "campaigns.add_task",
        &thread(&fx),
        tasks_args(&secret.key, "nf", 1),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}
