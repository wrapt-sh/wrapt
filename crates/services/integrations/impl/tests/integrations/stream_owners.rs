//! Streams owned by a removable plugin (PL5 T3b): the poll and the sync skip a stream whose owner
//! is not enabled, keep its cursor and resume when the owner is enabled again.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use sqlx::Row;
use support::World;
use wrapt_integrations::testing::FakeConnector;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

const SYNC: &str = "integrations.sync";

/// Runs what is due now; a snoozed sync waits (the clock is not moved to wake it).
async fn drain(w: &World) {
    drain_until_idle(&w.jobs, &w.db, DrainOptions::new())
        .await
        .unwrap();
}

/// The streams a fake connector was asked to sync, sorted, without repeats.
fn synced(fake: &FakeConnector) -> Vec<String> {
    let mut streams: Vec<String> = fake
        .state()
        .sync_calls()
        .into_iter()
        .map(|c| c.stream)
        .collect();
    streams.sort();
    streams.dedup();
    streams
}

async fn setup(w: &World) -> (Arc<AtomicBool>, [ConnectionId; 3]) {
    let meetings_on = Arc::new(AtomicBool::new(false));
    let flag = meetings_on.clone();
    w.svc.bind_stream_owners(
        BTreeMap::from([
            ("granola_note".to_owned(), "meetings".to_owned()),
            ("granola_note_changes".to_owned(), "meetings".to_owned()),
            ("zoom_recording".to_owned(), "meetings".to_owned()),
            ("google_meet_recording".to_owned(), "meetings".to_owned()),
        ]),
        Arc::new(move |module| module != "meetings" || flag.load(Ordering::SeqCst)),
    );
    let granola = w
        .connect_with(
            "granola",
            json!({"folder_id": "fol_AAAAAAAAAAAAAA"}),
            &[("api_key", "gk-1")],
        )
        .await;
    let zoom = w
        .connect_with("zoom", json!({"account_id": "acc"}), &[])
        .await;
    let google = w.connect("google", json!({})).await;
    (meetings_on, [granola, zoom, google])
}

async fn cursor_status(w: &World, id: ConnectionId, stream: &str) -> (String, Option<String>) {
    let row = sqlx::query(
        "SELECT status, last_error FROM integrations.sync_cursor \
         WHERE connection_id = $1 AND stream = $2",
    )
    .bind(id.as_uuid())
    .bind(stream)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    (row.get("status"), row.get("last_error"))
}

#[tokio::test]
async fn meetings_streams_do_not_sync_while_meetings_is_off_and_resume_on_enable() {
    let google = FakeConnector::google_like();
    let w = World::with_extra(vec![google.clone()]).await;
    let (meetings_on, [granola, zoom, google_id]) = setup(&w).await;
    drain(&w).await; // the connect-time backfills; the Meetings ones wait
    w.advance(1000);
    w.svc.run_poll().await.unwrap();
    drain(&w).await;
    assert_eq!(
        synced(&google),
        ["google_calendar_event"],
        "shared Google keeps working"
    );
    assert!(synced(&w.connectors.granola).is_empty());
    assert!(synced(&w.connectors.zoom).is_empty());
    for (id, stream) in [
        (granola, "granola_note_changes"),
        (granola, "granola_note"),
        (zoom, "zoom_recording"),
        (google_id, "google_meet_recording"),
    ] {
        let (status, error) = cursor_status(&w, id, stream).await;
        assert_eq!(status, "idle", "{stream} keeps its cursor");
        assert_eq!(error, None, "{stream} is not marked failed");
    }

    meetings_on.store(true, Ordering::SeqCst);
    w.advance(1000);
    w.svc.run_poll().await.unwrap();
    drain(&w).await;
    assert_eq!(
        synced(&google),
        ["google_calendar_event", "google_meet_recording"]
    );
    assert!(!synced(&w.connectors.granola).is_empty(), "Granola resumed");
    assert_eq!(synced(&w.connectors.zoom), ["zoom_recording"]);
}

#[tokio::test]
async fn a_poll_of_a_disabled_owner_enqueues_nothing_for_its_streams() {
    let w = World::with_extra(vec![FakeConnector::google_like()]).await;
    let (_on, _ids) = setup(&w).await;
    drain(&w).await;
    // clear the waiting backfills so only the poll could enqueue
    sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
        .bind(SYNC)
        .execute(w.test.admin())
        .await
        .unwrap();
    w.advance(5000);
    w.svc.run_poll().await.unwrap();
    let mut streams: Vec<String> = jobs_of_kind(&w.jobs, &w.db, SYNC)
        .await
        .unwrap()
        .into_iter()
        .map(|j| j.args["stream"].as_str().unwrap().to_owned())
        .collect();
    streams.sort();
    assert_eq!(streams, ["google_calendar_event"]);
}
