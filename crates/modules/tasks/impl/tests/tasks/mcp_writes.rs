//! MCP2 service policy and atomic request replay regressions.

use crate::support::{Fx, agent, create, user};
use wrapt_core::{
    Ctx,
    principal::{PolicyKey, PolicyMode, WritePolicies},
};
use wrapt_tasks_api::{Mode, TaskStatus, TasksError};

pub(super) fn caller(fx: &Fx, source: &str, policy: PolicyMode) -> Ctx {
    let (mut actor, mut principal) = agent(1, true);
    let wrapt_core::Actor::Agent { agent, .. } = &mut actor else {
        unreachable!()
    };
    agent.reference = source.parse().unwrap();
    let scope = principal.agent.as_mut().unwrap();
    scope.subject = source.parse().unwrap();
    scope.policies =
        WritePolicies::new().with(PolicyKey::Scope("tasks:write".parse().unwrap()), policy);
    Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

#[tokio::test]
async fn suggestions_are_direct_under_review_and_direct_above() {
    let fx = Fx::new().await;
    for mode in [
        PolicyMode::Direct,
        PolicyMode::Review,
        PolicyMode::DirectAbove {
            min_confidence: wrapt_core::agent::Confidence::from_f64(0.8).unwrap(),
        },
    ] {
        let cx = caller(&fx, "TH-1", mode);
        let task = fx
            .service
            .create(&cx, create("Fictional suggestion"))
            .await
            .unwrap();
        assert_eq!(task.status, TaskStatus::Suggested);
        assert_eq!(task.created_by.user_id, user(1));
        let mut input = create("Forbidden explicit create");
        input.mode = Some(Mode::Create);
        assert_eq!(
            fx.service.create(&cx, input).await.unwrap_err(),
            TasksError::Forbidden
        );
    }
}

#[tokio::test]
async fn twenty_creates_per_source_are_serialized_and_other_sources_are_independent() {
    let fx = Fx::new().await;
    let cx = caller(&fx, "TH-1", PolicyMode::Direct);
    let mut calls = Vec::new();
    for _ in 0..21 {
        let (service, cx) = (fx.service.clone(), cx.clone());
        calls.push(tokio::spawn(async move {
            service.create(&cx, create("Fictional work")).await
        }));
    }
    let mut successes = 0;
    for call in calls {
        match call.await.unwrap() {
            Ok(_) => successes += 1,
            Err(error) => assert!(
                matches!(error, TasksError::RateLimited { retry_after_secs } if (1..=60).contains(&retry_after_secs)),
                "{error}"
            ),
        }
    }
    assert_eq!(successes, 20);
    assert!(
        fx.service
            .create(
                &caller(&fx, "TH-2", PolicyMode::Direct),
                create("Other source")
            )
            .await
            .is_ok()
    );
    fx.clock.advance(jiff::SignedDuration::from_secs(61));
    assert!(fx.service.create(&cx, create("Next minute")).await.is_ok());
}

#[tokio::test]
async fn ledgers_have_the_required_primary_keys() {
    let fx = Fx::new().await;
    for (table, columns) in [
        ("apply_ledger", vec!["proposal_id", "operation"]),
        ("tool_request", vec!["actor_key", "idempotency_key"]),
    ] {
        let actual: Vec<String> = sqlx::query_scalar("SELECT a.attname::text FROM pg_index i JOIN pg_class c ON c.oid=i.indrelid JOIN pg_namespace n ON n.oid=c.relnamespace CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY k(attnum, ord) JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=k.attnum WHERE n.nspname='tasks' AND c.relname=$1 AND i.indisprimary ORDER BY k.ord")
            .bind(table).fetch_all(fx.test.admin()).await.unwrap();
        assert_eq!(actual, columns);
    }
}

struct NoViews;
#[async_trait::async_trait]
impl wrapt_shell_api::SavedViewReader for NoViews {
    async fn read(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
    ) -> Result<Option<wrapt_shell_api::SavedView>, wrapt_shell_api::ShellError> {
        Ok(None)
    }
}
pub(super) fn tools(fx: &Fx) -> Vec<wrapt_mcp_api::ToolSpec> {
    let late = wrapt_tasks::LateTools::new();
    late.set(fx.deps.clone(), std::sync::Arc::new(NoViews));
    wrapt_tasks::mcp_tools(late)
}
pub(super) async fn call(
    tools: &[wrapt_mcp_api::ToolSpec],
    cx: &Ctx,
    name: &str,
    args: serde_json::Value,
) -> Result<wrapt_mcp_api::ToolOutput, wrapt_mcp_api::ToolError> {
    (tools.iter().find(|tool| tool.name == name).unwrap().handler)(wrapt_mcp_api::ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
}

#[tokio::test]
async fn every_direct_tool_ledgers_agent_and_person_replays_and_noops_atomically() {
    use serde_json::json;
    let fx = Fx::new().await;
    let tools = tools(&fx);
    for cx in [fx.agent_cx(true), fx.cx(crate::support::member(1))] {
        let task = fx
            .service
            .create(&fx.cx(crate::support::member(1)), create("Work"))
            .await
            .unwrap();
        let target = fx
            .service
            .create(&fx.cx(crate::support::member(1)), create("Target"))
            .await
            .unwrap();
        for (name, mut args) in [
            ("tasks.create", json!({"title":"Ledger work"})),
            (
                "tasks.update",
                json!({"key":task.key,"patch":{"title":task.title},"expected_version":1}),
            ),
            (
                "tasks.edit_description",
                json!({"key":task.key,"ops":[{"op":"append","markdown":"Fictional addition"}]}),
            ),
            (
                "tasks.link",
                json!({"key":task.key,"op":"remove","kind":"blocks","target":target.key,"expected_version":2}),
            ),
        ] {
            args["idempotency_key"] = json!(name);
            let first = call(&tools, &cx, name, args.clone()).await.unwrap();
            let again = call(&tools, &cx, name, args.clone()).await.unwrap();
            assert_eq!(again, first);
            args["reason"] = json!("Different body");
            let error = call(&tools, &cx, name, args).await.unwrap_err();
            assert_eq!(error.code, wrapt_core::ErrorCode::IdempotencyKeyReused);
        }
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.tool_request")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 8);
}

#[tokio::test]
async fn request_keys_include_the_source_and_the_on_behalf_of_user_and_housekeeping_expires_them() {
    use serde_json::json;
    use wrapt_core::time::Clock;
    let fx = Fx::new().await;
    let tools = tools(&fx);
    let (actor, principal) = agent(2, true);
    let other_user = Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    for cx in [
        fx.agent_cx(true),
        caller(&fx, "TH-2", PolicyMode::Direct),
        other_user,
        fx.cx(crate::support::member(1)),
    ] {
        let result = call(
            &tools,
            &cx,
            "tasks.create",
            json!({"title":"Independent request","idempotency_key":"shared"}),
        )
        .await
        .unwrap();
        assert_eq!(result.value["status"], "applied");
    }
    assert_eq!(fx.count().await, 4);
    fx.clock.advance(jiff::SignedDuration::from_hours(24));
    crate::support::jobs::run(&fx, "tasks.housekeeping").await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.tool_request")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 4);
    fx.clock.advance(jiff::SignedDuration::from_secs(1));
    call(
        &tools,
        &fx.agent_cx(true),
        "tasks.create",
        json!({"title":"Fresh request","idempotency_key":"fresh"}),
    )
    .await
    .unwrap();
    crate::support::jobs::run(&fx, "tasks.housekeeping").await;
    let dates: Vec<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT created_at FROM tasks.tool_request")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(dates, vec![fx.clock.now()]);
}

#[tokio::test]
async fn failed_direct_write_rolls_back_the_request_task_graph_and_events() {
    use serde_json::json;
    let fx = Fx::new().await;
    let mut deps = fx.deps.clone();
    deps.events = wrapt_events::Events::builder().build().unwrap();
    let late = wrapt_tasks::LateTools::new();
    late.set(deps, std::sync::Arc::new(NoViews));
    let tools = wrapt_tasks::mcp_tools(late);
    assert!(
        call(
            &tools,
            &fx.agent_cx(true),
            "tasks.create",
            json!({"title":"Rolled back fictional work","idempotency_key":"rollback"})
        )
        .await
        .is_err()
    );
    assert_eq!(fx.count().await, 0);
    let (requests,entities,events):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM tasks.tool_request),(SELECT count(*) FROM graph.entity),(SELECT count(*) FROM events.outbox)").fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!((requests, entities, events), (0, 0, 0));
}

struct PendingGate;
#[async_trait::async_trait]
impl wrapt_shell_api::ProposalService for PendingGate {
    async fn submit(
        &self,
        _: &Ctx,
        _: wrapt_shell_api::ProposalDraft,
    ) -> Result<wrapt_shell_api::Submitted, wrapt_shell_api::ShellError> {
        Err(wrapt_shell_api::ShellError::NotFound)
    }
    async fn get(
        &self,
        _: &Ctx,
        _: &wrapt_core::refs::HumanKey,
    ) -> Result<wrapt_shell_api::Proposal, wrapt_shell_api::ShellError> {
        Err(wrapt_shell_api::ShellError::NotFound)
    }
    async fn gate(
        &self,
        _: &Ctx,
        _: wrapt_shell_api::ProposalDraft,
    ) -> Result<wrapt_shell_api::GateOutcome, wrapt_shell_api::ShellError> {
        Ok(wrapt_shell_api::GateOutcome::Pending(
            "PC-9".parse().unwrap(),
        ))
    }
}

#[tokio::test]
async fn pending_gates_report_settling_and_proposed_audit_outcomes_without_writing() {
    use serde_json::json;
    let fx = Fx::new().await;
    let cx = fx.agent_cx(false);
    let task = fx
        .service
        .create(&fx.cx(crate::support::member(1)), create("Pending work"))
        .await
        .unwrap();
    let gate = wrapt_tasks::LateTaskGate::new();
    gate.set(std::sync::Arc::new(PendingGate));
    let late = wrapt_tasks::LateTools::with_gate(gate);
    late.set(fx.deps.clone(), std::sync::Arc::new(NoViews));
    let tools = wrapt_tasks::mcp_tools(late);
    for (name, mut args) in [
        (
            "tasks.update",
            json!({"key":task.key,"expected_version":1,"patch":{"title":"Pending"}}),
        ),
        (
            "tasks.edit_description",
            json!({"key":task.key,"ops":[{"op":"append","markdown":"Pending"}]}),
        ),
        (
            "tasks.link",
            json!({"key":task.key,"expected_version":1,"op":"add","kind":"blocks","target":"T-9"}),
        ),
    ] {
        args["idempotency_key"] = json!(name);
        let result = call(&tools, &cx, name, args).await.unwrap();
        assert_eq!(result.outcome, wrapt_mcp_api::Outcome::Proposed);
        assert_eq!(
            result.value,
            json!({"status":"proposed","proposal":"PC-9","review_url":"/review/PC-9","settling":true})
        );
    }
    assert_eq!(
        fx.service
            .get(&fx.cx(crate::support::member(1)), &task.key)
            .await
            .unwrap()
            .version,
        task.version
    );
}
