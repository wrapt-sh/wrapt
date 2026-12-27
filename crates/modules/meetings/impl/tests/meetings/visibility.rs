//! Changing visibility (CC2a G5.2, plan D11): only the meeting owner, in one transaction with the
//! graph ACL, the derived tasks narrowed through C1, `acl_changed` emitted and an audit entry.

use serde_json::Value;
use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings_api::dto::PatchMeeting;
use wrapt_meetings_api::{MeetingVisibility, MeetingsError};

use super::support::ai::growth_insights;
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;
const DEV: u128 = 4;
const CLASS: &[DataClass] = &[DataClass::RecordingsPrivate];

fn to(visibility: MeetingVisibility) -> PatchMeeting {
    PatchMeeting {
        visibility: Some(visibility),
        ..PatchMeeting::default()
    }
}

async fn processed() -> Fx {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f
}

async fn version(f: &Fx) -> wrapt_core::Version {
    f.svc
        .get(&f.session(ADA, Role::Member), "M-1")
        .await
        .unwrap()
        .row
        .version
}

#[tokio::test]
async fn only_the_meeting_owner_changes_visibility() {
    let f = processed().await;
    let ben = f.session(BEN, Role::Member);
    let err = f
        .svc
        .update_meeting(&ben, "M-1", to(MeetingVisibility::Private), None)
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::Forbidden);
    // An admin who is not the owner may not either.
    let admin = f.session(DEV, Role::Admin);
    let err = f
        .svc
        .update_meeting(&admin, "M-1", to(MeetingVisibility::Private), None)
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::Forbidden);
    let row = f.meeting(f.meeting_of_note("not_aaa").await).await;
    assert_eq!(sqlx::Row::get::<String, _>(&row, "privacy"), "standard");
}

#[tokio::test]
async fn to_private_restricts_the_meeting_and_its_tasks_emits_acl_changed_and_audits() {
    let f = processed().await;
    let id = f.meeting_of_note("not_aaa").await;
    let tasks_made = f.tasks.tasks();
    assert_eq!(tasks_made, 2);
    let before = version(&f).await;
    let detail = f
        .svc
        .update_meeting(
            &f.session(ADA, Role::Member),
            "M-1",
            to(MeetingVisibility::Private),
            Some(before),
        )
        .await
        .unwrap();
    assert!(detail.row.private);
    assert_eq!(detail.row.version.get(), before.get() + 1);

    // The row and the graph entity carry the one ACL.
    let row = f.meeting(id).await;
    use sqlx::Row;
    assert_eq!(row.get::<String, _>("privacy"), "private");
    assert!(row.get::<bool, _>("privacy_manual"));
    assert_eq!(row.get::<String, _>("visibility"), "restricted");
    assert_eq!(
        row.get::<Option<String>, _>("data_class").as_deref(),
        Some("recordings.private")
    );
    assert_eq!(row.get::<String, _>("insights_state"), "done");
    let (visibility, principals, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert_eq!(class.as_deref(), Some("recordings.private"));
    let mut expected = vec![user(1).as_uuid(), user(2).as_uuid(), user(3).as_uuid()];
    expected.sort_unstable();
    assert_eq!(principals, expected);

    // Derived tasks are narrowed to the participants with the class and lose their excerpt;
    // their action items keep their state.
    let narrowed = f.tasks.visibility.lock().unwrap().clone();
    assert_eq!(narrowed.len(), 2);
    for call in &narrowed {
        assert_eq!(call.input.data_class.as_deref(), Some("recordings.private"));
        assert_eq!(call.input.principals.len(), 3);
    }
    assert_eq!(f.tasks.cleared.lock().unwrap().len(), 2);
    assert_eq!(
        f.actions(id)
            .await
            .iter()
            .map(|a| a.1.as_str())
            .collect::<Vec<_>>(),
        ["suggested", "suggested"]
    );

    // acl_changed, with a restricted snapshot and no title.
    let rows = f.outbox_rows("meetings.meeting.acl_changed").await;
    assert_eq!(rows.len(), 1);
    let payload: Value = rows[0].get("payload");
    assert_eq!(payload["from"], "standard");
    assert_eq!(payload["to"], "private");
    assert_eq!(payload["changed_by"], user(ADA).as_uuid().to_string());
    assert!(payload.get("title").is_none(), "{payload}");
    assert_eq!(rows[0].get::<Value, _>("acl")["visibility"], "restricted");

    // The audit entry names the change, not content.
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'meetings.visibility_changed' \
         AND subject_ref = 'M-1'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);

    // Who can read it now.
    for (who, cx, allowed) in [
        (
            "Dev with the class",
            f.session_with(DEV, Role::Member, CLASS),
            false,
        ),
        ("Ben without the class", f.session(BEN, Role::Member), false),
        (
            "Ben with the class",
            f.session_with(BEN, Role::Member, CLASS),
            true,
        ),
    ] {
        assert_eq!(f.svc.get(&cx, "M-1").await.is_ok(), allowed, "{who}");
    }
}

#[tokio::test]
async fn the_owner_can_take_a_meeting_back_to_standard() {
    let f = processed().await;
    let id = f.meeting_of_note("not_aaa").await;
    let ada = f.session(ADA, Role::Member);
    f.svc
        .update_meeting(&ada, "M-1", to(MeetingVisibility::Private), None)
        .await
        .unwrap();
    let detail = f
        .svc
        .update_meeting(
            &f.session_with(ADA, Role::Member, CLASS),
            "M-1",
            to(MeetingVisibility::Standard),
            None,
        )
        .await
        .unwrap();
    assert!(!detail.row.private);
    let (visibility, principals, class) = f.graph_acl(id).await;
    assert_eq!((visibility.as_str(), class), ("org", None));
    assert!(principals.is_empty());
    let payloads = f.outbox("meetings.meeting.acl_changed").await;
    assert_eq!(payloads.len(), 2);
    assert_eq!(payloads[1]["from"], "private");
    assert_eq!(payloads[1]["to"], "standard");
    // Anyone who may read a standard meeting reads it again.
    assert!(
        f.svc
            .get(&f.session(DEV, Role::Member), "M-1")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_stale_version_is_refused_and_asking_for_the_same_visibility_changes_nothing() {
    let f = processed().await;
    let ada = f.session(ADA, Role::Member);
    let before = version(&f).await;
    let stale = wrapt_core::Version::try_from(before.get() + 5).unwrap();
    let err = f
        .svc
        .update_meeting(&ada, "M-1", to(MeetingVisibility::Private), Some(stale))
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::VersionConflict { current: before });
    // Already standard: nothing changes, no event.
    f.svc
        .update_meeting(&ada, "M-1", to(MeetingVisibility::Standard), None)
        .await
        .unwrap();
    assert!(f.outbox("meetings.meeting.acl_changed").await.is_empty());
}

/// The note leaves Granola (the re-import reads `NotFound`): the capture is marked removed.
async fn note_removed(f: &Fx, note: &str) {
    f.notes.set(note, super::support::notes::Answer::NotFound);
    f.emit_synced_at(note, super::support::notes::ts("2026-10-20T11:30:00Z"))
        .await;
    f.drain_events().await;
    f.drain_jobs().await;
    let status: String = sqlx::query_scalar("SELECT status FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "removed");
}

#[tokio::test]
async fn a_private_meeting_whose_note_is_removed_keeps_its_class_and_content() {
    let f = processed().await;
    let id = f.meeting_of_note("not_aaa").await;
    f.svc
        .update_meeting(
            &f.session(ADA, Role::Member),
            "M-1",
            to(MeetingVisibility::Private),
            None,
        )
        .await
        .unwrap();
    note_removed(&f, "not_aaa").await;

    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert_eq!(class.as_deref(), Some("recordings.private"));
    let row = f.meeting(id).await;
    assert_eq!(
        sqlx::Row::get::<Option<String>, _>(&row, "data_class").as_deref(),
        Some("recordings.private")
    );
    for table in ["decision", "action_item", "transcript"] {
        assert!(f.count(table).await > 0, "{table} is retained");
    }
    assert!(
        f.svc
            .get(&f.session(BEN, Role::Member), "M-1")
            .await
            .is_err(),
        "a participant without the class reads nothing"
    );
    assert!(
        f.svc
            .get(&f.session_with(BEN, Role::Member, CLASS), "M-1")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_standard_meeting_whose_note_is_removed_stays_readable_by_the_organisation() {
    let f = processed().await;
    let id = f.meeting_of_note("not_aaa").await;
    note_removed(&f, "not_aaa").await;
    let (visibility, principals, class) = f.graph_acl(id).await;
    assert_eq!((visibility.as_str(), class), ("org", None));
    assert!(principals.is_empty());
    assert!(f.count("decision").await > 0);
    assert!(
        f.svc
            .get(&f.session(DEV, Role::Member), "M-1")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_private_meeting_whose_next_note_version_is_refused_keeps_its_class_and_content() {
    let f = processed().await;
    let id = f.meeting_of_note("not_aaa").await;
    f.svc
        .update_meeting(
            &f.session(ADA, Role::Member),
            "M-1",
            to(MeetingVisibility::Private),
            None,
        )
        .await
        .unwrap();
    f.notes.set(
        "not_aaa",
        super::support::notes::Answer::Error(
            wrapt_integrations_api::IntegrationsError::ProviderRejected("fictional refusal".into()),
        ),
    );
    f.emit_synced_at("not_aaa", super::support::notes::ts("2026-10-20T11:30:00Z"))
        .await;
    f.drain_events().await;
    f.drain_jobs().await;
    let status: String = sqlx::query_scalar("SELECT status FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "failed");
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert_eq!(class.as_deref(), Some("recordings.private"));
    assert!(f.count("decision").await > 0);
    assert!(
        f.svc
            .get(&f.session(BEN, Role::Member), "M-1")
            .await
            .is_err()
    );
}
