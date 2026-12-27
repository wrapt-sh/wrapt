//! Grant noise budgets, ownership and the registered condition lifecycle through shell tools.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::{Fx, user};
use wrapt_core::{Ctx, principal::PolicyMode};
use wrapt_mcp_api::ToolCall;
use wrapt_shell::{LateDeps, mcp_tools};

async fn call(
    fx: &Fx,
    cx: &Ctx,
    name: &str,
    args: Value,
) -> Result<Value, wrapt_mcp_api::ToolError> {
    let late = LateDeps::new();
    late.set(fx.deps.clone());
    let tool = mcp_tools(late)
        .into_iter()
        .find(|t| t.name == name)
        .unwrap();
    (tool.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
    .map(|o| o.value)
}

#[tokio::test]
async fn daily_budget_serializes_concurrent_notices_and_resets_for_the_same_grant() {
    let fx = Fx::comments().await;
    let cx = fx.agent_ctx(2, "TH-1", &["inbox:read", "inbox:write"]);
    for i in 0..9 {
        let result = call(
            &fx,
            &cx,
            "inbox.notify",
            json!({"kind":"fyi","title":"Fictional notice","idempotency_key":format!("first-{i}")}),
        )
        .await
        .unwrap();
        assert_eq!(result["folded"], false);
    }
    let (a, b) = tokio::join!(
        call(
            &fx,
            &cx,
            "inbox.notify",
            json!({"kind":"fyi","title":"Tenth","idempotency_key":"tenth"})
        ),
        call(
            &fx,
            &cx,
            "inbox.notify",
            json!({"kind":"fyi","title":"Eleventh","idempotency_key":"eleventh"})
        ),
    );
    assert_ne!(a.unwrap()["folded"], b.unwrap()["folded"]);
    assert_eq!(fx.items_of(2).await.len(), 10);
    fx.clock.advance(jiff::SignedDuration::from_hours(24));
    let next = call(
        &fx,
        &cx,
        "inbox.notify",
        json!({"kind":"fyi","title":"Next day","idempotency_key":"next-day"}),
    )
    .await
    .unwrap();
    assert_eq!(next["folded"], false);
    assert_eq!(fx.items_of(2).await.len(), 11);
}

#[tokio::test]
async fn resolving_cannot_touch_another_producer_with_the_same_dedupe_key() {
    let fx = Fx::comments().await;
    let a = fx.agent_ctx(2, "TH-1", &["inbox:read", "inbox:write"]);
    let b = fx.agent_ctx(2, "TH-2", &["inbox:read", "inbox:write"]);
    let mut ids = Vec::new();
    for cx in [&a, &b] {
        let result = call(&fx,cx,"inbox.notify",json!({"kind":"decision","title":"Fictional decision","dedupe_key":"shared","idempotency_key":"raise"})).await.unwrap();
        ids.push(result["item_id"].as_str().unwrap().to_owned());
    }
    assert_ne!(ids[0], ids[1]);
    let error = call(
        &fx,
        &a,
        "inbox.resolve",
        json!({"item_id":ids[1],"idempotency_key":"not-mine"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, wrapt_core::ErrorCode::NotFound);
    call(
        &fx,
        &a,
        "inbox.resolve",
        json!({"item_id":ids[0],"idempotency_key":"mine"}),
    )
    .await
    .unwrap();
    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM shell.inbox_item WHERE type_id='inbox.agent_decision' ORDER BY source_ref")
        .fetch_all(fx.test.admin()).await.unwrap();
    assert_eq!(states, ["resolved", "open"]);
}

#[tokio::test]
async fn decision_condition_stays_true_until_explicit_resolution_and_person_items_are_hidden() {
    let fx = Fx::comments().await;
    let cx = fx.agent_ctx_with(
        2,
        "TH-1",
        &["inbox:read", "inbox:write"],
        Some(PolicyMode::Review),
    );
    let result = call(
        &fx,
        &cx,
        "inbox.notify",
        json!({"kind":"decision","title":"Fictional decision","idempotency_key":"condition"}),
    )
    .await
    .unwrap();
    let item = fx
        .items_of(2)
        .await
        .into_iter()
        .find(|i| i.id.to_string() == result["item_id"].as_str().unwrap())
        .unwrap();
    let spec = fx.deps.registry.spec("inbox.agent_decision").unwrap();
    assert_eq!(spec.lifecycle, wrapt_shell_api::Lifecycle::Condition);
    assert!(!spec.done_allowed);
    assert!(
        fx.deps
            .registry
            .condition(spec.id)
            .unwrap()
            .still_true(
                &fx.ctx(2),
                &wrapt_shell_api::ConditionItem {
                    type_id: spec.id.into(),
                    subject_ref: None,
                    source_ref: Some("TH-1".into()),
                    dedupe_key: item.dedupe_key,
                }
            )
            .await
    );
    let own = wrapt_shell::inbox_service(fx.deps.clone())
        .raise(
            &fx.ctx(2),
            support::draft(
                support::ASSIGNED,
                &[user(2)],
                None,
                "A person's own assignment",
            ),
        )
        .await
        .unwrap();
    let error = call(
        &fx,
        &cx,
        "inbox.resolve",
        json!({"item_id":own.raised[0].item_id,"idempotency_key":"assignment"}),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, wrapt_core::ErrorCode::NotFound);
}
