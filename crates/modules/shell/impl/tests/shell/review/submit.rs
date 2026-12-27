//! T2 submit, authorization and serialization regressions.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use support::{review::*, user};
use wrapt_core::principal::{Confidence, PolicyMode};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_graph::Acl;
use wrapt_shell_api::{ApplyError, ProposalClass, ShellError};

#[tokio::test]
async fn submit_people_system_replay_and_authoritative_before() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"Acme"})).await;
    let svc = fx.service();
    let d = draft(Some(&target), "same", "name", json!("New Acme"));
    let first = svc.submit(&fx.ctx(1), d.clone()).await.unwrap();
    assert!(!first.replayed);
    assert_eq!(first.proposal.key.prefix().as_str(), "PC");
    assert_eq!(first.proposal.source_ref, "user");
    assert_eq!(first.proposal.reviewers, vec![user(1)]);
    assert_eq!(
        fx.stored(first.proposal.id).await["payload"]["changes"][0]["before"],
        "Acme"
    );
    let replay = svc.submit(&fx.ctx(1), d.clone()).await.unwrap();
    assert!(replay.replayed);
    assert_eq!(first.proposal.id, replay.proposal.id);
    let mut different = d.clone();
    different.payload["changes"][0]["after"] = json!("other");
    assert_eq!(
        svc.submit(&fx.ctx(1), different).await.unwrap_err(),
        ShellError::IdempotencyKeyReused
    );
    let second = svc.submit(&fx.ctx(2), d.clone()).await.unwrap();
    assert_ne!(first.proposal.id, second.proposal.id);
    let mut system_draft = d;
    system_draft.source_ref = Some(target.reference.to_string());
    system_draft.reviewers = vec![user(1)];
    let sys = svc.submit(&fx.system_ctx(), system_draft).await.unwrap();
    assert_eq!(
        fx.stored(sys.proposal.id).await["source_id"],
        json!(target.id)
    );
    fx.restrict_target(&target, &[2]).await;
    assert_eq!(
        svc.submit(
            &fx.ctx(1),
            draft(Some(&target), "same", "name", json!("New Acme"))
        )
        .await
        .unwrap_err(),
        ShellError::NotFound
    );
}

#[tokio::test]
async fn submit_agent_source_policy_and_scopes() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"Acme"})).await;
    let svc = fx.service();
    let agent = fx.agent_ctx_with(1, "TH-1", &["review:write", "crm:write"], None);
    let mut d = draft(Some(&t), "agent", "name", json!("Changed"));
    d.source_ref = Some("TH-2".into());
    assert_eq!(
        svc.submit(&agent, d.clone())
            .await
            .unwrap_err()
            .error_code(),
        ErrorCode::ValidationFailed
    );
    d.source_ref = None;
    let p = svc.submit(&agent, d).await.unwrap().proposal;
    assert_eq!(p.source_ref, "TH-1");
    assert_eq!(p.state.as_str(), "pending");
    for scopes in [vec!["crm:write"], vec!["review:write", "crm:read"]] {
        let cx = fx.token_ctx(1, &scopes);
        assert_eq!(
            svc.submit(&cx, draft(Some(&t), "forbidden", "name", json!("x")))
                .await
                .unwrap_err(),
            ShellError::Forbidden
        );
    }
    let denied = fx.agent_ctx_with(
        1,
        "TH-2",
        &["review:write", "crm:write"],
        Some(PolicyMode::Deny),
    );
    assert_eq!(
        svc.submit(&denied, draft(Some(&t), "deny", "name", json!("x")))
            .await
            .unwrap_err(),
        ShellError::Forbidden
    );
    let below = fx.agent_ctx_with(
        1,
        "TH-3",
        &["review:write", "crm:write"],
        Some(PolicyMode::DirectAbove {
            min_confidence: Confidence::from_thousandths(900).unwrap(),
        }),
    );
    let mut d = draft(Some(&t), "below", "name", json!("x"));
    d.confidence = Some(0.8);
    let p = svc.submit(&below, d).await.unwrap().proposal;
    assert_eq!(p.policy_outcome.unwrap()["outcome"], "proposed");
}

#[tokio::test]
async fn submit_validation_caps_unknown_kind_module_and_unreadable() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"Acme"})).await;
    let svc = fx.service();
    for (field, expected) in [
        ("size", ErrorCode::PayloadTooLarge),
        ("confidence", ErrorCode::ValidationFailed),
        ("sources", ErrorCode::ValidationFailed),
        ("reviewers", ErrorCode::ValidationFailed),
        ("kind", ErrorCode::ValidationFailed),
    ] {
        let mut d = draft(Some(&t), field, "name", json!("x"));
        match field {
            "size" => d.rationale_md = Some("x".repeat(65537)),
            "confidence" => d.confidence = Some(1.1),
            "sources" => {
                d.sources = (0..21)
                    .map(|_| serde_json::from_value(json!({"url":"https://acme.example"})).unwrap())
                    .collect();
            }
            "reviewers" => d.reviewers = (1..=11).map(user).collect(),
            _ => d.kind = "crm.unknown".into(),
        }
        assert_eq!(
            svc.submit(&fx.ctx(1), d).await.unwrap_err().error_code(),
            expected,
            "{field}"
        );
    }
    sqlx::query("UPDATE graph.entity SET module = 'tasks' WHERE id = $1")
        .bind(t.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        svc.submit(&fx.ctx(1), draft(Some(&t), "module", "name", json!("x")))
            .await
            .unwrap_err()
            .error_code(),
        ErrorCode::ValidationFailed
    );
    sqlx::query("UPDATE graph.entity SET module = 'crm' WHERE id = $1")
        .bind(t.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.restrict_target(&t, &[2]).await;
    assert_eq!(
        svc.submit(&fx.ctx(1), draft(Some(&t), "hidden", "name", json!("x")))
            .await
            .unwrap_err(),
        ShellError::NotFound
    );
}

#[tokio::test]
async fn submit_stale_and_refused_leave_nothing() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"Acme"})).await;
    for error in [
        ApplyError::Stale {
            current: json!({"version":2,"fields":{"name":"Acme"}}),
        },
        ApplyError::Refused {
            code: ErrorCode::Forbidden,
            message: "field not writable".into(),
        },
    ] {
        fx.handler.refuse_validation(error.clone());
        let result = fx
            .service()
            .submit(&fx.ctx(1), draft(Some(&t), "failure", "name", json!("x")))
            .await
            .unwrap_err();
        assert_eq!(
            result.error_code(),
            if matches!(error, ApplyError::Stale { .. }) {
                ErrorCode::ProposalStale
            } else {
                ErrorCode::Forbidden
            }
        );
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
    fx.edit_target(&t, json!({"name":"Edited"})).await;
    let mut d = draft(Some(&t), "version", "name", json!("x"));
    d.payload["base_version"] = json!(1);
    assert!(matches!(
        fx.service().submit(&fx.ctx(1), d).await,
        Err(ShellError::Stale { .. })
    ));
}

#[tokio::test]
async fn submit_creation_authorizes_draft_acl_and_module() {
    let fx = ReviewFx::new().await;
    let mut d = draft(None, "create", "name", json!("x"));
    d.kind = CREATE.into();
    d.payload = json!({"fields":{"name":"New"}});
    assert_eq!(
        fx.service()
            .submit(&fx.token_ctx(1, &["review:write", "crm:read"]), d.clone())
            .await
            .unwrap_err(),
        ShellError::Forbidden
    );
    d.acl = Some(wrapt_shell_api::ProposalAcl {
        visibility: wrapt_authz::Visibility::Restricted,
        acl_principals: vec![user(1).as_uuid()],
        data_class: None,
    });
    assert_eq!(
        fx.service()
            .submit(&fx.ctx(9), d.clone())
            .await
            .unwrap_err(),
        ShellError::Forbidden
    );
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    assert_eq!(p.class, ProposalClass::EntityCreate);
    assert!(p.target_ref.is_none());
    assert_eq!(
        fx.service().get(&fx.ctx(2), &p.key).await.unwrap_err(),
        ShellError::NotFound
    );
    assert_eq!(
        fx.service()
            .get(&fx.token_ctx(1, &["review:read"]), &p.key)
            .await
            .unwrap_err(),
        ShellError::NotFound
    );
}

#[tokio::test]
async fn reviewers_validate_and_only_readers_receive_requests() {
    let fx = ReviewFx::new().await;
    let t = fx
        .target_acl(
            json!({"name":"A"}),
            Acl {
                visibility: wrapt_authz::Visibility::Restricted,
                principals: vec![user(1).as_uuid(), user(2).as_uuid()],
                data_class: None,
            },
        )
        .await;
    for reviewer in [user(10), user(88), wrapt_core::principal::SYSTEM_USER_ID] {
        let mut d = draft(Some(&t), "bad-reviewer", "name", json!("B"));
        d.reviewers = vec![reviewer];
        assert_eq!(
            fx.service()
                .submit(&fx.ctx(1), d)
                .await
                .unwrap_err()
                .error_code(),
            ErrorCode::ValidationFailed
        );
    }
    let mut d = draft(Some(&t), "reviewers", "name", json!("B"));
    d.reviewers = vec![user(1), user(2), user(3), user(2)];
    fx.service().submit(&fx.ctx(1), d).await.unwrap();
    assert_eq!(fx.items_of(1).await.len(), 1);
    assert_eq!(fx.items_of(2).await.len(), 1);
    assert!(fx.items_of(3).await.is_empty());
}

#[tokio::test]
async fn supersede_matches_user_kind_fields_and_skips_intents_and_tests() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A","city":"X"})).await;
    let svc = fx.service();
    let old = svc
        .submit(&fx.ctx(1), draft(Some(&t), "old", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let other = svc
        .submit(&fx.ctx(2), draft(Some(&t), "other", "name", json!("C")))
        .await
        .unwrap()
        .proposal;
    let disjoint = svc
        .submit(&fx.ctx(1), draft(Some(&t), "city", "city", json!("Y")))
        .await
        .unwrap()
        .proposal;
    let mut text = draft(Some(&t), "text", "body", json!("B"));
    text.kind = TEXT.into();
    text.payload = json!({"field":"name","before_md":"A","after_md":"B"});
    let text = svc.submit(&fx.ctx(1), text).await.unwrap().proposal;
    let intent = svc
        .submit(&fx.ctx(1), draft(Some(&t), "intent", "name", json!("D")))
        .await
        .unwrap()
        .proposal;
    sqlx::query("UPDATE shell.proposal SET decided_by='policy', op='apply' WHERE id=$1")
        .bind(intent.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let test = svc
        .submit(&fx.ctx(1), draft(Some(&t), "test", "name", json!("E")))
        .await
        .unwrap()
        .proposal;
    sqlx::query("UPDATE shell.proposal SET test=true WHERE id=$1")
        .bind(test.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let new = svc
        .submit(&fx.ctx(1), draft(Some(&t), "new", "name", json!("F")))
        .await
        .unwrap()
        .proposal;
    assert_eq!(
        svc.get(&fx.ctx(1), &old.key).await.unwrap().state.as_str(),
        "withdrawn"
    );
    for p in [&other, &disjoint, &text, &intent, &test, &new] {
        assert_eq!(
            svc.get(&fx.ctx(1), &p.key).await.unwrap().state.as_str(),
            "pending",
            "{}",
            p.key
        );
    }
    assert!(
        fx.items_of(1)
            .await
            .iter()
            .filter(|i| i.dedupe_key == Some(format!("review:{}", old.key)))
            .all(|i| i.state == "resolved")
    );
}

#[tokio::test]
async fn supersede_serializes_reversed_order() {
    let fx = Arc::new(ReviewFx::new().await);
    let t = fx.target(json!({"name":"A"})).await;
    let mut lock = fx.test.connect_admin().await.unwrap();
    let lock_key = format!("review:sup:user:{}:{}", user(1), t.id);
    sqlx::query("SELECT pg_advisory_lock(hashtextextended($1,0))")
        .bind(&lock_key)
        .execute(&mut lock)
        .await
        .unwrap();
    let a = {
        let fx = fx.clone();
        let d = draft(Some(&t), "A", "name", json!("A"));
        tokio::spawn(async move { fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal })
    };
    wait_for_advisory_waiter(&fx).await;
    let b = {
        let fx = fx.clone();
        let d = draft(Some(&t), "B", "name", json!("B"));
        tokio::spawn(async move { fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal })
    };
    wait_for_advisory_waiters(&fx, 2).await;
    sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1,0))")
        .bind(&lock_key)
        .execute(&mut lock)
        .await
        .unwrap();
    let a = a.await.unwrap();
    let b = b.await.unwrap();
    let a = fx.service().get(&fx.ctx(1), &a.key).await.unwrap();
    let b = fx.service().get(&fx.ctx(1), &b.key).await.unwrap();
    assert_eq!(
        [a.state.as_str(), b.state.as_str()]
            .into_iter()
            .filter(|s| *s == "pending")
            .count(),
        1
    );
    assert_eq!(
        [a.state.as_str(), b.state.as_str()]
            .into_iter()
            .filter(|s| *s == "withdrawn")
            .count(),
        1
    );
}
use std::sync::Arc;
async fn wait_for_advisory_waiter(fx: &ReviewFx) {
    wait_for_advisory_waiters(fx, 1).await;
}
async fn wait_for_advisory_waiters(fx: &ReviewFx, n: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(5),async { loop { let waiting:i64=sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND NOT granted AND pid IN (SELECT pid FROM pg_stat_activity WHERE datname=current_database())").fetch_one(fx.test.admin()).await.unwrap();if waiting>=n{break;}tokio::task::yield_now().await; } }).await.unwrap();
}
#[tokio::test]
async fn concurrent_identical_submits_do_not_withdraw_their_replay() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let svc = fx.service();
    let old = svc
        .submit(&fx.ctx(1), draft(Some(&t), "old", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let d = draft(Some(&t), "same", "name", json!("C"));
    let cx = fx.ctx(1);
    let (a, b) = tokio::join!(svc.submit(&cx, d.clone()), svc.submit(&cx, d));
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a.proposal.id, b.proposal.id);
    assert_ne!(a.replayed, b.replayed);
    assert_eq!(
        svc.get(&cx, &a.proposal.key).await.unwrap().state.as_str(),
        "pending"
    );
    let rows:i64=sqlx::query_scalar("SELECT count(*) FROM shell.proposal_transition WHERE proposal_id=$1 AND to_state='withdrawn'").bind(old.id.as_uuid()).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(rows, 1);
    assert_eq!(
        fx.items_of(1)
            .await
            .iter()
            .filter(|i| i.state == "open")
            .count(),
        1
    );
}

#[tokio::test]
async fn agent_direct_above_uses_the_grants_guards_and_authoritative_current() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"populated"})).await;
    for (index, guards) in [
        json!({"only_empty_fields":true}),
        json!({"allowed_fields":[]}),
        json!({"min_sources":2}),
        json!({"max_items_per_run":3}),
        json!({"unknown":true}),
    ]
    .into_iter()
    .enumerate()
    {
        if index == 3 {
            sqlx::query(
                "INSERT INTO shell.run_counter (source_ref,kind,count) VALUES ('TH-1',$1,3)",
            )
            .bind(FIELD)
            .execute(fx.test.admin())
            .await
            .unwrap();
        }
        let cx = fx
            .agent_with_guards(
                json!({"crm:write":{"mode":"direct_above","min_confidence":0.8,"guards":guards}}),
            )
            .await;
        let mut d = draft(Some(&t), &format!("guard-{index}"), "name", json!("B"));
        d.payload["changes"][0]["before"] = json!(null);
        d.confidence = Some(0.9);
        let p = fx.service().submit(&cx, d).await.unwrap().proposal;
        assert_eq!(p.state.as_str(), "pending");
        assert_eq!(p.policy_outcome.unwrap()["outcome"], "proposed");
    }
    let cx = fx
        .agent_with_guards(
            json!({"crm:write":{"mode":"direct_above","min_confidence":0.8,"guards":{}}}),
        )
        .await;
    let mut d = draft(Some(&t), "direct-boundary", "name", json!("B"));
    d.confidence = Some(0.9);
    let p = fx.service().submit(&cx, d).await.unwrap().proposal;
    assert_eq!(p.state.as_str(), "auto_applied");
    assert_eq!(fx.effects(p.id).await, 1);
}

#[tokio::test]
async fn gate_distinguishes_policy_denial_from_authorization_failure() {
    let fx = ReviewFx::new().await;
    let t = fx
        .target(json!({"name":"A","email":"a@acme.example"}))
        .await;
    let svc = fx.service();
    let missing = fx.agent_ctx_with(1, "TH-1", &["crm:write"], None);
    assert_eq!(
        svc.gate(&missing, draft(Some(&t), "missing", "name", json!("B")))
            .await
            .unwrap_err(),
        ShellError::Forbidden
    );
    let field = fx.agent_ctx_with(1, "TH-1", &["crm:write", "review:write"], None);
    assert_eq!(
        svc.gate(
            &field,
            draft(Some(&t), "field", "email", json!("b@acme.example"))
        )
        .await
        .unwrap_err(),
        ShellError::Forbidden
    );
    let denied = fx.agent_ctx_with(
        1,
        "TH-1",
        &["crm:write", "review:write"],
        Some(PolicyMode::Deny),
    );
    assert_eq!(
        svc.gate(&denied, draft(Some(&t), "denied", "name", json!("B")))
            .await
            .unwrap(),
        wrapt_shell_api::GateOutcome::Denied
    );
}

#[tokio::test]
async fn policy_paths_apply_or_record_and_outbound_still_proposes() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A","text":"A"})).await;
    let svc = fx.service();
    for mode in ["direct", "record_only"] {
        let cx = fx
            .agent_with_guards(json!({"crm:write":{"mode":mode}}))
            .await;
        let p = svc
            .submit(&cx, draft(Some(&t), mode, "name", json!("B")))
            .await
            .unwrap()
            .proposal;
        assert_eq!(
            p.state.as_str(),
            if mode == "direct" {
                "auto_applied"
            } else {
                "pending"
            }
        );
        assert_eq!(p.test, mode == "record_only");
        assert_eq!(fx.effects(p.id).await, i64::from(mode == "direct"));
    }
    let mut test = draft(Some(&t), "test-boundary", "name", json!("B"));
    test.test = true;
    let p = svc.submit(&fx.ctx(1), test).await.unwrap().proposal;
    assert!(p.test);
    assert_eq!(p.state.as_str(), "pending");
    assert_eq!(fx.effects(p.id).await, 0);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 3);
    let cx = fx
        .agent_with_guards(json!({"crm:write":{"mode":"direct_above","min_confidence":0.8}}))
        .await;
    let mut d = draft(Some(&t), "outbound", "text", json!("B"));
    d.kind = POST.into();
    d.payload = json!({"text":"B"});
    d.confidence = Some(0.9);
    assert_eq!(
        svc.submit(&cx, d).await.unwrap().proposal.state.as_str(),
        "pending"
    );
}

#[tokio::test]
async fn concurrent_submits_for_different_targets_get_their_own_keys() {
    let fx = ReviewFx::new().await;
    let a = fx.target(json!({"name":"A"})).await;
    let b = fx.target(json!({"name":"B"})).await;
    let svc = fx.service();
    let cx = fx.ctx(1);
    let (a, b) = tokio::join!(
        svc.submit(&cx, draft(Some(&a), "order-a", "name", json!("New A"))),
        svc.submit(&cx, draft(Some(&b), "order-b", "name", json!("New B")))
    );
    let a = a.unwrap().proposal;
    let b = b.unwrap().proposal;
    assert_ne!(a.key, b.key);
    for p in [a, b] {
        assert!(p.key.number() > 0);
        let stored = fx.stored(p.id).await;
        assert_eq!(stored["number"], json!(p.key.number()));
        assert_eq!(stored["version"], 1);
        // The graph's PC entity and the proposal share the id and the number.
        let number: i64 =
            sqlx::query_scalar("SELECT number FROM graph.entity WHERE id = $1 AND prefix = 'PC'")
                .bind(p.id.as_uuid())
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(json!(number), json!(p.key.number()));
    }
}

#[tokio::test]
async fn registration_failure_rolls_back_supersede_and_items() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let svc = fx.service();
    let cx = fx.ctx(1);
    let old = svc
        .submit(&cx, draft(Some(&t), "before-failure", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    sqlx::raw_sql("CREATE FUNCTION shell.review_registration_failure() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.prefix = 'PC' THEN RAISE EXCEPTION 'fixture registration failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER review_registration_failure BEFORE INSERT ON graph.entity FOR EACH ROW EXECUTE FUNCTION shell.review_registration_failure()")
        .execute(fx.test.admin()).await.unwrap();
    let d = draft(Some(&t), "after-failure", "name", json!("C"));
    assert!(matches!(
        svc.submit(&cx, d.clone()).await,
        Err(ShellError::Internal(_))
    ));
    assert_eq!(
        svc.get(&cx, &old.key).await.unwrap().state.as_str(),
        "pending"
    );
    assert_eq!(
        fx.items_of(1)
            .await
            .iter()
            .filter(|i| i.state == "open")
            .count(),
        1
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let transitions: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal_transition")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(transitions, 0);
    sqlx::raw_sql("DROP TRIGGER review_registration_failure ON graph.entity; DROP FUNCTION shell.review_registration_failure()")
        .execute(fx.test.admin()).await.unwrap();
    let retry = svc.submit(&cx, d).await.unwrap();
    assert!(!retry.replayed);
    assert_eq!(
        svc.get(&cx, &old.key).await.unwrap().state.as_str(),
        "withdrawn"
    );
    assert!(retry.proposal.key.number() > 0);
}
