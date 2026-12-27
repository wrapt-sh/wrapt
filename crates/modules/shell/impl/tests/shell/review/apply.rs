//! Human approval, effective changes, stale/rebase and decision attribution (D3/D9).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::{Value, json};
use support::{review::*, user};
use wrapt_core::ErrorCode;
use wrapt_shell_api::{ApplyError, Proposal};

async fn pending(fx: &ReviewFx) -> Proposal {
    let t = fx.target(json!({"name":"A"})).await;
    fx.service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), &t.id.to_string(), "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal
}

#[tokio::test]
async fn review_approve_preconditions_scopes_agents_reviewers_and_admin() {
    let fx = ReviewFx::new().await;
    let p = pending(&fx).await;
    let api = fx.api();
    let key = p.key.to_string();
    for (token, version, status) in [
        ("u1", None, 428),
        ("u1", Some(99), 412),
        ("u1-review-read", Some(1), 403),
        ("agent-review", Some(1), 403),
        ("u2", Some(1), 403),
        ("u1-review-no-write", Some(1), 403),
    ] {
        let r = api
            .decide_proposal(token, &key, "approve", json!({}), version)
            .await;
        assert_eq!(r.status, status, "{token}: {:?}", r.body);
    }
    let r = api
        .decide_proposal("u8-admin", &key, "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    assert_eq!(fx.effects(p.id).await, 1);
}

#[tokio::test]
async fn review_approve_concurrent_reviewers_one_winner() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&t), "race", "name", json!("B"));
    d.reviewers = vec![user(1), user(2)];
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let api = fx.api();
    let key = p.key.to_string();
    let (a, b) = tokio::join!(
        api.decide_proposal("u1", &key, "approve", json!({}), Some(1)),
        api.decide_proposal("u2", &key, "approve", json!({}), Some(1))
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    assert_eq!(fx.effects(p.id).await, 1);
}

#[tokio::test]
async fn review_approve_edits_are_limited_to_class_and_proposed_fields() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    for edits in [json!({"other":"C"}), json!(["C"]), json!("C")] {
        assert_eq!(
            api.decide_proposal(
                "u1",
                &p.key.to_string(),
                "approve",
                json!({"edits":edits}),
                Some(1)
            )
            .await
            .status,
            422
        );
    }
    for kind in [CREATE, POST] {
        let t = fx.target(json!({"name":"A"})).await;
        let mut d = draft(
            if kind == CREATE { None } else { Some(&t) },
            kind,
            "name",
            json!("B"),
        );
        d.kind = kind.into();
        d.payload = if kind == CREATE {
            json!({"fields":{"name":"B"}})
        } else {
            json!({"text":"B"})
        };
        let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
        assert_eq!(
            api.decide_proposal(
                "u1",
                &p.key.to_string(),
                "approve",
                json!({"edits":{"name":"C"}}),
                Some(1)
            )
            .await
            .status,
            422
        );
    }
}

#[tokio::test]
async fn review_approve_test_and_policy_intents_conflict() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    for policy in [false, true] {
        let p = pending(&fx).await;
        sqlx::query("UPDATE shell.proposal SET test=$2, decided_by=CASE WHEN $2 THEN NULL ELSE 'policy' END, op=CASE WHEN $2 THEN NULL ELSE 'apply' END WHERE id=$1").bind(p.id.as_uuid()).bind(!policy).execute(fx.test.admin()).await.unwrap();
        assert_eq!(
            api.decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
                .await
                .status,
            409
        );
        assert_eq!(fx.effects(p.id).await, 0);
    }
}

#[tokio::test]
async fn review_approve_effective_patch_and_long_text_diff() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    for text in [false, true] {
        let t = fx.target(json!({"name":"A"})).await;
        let mut d = draft(
            Some(&t),
            if text { "text" } else { "patch" },
            "name",
            json!("B"),
        );
        if text {
            d.kind = TEXT.into();
            d.payload = json!({"field":"name","before_md":"claimed","after_md":"B"});
        }
        let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
        let r = api
            .decide_proposal(
                "u1",
                &p.key.to_string(),
                "approve",
                json!({"edits":{"name":"C"},"note":"Use C"}),
                Some(1),
            )
            .await;
        assert_eq!(r.status, 200, "{:?}", r.body);
        assert_eq!(r.body["state"], "applied");
        let fields: Value =
            sqlx::query_scalar("SELECT fields FROM fx_widgets.review_target WHERE id=$1")
                .bind(t.id)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(fields["name"], "C");
        let r = api.proposal("u1", &p.key.to_string()).await;
        assert_eq!(r.body["decision"]["edited"], true);
        if text {
            assert_eq!(r.body["diff"]["before_md"], "A");
            assert_eq!(r.body["diff"]["after_md"], "C");
            assert_eq!(r.body["diff"]["proposed_md"], "B");
        } else {
            let row = &r.body["diff"]["rows"][0];
            assert_eq!(row["before"], "A");
            assert_eq!(row["after"], "C");
            assert_eq!(row["proposed"], "B");
            assert_eq!(row["edited"], true);
        }
        let transitions = r.body["transitions"].as_array().unwrap();
        assert_eq!(transitions.len(), 2);
        for (i, tr) in transitions.iter().enumerate() {
            assert_eq!(tr["seq"], i + 1);
            assert_eq!(tr["actor"]["user_id"], json!(user(1)));
        }
        assert_eq!(r.body["transitions"][0]["to"], "approved");
        assert_eq!(r.body["transitions"][1]["to"], "applied");
        for hidden in ["payload", "submitted", "edits", "validated", "inverse"] {
            assert!(r.body.get(hidden).is_none());
        }
    }
}

#[tokio::test]
async fn review_stale_repeated_rebase_uses_authoritative_before_and_inverse() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx
        .target(json!({"name":"A","email":"private@acme.example"}))
        .await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "stale", "name", json!("C")))
        .await
        .unwrap()
        .proposal;
    fx.edit_target(&t, json!({"name":"B"})).await;
    let r = api
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 409);
    assert_eq!(r.code(), "proposal_stale");
    assert_eq!(r.headers["etag"], "\"2\"");
    assert_eq!(r.body["current"]["version"], 2);
    assert_eq!(r.body["current"]["fields"], json!({"name":"B"}));
    let stored = fx.stored(p.id).await;
    assert_eq!(stored["state"], "pending");
    assert!(!stored["stale_at"].is_null());
    assert_eq!(fx.effects(p.id).await, 0);
    fx.edit_target(&t, json!({"name":"B2"})).await;
    let r = api
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "approve",
            json!({"target_version":2}),
            Some(2),
        )
        .await;
    assert_eq!(r.status, 409);
    assert_eq!(r.headers["etag"], "\"3\"");
    assert_eq!(r.body["current"]["version"], 3);
    let r = api
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "approve",
            json!({"target_version":3}),
            Some(3),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    assert_eq!(r.body["base_version"], 3);
    assert_eq!(r.body["decision"]["rebased_from"], 1);
    assert!(r.body["stale_at"].is_null());
    assert_eq!(r.body["diff"]["rows"][0]["before"], "B2");
    assert_eq!(
        fx.stored(p.id).await["applied"]["inverse"],
        json!({"name":"B2"})
    );
}

#[tokio::test]
async fn review_apply_certain_stale_and_refused_fail_and_notify_approver() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    for (error, code) in [
        (
            ApplyError::Stale {
                current: json!({"version":2}),
            },
            "proposal_stale",
        ),
        (
            ApplyError::Refused {
                code: ErrorCode::Forbidden,
                message: "field unavailable".into(),
            },
            "forbidden",
        ),
    ] {
        let p = pending(&fx).await;
        *fx.handler.controls.apply_error.lock().unwrap() = Some(error);
        let r = api
            .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
            .await;
        assert_eq!(r.status, 200, "{:?}", r.body);
        assert_eq!(r.body["state"], "failed");
        assert_eq!(r.body["error"]["code"], code);
        assert!(r.body["op"].is_null());
        assert_eq!(fx.effects(p.id).await, 0);
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE type_id='review.apply_failed' AND recipient_id=$1 AND source_ref=$2").bind(user(1).as_uuid()).bind(p.key.to_string()).fetch_one(fx.test.admin()).await.unwrap();
        assert_eq!(n, 1);
    }
}

#[tokio::test]
async fn review_approval_activity_is_once_with_decider_and_related_pc_and_source() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let source = fx.target(json!({"name":"review-source"})).await;
    let t = fx.target(json!({"name":"A"})).await;
    let cx = fx.system_ctx();
    let mut d = draft(Some(&t), "activity", "name", json!("B"));
    d.source_ref = Some(source.reference.to_string());
    d.reviewers = vec![user(2)];
    let p = fx.service().submit(&cx, d).await.unwrap().proposal;
    let r = api
        .decide_proposal("u2", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    fx.drain().await;
    fx.replay("activity").await;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(a) FROM events.activity a WHERE kind IN ('approved','applied') ORDER BY kind").fetch_all(fx.test.admin()).await.unwrap();
    assert_eq!(rows.len(), 2);
    for r in rows {
        assert_eq!(r["actor"]["user_id"], json!(user(2)));
        assert_eq!(r["subject_id"], json!(t.id));
        let related = r["related_ids"].as_array().unwrap();
        assert!(related.contains(&json!(p.id)));
        assert!(related.contains(&json!(source.id)));
    }
}

#[tokio::test]
async fn review_failure_on_classified_target_notifies_the_authorized_approver() {
    use wrapt_core::principal::DataClass;
    let fx = ReviewFx::new().await;
    fx.grant(2, DataClass::Revenue).await;
    let cx = support::ctx_of(
        support::with_classes(support::principal(2), &[DataClass::Revenue]),
        &fx.clock,
    );
    let t = fx
        .target_acl(
            json!({"name":"A"}),
            wrapt_graph::Acl {
                data_class: Some(DataClass::Revenue),
                ..wrapt_graph::Acl::org()
            },
        )
        .await;
    let p = fx
        .service()
        .submit(
            &cx,
            draft(Some(&t), "classified-failure", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    *fx.handler.controls.apply_error.lock().unwrap() = Some(ApplyError::Refused {
        code: ErrorCode::Forbidden,
        message: "field unavailable".into(),
    });
    let r = fx
        .api()
        .decide_proposal("u2-rev", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "failed");
    let n:i64=sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE type_id='review.apply_failed' AND recipient_id=$1").bind(user(2).as_uuid()).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn review_rebase_from_a_to_b_applies_c_and_stores_b_as_inverse() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "inverse-b", "name", json!("C")))
        .await
        .unwrap()
        .proposal;
    fx.edit_target(&t, json!({"name":"B"})).await;
    let r = api
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "approve",
            json!({"target_version":2}),
            Some(1),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["diff"]["rows"][0]["before"], "B");
    assert_eq!(r.body["diff"]["rows"][0]["after"], "C");
    assert_eq!(r.body["decision"]["rebased_from"], 1);
    assert_eq!(
        fx.stored(p.id).await["applied"]["inverse"],
        json!({"name":"B"})
    );
}

#[tokio::test]
async fn review_creation_binds_created_target_and_copies_acl_to_proposal_and_pc() {
    use wrapt_authz::Visibility;
    let fx = ReviewFx::new().await;
    let mut d = draft(None, "bind-creation", "name", json!("B"));
    d.kind = CREATE.into();
    d.payload = json!({"fields":{"name":"B"}});
    d.acl = Some(wrapt_shell_api::ProposalAcl {
        visibility: Visibility::Restricted,
        acl_principals: vec![user(1).as_uuid()],
        data_class: None,
    });
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let r = fx
        .api()
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    assert_eq!(r.body["target_ref"], r.body["applied"]["created_ref"]);
    let stored = fx.stored(p.id).await;
    assert_eq!(stored["visibility"], "org");
    assert_eq!(stored["acl_principals"], json!([]));
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    let id: uuid::Uuid = serde_json::from_value(stored["target_id"].clone()).unwrap();
    let acls = fx
        .deps
        .graph
        .entity_acl_any(&mut tx, &[id, p.id.as_uuid()])
        .await
        .unwrap();
    assert_eq!(acls[&id].acl, acls[&p.id.as_uuid()].acl);
    tx.rollback().await.unwrap();
    let event: Value = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM events.outbox e WHERE type='review.proposal.applied'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(event["subject_id"], json!(id));
}

#[tokio::test]
async fn review_target_moving_between_validate_and_apply_fails_stale_and_notifies() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), "race-stale", "name", json!("C")),
        )
        .await
        .unwrap()
        .proposal;
    let gate = std::sync::Arc::new(Barrier::default());
    fx.handler.calls([CallMode::BeforeBegin(gate.clone())]);
    let key = p.key.to_string();
    let call = api.decide_proposal("u1", &key, "approve", json!({}), Some(1));
    tokio::pin!(call);
    tokio::select! {r=&mut call=>panic!("apply did not pause: {:?}",r.body),()=gate.wait()=>{}}
    fx.edit_target(&t, json!({"name":"B"})).await;
    gate.release.notify_one();
    let r = call.await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "failed");
    assert_eq!(r.body["error"]["code"], "proposal_stale");
    assert_eq!(fx.effects(p.id).await, 0);
    let n:i64=sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE type_id='review.apply_failed' AND source_ref=$1").bind(&key).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn review_approve_validation_refusal_and_body_limits_leave_pending() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = pending(&fx).await;
    let key = p.key.to_string();
    for body in [
        json!({"note":"x".repeat(2001)}),
        json!({"target_version":0}),
        json!({"target_version":-1}),
    ] {
        assert_eq!(
            api.decide_proposal("u1", &key, "approve", body, Some(1))
                .await
                .status,
            422
        );
    }
    fx.handler.refuse_validation(ApplyError::Refused {
        code: ErrorCode::Conflict,
        message: "target rule refused".into(),
    });
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 409);
    assert_eq!(r.code(), "conflict");
    let stored = fx.stored(p.id).await;
    assert_eq!(stored["state"], "pending");
    assert_eq!(stored["version"], 1);
    assert!(stored["decision"].is_null());
    assert!(stored["op"].is_null());
    assert_eq!(fx.effects(p.id).await, 0);
}

#[tokio::test]
async fn review_stale_http_replay_rechecks_declared_target_access() {
    let fx = ReviewFx::new().await;
    let api = fx.replay_api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), "stale-replay", "name", json!("C")),
        )
        .await
        .unwrap()
        .proposal;
    fx.edit_target(&t, json!({"name":"restricted-current"}))
        .await;
    let key = p.key.to_string();
    let uri = format!("/api/v1/review/proposals/{key}:approve");
    let template = "/api/v1/review/proposals/{key}:approve";
    let headers = [("Idempotency-Key", "stale-approval"), ("If-Match", "\"1\"")];
    let first = api
        .call_with(
            "u1",
            "POST",
            template,
            &uri,
            Some(json!({})),
            "application/json",
            &headers,
        )
        .await;
    assert_eq!(first.status, 409);
    assert_eq!(
        first.body["current"]["fields"]["name"],
        "restricted-current"
    );
    assert_eq!(first.headers["etag"], "\"2\"");
    fx.restrict_target(&t, &[2]).await;
    let replay = api
        .call_with(
            "u1",
            "POST",
            template,
            &uri,
            Some(json!({})),
            "application/json",
            &headers,
        )
        .await;
    assert_eq!(replay.code(), "conflict");
    assert!(replay.body.get("current").is_none());
    assert!(!replay.body.to_string().contains("restricted-current"));
}
