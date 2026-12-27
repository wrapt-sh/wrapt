//! The stream `google_meet_recording` (CC1b D6): scopes, windows, the pending set and the
//! minimised item.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use serde_json::json;
use support::*;
use wrapt_integrations_api::sdk::SyncMode;
use wrapt_integrations_google::fake::MeetRecordingSeed;
use wrapt_integrations_google::{CALENDAR_SCOPE, DRIVE_MEET_SCOPE, MEET_SCOPE};

const NOW: &str = "2026-11-02T09:00:00Z";

fn names(items: &[wrapt_integrations_api::sdk::NormalizedItem]) -> Vec<String> {
    let mut v: Vec<String> = recordings(items)
        .iter()
        .map(|r| r.recording.name.clone())
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn scopes_request_meet_and_drive_but_require_calendar_only() {
    let w = World::new().await;
    let connector = w.dyn_connector();
    let oauth = connector.oauth().unwrap();
    let scopes = oauth.scopes();
    assert!(scopes.contains(&MEET_SCOPE.to_owned()));
    assert!(scopes.contains(&DRIVE_MEET_SCOPE.to_owned()));
    assert!(scopes.contains(&CALENDAR_SCOPE.to_owned()));
    assert_eq!(
        MEET_SCOPE,
        "https://www.googleapis.com/auth/meetings.space.readonly"
    );
    assert_eq!(
        DRIVE_MEET_SCOPE,
        "https://www.googleapis.com/auth/drive.meet.readonly"
    );
    assert_eq!(oauth.required_scopes(), vec![CALENDAR_SCOPE.to_owned()]);
    assert!(
        connector
            .descriptor()
            .streams
            .contains(&MEET_STREAM.to_owned())
    );
}

#[tokio::test]
async fn meet_stream_without_scopes_returns_empty_done_page() {
    let w = World::meet().await;
    w.fake.add_meet_recording(MeetRecordingSeed::new(
        "cr-1",
        "rec-1",
        "2026-11-01T10:00:00Z",
        "2026-11-01T10:30:00Z",
    ));
    w.grant_calendar_only();
    let cx = w.conn_ctx_at(NOW);
    let page = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap();
    assert!(page.done);
    assert!(page.items.is_empty());
    assert!(
        w.fake.requests_to("/v2").is_empty(),
        "no Meet call without the scopes"
    );
    assert!(w.gate.keys().is_empty());
}

#[tokio::test]
async fn meet_stream_emits_file_generated_recordings_only() {
    let w = World::meet().await;
    w.fake.add_meet_recording(MeetRecordingSeed::new(
        "cr-1",
        "rec-1",
        "2026-11-01T10:00:00Z",
        "2026-11-01T10:30:00Z",
    ));
    let mut pending = MeetRecordingSeed::new(
        "cr-2",
        "rec-2",
        "2026-11-01T11:00:00Z",
        "2026-11-01T11:30:00Z",
    );
    pending.state = "ENDED".to_owned();
    w.fake.add_meet_recording(pending);
    let cx = w.conn_ctx_at(NOW);
    let pages = w
        .meet_sync_all(&cx, SyncMode::Backfill, None, 20, None)
        .await;
    let items = all_items(&pages);
    assert_eq!(names(&items), ["conferenceRecords/cr-1/recordings/rec-1"]);
    let r = &recordings(&items)[0];
    assert_eq!(r.owner_user_id, OWNER);
    assert_eq!(r.connection_id, w.conn_id.as_uuid());
    assert_eq!(r.recording.conference_record, "conferenceRecords/cr-1");
    assert_eq!(r.recording.space, "spaces/sp-cr-1");
    assert_eq!(r.recording.meeting_code.as_deref(), Some("abc-cr-1"));
    assert_eq!(r.recording.drive_file_id, "file-rec-1");
    assert_eq!(r.recording.conference_start, ts("2026-11-01T10:00:00Z"));
    assert_eq!(r.recording.conference_end, ts("2026-11-01T10:30:00Z"));
    assert_eq!(
        items[0].subject_key,
        format!("google:{SUB}:meet_recording:rec-1")
    );
    assert_eq!(items[0].version, r.recording.end.as_jiff().as_millisecond());
    let cursor = pages.last().unwrap().cursor.clone().unwrap();
    assert!(
        cursor["pending"]["conferenceRecords/cr-2"].is_object(),
        "{cursor}"
    );
    assert!(
        cursor["pending"]["conferenceRecords/cr-1"].is_null(),
        "{cursor}"
    );
    assert!(
        cursor["seen"]["conferenceRecords/cr-1/recordings/rec-1"].is_string(),
        "{cursor}"
    );
    assert!(
        cursor.get("run").is_none(),
        "a resting cursor has no run: {cursor}"
    );
    let keys: Vec<String> = w.gate.keys().into_iter().map(|(k, _)| k).collect();
    assert!(keys.iter().all(|k| k == "google:meet"), "{keys:?}");
}

#[tokio::test]
async fn meet_stream_pages_conference_records_and_recordings() {
    let w = World::meet_with(|s| s.page_size = 2).await;
    for i in 0..5 {
        let mut seed = MeetRecordingSeed::new(
            &format!("cr-{i}"),
            &format!("rec-{i}a"),
            &format!("2026-11-01T1{i}:00:00Z"),
            &format!("2026-11-01T1{i}:30:00Z"),
        );
        seed.file = format!("file-{i}a");
        w.fake.add_meet_recording(seed);
        let mut second = MeetRecordingSeed::new(
            &format!("cr-{i}"),
            &format!("rec-{i}b"),
            &format!("2026-11-01T1{i}:00:00Z"),
            &format!("2026-11-01T1{i}:30:00Z"),
        );
        second.file = format!("file-{i}b");
        w.fake.add_meet_recording(second);
    }
    let cx = w.conn_ctx_at(NOW);
    let pages = w
        .meet_sync_all(&cx, SyncMode::Backfill, None, 100, None)
        .await;
    assert_eq!(recordings(&all_items(&pages)).len(), 10);
    assert_eq!(
        count_requests(&w.fake, "/v2/conferenceRecords"),
        3,
        "5 records, 2 a page"
    );
    let list_calls = w
        .fake
        .requests_to("/v2/conferenceRecords/cr-0/recordings")
        .len();
    assert_eq!(list_calls, 1);
    assert!(
        w.fake
            .requests_to("/v2/conferenceRecords")
            .iter()
            .all(|r| r.query_pairs().get("pageSize").is_none_or(|s| s == "2")),
        "pageSize follows the configured page size, at most 100"
    );
}

#[tokio::test]
async fn meet_stream_resumes_across_calls_when_the_budget_is_small() {
    let w = World::meet().await;
    for i in 0..4 {
        w.fake.add_meet_recording(MeetRecordingSeed::new(
            &format!("cr-{i}"),
            &format!("rec-{i}"),
            &format!("2026-11-01T0{i}:00:00Z"),
            &format!("2026-11-01T0{i}:30:00Z"),
        ));
    }
    let cx = w.conn_ctx_at(NOW);
    let pages = w
        .meet_sync_all(&cx, SyncMode::Backfill, None, 3, None)
        .await;
    assert!(pages.len() > 1, "a small budget splits the run");
    assert!(!pages[0].done);
    assert_eq!(recordings(&all_items(&pages)).len(), 4);
    assert_eq!(
        all_items(&pages).len(),
        names(&all_items(&pages)).len(),
        "no duplicate recording across pages"
    );
}

fn filter_of(w: &World) -> String {
    let calls = w.fake.requests_to("/v2/conferenceRecords");
    calls
        .iter()
        .rfind(|r| r.path == "/v2/conferenceRecords")
        .expect("a list call")
        .query_pairs()
        .get("filter")
        .cloned()
        .expect("a filter")
}

#[tokio::test]
async fn meet_stream_backfill_window_is_at_most_30_days() {
    let w = World::meet().await; // backfill_days defaults to 90
    let cx = w.conn_ctx_at(NOW);
    w.meet_sync_all(&cx, SyncMode::Backfill, None, 20, None)
        .await;
    assert_eq!(filter_of(&w), r#"end_time>="2026-10-03T09:00:00Z""#);

    let w = World::meet_with(|s| s.backfill_days = 7).await;
    let cx = w.conn_ctx_at(NOW);
    w.meet_sync_all(&cx, SyncMode::Backfill, None, 20, None)
        .await;
    assert_eq!(filter_of(&w), r#"end_time>="2026-10-26T09:00:00Z""#);
}

#[tokio::test]
async fn meet_stream_catches_up_after_three_day_outage_from_budget_since() {
    let w = World::meet().await;
    // Ended 31 Oct, 12:00: three days after the last successful run began.
    w.fake.add_meet_recording(MeetRecordingSeed::new(
        "cr-out",
        "rec-out",
        "2026-10-31T11:00:00Z",
        "2026-10-31T12:00:00Z",
    ));
    let cx = w.conn_ctx_at(NOW);
    let since = ts("2026-10-30T09:00:00Z");
    let page = w
        .meet_sync(&cx, SyncMode::Incremental, None, 20, Some(since))
        .await
        .unwrap();
    assert_eq!(
        names(&page.items),
        ["conferenceRecords/cr-out/recordings/rec-out"]
    );
    assert_eq!(
        filter_of(&w),
        r#"end_time>="2026-10-30T03:00:00Z""#,
        "since minus 6 h"
    );
}

#[tokio::test]
async fn meet_incremental_window_is_clamped_to_30_days_and_defaults_to_now() {
    let w = World::meet().await;
    let cx = w.conn_ctx_at(NOW);
    w.meet_sync(
        &cx,
        SyncMode::Incremental,
        None,
        20,
        Some(ts("2026-08-01T00:00:00Z")),
    )
    .await
    .unwrap();
    assert_eq!(filter_of(&w), r#"end_time>="2026-10-03T09:00:00Z""#);
    let w = World::meet().await;
    let cx = w.conn_ctx_at(NOW);
    w.meet_sync(&cx, SyncMode::Incremental, None, 20, None)
        .await
        .unwrap();
    assert_eq!(
        filter_of(&w),
        r#"end_time>="2026-11-02T03:00:00Z""#,
        "now minus 6 h"
    );
}

#[tokio::test]
async fn meet_recording_generated_after_window_found_through_pending_set() {
    let w = World::meet().await;
    let mut late = MeetRecordingSeed::new(
        "cr-late",
        "rec-late",
        "2026-10-20T10:00:00Z",
        "2026-10-20T11:00:00Z",
    );
    late.state = "ENDED".to_owned();
    w.fake.add_meet_recording(late);

    // First run, right after the meeting: the file is not generated yet.
    let cx = w.conn_ctx_at("2026-10-20T11:05:00Z");
    let first = w
        .meet_sync(&cx, SyncMode::Incremental, None, 20, None)
        .await
        .unwrap();
    assert!(recordings(&first.items).is_empty());
    let cursor = first.cursor.clone().unwrap();
    assert!(
        cursor["pending"]["conferenceRecords/cr-late"].is_object(),
        "{cursor}"
    );

    // Twelve days later the file is generated; the window no longer covers the meeting.
    w.fake.set_recording_state("rec-late", "FILE_GENERATED");
    let cx = w.conn_ctx_at("2026-11-02T09:00:00Z");
    let second = w
        .meet_sync(
            &cx,
            SyncMode::Incremental,
            Some(cursor),
            20,
            Some(ts("2026-11-02T08:45:00Z")),
        )
        .await
        .unwrap();
    assert_eq!(
        names(&second.items),
        ["conferenceRecords/cr-late/recordings/rec-late"]
    );
    let filter = filter_of(&w);
    assert_eq!(
        filter, r#"end_time>="2026-11-02T02:45:00Z""#,
        "the window excludes the meeting"
    );
    let after = second.cursor.unwrap();
    assert!(
        after["pending"]["conferenceRecords/cr-late"].is_null(),
        "{after}"
    );
    assert!(after["seen"]["conferenceRecords/cr-late/recordings/rec-late"].is_string());
}

#[tokio::test]
async fn meet_pending_entry_is_dropped_after_the_records_lifetime() {
    let w = World::meet().await;
    let mut stuck = MeetRecordingSeed::new(
        "cr-stuck",
        "rec-stuck",
        "2026-10-01T10:00:00Z",
        "2026-10-01T11:00:00Z",
    );
    stuck.state = "ENDED".to_owned();
    w.fake.add_meet_recording(stuck);
    let cx = w.conn_ctx_at("2026-10-02T09:00:00Z");
    let first = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap();
    let cursor = first.cursor.unwrap();
    assert!(cursor["pending"]["conferenceRecords/cr-stuck"].is_object());
    // 32 days after the conference started.
    let cx = w.conn_ctx_at("2026-11-02T09:00:00Z");
    let later = w
        .meet_sync(
            &cx,
            SyncMode::Incremental,
            Some(cursor),
            20,
            Some(ts("2026-11-02T08:45:00Z")),
        )
        .await
        .unwrap();
    assert!(later.items.is_empty());
    assert!(later.cursor.unwrap()["pending"]["conferenceRecords/cr-stuck"].is_null());
}

#[tokio::test]
async fn meet_reconcile_scans_30_day_horizon() {
    let w = World::meet().await;
    w.fake.add_meet_recording(MeetRecordingSeed::new(
        "cr-old",
        "rec-old",
        "2026-10-08T10:00:00Z",
        "2026-10-08T11:00:00Z",
    ));
    let cx = w.conn_ctx_at(NOW);
    let since = Some(ts("2026-11-01T09:00:00Z"));
    // An incremental run does not look that far back ...
    let inc = w
        .meet_sync(&cx, SyncMode::Incremental, None, 20, since)
        .await
        .unwrap();
    assert!(recordings(&inc.items).is_empty());
    // ... a reconcile does, whatever `since` says.
    let rec = w
        .meet_sync(&cx, SyncMode::Reconcile, None, 20, since)
        .await
        .unwrap();
    assert_eq!(
        names(&rec.items),
        ["conferenceRecords/cr-old/recordings/rec-old"]
    );
    let filters: Vec<String> = w
        .fake
        .requests_to("/v2/conferenceRecords")
        .iter()
        .filter(|r| r.path == "/v2/conferenceRecords")
        .filter_map(|r| r.query_pairs().get("filter").cloned())
        .collect();
    assert_eq!(filters[1], r#"end_time>="2026-10-03T09:00:00Z""#);
}

#[tokio::test]
async fn meet_stream_does_not_reemit_seen_recordings() {
    let w = World::meet().await;
    w.fake.add_meet_recording(MeetRecordingSeed::new(
        "cr-1",
        "rec-1",
        "2026-11-01T10:00:00Z",
        "2026-11-01T10:30:00Z",
    ));
    let cx = w.conn_ctx_at(NOW);
    let first = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap();
    assert_eq!(recordings(&first.items).len(), 1);
    let second = w
        .meet_sync(&cx, SyncMode::Reconcile, first.cursor.clone(), 20, None)
        .await
        .unwrap();
    assert!(second.items.is_empty());
    assert_eq!(
        second.cursor.unwrap()["seen"]["conferenceRecords/cr-1/recordings/rec-1"],
        first.cursor.unwrap()["seen"]["conferenceRecords/cr-1/recordings/rec-1"]
    );
}

#[tokio::test]
async fn meet_seen_entries_older_than_30_days_are_forgotten() {
    let w = World::meet().await;
    let cx = w.conn_ctx_at(NOW);
    let cursor = json!({"v": 1, "seen": {
        "conferenceRecords/old/recordings/r": "2026-09-01T10:00:00Z",
        "conferenceRecords/new/recordings/r": "2026-10-30T10:00:00Z",
    }});
    let page = w
        .meet_sync(&cx, SyncMode::Incremental, Some(cursor), 20, None)
        .await
        .unwrap();
    let seen = page.cursor.unwrap()["seen"].clone();
    assert!(
        seen["conferenceRecords/old/recordings/r"].is_null(),
        "{seen}"
    );
    assert!(
        seen["conferenceRecords/new/recordings/r"].is_string(),
        "{seen}"
    );
}

#[tokio::test]
async fn meet_item_has_no_title_name_or_email() {
    let w = World::meet().await;
    w.fake.add_meet_recording(MeetRecordingSeed::new(
        "cr-1",
        "rec-1",
        "2026-11-01T10:00:00Z",
        "2026-11-01T10:30:00Z",
    ));
    let cx = w.conn_ctx_at(NOW);
    let page = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap();
    let json = page.items[0].payload_json().unwrap();
    let mut keys: Vec<&str> = json["recording"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "conference_end",
            "conference_record",
            "conference_start",
            "drive_file_id",
            "end",
            "meeting_code",
            "name",
            "space",
            "start"
        ]
    );
    let text = json.to_string();
    for forbidden in [
        "@",
        "example",
        "meet.google.com",
        "title",
        "displayName",
        "email",
    ] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }
    assert!(text.len() < 64 * 1024);
}

#[tokio::test]
async fn meet_429_and_5xx_are_retried_through_the_gate() {
    use wrapt_integrations_api::sdk::ConnectorError;
    let w = World::meet().await;
    w.fake.add_meet_recording(MeetRecordingSeed::new(
        "cr-1",
        "rec-1",
        "2026-11-01T10:00:00Z",
        "2026-11-01T10:30:00Z",
    ));
    let cx = w.conn_ctx_at(NOW);
    w.fake.fail_next(1, 503);
    let error = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Transient(_)), "{error:?}");
    w.fake.fail_next(1, 429);
    let error = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::RateLimited { .. }),
        "{error:?}"
    );
    w.fake.rate_limit_next(1);
    let error = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::RateLimited { .. }),
        "{error:?}"
    );
    // The next run works and every call went through the gate under the Meet key.
    let page = w
        .meet_sync(&cx, SyncMode::Backfill, None, 20, None)
        .await
        .unwrap();
    assert_eq!(recordings(&page.items).len(), 1);
    assert!(
        w.gate
            .keys()
            .iter()
            .all(|(k, n)| k == "google:meet" && *n > 0)
    );
}

#[tokio::test]
async fn meet_fixture_file_loads() {
    use wrapt_integrations_google::fake::{FakeGoogle, Fixtures};
    let fake = FakeGoogle::start(Fixtures::meet()).await;
    assert_eq!(
        fake.meet_recordings(),
        [
            "conferenceRecords/cr-standup/recordings/rec-standup-1",
            "conferenceRecords/cr-planning/recordings/rec-planning-1"
        ]
    );
}
