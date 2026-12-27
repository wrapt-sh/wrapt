//! D7/D8: the gate evaluates authoritative data and records durable policy decisions.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::{review::*, user};
use wrapt_core::{Ctx, HasErrorCode};
use wrapt_realtime::broadcast::BroadcastMessage;
use wrapt_shell::{PublishFailed, Publisher};
use wrapt_shell_api::{GateOutcome, Proposal, ProposalSource};

fn policy(guards: &Value) -> Value {
    json!({"crm:write":{"mode":"direct_above","min_confidence":0.8,"guards":guards}})
}
fn sources() -> Vec<ProposalSource> {
    ["https://acme.example/a", "https://other.example/b"]
        .into_iter()
        .map(|url| serde_json::from_value(json!({"url":url})).unwrap())
        .collect()
}
async fn proposal(fx: &ReviewFx, cx: &Ctx, result: GateOutcome) -> Proposal {
    let key = match result {
        GateOutcome::Applied { key, .. }
        | GateOutcome::Proposed(key)
        | GateOutcome::Pending(key)
        | GateOutcome::Recorded(key) => key,
        GateOutcome::Denied => panic!("unexpected denial"),
    };
    fx.service().get(cx, &key).await.unwrap()
}

#[tokio::test]
async fn review_gate_modes_and_confidence() {
    let fx = ReviewFx::new().await;
    for (mode, confidence, expected) in [
        ("review", 0.9, "pending"),
        ("direct_above", 0.79, "pending"),
        ("direct_above", 0.8, "auto_applied"),
        ("direct", 0.0, "auto_applied"),
    ] {
        let entry = if mode == "direct_above" {
            json!({"mode":mode,"min_confidence":0.8})
        } else {
            json!({"mode":mode})
        };
        let agent = fx.agent_with_guards(json!({"crm:write":entry})).await;
        let target = fx.target(json!({"name":null})).await;
        let mut d = draft(Some(&target), &target.id.to_string(), "name", json!("B"));
        d.confidence = Some(confidence);
        let result = fx.service().gate(&agent, d.clone()).await.unwrap();
        if expected == "auto_applied" {
            assert!(
                matches!(&result, GateOutcome::Applied { applied, .. } if applied.inverse == json!({"name":null}))
            );
        } else {
            assert!(matches!(&result, GateOutcome::Proposed(_)));
        }
        let p = proposal(&fx, &agent, result).await;
        assert_eq!(p.state.as_str(), expected);
        assert_eq!(
            fx.effects(p.id).await,
            i64::from(expected == "auto_applied")
        );
        let replay = fx.service().submit(&agent, d).await.unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.proposal.key, p.key);
    }
    let denied = fx.agent_with_guards(json!({"*":{"mode":"deny"}})).await;
    let target = fx.target(json!({"name":null})).await;
    let d = draft(Some(&target), "denied", "name", json!("B"));
    assert_eq!(
        fx.service().gate(&denied, d.clone()).await.unwrap(),
        GateOutcome::Denied
    );
    assert_eq!(
        fx.service()
            .submit(&denied, d.clone())
            .await
            .unwrap_err()
            .error_code()
            .as_str(),
        "forbidden"
    );
    assert_eq!(
        fx.api_with_principal(denied.principal().clone())
            .propose("extra-review", &d)
            .await
            .status,
        403
    );
}

#[derive(Default)]
struct Capture(Mutex<Vec<BroadcastMessage>>);
#[async_trait]
impl Publisher for Capture {
    async fn publish(
        &self,
        _: &wrapt_db::Db,
        messages: &[BroadcastMessage],
    ) -> Result<(), PublishFailed> {
        self.0.lock().unwrap().extend_from_slice(messages);
        Ok(())
    }
}
#[tokio::test]
async fn review_gate_record_only_and_test_are_inert_and_expire_in_seven_days() {
    let capture = Arc::new(Capture::default());
    let fx = ReviewFx::publishing(capture.clone()).await;
    for (mode, test, person) in [
        ("record_only", false, false),
        ("direct_above", true, false),
        ("review", true, true),
    ] {
        let agent = fx.agent_with_guards(policy(&json!({}))).await;
        let cx = if person {
            fx.ctx(1)
        } else if mode == "record_only" {
            fx.agent_with_guards(json!({"*":{"mode":"record_only"}}))
                .await
        } else {
            agent
        };
        let target = fx.target(json!({"name":null})).await;
        let mut d = draft(
            Some(&target),
            &format!("record-{mode}-{person}"),
            "name",
            json!("B"),
        );
        d.test = test;
        d.confidence = Some(0.9);
        let result = fx.service().gate(&cx, d).await.unwrap();
        assert!(matches!(result, GateOutcome::Recorded(_)));
        let p = proposal(&fx, &cx, result).await;
        assert!(p.test);
        assert_eq!(p.state.as_str(), "pending");
        assert_eq!(p.policy_outcome.unwrap()["outcome"], "recorded");
        assert_eq!(
            p.expires_at
                .as_jiff()
                .duration_since(p.created_at.as_jiff())
                .as_secs(),
            7 * 86_400
        );
        for query in [
            "".to_owned(),
            "test=true".into(),
            format!("source={}", p.source_ref),
        ] {
            let reply = fx.api().proposals("u1", &query).await;
            assert_eq!(reply.status, 200);
            assert!(reply.body["items"].as_array().unwrap().is_empty());
        }
        let listed = fx
            .api()
            .proposals("u1", &format!("test=true&source={}", p.source_ref))
            .await;
        assert!(
            listed.body["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["key"] == p.key.to_string())
        );
        for action in ["approve", "reject", "withdraw", "retry", "revert"] {
            let reply = fx
                .api()
                .decide_proposal(
                    "u1",
                    &p.key.to_string(),
                    action,
                    if action == "reject" {
                        json!({"reason_code":"wrong"})
                    } else {
                        json!({})
                    },
                    Some(1),
                )
                .await;
            assert_eq!(reply.status, 409, "{action}: {:?}", reply.body);
        }
        assert_eq!(fx.effects(p.id).await, 0);
    }
    fx.drain().await;
    let items: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE type_id LIKE 'review.%'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let activity: i64 = sqlx::query_scalar("SELECT count(*) FROM events.activity")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!((items, activity), (0, 0));
    assert!(!capture.0.lock().unwrap().iter().any(
        |m| matches!(m, BroadcastMessage::User {kind, ..} if kind.starts_with("review.proposal."))
    ));
    let facets: Vec<Value> = sqlx::query_scalar(
        "SELECT facets FROM events.outbox WHERE type='review.proposal.submitted'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(facets.len(), 3);
    assert!(facets.iter().all(|f| f["test"] == true));
    fx.clock
        .advance(jiff::SignedDuration::from_secs(8 * 86_400));
    fx.run_review_job("review.expire").await;
    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM shell.proposal")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(states.iter().all(|s| s == "pending"));
}

#[tokio::test]
async fn review_gate_each_guard_fails_closed_and_names_the_failure() {
    let fx = ReviewFx::new().await;
    for (guards, field, initial, failure) in [
        (
            json!({"only_empty_fields":true}),
            "name",
            json!("occupied"),
            "only_empty_fields",
        ),
        (
            json!({"allowed_fields":["name"]}),
            "title",
            Value::Null,
            "allowed_fields",
        ),
        (json!({"min_sources":3}), "name", Value::Null, "min_sources"),
        (
            json!({"max_items_per_run":0}),
            "name",
            Value::Null,
            "max_items_per_run",
        ),
        (
            json!({"unexpected":true}),
            "name",
            Value::Null,
            "unexpected",
        ),
        (
            json!({"allowed_fields":"name"}),
            "name",
            Value::Null,
            "allowed_fields",
        ),
    ] {
        let agent = fx.agent_with_guards(policy(&guards)).await;
        let target = fx.target(json!({field:initial})).await;
        let mut d = draft(Some(&target), &target.id.to_string(), field, json!("B"));
        d.confidence = Some(0.9);
        d.sources = sources();
        d.payload["changes"][0]["before"] = Value::Null;
        let result = fx.service().gate(&agent, d).await.unwrap();
        assert!(
            matches!(result, GateOutcome::Proposed(_)),
            "{failure}: {result:?}"
        );
        let p = proposal(&fx, &agent, result).await;
        assert!(
            p.policy_outcome.unwrap()["guards"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["name"] == failure && g["passed"] == false)
        );
        assert_eq!(fx.effects(p.id).await, 0);
    }
}

#[tokio::test]
async fn review_gate_all_guards_and_exact_scope_override_wildcard() {
    let fx = ReviewFx::new().await;
    let mut policies = policy(
        &json!({"only_empty_fields":true,"allowed_fields":["name"],"min_sources":2,"max_items_per_run":3}),
    );
    policies["*"] = json!({"mode":"deny","guards":{"unknown":true}});
    let agent = fx.agent_with_guards(policies).await;
    let target = fx.target(json!({"name":null})).await;
    let mut d = draft(Some(&target), "all-guards", "name", json!("B"));
    d.confidence = Some(0.9);
    d.sources = sources();
    let result = fx.service().gate(&agent, d).await.unwrap();
    assert!(matches!(result, GateOutcome::Applied { .. }));
    let p = proposal(&fx, &agent, result).await;
    assert_eq!(p.state.as_str(), "auto_applied");
    assert_eq!(p.decided_by.as_deref(), Some("policy"));
    assert!(p.op.is_none());
    assert_eq!(fx.effects(p.id).await, 1);
    let items: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE source_ref=$1")
            .bind(p.key.to_string())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(items, 0);
    fx.drain().await;
    let activity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity WHERE kind='auto_applied' AND subject_id=$1",
    )
    .bind(target.id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(activity, 1);
}

#[tokio::test]
async fn review_gate_reference_sources_resolve_for_the_proposer() {
    let fx = ReviewFx::new().await;
    let agent = fx
        .agent_with_guards(policy(&json!({"min_sources":2})))
        .await;
    let visible = fx.target(json!({"name":null})).await;
    let hidden = fx
        .target_acl(
            json!({}),
            wrapt_graph::Acl {
                visibility: wrapt_authz::Visibility::Restricted,
                principals: vec![user(2).as_uuid()],
                data_class: None,
            },
        )
        .await;
    let mut d = draft(Some(&visible), "refs-hidden", "name", json!("B"));
    d.confidence = Some(0.9);
    d.sources = [&visible, &hidden]
        .into_iter()
        .map(|t| serde_json::from_value(json!({"ref":t.reference})).unwrap())
        .collect();
    assert!(matches!(
        fx.service().gate(&agent, d.clone()).await.unwrap(),
        GateOutcome::Proposed(_)
    ));
    let another = fx.target(json!({})).await;
    d.idempotency_key = "refs-visible".into();
    d.sources[1].reference = Some(another.reference);
    assert!(matches!(
        fx.service().gate(&agent, d).await.unwrap(),
        GateOutcome::Applied { .. }
    ));
}

#[tokio::test]
async fn review_gate_reference_sources_count_canonical_entities_despite_anchors() {
    let fx = ReviewFx::new().await;
    let agent = fx
        .agent_with_guards(policy(&json!({"min_sources":2})))
        .await;
    let target = fx.target(json!({"name":null})).await;
    let other = fx.target(json!({})).await;
    let mut d = draft(Some(&target), "anchored-sources", "name", json!("B"));
    d.confidence = Some(0.9);
    d.sources = [
        format!("{}#b7f3", target.reference),
        target.reference.to_string(),
    ]
    .into_iter()
    .map(|r| serde_json::from_value(json!({"ref":r})).unwrap())
    .collect();
    assert!(matches!(
        fx.service().gate(&agent, d.clone()).await.unwrap(),
        GateOutcome::Proposed(_)
    ));
    d.idempotency_key = "distinct-anchored-sources".into();
    d.sources[1].reference = Some(other.reference);
    assert!(matches!(
        fx.service().gate(&agent, d).await.unwrap(),
        GateOutcome::Applied { .. }
    ));
}

#[tokio::test]
async fn review_gate_outbound_never_applies_directly() {
    let fx = ReviewFx::new().await;
    for mode in ["direct", "direct_above"] {
        let entry = if mode == "direct_above" {
            json!({"mode":mode,"min_confidence":0.8})
        } else {
            json!({"mode":mode})
        };
        let agent = fx.agent_with_guards(json!({"*":entry})).await;
        let target = fx.target(json!({"text":null})).await;
        let mut d = draft(Some(&target), mode, "text", json!("B"));
        d.kind = POST.into();
        d.payload = json!({"text":"B"});
        d.confidence = Some(0.99);
        assert!(matches!(
            fx.service().gate(&agent, d).await.unwrap(),
            GateOutcome::Proposed(_)
        ));
    }
    let effects: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_widgets.review_effect")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(effects, 0);
}

#[tokio::test]
async fn review_gate_ten_concurrent_calls_reserve_exactly_three_on_the_derived_source() {
    let fx = ReviewFx::new().await;
    let agent = fx.agent_with_guards(json!({"*":{"mode":"direct_above","min_confidence":0.8,"guards":{"max_items_per_run":3}}})).await;
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..10 {
        let target = fx.target(json!({"name":null})).await;
        let mut d = draft(
            Some(&target),
            &format!("concurrent-{n}"),
            "name",
            json!("B"),
        );
        d.confidence = Some(0.9);
        let svc = fx.service();
        let cx = agent.clone();
        tasks.spawn(async move { svc.gate(&cx, d).await.unwrap() });
    }
    let mut applied = 0;
    let mut proposed = 0;
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            GateOutcome::Applied { .. } => applied += 1,
            GateOutcome::Proposed(_) => proposed += 1,
            r => panic!("{r:?}"),
        }
    }
    assert_eq!((applied, proposed), (3, 7));
    let counters: Vec<(String, i64)> =
        sqlx::query_as("SELECT source_ref,count FROM shell.run_counter")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(counters, vec![("TH-1".into(), 3)]);
    let target = fx.target(json!({"name":null})).await;
    let mut spoof = draft(Some(&target), "spoof-budget", "name", json!("B"));
    spoof.confidence = Some(0.9);
    spoof.source_ref = Some("TH-2".into());
    assert_eq!(
        fx.service()
            .gate(&agent, spoof)
            .await
            .unwrap_err()
            .error_code()
            .as_str(),
        "validation_failed"
    );
    let effects: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_widgets.review_effect")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(effects, 3);
}

#[tokio::test]
async fn review_gate_field_filled_between_validate_and_apply_falls_back_with_items() {
    let fx = ReviewFx::new().await;
    let agent = fx
        .agent_with_guards(policy(&json!({"only_empty_fields":true})))
        .await;
    let target = fx.target(json!({"name":null})).await;
    let mut d = draft(Some(&target), "stale-policy", "name", json!("B"));
    d.confidence = Some(0.9);
    let barrier = Arc::new(Barrier::default());
    fx.handler.calls([CallMode::BeforeBegin(barrier.clone())]);
    let svc = fx.service();
    let call = svc.gate(&agent, d);
    tokio::pin!(call);
    tokio::select! { r=&mut call => panic!("early result: {r:?}"), ()=barrier.wait()=>{} }
    fx.edit_target(&target, json!({"name":"filled"})).await;
    barrier.release.notify_one();
    let result = call.await.unwrap();
    assert!(matches!(result, GateOutcome::Proposed(_)));
    let p = proposal(&fx, &agent, result).await;
    assert_eq!(p.state.as_str(), "pending");
    assert!(p.decided_by.is_none() && p.op.is_none());
    assert_eq!(
        p.policy_outcome.unwrap()["fallback"]["code"],
        "proposal_stale"
    );
    assert_eq!(fx.effects(p.id).await, 0);
    let items:i64=sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE source_ref=$1 AND type_id='review.request' AND state='open'").bind(p.key.to_string()).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(items, 1);
}
