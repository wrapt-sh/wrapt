//! D10/D6: any current target writer may revert, with field permissions checked each attempt.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::{Entity, ctx_of, principal, review::*, user, with_classes};
use wrapt_core::principal::{DataClass, PrincipalKind};
use wrapt_shell_api::{ApplyHandler, Attempt, Proposal, RevertCall};

async fn applied(fx: &ReviewFx, field: &str) -> (Entity, Proposal) {
    let target = fx
        .target(json!({"name":"A","email":"old@acme.example"}))
        .await;
    let cx = ctx_of(with_classes(principal(1), &[DataClass::CrmPii]), &fx.clock);
    let p = fx
        .service()
        .submit(
            &cx,
            draft(
                Some(&target),
                &target.id.to_string(),
                field,
                if field == "email" {
                    json!("new@acme.example")
                } else {
                    json!("B")
                },
            ),
        )
        .await
        .unwrap()
        .proposal;
    let r = fx
        .api()
        .decide_proposal("u1-pii", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    let p = fx.service().get(&cx, &p.key).await.unwrap();
    (target, p)
}
async fn values(fx: &ReviewFx, t: &Entity) -> (i64, Value) {
    sqlx::query_as("SELECT version,fields FROM fx_widgets.review_target WHERE id=$1")
        .bind(t.id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}
fn version(p: &Proposal) -> Option<i64> {
    Some(p.version.get())
}
async fn assert_reverted(fx: &ReviewFx, t: &Entity, p: &Proposal) {
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "reverted");
    assert!(row["op"].is_null());
    let (version, values) = values(fx, t).await;
    assert_eq!(version, 3);
    assert_eq!(values["name"], "A");
}

#[tokio::test]
async fn review_revert_requires_write_scope_target_write_and_human_with_preconditions() {
    let fx = ReviewFx::new().await;
    let (_, p) = applied(&fx, "name").await;
    let api = fx.api();
    for (token, expected, status) in [
        ("u1", None, 428),
        ("u1", Some(99), 412),
        ("u1-review-read", version(&p), 403),
        ("u1-review-no-write", version(&p), 403),
        ("agent-review", version(&p), 403),
    ] {
        let r = api
            .decide_proposal(token, &p.key.to_string(), "revert", json!({}), expected)
            .await;
        assert_eq!(r.status, status, "{token}: {:?}", r.body);
    }
    assert!(fx.stored(p.id).await["op"].is_null());
}

#[tokio::test]
async fn review_revert_nonreviewer_writer_succeeds_and_emits_one_activity() {
    let fx = ReviewFx::new().await;
    let (target, p) = applied(&fx, "name").await;
    assert!(!p.reviewers.contains(&user(2)));
    let r = fx
        .api()
        .decide_proposal(
            "u2",
            &p.key.to_string(),
            "revert",
            json!({"note":"Restore original"}),
            version(&p),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "reverted");
    assert_reverted(&fx, &target, &p).await;
    fx.drain().await;
    fx.replay("activity").await;
    let entries: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(a) FROM events.activity a WHERE kind='reverted' AND subject_id=$1",
    )
    .bind(target.id)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["actor"]["user_id"], json!(user(2)));
    let transitions = fx.api().proposal("u2", &p.key.to_string()).await;
    assert_eq!(
        transitions.body["transitions"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["note"],
        "Restore original"
    );
}

#[tokio::test]
async fn review_revert_inverse_email_requires_pii_and_records_refusal_without_changing_state() {
    let fx = ReviewFx::new().await;
    let (target, p) = applied(&fx, "email").await;
    let r = fx
        .api()
        .decide_proposal("u2", &p.key.to_string(), "revert", json!({}), version(&p))
        .await;
    assert_eq!(r.status, 403, "{:?}", r.body);
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "applied");
    assert!(row["op"].is_null());
    assert_eq!(row["error"]["op"], "revert");
    assert_eq!(row["error"]["code"], "forbidden");
    assert_eq!(values(&fx, &target).await.1["email"], "new@acme.example");
    let r = fx
        .api()
        .decide_proposal(
            "u1-pii",
            &p.key.to_string(),
            "revert",
            json!({}),
            row["version"].as_i64(),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(values(&fx, &target).await.1["email"], "old@acme.example");
}

#[tokio::test]
async fn review_revert_unknown_then_pii_revoked_reconciler_records_refused_and_preserves_effect() {
    let fx = ReviewFx::new().await;
    let (target, p) = applied(&fx, "email").await;
    let grant = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO identity.\"grant\" (id,principal_kind,principal_id,data_class,reason,granted_by,granted_at) VALUES ($1,'user',$2,'crm.pii','fixture',$2,$3)")
        .bind(grant).bind(user(2).as_uuid()).bind(fx.ctx(1).now()).execute(fx.test.admin()).await.unwrap();
    let mut pr = fx
        .deps
        .identity
        .principal_for(user(2), PrincipalKind::Pat)
        .await
        .unwrap()
        .unwrap();
    pr.kind = PrincipalKind::Pat;
    let api = fx.api_with_principal(pr);
    fx.handler.calls([CallMode::UnknownNoEffect]);
    let r = api
        .decide_proposal(
            "extra-review",
            &p.key.to_string(),
            "revert",
            json!({}),
            version(&p),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["op"], "revert");
    sqlx::query("UPDATE identity.\"grant\" SET revoked_at=$2,revoked_by=$3 WHERE id=$1")
        .bind(grant)
        .bind(fx.ctx(1).now())
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.elapse_lease();
    fx.reconcile().await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "applied");
    assert!(row["op"].is_null());
    assert_eq!(row["error"]["op"], "revert");
    assert_eq!(row["error"]["code"], "forbidden");
    assert_eq!(row["attempt"], 3);
    assert_eq!(values(&fx, &target).await.1["email"], "new@acme.example");
}

#[tokio::test]
async fn review_revert_conflict_returns_redacted_current_and_clears_op() {
    let fx = ReviewFx::new().await;
    let (target, p) = applied(&fx, "name").await;
    fx.edit_target(
        &target,
        json!({"name":"moved","email":"secret@acme.example"}),
    )
    .await;
    let r = fx
        .api()
        .decide_proposal("u2", &p.key.to_string(), "revert", json!({}), version(&p))
        .await;
    assert_eq!(r.status, 409, "{:?}", r.body);
    assert_eq!(r.code(), "revert_conflict");
    assert_eq!(r.body["current"]["fields"]["name"], "moved");
    assert!(!r.body.to_string().contains("secret@acme.example"));
    let row = fx.stored(p.id).await;
    assert!(row["op"].is_null());
    assert_eq!(row["state"], "applied");
    assert_eq!(row["error"]["code"], "revert_conflict");
}

#[tokio::test]
async fn review_revert_outbound_is_unsupported() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"text":"A"})).await;
    let mut d = draft(Some(&target), "outbound", "text", json!("B"));
    d.kind = POST.into();
    d.payload = json!({"text":"B"});
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let r = fx
        .api()
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    let r = fx
        .api()
        .decide_proposal(
            "u2",
            &p.key.to_string(),
            "revert",
            json!({}),
            r.body["version"].as_i64(),
        )
        .await;
    assert_eq!(r.status, 409, "{:?}", r.body);
    assert_eq!(r.code(), "conflict");
    assert!(fx.stored(p.id).await["op"].is_null());
}

#[tokio::test]
async fn review_revert_deadline_uses_applied_at_and_allows_exactly_thirty_days() {
    let fx = ReviewFx::new().await;
    let (_, p) = applied(&fx, "name").await;
    fx.clock
        .advance(jiff::SignedDuration::from_secs(30 * 86_400 + 1));
    let r = fx
        .api()
        .decide_proposal("u2", &p.key.to_string(), "revert", json!({}), version(&p))
        .await;
    assert_eq!(r.status, 409);
    assert_eq!(r.code(), "conflict");
    assert!(fx.stored(p.id).await["op"].is_null());
    let (target, p) = applied(&fx, "name").await;
    fx.clock
        .advance(jiff::SignedDuration::from_secs(30 * 86_400));
    let r = fx
        .api()
        .decide_proposal("u2", &p.key.to_string(), "revert", json!({}), version(&p))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_reverted(&fx, &target, &p).await;
}

#[tokio::test]
async fn review_revert_crash_after_commit_settles_even_after_requester_deactivation() {
    let fx = ReviewFx::new().await;
    let (target, p) = applied(&fx, "name").await;
    fx.handler.calls([CallMode::CrashAfterCommit]);
    fx.drop_decision(&fx.api(), &p, "revert", "u2", p.version.get())
        .await;
    assert_eq!(fx.stored(p.id).await["op"], "revert");
    fx.deactivate(2).await;
    fx.elapse_lease();
    fx.reconcile().await;
    assert_reverted(&fx, &target, &p).await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["attempt"], 2);
    let mut view = fx.view(&p).await;
    view.applied = Some(serde_json::from_value(row["applied"].clone()).unwrap());
    fx.handler
        .revert(
            &fx.ctx(2),
            &RevertCall {
                view: &view,
                applied: view.applied.as_ref().unwrap(),
                attempt: Attempt(2),
            },
        )
        .await
        .unwrap();
    assert_reverted(&fx, &target, &p).await;
}

#[tokio::test]
async fn review_revert_crash_before_commit_retries_or_records_inactive_requester() {
    for inactive in [false, true] {
        let fx = ReviewFx::new().await;
        let (target, p) = applied(&fx, "name").await;
        fx.handler.calls([CallMode::CrashBeforeCommit]);
        fx.drop_decision(&fx.api(), &p, "revert", "u2", p.version.get())
            .await;
        if inactive {
            fx.deactivate(2).await;
        }
        fx.elapse_lease();
        fx.reconcile().await;
        if inactive {
            let row = fx.stored(p.id).await;
            assert_eq!(row["state"], "applied");
            assert!(row["op"].is_null());
            assert_eq!(row["error"]["op"], "revert");
            assert_eq!(row["error"]["code"], "requester_inactive");
            assert_eq!(values(&fx, &target).await.1["name"], "B");
        } else {
            assert_reverted(&fx, &target, &p).await;
        }
    }
}

#[tokio::test]
async fn review_revert_unknown_exhaustion_and_stored_scopes_do_not_widen() {
    let fx = ReviewFx::new().await;
    let (target, p) = applied(&fx, "name").await;
    fx.handler.calls((0..5).map(|_| CallMode::UnknownNoEffect));
    let r = fx
        .api()
        .decide_proposal(
            "u1-review-scoped",
            &p.key.to_string(),
            "revert",
            json!({}),
            version(&p),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["op"], "revert");
    let again = fx
        .api()
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "revert",
            json!({}),
            r.body["version"].as_i64(),
        )
        .await;
    assert_eq!(again.status, 409);
    for _ in 0..5 {
        fx.elapse_lease();
        fx.reconcile().await;
    }
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "applied");
    assert!(row["op"].is_null());
    assert_eq!(row["error"]["code"], "revert_unknown");
    assert_eq!(values(&fx, &target).await.1["name"], "B");
    let scopes = fx.handler.controls.seen_scopes.lock().unwrap();
    assert!(scopes.iter().skip(1).all(|s| s.as_ref().is_some_and(|s| s
        == &["review:write".to_owned(), "crm:write".to_owned()]
        || s == &["crm:write".to_owned(), "review:write".to_owned()])));
}

#[tokio::test]
async fn review_revert_entity_create_binds_created_acl_activity_and_authorization() {
    let fx = ReviewFx::new().await;
    let mut d = draft(None, "create-revert", "name", json!("B"));
    d.kind = CREATE.into();
    d.payload = json!({"fields":{"name":"B"}});
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let r = fx
        .api()
        .decide_proposal(
            "u1-review-no-write",
            &p.key.to_string(),
            "approve",
            json!({}),
            Some(1),
        )
        .await;
    assert_eq!(r.status, 403);
    let r = fx
        .api()
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["target_ref"], r.body["applied"]["created_ref"]);
    let row = fx.stored(p.id).await;
    let created = Entity {
        id: serde_json::from_value(row["target_id"].clone()).unwrap(),
        reference: serde_json::from_value(row["target_ref"].clone()).unwrap(),
    };
    fx.drain().await;
    let subject: uuid::Uuid =
        sqlx::query_scalar("SELECT subject_id FROM events.activity WHERE kind='applied'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(subject, created.id);
    fx.restrict_target(&created, &[2]).await;
    assert_eq!(
        fx.api().proposal("u1", &p.key.to_string()).await.status,
        404
    );
    let denied = fx
        .api()
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "revert",
            json!({}),
            r.body["version"].as_i64(),
        )
        .await;
    assert_eq!(denied.status, 404);
    let r = fx
        .api()
        .decide_proposal(
            "u2",
            &p.key.to_string(),
            "revert",
            json!({}),
            r.body["version"].as_i64(),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "reverted");
}

#[tokio::test]
async fn review_revert_restores_authoritative_inverse_after_rebase_and_auto_apply() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "rebased-revert", "name", json!("C")),
        )
        .await
        .unwrap()
        .proposal;
    fx.edit_target(&target, json!({"name":"B"})).await;
    let r = fx
        .api()
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "approve",
            json!({"target_version":2}),
            Some(1),
        )
        .await;
    assert_eq!(r.status, 200);
    let r = fx
        .api()
        .decide_proposal(
            "u2",
            &p.key.to_string(),
            "revert",
            json!({}),
            r.body["version"].as_i64(),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(values(&fx, &target).await.1["name"], "B");
    let agent = fx.agent_with_guards(json!({"*":{"mode":"direct"}})).await;
    let p = fx
        .service()
        .submit(
            &agent,
            draft(Some(&target), "auto-revert", "name", json!("D")),
        )
        .await
        .unwrap()
        .proposal;
    assert_eq!(p.state.as_str(), "auto_applied");
    let r = fx
        .api()
        .decide_proposal("u2", &p.key.to_string(), "revert", json!({}), version(&p))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(values(&fx, &target).await.1["name"], "B");
}

/// Nobody knows whether it was undone: nobody tries a second time, and whoever asked for it is told.
#[tokio::test]
async fn review_revert_with_an_unknown_outcome_is_an_end() {
    let fx = ReviewFx::new().await;
    let (_, p) = applied(&fx, "name").await;
    let (api, key) = (fx.api(), p.key.to_string());
    fx.handler.calls([CallMode::UnknownNoEffect]);
    let r = api
        .decide_proposal("u1", &key, "revert", json!({}), version(&p))
        .await;
    assert_eq!(r.body["op"], "revert", "{:?}", r.body);
    let uncertain = &fx.handler.controls.settle_uncertain;
    uncertain.store(true, std::sync::atomic::Ordering::SeqCst);
    fx.elapse_lease();
    fx.reconcile().await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "applied", "{row}");
    assert!(row["op"].is_null());
    assert_eq!(row["error"]["code"], "outcome_unknown");
    assert_eq!(row["error"]["op"], "revert");
    let r = api
        .decide_proposal("u1", &key, "revert", json!({}), row["version"].as_i64())
        .await;
    assert_eq!(r.status, 409, "{:?}", r.body);
    assert_eq!(r.body["reason"], "revert_refused");
    fx.elapse_lease();
    fx.reconcile().await;
    assert_eq!(fx.stored(p.id).await["attempt"], row["attempt"]);
    let told: Vec<String> = sqlx::query_scalar(
        "SELECT title FROM shell.inbox_item WHERE source_ref=$1 AND type_id='review.apply_failed'",
    )
    .bind(&key)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        told,
        [format!("Check whether {key} was undone: nobody knows")]
    );
}
