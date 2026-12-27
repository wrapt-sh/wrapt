//! The stream `zoom_recording` (CC1b D7) against the fake Zoom: paging, windows, catch-up after
//! an outage, unfinished instances, versions and minimised payloads.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::json;
use support::{DEMO, OLD, PROCESSING, Rig, STD_0, STD_1, days_ago, ts, ts_plus, uuids};
use wrapt_integrations_api::sdk::{CallOutcome, ConnectorError, SyncMode};
use wrapt_integrations_zoom::fake::{FileSeed, RecordingSeed};

fn set(items: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = items.iter().map(|s| (*s).to_owned()).collect();
    v.sort();
    v
}

fn recording_requests(rig: &Rig) -> Vec<wrapt_integrations_zoom::fake::LoggedRequest> {
    rig.fake
        .requests()
        .into_iter()
        .filter(|r| r.path.starts_with("/v2/users/") && r.path.ends_with("/recordings"))
        .collect()
}

#[tokio::test]
async fn stream_emits_instances_with_all_mp4_completed_only() {
    let rig = Rig::new().await;
    // A recording with only a transcript has no video: nothing to fetch.
    rig.fake.add_recording(RecordingSeed {
        host_id: "u-ben".to_owned(),
        topic: "Fictional Notes Only".to_owned(),
        meeting_id: 85_000_000_005,
        uuid: "txt-20261027-FFF==".to_owned(),
        start: ts("2026-10-27T11:00:00Z"),
        duration_min: 10,
        files: vec![FileSeed {
            file_type: "TRANSCRIPT".to_owned(),
            ..FileSeed::mp4(
                "f-txt",
                "completed",
                ts("2026-10-27T11:00:00Z"),
                ts("2026-10-27T11:10:00Z"),
            )
        }],
    });
    let conn = rig.conn();
    let run = rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    assert_eq!(
        run.uuids(),
        set(&[STD_0, STD_1, DEMO]),
        "the processing MP4 and the video-less instance wait; the old one is outside 30 days"
    );
    // The event lists every completed file of the instance, not only the videos.
    let std1 = run
        .items
        .iter()
        .find(|i| i.payload_json().unwrap()["meeting_uuid"] == STD_1)
        .unwrap();
    let files = std1.payload_json().unwrap()["files"].clone();
    let types: BTreeSet<&str> = files
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["file_type"].as_str().unwrap())
        .collect();
    assert_eq!(types, BTreeSet::from(["MP4", "M4A", "TRANSCRIPT"]));
    // The processing instance is remembered; the video-less one is not.
    let cursor = run.cursor.unwrap();
    let pending: Vec<&String> = cursor["pending"].as_object().unwrap().keys().collect();
    assert_eq!(pending, [PROCESSING]);
}

#[tokio::test]
async fn users_and_recordings_are_paged() {
    let rig = Rig::new().await;
    rig.fake.set_page_cap(1);
    let conn = rig.conn();
    let run = rig.run(&conn, SyncMode::Backfill, 100, None, None).await;
    assert_eq!(run.uuids(), set(&[STD_0, STD_1, DEMO]));
    let users = rig.fake.requests_to("/v2/users");
    let listings: Vec<_> = users.iter().filter(|r| r.path == "/v2/users").collect();
    assert_eq!(listings.len(), 3, "three users, one a page");
    assert_eq!(listings[0].param("status"), Some("active"));
    assert_eq!(listings[0].param("page_size"), Some("300"));
    assert_eq!(listings[0].param("next_page_token"), None);
    assert!(listings[1].param("next_page_token").is_some());
    assert!(listings[2].param("next_page_token").is_some());
    // Ada has two meetings in the first chunk (2026-09-28..2026-10-27): two pages, the second
    // with the token; the one-day second chunk (2026-10-28) is one more call.
    let ada: Vec<_> = recording_requests(&rig)
        .into_iter()
        .filter(|r| r.path == "/v2/users/u-ada/recordings")
        .collect();
    assert_eq!(ada.len(), 3);
    assert_eq!(ada[0].param("next_page_token"), None);
    assert!(ada[1].param("next_page_token").is_some());
    assert_eq!(ada[1].param("from"), ada[0].param("from"));
    assert_eq!(ada[2].param("from"), Some("2026-10-28"));
    assert_eq!(ada[2].param("next_page_token"), None);
    assert_eq!(ada[0].param("page_size"), Some("300"));
}

#[tokio::test]
async fn incremental_window_starts_two_days_before_budget_since_and_splits_by_30_days() {
    let rig = Rig::with_backfill_days(90).await;
    let conn = rig.conn();
    // since = 2026-10-27T09:30Z -> from = 2026-10-25; to = today (2026-10-28).
    let since = ts("2026-10-27T09:30:00Z");
    rig.run(&conn, SyncMode::Incremental, 50, Some(since), None)
        .await;
    let reqs = recording_requests(&rig);
    assert_eq!(reqs.len(), 3, "one call per user");
    for r in &reqs {
        assert_eq!(r.param("from"), Some("2026-10-25"), "{r:?}");
        assert_eq!(r.param("to"), Some("2026-10-28"));
    }

    // No watermark yet: two days before today.
    let fresh = Rig::with_backfill_days(90).await;
    let conn = fresh.conn();
    fresh
        .run(&conn, SyncMode::Incremental, 50, None, None)
        .await;
    assert_eq!(
        recording_requests(&fresh)[0].param("from"),
        Some("2026-10-26")
    );

    // A watermark older than the horizon is clamped to `now - backfill_days`.
    let clamped = Rig::with_backfill_days(30).await;
    let conn = clamped.conn();
    clamped
        .run(
            &conn,
            SyncMode::Incremental,
            50,
            Some(days_ago(clamped.now(), 200)),
            None,
        )
        .await;
    assert_eq!(
        recording_requests(&clamped)[0].param("from"),
        Some("2026-09-28")
    );

    // A 90-day backfill is split into calls of at most 30 days (the fake refuses a wider range).
    let wide = Rig::with_backfill_days(90).await;
    let conn = wide.conn();
    let run = wide.run(&conn, SyncMode::Backfill, 100, None, None).await;
    let ada: Vec<(String, String)> = recording_requests(&wide)
        .into_iter()
        .filter(|r| r.path == "/v2/users/u-ada/recordings")
        .map(|r| {
            (
                r.param("from").unwrap().to_owned(),
                r.param("to").unwrap().to_owned(),
            )
        })
        .collect();
    let want: Vec<(String, String)> = [
        ("2026-07-30", "2026-08-28"),
        ("2026-08-29", "2026-09-27"),
        ("2026-09-28", "2026-10-27"),
        ("2026-10-28", "2026-10-28"),
    ]
    .iter()
    .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
    .collect();
    assert_eq!(ada, want);
    assert!(
        run.uuids().contains(&OLD.to_owned()),
        "the September recording is inside 90 days"
    );
}

#[tokio::test]
async fn catch_up_after_outage_longer_than_two_days() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    // The last successful run began a week ago: the window reaches back to 2026-10-19 and finds
    // the 20 October instance; a one-day-old watermark does not.
    let week = days_ago(rig.now(), 7);
    let run = rig
        .run(&conn, SyncMode::Incremental, 50, Some(week), None)
        .await;
    assert_eq!(run.uuids(), set(&[STD_0, STD_1, DEMO]));
    assert_eq!(
        recording_requests(&rig)[0].param("from"),
        Some("2026-10-19")
    );

    let recent = Rig::new().await;
    let conn = recent.conn();
    let run = recent
        .run(
            &conn,
            SyncMode::Incremental,
            50,
            Some(days_ago(recent.now(), 1)),
            None,
        )
        .await;
    assert_eq!(run.uuids(), set(&[STD_1, DEMO]), "the 20th is outside");
}

#[tokio::test]
async fn processing_instance_is_rechecked_by_uuid_until_complete() {
    let rig = Rig::new().await;
    // An instance from ten days ago whose video is still processing: outside every incremental
    // window, so only the by-UUID re-read can find it again.
    let start = ts("2026-10-18T13:00:00Z");
    rig.fake.add_recording(RecordingSeed {
        host_id: "u-ada".to_owned(),
        topic: "Fictional Late Upload".to_owned(),
        meeting_id: 86_000_000_006,
        uuid: "late-20261018-GGG==".to_owned(),
        start,
        duration_min: 20,
        files: vec![FileSeed::mp4(
            "f-late",
            "processing",
            start,
            ts_plus(start, 1200),
        )],
    });
    let conn = rig.conn();
    let first = rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    assert!(!first.uuids().contains(&"late-20261018-GGG==".to_owned()));
    let cursor = first.cursor.clone().unwrap();
    assert!(cursor["pending"]["late-20261018-GGG=="].is_object());

    // Next run (incremental, window starts 2026-10-26): still processing, re-read by UUID.
    let second = rig
        .run(
            &conn,
            SyncMode::Incremental,
            50,
            Some(ts("2026-10-28T09:00:00Z")),
            first.cursor.clone(),
        )
        .await;
    assert!(second.uuids().is_empty(), "{:?}", second.uuids());
    let rereads = |rig: &Rig| {
        rig.fake
            .requests()
            .into_iter()
            .filter(|r| r.path == "/v2/meetings/late-20261018-GGG==/recordings")
            .count()
    };
    assert_eq!(rereads(&rig), 1);

    // Zoom finishes: the next run emits it and forgets it.
    assert!(
        rig.fake
            .set_file_status("late-20261018-GGG==", "f-late", "completed")
    );
    let third = rig
        .run(
            &conn,
            SyncMode::Incremental,
            50,
            Some(ts("2026-10-28T09:30:00Z")),
            second.cursor.clone(),
        )
        .await;
    assert_eq!(third.uuids(), ["late-20261018-GGG=="]);
    assert_eq!(rereads(&rig), 2);
    assert!(
        third.cursor.unwrap()["pending"]
            .as_object()
            .unwrap()
            .get("late-20261018-GGG==")
            .is_none()
    );
}

#[tokio::test]
async fn pending_instance_is_dropped_after_seven_days_or_when_zoom_forgets_it() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    let first = rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    assert!(first.cursor.as_ref().unwrap()["pending"][PROCESSING].is_object());

    // Eight days later it is not read by UUID any more.
    let later = rig.conn_at(ts_plus(rig.now(), 8 * 86_400));
    let before = rig.fake.requests_to("/v2/meetings/").len();
    let second = rig
        .run(
            &later,
            SyncMode::Incremental,
            50,
            None,
            first.cursor.clone(),
        )
        .await;
    assert_eq!(rig.fake.requests_to("/v2/meetings/").len(), before);
    assert!(
        second.cursor.unwrap()["pending"]
            .as_object()
            .unwrap()
            .is_empty()
    );

    // A recording Zoom deleted (404) is forgotten at once.
    let rig = Rig::new().await;
    let conn = rig.conn();
    let first = rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    rig.fake.remove_recording(PROCESSING);
    let second = rig
        .run(&conn, SyncMode::Incremental, 50, None, first.cursor)
        .await;
    assert!(
        second.cursor.unwrap()["pending"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn stream_version_changes_when_a_file_completes() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    let first = rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    let version_of = |run: &support::Run, uuid: &str| {
        run.items
            .iter()
            .find(|i| i.payload_json().unwrap()["meeting_uuid"] == uuid)
            .map(|i| i.version)
    };
    let v1 = version_of(&first, DEMO).unwrap();
    // Two MP4 parts completed; the later part ended 15:00:00Z.
    assert_eq!(
        v1,
        ts("2026-10-26T15:00:00Z").as_jiff().as_millisecond() * 1000 + 2
    );
    assert_eq!(
        first.items[0].subject_key.split(':').next(),
        Some("zoom"),
        "{}",
        first.items[0].subject_key
    );

    // An unchanged re-read emits nothing.
    let again = rig
        .run(&conn, SyncMode::Reconcile, 50, None, first.cursor.clone())
        .await;
    assert!(again.items.is_empty());

    // A third part is added and still processing: nothing is emitted while it is.
    rig.fake.add_file(
        DEMO,
        FileSeed::mp4(
            "f-dem-1-part3",
            "processing",
            ts("2026-10-26T15:01:00Z"),
            ts("2026-10-26T15:20:00Z"),
        ),
    );
    let waiting = rig
        .run(&conn, SyncMode::Reconcile, 50, None, again.cursor.clone())
        .await;
    assert!(waiting.items.is_empty());
    assert!(waiting.cursor.as_ref().unwrap()["pending"][DEMO].is_object());

    // It completes: the instance is emitted again with a higher version.
    rig.fake.set_file_status(DEMO, "f-dem-1-part3", "completed");
    let done = rig
        .run(&conn, SyncMode::Reconcile, 50, None, waiting.cursor.clone())
        .await;
    assert_eq!(done.uuids(), [DEMO]);
    let v2 = version_of(&done, DEMO).unwrap();
    assert_eq!(
        v2,
        ts("2026-10-26T15:20:00Z").as_jiff().as_millisecond() * 1000 + 3
    );
    assert!(v2 > v1);
    assert!(
        done.cursor.unwrap()["pending"]
            .as_object()
            .unwrap()
            .get(DEMO)
            .is_none()
    );
}

#[tokio::test]
async fn item_has_no_topic_host_or_email() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    let run = rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    assert!(!run.items.is_empty());
    let mut forbidden = rig.fake.topics();
    forbidden.extend(rig.fake.personal_strings());
    forbidden.extend(
        [
            "download",
            "play_url",
            "share_url",
            "topic",
            "host",
            "email",
            "password",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    for item in &run.items {
        let payload = item.payload_json().unwrap();
        let text = payload.to_string();
        for word in &forbidden {
            assert!(!text.contains(word.as_str()), "{word} in {text}");
        }
        let mut keys: Vec<&str> = payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "connection_id",
                "files",
                "meeting_id",
                "meeting_uuid",
                "start_time"
            ]
        );
        assert_eq!(item.event_type(), "integrations.zoom_recording.synced");
        assert!(
            item.subject_key
                .starts_with(&format!("zoom:{}:recording:", rig.fake.account_id()))
        );
        for file in payload["files"].as_array().unwrap() {
            for key in file.as_object().unwrap().keys() {
                assert!(
                    [
                        "id",
                        "recording_type",
                        "file_type",
                        "file_extension",
                        "file_size",
                        "recording_start",
                        "recording_end"
                    ]
                    .contains(&key.as_str()),
                    "{key}"
                );
            }
        }
    }
    // The cursor holds ids and times too, never a topic or a person.
    let cursor = run.cursor.unwrap().to_string();
    for word in rig
        .fake
        .topics()
        .iter()
        .chain(rig.fake.personal_strings().iter())
    {
        assert!(!cursor.contains(word.as_str()), "{word} in the cursor");
    }
}

#[tokio::test]
async fn unchanged_instances_are_not_emitted_again() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    let first = rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    assert_eq!(first.items.len(), 3);
    let second = rig
        .run(
            &conn,
            SyncMode::Incremental,
            50,
            Some(rig.now()),
            first.cursor,
        )
        .await;
    assert!(second.items.is_empty());
}

#[tokio::test]
async fn run_resumes_across_calls_when_the_budget_is_hit() {
    let rig = Rig::new().await;
    rig.fake.set_page_cap(1);
    let conn = rig.conn();
    let whole = rig.run(&conn, SyncMode::Backfill, 1000, None, None).await;
    assert_eq!(whole.calls, 1);

    let rig2 = Rig::new().await;
    rig2.fake.set_page_cap(1);
    let conn = rig2.conn();
    let steps = rig2.run(&conn, SyncMode::Backfill, 1, None, None).await;
    assert!(steps.calls > 3, "one provider page a call: {}", steps.calls);
    assert_eq!(steps.uuids(), whole.uuids());
    let unique: BTreeSet<_> = steps.uuids().into_iter().collect();
    assert_eq!(unique.len(), steps.items.len(), "no item twice");
    // The continuation of a run keeps the window it computed, even a day later.
    let rig3 = Rig::new().await;
    let first = rig3
        .sync(&rig3.conn(), SyncMode::Backfill, None, rig3.budget(1, None))
        .await
        .unwrap();
    assert!(!first.done);
    let next_day = rig3.conn_at(ts_plus(rig3.now(), 86_400));
    let calls_before = rig3.fake.requests().len();
    rig3.sync(
        &next_day,
        SyncMode::Backfill,
        first.cursor,
        rig3.budget(50, None),
    )
    .await
    .unwrap();
    for r in rig3.fake.requests().into_iter().skip(calls_before) {
        if r.path.ends_with("/recordings") && r.path.starts_with("/v2/users/") {
            assert_eq!(r.param("to"), Some("2026-10-28"), "{r:?}");
        }
    }
}

#[tokio::test]
async fn rate_limit_honours_retry_after() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    // The token is minted before the rate limit applies (it is not an API request).
    rig.fake.rate_limit_next(7);
    let error = rig
        .sync(&conn, SyncMode::Backfill, None, rig.budget(10, None))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
    assert!(rig.gate.outcomes.lock().unwrap().iter().any(|o| matches!(
        o,
        CallOutcome::RateLimited { retry_after } if *retry_after == Duration::from_secs(7)
    )));
    // The gate was asked for the shared API bucket at the design rate.
    let admitted = rig.gate.admitted.lock().unwrap().clone();
    assert!(
        admitted.contains(&("zoom:api".to_owned(), 600)),
        "{admitted:?}"
    );
}

#[tokio::test]
async fn server_errors_are_transient_and_later_failures_keep_the_pages_read() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    rig.fake.fail_next(503);
    let error = rig
        .sync(&conn, SyncMode::Backfill, None, rig.budget(10, None))
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Transient(_)), "{error:?}");

    // A failure after some pages hands over what was read and a cursor to continue from.
    let rig = Rig::new().await;
    let conn = rig.conn();
    let fake = rig.fake.clone();
    rig.gate.on_admit(move |n| {
        if n == 4 {
            fake.fail_next(503);
        }
    });
    let first = rig
        .sync(&conn, SyncMode::Backfill, None, rig.budget(50, None))
        .await
        .unwrap();
    assert!(!first.done, "the run stopped at the failure");
    let rest = rig
        .run(&conn, SyncMode::Backfill, 50, None, first.cursor.clone())
        .await;
    let mut all = uuids(&first.items);
    all.extend(rest.uuids());
    all.sort();
    assert_eq!(all, set(&[STD_0, STD_1, DEMO]));
}

#[tokio::test]
async fn an_unknown_stream_is_refused() {
    use wrapt_integrations_api::sdk::SyncSource as _;
    let rig = Rig::new().await;
    let error = rig
        .connector
        .sync(
            &rig.conn(),
            "nope",
            SyncMode::Backfill,
            None,
            rig.budget(1, None),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Permanent { code, .. } if code == "unknown_stream"));
    assert_eq!(
        rig.connector.poll_every("zoom_recording"),
        Some(Duration::from_secs(900))
    );
    assert_eq!(rig.connector.poll_every("nope"), None);
    let _ = json!({});
}
