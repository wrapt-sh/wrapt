//! The sync streams (ADR-0047 section 3): `granola_note` (backfill, reconcile in two passes) and
//! `granola_note_changes` (the poll), against the fake Granola API.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::json;
use support::{Rig, add_bulk_notes, note_ids, ts_plus};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{ConnectorError, SyncMode};
use wrapt_integrations_granola::fake::ids;

const NOTE: &str = "granola_note";
const CHANGES: &str = "granola_note_changes";

/// The summarised fixture notes of the Wrapt folder (subfolder included).
fn harness_notes() -> BTreeSet<String> {
    [
        ids::WEEKLY_1,
        ids::WEEKLY_2,
        ids::NORTHWIND_1,
        ids::NORTHWIND_2,
        ids::PRIVATE_FIELDS_NOTE,
        ids::CONTOSO_1,
        ids::CONTOSO_DEMO_A,
        ids::CONTOSO_DEMO_B,
        ids::LONG_NOTE,
        ids::ADHOC_NOTE,
        ids::IOS_NOTE,
        ids::LATE_20,
        ids::LATE_40,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn outside_the_folder() -> [&'static str; 4] {
    [
        ids::RESTRICTED_NOTE,
        ids::MARKETING_NOTE,
        ids::NO_FOLDER_NOTE,
        ids::UNSUMMARISED_NOTE,
    ]
}

fn minus(t: Timestamp, secs: i64) -> Timestamp {
    ts_plus(t, -secs)
}

#[tokio::test]
async fn backfill_returns_every_summarised_note_of_the_folder_page_by_page() {
    let rig = Rig::new().await;
    let bulk = add_bulk_notes(&rig.fake, 20);
    let conn = rig.ctx();

    let first = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, rig.budget(1, None))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 30, "a page of 30");
    assert!(!first.done);
    let cursor = first.cursor.clone().expect("a continuation cursor");
    assert_eq!(cursor["v"], 1);
    assert_eq!(cursor["pass"], "created");
    assert!(cursor["page"].is_string());

    // The continuation runs a day later and still uses the window of the first page.
    let later = rig.conn_at(
        json!({"folder_id": ids::WRAPT_FOLDER}),
        ts_plus(rig.now(), 86_400),
    );
    let second = rig
        .sync(
            &later,
            NOTE,
            SyncMode::Backfill,
            Some(cursor),
            rig.budget(1, None),
        )
        .await
        .unwrap();
    assert!(second.done);
    assert!(second.cursor.is_none());
    assert_eq!(second.items.len(), 3);
    let listings = rig.listings();
    assert_eq!(listings.len(), 2);
    assert_eq!(
        listings[0].param("created_after"),
        listings[1].param("created_after"),
        "continuations never recompute the window from a later clock"
    );

    let mut got = note_ids(&first.items);
    got.extend(note_ids(&second.items));
    let got: BTreeSet<String> = got.into_iter().collect();
    assert_eq!(got.len(), 33, "no note twice");
    let mut expected = harness_notes();
    expected.extend(bulk);
    assert_eq!(got, expected);
    for id in outside_the_folder() {
        assert!(!got.contains(id), "{id} must not be emitted");
    }
}

#[tokio::test]
async fn backfill_window_is_backfill_days() {
    let rig = Rig::new().await;
    // 30 days back: LATE_40 (created 40 days ago) is out, LATE_20 is in.
    let conn = rig.conn(json!({"folder_id": ids::WRAPT_FOLDER, "backfill_days": 30}));
    let (items, _) = rig.drain(&conn, NOTE, SyncMode::Backfill, 5, None).await;
    let got: BTreeSet<String> = note_ids(&items).into_iter().collect();
    assert!(got.contains(ids::LATE_20));
    assert!(!got.contains(ids::LATE_40));
    let expected = minus(rig.now(), 30 * 86_400).to_string();
    assert_eq!(
        rig.listings()[0].param("created_after"),
        Some(expected.as_str())
    );
}

#[tokio::test]
async fn a_bounded_run_stops_at_max_pages_and_resumes_from_the_cursor() {
    let rig = Rig::new().await;
    add_bulk_notes(&rig.fake, 70); // 83 notes: 3 pages of 30
    let conn = rig.ctx();
    let (items, calls) = rig.drain(&conn, NOTE, SyncMode::Backfill, 2, None).await;
    assert_eq!(calls, 2, "2 pages, then 1 page");
    assert_eq!(rig.listings().len(), 3);
    assert_eq!(items.len(), 83);

    // One call never reads more than max_pages pages.
    rig.fake.clear_requests();
    let page = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, rig.budget(2, None))
        .await
        .unwrap();
    assert_eq!(rig.listings().len(), 2);
    assert_eq!(page.items.len(), 60);
    assert!(!page.done);
}

#[tokio::test]
async fn a_run_reads_at_least_one_page_even_past_the_deadline() {
    let rig = Rig::new().await;
    add_bulk_notes(&rig.fake, 70);
    let conn = rig.ctx();
    let mut budget = rig.budget(10, None);
    budget.deadline = minus(rig.now(), 60);
    let page = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, budget)
        .await
        .unwrap();
    assert_eq!(rig.listings().len(), 1);
    assert_eq!(page.items.len(), 30);
    assert!(!page.done);
}

#[tokio::test]
async fn the_changes_stream_does_nothing_in_backfill_and_reconcile() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    for mode in [SyncMode::Backfill, SyncMode::Reconcile] {
        let page = rig
            .sync(
                &conn,
                CHANGES,
                mode,
                None,
                rig.budget(5, Some(minus(rig.now(), 3600))),
            )
            .await
            .unwrap();
        assert!(page.done, "{mode:?}");
        assert!(page.items.is_empty());
        assert!(page.cursor.is_none());
    }
    assert!(rig.fake.requests().is_empty(), "no provider call");
    assert_eq!(rig.gate.admissions(), 0);
}

#[tokio::test]
async fn the_note_stream_does_nothing_in_an_incremental_run() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let page = rig
        .sync(
            &conn,
            NOTE,
            SyncMode::Incremental,
            None,
            rig.budget(5, Some(minus(rig.now(), 3600))),
        )
        .await
        .unwrap();
    assert!(page.done && page.items.is_empty() && page.cursor.is_none());
    assert!(rig.fake.requests().is_empty());
}

#[tokio::test]
async fn the_poll_asks_for_what_changed_since_two_minutes_before_the_watermark() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let since = minus(rig.now(), 3600);
    // Edited 90 s before the watermark: inside the two-minute slack, so it is seen again.
    rig.fake.edit(ids::IOS_NOTE, minus(since, 90));
    // Edited 10 minutes before the watermark: already read by the previous poll.
    rig.fake.edit(ids::ADHOC_NOTE, minus(since, 600));
    // Edited after the watermark.
    rig.fake.edit(ids::WEEKLY_1, minus(rig.now(), 600));

    let (items, _) = rig
        .drain(&conn, CHANGES, SyncMode::Incremental, 5, Some(since))
        .await;
    let got: BTreeSet<String> = note_ids(&items).into_iter().collect();
    assert_eq!(
        got,
        BTreeSet::from([ids::IOS_NOTE.to_owned(), ids::WEEKLY_1.to_owned()])
    );
    let listings = rig.listings();
    assert_eq!(
        listings[0].param("updated_after"),
        Some(minus(since, 120).to_string().as_str())
    );
    assert_eq!(listings[0].param("folder_id"), Some(ids::WRAPT_FOLDER));
    assert!(listings[0].param("created_after").is_none());
}

#[tokio::test]
async fn reconcile_pass_two_finds_a_late_share_inside_the_lookback_only() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let now = rig.now();
    // The watermark is the previous run's start; the late shares changed nothing since then.
    rig.fake.share_late(ids::LATE_20, now);
    rig.fake.share_late(ids::LATE_40, now);
    let since = minus(now, 86_400);

    let (items, _) = rig
        .drain(&conn, NOTE, SyncMode::Reconcile, 5, Some(since))
        .await;
    let got: BTreeSet<String> = note_ids(&items).into_iter().collect();
    assert!(
        got.contains(ids::LATE_20),
        "created 20 days ago, look-back 30"
    );
    assert!(
        !got.contains(ids::LATE_40),
        "created 40 days ago is outside the documented horizon"
    );
    let listings = rig.listings();
    assert_eq!(
        listings[0].param("updated_after"),
        Some(since.to_string().as_str()),
        "pass 1 reads what changed since the watermark"
    );
    assert!(listings.iter().any(|l| l.param("created_after")
        == Some(minus(now, 30 * 86_400).to_string().as_str())));

    // A longer look-back reaches the 40-day-old one.
    rig.fake.clear_requests();
    let wide = rig.conn(json!({"folder_id": ids::WRAPT_FOLDER, "reconcile_lookback_days": 60}));
    let (items, _) = rig
        .drain(&wide, NOTE, SyncMode::Reconcile, 5, Some(since))
        .await;
    assert!(note_ids(&items).iter().any(|n| n == ids::LATE_40));
}

#[tokio::test]
async fn reconcile_pass_two_does_not_emit_what_pass_one_emitted() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let now = rig.now();
    let since = minus(now, 86_400);
    rig.fake.edit(ids::IOS_NOTE, minus(now, 3600));
    rig.fake.edit(ids::ADHOC_NOTE, minus(now, 7200));

    // Page size 30 holds everything, so also run it one page per call.
    let (items, calls) = rig
        .drain(&conn, NOTE, SyncMode::Reconcile, 1, Some(since))
        .await;
    assert!(calls >= 2, "two passes are two or more calls here");
    let ids_got = note_ids(&items);
    let unique: BTreeSet<&String> = ids_got.iter().collect();
    assert_eq!(unique.len(), ids_got.len(), "no note twice: {ids_got:?}");
    assert!(ids_got.iter().any(|n| n == ids::IOS_NOTE));
    assert!(ids_got.iter().any(|n| n == ids::ADHOC_NOTE));
    // Pass 1 emitted the two edited notes first.
    assert_eq!(&ids_got[..2], [ids::ADHOC_NOTE, ids::IOS_NOTE]);
}

#[tokio::test]
async fn reconcile_without_a_watermark_looks_back_seven_days() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let (_, _) = rig.drain(&conn, NOTE, SyncMode::Reconcile, 5, None).await;
    assert_eq!(
        rig.listings()[0].param("updated_after"),
        Some(minus(rig.now(), 7 * 86_400).to_string().as_str())
    );
}

#[tokio::test]
async fn every_listing_names_the_folder_and_the_restricted_note_never_appears() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let since = minus(rig.now(), 86_400);
    let mut all = Vec::new();
    for (stream, mode) in [
        (NOTE, SyncMode::Backfill),
        (NOTE, SyncMode::Reconcile),
        (CHANGES, SyncMode::Incremental),
    ] {
        let (items, _) = rig.drain(&conn, stream, mode, 1, Some(since)).await;
        all.extend(note_ids(&items));
    }
    let listings = rig.listings();
    assert!(listings.len() >= 3);
    for l in &listings {
        assert_eq!(l.param("folder_id"), Some(ids::WRAPT_FOLDER), "{l:?}");
        assert_eq!(l.param("page_size"), Some("30"));
    }
    for id in outside_the_folder() {
        assert!(!all.iter().any(|n| n == id), "{id} must not be emitted");
    }
}

#[tokio::test]
async fn items_carry_only_the_five_payload_fields() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let page = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, rig.budget(1, None))
        .await
        .unwrap();
    assert!(!page.items.is_empty());
    for item in &page.items {
        let payload = item.payload_json().unwrap();
        let keys: BTreeSet<&str> = payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert!(
            keys.is_subset(&BTreeSet::from([
                "connection_id",
                "note_id",
                "created_at",
                "updated_at",
                "deleted_at"
            ])),
            "{keys:?}"
        );
        assert!(keys.contains("connection_id") && keys.contains("note_id"));
        assert_eq!(
            payload["connection_id"],
            json!(conn.connection.id.as_uuid())
        );
        assert_eq!(item.event_type(), "integrations.granola_note.synced");
        assert!(item.subject_key.starts_with("granola:note:not_"));
    }
}

/// A two-page listing (33 notes) whose second request meets `trouble`; returns the cursor that
/// points at the second page and the result of a call that reads two pages.
async fn run_into_trouble(
    rig: &Rig,
    trouble: impl Fn(&wrapt_integrations_granola::fake::FakeGranola) + Send + 'static,
) -> (serde_json::Value, wrapt_integrations_api::sdk::SyncPage) {
    add_bulk_notes(&rig.fake, 20);
    let conn = rig.ctx();
    let first = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, rig.budget(1, None))
        .await
        .unwrap();
    let at_second_page = first.cursor.unwrap();
    let base = rig.gate.admissions();
    let fake = rig.fake.clone();
    rig.gate.on_admit(move |n| {
        if n == base + 2 {
            trouble(&fake);
        }
    });
    let page = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, rig.budget(2, None))
        .await
        .unwrap();
    (at_second_page, page)
}

#[tokio::test]
async fn an_error_after_a_page_returns_that_page_with_the_cursor_at_the_failed_page() {
    let rig = Rig::new().await;
    let (at_second_page, page) = run_into_trouble(&rig, |f| f.fail_next(1, 503)).await;
    assert_eq!(page.items.len(), 30, "the page read before the failure");
    assert!(!page.done);
    assert_eq!(
        page.cursor.as_ref().unwrap()["page"],
        at_second_page["page"],
        "the cursor points at the failed page"
    );
    // The next call continues from there and finishes.
    let conn = rig.ctx();
    let rest = rig
        .sync(
            &conn,
            NOTE,
            SyncMode::Backfill,
            page.cursor,
            rig.budget(2, None),
        )
        .await
        .unwrap();
    assert!(rest.done);
    assert_eq!(rest.items.len(), 3);
}

#[tokio::test]
async fn a_rate_limit_after_a_page_returns_the_page_read() {
    let rig = Rig::new().await;
    let (at_second_page, page) = run_into_trouble(&rig, |f| f.rate_limit_next(1, Some(3))).await;
    assert_eq!(page.items.len(), 30);
    assert!(!page.done);
    assert_eq!(page.cursor.unwrap()["page"], at_second_page["page"]);
}

#[tokio::test]
async fn an_error_on_the_first_page_is_returned() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    rig.fake.fail_next(1, 503);
    let e = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, rig.budget(3, None))
        .await
        .unwrap_err();
    assert!(matches!(e, ConnectorError::Transient(_)), "{e:?}");
}

#[tokio::test]
async fn a_rate_limit_on_the_first_page_is_returned_with_its_delay() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    rig.fake.rate_limit_next(1, Some(7));
    let e = rig
        .sync(&conn, NOTE, SyncMode::Backfill, None, rig.budget(3, None))
        .await
        .unwrap_err();
    assert_eq!(
        e,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
}

#[tokio::test]
async fn unknown_streams_and_bad_config_are_permanent_errors() {
    let rig = Rig::new().await;
    let conn = rig.ctx();
    let e = rig
        .sync(
            &conn,
            "granola_other",
            SyncMode::Backfill,
            None,
            rig.budget(1, None),
        )
        .await
        .unwrap_err();
    assert!(matches!(&e, ConnectorError::Permanent { code, .. } if code == "unknown_stream"));
    let bad = rig.conn(json!({}));
    let e = rig
        .sync(&bad, NOTE, SyncMode::Backfill, None, rig.budget(1, None))
        .await
        .unwrap_err();
    assert!(matches!(&e, ConnectorError::Permanent { code, .. } if code == "bad_config"));
    assert!(rig.fake.requests().is_empty());
}

#[tokio::test]
async fn only_the_changes_stream_is_polled_every_two_minutes() {
    use wrapt_integrations_api::sdk::Connector as _;
    let rig = Rig::new().await;
    let source = rig.connector.sync().unwrap();
    assert_eq!(source.poll_every(CHANGES), Some(Duration::from_secs(120)));
    assert_eq!(source.poll_every(NOTE), None);
    assert_eq!(source.poll_every("other"), None);
}
