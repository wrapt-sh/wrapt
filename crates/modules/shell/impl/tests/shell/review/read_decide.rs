//! T2 reads, projection, decisions, lifecycle and value-free events.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::{Value, json};
use support::{ctx_of, principal, review::*, user, with_classes};
use wrapt_core::principal::{DataClass, LimitedEntity, ResourceLimit};
use wrapt_shell_api::{ConditionItem, ShellError};

#[tokio::test]
async fn revoked_target_access_hides_get_list_decisions_and_inbox_before_acl_sync() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "read", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    assert_eq!(
        api.list("u1", "").await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    fx.restrict_target(&t, &[2]).await;
    assert_eq!(
        fx.service().get(&fx.ctx(1), &p.key).await.unwrap_err(),
        ShellError::NotFound
    );
    assert_eq!(api.proposal("u1", &p.key.to_string()).await.status, 404);
    assert!(
        api.proposals("u1", "").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        api.decide_proposal(
            "u1",
            &p.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1)
        )
        .await
        .status,
        404
    );
    assert!(
        api.list("u1", "").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // The copied PC ACL is deliberately still org-visible.
    let chip = fx
        .deps
        .graph
        .resolve_one(
            &mut wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
                .await
                .unwrap(),
            fx.ctx(1).principal(),
            &p.reference,
        )
        .await
        .unwrap();
    assert!(chip.id.is_some());
}

#[tokio::test]
async fn read_scopes_and_agent_resource_limit_apply_to_target() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let other = fx.target(json!({"name":"Other"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "read", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let api = fx.api();
    assert_eq!(
        api.proposal("u1-review-only", &p.key.to_string())
            .await
            .status,
        404
    );
    assert!(
        api.proposals("u1-review-only", "").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        api.list("u1-review-only", "").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(api.proposal("u1-crm", &p.key.to_string()).await.status, 403);
    let original = fx.agent_ctx_with(1, "TH-1", &["review:read", "crm:read"], None);
    let mut unscoped = original.principal().clone();
    unscoped.scopes = None;
    let unscoped = wrapt_core::Ctx::builder(original.actor().clone(), unscoped, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service().get(&unscoped, &p.key).await.unwrap_err(),
        ShellError::Forbidden
    );

    let mut principal = original.principal().clone();
    principal.agent.as_mut().unwrap().resource_limit =
        Some(ResourceLimit::new(vec![LimitedEntity {
            reference: other.reference.clone(),
            module: "crm".parse().unwrap(),
            id: other.id,
        }]));
    let limited = wrapt_core::Ctx::builder(original.actor().clone(), principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service().get(&limited, &p.key).await.unwrap_err(),
        ShellError::NotFound
    );
    let mut draft = draft(Some(&t), "limited", "name", json!("C"));
    draft.reviewers = vec![user(1)];
    let original = fx.agent_ctx_with(1, "TH-1", &["review:write", "crm:write"], None);
    let mut principal = original.principal().clone();
    principal.agent.as_mut().unwrap().resource_limit = limited
        .principal()
        .agent
        .as_ref()
        .unwrap()
        .resource_limit
        .clone();
    let limited = wrapt_core::Ctx::builder(original.actor().clone(), principal, fx.clock.clone())
        .build()
        .unwrap();
    assert_eq!(
        fx.service().submit(&limited, draft).await.unwrap_err(),
        ShellError::NotFound
    );
}

#[tokio::test]
async fn email_projection_covers_every_free_text_surface() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"email":"old@acme.example"})).await;
    let cx = ctx_of(with_classes(principal(1), &[DataClass::CrmPii]), &fx.clock);
    let mut d = draft(Some(&t), "email", "email", json!("new@acme.example"));
    d.rationale_md = Some("sensitive rationale".into());
    d.confidence = Some(0.9);
    d.sources=vec![serde_json::from_value(json!({"label":"sensitive citation","quote":"old@acme.example","url":"https://acme.example/secret"})).unwrap()];
    let p = fx.service().submit(&cx, d).await.unwrap().proposal;
    let r=api.decide_proposal("u1-pii",&p.key.to_string(),"reject",json!({"reason_code":"wrong","note":"sensitive rejection note","detail_code":"sensitive_detail"}),Some(1)).await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    let hidden = api.proposal("u2", &p.key.to_string()).await;
    assert_eq!(hidden.status, 200);
    assert_eq!(hidden.body["redacted"], true);
    for path in [
        "/rationale_md",
        "/sources",
        "/confidence",
        "/decision/note",
        "/decision/detail_code",
        "/transitions/0/note",
    ] {
        assert!(hidden.body.pointer(path).unwrap().is_null(), "{path}");
    }
    assert!(hidden.body["diff"]["rows"].as_array().unwrap().is_empty());
    assert_eq!(hidden.body["decision"]["reason_code"], "wrong");
    for text in [
        "old@acme.example",
        "new@acme.example",
        "sensitive rejection note",
        "sensitive_detail",
        "sensitive rationale",
        "sensitive citation",
    ] {
        assert!(!hidden.body.to_string().contains(text));
    }
    let visible = fx.service().get(&cx, &p.key).await.unwrap();
    assert!(!visible.redacted);
    assert_eq!(
        visible.decision.unwrap().note.as_deref(),
        Some("sensitive rejection note")
    );
    // Exercise persisted error.message projection, including errors from future apply builders.
    sqlx::query("UPDATE shell.proposal SET error=$2 WHERE id=$1")
        .bind(p.id.as_uuid())
        .bind(json!({"op":"apply","code":"forbidden","message":"sensitive failure","at":fx.now()}))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let p = fx.service().get(&fx.ctx(2), &p.key).await.unwrap();
    assert!(p.error.unwrap().message.is_none());
    fx.drain().await;
    for query in [
        "SELECT payload FROM events.outbox WHERE type LIKE 'review.proposal.%'",
        "SELECT to_jsonb(a) FROM events.activity a",
        "SELECT to_jsonb(i) FROM shell.inbox_item i",
    ] {
        let rows: Vec<Value> = sqlx::query_scalar(query)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
        let all = json!(rows).to_string();
        for forbidden in [
            "old@acme.example",
            "new@acme.example",
            "sensitive rejection note",
            "sensitive failure",
            "sensitive_detail",
        ] {
            assert!(!all.contains(forbidden), "leaked {forbidden}: {all}");
        }
    }
}

#[tokio::test]
async fn decisions_require_review_write_standing_and_if_match() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "p", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let key = p.key.to_string();
    let read_only_target = fx.api_with_principal(
        fx.token_ctx(1, &["review:write", "crm:read"])
            .principal()
            .clone(),
    );
    assert_eq!(
        read_only_target
            .decide_proposal(
                "extra-review",
                &key,
                "reject",
                json!({"reason_code":"wrong"}),
                Some(1)
            )
            .await
            .status,
        403
    );
    for action in ["reject", "withdraw"] {
        let body = if action == "reject" {
            json!({"reason_code":"wrong"})
        } else {
            json!({})
        };
        assert_eq!(
            api.decide_proposal("u1-review-read", &key, action, body.clone(), Some(1))
                .await
                .status,
            403
        );
        assert_eq!(
            api.decide_proposal("u2", &key, action, body.clone(), Some(1))
                .await
                .status,
            403
        );
        assert_eq!(
            api.decide_proposal("u1", &key, action, body, Some(99))
                .await
                .status,
            412
        );
    }
    assert_eq!(
        api.decide_proposal("u1", &key, "reject", json!({"reason_code":"wrong"}), None)
            .await
            .status,
        428
    );
    assert_eq!(
        api.decide_proposal(
            "agent-review",
            &key,
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        api.decide_proposal("agent-review", &key, "withdraw", json!({}), None)
            .await
            .status,
        428
    );
    for body in [
        json!({"reason_code":"unknown"}),
        json!({"reason_code":"wrong","detail_code":"Bad"}),
        json!({"reason_code":"wrong","detail_code":"a".repeat(65)}),
        json!({"reason_code":"wrong","note":"x".repeat(2001)}),
    ] {
        assert_eq!(
            api.decide_proposal("u1", &key, "reject", body, Some(1))
                .await
                .status,
            422
        );
    }
    let r = api
        .decide_proposal(
            "u8-admin",
            &key,
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["state"], "rejected");
    assert_eq!(r.headers["etag"], "\"2\"");
    assert_eq!(
        api.decide_proposal("u1", &key, "withdraw", json!({}), None)
            .await
            .status,
        409
    );
}

#[tokio::test]
async fn withdraw_by_accountable_user_matching_agent_and_admin() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let api = fx.api();
    for (n, actor, token, expected) in [
        (1, "TH-1", "u1", 200),
        (2, "TH-1", "u8-admin", 200),
        (1, "TH-1", "agent-review", 200),
        (1, "TH-2", "agent-review", 403),
    ] {
        let d = draft(
            Some(&t),
            &format!("{n}-{actor}-{token}"),
            "name",
            json!("B"),
        );
        let p = fx
            .service()
            .submit(
                &fx.agent_ctx_with(n, actor, &["review:write", "crm:write"], None),
                d,
            )
            .await
            .unwrap()
            .proposal;
        let r = api
            .decide_proposal(
                token,
                &p.key.to_string(),
                "withdraw",
                json!({"note":"withdrawn"}),
                Some(1),
            )
            .await;
        assert_eq!(r.status, expected, "{:?}", r.body);
    }
}

#[tokio::test]
async fn deciding_one_proposal_preserves_another_request_after_event_replay() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A","city":"X"})).await;
    let svc = fx.service();
    let api = fx.api();
    let a = svc
        .submit(&fx.ctx(1), draft(Some(&t), "a", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let b = svc
        .submit(&fx.ctx(1), draft(Some(&t), "b", "city", json!("Y")))
        .await
        .unwrap()
        .proposal;
    let check = fx.deps.registry.condition("review.request").unwrap();
    let item = |p: &wrapt_shell_api::Proposal| ConditionItem {
        type_id: "review.request".into(),
        subject_ref: p.target_ref.clone(),
        source_ref: Some(p.key.to_string()),
        dedupe_key: Some(format!("review:{}", p.key)),
    };
    assert!(check.still_true(&fx.ctx(1), &item(&a)).await);
    assert_eq!(
        api.decide_proposal(
            "u1",
            &a.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1)
        )
        .await
        .status,
        200
    );
    assert!(!check.still_true(&fx.ctx(1), &item(&a)).await);
    assert!(check.still_true(&fx.ctx(1), &item(&b)).await);
    fx.drain().await;
    fx.replay("inbox.items").await;
    let open: Vec<_> = fx
        .items_of(1)
        .await
        .into_iter()
        .filter(|i| i.state == "open")
        .collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].dedupe_key, Some(format!("review:{}", b.key)));
}

#[tokio::test]
async fn expire_uses_clock_resolves_items_and_survives_deleted_or_merged_targets() {
    let fx = ReviewFx::new().await;
    let mut proposals = vec![];
    let mut targets = vec![];
    for n in 0..3 {
        let t = fx.target(json!({"name":"A"})).await;
        proposals.push(
            fx.service()
                .submit(
                    &fx.ctx(1),
                    draft(Some(&t), &format!("p{n}"), "name", json!("B")),
                )
                .await
                .unwrap()
                .proposal,
        );
        targets.push(t);
    }
    fx.restrict_target(&targets[1], &[1]).await;
    fx.restrict_target(&targets[2], &[1]).await;
    fx.remove_target(&targets[1]).await;
    fx.merge_target(&targets[2], &targets[0]).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(15 * 24));
    let cx = fx.system_ctx();
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &cx)
        .await
        .unwrap();
    fx.jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("review.expire", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    wrapt_testkit::jobs::drain_until_idle(&fx.jobs, &fx.deps.db, Default::default())
        .await
        .unwrap();
    for p in proposals {
        assert_eq!(fx.stored(p.id).await["state"], "expired");
    }
    assert!(fx.items_of(1).await.iter().all(|i| i.state == "resolved"));
    let rows: Vec<(uuid::Uuid, Value)> = sqlx::query_as(
        "SELECT subject_id,acl FROM events.outbox WHERE type='review.proposal.expired'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 3);
    for (id, acl) in &rows {
        if *id != targets[0].id {
            assert_eq!(acl["principals"], json!([user(1).as_uuid()]));
        }
    }
    assert!(
        rows.iter()
            .all(|(id, _)| targets.iter().any(|t| t.id == *id))
    );
}

#[tokio::test]
async fn events_activity_and_pc_chip_are_content_free_and_replay_safe() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let source = fx.target(json!({"name":"source"})).await;
    let mut d = draft(Some(&t), "activity", "name", json!("secret-after"));
    d.source_ref = Some(source.reference.to_string());
    d.reviewers = vec![user(1)];
    let p = fx
        .service()
        .submit(&fx.system_ctx(), d)
        .await
        .unwrap()
        .proposal;
    let api = fx.api();
    fx.restrict_target(&t, &[1]).await;
    assert_eq!(
        api.decide_proposal(
            "u1",
            &p.key.to_string(),
            "reject",
            json!({"reason_code":"wrong","note":"private-note"}),
            Some(1)
        )
        .await
        .status,
        200
    );
    fx.drain().await;
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.ctx(1))
        .await
        .unwrap();
    let chip = fx
        .deps
        .graph
        .resolve_one(&mut tx, fx.ctx(1).principal(), &p.reference)
        .await
        .unwrap();
    assert_eq!(chip.title.as_deref(), Some("Proposed change"));
    assert_eq!(chip.chip_state.as_deref(), Some("rejected"));
    tx.rollback().await.unwrap();
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM events.outbox e WHERE type LIKE 'review.proposal.%' ORDER BY id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(events.len(), 2);
    for event in &events {
        assert_eq!(event["subject_id"], json!(t.id));
        assert_eq!(event["payload"]["source_id"], json!(source.id));
        assert!(!event.to_string().contains("private-note"));
        assert!(!event.to_string().contains("secret-after"));
    }
    assert_eq!(events[1]["acl"]["principals"], json!([user(1).as_uuid()]));
    let entries: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(a) FROM events.activity a WHERE kind='rejected'")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["subject_id"], json!(t.id));
    assert!(
        entries[0]["related_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(source.id))
    );
    assert!(
        entries[0]["related_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(p.id.as_uuid()))
    );
    let narrow = fx.token_ctx(1, &["review:read", "activity:read"]);
    let mut query =
        sqlx::QueryBuilder::new("SELECT a.id FROM events.activity a WHERE a.kind='rejected' AND ");
    wrapt_graph::sql::push_readable(&mut query, narrow.principal(), "a.subject_id").unwrap();
    let visible: Vec<uuid::Uuid> = query
        .build_query_scalar()
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(visible.is_empty());
    fx.replay("activity").await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM events.activity WHERE kind='rejected'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn rejection_accepts_all_closed_reasons_and_counts_note_characters() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let api = fx.api();
    for reason in wrapt_shell_api::RejectReason::ALL {
        let p = fx
            .service()
            .submit(
                &fx.ctx(1),
                draft(Some(&t), reason.as_str(), "name", json!("B")),
            )
            .await
            .unwrap()
            .proposal;
        let r=api.decide_proposal("u1",&p.key.to_string(),"reject",json!({"reason_code":reason,"detail_code":format!("a{}","_".repeat(63)),"note":"é".repeat(2000)}),Some(1)).await;
        assert_eq!(r.status, 200, "{:?}", r.body);
    }
    let p = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), "withdraw-limit", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    assert_eq!(
        api.decide_proposal(
            "u1",
            &p.key.to_string(),
            "withdraw",
            json!({"note":"x".repeat(2001)}),
            Some(1)
        )
        .await
        .status,
        422
    );
    assert_eq!(
        api.decide_proposal(
            "u1",
            &p.key.to_string(),
            "withdraw",
            json!({"note":"é".repeat(2000)}),
            None
        )
        .await
        .status,
        200
    );
}

#[tokio::test]
async fn expiry_skips_test_and_policy_intents() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let mut skipped = vec![];
    for (n, assign) in [
        (0, "UPDATE shell.proposal SET test=true WHERE id=$1"),
        (
            1,
            "UPDATE shell.proposal SET decided_by='policy',op='apply' WHERE id=$1",
        ),
    ] {
        let p = fx
            .service()
            .submit(
                &fx.ctx(1),
                draft(Some(&t), &format!("skip{n}"), "name", json!("B")),
            )
            .await
            .unwrap()
            .proposal;
        sqlx::query(assign)
            .bind(p.id.as_uuid())
            .execute(fx.test.admin())
            .await
            .unwrap();
        skipped.push(p);
    }
    fx.clock.advance(jiff::SignedDuration::from_hours(24 * 15));
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    fx.jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("review.expire", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    wrapt_testkit::jobs::drain_until_idle(&fx.jobs, &fx.deps.db, Default::default())
        .await
        .unwrap();
    for p in skipped {
        assert_eq!(fx.stored(p.id).await["state"], "pending");
    }
}

#[tokio::test]
async fn limited_agents_lists_and_unapplied_creation_follow_module_acl() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let allowed = fx.target(json!({"name":"Other"})).await;
    fx.service()
        .submit(
            &fx.ctx(1),
            draft(Some(&t), "list-target", "name", json!("B")),
        )
        .await
        .unwrap();
    let original = fx.agent_ctx_with(1, "TH-1", &["review:read", "crm:read"], None);
    let mut p = original.principal().clone();
    p.agent.as_mut().unwrap().resource_limit = Some(ResourceLimit::new([LimitedEntity {
        reference: allowed.reference.clone(),
        module: "crm".into(),
        id: allowed.id,
    }]));
    let api = fx.api_with_principal(p);
    assert!(
        api.proposals("extra-review", "").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut d = draft(None, "list-create", "name", json!("B"));
    d.kind = CREATE.into();
    d.payload = json!({"fields":{"name":"Creation"}});
    d.acl = Some(wrapt_shell_api::ProposalAcl {
        visibility: wrapt_authz::Visibility::Restricted,
        acl_principals: vec![user(1).as_uuid()],
        data_class: None,
    });
    let creation = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    assert_eq!(
        api.proposal("extra-review", &creation.key.to_string())
            .await
            .status,
        404
    );
    assert!(
        api.proposals("u1-review-only", "").await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        api.proposals("u1", &format!("kind={CREATE}")).await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        api.proposals("u2", &format!("kind={CREATE}")).await.body["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_list_decodes_and_redacts_each_row_as_the_detail_does() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"email":"old@acme.example"})).await;
    let plain = fx.target(json!({"name":"A"})).await;
    let cx = ctx_of(with_classes(principal(1), &[DataClass::CrmPii]), &fx.clock);
    let mut d = draft(Some(&t), "email", "email", json!("new@acme.example"));
    d.rationale_md = Some("sensitive rationale".into());
    d.confidence = Some(0.9);
    let pii = fx.service().submit(&cx, d).await.unwrap().proposal;
    let other = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&plain), "read", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    for token in ["u2", "u1-pii"] {
        let list = api.proposals(token, "").await;
        assert_eq!(list.status, 200, "{:?}", list.body);
        let items = list.body["items"].as_array().unwrap();
        assert!(items.len() >= 2, "{token}: {items:?}");
        for key in [pii.key.to_string(), other.key.to_string()] {
            let item = items
                .iter()
                .find(|i| i["key"] == key.as_str())
                .unwrap_or_else(|| panic!("{token} lists {key}"));
            let mut detail = api.proposal(token, &key).await.body;
            let obj = detail.as_object_mut().unwrap();
            obj.remove("diff");
            obj.remove("transitions");
            let mut item = item.clone();
            let obj = item.as_object_mut().unwrap();
            obj.remove("diff");
            obj.remove("transitions");
            assert_eq!(item, detail, "{token} {key}");
        }
        let hidden = items
            .iter()
            .find(|i| i["key"] == pii.key.to_string().as_str());
        let hidden = hidden.unwrap();
        assert_eq!(hidden["redacted"], token == "u2");
        if token == "u2" {
            assert!(hidden["rationale_md"].is_null());
        } else {
            assert_eq!(hidden["rationale_md"], "sensitive rationale");
        }
    }
}
