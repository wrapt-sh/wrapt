//! Native recordings and the purge paths: objection and skip, the purge of a meeting's content,
//! merges into a restricted or purged survivor, retention windows, legal holds and the Files
//! purge that is owed after commit (CC1b plan D4b, D8, G5).

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::principal::Role;
use wrapt_meetings_api::SkipReason;
use wrapt_meetings_api::dto::SkipRequest;

use super::support::Fx;
use super::support::ai::growth_insights;
use super::support::google::{Cal, connection_of};
use super::support::notes::NoteSpec;
use super::support::recordings::MeetRec;
use wrapt_meetings::FETCH_RECORDING_KIND;

const CODE: &str = "abc-defg-hij";
const FILE: &str = "drive-file-1";
const REC: &str = "conferenceRecords/c1/recordings/r1";

/// A meeting of the room with one recording Ada's connection can read, ingested and fetched.
async fn stored() -> (Fx, Uuid, Uuid) {
    let f = Fx::new().await;
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.meet
        .put(connection_of(1), FILE, 64 * 1024, Some(1_560_000));
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    (f, id, rec.file_id.expect("a stored recording has a file"))
}

fn objection() -> SkipRequest {
    SkipRequest {
        reason: SkipReason::Objection,
        objector_participant_id: None,
    }
}

async fn object(f: &Fx, key: &str) {
    f.svc
        .skip(&f.session(1, Role::Member), key, objection(), None)
        .await
        .unwrap();
}

fn days_ago(f: &Fx, days: i64) -> String {
    Timestamp::from_jiff(f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * days))
        .to_string()
}

fn months_ago(f: &Fx, months: i32) -> String {
    Timestamp::from_jiff(
        f.now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_sub(jiff::Span::new().months(months))
            .unwrap()
            .timestamp(),
    )
    .to_string()
}

async fn sha_is_null(f: &Fx, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT sha256 IS NULL FROM meetings.recording WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn objection_purges_recordings() {
    let (f, id, file) = stored().await;
    object(&f, "M-1").await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.purge_reason.as_deref(), Some("meeting_ineligible"));
    assert_eq!(rec.purge_due_at, None, "Files answered, the debt is paid");
    assert_eq!(rec.file_id, Some(file));
    assert!(f.files.purged_ids().contains(&file));
    assert!(sha_is_null(&f, rec.id).await);
    assert_eq!(
        f.count("recording_source").await,
        1,
        "a reversible purge keeps the sources"
    );
    assert!(!f.has_media(id).await);
}

#[tokio::test]
async fn skip_before_the_file_exists_marks_recordings_purged_without_files() {
    let f = Fx::new().await;
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.meet.put(connection_of(1), FILE, 4096, None);
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    f.ingest_only().await;
    assert_eq!(f.rec(REC).await.status, "discovered");
    object(&f, "M-1").await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(
        rec.purge_due_at, None,
        "nothing was stored, nothing is owed"
    );
    assert!(!f.has_media(id).await);
    f.drain_jobs_now().await;
    assert_eq!(f.meet.download_count(), 0);
}

#[tokio::test]
async fn purge_content_purges_recordings() {
    // Retention of a meeting that has imported content purges its content, and the recordings
    // with it, whatever their own windows.
    let f = Fx::new().await;
    let id = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let file = Uuid::now_v7();
    let rec = f
        .insert_recording(id, 1, "stored", Some(file), &days_ago(&f, 10))
        .await;
    sqlx::query(
        "UPDATE meetings.meeting SET actual_start = $2::timestamptz - interval '30 minutes', \
           actual_end = $2, scheduled_start = $2::timestamptz - interval '30 minutes', \
           scheduled_end = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(months_ago(&f, 37).parse::<Timestamp>().unwrap())
    .execute(f.test.admin())
    .await
    .unwrap();
    assert_eq!(f.expire_batch(10).await, 1);
    let row = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(row.id, rec);
    assert_eq!(row.status, "purged");
    assert_eq!(row.purge_reason.as_deref(), Some("retention"));
    assert!(f.files.purged_ids().contains(&file));
    assert_eq!(
        f.count("recording_source").await,
        0,
        "retention never comes back"
    );
}

fn event(id: &str, owner: u128) -> Cal {
    Cal::new(id, "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
        .titled("Fictional growth sync")
        .with_attendees(vec![
            ("ada@wrapt.example", "accepted"),
            ("ben@wrapt.example", "accepted"),
            ("cleo@wrapt.example", "accepted"),
        ])
        .by(owner)
}

/// Two meetings of the same calendar event, the older (Ada's) the survivor of the merge; the
/// newer one (Ben's) holds a stored recording.
async fn mergeable() -> (Fx, Uuid, Uuid, Uuid) {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_e1", "evt-e1")).await;
    let mut ben = NoteSpec::growth("not_e2", "evt-e2");
    ben.owner = super::support::notes::BEN;
    f.put_and_sync(&ben).await;
    let older = f.meeting_of_note("not_e1").await;
    let newer = f.meeting_of_note("not_e2").await;
    let file = Uuid::now_v7();
    f.insert_recording(newer, 1, "stored", Some(file), &days_ago(&f, 10))
        .await;
    (f, older, newer, file)
}

#[tokio::test]
async fn merge_into_objected_meeting_purges_recordings() {
    let (f, older, _, file) = mergeable().await;
    let key = format!(
        "M-{}",
        sqlx::Row::get::<i64, _>(&f.meeting(older).await, "number")
    );
    object(&f, &key).await;
    f.cal(&event("evt-e1", 1)).await;
    f.cal(&event("evt-e2", 2)).await;
    assert_eq!(f.live_meetings().await, vec![older]);
    let rec = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(rec.meeting_id, Some(older));
    assert_eq!(
        rec.status, "purged",
        "the survivor's objection reaches the moved video"
    );
    assert_eq!(rec.purge_reason.as_deref(), Some("meeting_ineligible"));
    f.run_sweep().await;
    assert!(f.files.purged_ids().contains(&file));
}

#[tokio::test]
async fn survivor_purged_right_after_merge_purges_moved_recordings() {
    let (f, older, _, file) = mergeable().await;
    f.sql(
        "UPDATE meetings.meeting SET purged_at = now() WHERE id = $1",
        older,
    )
    .await;
    f.cal(&event("evt-e1", 1)).await;
    f.cal(&event("evt-e2", 2)).await;
    assert_eq!(f.live_meetings().await, vec![older]);
    let rec = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(rec.meeting_id, Some(older));
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.purge_reason.as_deref(), Some("retention"));
    f.run_sweep().await;
    assert!(f.files.purged_ids().contains(&file));
}

#[tokio::test]
async fn purging_last_recording_of_private_calendar_meeting_drops_class() {
    let (f, id, file) = stored().await;
    // Make the stored video earn the class (the ACL is recomputed on a privacy change).
    f.svc
        .update_meeting(
            &f.session(1, Role::Member),
            "M-1",
            wrapt_meetings_api::dto::PatchMeeting {
                visibility: Some(wrapt_meetings_api::MeetingVisibility::Private),
                ..wrapt_meetings_api::dto::PatchMeeting::default()
            },
            None,
        )
        .await
        .ok();
    assert_eq!(
        f.graph_acl(id).await.2.as_deref(),
        Some("recordings.private")
    );
    sqlx::query("UPDATE meetings.recording SET ended_at = $1")
        .bind(days_ago(&f, 100).parse::<Timestamp>().unwrap())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.expire_batch(10).await;
    assert_eq!(f.rec(REC).await.status, "purged");
    assert!(f.files.purged_ids().contains(&file));
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert_eq!(class, None, "no text and no video: no class");
}

#[tokio::test]
async fn held_file_is_kept_and_marked() {
    let (f, _, file) = stored().await;
    f.files.held.lock().unwrap().push(file);
    object(&f, "M-1").await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.skip_reason.as_deref(), Some("legal_hold"));
    assert!(rec.purge_due_at.is_some(), "the obligation is kept");
    assert_eq!(rec.file_id, Some(file), "the held file stays referenced");
    assert!(!f.files.purged_ids().contains(&file));
}

#[tokio::test]
async fn held_file_is_purged_after_the_hold_is_released() {
    let (f, _, file) = stored().await;
    f.files.held.lock().unwrap().push(file);
    sqlx::query("UPDATE meetings.recording SET ended_at = $1")
        .bind(months_ago(&f, 13).parse::<Timestamp>().unwrap())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.expire_batch(10).await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.purge_reason.as_deref(), Some("retention"));
    assert_eq!(rec.skip_reason.as_deref(), Some("legal_hold"));
    assert!(rec.purge_due_at.is_some(), "the purge is still owed");
    assert!(!f.files.purged_ids().contains(&file));

    // The hold is released: not before the next try, which is a day ahead.
    f.files.held.lock().unwrap().clear();
    f.run_sweep().await;
    assert!(
        !f.files.purged_ids().contains(&file),
        "the next try is a day ahead"
    );
    f.clock.advance(jiff::SignedDuration::from_hours(25));
    f.run_sweep().await;
    assert!(f.files.purged_ids().contains(&file));
    let rec = f.rec(REC).await;
    assert_eq!(rec.purge_due_at, None, "the row is final");
    assert_eq!(rec.skip_reason, None);
    assert_eq!(rec.status, "purged");
}

#[tokio::test]
async fn owed_files_purge_is_retried_by_sweep() {
    let (f, _, file) = stored().await;
    *f.files.purge_failures.lock().unwrap() = 1;
    object(&f, "M-1").await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert!(
        rec.purge_due_at.is_some(),
        "Files was down: the purge is owed"
    );
    assert!(!f.files.purged_ids().contains(&file));
    f.run_sweep().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.purge_due_at, None);
    assert!(f.files.purged_ids().contains(&file));
}

#[tokio::test]
async fn expire_applies_standard_private_and_candidate_windows_before_batch_limit() {
    let f = Fx::new().await;
    let mut meetings = Vec::new();
    for n in 1..=5 {
        meetings.push(
            f.calendar_meeting(&format!("Fictional room {n}"), "2026-10-20T10:00:00Z")
                .await,
        );
    }
    let [
        keep_standard,
        private_due,
        candidate_due,
        standard_due,
        keep_private,
    ] = meetings[..]
    else {
        unreachable!()
    };
    f.sql(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
        private_due,
    )
    .await;
    f.sql(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
        keep_private,
    )
    .await;
    f.sql(
        "UPDATE meetings.meeting SET category = 'candidate' WHERE id = $1",
        candidate_due,
    )
    .await;
    let files: Vec<Uuid> = (0..5).map(|_| Uuid::now_v7()).collect();
    // Oldest first: a standard recording 100 days old is not due yet (12 months) and sorts
    // before the private one that is (90 days); a naive LIMIT would stop at it.
    f.insert_recording(
        standard_due,
        1,
        "stored",
        Some(files[0]),
        &months_ago(&f, 13),
    )
    .await;
    f.insert_recording(
        candidate_due,
        2,
        "stored",
        Some(files[1]),
        &months_ago(&f, 7),
    )
    .await;
    f.insert_recording(
        keep_standard,
        3,
        "stored",
        Some(files[2]),
        &days_ago(&f, 100),
    )
    .await;
    f.insert_recording(private_due, 4, "stored", Some(files[3]), &days_ago(&f, 91))
        .await;
    f.insert_recording(keep_private, 5, "stored", Some(files[4]), &days_ago(&f, 80))
        .await;
    for _ in 0..3 {
        f.expire_batch(1).await;
    }
    let status = |n: u32| {
        let f = &f;
        async move {
            f.rec(&format!("conferenceRecords/c{n}/recordings/r{n}"))
                .await
                .status
        }
    };
    assert_eq!(
        status(1).await,
        "purged",
        "13 months: past the standard window"
    );
    assert_eq!(
        status(2).await,
        "purged",
        "7 months: past the candidate window"
    );
    assert_eq!(
        status(4).await,
        "purged",
        "91 days: past the private window"
    );
    assert_eq!(
        status(3).await,
        "stored",
        "100 days is inside the standard window"
    );
    assert_eq!(
        status(5).await,
        "stored",
        "80 days is inside the private window"
    );
    for n in [1, 2, 4] {
        assert_eq!(
            f.rec(&format!("conferenceRecords/c{n}/recordings/r{n}"))
                .await
                .purge_reason
                .as_deref(),
            Some("retention")
        );
    }
}

#[tokio::test]
async fn retention_purged_recording_never_comes_back() {
    let (f, _, file) = stored().await;
    sqlx::query("UPDATE meetings.recording SET ended_at = $1")
        .bind(months_ago(&f, 13).parse::<Timestamp>().unwrap())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.expire_batch(10).await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.purge_reason.as_deref(), Some("retention"));
    assert!(f.files.purged_ids().contains(&file));
    assert_eq!(f.count("recording_source").await, 0);
    // The provider still has the file and the meeting is eligible: nothing returns.
    let downloads = f.meet.download_count();
    f.run_sweep().await;
    f.run_sweep().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.generation, 1);
    assert_eq!(f.meet.download_count(), downloads);
}

/// As [`mergeable`], with a recording of the merged-away meeting that is being fetched: Files
/// already holds its file under the merged meeting's owner and the crash came before linking.
async fn crashed_before_linking() -> (Fx, Uuid, Uuid, Uuid) {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_e1", "evt-e1")).await;
    let mut ben = NoteSpec::growth("not_e2", "evt-e2");
    ben.owner = super::support::notes::BEN;
    f.put_and_sync(&ben).await;
    let older = f.meeting_of_note("not_e1").await;
    let newer = f.meeting_of_note("not_e2").await;
    let rec = f
        .insert_recording(newer, 1, "fetching", None, &days_ago(&f, 1))
        .await;
    sqlx::query("UPDATE meetings.recording SET size_bytes = NULL, stored_at = NULL WHERE id = $1")
        .bind(rec)
        .execute(f.test.admin())
        .await
        .unwrap();
    let owner = format!(
        "M-{}",
        sqlx::Row::get::<i64, _>(&f.meeting(newer).await, "number")
    );
    let ingest_ref = format!("raw/{rec}-g1/source.mp4");
    sqlx::query(
        "INSERT INTO meetings.recording_ingest (recording_id, generation, owner_meeting_id, \
           owner_ref, ingest_ref, state, next_check_at, created_at, updated_at) \
         VALUES ($1, 1, $2, $3, $4, 'open', $5, $5, $5)",
    )
    .bind(rec)
    .bind(newer)
    .bind(&owner)
    .bind(&ingest_ref)
    .bind(f.now())
    .execute(f.test.admin())
    .await
    .unwrap();
    let file = Uuid::now_v7();
    f.files.preload(&owner, &ingest_ref, 4096, file);
    f.meet.put(connection_of(1), "drive-file-1", 4096, None);
    (f, older, rec, file)
}

#[tokio::test]
async fn retry_after_merge_uses_the_original_owner() {
    let (f, older, rec, file) = crashed_before_linking().await;
    f.cal(&event("evt-e1", 1)).await;
    f.cal(&event("evt-e2", 2)).await;
    assert_eq!(f.live_meetings().await, vec![older]);
    f.enqueue(
        FETCH_RECORDING_KIND,
        serde_json::json!({"recording_id": rec}),
    )
    .await;
    f.run_sweep().await;
    let row = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(row.meeting_id, Some(older));
    assert_eq!(row.status, "stored");
    assert_eq!(
        row.file_id,
        Some(file),
        "the original owner's file is linked"
    );
    assert_eq!(f.files.ingest_count(), 0, "no second ingest");
    assert_eq!(f.meet.download_count(), 0);
    assert!(!f.files.purged_ids().contains(&file));
    assert_eq!(
        f.count_where("recording_ingest", "kind = 'raw' AND state = 'linked'")
            .await,
        1
    );
}

#[tokio::test]
async fn retry_after_merge_into_skipped_survivor_purges_the_original_file() {
    let (f, older, _, file) = crashed_before_linking().await;
    let key = format!(
        "M-{}",
        sqlx::Row::get::<i64, _>(&f.meeting(older).await, "number")
    );
    object(&f, &key).await;
    f.cal(&event("evt-e1", 1)).await;
    f.cal(&event("evt-e2", 2)).await;
    let row = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(row.status, "purged");
    f.run_sweep().await;
    assert!(
        f.files.purged_ids().contains(&file),
        "the sweep finds the file under its original owner"
    );
    assert_eq!(
        f.count_where("recording_ingest", "state = 'cleaned'").await,
        1
    );
}
