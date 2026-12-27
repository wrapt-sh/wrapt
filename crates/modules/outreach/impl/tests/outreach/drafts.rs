//! The agent's draft (addendum T4, plan Task 12): create-then-submit under a unique submit key, the
//! retry after a crash, the fingerprint conflict, who may name whom, the ACL, the sweeper's
//! expiry and the body that is readable only while the draft is `proposed`.

use jiff::SignedDuration;
use uuid::Uuid;
use wrapt_outreach_api::{
    CreateDraft, DraftStatus, ListDrafts, OutreachError, OutreachService, SourceError, SourceInfo,
    SourceKind, SourceRef,
};
use wrapt_shell_api::ShellError;

use crate::support::apply_fx::ApplyFx;
use crate::support::user;

fn command(key: &str) -> CreateDraft {
    CreateDraft {
        to: vec!["ana@acme.example".to_owned()],
        cc: Vec::new(),
        subject: "Hello from the example team".to_owned(),
        body_md: "Hi **Ana**, a short note.".to_owned(),
        source_ref: None,
        subject_refs: Vec::new(),
        on_behalf_of: None,
        idempotency_key: key.to_owned(),
        reason: None,
        confidence: None,
    }
}

fn service(fx: &ApplyFx) -> std::sync::Arc<dyn OutreachService> {
    wrapt_outreach::service(fx.deps.clone())
}

async fn row(fx: &ApplyFx, key: &str) -> (String, Option<String>, Option<String>, Vec<Uuid>) {
    sqlx::query_as(
        "SELECT status, body_md, proposal_ref, acl_principals FROM outreach.draft WHERE number = $1",
    )
    .bind(key.trim_start_matches("MD-").parse::<i64>().unwrap())
    .fetch_one(fx.fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_agent_draft_is_stored_then_filed_as_one_outbound_proposal() {
    let fx = ApplyFx::new().await;
    let filed = service(&fx)
        .create_draft(&fx.agent_cx(1, 1), command("k1"))
        .await
        .unwrap();
    assert_eq!(filed.status, DraftStatus::Proposed);
    assert!(filed.draft.starts_with("MD-"), "{filed:?}");
    assert_eq!(filed.proposal, "PC-1");
    // The row is proposed, carries the proposal key and still has its body.
    let (status, body, proposal, _) = row(&fx, &filed.draft).await;
    assert_eq!(status, "proposed");
    assert_eq!(body.as_deref(), Some("Hi **Ana**, a short note."));
    assert_eq!(proposal.as_deref(), Some("PC-1"));
    // One proposal: kind, target, payload and the key the draft was stored under.
    let sent = fx.gate.filed();
    assert_eq!(sent.len(), 1);
    let draft = &sent[0];
    assert_eq!(draft.kind, "outreach.send");
    assert_eq!(draft.target_ref.as_ref().unwrap().to_string(), filed.draft);
    assert!(draft.review_required);
    assert_eq!(
        draft.idempotency_key,
        format!("draft:{}:k1", user(1).as_uuid())
    );
    assert_eq!(draft.payload["channel"], "email");
    assert_eq!(draft.payload["to"], serde_json::json!(["ana@acme.example"]));
    assert_eq!(draft.payload["text"], "Hi **Ana**, a short note.");
    assert_eq!(draft.payload["on_behalf_of"], user(1).as_uuid().to_string());
    assert!(draft.payload["source_ref"].is_null());
    // The graph chip follows the status.
    let chip: Option<String> = sqlx::query_scalar(
        "SELECT chip_state FROM graph.entity WHERE prefix = 'MD' AND number = $1",
    )
    .bind(
        filed
            .draft
            .trim_start_matches("MD-")
            .parse::<i64>()
            .unwrap(),
    )
    .fetch_one(fx.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(chip.as_deref(), Some("proposed"));
}

#[tokio::test]
async fn the_mail_source_stays_in_the_payload_and_never_becomes_the_proposal_source() {
    let fx = ApplyFx::new().await;
    let mut c = command("k-src");
    c.source_ref = Some(SourceRef {
        kind: SourceKind::Meeting,
        reference: "M-7".to_owned(),
    });
    c.subject_refs = vec!["P-3".to_owned()];
    let filed = service(&fx)
        .create_draft(&fx.agent_cx(1, 1), c)
        .await
        .unwrap();
    let sent = fx.gate.filed();
    // C8 derives the proposal's provenance from the credential: the draft asserts none.
    assert_eq!(sent[0].source_ref, None);
    assert_eq!(
        sent[0].payload["source_ref"],
        serde_json::json!({"kind": "meeting", "ref": "M-7"})
    );
    assert_eq!(sent[0].payload["subject_refs"], serde_json::json!(["P-3"]));
    let (kind, reference): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT source_kind, source_ref FROM outreach.draft WHERE number = $1")
            .bind(
                filed
                    .draft
                    .trim_start_matches("MD-")
                    .parse::<i64>()
                    .unwrap(),
            )
            .fetch_one(fx.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(kind.as_deref(), Some("meeting"));
    assert_eq!(reference.as_deref(), Some("M-7"));
}

#[tokio::test]
async fn the_same_key_and_message_returns_the_same_draft_and_files_once() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    let first = svc
        .create_draft(&fx.agent_cx(1, 1), command("k2"))
        .await
        .unwrap();
    let again = svc
        .create_draft(&fx.agent_cx(1, 1), command("k2"))
        .await
        .unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.gate.filed().len(), 1);
    let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM outreach.draft")
        .fetch_one(fx.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(drafts, 1);
}

#[tokio::test]
async fn the_same_key_with_another_message_is_a_conflict() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    svc.create_draft(&fx.agent_cx(1, 1), command("k3"))
        .await
        .unwrap();
    let mut other = command("k3");
    other.body_md = "A different note.".to_owned();
    let err = svc
        .create_draft(&fx.agent_cx(1, 1), other)
        .await
        .unwrap_err();
    assert_eq!(err, OutreachError::IdempotencyKeyReused);
    assert_eq!(err.reason(), Some("idempotency_key_reused"));
    assert_eq!(fx.gate.filed().len(), 1);
    // The key is per person: another person's identical key is a different draft.
    svc.create_draft(&fx.agent_cx(2, 9), command("k3"))
        .await
        .unwrap();
    assert_eq!(fx.gate.filed().len(), 2);
}

#[tokio::test]
async fn a_crash_between_the_insert_and_the_submit_is_repaired_by_the_retry() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    fx.gate
        .fail_next(ShellError::Unavailable("review queue".into()));
    let err = svc
        .create_draft(&fx.agent_cx(1, 1), command("k4"))
        .await
        .unwrap_err();
    assert_eq!(err, OutreachError::Unavailable);
    // The draft is stored and waiting.
    let (status, body, proposal): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, body_md, proposal_ref FROM outreach.draft")
            .fetch_one(fx.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "pending_submit");
    assert!(body.is_some());
    assert_eq!(proposal, None);
    // The retry finds the row and files the same proposal key.
    let filed = svc
        .create_draft(&fx.agent_cx(1, 1), command("k4"))
        .await
        .unwrap();
    assert_eq!(filed.status, DraftStatus::Proposed);
    assert_eq!(fx.gate.call_count(), 2);
    assert_eq!(fx.gate.filed().len(), 1);
    let calls = fx.gate.calls.lock().unwrap().clone();
    assert_eq!(calls[0].idempotency_key, calls[1].idempotency_key);
    let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM outreach.draft")
        .fetch_one(fx.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(drafts, 1);
    let (status, _, proposal, _) = row(&fx, &filed.draft).await;
    assert_eq!(
        (status.as_str(), proposal.as_deref()),
        ("proposed", Some("PC-1"))
    );
}

#[tokio::test]
async fn an_agent_may_draft_only_for_its_accountable_person() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    let mut other = command("k5");
    other.on_behalf_of = Some(user(2));
    let err = svc
        .create_draft(&fx.agent_cx(1, 1), other)
        .await
        .unwrap_err();
    assert_eq!(err, OutreachError::Forbidden);
    // Naming itself is fine.
    let mut me = command("k5");
    me.on_behalf_of = Some(user(1));
    svc.create_draft(&fx.agent_cx(1, 1), me).await.unwrap();
    assert_eq!(fx.gate.filed().len(), 1);
    // The platform and a guest never draft.
    let system = fx.system();
    assert_eq!(
        svc.create_draft(&system, command("k6")).await.unwrap_err(),
        OutreachError::Forbidden
    );
}

#[tokio::test]
async fn validation_is_the_same_as_a_send() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    let mut c = command("k7");
    c.to = (0..21).map(|n| format!("p{n}@acme.example")).collect();
    let err = svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap_err();
    let OutreachError::Invalid(problems) = err else {
        panic!("{err:?}");
    };
    assert_eq!(problems[0].code, "too_many_recipients");
    let mut c = command("k7");
    c.subject = "Hi\r\nBcc: x@acme.example".to_owned();
    let OutreachError::Invalid(problems) =
        svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap_err()
    else {
        panic!()
    };
    assert_eq!(problems[0].code, "header_injection");
    let mut c = command("k7");
    c.to = vec!["not-an-address".to_owned()];
    assert!(matches!(
        svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap_err(),
        OutreachError::Invalid(_)
    ));
    assert!(matches!(
        svc.create_draft(&fx.agent_cx(1, 1), command(" "))
            .await
            .unwrap_err(),
        OutreachError::Invalid(_)
    ));
    // Nothing was stored or filed.
    assert_eq!(fx.gate.call_count(), 0);
    let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM outreach.draft")
        .fetch_one(fx.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(drafts, 0);
}

#[tokio::test]
async fn an_unreadable_or_forbidden_source_stores_nothing() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    fx.sources.set("M-9", Err(SourceError::NotFound));
    fx.sources.set("M-10", Err(SourceError::Forbidden));
    let mut c = command("k8");
    c.source_ref = Some(SourceRef {
        kind: SourceKind::Meeting,
        reference: "M-9".to_owned(),
    });
    assert_eq!(
        svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap_err(),
        OutreachError::NotFound
    );
    let mut c = command("k8");
    c.source_ref = Some(SourceRef {
        kind: SourceKind::Meeting,
        reference: "M-10".to_owned(),
    });
    let OutreachError::Invalid(problems) =
        svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap_err()
    else {
        panic!()
    };
    assert_eq!(problems[0].code, "source_forbidden");
    let mut c = command("k8");
    c.subject_refs = vec!["P-5".to_owned()];
    fx.sources.set("P-5", Err(SourceError::NotFound));
    assert_eq!(
        svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap_err(),
        OutreachError::NotFound
    );
    assert_eq!(fx.gate.call_count(), 0);
}

#[tokio::test]
async fn the_acl_is_the_person_the_administrators_and_the_readers_of_the_source() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    // A restricted stand-in entity for the source: persons 2 and 3 may read it.
    let (entity, _) = wrapt_outreach::testkit::drafts::seed(
        fx.fx.test.db(),
        &fx.fx.graph,
        &fx.system(),
        &wrapt_outreach::testkit::drafts::Seed {
            on_behalf_of: user(2).as_uuid(),
            to: &["x@acme.example"],
            subject: "Source",
            body: "b",
            readers: &[user(3).as_uuid()],
        },
    )
    .await
    .unwrap();
    fx.sources.set(
        "C-4",
        Ok(SourceInfo {
            visibility_ref: Some("C-4".to_owned()),
            visibility_entity_id: Some(entity),
            data_classes: vec!["crm.pii".to_owned()],
            campaign_ref: None,
        }),
    );
    let mut c = command("k9");
    c.source_ref = Some(SourceRef {
        kind: SourceKind::CrmCompany,
        reference: "C-4".to_owned(),
    });
    let filed = svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap();
    let (_, _, _, acl) = row(&fx, &filed.draft).await;
    let mut want = vec![
        user(1).as_uuid(),
        user(2).as_uuid(),
        user(3).as_uuid(),
        user(4).as_uuid(),
    ];
    let mut got = acl.clone();
    want.sort();
    got.sort();
    assert_eq!(got, want, "person, admin and the readers of the source");
    // Person 1 and the administrator read it; an unrelated person gets not found.
    assert!(svc.get_draft(&fx.cx(1), &filed.draft).await.is_ok());
    assert!(svc.get_draft(&fx.cx(4), &filed.draft).await.is_ok());
    assert!(svc.get_draft(&fx.cx(3), &filed.draft).await.is_ok());
    // Source access is read now, not copied: once person 3 loses the source, the draft is gone
    // for them (and from their list); the person it is for and the administrator keep it.
    fx.sources
        .set("C-4", Err(wrapt_outreach_api::SourceError::NotFound));
    assert_eq!(
        svc.get_draft(&fx.cx(3), &filed.draft).await.unwrap_err(),
        OutreachError::NotFound
    );
    let listed = svc
        .list_drafts(&fx.cx(3), ListDrafts::default())
        .await
        .unwrap();
    assert!(listed.items.is_empty());
    assert!(svc.get_draft(&fx.cx(1), &filed.draft).await.is_ok());
    assert!(svc.get_draft(&fx.cx(4), &filed.draft).await.is_ok());
    // The graph entity carries the same ACL.
    let principals: Vec<Uuid> = sqlx::query_scalar(
        "SELECT acl_principals FROM graph.entity WHERE prefix = 'MD' AND number = $1",
    )
    .bind(
        filed
            .draft
            .trim_start_matches("MD-")
            .parse::<i64>()
            .unwrap(),
    )
    .fetch_one(fx.fx.test.admin())
    .await
    .map(|p: Vec<Uuid>| p)
    .unwrap();
    let mut principals = principals;
    principals.sort();
    assert_eq!(principals, want);
}

#[tokio::test]
async fn the_body_is_returned_only_while_the_draft_is_proposed() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    let filed = svc
        .create_draft(&fx.agent_cx(1, 1), command("k10"))
        .await
        .unwrap();
    let open = svc.get_draft(&fx.cx(1), &filed.draft).await.unwrap();
    assert_eq!(open.status, DraftStatus::Proposed);
    assert_eq!(open.body_md.as_deref(), Some("Hi **Ana**, a short note."));
    assert_eq!(open.proposal.as_deref(), Some("PC-1"));
    assert_eq!(open.key, filed.draft);
    assert_eq!(open.on_behalf_of.name, "Fictional person");
    // By id as well.
    assert_eq!(
        svc.get_draft(&fx.cx(1), &open.id.to_string())
            .await
            .unwrap(),
        open
    );
    // Closed: no body, even if one were left behind.
    sqlx::query("UPDATE outreach.draft SET status = 'rejected', body_md = NULL")
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    let closed = svc.get_draft(&fx.cx(1), &filed.draft).await.unwrap();
    assert_eq!(closed.status, DraftStatus::Rejected);
    assert_eq!(closed.body_md, None);
}

#[tokio::test]
async fn a_pending_draft_has_no_body_in_a_read_and_the_sweeper_expires_it_after_an_hour() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    fx.gate
        .fail_next(ShellError::Unavailable("review queue".into()));
    svc.create_draft(&fx.agent_cx(1, 1), command("k11"))
        .await
        .unwrap_err();
    let listed = svc
        .list_drafts(&fx.cx(1), ListDrafts::default())
        .await
        .unwrap();
    assert_eq!(listed.items[0].status, DraftStatus::PendingSubmit);
    assert_eq!(listed.items[0].body_md, None);
    // Not yet an hour: nothing expires.
    fx.fx.clock.advance(SignedDuration::from_secs(3000));
    assert_eq!(
        wrapt_outreach::testkit::sweep(fx.deps.clone())
            .await
            .unwrap(),
        0
    );
    fx.fx.clock.advance(SignedDuration::from_secs(700));
    sqlx::query("UPDATE outreach.draft SET created_at = created_at - interval '3700 seconds'")
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        wrapt_outreach::testkit::sweep(fx.deps.clone())
            .await
            .unwrap(),
        1
    );
    let (status, body): (String, Option<String>) =
        sqlx::query_as("SELECT status, body_md FROM outreach.draft")
            .fetch_one(fx.fx.test.admin())
            .await
            .unwrap();
    assert_eq!((status.as_str(), body), ("expired", None));
    let chip: Option<String> =
        sqlx::query_scalar("SELECT chip_state FROM graph.entity WHERE prefix = 'MD'")
            .fetch_one(fx.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(chip.as_deref(), Some("expired"));
    // A retry with the expired key does not revive it.
    assert_eq!(
        svc.create_draft(&fx.agent_cx(1, 1), command("k11"))
            .await
            .unwrap_err(),
        OutreachError::IdempotencyKeyReused
    );
    // A proposed draft is not touched by the sweeper.
    svc.create_draft(&fx.agent_cx(1, 1), command("k12"))
        .await
        .unwrap();
    sqlx::query("UPDATE outreach.draft SET created_at = created_at - interval '2 days' WHERE status = 'proposed'")
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        wrapt_outreach::testkit::sweep(fx.deps.clone())
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn an_agent_lists_only_the_drafts_it_filed_and_a_person_those_she_may_read() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    // Thread 1 and thread 2 of person 1; thread 1 of person 2.
    let a = svc
        .create_draft(&fx.agent_cx(1, 1), command("a"))
        .await
        .unwrap();
    let b = svc
        .create_draft(&fx.agent_cx(1, 2), command("b"))
        .await
        .unwrap();
    let c = svc
        .create_draft(&fx.agent_cx(2, 1), command("a"))
        .await
        .unwrap();
    let keys = |l: &wrapt_outreach_api::OutreachDraftList| {
        let mut k: Vec<String> = l.items.iter().map(|d| d.key.clone()).collect();
        k.sort();
        k
    };
    let sorted = |v: &[&str]| {
        let mut v: Vec<String> = v.iter().map(|s| (*s).to_owned()).collect();
        v.sort();
        v
    };
    let own = svc
        .list_drafts(&fx.agent_cx(1, 1), ListDrafts::default())
        .await
        .unwrap();
    assert_eq!(keys(&own), sorted(&[&a.draft]));
    let own = svc
        .list_drafts(&fx.agent_cx(1, 2), ListDrafts::default())
        .await
        .unwrap();
    assert_eq!(keys(&own), sorted(&[&b.draft]));
    // An agent cannot read another thread's draft by key either.
    assert_eq!(
        svc.get_draft(&fx.agent_cx(1, 1), &b.draft)
            .await
            .unwrap_err(),
        OutreachError::NotFound
    );
    // Person 1 reads both of hers, not person 2's; the administrator reads all three.
    let mine = svc
        .list_drafts(&fx.cx(1), ListDrafts::default())
        .await
        .unwrap();
    assert_eq!(keys(&mine), sorted(&[&a.draft, &b.draft]));
    let all = svc
        .list_drafts(&fx.cx(4), ListDrafts::default())
        .await
        .unwrap();
    assert_eq!(keys(&all), sorted(&[&a.draft, &b.draft, &c.draft]));
    // The status filter and the paging.
    sqlx::query("UPDATE outreach.draft SET status = 'rejected', body_md = NULL WHERE number = $1")
        .bind(a.draft.trim_start_matches("MD-").parse::<i64>().unwrap())
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    let only = svc
        .list_drafts(
            &fx.cx(1),
            ListDrafts {
                status: Some(DraftStatus::Proposed),
                ..ListDrafts::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(keys(&only), sorted(&[&b.draft]));
    let page = svc
        .list_drafts(
            &fx.cx(4),
            ListDrafts {
                limit: Some(2),
                ..ListDrafts::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2);
    let cursor = page.next_cursor.clone().unwrap();
    let rest = svc
        .list_drafts(
            &fx.cx(4),
            ListDrafts {
                limit: Some(2),
                cursor: Some(cursor),
                ..ListDrafts::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.next_cursor, None);
    assert!(matches!(
        svc.list_drafts(
            &fx.cx(1),
            ListDrafts {
                limit: Some(0),
                ..ListDrafts::default()
            }
        )
        .await
        .unwrap_err(),
        OutreachError::Invalid(_)
    ));
}

#[tokio::test]
async fn the_reason_and_confidence_reach_the_reviewer_and_are_checked() {
    let fx = ApplyFx::new().await;
    let svc = service(&fx);
    let mut c = command("k-why");
    c.reason = Some("  Ana asked for pricing.  ".to_owned());
    c.confidence = Some(0.8);
    svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap();
    let sent = fx.gate.filed();
    assert_eq!(
        sent[0].rationale_md.as_deref(),
        Some("Ana asked for pricing.")
    );
    assert_eq!(sent[0].confidence, Some(0.8));
    for (reason, confidence) in [
        (Some(String::new()), None),
        (None, Some(1.5)),
        (None, Some(f64::NAN)),
    ] {
        let mut c = command("k-bad");
        c.reason = reason;
        c.confidence = confidence;
        assert!(matches!(
            svc.create_draft(&fx.agent_cx(1, 1), c).await.unwrap_err(),
            OutreachError::Invalid(_)
        ));
    }
    assert_eq!(fx.gate.filed().len(), 1);
}
