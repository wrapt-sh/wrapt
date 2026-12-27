//! G3.15 and 13: recipient/requester relations and transactional privacy operations, on the
//! C15 trait (ADR-0019, SV7 G3).
#![allow(clippy::unwrap_used)]
use crate::g3;

use std::collections::{BTreeMap, BTreeSet};

use g3::*;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_mail::{MailPrivacy, privacy_entry, testing::ScriptedTransport};
use wrapt_mail_api::{EmailSender, Mailbox, codes};
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::user_ctx;

fn pcx(e: &Env) -> PrivacyCtx {
    PrivacyCtx::system("mail", e.clock.clone(), LegalHolds::empty(), None)
}

fn cutoffs(e: &Env, rule: Option<(&str, wrapt_core::time::Timestamp)>) -> Cutoffs {
    Cutoffs {
        now: now(e),
        before: rule
            .into_iter()
            .map(|(k, t)| (k.to_owned(), t))
            .collect::<BTreeMap<_, _>>(),
        holds: LegalHolds::empty(),
    }
}

async fn related(e: &Env) -> [wrapt_mail_api::EmailId; 3] {
    let received_and_requested = e.mail.enqueue(&e.cx, message("both")).await.unwrap().id;
    let mut other = message("requested");
    other.to = Mailbox::new("leo@wrapt.example", None).unwrap();
    let requested = e.mail.enqueue(&e.cx, other).await.unwrap().id;
    let received = e
        .mail
        .enqueue(&user_ctx(e.clock.clone()), message("received"))
        .await
        .unwrap()
        .id;
    [received_and_requested, requested, received]
}

fn subject(e: &Env) -> SubjectIdentifiers {
    let mut ids = SubjectIdentifiers::new(SubjectKind::Staff);
    ids.emails = vec!["MAYA@WRAPT.EXAMPLE".to_owned()];
    ids.user_ids = vec![e.cx.actor().user_id().as_uuid()];
    ids
}

fn handler(e: &Env) -> MailPrivacy {
    MailPrivacy::new(e.db.clone(), e.clock.clone())
}

fn changed(report: &wrapt_privacy_api::EraseReport, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .filter(|entry| &entry.action == action)
        .map(|entry| entry.count)
        .sum()
}

#[tokio::test]
async fn find_counts_both_relations_case_insensitively_and_export_hides_other_recipients() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let [both, requested, received] = related(&e).await;
    let privacy = handler(&e);
    let subject = subject(&e);
    let found = privacy.find(&pcx(&e), &subject).await.unwrap();
    let by = |relation: &str| {
        found
            .iter()
            .find(|f| f.relation == relation)
            .map_or(0, |f| f.count)
    };
    assert_eq!((by("recipient"), by("requester")), (2, 2));
    assert!(found.iter().all(|f| f.store == "mail.message"));
    let bundle = privacy.export(&pcx(&e), &subject).await.unwrap();
    assert_eq!(bundle.module, "mail");
    assert_eq!(bundle.row_count(), 3);
    let rows = &bundle.sections[0].rows;
    assert!(rows.iter().all(|r| r.acl.is_none()));
    let find = |id: wrapt_mail_api::EmailId| {
        rows.iter()
            .find(|r| r.data["id"] == id.as_uuid().to_string())
            .unwrap()
    };
    for id in [both, received] {
        let row = find(id);
        assert_eq!(row.data["relation"], "recipient");
        assert_eq!(row.data["recipient"], "maya@wrapt.example");
    }
    let row = find(requested);
    assert_eq!(row.data["relation"], "requester");
    assert!(row.data["recipient"].is_null());
    assert!(!format!("{bundle:?}").contains("leo@"));
    let empty = privacy
        .export(&pcx(&e), &SubjectIdentifiers::new(SubjectKind::Staff))
        .await
        .unwrap();
    assert_eq!(empty.row_count(), 0);
}

#[tokio::test]
async fn delete_removes_received_mail_and_pseudonymizes_requester_on_shared_rows() {
    let transport = Arc::new(ScriptedTransport::new(vec![]));
    let e = env(transport.clone()).await;
    let [_, requested, _] = related(&e).await;
    let privacy = handler(&e);
    let report = privacy
        .erase(&pcx(&e), &subject(&e), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(
        (
            changed(&report, &EraseAction::Deleted),
            changed(&report, &EraseAction::Pseudonymized)
        ),
        (2, 1)
    );
    assert_eq!(count(&e.test).await, 1);
    let row = row(&e.test, requested).await;
    assert_eq!(
        (row.requester_kind.as_str(), row.requester),
        ("erased", Uuid::nil())
    );
    assert_eq!(row.recipient, "leo@wrapt.example");
    assert_eq!(row.status, "pending");
    // Deleted messages' already-queued jobs complete without calling the transport.
    drain(&e).await;
    assert_eq!(transport.calls(), 1);
    assert_eq!(transport.sent(), vec![requested]);
    assert!(
        privacy
            .find(&pcx(&e), &subject(&e))
            .await
            .unwrap()
            .is_empty()
    );
    // A re-run finds nothing left to do.
    let again = privacy
        .erase(&pcx(&e), &subject(&e), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0);
}

#[tokio::test]
async fn requester_who_never_received_mail_is_removed_from_every_row() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let mut input = message("requester.only");
    input.to = Mailbox::new("leo@wrapt.example", None).unwrap();
    let id = e.mail.enqueue(&e.cx, input).await.unwrap().id;
    let privacy = handler(&e);
    let mut ids = SubjectIdentifiers::new(SubjectKind::Staff);
    ids.emails = vec!["nora@wrapt.example".to_owned()];
    ids.user_ids = vec![e.cx.actor().user_id().as_uuid()];
    let report = privacy
        .erase(&pcx(&e), &ids, EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(
        (
            changed(&report, &EraseAction::Deleted),
            changed(&report, &EraseAction::Pseudonymized)
        ),
        (0, 1)
    );
    assert_eq!(row(&e.test, id).await.requester, Uuid::nil());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM mail.message WHERE requested_by_user_id = $1")
            .bind(e.cx.actor().user_id().as_uuid())
            .fetch_one(e.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn pseudonymize_clears_content_fails_pending_rows_and_never_sends_to_the_pseudonym() {
    let transport = Arc::new(ScriptedTransport::new(vec![]));
    let e = env(transport.clone()).await;
    let [both, requested, received] = related(&e).await;
    let privacy = handler(&e);
    let report = privacy
        .erase(&pcx(&e), &subject(&e), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        (
            changed(&report, &EraseAction::Deleted),
            changed(&report, &EraseAction::Pseudonymized)
        ),
        (0, 3)
    );
    for id in [both, received] {
        let row = row(&e.test, id).await;
        assert_eq!(row.recipient, format!("erased+{id}@erased.invalid"));
        assert!(row.name.is_none());
        assert_eq!(
            (row.status.as_str(), row.error.as_deref()),
            ("failed", Some(codes::ERASED))
        );
        assert_cleared(&row);
    }
    for id in [both, requested] {
        let row = row(&e.test, id).await;
        assert_eq!(
            (row.requester_kind.as_str(), row.requester),
            ("erased", Uuid::nil())
        );
    }
    drain(&e).await;
    assert_eq!(transport.sent(), vec![requested]);
    let again = privacy
        .erase(&pcx(&e), &subject(&e), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0);
}

#[tokio::test]
async fn expire_acts_only_with_a_cutoff_for_the_mail_message_rule() {
    let e = env(Arc::new(ScriptedTransport::new(vec![accepted()]))).await;
    let id = e.mail.send(&e.cx, message("final")).await.unwrap().id;
    let privacy = handler(&e);
    privacy
        .erase(&pcx(&e), &subject(&e), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(row(&e.test, id).await.status, "sent");
    // The rule is a module job, not a sweeper rule: no cutoff, no work.
    let none = privacy.expire(&pcx(&e), &cutoffs(&e, None)).await.unwrap();
    assert_eq!(none.total_deleted(), 0);
    let at_now = cutoffs(&e, Some(("mail.message", now(&e))));
    assert_eq!(
        privacy
            .expire(&pcx(&e), &at_now)
            .await
            .unwrap()
            .total_deleted(),
        0
    );
    let later = cutoffs(&e, Some(("mail.message", plus(now(&e), 1))));
    assert_eq!(
        privacy
            .expire(&pcx(&e), &later)
            .await
            .unwrap()
            .total_deleted(),
        1
    );
}

#[tokio::test]
async fn privacy_methods_refuse_non_system_callers_before_any_work() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let privacy = handler(&e);
    let member = PrivacyCtx {
        ctx: user_ctx(e.clock.clone()),
        holds: LegalHolds::empty(),
        request: None,
    };
    let subject = subject(&e);
    assert_eq!(
        privacy.find(&member, &subject).await,
        Err(PrivacyError::Forbidden)
    );
    assert_eq!(
        privacy.export(&member, &subject).await.err(),
        Some(PrivacyError::Forbidden)
    );
    for mode in [EraseMode::Delete, EraseMode::Pseudonymize] {
        assert_eq!(
            privacy.erase(&member, &subject, mode).await.err(),
            Some(PrivacyError::Forbidden)
        );
    }
    assert_eq!(
        privacy.expire(&member, &cutoffs(&e, None)).await.err(),
        Some(PrivacyError::Forbidden)
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_of_the_mail_schema() {
    let e = env(Arc::new(ScriptedTransport::new(vec![]))).await;
    let entry = privacy_entry(Arc::new(handler(&e)));
    assert_eq!(entry.module, "mail");
    let listed: BTreeSet<String> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter())
        .chain(entry.not_personal.iter())
        .map(|s| (*s).to_owned())
        .collect();
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT 'mail.' || table_name FROM information_schema.tables WHERE table_schema = 'mail' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(e.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(listed, tables);
    let rule = entry
        .retention
        .iter()
        .find(|r| r.key == "mail.message")
        .unwrap();
    assert!(rule.hold_exempt_reason.is_some());
}
