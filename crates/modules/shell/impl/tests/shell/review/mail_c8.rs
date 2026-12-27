//! ML1 task 7 (ADR-0090, 2026-11-03 amendment; ADR-0110 section 11 M1 to M3): the pre-approval
//! hook, the terminal `Uncertain` settlement, the richer outbound preview and handler-declared
//! editing.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use support::{review::*, user};
use wrapt_shell_api::{ApplyError, DiffDoc, DiffSender, Proposal};

async fn outbound(fx: &ReviewFx, idem: &str) -> Proposal {
    let t = fx.target(json!({"text":null})).await;
    let mut d = draft(Some(&t), idem, "text", json!("Hello"));
    d.kind = POST.into();
    d.payload = json!({"text":"Hello"});
    d.reviewers = vec![user(1), user(2)];
    fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal
}

fn declined() -> ApplyError {
    ApplyError::Declined {
        reason: "mail_not_enabled".into(),
        message: "Connect Gmail and allow sending first.".into(),
    }
}

#[tokio::test]
async fn a_refused_pre_approval_check_leaves_the_proposal_pending_with_409_and_its_reason() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = outbound(&fx, "c8-a").await;
    *fx.post_handler.controls.approval_refusal.lock().unwrap() = Some(declined());
    let key = p.key.to_string();
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(p.version.get()))
        .await;
    assert_eq!(r.status, 409, "{:?}", r.body);
    assert_eq!(r.code(), "conflict");
    assert_eq!(r.body["reason"], "mail_not_enabled");
    let stored = fx.stored(p.id).await;
    assert_eq!(stored["state"], "pending");
    assert!(stored["decision"].is_null());
    assert!(stored["op"].is_null());
    assert_eq!(stored["version"], json!(p.version.get()));
    assert_eq!(fx.effects(p.id).await, 0);
    // The refusal committed nothing, so the same version approves once access is back.
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(p.version.get()))
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    assert_eq!(
        fx.post_handler
            .controls
            .approval_checks
            .load(Ordering::SeqCst),
        2
    );
}

#[tokio::test]
async fn handlers_without_a_pre_approval_check_are_unaffected() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let t = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&t), "c8-default", "name", json!("B"));
    d.reviewers = vec![user(1)];
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let r = api
        .decide_proposal("u1", &p.key.to_string(), "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.body["state"], "applied", "{:?}", r.body);
}

#[tokio::test]
async fn an_uncertain_settlement_fails_the_proposal_as_outcome_unknown_and_stops() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = outbound(&fx, "c8-b").await;
    let key = p.key.to_string();
    // The first apply loses its answer; the ledger can never say whether it happened.
    fx.post_handler.calls([CallMode::UnknownNoEffect]);
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(p.version.get()))
        .await;
    assert_eq!(r.body["op"], "apply", "{:?}", r.body);
    fx.post_handler
        .controls
        .settle_uncertain
        .store(true, Ordering::SeqCst);
    fx.elapse_lease();
    fx.reconcile().await;
    let stored = fx.stored(p.id).await;
    assert_eq!(stored["state"], "failed");
    assert!(stored["op"].is_null());
    assert_eq!(stored["error"]["code"], "outcome_unknown");
    assert_eq!(fx.effects(p.id).await, 0, "Uncertain must not re-apply");
    // `:retry` is refused for it, whoever asks.
    let version = stored["version"].as_i64().unwrap();
    for token in ["u1", "u2"] {
        let r = api
            .decide_proposal(token, &key, "retry", json!({}), Some(version))
            .await;
        assert_eq!(r.status, 409, "{token}: {:?}", r.body);
        assert_eq!(r.code(), "conflict");
        assert_eq!(r.body["reason"], "retry_refused");
    }
    // The reconciler stops: another pass changes nothing.
    fx.elapse_lease();
    fx.reconcile().await;
    let again = fx.stored(p.id).await;
    assert_eq!(again["state"], "failed");
    assert_eq!(again["version"], stored["version"]);
    assert_eq!(fx.effects(p.id).await, 0);
}

#[tokio::test]
async fn a_certain_failure_still_retries() {
    let fx = ReviewFx::new().await;
    let api = fx.api();
    let p = outbound(&fx, "c8-certain").await;
    let key = p.key.to_string();
    *fx.post_handler.controls.apply_error.lock().unwrap() = Some(declined());
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(p.version.get()))
        .await;
    assert_eq!(r.body["state"], "failed", "{:?}", r.body);
    let r = api
        .decide_proposal("u1", &key, "retry", json!({}), r.body["version"].as_i64())
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
}

#[test]
fn outbound_previews_carry_sender_subject_and_cc_and_old_documents_still_load() {
    let old: DiffDoc = serde_json::from_value(json!({
        "class":"outbound_action","channel":"email","text":"Hello",
        "recipients":["a@company.example"]
    }))
    .unwrap();
    let DiffDoc::OutboundAction {
        sender,
        subject,
        cc,
        ..
    } = &old
    else {
        panic!("outbound");
    };
    assert!(sender.is_none() && subject.is_none() && cc.is_none());
    let nulls: DiffDoc = serde_json::from_value(json!({
        "class":"outbound_action","channel":"email","text":"Hello","sender":null
    }))
    .unwrap();
    assert_eq!(
        nulls,
        serde_json::from_value(json!({"class":"outbound_action","channel":"email","text":"Hello"}))
            .unwrap()
    );
    let new = DiffDoc::OutboundAction {
        channel: "email".into(),
        text: "Hello".into(),
        limit: None,
        send_at: None,
        recipients: Some(vec!["a@company.example".into()]),
        cc: Some(vec!["b@company.example".into()]),
        subject: Some("Intro".into()),
        sender: Some(DiffSender {
            name: "Ada Example".into(),
            address: "ada@company.example".into(),
        }),
    };
    let value = serde_json::to_value(&new).unwrap();
    assert_eq!(
        value["sender"],
        json!({"name":"Ada Example","address":"ada@company.example"})
    );
    assert_eq!(value["subject"], "Intro");
    assert_eq!(value["cc"], json!(["b@company.example"]));
    assert_eq!(serde_json::from_value::<DiffDoc>(value).unwrap(), new);
}

async fn edit(fx: &ReviewFx, token: &str, p: &Proposal, edits: Value) -> support::http::Reply {
    fx.api()
        .decide_proposal(
            token,
            &p.key.to_string(),
            "approve",
            json!({"edits":edits}),
            Some(p.version.get()),
        )
        .await
}

#[tokio::test]
async fn outbound_edits_need_an_editable_handler_and_the_on_behalf_of_person() {
    let edits = json!({"subject":"Better subject","to":["a@company.example"],"cc":[],"text":"Hi"});
    // A handler that does not declare `editable` refuses everyone, even the owner, as today.
    let fx = ReviewFx::new().await;
    let p = outbound(&fx, "c8-d1").await;
    let r = edit(&fx, "u1", &p, edits.clone()).await;
    assert_eq!(r.status, 422, "{:?}", r.body);
    assert_eq!(fx.stored(p.id).await["state"], "pending");
    assert_eq!(fx.effects(p.id).await, 0);
    // An editable handler still refuses a reviewer who is not the on-behalf-of person.
    fx.post_handler
        .controls
        .editable
        .store(true, Ordering::SeqCst);
    let r = edit(&fx, "u2", &p, edits.clone()).await;
    assert_eq!(r.status, 403, "{:?}", r.body);
    assert_eq!(r.body["reason"], "edit_not_allowed");
    let stored = fx.stored(p.id).await;
    assert_eq!(stored["state"], "pending");
    assert!(stored["edits"].is_null());
    assert_eq!(
        fx.post_handler
            .controls
            .approval_checks
            .load(Ordering::SeqCst),
        0
    );
    // The owner's edit is recorded as the proposal edit and reaches apply.
    let r = edit(&fx, "u1", &p, edits.clone()).await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["state"], "applied");
    let stored = fx.stored(p.id).await;
    assert_eq!(stored["edits"], edits);
    assert_eq!(stored["decision"]["edited"], true);
    assert_eq!(
        fx.post_handler
            .controls
            .seen_edits
            .lock()
            .unwrap()
            .as_slice(),
        [Some(edits)]
    );
    // Approving without edits stays open to every reviewer.
    let q = outbound(&fx, "c8-d2").await;
    let r = fx
        .api()
        .decide_proposal(
            "u2",
            &q.key.to_string(),
            "approve",
            json!({}),
            Some(q.version.get()),
        )
        .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
}

#[tokio::test]
async fn edit_rules_of_the_existing_classes_are_unchanged() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&t), "c8-patch", "name", json!("B"));
    d.reviewers = vec![user(1), user(2)];
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    // A reviewer who is not the proposer may still edit a patch.
    let r = edit(&fx, "u2", &p, json!({"name":"C"})).await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    // And a bad field is still a validation failure, not `edit_not_allowed`.
    let t = fx.target(json!({"name":"A"})).await;
    let mut d = draft(Some(&t), "c8-patch2", "name", json!("B"));
    d.reviewers = vec![user(1)];
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let r = edit(&fx, "u1", &p, json!({"other":"C"})).await;
    assert_eq!(r.status, 422, "{:?}", r.body);
}
