//! Delayed callbacks record the current durable intent's actor and note.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use std::sync::Arc;
use support::{review::*, user};
use uuid::Uuid;
use wrapt_shell_api::{GateOutcome, Proposal, ProposalId};

async fn proposal_by_idem(fx: &ReviewFx, idem: &str) -> Proposal {
    let key: String = sqlx::query_scalar(
        "SELECT 'PC-' || number::text FROM shell.proposal WHERE idempotency_key=$1",
    )
    .bind(idem)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    fx.service()
        .get(&fx.system_ctx(), &key.parse().unwrap())
        .await
        .unwrap()
}

async fn assert_recorded(
    fx: &ReviewFx,
    id: ProposalId,
    target: Uuid,
    state: &str,
    requester: u128,
    note: Option<&str>,
) {
    let transitions: Vec<(Value, Option<String>)> = sqlx::query_as(
        "SELECT actor,note FROM shell.proposal_transition WHERE proposal_id=$1 AND to_state=$2",
    )
    .bind(id.as_uuid())
    .bind(state)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let events: Vec<Value> =
        sqlx::query_scalar("SELECT actor FROM events.outbox WHERE type=$1 AND payload->>'id'=$2")
            .bind(format!("review.proposal.{state}"))
            .bind(id.to_string())
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    fx.drain().await;
    fx.replay("activity").await;
    let activity: Vec<Value> =
        sqlx::query_scalar("SELECT actor FROM events.activity WHERE kind=$1 AND subject_id=$2")
            .bind(state)
            .bind(target)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    let actor = json!({"type":"user","user_id":user(requester)});
    assert_eq!(
        (transitions, events, activity),
        (
            vec![(actor.clone(), note.map(str::to_owned))],
            vec![actor.clone()],
            vec![actor]
        ),
        "transition, event and activity must name the current intent's requester and note",
    );
}

#[tokio::test]
async fn review_record_delayed_policy_callback_uses_current_human_approver() {
    let fx = ReviewFx::new().await;
    let agent = fx
        .agent_with_guards(json!({"crm:write":{"mode":"direct"}}))
        .await;
    let target = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&target), "delayed-policy-actor", "name", json!("B"));
    d.reviewers = vec![user(2)];
    let old = Arc::new(Barrier::default());
    let human = Arc::new(Barrier::default());
    fx.handler.calls([
        CallMode::BeforeBegin(old.clone()),
        CallMode::AfterCommit(human.clone()),
    ]);
    let service = fx.service();
    let policy_call = service.gate(&agent, d);
    tokio::pin!(policy_call);
    tokio::select! { r=&mut policy_call => panic!("early policy result: {r:?}"), ()=old.wait()=>{} }
    let p = proposal_by_idem(&fx, "delayed-policy-actor").await;
    assert_eq!(p.op.as_deref(), Some("apply"));
    assert_eq!(fx.effects(p.id).await, 0);
    fx.deps
        .identity
        .agent_grants()
        .revoke(
            &fx.ctx(1),
            agent.principal().agent.as_ref().unwrap().grant_id,
            "fixture_revoked",
        )
        .await
        .unwrap();
    fx.elapse_lease();
    fx.reconcile().await;
    let fallback = fx.stored(p.id).await;
    assert!(fallback["op"].is_null() && fallback["decided_by"].is_null());
    assert_eq!(
        fallback["policy_outcome"]["fallback"]["code"],
        "grant_revoked"
    );
    let api = fx.api();
    let key = p.key.to_string();
    let approval = api.decide_proposal(
        "u2",
        &key,
        "approve",
        json!({}),
        fallback["version"].as_i64(),
    );
    tokio::pin!(approval);
    tokio::select! { r=&mut approval => panic!("early approval: {:?}", r.body), ()=human.wait()=>{} }
    let committed = fx.stored(p.id).await;
    assert_eq!(committed["state"], "approved");
    assert_eq!(
        committed["op_actor"]["actor"],
        json!({"type":"user","user_id":user(2)})
    );
    assert_eq!(
        fx.effects(p.id).await,
        1,
        "human module transaction committed before old callback resumes"
    );
    old.release.notify_one();
    let result = (&mut policy_call).await.unwrap();
    assert!(matches!(result, GateOutcome::Applied { .. }));
    let recorded = fx.stored(p.id).await;
    assert_eq!(recorded["state"], "applied");
    assert!(recorded["op"].is_null());
    assert_recorded(&fx, p.id, target.id, "applied", 2, None).await;
    human.release.notify_one();
    let reply = approval.await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    assert_eq!(
        fx.stored(p.id).await,
        recorded,
        "human callback must be a no-op"
    );
    assert_eq!(fx.effects(p.id).await, 1);
    assert_recorded(&fx, p.id, target.id, "applied", 2, None).await;
}

#[tokio::test]
async fn review_record_delayed_revert_callback_uses_current_requester_and_note() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "delayed-revert-actor", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    let api = fx.api();
    let key = p.key.to_string();
    let approval = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(1))
        .await;
    assert_eq!(approval.status, 200, "{:?}", approval.body);
    assert_eq!(approval.body["state"], "applied");
    let old = Arc::new(Barrier::default());
    let next = Arc::new(Barrier::default());
    fx.handler.calls([
        CallMode::BeforeBegin(old.clone()),
        CallMode::AfterCommit(next.clone()),
    ]);
    let first = api.decide_proposal(
        "u2",
        &key,
        "revert",
        json!({"note":"Request A"}),
        approval.body["version"].as_i64(),
    );
    tokio::pin!(first);
    tokio::select! { r=&mut first => panic!("early first revert: {:?}", r.body), ()=old.wait()=>{} }
    // Settlement fences A's paused attempt; an inactive requester clears that intent.
    fx.deactivate(2).await;
    fx.elapse_lease();
    fx.reconcile().await;
    let cleared = fx.stored(p.id).await;
    assert_eq!(cleared["state"], "applied");
    assert!(cleared["op"].is_null());
    assert_eq!(cleared["error"]["code"], "requester_inactive");
    let second = api.decide_proposal(
        "u3",
        &key,
        "revert",
        json!({"note":"Request B"}),
        cleared["version"].as_i64(),
    );
    tokio::pin!(second);
    tokio::select! { r=&mut second => panic!("early second revert: {:?}", r.body), ()=next.wait()=>{} }
    let committed = fx.stored(p.id).await;
    assert_eq!(committed["state"], "applied");
    assert_eq!(
        committed["op_actor"]["actor"],
        json!({"type":"user","user_id":user(3)})
    );
    assert_eq!(committed["op_actor"]["note"], "Request B");
    let values: (i64, Value) =
        sqlx::query_as("SELECT version,fields FROM fx_widgets.review_target WHERE id=$1")
            .bind(target.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        values,
        (3, json!({"name":"A"})),
        "B's reversal committed before A resumes"
    );
    old.release.notify_one();
    let reply = (&mut first).await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    let recorded = fx.stored(p.id).await;
    assert_eq!(recorded["state"], "reverted");
    assert!(recorded["op"].is_null());
    assert_recorded(&fx, p.id, target.id, "reverted", 3, Some("Request B")).await;
    next.release.notify_one();
    let reply = second.await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    assert_eq!(
        fx.stored(p.id).await,
        recorded,
        "B's callback must be a no-op"
    );
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM fx_widgets.review_target WHERE id=$1")
            .bind(target.id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(version, 3, "there is exactly one reversal");
    assert_recorded(&fx, p.id, target.id, "reverted", 3, Some("Request B")).await;
}
