//! Native recordings: the consumer and the match to a meeting (CC1b plan D2, D3, G4).

use sqlx::Row;
use uuid::Uuid;
use wrapt_meetings::FETCH_RECORDING_KIND;

use super::support::Fx;
use super::support::google::connection_of;
use super::support::recordings::{MeetRec, zoom_connection, zoom_event_file};

const CODE: &str = "abc-defg-hij";

async fn jobs(f: &Fx) -> usize {
    f.jobs_of(FETCH_RECORDING_KIND).await.len()
}

#[tokio::test]
async fn meet_recording_matches_by_conference_key_and_overlap() {
    let f = Fx::new().await;
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    let other = f
        .recording_meeting(
            "meet:zzz-zzzz-zzz",
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f.ingest_only().await;
    let rec = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(rec.meeting_id, Some(id));
    assert_ne!(rec.meeting_id, Some(other));
    assert_eq!(rec.status, "discovered");
    assert_eq!(rec.provider, "meet_native");
    assert_eq!(rec.conference_key, format!("meet:{CODE}"));
    assert_eq!(rec.provider_file_id, "drive-file-1");
    assert_eq!(jobs(&f).await, 1, "one fetch job for the matched recording");
    // The source: Ada's connection, and she organises the meeting.
    let source = sqlx::query(
        "SELECT connection_id, owner_user_id, account_is_organiser FROM meetings.recording_source \
         WHERE recording_id = $1",
    )
    .bind(rec.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(source.get::<Uuid, _>("connection_id"), connection_of(1));
    assert_eq!(
        source.get::<Option<Uuid>, _>("owner_user_id"),
        Some(super::support::user(1).as_uuid())
    );
    assert!(source.get::<bool, _>("account_is_organiser"));
}

#[tokio::test]
async fn a_meet_recording_without_a_meeting_code_is_not_stored() {
    let f = Fx::new().await;
    let mut rec = MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z");
    rec.code = None;
    f.emit_meet(1, &rec).await;
    f.ingest_only().await;
    assert_eq!(f.count("recording").await, 0);
}

#[tokio::test]
async fn zoom_recording_matches_instance_of_recurring_meeting() {
    let f = Fx::new().await;
    // One recurring Zoom meeting, three days; only the second day was recorded.
    let monday = f
        .recording_meeting(
            "zoom:81234567890",
            "2026-10-19T10:00:00Z",
            "2026-10-19T10:30:00Z",
        )
        .await;
    let tuesday = f
        .recording_meeting(
            "zoom:81234567890",
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    let wednesday = f
        .recording_meeting(
            "zoom:81234567890",
            "2026-10-21T10:00:00Z",
            "2026-10-21T10:30:00Z",
        )
        .await;
    f.emit_zoom(
        "uuid-tue==",
        81_234_567_890,
        "2026-10-20T10:01:00Z",
        vec![zoom_event_file(
            "file-1",
            "shared_screen_with_speaker_view",
            "MP4",
            2048,
            "2026-10-20T10:01:00Z",
            "2026-10-20T10:29:00Z",
        )],
    )
    .await;
    f.ingest_only().await;
    let rec = f.rec("uuid-tue==/file-1").await;
    assert_eq!(rec.meeting_id, Some(tuesday));
    assert_ne!(rec.meeting_id, Some(monday));
    assert_ne!(rec.meeting_id, Some(wednesday));
    assert_eq!(rec.provider, "zoom_cloud");
    assert_eq!(rec.conference_key, "zoom:81234567890");
    let source = sqlx::query(
        "SELECT connection_id, owner_user_id FROM meetings.recording_source WHERE recording_id = $1",
    )
    .bind(rec.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(source.get::<Uuid, _>("connection_id"), zoom_connection());
    assert_eq!(source.get::<Option<Uuid>, _>("owner_user_id"), None);
}

#[tokio::test]
async fn back_to_back_meetings_on_one_room_pick_largest_overlap() {
    let f = Fx::new().await;
    let first = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    let second = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:30:00Z",
            "2026-10-20T11:00:00Z",
        )
        .await;
    // Starts five minutes before the first ends: 10 minutes against the first, 30 against the second.
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:25:00Z", "2026-10-20T10:55:00Z"),
    )
    .await;
    f.ingest_only().await;
    let rec = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(rec.meeting_id, Some(second));
    assert_ne!(rec.meeting_id, Some(first));
}

#[tokio::test]
async fn room_reuse_with_correct_occurrence_missing_stays_unmatched() {
    let f = Fx::new().await;
    // Wrapt holds the 10:00 occurrence; the recording is of a 12:00 call in the same room.
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T12:00:00Z", "2026-10-20T12:30:00Z"),
    )
    .await;
    f.pump().await;
    let rec = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(rec.status, "unmatched");
    assert_eq!(rec.meeting_id, None);
    assert_eq!(jobs(&f).await, 0);
    assert_eq!(f.meet.download_count(), 0);
}

#[tokio::test]
async fn equal_overlap_is_ambiguous_and_unmatched() {
    let f = Fx::new().await;
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:30:00Z",
        "2026-10-20T11:00:00Z",
    )
    .await;
    // 10:25 to 10:35 overlaps each widened interval by exactly ten minutes.
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:25:00Z", "2026-10-20T10:35:00Z"),
    )
    .await;
    f.ingest_only().await;
    let rec = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(rec.status, "unmatched");
    assert_eq!(rec.meeting_id, None);
    assert_eq!(jobs(&f).await, 0);
}

#[tokio::test]
async fn no_candidate_is_unmatched_and_not_downloaded() {
    let f = Fx::new().await;
    // A purged meeting of the room is not a candidate.
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.sql(
        "UPDATE meetings.meeting SET purged_at = now() WHERE id = $1",
        id,
    )
    .await;
    f.meet.put(connection_of(1), "drive-file-1", 4096, None);
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f.pump().await;
    let rec = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(rec.status, "unmatched");
    assert_eq!(f.meet.download_count(), 0);
    assert_eq!(
        f.meet.reads.lock().unwrap().len(),
        0,
        "not even the metadata"
    );
    assert_eq!(f.files.attempt_count(), 0);
    // A merged meeting is not a candidate either.
    let live = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.sql(
        "UPDATE meetings.meeting SET merged_into = (SELECT id FROM meetings.meeting WHERE id <> $1 LIMIT 1) WHERE id = $1",
        live,
    )
    .await;
    f.emit_meet(
        1,
        &MeetRec::new(2, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f.ingest_only().await;
    assert_eq!(
        f.rec("conferenceRecords/c2/recordings/r2").await.status,
        "unmatched"
    );
}

#[tokio::test]
async fn consumer_is_idempotent_and_adds_sources() {
    let f = Fx::new().await;
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    let rec = MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z");
    f.emit_meet(1, &rec).await;
    f.emit_meet(1, &rec).await;
    // Ben's Google connection found the same recording.
    f.emit_meet(2, &rec).await;
    f.ingest_only().await;
    assert_eq!(f.count("recording").await, 1);
    assert_eq!(f.count("recording_source").await, 2);
    let row = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(row.meeting_id, Some(id));
    assert_eq!(jobs(&f).await, 1, "one fetch per recording");
    // Ben is not the organiser.
    let organisers: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT connection_id, account_is_organiser FROM meetings.recording_source ORDER BY connection_id",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert!(organisers.contains(&(connection_of(1), true)));
    assert!(organisers.contains(&(connection_of(2), false)));
}

#[tokio::test]
async fn a_replay_never_downgrades_a_stored_recording() {
    let f = Fx::new().await;
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f.meet
        .put(connection_of(1), "drive-file-1", 4096, Some(1000));
    let rec = MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z");
    f.emit_meet(1, &rec).await;
    f.pump().await;
    assert_eq!(
        f.rec("conferenceRecords/c1/recordings/r1").await.status,
        "stored"
    );
    f.emit_meet(1, &rec).await;
    f.pump().await;
    let row = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(row.status, "stored");
    assert_eq!(f.files.ingest_count(), 1);
    assert_eq!(f.meet.download_count(), 1);
}
