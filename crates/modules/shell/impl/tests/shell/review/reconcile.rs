//! Recovery uses ledger settlement, never an elapsed-time assumption about commits.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use support::{review::*, user};
use wrapt_shell_api::{ApplyCall, ApplyError, ApplyHandler, Attempt, Proposal};

async fn pending(fx: &ReviewFx) -> Proposal {
    pending_as(fx, "recover").await
}
async fn pending_as(fx: &ReviewFx, key: &str) -> Proposal {
    let t = fx.target(json!({"name":"A"})).await;
    fx.service()
        .submit(&fx.ctx(1), draft(Some(&t), key, "name", json!("B")))
        .await
        .unwrap()
        .proposal
}
async fn assert_applied(fx: &ReviewFx, p: &Proposal) {
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "applied");
    assert!(row["op"].is_null());
    assert_eq!(fx.effects(p.id).await, 1);
    let failed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM shell.proposal_transition WHERE proposal_id=$1 AND to_state='failed'",
    )
    .bind(p.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(failed, 0);
}

#[tokio::test]
async fn review_crash_before_commit_settles_and_applies_once() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    fx.handler.calls([CallMode::CrashBeforeCommit]);
    fx.drop_decision(&api, &p, "approve", "u1", 1).await;
    assert_eq!(fx.effects(p.id).await, 0);
    fx.elapse_lease();
    fx.reconcile().await;
    assert_applied(&fx, &p).await;
    assert_eq!(fx.stored(p.id).await["attempt"], 2);
    fx.elapse_lease();
    fx.reconcile().await;
    assert_applied(&fx, &p).await;
}
#[tokio::test]
async fn review_crash_after_commit_settles_even_if_approver_inactive() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    fx.handler.calls([CallMode::CrashAfterCommit]);
    fx.drop_decision(&api, &p, "approve", "u1", 1).await;
    fx.deactivate(1).await;
    fx.elapse_lease();
    fx.reconcile().await;
    assert_applied(&fx, &p).await;
    assert_eq!(fx.stored(p.id).await["attempt"], 1);
}
#[tokio::test]
async fn review_commit_then_unknown_is_approved_until_settled_never_failed() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    fx.handler.calls([CallMode::UnknownAfterCommit]);
    let r = api
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["state"], "approved");
    assert_eq!(r.body["op"], "apply");
    fx.elapse_lease();
    fx.reconcile().await;
    assert_applied(&fx, &p).await;
}
#[tokio::test]
async fn review_stalled_commit_holds_ledger_settle_waits_then_records_one_effect() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    let gate = Arc::new(Barrier::default());
    fx.handler.calls([CallMode::AtCommit(gate.clone())]);
    let key = p.key.to_string();
    let call = api.decide_proposal("u1", &key, "approve", json!({}), Some(1));
    tokio::pin!(call);
    tokio::select! {r=&mut call=>panic!("early reply {:?}",r.body),()=gate.wait()=>{}}
    fx.elapse_lease();
    let reconcile = fx.reconcile();
    tokio::pin!(reconcile);
    tokio::select! {()=&mut reconcile=>panic!("settle must wait"),()=fx.handler.controls.settled.notified()=>{}}
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut reconcile)
            .await
            .is_err()
    );
    assert_eq!(fx.effects(p.id).await, 0);
    gate.release.notify_one();
    let (r, ()) = tokio::join!(&mut call, &mut reconcile);
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_applied(&fx, &p).await;
}
#[tokio::test]
async fn review_delayed_begin_is_fenced_before_next_write_then_old_replay_returns_result() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    let old = Arc::new(Barrier::default());
    let next = Arc::new(Barrier::default());
    fx.handler.calls([
        CallMode::BeforeBegin(old.clone()),
        CallMode::BeforeBegin(next.clone()),
    ]);
    let key = p.key.to_string();
    let call = api.decide_proposal("u1", &key, "approve", json!({}), Some(1));
    tokio::pin!(call);
    tokio::select! {r=&mut call=>panic!("early {:?}",r.body),()=old.wait()=>{}}
    fx.elapse_lease();
    let reconcile = fx.reconcile();
    tokio::pin!(reconcile);
    tokio::select! {()=&mut reconcile=>panic!("next attempt must pause"),()=next.wait()=>{}}
    let view = fx.view(&p).await;
    old.release.notify_one();
    let r = (&mut call).await;
    assert_eq!(r.body["state"], "approved");
    assert_eq!(fx.effects(p.id).await, 0);
    assert!(matches!(
        fx.handler
            .apply(
                &fx.ctx(1),
                &ApplyCall {
                    view: &view,
                    edits: None,
                    attempt: Attempt(1)
                }
            )
            .await,
        Err(ApplyError::Fenced)
    ));
    next.release.notify_one();
    (&mut reconcile).await;
    assert_applied(&fx, &p).await;
    let result = fx
        .handler
        .apply(
            &fx.ctx(1),
            &ApplyCall {
                view: &view,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(json!(result), fx.stored(p.id).await["applied"]);
    assert_eq!(fx.effects(p.id).await, 1);
}
#[tokio::test]
async fn review_old_attempt_waiting_behind_next_commit_returns_recorded_result() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    let old = Arc::new(Barrier::default());
    let next = Arc::new(Barrier::default());
    fx.handler.calls([
        CallMode::BeforeBegin(old.clone()),
        CallMode::AtCommit(next.clone()),
    ]);
    let key = p.key.to_string();
    let call = api.decide_proposal("u1", &key, "approve", json!({}), Some(1));
    tokio::pin!(call);
    tokio::select! {r=&mut call=>panic!("early {:?}",r.body),()=old.wait()=>{}}
    fx.elapse_lease();
    let reconcile = fx.reconcile();
    tokio::pin!(reconcile);
    tokio::select! {()=&mut reconcile=>panic!("commit must pause"),()=next.wait()=>{}}
    old.release.notify_one();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut call)
            .await
            .is_err()
    );
    next.release.notify_one();
    let (r, ()) = tokio::join!(&mut call, &mut reconcile);
    assert_eq!(r.body["state"], "applied");
    assert_applied(&fx, &p).await;
}
#[tokio::test]
async fn review_five_unknown_attempts_fail_only_after_settlement_fences_all() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    fx.handler
        .calls(std::iter::repeat_n(CallMode::UnknownNoEffect, 5));
    assert_eq!(
        api.decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
            .await
            .body["state"],
        "approved"
    );
    for _ in 0..5 {
        fx.elapse_lease();
        fx.reconcile().await;
    }
    let r = fx.stored(p.id).await;
    assert_eq!(r["state"], "failed");
    assert_eq!(r["error"]["code"], "apply_unknown");
    assert!(r["op"].is_null());
    assert_eq!(r["op_attempts"], 5);
    assert_eq!(fx.effects(p.id).await, 0);
    let pview = fx.view(&p).await;
    assert!(matches!(
        fx.handler
            .apply(
                &fx.ctx(1),
                &ApplyCall {
                    view: &pview,
                    edits: None,
                    attempt: Attempt(5)
                }
            )
            .await,
        Err(ApplyError::Fenced)
    ));
}
#[tokio::test]
async fn review_crash_before_commit_inactive_approver_fails_and_late_attempt_is_fenced() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    fx.handler.calls([CallMode::CrashBeforeCommit]);
    fx.drop_decision(&api, &p, "approve", "u1", 1).await;
    fx.deactivate(1).await;
    fx.elapse_lease();
    fx.reconcile().await;
    let r = fx.stored(p.id).await;
    assert_eq!(r["state"], "failed");
    assert_eq!(r["error"]["code"], "approver_inactive");
    assert!(r["op"].is_null());
    assert_eq!(fx.effects(p.id).await, 0);
    let view = fx.view(&p).await;
    assert!(matches!(
        fx.handler
            .apply(
                &fx.ctx(1),
                &ApplyCall {
                    view: &view,
                    edits: None,
                    attempt: Attempt(1)
                }
            )
            .await,
        Err(ApplyError::Fenced)
    ));
}
#[tokio::test]
async fn review_fresh_lease_settle_error_and_missing_handler_leave_intent() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    fx.handler.calls([CallMode::UnknownNoEffect]);
    api.decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    fx.reconcile().await;
    assert_eq!(fx.stored(p.id).await["attempt"], 1);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(1),
            fx.handler.controls.settled.notified()
        )
        .await
        .is_err()
    );
    fx.elapse_lease();
    *fx.handler.controls.settle_error.lock().unwrap() = Some("ledger unavailable".into());
    fx.reconcile().await;
    assert_eq!(fx.stored(p.id).await["attempt"], 1);
    sqlx::query("UPDATE shell.proposal SET kind='crm.removed' WHERE id=$1")
        .bind(p.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.reconcile().await;
    assert_eq!(fx.stored(p.id).await["op"], "apply");
}
#[tokio::test]
async fn review_a_module_that_cannot_settle_is_asked_once_in_a_run() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let (a, b) = (pending(&fx).await, pending_as(&fx, "another").await);
    fx.handler
        .calls([CallMode::UnknownNoEffect, CallMode::UnknownNoEffect]);
    for p in [&a, &b] {
        api.decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
            .await;
    }
    fx.elapse_lease();
    // The next question would get an answer.
    *fx.handler.controls.settle_error.lock().unwrap() = Some("away".into());
    fx.reconcile().await;
    for p in [&a, &b] {
        assert_eq!(fx.stored(p.id).await["attempt"], 1);
    }
    fx.reconcile().await;
    for p in [&a, &b] {
        assert_applied(&fx, p).await;
    }
}
#[tokio::test]
async fn review_reconciler_preserves_token_scopes_instead_of_session_rights() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    fx.handler.calls([CallMode::CrashBeforeCommit]);
    fx.drop_decision(&api, &p, "approve", "u1-review-scoped", 1)
        .await;
    fx.elapse_lease();
    fx.reconcile().await;
    assert_applied(&fx, &p).await;
    let seen = fx.handler.controls.seen_scopes.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(
        seen[1],
        Some(vec!["crm:write".into(), "review:write".into()])
    );
    assert_eq!(
        fx.stored(p.id).await["op_actor"]["scopes"],
        json!(["crm:write", "review:write"])
    );
}
#[tokio::test]
async fn review_deleted_target_before_attempt_fails_without_inbox_delivery() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "delete", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let gate = Arc::new(Barrier::default());
    fx.handler.calls([CallMode::BeforeBegin(gate.clone())]);
    let key = p.key.to_string();
    let call = api.decide_proposal("u1", &key, "approve", json!({}), Some(1));
    tokio::pin!(call);
    tokio::select! {r=&mut call=>panic!("early {:?}",r.body),()=gate.wait()=>{}}
    fx.remove_target(&t).await;
    gate.release.notify_one();
    let _ = call.await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "failed");
    assert_eq!(row["error"]["code"], "not_found");
    assert_eq!(fx.effects(p.id).await, 0);
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM shell.inbox_item WHERE type_id='review.apply_failed'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 0);
}
#[tokio::test]
async fn review_deleted_target_after_commit_is_recorded_with_last_acl_and_decider() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    fx.restrict_target(&t, &[1]).await;
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), "delete-after", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    fx.handler.calls([CallMode::CrashAfterCommit]);
    fx.drop_decision(&api, &p, "approve", "u1", 1).await;
    fx.remove_target(&t).await;
    fx.elapse_lease();
    fx.reconcile().await;
    assert_applied(&fx, &p).await;
    let event: Value = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM events.outbox e WHERE type='review.proposal.applied'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(event["acl"]["principals"], json!([user(1)]));
    assert_eq!(event["actor"]["user_id"], json!(user(1)));
}
#[tokio::test]
async fn review_loss_of_access_after_commit_cannot_block_recording() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), "revoke-after", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    fx.handler.calls([CallMode::CrashAfterCommit]);
    fx.drop_decision(&api, &p, "approve", "u1", 1).await;
    fx.restrict_target(&t, &[2]).await;
    fx.elapse_lease();
    fx.reconcile().await;
    assert_applied(&fx, &p).await;
    assert_eq!(api.proposal("u1", &p.key.to_string()).await.status, 404);
}

#[test]
fn review_reconcile_registration_matches_plan() {
    let (spec, _) = wrapt_shell::reconcile_job(wrapt_shell::LateDeps::new());
    assert_eq!(spec.kind, "review.reconcile");
    assert_eq!(spec.queue, "maintenance");
    let schedule = wrapt_shell::reconcile_schedule();
    assert_eq!(schedule.cron, "* * * * *");
    assert!(matches!(schedule.overlap, wrapt_jobs::Overlap::Skip));
}
