//! The privacy service's own handler (plan D11 "privacy"): an erasure redacts the
//! subject's identifiers in earlier requests' notes, scrubs earlier finished requests, and keeps
//! open requests and consent records.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{World, builder};
use uuid::Uuid;
use wrapt_privacy_api::{
    ConsentDraft, ConsentPurpose, ConsentState, EraseMode, Intake, PrivacyCtx, PrivacyService as _,
    RequestSource, RequestStatus, RequestType, SubjectIdentifiers, SubjectKind,
};

const EMAIL: &str = "rowan.vale@wrapt.example";
const NAME: &str = "Rowan Vale";

fn rowan() -> SubjectIdentifiers {
    let mut ids = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    ids.emails = vec![EMAIL.to_owned()];
    ids.names = vec![NAME.to_owned()];
    ids
}

fn intake(w: &World, request_type: RequestType, ids: SubjectIdentifiers, notes: &str) -> Intake {
    let mut i = w.intake(request_type);
    i.identifiers = ids;
    i.notes = Some(notes.to_owned());
    i.erase_mode = (request_type == RequestType::Erasure).then_some(EraseMode::Delete);
    i.source = RequestSource::Admin;
    i
}

async fn open(w: &World, request_type: RequestType, ids: SubjectIdentifiers, notes: &str) -> Uuid {
    w.privacy
        .intake(&w.admin(), intake(w, request_type, ids, notes))
        .await
        .unwrap()
        .id
}

async fn notes(w: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT notes FROM privacy.request WHERE id = $1")
        .bind(id)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn subject_json(w: &World, request: Uuid) -> (Value, bool) {
    let (value, scrubbed): (Value, Option<wrapt_core::time::Timestamp>) = sqlx::query_as(
        "SELECT s.identifiers, s.scrubbed_at FROM privacy.subject s \
         JOIN privacy.request r ON r.subject_id = s.id WHERE r.id = $1",
    )
    .bind(request)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    (value, scrubbed.is_some())
}

async fn consent(w: &World, subject: &str) {
    w.privacy
        .record_consent(
            &w.admin(),
            ConsentDraft {
                subject_ref: subject.to_owned(),
                purpose: ConsentPurpose::MeetingRecording,
                state: ConsentState::Granted,
                source: "meeting.invite".to_owned(),
                evidence: json!({"invite_id": "inv-1"}),
                recorded_by: Some(support::ADMIN.as_uuid()),
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_erasure_redacts_notes_scrubs_finished_requests_and_keeps_open_ones_and_consent() {
    let w = builder().with_own_entry().build().await;
    consent(&w, EMAIL).await;

    // An access request about Rowan, completed.
    let access = open(
        &w,
        RequestType::Access,
        rowan(),
        "Rowan Vale wrote from rowan.vale@wrapt.example",
    )
    .await;
    w.privacy.verify(&w.admin(), access).await.unwrap();
    w.drain().await;
    assert_eq!(w.status(access).await, "completed");
    let (before, scrubbed) = subject_json(&w, access).await;
    assert!(!scrubbed);
    assert_eq!(before["emails"], json!([EMAIL]));

    // Another request about Rowan that is still open.
    let open_one = open(
        &w,
        RequestType::Rectification,
        rowan(),
        "Rowan Vale wants a correction",
    )
    .await;

    // Someone else, unrelated.
    let mut other = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    other.emails = vec!["morgan.pike@wrapt.example".to_owned()];
    other.names = vec!["Morgan Pike".to_owned()];
    let unrelated = open(&w, RequestType::Access, other, "Morgan Pike asked").await;

    // The erasure of Rowan, with the name and email in its own notes.
    let erasure_notes = "Erase Rowan Vale, rowan.vale@wrapt.example";
    let erasure = open(&w, RequestType::Erasure, rowan(), erasure_notes).await;
    w.privacy.verify(&w.admin(), erasure).await.unwrap();
    w.drain().await;
    assert_eq!(w.status(erasure).await, "completed");

    // The earlier request's notes are redacted and its subject is scrubbed to hashes.
    let redacted = notes(&w, access).await;
    assert!(
        !redacted.contains(EMAIL) && !redacted.contains(NAME),
        "{redacted}"
    );
    assert!(redacted.contains("[erased]"));
    let (after, scrubbed) = subject_json(&w, access).await;
    assert!(scrubbed);
    assert!(after["hashes"].is_array(), "{after}");
    assert!(!after.to_string().contains(EMAIL));

    // The open request keeps its identifiers (its notes are redacted: text is not evidence).
    let (open_subject, scrubbed) = subject_json(&w, open_one).await;
    assert!(!scrubbed);
    assert_eq!(open_subject["emails"], json!([EMAIL]));
    assert_eq!(w.status(open_one).await, "received");
    assert!(!notes(&w, open_one).await.contains(NAME));

    // The erasure's own notes are redacted when it completes (in the transaction that scrubs its
    // subject), not by the handler.
    let own = notes(&w, erasure).await;
    assert!(!own.contains(EMAIL) && !own.contains(NAME), "{own}");
    assert!(own.contains("[erased]"));

    // Another person's request is untouched.
    assert_eq!(notes(&w, unrelated).await, "Morgan Pike asked");
    let (unrelated_subject, scrubbed) = subject_json(&w, unrelated).await;
    assert!(!scrubbed);
    assert_eq!(
        unrelated_subject["emails"],
        json!(["morgan.pike@wrapt.example"])
    );

    // The consent record stays: it is proof of consent.
    assert_eq!(
        w.count(
            "SELECT count(*) FROM privacy.consent WHERE subject_ref = 'rowan.vale@wrapt.example'"
        )
        .await,
        1
    );

    // The task report explains what was kept.
    let report = w.task_report(erasure, "privacy").await;
    let retained = report["erase"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"]["kind"] == "retained")
        .map(|e| e["store"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(retained.contains(&"privacy.consent".to_owned()), "{report}");
    assert!(retained.contains(&"privacy.request".to_owned()), "{report}");
    let detail = w.privacy.get(&w.admin(), erasure).await.unwrap();
    assert_eq!(detail.request.status, RequestStatus::Completed);
}

#[tokio::test]
async fn erasing_twice_finds_nothing_more_to_do() {
    let w = builder().with_own_entry().build().await;
    let access = open(&w, RequestType::Access, rowan(), "Rowan Vale asked").await;
    w.privacy.verify(&w.admin(), access).await.unwrap();
    w.drain().await;

    let handler = w.registry.handler("privacy").unwrap();
    let cx = PrivacyCtx::system("privacy", w.clock.clone(), Default::default(), None);
    let ids = rowan().normalized();
    let first = handler.erase(&cx, &ids, EraseMode::Delete).await.unwrap();
    assert!(first.total_changed() > 0);
    let second = handler.erase(&cx, &ids, EraseMode::Delete).await.unwrap();
    assert_eq!(second.total_changed(), 0, "{second:?}");
    assert!(handler.find(&cx, &ids).await.unwrap().is_empty());
}

#[tokio::test]
async fn find_and_export_cover_earlier_requests_and_consent_but_not_the_current_one() {
    let w = builder().with_own_entry().build().await;
    consent(&w, "Rowan.Vale@wrapt.example").await;
    let first = open(&w, RequestType::Access, rowan(), "Rowan Vale asked once").await;
    let second = open(&w, RequestType::Access, rowan(), "Rowan Vale asked twice").await;

    let handler = w.registry.handler("privacy").unwrap();
    let cx = PrivacyCtx::system("privacy", w.clock.clone(), Default::default(), Some(second));
    let ids = rowan().normalized();
    let found = handler.find(&cx, &ids).await.unwrap();
    let count = |store: &str, relation: &str| {
        found
            .iter()
            .find(|f| f.store == store && f.relation == relation)
            .map_or(0, |f| f.count)
    };
    assert_eq!(count("privacy.request", "subject"), 1);
    assert_eq!(count("privacy.request", "text"), 1);
    assert_eq!(count("privacy.consent", "subject_ref"), 1);

    let bundle = handler.export(&cx, &ids).await.unwrap();
    assert_eq!(bundle.module, "privacy");
    let requests = bundle
        .sections
        .iter()
        .find(|s| s.store == "privacy.request")
        .unwrap();
    assert_eq!(requests.rows.len(), 1);
    assert_eq!(requests.rows[0].data["request_id"], first.to_string());
    // Request ids, types, statuses and dates: no notes, no identifiers.
    assert!(!requests.rows[0].data.to_string().contains("Rowan"));
    assert!(requests.rows[0].acl.is_none());
    let consents = bundle
        .sections
        .iter()
        .find(|s| s.store == "privacy.consent")
        .unwrap();
    assert_eq!(consents.rows.len(), 1);
}

#[tokio::test]
async fn a_non_system_caller_is_refused_and_expire_is_a_no_op() {
    let w = builder().with_own_entry().build().await;
    let handler = w.registry.handler("privacy").unwrap();
    let member = PrivacyCtx {
        ctx: w.member(),
        holds: Default::default(),
        request: None,
    };
    assert_eq!(
        handler.find(&member, &rowan()).await.unwrap_err(),
        wrapt_privacy_api::PrivacyError::Forbidden
    );
    let system = PrivacyCtx::system("privacy", w.clock.clone(), Default::default(), None);
    let cutoffs = wrapt_privacy_api::Cutoffs {
        now: w.now(),
        before: Default::default(),
        holds: Default::default(),
    };
    assert!(
        handler
            .expire(&system, &cutoffs)
            .await
            .unwrap()
            .entries
            .is_empty()
    );
}

#[tokio::test]
async fn hold_and_override_reasons_that_name_the_subject_are_redacted() {
    let w = builder().with_own_entry().build().await;
    let (_, entity_ref) = w.entity().await;
    w.privacy
        .place_hold(
            &w.admin(),
            &entity_ref.to_string(),
            "Dispute with Rowan Vale",
        )
        .await
        .unwrap();
    let handler = w.registry.handler("privacy").unwrap();
    let cx = PrivacyCtx::system("privacy", w.clock.clone(), Default::default(), None);
    let report = handler
        .erase(&cx, &rowan().normalized(), EraseMode::Delete)
        .await
        .unwrap();
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.store == "privacy.legal_hold" && e.count == 1)
    );
    let reason: String = sqlx::query_scalar("SELECT reason FROM privacy.legal_hold")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(reason, "Dispute with [erased]");
}

#[tokio::test]
async fn completing_an_erasure_redacts_its_own_notes_and_outcome() {
    let w = builder().with_own_entry().build().await;
    let erasure = open(
        &w,
        RequestType::Erasure,
        rowan(),
        "Erase Rowan Vale, rowan.vale@wrapt.example",
    )
    .await;
    w.privacy.verify(&w.admin(), erasure).await.unwrap();
    w.drain().await;
    assert_eq!(w.status(erasure).await, "completed");
    let own = notes(&w, erasure).await;
    assert_eq!(own, "Erase [erased], [erased]");
    let outcome: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM privacy.request WHERE id = $1")
            .bind(erasure)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(outcome.is_none());
}
