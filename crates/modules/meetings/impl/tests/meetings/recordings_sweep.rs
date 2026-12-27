//! `meetings.recordings_sweep`, consent evidence and the Google reconnect prompt (CC1b plan D4b,
//! D6, D9, D10, G5).

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::principal::Role;
use wrapt_meetings::FETCH_RECORDING_KIND;
use wrapt_meetings_api::SkipReason;
use wrapt_meetings_api::dto::SkipRequest;
use wrapt_privacy_api::{ConsentPurpose, ConsentState};

use super::support::Fx;
use super::support::google::connection_of;
use super::support::recordings::MeetRec;

const CODE: &str = "abc-defg-hij";
const FILE: &str = "drive-file-1";
const REC: &str = "conferenceRecords/c1/recordings/r1";

fn meet_rec() -> MeetRec {
    MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z")
}

async fn room(f: &Fx) -> Uuid {
    f.recording_meeting(
        &format!("meet:{CODE}"),
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    )
    .await
}

/// A room meeting and a recording Ada's connection can read, ingested but not yet fetched.
async fn setup() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = room(&f).await;
    f.meet
        .put(connection_of(1), FILE, 64 * 1024, Some(1_560_000));
    f.emit_meet(1, &meet_rec()).await;
    (f, id)
}

fn skip(reason: SkipReason) -> SkipRequest {
    SkipRequest {
        reason,
        objector_participant_id: None,
    }
}

// ---- matching, windows and fetches ------------------------------------------------------

#[tokio::test]
async fn sweep_rematches_unmatched_when_calendar_meeting_appears() {
    let f = Fx::new().await;
    f.meet.put(connection_of(1), FILE, 64 * 1024, None);
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!((rec.status.as_str(), rec.meeting_id), ("unmatched", None));
    // The calendar catches up.
    let id = room(&f).await;
    f.run_sweep().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(rec.meeting_id, Some(id));
}

#[tokio::test]
async fn sweep_deletes_unmatched_after_window() {
    let f = Fx::new().await;
    f.emit_meet(1, &meet_rec()).await;
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "unmatched");
    // The consumer stamps real time; the test's clock is the manual one.
    sqlx::query("UPDATE meetings.recording SET first_seen_at = $1")
        .bind(f.now())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.clock.advance(jiff::SignedDuration::from_hours(24 * 6));
    f.run_sweep().await;
    assert_eq!(f.count("recording").await, 1, "inside the seven days");
    f.clock.advance(jiff::SignedDuration::from_hours(24 * 2));
    f.run_sweep().await;
    assert_eq!(f.count("recording").await, 0);
    assert_eq!(
        f.count("recording_source").await,
        0,
        "the sources go with it"
    );
}

#[tokio::test]
async fn sweep_fetches_after_unskip() {
    let (f, _) = setup().await;
    f.svc
        .skip(
            &f.session(1, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "skipped");
    f.run_sweep().await;
    assert_eq!(
        f.rec(REC).await.status,
        "skipped",
        "still skipped: nothing to do"
    );
    f.svc
        .unskip(&f.session(1, Role::Member), "M-1", None)
        .await
        .unwrap();
    f.run_sweep().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert_eq!(
        rec.generation, 2,
        "a skipped recording starts a new generation"
    );
    assert_eq!(rec.skip_reason, None);
}

#[tokio::test]
async fn stored_then_skip_then_unskip_fetches_new_generation() {
    let (f, _) = setup().await;
    f.pump().await;
    let first = f.rec(REC).await;
    assert_eq!(first.status, "stored");
    f.svc
        .skip(
            &f.session(1, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    let purged = f.rec(REC).await;
    assert_eq!(purged.status, "purged");
    assert_eq!(purged.purge_reason.as_deref(), Some("meeting_ineligible"));
    assert!(f.files.purged_ids().contains(&first.file_id.unwrap()));
    f.svc
        .unskip(&f.session(1, Role::Member), "M-1", None)
        .await
        .unwrap();
    f.run_sweep().await;
    let second = f.rec(REC).await;
    assert_eq!(second.status, "stored");
    assert_eq!(second.generation, 2);
    assert_ne!(second.file_id, first.file_id, "a fresh copy");
    assert_eq!(second.purge_reason, None);
    assert_eq!(f.files.ingest_count(), 2);
    let versions: Vec<String> = f
        .files
        .ingests
        .lock()
        .unwrap()
        .iter()
        .map(|i| i.draft.version.clone())
        .collect();
    assert!(
        versions[0].ends_with("-g1") && versions[1].ends_with("-g2"),
        "every generation is a new ingest identity: {versions:?}"
    );
}

/// A fetch started (the ingest is in the ledger), Files published the file and the fetch died
/// before linking it; then the meeting was skipped. Returns the orphan's file id.
async fn crash_after_publish_then_skip(f: &Fx) -> Uuid {
    f.files
        .fail
        .lock()
        .unwrap()
        .push(wrapt_files_api::FilesError::Unavailable);
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "fetching", "the first attempt died mid-upload");
    let orphan = Uuid::now_v7();
    f.files.preload(
        "M-1",
        &format!("raw/{}-g1/source.mp4", rec.id),
        4096,
        orphan,
    );
    f.svc
        .skip(
            &f.session(1, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    orphan
}

#[tokio::test]
async fn crash_after_files_ready_then_skip_purges_unlinked_file() {
    let (f, _) = setup().await;
    let orphan = crash_after_publish_then_skip(&f).await;
    assert!(f.files.purged_ids().is_empty());
    f.run_sweep().await;
    assert!(
        f.files.purged_ids().contains(&orphan),
        "the unlinked file is purged"
    );
    assert_eq!(f.rec(REC).await.file_id, None);
    assert_eq!(
        f.count_where(
            "recording_ingest",
            "state = 'cleaned' AND file_id IS NOT NULL"
        )
        .await,
        1
    );
    f.run_sweep().await;
    assert_eq!(
        f.files
            .purged_ids()
            .iter()
            .filter(|p| **p == orphan)
            .count(),
        1,
        "once cleaned, the sweep leaves it alone"
    );
}

#[tokio::test]
async fn orphan_cleanup_survives_an_outage_longer_than_two_days() {
    let (f, _) = setup().await;
    let orphan = crash_after_publish_then_skip(&f).await;
    f.clock.advance(jiff::SignedDuration::from_hours(24 * 3));
    f.run_sweep().await;
    assert!(
        f.files.purged_ids().contains(&orphan),
        "the obligation outlives the old two-day window"
    );
}

#[tokio::test]
async fn orphan_cleanup_advances_past_the_first_batch() {
    let (f, meeting) = setup().await;
    f.ingest_only().await;
    sqlx::query(
        "INSERT INTO meetings.recording (id, meeting_id, provider, provider_ref, conference_key, \
           started_at, ended_at, provider_file_id, status, purge_reason, purged_at, first_seen_at, \
           created_at, updated_at) \
         SELECT gen_random_uuid(), $1, 'meet_native', 'conferenceRecords/b' || g || '/recordings/r' || g, \
           'meet:other-room', $2, $2, 'file-' || g, 'purged', 'retention', $2, $2, $2, $2 \
         FROM generate_series(1, 208) g",
    )
    .bind(meeting)
    .bind(f.now())
    .execute(f.test.admin())
    .await
    .unwrap();
    // 205 rows Files knows nothing about yet come first, three published files after them.
    sqlx::query(
        "INSERT INTO meetings.recording_ingest (recording_id, generation, owner_meeting_id, \
           owner_ref, ingest_ref, state, next_check_at, created_at, updated_at) \
         SELECT r.id, 1, $1, 'M-1', 'raw/' || r.id || '-g1/source.mp4', 'open', \
           $2::timestamptz - interval '2000 seconds' \
             + substring(r.provider_ref from 'r([0-9]+)$')::int * interval '1 second', $2, $2 \
         FROM meetings.recording r WHERE r.conference_key = 'meet:other-room'",
    )
    .bind(meeting)
    .bind(f.now())
    .execute(f.test.admin())
    .await
    .unwrap();
    let later: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.id FROM meetings.recording r WHERE r.conference_key = 'meet:other-room' \
         AND substring(r.provider_ref from 'r([0-9]+)$')::int > 205 ORDER BY r.provider_ref",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(later.len(), 3);
    let mut files = Vec::new();
    for id in later {
        let file = Uuid::now_v7();
        f.files
            .preload("M-1", &format!("raw/{id}-g1/source.mp4"), 4096, file);
        files.push(file);
    }
    f.run_sweep().await;
    assert!(
        f.files.purged_ids().is_empty(),
        "the first batch is the unresolved rows"
    );
    f.run_sweep().await;
    let mut purged = f.files.purged_ids();
    purged.sort_unstable();
    files.sort_unstable();
    assert_eq!(
        purged, files,
        "the later rows are reached, unresolved rows moved on"
    );
}

#[tokio::test]
async fn fetching_row_without_job_is_reenqueued() {
    let (f, _) = setup().await;
    f.ingest_only().await;
    // The job is gone (a lost queue) while the row says it is being fetched.
    sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
        .bind(FETCH_RECORDING_KIND)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.sql(
        "UPDATE meetings.recording SET status = 'fetching' WHERE meeting_id = $1",
        f.live_meetings().await[0],
    )
    .await;
    assert!(f.jobs_of(FETCH_RECORDING_KIND).await.is_empty());
    f.run_sweep().await;
    assert_eq!(f.rec(REC).await.status, "stored");
}

#[tokio::test]
async fn discovered_waiting_for_classification_is_fetched_after_classification() {
    let (f, id) = setup().await;
    f.sql(
        "UPDATE meetings.meeting SET insights_state = 'awaiting_classification' WHERE id = $1",
        id,
    )
    .await;
    f.pump().await;
    f.run_sweep().await;
    assert_eq!(f.rec(REC).await.status, "discovered");
    assert_eq!(f.meet.download_count(), 0);
    f.sql(
        "UPDATE meetings.meeting SET insights_state = 'none' WHERE id = $1",
        id,
    )
    .await;
    f.run_sweep().await;
    assert_eq!(f.rec(REC).await.status, "stored");
}

// ---- consent ----------------------------------------------------------------------------

async fn with_people(f: &Fx, id: Uuid) {
    f.add_participant(id, "Ben Example", "ben@wrapt.example", Some(2), true)
        .await;
    f.add_participant(id, "Pat Example", "pat@northwind.example", None, false)
        .await;
    sqlx::query(
        "INSERT INTO meetings.participant (id, meeting_id, display_name, email, internal, role, is_room) \
         VALUES ($1, $2, 'Room', 'room-4@wrapt.example', true, 'invitee', true)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn consent_rows_written_once_per_participant_after_store() {
    let (f, id) = setup().await;
    with_people(&f, id).await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "stored");
    assert!(rec.consent_recorded_at.is_some());
    let mut written = f.privacy.consents.lock().unwrap().clone();
    written.sort_by(|a, b| a.subject_ref.cmp(&b.subject_ref));
    let subjects: Vec<&str> = written.iter().map(|c| c.subject_ref.as_str()).collect();
    assert_eq!(
        subjects,
        [
            "ada@wrapt.example",
            "ben@wrapt.example",
            "pat@northwind.example"
        ],
        "internal and external people by email, never rooms"
    );
    let ada = &written[0];
    assert_eq!(ada.purpose, ConsentPurpose::MeetingRecording);
    assert_eq!(ada.state, ConsentState::NoticeGiven);
    assert_eq!(ada.source, "meet_native");
    assert_eq!(ada.recorded_by, None);
    assert_eq!(
        ada.idempotency_key.as_deref(),
        Some(format!("meetings:recording:{}:ada@wrapt.example", rec.id).as_str())
    );
    assert_eq!(ada.evidence["meeting"], "M-1");
    assert_eq!(ada.evidence["recording_id"], rec.id.to_string());
    assert_eq!(ada.evidence["notice"], "platform_recording_indicator");
    assert_eq!(ada.evidence["started_at"], "2026-10-20T10:02:00Z");
    assert_eq!(ada.evidence["ended_at"], "2026-10-20T10:28:00Z");
    // A sweep finds nothing to add.
    f.run_sweep().await;
    assert_eq!(f.privacy.consents.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn consent_partial_failure_then_retry_writes_no_duplicates() {
    let (f, id) = setup().await;
    with_people(&f, id).await;
    f.privacy
        .fail_once
        .lock()
        .unwrap()
        .push("ben@wrapt.example".to_owned());
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(
        rec.status, "stored",
        "a consent failure never fails the stored recording"
    );
    assert!(
        rec.consent_recorded_at.is_none(),
        "not every participant succeeded"
    );
    f.run_sweep().await;
    let rec = f.rec(REC).await;
    assert!(rec.consent_recorded_at.is_some());
    let mut subjects: Vec<String> = f
        .privacy
        .consents
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.subject_ref.clone())
        .collect();
    subjects.sort();
    assert_eq!(
        subjects,
        [
            "ada@wrapt.example",
            "ben@wrapt.example",
            "pat@northwind.example"
        ],
        "exactly one row per participant"
    );
}

// ---- the Google reconnect prompt --------------------------------------------------------

const MEET_SCOPE: &str = "https://www.googleapis.com/auth/meetings.space.readonly";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.meet.readonly";
const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.readonly";

fn google_connection(owner: u128, scopes: &[&str]) -> wrapt_integrations_api::Connection {
    let mut c = super::support::integrations::connection(
        "google",
        Some(super::support::user(owner).as_uuid()),
        "active",
    );
    c.id = wrapt_integrations_api::ConnectionId::from_uuid(connection_of(owner));
    c.granted_scopes = scopes.iter().map(|s| (*s).to_owned()).collect();
    c
}

fn raised(f: &Fx) -> Vec<wrapt_shell_api::InboxDraft> {
    f.inbox
        .raised
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d.type_id == "meetings.reconnect_google")
        .cloned()
        .collect()
}

#[tokio::test]
async fn reconnect_prompt_raised_once_for_connection_without_scopes() {
    let f = Fx::new().await;
    f.integrations
        .connections
        .lock()
        .unwrap()
        .push(google_connection(1, &[CALENDAR_SCOPE]));
    // Only one of the two new scopes counts as missing the other.
    f.integrations
        .connections
        .lock()
        .unwrap()
        .push(google_connection(2, &[CALENDAR_SCOPE, MEET_SCOPE]));
    f.run_reconnect().await;
    let drafts = raised(&f);
    assert_eq!(drafts.len(), 2);
    let ada = drafts
        .iter()
        .find(|d| d.recipients == [super::support::user(1)])
        .unwrap();
    assert_eq!(ada.title, "Reconnect Google to attach your Meet recordings");
    assert!(ada.body_md.contains("/settings/connections"));
    assert_eq!(
        ada.dedupe_key.as_deref(),
        Some(format!("reconnect:{}", super::support::user(1).as_uuid()).as_str())
    );
    // A person is asked once.
    f.run_reconnect().await;
    assert_eq!(raised(&f).len(), 2);
    let prompted: i64 = f
        .count_where("user_pref", "reconnect_google_prompted_at IS NOT NULL")
        .await;
    assert_eq!(prompted, 2);
}

#[tokio::test]
async fn reconnect_prompt_not_raised_with_scopes() {
    let f = Fx::new().await;
    f.integrations
        .connections
        .lock()
        .unwrap()
        .push(google_connection(
            1,
            &[CALENDAR_SCOPE, MEET_SCOPE, DRIVE_SCOPE],
        ));
    let mut broken = google_connection(2, &[CALENDAR_SCOPE]);
    broken.status = wrapt_integrations_api::Status::NeedsReauth;
    f.integrations.connections.lock().unwrap().push(broken);
    f.run_reconnect().await;
    assert!(
        raised(&f).is_empty(),
        "granted, or not active: no prompt here"
    );
}

#[tokio::test]
async fn reconnect_prompt_resolved_on_connected_with_scopes() {
    let f = Fx::new().await;
    f.integrations
        .connections
        .lock()
        .unwrap()
        .push(google_connection(1, &[CALENDAR_SCOPE]));
    f.run_reconnect().await;
    assert_eq!(raised(&f).len(), 1);
    let key = format!("reconnect:{}", super::support::user(1).as_uuid());
    // Reconnected, but the person unticked the new scopes again: the item stays.
    f.emit_connected(1).await;
    f.drain_events().await;
    assert!(
        !f.inbox
            .resolved
            .lock()
            .unwrap()
            .contains(&("meetings.reconnect_google".to_owned(), key.clone()))
    );
    // Reconnected with both scopes: resolved.
    *f.integrations.connections.lock().unwrap() = vec![google_connection(
        1,
        &[CALENDAR_SCOPE, MEET_SCOPE, DRIVE_SCOPE],
    )];
    f.emit_connected(1).await;
    f.drain_events().await;
    assert!(
        f.inbox
            .resolved
            .lock()
            .unwrap()
            .contains(&("meetings.reconnect_google".to_owned(), key))
    );
}

// ---- recorder health --------------------------------------------------------------------

#[tokio::test]
async fn recorder_lists_zoom_health() {
    use wrapt_integrations_api::StreamStatus;
    let f = Fx::new().await;
    let ask = f.session(1, Role::Member);
    let zoom = |s: &wrapt_meetings_api::dto::RecorderStatus| {
        s.connections
            .iter()
            .find(|c| c.provider == "zoom")
            .cloned()
            .expect("a zoom entry")
    };
    let none = zoom(&f.svc.recorder(&ask, None).await.unwrap());
    assert_eq!(none.status, "not_connected");
    assert_eq!(none.configured, Some(false));
    assert_eq!(none.last_sync_at, None);

    let synced: Timestamp = "2026-10-20T09:00:00Z".parse().unwrap();
    let mut c = super::support::integrations::connection("zoom", None, "active");
    c.streams.push(StreamStatus {
        stream: "zoom_recording".to_owned(),
        status: "idle".to_owned(),
        last_success_at: Some(synced),
        last_run_at: Some(synced),
        last_error: None,
    });
    f.integrations.connections.lock().unwrap().push(c);
    let ok = zoom(&f.svc.recorder(&ask, None).await.unwrap());
    assert_eq!(ok.status, "connected");
    assert_eq!(ok.configured, Some(true));
    assert_eq!(ok.last_sync_at, Some(synced));

    f.integrations.connections.lock().unwrap()[0].status =
        wrapt_integrations_api::Status::NeedsReauth;
    assert_eq!(
        zoom(&f.svc.recorder(&ask, None).await.unwrap()).status,
        "attention"
    );
    let _ = json!({});
}
