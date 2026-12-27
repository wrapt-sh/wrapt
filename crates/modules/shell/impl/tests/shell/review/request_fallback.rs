//! Review requests use the stored subject while checking each recipient's live access.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::json;
use support::{review::*, user};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::principal::{DataClass, PrincipalKind};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_graph::Acl;
use wrapt_shell_api::{ApplyError, GateOutcome};

enum RequestPath {
    Submit,
    CertainFallback,
    RevokedFallback,
}

async fn exercise(path: RequestPath, classified: bool) {
    let fx = ReviewFx::new().await;
    let acl = if classified {
        for n in [1, 2] {
            sqlx::query("INSERT INTO identity.\"grant\" (id,principal_kind,principal_id,data_class,reason,granted_by,granted_at) VALUES ($1,'user',$2,'crm.pii','fixture',$2,$3)")
                .bind(Uuid::now_v7()).bind(user(n).as_uuid()).bind(fx.ctx(1).now())
                .execute(fx.test.admin()).await.unwrap();
        }
        Acl {
            data_class: Some(DataClass::CrmPii),
            ..Acl::org()
        }
    } else {
        let group = Uuid::now_v7();
        sqlx::query("INSERT INTO identity.\"group\" (id,slug,name,source) VALUES ($1,'fixture-reviewers','Fixture reviewers','local')")
            .bind(group).execute(fx.test.admin()).await.unwrap();
        for n in [1, 2] {
            sqlx::query("INSERT INTO identity.group_member (group_id,user_id) VALUES ($1,$2)")
                .bind(group)
                .bind(user(n).as_uuid())
                .execute(fx.test.admin())
                .await
                .unwrap();
        }
        Acl {
            visibility: Visibility::Restricted,
            principals: vec![group],
            data_class: None,
        }
    };
    let target = fx.target_acl(json!({"name":null}), acl).await;
    let mut d = draft(Some(&target), "restricted-request", "name", json!("B"));
    d.reviewers = vec![user(2), user(3)];
    let key = if matches!(path, RequestPath::Submit) {
        let principal = fx
            .deps
            .identity
            .principal_for(user(1), PrincipalKind::Session)
            .await
            .unwrap()
            .unwrap();
        let cx = Ctx::builder(
            wrapt_core::actor::Actor::User { user_id: user(1) },
            principal,
            fx.clock.clone(),
        )
        .build()
        .unwrap();
        fx.service().submit(&cx, d).await.unwrap().proposal.key
    } else {
        let agent = fx
            .agent_with_guards(json!({"crm:write":{"mode":"direct"}}))
            .await;
        let mut principal = fx
            .deps
            .identity
            .principal_for(user(1), PrincipalKind::Agent)
            .await
            .unwrap()
            .unwrap();
        // The fixture credential carries the same classes and groups as its accountable user.
        principal.scopes = Some(
            ["review:write", "crm:write", "dc:crm.pii"]
                .into_iter()
                .map(|s| s.parse().unwrap())
                .collect(),
        );
        principal.agent = agent.principal().agent.clone();
        let cx = Ctx::builder(agent.actor().clone(), principal, fx.clock.clone())
            .build()
            .unwrap();
        if matches!(path, RequestPath::CertainFallback) {
            *fx.handler.controls.apply_error.lock().unwrap() = Some(ApplyError::Refused {
                code: ErrorCode::Conflict,
                message: "fixture policy refusal".into(),
            });
        } else {
            fx.handler.calls([CallMode::UnknownNoEffect]);
        }
        let outcome = fx.service().gate(&cx, d).await.unwrap();
        match path {
            RequestPath::CertainFallback => {
                let GateOutcome::Proposed(key) = outcome else {
                    panic!("expected fallback: {outcome:?}")
                };
                key
            }
            RequestPath::RevokedFallback => {
                let GateOutcome::Pending(key) = outcome else {
                    panic!("expected intent: {outcome:?}")
                };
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
                fx.elapse_lease();
                fx.reconcile().await;
                key
            }
            RequestPath::Submit => unreachable!(),
        }
    };
    let p = fx.service().get(&fx.system_ctx(), &key).await.unwrap();
    assert_eq!(p.state.as_str(), "pending");
    assert!(p.op.is_none() && p.decided_by.is_none());
    assert_eq!(fx.effects(p.id).await, 0);
    if !matches!(path, RequestPath::Submit) {
        assert_eq!(
            p.policy_outcome.unwrap()["fallback"]["code"],
            if matches!(path, RequestPath::CertainFallback) {
                "conflict"
            } else {
                "grant_revoked"
            }
        );
    }
    // Inspect storage too: a hidden Inbox item must never be created for the unreadable reviewer.
    let denied: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE source_ref=$1 AND type_id='review.request' AND recipient_id=$2")
        .bind(key.to_string()).bind(user(3).as_uuid()).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(denied, 0, "unreadable reviewer must receive no request");
    let requests: Vec<(Uuid, Uuid, String)> = sqlx::query_as("SELECT recipient_id,subject_id,dedupe_key FROM shell.inbox_item WHERE source_ref=$1 AND type_id='review.request' AND state='open'")
        .bind(key.to_string()).fetch_all(fx.test.admin()).await.unwrap();
    assert_eq!(
        requests,
        vec![(user(2).as_uuid(), target.id, format!("review:{key}"))],
        "readable reviewer must receive exactly one open request"
    );
    fx.elapse_lease();
    fx.reconcile().await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE source_ref=$1 AND type_id='review.request' AND state='open'")
        .bind(key.to_string()).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(count, 1, "reconciliation must not duplicate the request");
}

#[tokio::test]
async fn review_request_submit_classified_target_checks_each_recipient() {
    exercise(RequestPath::Submit, true).await;
}

#[tokio::test]
async fn review_request_submit_group_target_checks_each_recipient() {
    exercise(RequestPath::Submit, false).await;
}

#[tokio::test]
async fn review_request_certain_policy_fallback_classified_target() {
    exercise(RequestPath::CertainFallback, true).await;
}

#[tokio::test]
async fn review_request_certain_policy_fallback_group_target() {
    exercise(RequestPath::CertainFallback, false).await;
}

#[tokio::test]
async fn review_request_revoked_policy_fallback_classified_target() {
    exercise(RequestPath::RevokedFallback, true).await;
}

#[tokio::test]
async fn review_request_revoked_policy_fallback_group_target() {
    exercise(RequestPath::RevokedFallback, false).await;
}
