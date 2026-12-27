//! Durable retries retain the retrier's actor and recover without another request.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::{Value, json};
use support::{review::*, user};
use wrapt_core::ErrorCode;
use wrapt_shell_api::{ApplyError, Proposal};

async fn failed(fx: &ReviewFx) -> Proposal {
    let t = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&t), "retry", "name", json!("C"));
    d.reviewers = vec![user(1), user(2)];
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    *fx.handler.controls.apply_error.lock().unwrap() = Some(ApplyError::Refused {
        code: ErrorCode::Forbidden,
        message: "try later".into(),
    });
    let r = fx
        .api()
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.body["state"], "failed");
    fx.service().get(&fx.ctx(1), &p.key).await.unwrap()
}
#[tokio::test]
async fn review_retry_preconditions_and_decider_permissions() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = failed(&fx).await;
    for (token, v, status) in [
        ("u1-review-read", Some(p.version.get()), 403),
        ("u3", Some(p.version.get()), 403),
        ("agent-review", Some(p.version.get()), 403),
        ("u1", None, 428),
        ("u1", Some(1), 412),
    ] {
        let r = api
            .decide_proposal(token, &p.key.to_string(), "retry", json!({}), v)
            .await;
        assert_eq!(r.status, status, "{token}: {:?}", r.body);
    }
    let r = api
        .decide_proposal(
            "u2",
            &p.key.to_string(),
            "retry",
            json!({}),
            Some(p.version.get()),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    assert_eq!(fx.effects(p.id).await, 1);
}
#[tokio::test]
async fn review_retry_crash_before_and_after_commit_recovers_with_retrier_activity() {
    for mode in [CallMode::CrashBeforeCommit, CallMode::CrashAfterCommit] {
        let fx = ReviewFx::new().await;
        let api = fx.api();
        let p = failed(&fx).await;
        fx.handler.calls([mode]);
        fx.drop_decision(&api, &p, "retry", "u2", p.version.get())
            .await;
        assert_eq!(fx.stored(p.id).await["op"], "retry");
        fx.elapse_lease();
        fx.reconcile().await;
        let row = fx.stored(p.id).await;
        assert_eq!(row["state"], "applied");
        assert!(row["op"].is_null());
        assert_eq!(fx.effects(p.id).await, 1);
        fx.drain().await;
        fx.replay("activity").await;
        let entries: Vec<Value> =
            sqlx::query_scalar("SELECT to_jsonb(a) FROM events.activity a WHERE kind='applied'")
                .fetch_all(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["actor"]["user_id"], json!(user(2)));
    }
}
#[tokio::test]
async fn review_retry_in_flight_conflicts_and_certain_failure_stays_failed() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = failed(&fx).await;
    fx.handler.calls([CallMode::UnknownNoEffect]);
    let r = api
        .decide_proposal(
            "u2",
            &p.key.to_string(),
            "retry",
            json!({}),
            Some(p.version.get()),
        )
        .await;
    assert_eq!(r.body["state"], "failed");
    assert_eq!(r.body["op"], "retry");
    assert_eq!(
        api.decide_proposal(
            "u1",
            &p.key.to_string(),
            "retry",
            json!({}),
            Some(r.body["version"].as_i64().unwrap())
        )
        .await
        .status,
        409
    );
    *fx.handler.controls.apply_error.lock().unwrap() = Some(ApplyError::Refused {
        code: ErrorCode::ValidationFailed,
        message: "still refused".into(),
    });
    fx.elapse_lease();
    fx.reconcile().await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "failed");
    assert_eq!(row["error"]["code"], "validation_failed");
    assert!(row["op"].is_null());
    assert_eq!(fx.effects(p.id).await, 0);
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM shell.proposal_transition WHERE proposal_id=$1 AND to_state='failed'",
    )
    .bind(p.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 1);
}
#[tokio::test]
async fn review_retry_stale_changes_nothing_and_rebase_applies_authoritative_inverse() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), "retry-stale", "name", json!("C")),
        )
        .await
        .unwrap()
        .proposal;
    *fx.handler.controls.apply_error.lock().unwrap() = Some(ApplyError::Stale {
        current: json!({"version":2}),
    });
    let r = api
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.body["error"]["code"], "proposal_stale");
    fx.edit_target(&t, json!({"name":"B"})).await;
    let before = fx.stored(p.id).await;
    let r = api
        .decide_proposal("u1", &p.key.to_string(), "retry", json!({}), Some(3))
        .await;
    assert_eq!(r.status, 409);
    assert_eq!(r.code(), "proposal_stale");
    assert_eq!(r.headers["etag"], "\"3\"");
    assert_eq!(before, fx.stored(p.id).await);
    let r = api
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "retry",
            json!({"target_version":2}),
            Some(3),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    assert_eq!(r.body["decision"]["rebased_from"], 1);
    assert_eq!(r.body["diff"]["rows"][0]["before"], "B");
    assert_eq!(
        fx.stored(p.id).await["applied"]["inverse"],
        json!({"name":"B"})
    );
}
#[tokio::test]
async fn review_retry_unknown_budget_and_inactive_actor_clear_op_without_new_transition() {
    for inactive in [false, true] {
        let fx = ReviewFx::new().await;
        let api = fx.api();
        let p = failed(&fx).await;
        fx.handler
            .calls(std::iter::repeat_n(CallMode::UnknownNoEffect, 5));
        api.decide_proposal(
            "u2",
            &p.key.to_string(),
            "retry",
            json!({}),
            Some(p.version.get()),
        )
        .await;
        if inactive {
            fx.deactivate(2).await;
        }
        for _ in 0..5 {
            fx.elapse_lease();
            fx.reconcile().await;
        }
        let row = fx.stored(p.id).await;
        assert_eq!(row["state"], "failed");
        assert!(row["op"].is_null());
        assert_eq!(
            row["error"]["code"],
            if inactive {
                "approver_inactive"
            } else {
                "apply_unknown"
            }
        );
        assert_eq!(fx.effects(p.id).await, 0);
    }
}
