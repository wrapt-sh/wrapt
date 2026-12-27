//! WK2a H1: a handler's policy floor and the caller's `review_required` reach both `submit` and
//! `gate`, before the guard evaluator; old handlers (no floor) behave as before.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support::review::*;
use serde_json::json;
use wrapt_shell_api::{GateOutcome, PolicyFloor, ShellError};

fn agent_policy(mode: &str) -> serde_json::Value {
    json!({"crm:write":{"mode":mode}})
}

#[tokio::test]
async fn review_floor_and_review_required_never_apply_directly() {
    for (floor, required) in [
        (Some(PolicyFloor::Review), false),
        (None, true),
        (Some(PolicyFloor::Review), true),
    ] {
        for via_gate in [true, false] {
            let fx = ReviewFx::new().await;
            *fx.handler.controls.policy_floor.lock().unwrap() = floor;
            let agent = fx.agent_with_guards(agent_policy("direct")).await;
            let target = fx.target(json!({"name":null})).await;
            let mut d = draft(Some(&target), "k", "name", json!("B"));
            d.review_required = required;
            let id = if via_gate {
                match fx.service().gate(&agent, d).await.unwrap() {
                    GateOutcome::Proposed(key) => fx.service().get(&agent, &key).await.unwrap().id,
                    other => panic!("expected Proposed, got {other:?}"),
                }
            } else {
                fx.service().submit(&agent, d).await.unwrap().proposal.id
            };
            assert_eq!(fx.effects(id).await, 0, "{floor:?} {required} {via_gate}");
            let p = fx.stored(id).await;
            assert_eq!(p["state"], "pending");
        }
    }
}

#[tokio::test]
async fn deny_floor_denies_whatever_the_callers_mode() {
    for mode in ["direct", "review", "record_only"] {
        let fx = ReviewFx::new().await;
        *fx.handler.controls.policy_floor.lock().unwrap() = Some(PolicyFloor::Deny);
        let agent = fx.agent_with_guards(agent_policy(mode)).await;
        let target = fx.target(json!({"name":null})).await;
        let d = draft(Some(&target), "k", "name", json!("B"));
        assert_eq!(
            fx.service().gate(&agent, d.clone()).await.unwrap(),
            GateOutcome::Denied,
            "{mode}"
        );
        assert_eq!(
            fx.service().submit(&agent, d).await.unwrap_err(),
            ShellError::Forbidden,
            "{mode}"
        );
    }
}

#[tokio::test]
async fn handlers_without_a_floor_and_record_only_are_unchanged() {
    let fx = ReviewFx::new().await;
    let agent = fx.agent_with_guards(agent_policy("direct")).await;
    let target = fx.target(json!({"name":null})).await;
    let d = draft(Some(&target), "k", "name", json!("B"));
    assert!(matches!(
        fx.service().gate(&agent, d).await.unwrap(),
        GateOutcome::Applied { .. }
    ));
    *fx.handler.controls.policy_floor.lock().unwrap() = Some(PolicyFloor::Review);
    let rec = fx.agent_with_guards(agent_policy("record_only")).await;
    let t2 = fx.target(json!({"name":null})).await;
    let d = draft(Some(&t2), "k2", "name", json!("B"));
    assert!(matches!(
        fx.service().gate(&rec, d).await.unwrap(),
        GateOutcome::Recorded(_)
    ));
}
