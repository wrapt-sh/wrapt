//! `PrivacyService` as other modules use it: tombstone checks, hold checks and consent records.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::builder;
use uuid::Uuid;
use wrapt_privacy_api::{
    ConsentDraft, ConsentPurpose, ConsentState, IdentifierKind, Phase, PrivacyError,
    PrivacyService, RequestType,
};

async fn world() -> support::World {
    let (b, _) = builder().module("alpha", Phase::Source);
    b.build().await
}

fn draft(subject: &str, state: ConsentState) -> ConsentDraft {
    ConsentDraft {
        subject_ref: subject.to_owned(),
        purpose: ConsentPurpose::MeetingRecording,
        state,
        source: "meeting.invite".to_owned(),
        evidence: json!({"invite_id": "inv-1"}),
        recorded_by: Some(support::ADMIN.as_uuid()),
        idempotency_key: None,
    }
}

#[tokio::test]
async fn is_tombstoned_normalizes_and_separates_kinds() {
    let w = world().await;
    w.verified(RequestType::Erasure).await;
    let cx = w.member();
    for spelling in [
        "rowan.vale@wrapt.example",
        "  Rowan.Vale@Wrapt.Example ",
        "ROWAN.VALE@WRAPT.EXAMPLE",
    ] {
        assert!(
            w.privacy
                .is_tombstoned(&cx, IdentifierKind::Email, spelling)
                .await
                .unwrap(),
            "{spelling}"
        );
    }
    assert!(
        !w.privacy
            .is_tombstoned(&cx, IdentifierKind::Email, "maya.lind@wrapt.example")
            .await
            .unwrap()
    );
    assert!(
        !w.privacy
            .is_tombstoned(&cx, IdentifierKind::PersonRef, "rowan.vale@wrapt.example")
            .await
            .unwrap(),
        "the kind is part of the hash"
    );
}

#[tokio::test]
async fn tombstones_hold_hashes_not_identifiers() {
    let w = world().await;
    w.verified(RequestType::Erasure).await;
    let text: String =
        sqlx::query_scalar("SELECT string_agg(t::text, ' ') FROM privacy.tombstone t")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(!text.to_lowercase().contains("rowan"));
}

#[tokio::test]
async fn consent_records_are_stored_listed_newest_first_and_normalized() {
    let w = world().await;
    let first = w
        .privacy
        .record_consent(
            &w.admin(),
            draft("Rowan.Vale@Wrapt.example", ConsentState::NoticeGiven),
        )
        .await
        .unwrap();
    w.advance_secs(60);
    let second = w
        .privacy
        .record_consent(
            &w.system(),
            draft("rowan.vale@wrapt.example", ConsentState::Granted),
        )
        .await
        .unwrap();
    let list = w
        .privacy
        .consents(&w.admin(), " rowan.vale@wrapt.example")
        .await
        .unwrap();
    assert_eq!(
        list.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![second, first]
    );
    assert_eq!(list[0].state, ConsentState::Granted);
    assert_eq!(list[0].purpose, ConsentPurpose::MeetingRecording);
    assert_eq!(list[0].evidence, json!({"invite_id": "inv-1"}));
    assert_eq!(list[0].recorded_by, Some(support::ADMIN.as_uuid()));
    assert!(
        w.privacy
            .consents(&w.admin(), "someone.else@wrapt.example")
            .await
            .unwrap()
            .is_empty()
    );

    let mut no_evidence = draft("P-12", ConsentState::Withdrawn);
    no_evidence.evidence = serde_json::Value::Null;
    w.privacy
        .record_consent(&w.system(), no_evidence)
        .await
        .unwrap();
    assert_eq!(
        w.privacy.consents(&w.system(), "P-12").await.unwrap()[0].evidence,
        json!({})
    );
}

#[tokio::test]
async fn consent_is_for_the_system_and_admins_only_and_validates_input() {
    let w = world().await;
    for cx in [w.member(), w.guest(), w.agent()] {
        assert_eq!(
            w.privacy
                .record_consent(&cx, draft("x@wrapt.example", ConsentState::Granted))
                .await
                .unwrap_err(),
            PrivacyError::Forbidden
        );
        assert_eq!(
            w.privacy
                .consents(&cx, "x@wrapt.example")
                .await
                .unwrap_err(),
            PrivacyError::Forbidden
        );
    }
    assert!(matches!(
        w.privacy
            .record_consent(&w.admin(), draft("  ", ConsentState::Granted))
            .await
            .unwrap_err(),
        PrivacyError::Invalid(_)
    ));
    let mut no_source = draft("x@wrapt.example", ConsentState::Granted);
    no_source.source = " ".to_owned();
    assert!(matches!(
        w.privacy
            .record_consent(&w.admin(), no_source)
            .await
            .unwrap_err(),
        PrivacyError::Invalid(_)
    ));
    assert_eq!(w.count("SELECT count(*) FROM privacy.consent").await, 0);
}

#[tokio::test]
async fn held_filters_to_entities_under_hold() {
    let w = world().await;
    let (a, a_ref) = w.entity().await;
    let (b, _) = w.entity().await;
    w.privacy
        .place_hold(&w.admin(), &a_ref.to_string(), "Fictional dispute")
        .await
        .unwrap();
    let held = w
        .privacy
        .held(&w.member(), &[b, a, Uuid::now_v7()])
        .await
        .unwrap();
    assert_eq!(held, vec![a]);
    assert!(w.privacy.held(&w.member(), &[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn record_consent_with_same_idempotency_key_returns_existing_row() {
    let w = world().await;
    let mut first = draft("rowan.vale@wrapt.example", ConsentState::NoticeGiven);
    first.idempotency_key = Some("meetings:recording:r1:rowan.vale@wrapt.example".to_owned());
    let a = w
        .privacy
        .record_consent(&w.system(), first.clone())
        .await
        .unwrap();
    w.advance_secs(60);
    let b = w.privacy.record_consent(&w.system(), first).await.unwrap();
    assert_eq!(a, b);
    assert_eq!(w.count("SELECT count(*) FROM privacy.consent").await, 1);
    // Another key, and no key, each write a row of their own.
    let mut other = draft("rowan.vale@wrapt.example", ConsentState::NoticeGiven);
    other.idempotency_key = Some("meetings:recording:r2:rowan.vale@wrapt.example".to_owned());
    let c = w.privacy.record_consent(&w.system(), other).await.unwrap();
    assert_ne!(a, c);
    let plain = draft("rowan.vale@wrapt.example", ConsentState::NoticeGiven);
    w.privacy
        .record_consent(&w.system(), plain.clone())
        .await
        .unwrap();
    w.privacy.record_consent(&w.system(), plain).await.unwrap();
    assert_eq!(w.count("SELECT count(*) FROM privacy.consent").await, 4);
}

#[tokio::test]
async fn concurrent_same_key_inserts_one_row() {
    let w = world().await;
    let mut d = draft("rowan.vale@wrapt.example", ConsentState::NoticeGiven);
    d.idempotency_key = Some("meetings:recording:r1:rowan.vale@wrapt.example".to_owned());
    let cx = w.system();
    let (a, b, c, e) = tokio::join!(
        w.privacy.record_consent(&cx, d.clone()),
        w.privacy.record_consent(&cx, d.clone()),
        w.privacy.record_consent(&cx, d.clone()),
        w.privacy.record_consent(&cx, d.clone()),
    );
    let ids: Vec<Uuid> = [a, b, c, e].into_iter().map(|r| r.unwrap()).collect();
    assert!(ids.windows(2).all(|p| p[0] == p[1]));
    assert_eq!(w.count("SELECT count(*) FROM privacy.consent").await, 1);
}
