//! The stream `google_calendar_event` against the fake Google (SV3b D8).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use support::*;
use wrapt_integrations_api::sdk::{CallOutcome, ConnectorError, SyncMode};

const NOW: &str = "2026-11-02T09:00:00Z";

fn set(ids: Vec<String>) -> BTreeSet<String> {
    ids.into_iter().collect()
}

fn expected_backfill() -> BTreeSet<String> {
    [
        "evt-meet-pipeline",
        "evt-zoom-addon",
        "evt-zoom-pasted",
        "evt-weekly-sync",
        "evt-weekly-sync_20261109T150000Z",
        "evt-private-1on1",
        "evt-confidential-board",
        "evt-allday-offsite",
        "evt-soon-call",
        "evt-big-meeting",
        "evt-ooo",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

fn without_oversized(ids: BTreeSet<String>) -> BTreeSet<String> {
    ids.into_iter()
        .filter(|i| !i.starts_with("evt-oversized"))
        .collect()
}

#[tokio::test]
async fn backfill_emits_in_window_events_masters_and_the_marker_last() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let pages = w.sync_all(&cx, SyncMode::Backfill, None, 10).await;
    assert_eq!(pages.len(), 1);
    let page = &pages[0];
    assert!(page.done);
    let items = &page.items;
    // The old event (120 days) and the cancelled instance are skipped; the series that started a
    // year ago (and continues) and the oversized series are masters and always emitted.
    let got = set(ids(items));
    assert!(!got.contains("evt-old-review"));
    assert!(!got.contains("evt-weekly-sync_20261116T150000Z"));
    assert!(got.iter().any(|i| i.starts_with("evt-oversized")));
    assert_eq!(without_oversized(got), expected_backfill());
    assert_eq!(ids(items).len(), set(ids(items)).len(), "every event once");
    // The marker is last, with the listing id of every item.
    let marker = markers(items);
    assert_eq!(marker.len(), 1);
    assert!(matches!(
        items.last().unwrap().payload,
        wrapt_integrations_api::sdk::ItemPayload::GoogleCalendarResynced(_)
    ));
    let marker = marker[0];
    for (_, p) in events(items) {
        assert_eq!(p.listing_id, Some(marker.listing_id));
        assert_eq!(p.calendar_id, "primary");
        assert_eq!(p.connection_id, w.conn_id.as_uuid());
        assert_eq!(p.owner_user_id, OWNER);
        assert_eq!(p.account_email.as_deref(), Some("maya@wrapt.example"));
    }
    assert_eq!(marker.item_count as usize, ids(items).len());
    assert_eq!(marker.connection_id, w.conn_id.as_uuid());
    assert_eq!(marker.owner_user_id, OWNER);
    assert_eq!(marker.calendar_id, "primary");
    assert_eq!(marker.started_at, ts(NOW));
    assert_eq!(marker.window_start, ts("2026-08-04T09:00:00Z"));
    // The cursor rests on the sync token, with no run.
    let cursor = page.cursor.clone().unwrap();
    assert_eq!(cursor["v"], 1);
    assert!(cursor["sync_token"].as_str().is_some_and(|t| !t.is_empty()));
    assert!(cursor.get("run").is_none_or(Value::is_null));
}

#[tokio::test]
async fn subjects_and_versions() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let page = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let meet = page
        .items
        .iter()
        .find(|i| i.subject_key.ends_with(":event:evt-meet-pipeline"))
        .unwrap();
    assert_eq!(
        meet.subject_key,
        format!("google:{SUB}:event:evt-meet-pipeline")
    );
    assert_eq!(
        meet.version,
        ts("2026-10-30T12:00:00Z").as_jiff().as_millisecond()
    );
    let marker = page.items.last().unwrap();
    assert_eq!(marker.subject_key, format!("google:{SUB}:calendar:primary"));
    assert_eq!(marker.version, ts(NOW).as_jiff().as_millisecond());
}

#[tokio::test]
async fn private_events_are_minimised_in_items() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let page = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let all = events(&page.items);
    let (_, private) = all
        .iter()
        .find(|(_, p)| p.event.id == "evt-private-1on1")
        .unwrap();
    assert!(private.event.minimized);
    assert_eq!(private.event.summary, None);
    assert!(private.event.attendees.is_empty());
    let (_, plain) = all
        .iter()
        .find(|(_, p)| p.event.id == "evt-meet-pipeline")
        .unwrap();
    assert!(!plain.event.minimized);
    assert_eq!(plain.event.summary.as_deref(), Some("Pipeline review"));
}

#[tokio::test]
async fn the_gate_admits_the_calendar_key_with_1200() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let keys = w.gate.keys();
    assert!(!keys.is_empty());
    assert!(
        keys.iter()
            .all(|(k, n)| k == "google:calendar" && *n == 1200)
    );
    assert!(
        w.gate
            .outcomes()
            .iter()
            .all(|o| matches!(o, CallOutcome::Ok))
    );
}

#[tokio::test]
async fn bounded_run_continues_without_duplicates_and_keeps_the_sync_token() {
    let w = World::with_settings(|s| s.page_size = 3).await;
    let cx = w.conn_ctx_at(NOW);
    // Reference: one unbounded run.
    let whole = all_items(&w.sync_all(&cx, SyncMode::Backfill, None, 100).await);
    // A resting cursor with a token, then a bounded backfill.
    let rest = w
        .sync_all(&cx, SyncMode::Backfill, None, 100)
        .await
        .pop()
        .unwrap()
        .cursor
        .unwrap();
    let token = rest["sync_token"].clone();
    let first = w
        .sync(&cx, SyncMode::Backfill, Some(rest.clone()), 1)
        .await
        .unwrap();
    assert!(!first.done, "one page of three does not finish the listing");
    let cursor = first.cursor.clone().unwrap();
    assert!(cursor["run"].is_object());
    assert!(cursor["run"]["page_token"].as_str().is_some());
    assert_eq!(
        cursor["sync_token"], token,
        "the resting token is kept during a run"
    );
    assert!(events(&first.items).len() <= 3);
    let mut pages = vec![first];
    let mut cursor = pages[0].cursor.clone();
    for _ in 0..20 {
        let next = w
            .sync(&cx, SyncMode::Backfill, cursor.take(), 1)
            .await
            .unwrap();
        cursor.clone_from(&next.cursor);
        let done = next.done;
        pages.push(next);
        if done {
            break;
        }
    }
    assert!(pages.last().unwrap().done);
    let items = all_items(&pages);
    let got = ids(&items);
    assert_eq!(
        got.len(),
        set(got.clone()).len(),
        "no duplicates across calls"
    );
    assert_eq!(set(got), set(ids(&whole)));
    // One marker, last, counting every event across calls.
    let marker = markers(&items);
    assert_eq!(marker.len(), 1);
    assert_eq!(marker[0].item_count as usize, ids(&items).len());
    assert!(markers(&pages[0].items).is_empty());
    assert!(matches!(
        pages.last().unwrap().items.last().unwrap().payload,
        wrapt_integrations_api::sdk::ItemPayload::GoogleCalendarResynced(_)
    ));
    let listing = marker[0].listing_id;
    assert!(
        events(&items)
            .iter()
            .all(|(_, p)| p.listing_id == Some(listing))
    );
    let end = pages.last().unwrap().cursor.clone().unwrap();
    assert!(end["sync_token"].as_str().is_some());
    assert!(end.get("run").is_none_or(Value::is_null));
}

#[tokio::test]
async fn incremental_emits_exactly_the_changes_cancelled_ones_too() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let first_token = first.cursor.clone().unwrap()["sync_token"].clone();
    let cx = w.conn_ctx_at("2026-11-02T09:05:00Z");
    w.fake.edit_event("evt-meet-pipeline", |e| {
        e["summary"] = json!("Pipeline review v2");
    });
    w.fake.cancel_event("evt-zoom-addon");
    let page = w
        .sync(&cx, SyncMode::Incremental, first.cursor.clone(), 10)
        .await
        .unwrap();
    assert!(page.done);
    let got = events(&page.items);
    assert_eq!(got.len(), 2);
    assert_eq!(page.items.len(), 2, "no marker on a token read");
    let meet = got
        .iter()
        .find(|(_, p)| p.event.id == "evt-meet-pipeline")
        .unwrap();
    assert_eq!(meet.1.event.summary.as_deref(), Some("Pipeline review v2"));
    assert_eq!(meet.1.listing_id, None);
    let zoom = got
        .iter()
        .find(|(_, p)| p.event.id == "evt-zoom-addon")
        .unwrap();
    assert_eq!(zoom.1.event.status, "cancelled");
    assert_eq!(zoom.1.listing_id, None);
    let token = page.cursor.unwrap()["sync_token"].clone();
    assert!(token.is_string());
    assert_ne!(token, first_token);
}

#[tokio::test]
async fn a_tombstone_without_dates_is_emitted() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    w.fake
        .delete_event_tombstone_without_dates("evt-zoom-pasted");
    let page = w
        .sync(&cx, SyncMode::Incremental, first.cursor, 10)
        .await
        .unwrap();
    let got = events(&page.items);
    assert_eq!(got.len(), 1);
    let (item, p) = got[0];
    assert_eq!(p.event.id, "evt-zoom-pasted");
    assert_eq!(p.event.status, "cancelled");
    assert!(p.event.start.is_none() && p.event.end.is_none());
    assert_eq!(
        item.version,
        ts(NOW).as_jiff().as_millisecond(),
        "the run's time"
    );
}

#[tokio::test]
async fn gone_continues_as_a_full_listing_with_tombstones_and_the_marker() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    w.fake
        .delete_event_tombstone_without_dates("evt-zoom-pasted");
    w.fake.expire_sync_tokens();
    let pages = w
        .sync_all(&cx, SyncMode::Incremental, first.cursor, 10)
        .await;
    assert_eq!(pages.len(), 1, "the same run continues");
    let items = all_items(&pages);
    let got = ids(&items);
    // Tombstones with and without dates are emitted by this full listing.
    assert!(got.contains(&"evt-weekly-sync_20261116T150000Z".to_owned()));
    assert!(got.contains(&"evt-zoom-pasted".to_owned()));
    assert!(!got.contains(&"evt-old-review".to_owned()));
    let marker = markers(&items);
    assert_eq!(marker.len(), 1);
    assert_eq!(marker[0].item_count as usize, got.len());
    assert!(matches!(
        items.last().unwrap().payload,
        wrapt_integrations_api::sdk::ItemPayload::GoogleCalendarResynced(_)
    ));
    assert!(
        events(&items)
            .iter()
            .all(|(_, p)| p.listing_id == Some(marker[0].listing_id))
    );
    let cursor = pages[0].cursor.clone().unwrap();
    assert!(cursor["sync_token"].as_str().is_some());
}

#[tokio::test]
async fn gone_in_the_middle_of_a_bounded_run_still_ends_with_one_marker() {
    let w = World::with_settings(|s| s.page_size = 4).await;
    let cx = w.conn_ctx_at(NOW);
    let first = w.sync_all(&cx, SyncMode::Backfill, None, 100).await;
    let rest = first.last().unwrap().cursor.clone();
    w.fake.expire_sync_tokens();
    let pages = w.sync_all(&cx, SyncMode::Incremental, rest, 1).await;
    assert!(pages.len() > 1);
    let items = all_items(&pages);
    assert_eq!(markers(&items).len(), 1);
    let got = ids(&items);
    assert_eq!(got.len(), set(got.clone()).len());
}

#[tokio::test]
async fn an_incremental_without_a_token_is_a_full_listing_with_the_marker() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let pages = w.sync_all(&cx, SyncMode::Incremental, None, 10).await;
    let items = all_items(&pages);
    assert_eq!(markers(&items).len(), 1);
    assert!(ids(&items).contains(&"evt-weekly-sync_20261116T150000Z".to_owned()));
    assert!(pages[0].cursor.as_ref().unwrap()["sync_token"].is_string());
}

#[tokio::test]
async fn a_cursor_that_does_not_parse_is_a_full_listing_and_unknown_fields_are_ignored() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let pages = w
        .sync_all(&cx, SyncMode::Incremental, Some(json!("garbage")), 10)
        .await;
    assert_eq!(markers(&all_items(&pages)).len(), 1);

    let rest = pages[0].cursor.clone().unwrap();
    let mut tolerant = rest.clone();
    tolerant["future_member"] = json!({"x": 1});
    let page = w
        .sync(&cx, SyncMode::Incremental, Some(tolerant), 10)
        .await
        .unwrap();
    assert!(page.items.is_empty(), "a token read with nothing changed");
}

#[tokio::test]
async fn reconcile_with_a_token_is_a_token_read() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    let before = w.fake.requests().len();
    w.fake
        .edit_event("evt-ooo", |e| e["summary"] = json!("Away"));
    let page = w
        .sync(&cx, SyncMode::Reconcile, first.cursor, 10)
        .await
        .unwrap();
    assert_eq!(ids(&page.items), vec!["evt-ooo".to_owned()]);
    assert!(markers(&page.items).is_empty());
    let listings: Vec<_> = w.fake.requests()[before..]
        .iter()
        .filter(|r| r.path.ends_with("/primary/events"))
        .map(wrapt_integrations_google::fake::RequestRecord::query_pairs)
        .collect();
    assert!(!listings.is_empty());
    for q in listings
        .iter()
        .filter(|q| q.get("singleEvents").map(String::as_str) != Some("true"))
    {
        assert!(q.contains_key("syncToken"), "no full listing: {q:?}");
        assert_eq!(q.get("singleEvents").map(String::as_str), Some("false"));
        assert_eq!(q.get("showDeleted").map(String::as_str), Some("true"));
        assert_eq!(q.get("maxResults").map(String::as_str), Some("250"));
        assert!(!q.contains_key("timeMin"));
    }
}

#[tokio::test]
async fn full_and_token_listings_use_the_same_parameters() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    w.sync(&cx, SyncMode::Incremental, first.cursor, 10)
        .await
        .unwrap();
    let lists: Vec<_> = w
        .fake
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/primary/events"))
        .map(wrapt_integrations_google::fake::RequestRecord::query_pairs)
        .filter(|q| q.get("singleEvents").map(String::as_str) == Some("false"))
        .collect();
    assert_eq!(lists.len(), 2);
    for q in &lists {
        assert_eq!(q.get("showDeleted").map(String::as_str), Some("true"));
        assert_eq!(q.get("maxResults").map(String::as_str), Some("250"));
        assert!(!q.contains_key("timeMin") && !q.contains_key("timeMax"));
    }
    assert!(!lists[0].contains_key("syncToken"));
    assert!(lists[1].contains_key("syncToken"));
}

fn window_reads(w: &World) -> usize {
    w.fake
        .requests()
        .iter()
        .filter(|r| {
            r.path.ends_with("/primary/events")
                && r.query_pairs().get("singleEvents").map(String::as_str) == Some("true")
        })
        .count()
}

#[tokio::test]
async fn the_window_read_sets_hot_and_is_skipped_when_fresh() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    let first = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    assert_eq!(window_reads(&w), 1);
    let cursor = first.cursor.clone().unwrap();
    let hot = cursor["hot"].as_array().unwrap();
    assert_eq!(hot.len(), 1, "only the event in 20 minutes: {hot:?}");
    assert_eq!(hot[0]["from"], "2026-11-02T08:50:00Z");
    assert_eq!(hot[0]["to"], "2026-11-02T09:50:00Z");
    assert_eq!(cursor["window_read_at"], NOW);
    let q = w
        .fake
        .requests()
        .iter()
        .map(wrapt_integrations_google::fake::RequestRecord::query_pairs)
        .find(|q| q.get("singleEvents").map(String::as_str) == Some("true"))
        .unwrap();
    assert_eq!(q["timeMin"], "2026-11-02T09:00:00Z");
    assert_eq!(q["timeMax"], "2026-11-02T09:40:00Z");
    assert_eq!(q["showDeleted"], "false");
    assert_eq!(q["maxResults"], "50");

    // Nothing emitted and the read is younger than 10 minutes: skipped, hot kept.
    let cx = w.conn_ctx_at("2026-11-02T09:05:00Z");
    let second = w
        .sync(&cx, SyncMode::Incremental, first.cursor, 10)
        .await
        .unwrap();
    assert!(second.items.is_empty());
    assert_eq!(window_reads(&w), 1);
    let cursor = second.cursor.clone().unwrap();
    assert_eq!(cursor["hot"].as_array().unwrap().len(), 1);
    assert_eq!(cursor["window_read_at"], NOW);

    // A run that emits items reads again.
    w.fake
        .edit_event("evt-ooo", |e| e["summary"] = json!("Away"));
    let third = w
        .sync(&cx, SyncMode::Incremental, second.cursor, 10)
        .await
        .unwrap();
    assert_eq!(ids(&third.items), vec!["evt-ooo".to_owned()]);
    assert_eq!(window_reads(&w), 2);

    // An old read is repeated even with nothing new.
    let cx = w.conn_ctx_at("2026-11-02T09:16:00Z");
    let fourth = w
        .sync(&cx, SyncMode::Incremental, third.cursor, 10)
        .await
        .unwrap();
    assert!(fourth.items.is_empty());
    assert_eq!(window_reads(&w), 3);
}

#[tokio::test]
async fn a_failing_window_read_does_not_fail_the_run() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    w.fake.fail_window_read_next(1, 500);
    let page = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    assert!(page.done);
    assert_eq!(ids(&page.items).len(), 12);
    let cursor = page.cursor.unwrap();
    assert!(cursor["sync_token"].is_string(), "the token still commits");
    assert!(cursor.get("window_read_at").is_none_or(Value::is_null));
}

#[tokio::test]
async fn rate_limited_answers_rate_limited() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    w.fake.rate_limit_next(1);
    let result = w.sync(&cx, SyncMode::Backfill, None, 10).await;
    assert!(
        matches!(result, Err(ConnectorError::RateLimited { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_401_is_retried_once_after_rejected() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    w.fake.expire_access_tokens();
    let fresh = w.fake.issue_access_token();
    *w.tokens.after_reject.lock().unwrap() = Some(fresh);
    let page = w.sync(&cx, SyncMode::Backfill, None, 10).await.unwrap();
    assert!(page.done);
    assert_eq!(w.tokens.rejected().len(), 1);
}

#[tokio::test]
async fn two_401s_are_unauthorized() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    w.fake.expire_access_tokens();
    let result = w.sync(&cx, SyncMode::Backfill, None, 10).await;
    assert!(
        matches!(result, Err(ConnectorError::Unauthorized)),
        "{result:?}"
    );
    assert_eq!(w.tokens.rejected().len(), 2);
}

#[tokio::test]
async fn lost_calendar_access_is_invalid_grant() {
    let w = World::new().await;
    let cx = w.conn_ctx_at(NOW);
    w.fake.revoke_calendar_access();
    let result = w.sync(&cx, SyncMode::Backfill, None, 10).await;
    match result {
        Err(ConnectorError::InvalidGrant(code)) => assert_eq!(code, "calendar_access_lost"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_deadline_stops_a_run_with_its_continuation() {
    let w = World::with_settings(|s| s.page_size = 3).await;
    let cx = w.conn_ctx_at(NOW);
    let connector = w.dyn_connector();
    let budget = wrapt_integrations_api::sdk::Budget {
        deadline: cx.now,
        max_pages: 100,
        since: None,
    };
    let page = connector
        .sync()
        .unwrap()
        .sync(&cx, STREAM, SyncMode::Backfill, None, budget)
        .await
        .unwrap();
    assert!(!page.done);
    assert!(page.cursor.unwrap()["run"].is_object());
}
