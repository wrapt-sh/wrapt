//! Intake (plan D12): validation of the raw input, the stored request, its deadline, the event
//! and the audit row; who may call it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use rstest::rstest;
use support::builder;
use wrapt_privacy::PrivacyAdminError;
use wrapt_privacy_api::{
    EraseMode, Intake, Phase, RequestSource, RequestStatus, RequestType, SubjectKind,
};

async fn world() -> support::World {
    let (b, _) = builder().module("alpha", Phase::Source);
    b.build().await
}

fn pointer(e: &PrivacyAdminError) -> String {
    match e {
        PrivacyAdminError::Invalid { pointer, .. } => pointer.clone(),
        other => panic!("not an invalid error: {other:?}"),
    }
}

#[tokio::test]
async fn intake_stores_a_received_request_due_in_thirty_days() {
    let w = world().await;
    let request = w.open(RequestType::Access).await;
    assert_eq!(request.status, RequestStatus::Received);
    assert_eq!(request.request_type, RequestType::Access);
    assert_eq!(request.erase_mode, None);
    assert_eq!(request.subject_kind, SubjectKind::ExternalPerson);
    assert_eq!(request.source, RequestSource::Admin);
    assert_eq!(request.received_at, w.now());
    let thirty_days = jiff::SignedDuration::from_hours(24 * 30);
    assert_eq!(
        request.due_at.as_jiff(),
        w.now().as_jiff().checked_add(thirty_days).unwrap()
    );
    assert_eq!(request.created_by, support::ADMIN.as_uuid());
    assert_eq!(request.notes.as_deref(), Some("Asked by email"));
}

#[tokio::test]
async fn intake_stores_the_normalized_identifiers_and_a_past_received_at() {
    let w = world().await;
    let mut intake = w.intake(RequestType::Access);
    let three_days_ago = jiff::SignedDuration::from_hours(72);
    let received = wrapt_core::time::Timestamp::from_jiff(
        w.now().as_jiff().checked_sub(three_days_ago).unwrap(),
    );
    intake.received_at = Some(received);
    let request = w.privacy.intake(&w.admin(), intake).await.unwrap();
    assert_eq!(request.received_at, received);
    assert_eq!(
        request.due_at.as_jiff(),
        received
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(24 * 30))
            .unwrap()
    );
    let detail = w.privacy.get(&w.admin(), request.id).await.unwrap();
    let ids = detail.identifiers.unwrap();
    assert_eq!(ids.emails, vec!["rowan.vale@wrapt.example"]);
    assert_eq!(ids.handles, vec!["@rowan"]);
    assert!(!detail.scrubbed);
}

#[tokio::test]
async fn intake_emits_the_opened_event_and_audits_a_domain_write() {
    let w = world().await;
    let request = w.open(RequestType::Erasure).await;
    let events = w.events_of("privacy.request.opened").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["request_id"], request.id.to_string());
    assert_eq!(events[0]["request_type"], "erasure");
    let text = events[0].to_string();
    assert!(
        !text.to_lowercase().contains("rowan"),
        "no identifiers in events: {text}"
    );
    assert_eq!(
        w.audit_actions("privacy.request.intake").await,
        vec![(
            "domain_write".to_owned(),
            "privacy.request.intake".to_owned()
        )]
    );
}

#[tokio::test]
async fn erasure_needs_a_mode_and_the_others_refuse_one() {
    let w = world().await;
    let mut no_mode = w.intake(RequestType::Erasure);
    no_mode.erase_mode = None;
    let e = w.privacy.intake(&w.admin(), no_mode).await.unwrap_err();
    assert_eq!(pointer(&e), "/erase_mode");
    for t in [
        RequestType::Access,
        RequestType::Rectification,
        RequestType::Restriction,
        RequestType::Objection,
    ] {
        let mut with_mode = w.intake(t);
        with_mode.erase_mode = Some(EraseMode::Pseudonymize);
        let e = w.privacy.intake(&w.admin(), with_mode).await.unwrap_err();
        assert_eq!(pointer(&e), "/erase_mode", "{t:?}");
    }
}

#[rstest]
#[case::no_identifier(|i: &mut Intake| {
    i.identifiers.emails.clear();
    i.identifiers.names.clear();
    i.identifiers.handles.clear();
}, "/identifiers")]
#[case::blank_identifiers(|i: &mut Intake| {
    i.identifiers.emails = vec!["  ".into()];
    i.identifiers.names = vec![String::new()];
    i.identifiers.handles.clear();
}, "/identifiers")]
#[case::short_name(|i: &mut Intake| i.identifiers.names = vec!["Ro".into()], "/identifiers/names")]
#[case::handle_without_at(|i: &mut Intake| i.identifiers.handles = vec!["rowan".into()], "/identifiers/handles")]
#[case::bare_at(|i: &mut Intake| i.identifiers.handles = vec!["@".into()], "/identifiers/handles")]
#[case::email_without_at(|i: &mut Intake| i.identifiers.emails = vec!["rowan".into()], "/identifiers/emails")]
#[case::restore_source(|i: &mut Intake| i.source = RequestSource::Restore, "/source")]
#[tokio::test]
async fn intake_refuses(#[case] change: fn(&mut Intake), #[case] want: &str) {
    let w = world().await;
    let mut intake = w.intake(RequestType::Access);
    change(&mut intake);
    let e = w.privacy.intake(&w.admin(), intake).await.unwrap_err();
    assert_eq!(pointer(&e), want, "{e:?}");
    assert_eq!(w.count("SELECT count(*) FROM privacy.request").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM privacy.subject").await, 0);
}

#[tokio::test]
async fn intake_refuses_a_received_at_in_the_future() {
    let w = world().await;
    let mut intake = w.intake(RequestType::Access);
    intake.received_at = Some(wrapt_core::time::Timestamp::from_jiff(
        w.now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(60))
            .unwrap(),
    ));
    let e = w.privacy.intake(&w.admin(), intake).await.unwrap_err();
    assert_eq!(pointer(&e), "/received_at");
}

#[tokio::test]
async fn names_and_handles_are_checked_before_normalization() {
    // `normalized()` would add the missing `@`; the raw input is what is validated.
    let w = world().await;
    let mut intake = w.intake(RequestType::Access);
    intake.identifiers.handles = vec!["rowan".into()];
    assert!(w.privacy.intake(&w.admin(), intake).await.is_err());
}

#[tokio::test]
async fn only_admins_log_requests() {
    let w = world().await;
    for cx in [w.member(), w.guest(), w.agent()] {
        let e = w
            .privacy
            .intake(&cx, w.intake(RequestType::Access))
            .await
            .unwrap_err();
        assert_eq!(e, PrivacyAdminError::Forbidden);
    }
    assert_eq!(w.count("SELECT count(*) FROM privacy.request").await, 0);
    // Intake needs no step-up.
    assert!(
        w.privacy
            .intake(&w.admin_stale(), w.intake(RequestType::Access))
            .await
            .is_ok()
    );
}
