//! The `outreach.send` handler (addendum T3, plan Task 11) over real tables: one Gmail call per
//! proposal under the apply ledger and the fence, the six C8 obligations, the settle answers
//! (never `NotApplied` for an unknown outcome), edits and the diff.

use serde_json::json;
use wrapt_core::ErrorCode;
use wrapt_integrations_api::{EmailState, MailSendError};
use wrapt_shell_api::{ApplyError, Attempt, DiffDoc, Operation, Settled};

use crate::support::apply_fx::{ApplyFx, Mode};
use crate::support::user;

fn enabled(fx: &ApplyFx) {
    fx.connections.set(user(1), Some(EmailState::Enabled));
}

#[tokio::test]
async fn an_approved_send_makes_one_gmail_call_and_a_second_apply_replays() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    let first = fx.attempt(&p.view, 1).await.unwrap();
    assert_eq!(first.created_ref, None);
    assert_eq!(fx.mail.call_count(), 1);
    let call = fx.mail.last_call();
    assert_eq!(call.context.proposal_ref.as_deref(), Some("PC-1"));
    assert_eq!(call.subject, "Hello from the example team");
    // The claim is keyed by the proposal and keeps no body; the draft is sent and its body gone.
    let (status, code, body) = fx.claim(p.view.id).await.unwrap();
    assert_eq!((status.as_str(), code, body), ("sent", None, None));
    assert_eq!(fx.draft(p.draft).await, ("sent".to_owned(), None));
    assert!(fx.ledger(p.view.id).await.unwrap().1.is_some());
    // A replay, even a later generation, returns the recorded result and calls nothing.
    let again = fx.attempt(&p.view, 1).await.unwrap();
    let later = fx.attempt(&p.view, 5).await.unwrap();
    assert_eq!(again, first);
    assert_eq!(later, first);
    assert_eq!(fx.mail.call_count(), 1);
    // Settle returns the same result.
    let settled = fx
        .handler
        .settle(p.view.id, Operation::Apply, Attempt(9))
        .await
        .unwrap();
    assert_eq!(settled, Settled::Applied(first));
}

#[tokio::test]
async fn a_recorded_result_comes_back_before_authorization_and_the_fence() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    let first = fx.attempt(&p.view, 1).await.unwrap();
    // The approver's connection is gone and the fence is raised: the result is still returned.
    fx.connections.set(user(1), None);
    let call = wrapt_shell_api::ApplyCall {
        view: &p.view,
        edits: None,
        attempt: Attempt(1),
    };
    assert_eq!(
        fx.handler.apply(&fx.token_cx(1), &call).await.unwrap(),
        first
    );
}

#[tokio::test]
async fn approval_is_declined_until_email_is_enabled() {
    let fx = ApplyFx::new().await;
    let p = fx.proposal(1).await;
    // No connection at all.
    let err = fx
        .handler
        .validate_approval(&fx.cx(1), &p.view)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ApplyError::Declined { reason, .. } if reason == "mail_not_enabled"),
        "{err:?}"
    );
    assert!(err.is_certain());
    fx.connections.set(user(1), Some(EmailState::NotEnabled));
    let err = fx
        .handler
        .validate_approval(&fx.cx(1), &p.view)
        .await
        .unwrap_err();
    assert!(matches!(&err, ApplyError::Declined { reason, .. } if reason == "mail_not_enabled"));
    fx.connections
        .set(user(1), Some(EmailState::ReconnectNeeded));
    let err = fx
        .handler
        .validate_approval(&fx.cx(1), &p.view)
        .await
        .unwrap_err();
    assert!(matches!(&err, ApplyError::Declined { reason, .. } if reason == "reconnect_needed"));
    enabled(&fx);
    fx.handler
        .validate_approval(&fx.cx(1), &p.view)
        .await
        .unwrap();
    assert_eq!(fx.mail.call_count(), 0);
}

#[tokio::test]
async fn only_a_signed_in_person_approves_or_applies() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    let token = fx.token_cx(1);
    let err = fx
        .handler
        .validate_approval(&token, &p.view)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ApplyError::Refused { code, .. } if *code == ErrorCode::Forbidden),
        "{err:?}"
    );
    let err = fx
        .handler
        .apply(
            &token,
            &wrapt_shell_api::ApplyCall {
                view: &p.view,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(&err, ApplyError::Refused { code, .. } if *code == ErrorCode::Forbidden));
    assert_eq!(fx.mail.call_count(), 0);
    assert!(fx.claim(p.view.id).await.is_none());
}

#[tokio::test]
async fn a_lost_answer_is_unknown_never_retried_and_settles_as_uncertain() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    fx.mail.script([Mode::LostAfterSend]);
    let err = fx.attempt(&p.view, 1).await.unwrap_err();
    assert!(matches!(err, ApplyError::Unknown(_)), "{err:?}");
    assert!(!err.is_certain());
    let (status, code, body) = fx.claim(p.view.id).await.unwrap();
    assert_eq!(
        (status.as_str(), code.as_deref(), body),
        ("failed", Some("unknown_outcome"), None)
    );
    // Settle is Uncertain, never NotApplied, and the fence does not matter to it.
    let settled = fx
        .handler
        .settle(p.view.id, Operation::Apply, Attempt(1))
        .await
        .unwrap();
    assert_eq!(settled, Settled::Uncertain);
    // A later attempt calls nothing: the message may already be out.
    let err = fx.attempt(&p.view, 2).await.unwrap_err();
    assert!(matches!(err, ApplyError::Unknown(_)));
    assert_eq!(fx.mail.call_count(), 1);
    assert_eq!(fx.draft(p.draft).await.0, "proposed");
}

#[tokio::test]
async fn a_crash_after_the_claim_is_recovered_from_the_receipt_or_is_uncertain() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    // No receipt: a stale `sending` claim settles as Uncertain and is marked unknown_outcome.
    let p = fx.proposal(1).await;
    fx.mail.script([Mode::LostAfterSend]);
    assert!(fx.attempt(&p.view, 1).await.is_err());
    sqlx::query("UPDATE outreach.send_request SET status = 'sending', error_code = NULL")
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    // Fresh: the settle cannot decide yet.
    assert!(
        fx.handler
            .settle(p.view.id, Operation::Apply, Attempt(1))
            .await
            .is_err()
    );
    let err = fx.attempt(&p.view, 2).await.unwrap_err();
    assert!(matches!(err, ApplyError::Unknown(_)), "in flight: {err:?}");
    fx.age_claim(p.view.id, 180).await;
    let settled = fx
        .handler
        .settle(p.view.id, Operation::Apply, Attempt(1))
        .await
        .unwrap();
    assert_eq!(settled, Settled::Uncertain);
    assert_eq!(
        fx.claim(p.view.id).await.unwrap().1.as_deref(),
        Some("unknown_outcome")
    );

    // A committed receipt: the same stale claim is Applied, the draft is sent, the result kept.
    let q = fx.proposal(1).await;
    fx.attempt(&q.view, 1).await.unwrap();
    sqlx::query(
        "UPDATE outreach.send_request SET status = 'sending', sent_at = NULL, provider_message_id = NULL \
         WHERE idempotency_key = $1",
    )
    .bind(format!("proposal:{}", q.view.id.as_uuid()))
    .execute(fx.fx.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM outreach.apply_ledger WHERE proposal_id = $1")
        .bind(q.view.id.as_uuid())
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE outreach.draft SET status = 'proposed', body_md = 'x', closed_at = NULL WHERE id = $1")
        .bind(q.draft)
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    fx.age_claim(q.view.id, 180).await;
    let settled = fx
        .handler
        .settle(q.view.id, Operation::Apply, Attempt(1))
        .await
        .unwrap();
    assert!(matches!(settled, Settled::Applied(_)), "{settled:?}");
    assert_eq!(fx.claim(q.view.id).await.unwrap().0, "sent");
    assert_eq!(fx.draft(q.draft).await, ("sent".to_owned(), None));
    assert!(fx.ledger(q.view.id).await.unwrap().1.is_some());
    assert_eq!(
        fx.mail.call_count(),
        2,
        "no second call for the recovered claim"
    );
}

#[tokio::test]
async fn an_audit_write_error_fails_the_completion_instead_of_reporting_a_rolled_back_state() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    fx.mail.script([Mode::LostAfterSend]);
    assert!(fx.attempt(&p.view, 1).await.is_err());
    sqlx::query("UPDATE outreach.send_request SET status = 'sending', error_code = NULL")
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    fx.age_claim(p.view.id, 180).await;
    // The audit table refuses the entry, which aborts the completion transaction.
    sqlx::query(
        "CREATE FUNCTION audit.refuse_entry() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'audit refused'; END $$",
    )
    .execute(fx.fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_entry BEFORE INSERT ON audit.entry \
         FOR EACH ROW EXECUTE FUNCTION audit.refuse_entry()",
    )
    .execute(fx.fx.test.admin())
    .await
    .unwrap();
    let settled = fx
        .handler
        .settle(p.view.id, Operation::Apply, Attempt(1))
        .await;
    // The audit error surfaces at once; it is not read as a claim that "kept moving".
    let text = format!("{settled:?}");
    assert!(text.contains("unavailable"), "{text}");
    assert_eq!(fx.claim(p.view.id).await.unwrap().0, "sending");
}

#[tokio::test]
async fn a_certain_failure_settles_not_applied_after_the_fence_and_a_retry_sends_once() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    fx.mail.script([Mode::Fail(MailSendError::Rejected)]);
    let err = fx.attempt(&p.view, 1).await.unwrap_err();
    assert!(
        matches!(&err, ApplyError::Declined { reason, .. } if reason == "provider_rejected"),
        "{err:?}"
    );
    assert!(err.is_certain());
    let (status, code, _) = fx.claim(p.view.id).await.unwrap();
    assert_eq!(
        (status.as_str(), code.as_deref()),
        ("failed", Some("provider_rejected"))
    );
    // The shell crashed before recording the failure: settle fences, then says NotApplied.
    let settled = fx
        .handler
        .settle(p.view.id, Operation::Apply, Attempt(1))
        .await
        .unwrap();
    assert_eq!(settled, Settled::NotApplied);
    assert_eq!(fx.ledger(p.view.id).await.unwrap().0, 1);
    // A delayed earlier attempt is refused without a call.
    let err = fx.attempt(&p.view, 1).await.unwrap_err();
    assert_eq!(err, ApplyError::Fenced);
    assert_eq!(fx.mail.call_count(), 1);
    // The retry reuses the claim and sends exactly once.
    fx.attempt(&p.view, 2).await.unwrap();
    assert_eq!(fx.mail.call_count(), 2);
    assert_eq!(fx.mail.delivered_count(), 1);
    assert_eq!(fx.claim(p.view.id).await.unwrap().0, "sent");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM outreach.send_request")
        .fetch_one(fx.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn settle_without_a_claim_fences_and_a_delayed_attempt_is_refused() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    let settled = fx
        .handler
        .settle(p.view.id, Operation::Apply, Attempt(3))
        .await
        .unwrap();
    assert_eq!(settled, Settled::NotApplied);
    assert_eq!(
        fx.attempt(&p.view, 3).await.unwrap_err(),
        ApplyError::Fenced
    );
    assert_eq!(fx.mail.call_count(), 0);
    assert!(fx.claim(p.view.id).await.is_none());
    fx.attempt(&p.view, 4).await.unwrap();
    assert_eq!(fx.mail.call_count(), 1);
}

#[tokio::test]
async fn a_provider_without_the_scope_leaves_a_reusable_failed_claim() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    fx.mail.script([Mode::Fail(MailSendError::NotEnabled)]);
    let err = fx.attempt(&p.view, 1).await.unwrap_err();
    assert!(matches!(&err, ApplyError::Declined { reason, .. } if reason == "mail_not_enabled"));
    assert_eq!(
        fx.claim(p.view.id).await.unwrap().1.as_deref(),
        Some("mail_not_enabled")
    );
    fx.mail.script([Mode::Fail(MailSendError::NeedsReauth)]);
    let err = fx.attempt(&p.view, 2).await.unwrap_err();
    assert!(matches!(&err, ApplyError::Declined { reason, .. } if reason == "reconnect_needed"));
    fx.attempt(&p.view, 3).await.unwrap();
    assert_eq!(fx.mail.delivered_count(), 1);
}

#[tokio::test]
async fn edits_change_what_is_sent_and_are_revalidated() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let mut p = fx.proposal(1).await;
    p.view.edits = Some(
        json!({"subject": "A better subject", "text": "Edited text", "to": ["bo@acme.example"], "cc": ["cy@acme.example"]}),
    );
    fx.handler
        .validate(&fx.cx(1), &p.view, p.view.edits.as_ref())
        .await
        .unwrap();
    fx.attempt(&p.view, 1).await.unwrap();
    let sent = fx.mail.last_call();
    assert_eq!(sent.subject, "A better subject");
    assert_eq!(sent.body_md, "Edited text");
    assert_eq!(sent.to, vec!["bo@acme.example".to_owned()]);
    assert_eq!(sent.cc, vec!["cy@acme.example".to_owned()]);

    let q = fx.proposal(1).await;
    for (edits, code) in [
        (
            json!({"subject": "Line\r\nBcc: x@evil.example"}),
            ErrorCode::ValidationFailed,
        ),
        (
            json!({"to": ["not an address"]}),
            ErrorCode::ValidationFailed,
        ),
        (json!({"to": []}), ErrorCode::ValidationFailed),
        (json!({"text": ""}), ErrorCode::ValidationFailed),
        (json!({"source_ref": null}), ErrorCode::Forbidden),
        (json!({"on_behalf_of": "x"}), ErrorCode::Forbidden),
    ] {
        let err = fx
            .handler
            .validate(&fx.cx(1), &q.view, Some(&edits))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, ApplyError::Refused { code: c, .. } if *c == code),
            "{edits}: {err:?}"
        );
    }
    let too_many: Vec<String> = (0..21).map(|n| format!("p{n}@acme.example")).collect();
    let err = fx
        .handler
        .validate(&fx.cx(1), &q.view, Some(&json!({"to": too_many})))
        .await
        .unwrap_err();
    assert!(matches!(err, ApplyError::Refused { .. }));
    assert_eq!(fx.mail.call_count(), 1);
}

#[tokio::test]
async fn validate_holds_for_review_and_refuses_a_closed_draft() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    let v = fx.handler.validate(&fx.cx(1), &p.view, None).await.unwrap();
    assert_eq!(v.policy_floor, Some(wrapt_shell_api::PolicyFloor::Review));
    sqlx::query("UPDATE outreach.draft SET status = 'rejected', body_md = NULL")
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    assert!(fx.handler.validate(&fx.cx(1), &p.view, None).await.is_err());
}

#[tokio::test]
async fn revert_is_unsupported() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    let applied = fx.attempt(&p.view, 1).await.unwrap();
    let err = fx
        .handler
        .revert(
            &fx.cx(1),
            &wrapt_shell_api::RevertCall {
                view: &p.view,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, ApplyError::Unsupported);
    assert!(
        fx.handler
            .settle(p.view.id, Operation::Revert, Attempt(1))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_diff_shows_the_viewers_sender_or_none() {
    let fx = ApplyFx::new().await;
    let mut p = fx.proposal(1).await;
    p.view.edits = Some(json!({"subject": "Edited"}));
    let diff = fx.handler.render_diff(&fx.cx(1), &p.view).await.unwrap();
    let DiffDoc::OutboundAction {
        channel,
        text,
        recipients,
        subject,
        sender,
        cc,
        ..
    } = diff
    else {
        panic!("outbound");
    };
    assert_eq!(channel, "email");
    assert_eq!(text, "Hi Ana, a short note.");
    assert_eq!(recipients, Some(vec!["ana@acme.example".to_owned()]));
    assert_eq!(subject.as_deref(), Some("Edited"));
    assert_eq!(cc, None);
    assert_eq!(sender, None, "email is not enabled for the viewer");
    enabled(&fx);
    let DiffDoc::OutboundAction { sender, .. } =
        fx.handler.render_diff(&fx.cx(1), &p.view).await.unwrap()
    else {
        panic!("outbound");
    };
    let sender = sender.expect("a sender");
    assert_eq!(sender.name, "Fictional person");
    assert!(sender.address.ends_with("@mail.example"));
}

#[tokio::test]
async fn a_proposal_whose_draft_the_sweeper_expired_after_a_submit_crash_still_sends() {
    let fx = ApplyFx::new().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    // The crash left the draft `pending_submit` without its proposal link; the hourly sweep
    // closed it while the proposal lived on.
    sqlx::query(
        "UPDATE outreach.draft SET status = 'expired', body_md = NULL, proposal_ref = NULL, \
         closed_at = now()",
    )
    .execute(fx.fx.test.admin())
    .await
    .unwrap();
    fx.handler.validate(&fx.cx(1), &p.view, None).await.unwrap();
    fx.attempt(&p.view, 1).await.unwrap();
    assert_eq!(fx.mail.call_count(), 1);
    assert_eq!(fx.draft(p.draft).await, ("sent".to_owned(), None));
}

#[tokio::test]
async fn a_send_completes_on_a_mail_pool_of_one_connection_and_a_fenced_one_is_refused() {
    let fx = ApplyFx::new().await.with_a_pool_of_one_connection().await;
    enabled(&fx);
    let p = fx.proposal(1).await;
    // The fence is set: the send never reaches Gmail and nothing is claimed.
    sqlx::query(
        "INSERT INTO outreach.purge_fence (id, purging_since) VALUES (true, now()) \
         ON CONFLICT (id) DO UPDATE SET purging_since = now()",
    )
    .execute(fx.fx.test.admin())
    .await
    .unwrap();
    let err = fx.attempt(&p.view, 1).await.unwrap_err();
    drop(err);
    assert_eq!(fx.mail.call_count(), 0, "no call under the fence");
    assert!(
        fx.claim(p.view.id).await.is_none(),
        "no claim under the fence"
    );
    // The fence is cleared: the one connection serves the hold and the settling writes.
    sqlx::query("UPDATE outreach.purge_fence SET purging_since = NULL")
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    fx.attempt(&p.view, 1).await.unwrap();
    assert_eq!(fx.mail.call_count(), 1);
    let (status, _, _) = fx.claim(p.view.id).await.unwrap();
    assert_eq!(status, "sent");
}
