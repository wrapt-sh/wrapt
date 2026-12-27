//! Native recordings: the fetch job (CC1b plan D4, D4b, D5, D9, G4).

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_files_api::FilesError;
use wrapt_meetings_api::SkipReason;
use wrapt_meetings_api::dto::SkipRequest;
use wrapt_meetings_api::events::{CAPTURE_FAILED, MEETING_RECORDED};

use super::import::event_view;
use super::support::google::connection_of;
use super::support::recordings::{MeetRec, mp4, zoom_event_file, zoom_file};
use super::support::{Fx, user};

const CODE: &str = "abc-defg-hij";
const REC: &str = "conferenceRecords/c1/recordings/r1";

fn meet_rec() -> MeetRec {
    MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z")
}

async fn meet_fx() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    (f, id)
}

#[tokio::test]
async fn fetch_streams_into_files_under_raw_identity_and_stores() {
    let (f, id) = meet_fx().await;
    let len = 200 * 1024;
    // The packaged duration (ffprobe) replaces Drive's once the recording is packaged.
    *f.files.probe_ms.lock().unwrap() = Some(1_560_000);
    f.meet
        .put(connection_of(1), "drive-file-1", len, Some(1_560_000));
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;

    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.meeting_id, Some(id));
    assert_eq!(rec.size_bytes, Some(i64::try_from(len).unwrap()));
    assert_eq!(rec.duration_ms, Some(1_560_000), "from Drive's metadata");
    assert_eq!(rec.attempts, 1);
    assert_eq!(f.meet.download_count(), 1);

    let ingests = f.files.ingests.lock().unwrap().clone();
    assert_eq!(ingests.len(), 1);
    let ingest = &ingests[0];
    assert_eq!(ingest.draft.owner.to_string(), "M-1");
    assert_eq!(ingest.draft.artefact, "raw");
    assert_eq!(ingest.draft.version, format!("{}-g1", rec.id));
    assert_eq!(ingest.draft.filename, "source.mp4");
    assert_eq!(ingest.draft.declared_size, Some(len as u64));
    assert_eq!(ingest.draft.max_bytes, 20 * 1024 * 1024 * 1024);
    assert_eq!(ingest.draft.retention_class.as_deref(), Some("raw"));
    assert_eq!(ingest.bytes, len as u64);
    assert!(ingest.chunks > 1, "the body arrived chunk by chunk");
    assert_eq!(
        rec.file_id,
        f.files.ready.lock().unwrap().values().next().map(|m| m.id)
    );
    let sha: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT sha256 FROM meetings.recording WHERE id = $1")
            .bind(rec.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(sha.map(|b| b.len()), Some(32));
    let events = f.outbox(MEETING_RECORDED).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["recording_id"], rec.id.to_string());
    assert_eq!(events[0]["provider"], "meet_native");
    assert_eq!(events[0]["parts"], 1);
    assert_eq!(events[0]["duration_ms"], 1_560_000);
    assert!(events[0].get("title").is_none());
}

#[tokio::test]
async fn zoom_picks_preferred_mp4_per_part() {
    let f = Fx::new().await;
    f.recording_meeting(
        "zoom:81234567890",
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    let (s1, e1) = ("2026-10-20T10:01:00Z", "2026-10-20T10:11:00Z");
    let (s2, e2) = ("2026-10-20T10:20:00Z", "2026-10-20T10:29:00Z");
    let parts = [
        // Part one: the screen-sharing speaker view wins over gallery and audio.
        ("gallery1", "gallery_view", "MP4", 3000, s1, e1),
        (
            "ssv1",
            "shared_screen_with_speaker_view",
            "MP4",
            4000,
            s1,
            e1,
        ),
        ("audio1", "audio_only", "M4A", 1000, s1, e1),
        ("vtt1", "audio_transcript", "TRANSCRIPT", 100, s1, e1),
        ("screen1", "shared_screen", "MP4", 9000, s1, e1),
        // Part two: active speaker over gallery.
        ("gallery2", "gallery_view", "MP4", 5000, s2, e2),
        ("active2", "active_speaker", "MP4", 6000, s2, e2),
        ("audio2", "audio_only", "MP4", 700, s2, e2),
    ];
    f.files
        .probe_by_size
        .lock()
        .unwrap()
        .extend([(4000, 600_000), (6000, 540_000)]);
    f.zoom.put(
        "uuid-1==",
        81_234_567_890,
        s1,
        parts
            .iter()
            .map(|(id, ty, ft, size, s, e)| zoom_file(id, ty, ft, *size, s, e, "completed"))
            .collect(),
    );
    f.emit_zoom(
        "uuid-1==",
        81_234_567_890,
        s1,
        parts
            .iter()
            .map(|(id, ty, ft, size, s, e)| zoom_event_file(id, ty, ft, *size, s, e))
            .collect(),
    )
    .await;
    f.pump().await;
    let recs = f.recs().await;
    let refs: Vec<&str> = recs.iter().map(|r| r.provider_ref.as_str()).collect();
    assert_eq!(
        refs,
        ["uuid-1==/ssv1", "uuid-1==/active2"],
        "one row per part"
    );
    assert!(recs.iter().all(|r| r.status == "stored"));
    let mut downloaded = f.zoom.downloads.lock().unwrap().clone();
    downloaded.sort();
    assert_eq!(
        downloaded,
        [
            ("uuid-1==".to_owned(), "active2".to_owned()),
            ("uuid-1==".to_owned(), "ssv1".to_owned())
        ]
    );
    assert_eq!(f.files.ingest_count(), 2);
    // Duration of a Zoom part: its file's end minus its start.
    assert_eq!(recs[0].duration_ms, Some(10 * 60 * 1000));
    assert_eq!(recs[1].duration_ms, Some(9 * 60 * 1000));
    // One `recorded` event per part, counting the stored parts.
    let events = f.outbox(MEETING_RECORDED).await;
    assert_eq!(events.len(), 2);
    let mut parts: Vec<i64> = events
        .iter()
        .map(|e| e["parts"].as_i64().unwrap())
        .collect();
    parts.sort_unstable();
    assert_eq!(parts, [1, 2]);
    assert!(events.iter().all(|e| e["provider"] == "zoom_cloud"));
}

#[tokio::test]
async fn meet_tries_organiser_source_then_others() {
    let (f, id) = meet_fx().await;
    // Ben's connection saw the recording first; Ada organises the meeting.
    f.meet
        .put(connection_of(2), "drive-file-1", 32 * 1024, None);
    f.meet
        .put(connection_of(1), "drive-file-1", 32 * 1024, None);
    f.emit_meet(2, &meet_rec()).await;
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "stored");
    assert_eq!(
        f.meet.reads.lock().unwrap().clone(),
        [(connection_of(1), "drive-file-1".to_owned())],
        "the organiser's connection answers first"
    );
    assert_eq!(
        f.meet.downloads.lock().unwrap().clone(),
        [(connection_of(1), "drive-file-1".to_owned())]
    );
    let _ = id;

    // The organiser's grant is gone: the next source answers.
    let f2 = Fx::new().await;
    f2.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f2.meet.set(
        connection_of(1),
        "drive-file-1",
        super::support::recordings::DriveAnswer::Forbidden,
    );
    f2.meet
        .put(connection_of(2), "drive-file-1", 32 * 1024, None);
    f2.emit_meet(2, &meet_rec()).await;
    f2.emit_meet(1, &meet_rec()).await;
    f2.pump().await;
    assert_eq!(f2.rec(REC).await.status, "stored");
    assert_eq!(
        f2.meet.reads.lock().unwrap().clone(),
        [
            (connection_of(1), "drive-file-1".to_owned()),
            (connection_of(2), "drive-file-1".to_owned())
        ]
    );
    assert_eq!(
        f2.meet.downloads.lock().unwrap().clone(),
        [(connection_of(2), "drive-file-1".to_owned())]
    );
}

#[tokio::test]
async fn removed_at_source_is_skipped() {
    // Meet: the file is gone on every source (or in the trash).
    let (f, _) = meet_fx().await;
    f.meet.set(
        connection_of(1),
        "drive-file-1",
        super::support::recordings::DriveAnswer::NotFound,
    );
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "skipped");
    assert_eq!(rec.skip_reason.as_deref(), Some("removed_at_source"));
    assert_eq!(f.files.attempt_count(), 0);

    let f = Fx::new().await;
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f.meet.set(
        connection_of(1),
        "drive-file-1",
        super::support::recordings::DriveAnswer::Found {
            size: Some(10),
            duration_ms: None,
            trashed: true,
            bytes: mp4(24),
        },
    );
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    assert_eq!(
        f.rec(REC).await.skip_reason.as_deref(),
        Some("removed_at_source")
    );

    // Zoom: the recording is deleted.
    let f = Fx::new().await;
    f.recording_meeting(
        "zoom:81234567890",
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f.emit_zoom(
        "uuid-2==",
        81_234_567_890,
        "2026-10-20T10:01:00Z",
        vec![zoom_event_file(
            "f1",
            "active_speaker",
            "MP4",
            2048,
            "2026-10-20T10:01:00Z",
            "2026-10-20T10:29:00Z",
        )],
    )
    .await;
    f.pump().await;
    let rec = f.rec("uuid-2==/f1").await;
    assert_eq!(rec.status, "skipped");
    assert_eq!(rec.skip_reason.as_deref(), Some("removed_at_source"));
}

#[tokio::test]
async fn a_zoom_file_still_processing_is_retried_later() {
    let f = Fx::new().await;
    f.recording_meeting(
        "zoom:81234567890",
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    let (s, e) = ("2026-10-20T10:01:00Z", "2026-10-20T10:29:00Z");
    f.zoom.put(
        "uuid-3==",
        81_234_567_890,
        s,
        vec![zoom_file(
            "f1",
            "active_speaker",
            "MP4",
            2048,
            s,
            e,
            "processing",
        )],
    );
    f.emit_zoom(
        "uuid-3==",
        81_234_567_890,
        s,
        vec![zoom_event_file("f1", "active_speaker", "MP4", 2048, s, e)],
    )
    .await;
    let report = f.pump_report().await;
    assert!(report.snoozed >= 1, "{report:?}");
    assert_eq!(f.rec("uuid-3==/f1").await.status, "discovered");
    assert_eq!(f.zoom.download_count(), 0);
}

#[tokio::test]
async fn over_max_bytes_fails_without_download() {
    let (f, _) = meet_fx().await;
    f.set_setting("meetings.recordings.max_bytes", json!(1000))
        .await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "failed");
    assert_eq!(rec.failure_reason.as_deref(), Some("too_large"));
    assert_eq!(f.meet.download_count(), 0);
    assert_eq!(f.files.attempt_count(), 0);
    // Permanent: the owner hears of it at once.
    let failed = f.outbox(CAPTURE_FAILED).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["source"], "recording");
    assert_eq!(failed[0]["reason"], "too_large");
}

#[tokio::test]
async fn files_refusals_are_permanent() {
    for (error, code) in [
        (FilesError::TooLarge, "too_large"),
        (FilesError::SizeMismatch, "size_mismatch"),
        (FilesError::UnsupportedMedia, "unsupported_media"),
    ] {
        let (f, _) = meet_fx().await;
        f.meet
            .put(connection_of(1), "drive-file-1", 64 * 1024, None);
        f.files.fail.lock().unwrap().push(error);
        f.emit_meet(1, &meet_rec()).await;
        f.pump().await;
        let rec = f.rec(REC).await;
        assert_eq!(rec.status, "failed", "{code}");
        assert_eq!(rec.failure_reason.as_deref(), Some(code));
        assert_eq!(rec.attempts, 1, "no retry for {code}");
    }
}

#[tokio::test]
async fn transient_failures_retry_then_store() {
    let (f, _) = meet_fx().await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    *f.files.fail.lock().unwrap() = (0..5).map(|_| FilesError::Unavailable).collect();
    f.emit_meet(1, &meet_rec()).await;
    f.drain_events().await;
    f.drain_jobs().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.attempts, 6);
    assert!(f.outbox(CAPTURE_FAILED).await.is_empty());
}

#[tokio::test]
async fn last_attempt_failure_raises_recording_failed_inbox() {
    let (f, _) = meet_fx().await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    *f.files.fail.lock().unwrap() = (0..6).map(|_| FilesError::Unavailable).collect();
    f.emit_meet(1, &meet_rec()).await;
    f.drain_events().await;
    f.drain_jobs().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "failed");
    assert_eq!(rec.failure_reason.as_deref(), Some("store_unavailable"));
    assert_eq!(rec.attempts, 6);
    let rows = f.outbox_rows(CAPTURE_FAILED).await;
    assert_eq!(rows.len(), 1, "told once, on the last attempt");
    let payload: Value = rows[0].get("payload");
    assert_eq!(payload["source"], "recording");
    assert_eq!(payload["capture_id"], rec.id.to_string());
    assert_eq!(payload["owner_id"], user(1).as_uuid().to_string());
    assert!(payload.get("title").is_none() || payload["title"].is_null());
    // The Inbox describer turns it into `meetings.recording_failed` for the owner.
    let describers = wrapt_meetings::inbox_describers();
    let (_, describer) = describers
        .iter()
        .find(|(k, _)| *k == CAPTURE_FAILED)
        .unwrap();
    let drafts = describer.describe(&event_view(&rows[0]));
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "meetings.recording_failed");
    assert!(drafts[0].recipients.contains(&user(1)));
    assert!(drafts[0].title.contains("M-1"));
}

#[tokio::test]
async fn meeting_skipped_during_download_purges_the_new_file() {
    let (f, id) = meet_fx().await;
    f.sql(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
        id,
    )
    .await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    let pool = f.test.admin().clone();
    *f.files.during.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            sqlx::query(
                "UPDATE meetings.meeting SET record_decision = 'skip', decision_reason = 'objection' WHERE id = $1",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        })
    }));
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    assert_eq!(rec.purge_reason.as_deref(), Some("meeting_ineligible"));
    assert!(rec.purge_due_at.is_none(), "the Files purge was served");
    let file = rec.file_id.expect("the file id stays for the sweep");
    assert_eq!(f.files.purged_ids(), [file]);
    assert!(f.outbox(MEETING_RECORDED).await.is_empty());
    // The class the video earned goes with it (last recording purged, plan D4a).
    assert_eq!(f.graph_acl(id).await.2, None);
}

#[tokio::test]
async fn retry_links_ready_file_without_redownload() {
    let (f, _) = meet_fx().await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, Some(5000));
    f.emit_meet(1, &meet_rec()).await;
    f.ingest_only().await;
    let rec = f.rec(REC).await;
    // A previous attempt published the file and crashed before Meetings recorded it.
    let file = Uuid::now_v7();
    f.files.preload(
        "M-1",
        &format!("raw/{}-g1/source.mp4", rec.id),
        64 * 1024,
        file,
    );
    f.drain_jobs_now().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.file_id, Some(file));
    assert_eq!(f.meet.download_count(), 0, "no second download");
    assert_eq!(f.files.ingest_count(), 0);
    assert_eq!(f.outbox(MEETING_RECORDED).await.len(), 1);
}

#[tokio::test]
async fn recorded_event_once_per_part_with_restricted_payload_for_private() {
    let f = Fx::new().await;
    let id = f
        .recording_meeting(
            "zoom:81234567890",
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.sql(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
        id,
    )
    .await;
    let (s1, e1) = ("2026-10-20T10:01:00Z", "2026-10-20T10:11:00Z");
    let (s2, e2) = ("2026-10-20T10:20:00Z", "2026-10-20T10:29:00Z");
    let files = vec![
        zoom_file("a", "active_speaker", "MP4", 2048, s1, e1, "completed"),
        zoom_file("b", "active_speaker", "MP4", 2048, s2, e2, "completed"),
    ];
    f.zoom.put("uuid-4==", 81_234_567_890, s1, files);
    f.emit_zoom(
        "uuid-4==",
        81_234_567_890,
        s1,
        vec![
            zoom_event_file("a", "active_speaker", "MP4", 2048, s1, e1),
            zoom_event_file("b", "active_speaker", "MP4", 2048, s2, e2),
        ],
    )
    .await;
    f.pump().await;
    let rows = f.outbox_rows(MEETING_RECORDED).await;
    assert_eq!(rows.len(), 2, "one per stored part");
    for row in &rows {
        let payload: Value = row.get("payload");
        assert!(payload.get("title").is_none(), "no title: {payload}");
        assert_eq!(payload["visibility"], "private");
        assert_eq!(payload["meeting"], "M-1");
        let acl: Value = row.get("acl");
        assert_eq!(acl["visibility"], "restricted");
        assert_eq!(acl["data_class"], "recordings.private");
        assert!(!acl["principals"].as_array().unwrap().is_empty());
    }
}

/// The file generation `generation` of the recording put in Files, by its ingest identity.
fn ready_file(f: &Fx, recording: Uuid, generation: i64) -> Option<Uuid> {
    f.files
        .ready
        .lock()
        .unwrap()
        .get(&(
            "M-1".to_owned(),
            format!("raw/{recording}-g{generation}/source.mp4"),
        ))
        .map(|m| m.id)
}

/// Pauses the first ingest after its first chunk; `act` runs meanwhile, then the ingest goes on.
async fn with_paused_download<F, Fut>(f: &Fx, act: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    {
        let (p, r) = (paused.clone(), release.clone());
        *f.files.during.lock().unwrap() = Some(Box::new(move || {
            Box::pin(async move {
                p.notify_one();
                r.notified().await;
            })
        }));
    }
    tokio::join!(f.pump(), async {
        paused.notified().await;
        act().await;
        release.notify_one();
    });
}

fn manual_skip() -> SkipRequest {
    SkipRequest {
        reason: SkipReason::ManualSkip,
        objector_participant_id: None,
    }
}

#[tokio::test]
async fn stale_generation_fetch_does_not_attach_and_purges_its_file() {
    let (f, _) = meet_fx().await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.emit_meet(1, &meet_rec()).await;
    let session = f.session(1, Role::Member);
    with_paused_download(&f, || async {
        // The real skip and unskip, then the sweep starts generation 2 meanwhile.
        f.svc
            .skip(&session, "M-1", manual_skip(), None)
            .await
            .unwrap();
        f.svc.unskip(&session, "M-1", None).await.unwrap();
        f.run_sweep().await;
    })
    .await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.generation, 2);
    let first = ready_file(&f, rec.id, 1).expect("generation 1 published a file");
    let second = ready_file(&f, rec.id, 2).expect("generation 2 published a file");
    assert_eq!(rec.file_id, Some(second), "generation 2 links its own file");
    assert!(
        f.files.purged_ids().contains(&first),
        "the stale file is purged"
    );
    assert!(!f.files.purged_ids().contains(&second));
    assert_eq!(
        f.count_where(
            "recording_ingest",
            "kind = 'raw' AND state = 'cleaned' AND generation = 1"
        )
        .await,
        1
    );
    assert_eq!(
        f.count_where(
            "recording_ingest",
            "kind = 'raw' AND state = 'linked' AND generation = 2"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn skip_during_download_purges_the_new_file_immediately() {
    let (f, _) = meet_fx().await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.emit_meet(1, &meet_rec()).await;
    let session = f.session(1, Role::Member);
    with_paused_download(&f, || async {
        f.svc
            .skip(&session, "M-1", manual_skip(), None)
            .await
            .unwrap();
    })
    .await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "purged");
    let file = ready_file(&f, rec.id, 1).expect("the download finished");
    assert_eq!(
        f.files.purged_ids(),
        [file],
        "purged at once, without a sweep"
    );
    assert_eq!(rec.file_id, None);
    assert_eq!(
        f.count_where("recording_ingest", "state = 'cleaned'").await,
        1
    );
    assert!(f.outbox(MEETING_RECORDED).await.is_empty());
}

#[tokio::test]
async fn new_source_after_removed_at_source_refetches() {
    let (f, _) = meet_fx().await;
    // Ben's connection cannot see the file: for it, the file is not there.
    f.emit_meet(2, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "skipped");
    assert_eq!(rec.skip_reason.as_deref(), Some("removed_at_source"));
    // The organiser's discovery arrives later: a source never seen before.
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.generation, 2, "a new generation");
    assert_eq!(rec.skip_reason, None);
    assert_eq!(f.outbox(MEETING_RECORDED).await.len(), 1);
}

#[tokio::test]
async fn new_source_after_no_access_refetches() {
    let (f, _) = meet_fx().await;
    f.meet.set(
        connection_of(2),
        "drive-file-1",
        super::support::recordings::DriveAnswer::Forbidden,
    );
    f.emit_meet(2, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "failed");
    assert_eq!(rec.failure_reason.as_deref(), Some("no_access"));
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "stored");
}

#[tokio::test]
async fn new_source_before_first_fetch_is_used() {
    let (f, _) = meet_fx().await;
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.emit_meet(2, &meet_rec()).await;
    f.ingest_only().await;
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.generation, 1, "no reset: the fetch had not run");
    assert_eq!(f.count("recording_source").await, 2);
}

#[tokio::test]
async fn retry_resets_removed_at_source() {
    let (f, _) = meet_fx().await;
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.skip_reason.as_deref(), Some("removed_at_source"));
    f.meet
        .put(connection_of(1), "drive-file-1", 64 * 1024, None);
    f.svc
        .retry(&f.session(1, Role::Member), "M-1", "insights")
        .await
        .unwrap();
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.skip_reason, None);
}

#[tokio::test]
async fn meet_falls_back_when_download_is_denied_on_the_first_source() {
    use super::support::recordings::DriveAnswer;
    let (f, _) = meet_fx().await;
    // Ada (the organiser) reads the metadata, but her download is refused; Ben's succeeds.
    f.meet.set(
        connection_of(1),
        "drive-file-1",
        DriveAnswer::DownloadForbidden { size: 32 * 1024 },
    );
    f.meet
        .put(connection_of(2), "drive-file-1", 32 * 1024, None);
    f.emit_meet(2, &meet_rec()).await;
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "stored");
    assert_eq!(
        f.meet.downloads.lock().unwrap().clone(),
        [
            (connection_of(1), "drive-file-1".to_owned()),
            (connection_of(2), "drive-file-1".to_owned())
        ],
        "the second source is tried when the first download is denied"
    );

    // Every source refuses the download: no access, not a transient error.
    let f = Fx::new().await;
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await;
    f.meet.set(
        connection_of(1),
        "drive-file-1",
        DriveAnswer::DownloadForbidden { size: 32 * 1024 },
    );
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "failed");
    assert_eq!(rec.failure_reason.as_deref(), Some("no_access"));
}
