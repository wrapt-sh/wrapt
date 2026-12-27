//! Native recordings in the REST reads and the retry (CC1b plan D11, G4).

use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_meetings::FETCH_RECORDING_KIND;
use wrapt_meetings_api::dto::ListMeetings;
use wrapt_meetings_api::{MeetingsError, RecordingProvider, RecordingStatus};

use super::support::Fx;
use super::support::google::connection_of;
use super::support::recordings::MeetRec;

const CODE: &str = "abc-defg-hij";
const REC: &str = "conferenceRecords/c1/recordings/r1";

async fn stored() -> (Fx, Uuid) {
    let f = Fx::new().await;
    *f.files.probe_ms.lock().unwrap() = Some(1_560_000);
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, Some(1_560_000));
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f.pump().await;
    (f, id)
}

#[tokio::test]
async fn detail_lists_recordings_and_summary_has_recording() {
    let (f, _) = stored().await;
    let ada = f.session(1, Role::Member);
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert!(detail.row.has_recording);
    assert_eq!(detail.recordings.len(), 1);
    let view = &detail.recordings[0];
    assert_eq!(view.provider, RecordingProvider::MeetNative);
    assert_eq!(view.status, RecordingStatus::Stored);
    assert_eq!(view.duration_ms, Some(1_560_000));
    assert_eq!(view.size_bytes, Some(64 * 1024));
    assert_eq!(view.id, f.rec(REC).await.id);
    assert_eq!(view.skip_reason, None);
    let page = f.svc.list(&ada, ListMeetings::default()).await.unwrap();
    assert!(
        page.items
            .iter()
            .find(|m| m.key == "M-1")
            .unwrap()
            .has_recording
    );

    // A recording that is not stored is listed, but does not make `has_recording`.
    let f2 = Fx::new().await;
    f2.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f2.gate(true).await;
    f2.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f2.set_setting("meetings.recordings.max_bytes", json!(10))
        .await;
    f2.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f2.pump().await;
    let detail = f2
        .svc
        .get(&f2.session(1, Role::Member), "M-1")
        .await
        .unwrap();
    assert!(!detail.row.has_recording);
    assert_eq!(detail.recordings.len(), 1);
    assert_eq!(detail.recordings[0].status, RecordingStatus::Failed);
    assert_eq!(
        detail.recordings[0].failure_reason.as_deref(),
        Some("too_large")
    );
}

#[tokio::test]
async fn unmatched_never_visible() {
    let (f, id) = stored().await;
    f.sql(
        "UPDATE meetings.recording SET status = 'unmatched' WHERE meeting_id = $1",
        id,
    )
    .await;
    let ada = f.session(1, Role::Member);
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert!(detail.recordings.is_empty());
    assert!(!detail.row.has_recording);
}

#[tokio::test]
async fn non_participant_cannot_see_recordings_of_restricted_meeting() {
    let (f, _) = stored().await;
    // Dev is not on the invitation; the calendar meeting is restricted to Ada.
    let err = f
        .svc
        .get(&f.session(4, Role::Member), "M-1")
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::NotFound);
    let page = f
        .svc
        .list(&f.session(4, Role::Member), ListMeetings::default())
        .await
        .unwrap();
    assert!(page.items.is_empty());
}

#[tokio::test]
async fn retry_reenqueues_failed_recordings() {
    let f = Fx::new().await;
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.set_setting("meetings.recordings.max_bytes", json!(10))
        .await;
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f.pump().await;
    let failed = f.rec(REC).await;
    assert_eq!(failed.status, "failed");
    f.set_setting("meetings.recordings.max_bytes", json!(1_000_000))
        .await;

    // Only the owner or an admin may; others do not find the meeting.
    assert_eq!(
        f.svc
            .retry(&f.session(4, Role::Member), "M-1", "insights")
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    let before = f.jobs_of(FETCH_RECORDING_KIND).await.len();
    f.svc
        .retry(&f.session(1, Role::Member), "M-1", "insights")
        .await
        .expect("the retry is accepted although there is no transcript to rerun");
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "discovered", "reset by the retry");
    assert_eq!(rec.attempts, failed.attempts, "attempts are kept");
    assert!(rec.failure_reason.is_none());
    assert_eq!(f.jobs_of(FETCH_RECORDING_KIND).await.len(), before + 1);
    f.drain_jobs_now().await;
    assert_eq!(f.rec(REC).await.status, "stored");
}
