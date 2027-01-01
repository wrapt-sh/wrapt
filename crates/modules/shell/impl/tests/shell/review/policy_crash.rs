//! D9: policy intents cannot become reviewable while any module write remains uncertain.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::json;
use support::review::*;
use wrapt_core::Ctx;
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, GateOutcome, Proposal, ProposalDraft,
};

async fn agent(fx: &ReviewFx) -> Ctx {
    fx.agent_with_guards(json!({"crm:write":{"mode":"direct_above","min_confidence":0.8}}))
        .await
}
async fn drop_gate(fx: &ReviewFx, cx: &Ctx, mode: CallMode) -> (Proposal, ProposalDraft) {
    let target = fx.target(json!({"name":null})).await;
    let mut d = draft(Some(&target), &target.id.to_string(), "name", json!("B"));
    d.confidence = Some(0.9);
    fx.handler.calls([mode]);
    {
        let svc = fx.service();
        let call = svc.gate(cx, d.clone());
        tokio::pin!(call);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! { r=&mut call => panic!("expected crash: {r:?}"), ()=fx.handler.controls.entered.notified()=>{} }
        }).await.unwrap();
    }
    let key: String = sqlx::query_scalar(
        "SELECT 'PC-' || number::text FROM shell.proposal WHERE idempotency_key=$1",
    )
    .bind(&d.idempotency_key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let p = fx.service().get(cx, &key.parse().unwrap()).await.unwrap();
    assert_eq!(p.state.as_str(), "pending");
    assert_eq!(p.decided_by.as_deref(), Some("policy"));
    assert_eq!(p.op.as_deref(), Some("apply"));
    (p, d)
}
async fn revoke(fx: &ReviewFx, cx: &Ctx) {
    fx.deps
        .identity
        .agent_grants()
        .revoke(
            &fx.ctx(1),
            cx.principal().agent.as_ref().unwrap().grant_id,
            "fixture_revoked",
        )
        .await
        .unwrap();
}
async fn assert_auto(fx: &ReviewFx, p: &Proposal) {
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "auto_applied");
    assert!(row["op"].is_null());
    assert_eq!(fx.effects(p.id).await, 1);
    let requests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM shell.inbox_item WHERE type_id='review.request' AND source_ref=$1",
    )
    .bind(p.key.to_string())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(requests, 0);
}

#[tokio::test]
async fn review_policy_crashes_before_and_after_commit_reconcile_once_and_replay_same_key() {
    let fx = ReviewFx::new().await;
    let cx = agent(&fx).await;
    for mode in [CallMode::CrashBeforeCommit, CallMode::CrashAfterCommit] {
        let (p, d) = drop_gate(&fx, &cx, mode).await;
        let replay = fx.service().submit(&cx, d.clone()).await.unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.proposal.key, p.key);
        fx.reconcile().await;
        assert_eq!(
            fx.stored(p.id).await["state"],
            "pending",
            "fresh lease is respected"
        );
        fx.elapse_lease();
        fx.reconcile().await;
        assert_auto(&fx, &p).await;
        let replay = fx.service().submit(&cx, d).await.unwrap();
        assert_eq!(replay.proposal.key, p.key);
        assert_eq!(replay.proposal.state.as_str(), "auto_applied");
        fx.elapse_lease();
        fx.reconcile().await;
        assert_auto(&fx, &p).await;
    }
}

/// Nobody knows whether the policy's apply took effect: that is an end. It does not go to a person
/// for review, whose approval would do it a second time.
#[tokio::test]
async fn review_policy_apply_with_an_unknown_outcome_is_an_end() {
    let fx = ReviewFx::new().await;
    let cx = agent(&fx).await;
    let (p, d) = drop_gate(&fx, &cx, CallMode::CrashBeforeCommit).await;
    let uncertain = &fx.handler.controls.settle_uncertain;
    uncertain.store(true, std::sync::atomic::Ordering::SeqCst);
    fx.elapse_lease();
    fx.reconcile().await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "failed", "{row}");
    assert!(row["op"].is_null());
    assert_eq!(row["error"]["code"], "outcome_unknown");
    let api = fx.api();
    for action in ["approve", "retry", "revert"] {
        let key = p.key.to_string();
        let version = row["version"].as_i64();
        let reply = api.decide_proposal("u1", &key, action, json!({}), version);
        let reply = reply.await;
        assert_eq!(reply.status, 409, "{action}: {:?}", reply.body);
    }
    // Neither does the queue, nor the agent that sends the same draft again.
    fx.elapse_lease();
    fx.reconcile().await;
    let replay = fx.service().submit(&cx, d).await.unwrap();
    assert!(replay.replayed && replay.proposal.state.as_str() == "failed");
    assert_eq!(fx.stored(p.id).await["attempt"], row["attempt"]);
    assert_eq!(fx.effects(p.id).await, 0);
    let told: Vec<String> =
        sqlx::query_scalar("SELECT title FROM shell.inbox_item WHERE source_ref=$1")
            .bind(p.key.to_string())
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    let title = format!("Check whether {} was applied: nobody knows", p.key);
    assert_eq!(told, [title]);
}

#[tokio::test]
async fn review_policy_crash_after_commit_then_revocation_settles_before_authz() {
    let fx = ReviewFx::new().await;
    let cx = agent(&fx).await;
    let (p, _) = drop_gate(&fx, &cx, CallMode::CrashAfterCommit).await;
    revoke(&fx, &cx).await;
    let rejected = fx
        .api()
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert_eq!(rejected.status, 409);
    fx.elapse_lease();
    fx.reconcile().await;
    assert_auto(&fx, &p).await;
}

#[tokio::test]
async fn review_policy_crash_before_commit_revoked_falls_back_rejection_has_no_effect_and_old_attempt_fenced()
 {
    let fx = ReviewFx::new().await;
    let cx = agent(&fx).await;
    let (p, _) = drop_gate(&fx, &cx, CallMode::CrashBeforeCommit).await;
    let view = fx.view(&p).await;
    revoke(&fx, &cx).await;
    fx.elapse_lease();
    fx.reconcile().await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "pending");
    assert!(row["decided_by"].is_null() && row["op"].is_null());
    assert_eq!(row["policy_outcome"]["fallback"]["code"], "grant_revoked");
    let reply = fx
        .api()
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            row["version"].as_i64(),
        )
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    assert_eq!(reply.body["state"], "rejected");
    assert_eq!(
        fx.handler
            .apply(
                &cx,
                &ApplyCall {
                    view: &view,
                    edits: None,
                    attempt: Attempt(1)
                }
            )
            .await
            .unwrap_err(),
        ApplyError::Fenced
    );
    assert_eq!(fx.effects(p.id).await, 0);
}

#[tokio::test]
async fn review_policy_intents_refuse_decisions_and_skip_supersede_and_expiry_on_both_sides_of_commit()
 {
    let fx = ReviewFx::new().await;
    let cx = agent(&fx).await;
    for mode in [CallMode::CrashBeforeCommit, CallMode::CrashAfterCommit] {
        let (p, mut d) = drop_gate(&fx, &cx, mode).await;
        let api = fx.api();
        for action in ["withdraw", "reject", "approve"] {
            let reply = api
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
        d.idempotency_key.push_str("-new");
        d.confidence = Some(0.0);
        fx.service().submit(&cx, d).await.unwrap();
        sqlx::query("UPDATE shell.proposal SET expires_at=$2 WHERE id=$1")
            .bind(p.id.as_uuid())
            .bind(fx.ctx(1).now())
            .execute(fx.test.admin())
            .await
            .unwrap();
        fx.run_review_job("review.expire").await;
        let row = fx.stored(p.id).await;
        assert_eq!(row["state"], "pending");
        assert_eq!(row["decided_by"], "policy");
        assert_eq!(row["op"], "apply");
    }
}

#[tokio::test]
async fn review_policy_unknown_budget_exhaustion_falls_back_with_apply_unknown() {
    let fx = ReviewFx::new().await;
    let cx = agent(&fx).await;
    let target = fx.target(json!({"name":null})).await;
    let mut d = draft(Some(&target), "unknown-policy", "name", json!("B"));
    d.confidence = Some(0.9);
    fx.handler.calls((0..5).map(|_| CallMode::UnknownNoEffect));
    let GateOutcome::Pending(key) = fx.service().gate(&cx, d).await.unwrap() else {
        panic!("expected uncertain intent")
    };
    let p = fx.service().get(&cx, &key).await.unwrap();
    for _ in 0..5 {
        fx.elapse_lease();
        fx.reconcile().await;
    }
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "pending");
    assert!(row["op"].is_null() && row["decided_by"].is_null());
    assert_eq!(row["policy_outcome"]["fallback"]["code"], "apply_unknown");
    assert_eq!(row["attempt"], 5);
    assert_eq!(fx.effects(p.id).await, 0);
}

#[tokio::test]
async fn review_policy_expired_frozen_and_inactive_agents_fall_back_after_settle() {
    for condition in ["expired", "frozen", "inactive"] {
        let fx = ReviewFx::new().await;
        let cx = agent(&fx).await;
        let (p, _) = drop_gate(&fx, &cx, CallMode::CrashBeforeCommit).await;
        match condition {
            "expired" => fx.clock.advance(jiff::SignedDuration::from_secs(25 * 3600)),
            "inactive" => fx.deactivate(1).await,
            _ => {
                let admin = wrapt_core::principal::Principal::new(
                    support::user(8),
                    wrapt_core::principal::Role::Admin,
                    wrapt_core::principal::PrincipalKind::Session,
                )
                .with_auth_time(fx.ctx(1).now());
                let admin = support::ctx_of(admin, &fx.clock);
                fx.deps
                    .identity
                    .agent_grants()
                    .freeze(&admin, "fixture_freeze")
                    .await
                    .unwrap();
            }
        }
        fx.elapse_lease();
        fx.reconcile().await;
        let row = fx.stored(p.id).await;
        assert!(
            row["op"].is_null() && row["decided_by"].is_null(),
            "{condition}: {row}"
        );
        assert_eq!(row["state"], "pending");
        assert!(row["policy_outcome"]["fallback"].is_object());
        assert_eq!(fx.effects(p.id).await, 0);
    }
}
