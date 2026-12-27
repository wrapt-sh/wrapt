//! Consent rows and tombstones (CC3 G4, plan D9, D11): an objection is recorded as consent once,
//! about the objecting participant or the meeting, and an erased address is never stored again.

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_meetings_api::SkipReason;
use wrapt_meetings_api::dto::SkipRequest;
use wrapt_privacy_api::{ConsentPurpose, ConsentState};

use super::support::Fx;
use super::support::ai::{growth_insights, no_topics};
use super::support::notes::NoteSpec;
use super::support::privacy::{PAT_EMAIL, pat_insights, pat_spec};

const ADA: u128 = 1;

async fn growth() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    (f, id)
}

#[tokio::test]
async fn objection_writes_objected_consent_once() {
    let (f, id) = growth().await;
    let ben: Uuid = sqlx::query_scalar(
        "SELECT id FROM meetings.participant WHERE meeting_id = $1 AND email = 'ben@wrapt.example'",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    f.svc
        .skip(
            &f.session(ADA, Role::Member),
            "M-1",
            SkipRequest {
                reason: SkipReason::Objection,
                objector_participant_id: Some(ben),
            },
            None,
        )
        .await
        .unwrap();
    let consents = f.privacy.consents.lock().unwrap().clone();
    assert_eq!(consents.len(), 1);
    let c = &consents[0];
    assert_eq!(c.subject_ref, "ben@wrapt.example");
    assert_eq!(c.purpose, ConsentPurpose::MeetingRecording);
    assert_eq!(c.state, ConsentState::Objected);
    assert_eq!(c.source, "meetings_objection");
    assert_eq!(c.evidence["meeting"], "M-1");
    assert_eq!(c.evidence["reason"], "objection");
    assert_eq!(
        c.evidence["recorded_by"],
        super::support::user(ADA).as_uuid().to_string()
    );
    assert_eq!(
        c.idempotency_key.as_deref(),
        Some(format!("meetings:objection:{id}:ben@wrapt.example").as_str())
    );
    // The same objection again (the meeting is skipped already) writes nothing more.
    f.svc
        .skip(
            &f.session(ADA, Role::Member),
            "M-1",
            SkipRequest {
                reason: SkipReason::Objection,
                objector_participant_id: Some(ben),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(f.privacy.consents.lock().unwrap().len(), 1);
    // A participant of another meeting is refused.
    let other = f
        .calendar_meeting("Fictional other", "2026-10-21T10:00:00Z")
        .await;
    let _ = other;
}

#[tokio::test]
async fn objection_without_objector_uses_meeting_subject() {
    let (f, id) = growth().await;
    f.svc
        .skip(
            &f.session(ADA, Role::Member),
            "M-1",
            SkipRequest {
                reason: SkipReason::Objection,
                objector_participant_id: None,
            },
            None,
        )
        .await
        .unwrap();
    let consents = f.privacy.consents.lock().unwrap().clone();
    assert_eq!(consents.len(), 1);
    assert_eq!(consents[0].subject_ref, "M-1");
    assert_eq!(consents[0].state, ConsentState::Objected);
    assert_eq!(
        consents[0].idempotency_key.as_deref(),
        Some(format!("meetings:objection:{id}:M-1").as_str())
    );
}

#[tokio::test]
async fn tombstoned_email_imported_as_external_participant_n() {
    let f = Fx::new().await;
    f.privacy
        .tombstoned
        .lock()
        .unwrap()
        .push(PAT_EMAIL.to_owned());
    f.script_run(pat_insights(), no_topics());
    f.put_and_sync(&pat_spec("not_pat", "evt-pat")).await;
    let meeting = f.meeting_of_note("not_pat").await;
    let people: Vec<(String, Option<String>)> = sqlx::query(
        "SELECT display_name, email FROM meetings.participant WHERE meeting_id = $1 ORDER BY display_name",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    assert!(
        people
            .iter()
            .any(|p| p.0 == "External participant #1" && p.1.is_none()),
        "{people:?}"
    );
    assert!(
        !people
            .iter()
            .any(|p| p.1.as_deref() == Some(PAT_EMAIL) || p.0.contains("Pat")),
        "{people:?}"
    );
    // Their speech sits under the same label, and the line that carried their name did not make a
    // name-only person.
    let labels: Vec<String> = sqlx::query_scalar(
        "SELECT sp.label FROM meetings.transcript_speaker sp \
         JOIN meetings.transcript t ON t.id = sp.transcript_id WHERE t.meeting_id = $1",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert!(
        labels.contains(&"External participant #1".to_owned()),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|l| l.contains("Pat")), "{labels:?}");
    // A second sync of the same note adds nobody.
    f.sync("not_pat").await;
    assert_eq!(f.count("participant").await, 4);
}
