//! Polled streams (ADR-0047 section 4, plan CC1 D6): the `integrations.poll` schedule, the
//! `polled_through` watermark and the budget of incremental runs.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use serde_json::json;
use sqlx::Row;
use support::World;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::IntegrationsService as _;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::sdk::{ConnectorError, SyncMode, SyncPage};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle, jobs_of_kind};

const SYNC: &str = "integrations.sync";
const NOTES: &str = "granola_note";
const CHANGES: &str = "granola_note_changes";
const FOLDER: &str = "fol_AAAAAAAAAAAAAA";

async fn drain(w: &World) -> DrainReport {
    drain_until_idle(
        &w.jobs,
        &w.db,
        DrainOptions::new().with_clock(w.clock.clone()),
    )
    .await
    .unwrap()
}

async fn connect_granola(w: &World) -> ConnectionId {
    w.connect_with(
        "granola",
        json!({"folder_id": FOLDER}),
        &[("api_key", "gk-1")],
    )
    .await
}

/// A Granola-like connection whose connect-time backfills have run (the clock is where they ran).
async fn granola(w: &World) -> ConnectionId {
    let id = connect_granola(w).await;
    let report = drain(w).await;
    assert!(report.pending.is_empty(), "{report:?}");
    id
}

/// `(connection, stream)` of every incremental sync job, oldest first.
async fn incremental_jobs(w: &World) -> Vec<(String, String)> {
    let mut jobs = jobs_of_kind(&w.jobs, &w.db, SYNC).await.unwrap();
    jobs.sort_by_key(|j| j.created_at);
    jobs.into_iter()
        .filter(|j| j.args["mode"] == "incremental")
        .map(|j| {
            (
                j.args["connection_id"].as_str().unwrap().to_owned(),
                j.args["stream"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

async fn polled_through(w: &World, id: ConnectionId, stream: &str) -> Option<Timestamp> {
    sqlx::query(
        "SELECT polled_through FROM integrations.sync_cursor WHERE connection_id = $1 AND stream = $2",
    )
    .bind(id.as_uuid())
    .bind(stream)
    .fetch_one(w.test.admin())
    .await
    .unwrap()
    .get("polled_through")
}

async fn set_cursor_status(w: &World, id: ConnectionId, stream: &str, status: &str) {
    sqlx::query(
        "UPDATE integrations.sync_cursor SET status = $3 WHERE connection_id = $1 AND stream = $2",
    )
    .bind(id.as_uuid())
    .bind(stream)
    .bind(status)
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn clear_polled_through(w: &World, id: ConnectionId, stream: &str) {
    sqlx::query(
        "UPDATE integrations.sync_cursor SET polled_through = NULL \
         WHERE connection_id = $1 AND stream = $2",
    )
    .bind(id.as_uuid())
    .bind(stream)
    .execute(w.test.admin())
    .await
    .unwrap();
}

fn before(at: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        at.as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

#[tokio::test]
async fn poll_enqueues_incremental_for_due_idle_stream() {
    let w = World::new().await;
    let id = granola(&w).await;
    w.advance(121);
    w.svc.run_poll().await.unwrap();
    assert_eq!(
        incremental_jobs(&w).await,
        [(id.to_string(), CHANGES.to_owned())],
        "only the polled stream"
    );
    // an errored cursor is retried by the next poll
    drain(&w).await;
    set_cursor_status(&w, id, CHANGES, "error").await;
    w.advance(121);
    w.svc.run_poll().await.unwrap();
    assert_eq!(incremental_jobs(&w).await.len(), 2);
}

#[tokio::test]
async fn poll_skips_running_paused_and_not_due() {
    let w = World::new().await;
    let id = granola(&w).await;

    // not due: the last run is younger than the interval
    w.advance(60);
    w.svc.run_poll().await.unwrap();
    assert!(incremental_jobs(&w).await.is_empty(), "not due");

    w.advance(61);
    // a cursor that is running
    set_cursor_status(&w, id, CHANGES, "running").await;
    w.svc.run_poll().await.unwrap();
    assert!(incremental_jobs(&w).await.is_empty(), "running");

    // a paused cursor
    set_cursor_status(&w, id, CHANGES, "paused").await;
    w.svc.run_poll().await.unwrap();
    assert!(incremental_jobs(&w).await.is_empty(), "paused cursor");
    set_cursor_status(&w, id, CHANGES, "idle").await;

    // a connection that is not active
    for status in [Status::Paused, Status::NeedsReauth, Status::Error] {
        w.svc
            .set_status(&w.system(), id, status, Some("x"))
            .await
            .unwrap();
        w.svc.run_poll().await.unwrap();
        assert!(incremental_jobs(&w).await.is_empty(), "{status:?}");
    }
    w.svc.disconnect(&w.admin(), id).await.unwrap();
    w.svc.run_poll().await.unwrap();
    assert!(incremental_jobs(&w).await.is_empty(), "revoked");
}

/// Sets the resting cursor and the time of the last run of a stream, as a finished run leaves them.
async fn rest(
    w: &World,
    id: ConnectionId,
    stream: &str,
    cursor: Option<serde_json::Value>,
    ago: i64,
) {
    sqlx::query(
        "UPDATE integrations.sync_cursor SET cursor = $3, status = 'idle', last_run_at = $4 \
         WHERE connection_id = $1 AND stream = $2",
    )
    .bind(id.as_uuid())
    .bind(stream)
    .bind(cursor)
    .bind(before(w.now(), ago))
    .execute(w.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn poll_every_for_overrides_interval_per_cursor() {
    // the stub polls CHANGES every 120 s, and every 30 s while the resting cursor is hot
    let w = World::new().await;
    let id = granola(&w).await;

    // hot cursor, 40 s since the last run: due
    rest(&w, id, CHANGES, Some(json!({"hot": true})), 40).await;
    w.svc.run_poll().await.unwrap();
    assert_eq!(incremental_jobs(&w).await.len(), 1, "hot and 40 s");
    drain(&w).await;

    // cold cursor, 40 s: not due; no cursor at all: the stream's own interval
    for cursor in [Some(json!({"hot": false})), None] {
        rest(&w, id, CHANGES, cursor, 40).await;
        w.svc.run_poll().await.unwrap();
        assert_eq!(incremental_jobs(&w).await.len(), 1, "cold and 40 s");
    }
    // at the stream's own interval it is due
    rest(&w, id, CHANGES, Some(json!({"hot": false})), 120).await;
    w.svc.run_poll().await.unwrap();
    assert_eq!(incremental_jobs(&w).await.len(), 2, "cold and 120 s");
}

#[tokio::test]
async fn poll_skips_connectors_without_poll_every() {
    let w = World::new().await;
    w.connect_github("7001").await;
    w.connect_fake("acct-1").await;
    w.connect(
        "acme",
        json!({"base_url": "https://acme.example/api", "product_id": "p1"}),
    )
    .await;
    drain(&w).await;
    let before = jobs_of_kind(&w.jobs, &w.db, SYNC).await.unwrap().len();
    w.advance(24 * 3600);
    w.svc.run_poll().await.unwrap();
    let after = jobs_of_kind(&w.jobs, &w.db, SYNC).await.unwrap().len();
    assert_eq!(before, after, "no new jobs");
    assert!(incremental_jobs(&w).await.is_empty());
}

#[tokio::test]
async fn poll_never_overlaps_itself() {
    let w = World::new().await;
    let id = granola(&w).await;
    w.advance(121);
    w.svc.run_poll().await.unwrap();
    w.svc.run_poll().await.unwrap();
    w.svc.run_poll().await.unwrap();
    assert_eq!(
        incremental_jobs(&w).await,
        [(id.to_string(), CHANGES.to_owned())],
        "a queued sync makes the next enqueue a no-op"
    );
    // once it has run and the interval passed, the next poll enqueues again
    drain(&w).await;
    w.advance(121);
    w.svc.run_poll().await.unwrap();
    assert_eq!(incremental_jobs(&w).await.len(), 2);
}

#[tokio::test]
async fn daily_reconcile_not_swallowed_by_running_poll() {
    let w = World::new().await;
    let id = granola(&w).await;
    w.advance(121);
    w.svc.run_poll().await.unwrap(); // a sync of the polled stream is queued
    w.svc.run_reconcile().await.unwrap();
    let reconciles: Vec<String> = jobs_of_kind(&w.jobs, &w.db, SYNC)
        .await
        .unwrap()
        .into_iter()
        .filter(|j| j.args["mode"] == "reconcile")
        .map(|j| j.args["stream"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        reconciles.iter().any(|s| s == NOTES),
        "the other stream's reconcile is enqueued: {reconciles:?} for {id}"
    );
}

#[tokio::test]
async fn incremental_budget_since_is_polled_through() {
    let w = World::new().await;
    let id = granola(&w).await;
    let backfilled = w.now();
    assert_eq!(polled_through(&w, id, CHANGES).await, Some(backfilled));
    w.advance(121);
    w.svc.run_poll().await.unwrap();
    drain(&w).await;
    let calls = w.connectors.granola.state().sync_calls();
    let call = calls.last().unwrap();
    assert_eq!(
        (call.stream.as_str(), call.mode, call.since),
        (CHANGES, SyncMode::Incremental, Some(backfilled))
    );
}

#[tokio::test]
async fn incremental_first_run_looks_back_seven_days() {
    let w = World::new().await;
    let id = granola(&w).await;
    clear_polled_through(&w, id, CHANGES).await;
    w.advance(121);
    let started = w.now();
    w.svc.run_poll().await.unwrap();
    drain(&w).await;
    let call = w
        .connectors
        .granola
        .state()
        .sync_calls()
        .into_iter()
        .last()
        .unwrap();
    assert_eq!(call.mode, SyncMode::Incremental);
    assert_eq!(call.since, Some(before(started, 7 * 24 * 3600)));
}

#[tokio::test]
async fn completed_backfill_and_incremental_set_polled_through_to_run_start() {
    let w = World::new().await;
    let started = w.now();
    let id = connect_granola(&w).await;
    // the first backfill takes two pages
    w.connectors
        .granola
        .state()
        .sync_pages
        .lock()
        .unwrap()
        .extend([
            Ok(SyncPage {
                items: vec![],
                cursor: Some(json!({"p": 1})),
                done: false,
            }),
            Ok(SyncPage {
                items: vec![],
                cursor: None,
                done: true,
            }),
        ]);
    assert_eq!(polled_through(&w, id, CHANGES).await, None);
    drain(&w).await;
    assert_eq!(polled_through(&w, id, NOTES).await, Some(started));
    assert_eq!(polled_through(&w, id, CHANGES).await, Some(started));
    // an incremental run
    w.advance(500);
    let second = w.now();
    w.svc.run_poll().await.unwrap();
    drain(&w).await;
    assert_eq!(polled_through(&w, id, CHANGES).await, Some(second));
    assert_eq!(polled_through(&w, id, NOTES).await, Some(started));
}

#[tokio::test]
async fn failed_incremental_keeps_polled_through() {
    let w = World::new().await;
    let id = granola(&w).await;
    let backfilled = w.now();
    // a permanent page error ends the run in `error`
    w.advance(121);
    w.connectors
        .granola
        .state()
        .sync_pages
        .lock()
        .unwrap()
        .push_back(Err(ConnectorError::Permanent {
            code: "http_400".to_owned(),
            message: "no".to_owned(),
        }));
    w.svc.run_poll().await.unwrap();
    drain(&w).await;
    assert_eq!(polled_through(&w, id, CHANGES).await, Some(backfilled));
    let status: String = sqlx::query_scalar(
        "SELECT status FROM integrations.sync_cursor WHERE connection_id = $1 AND stream = $2",
    )
    .bind(id.as_uuid())
    .bind(CHANGES)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(status, "error");
    // the next poll retries and covers the gap
    w.advance(121);
    let retry = w.now();
    w.svc.run_poll().await.unwrap();
    drain(&w).await;
    let calls = w.connectors.granola.state().sync_calls();
    let call = calls.last().unwrap();
    assert_eq!(
        (call.mode, call.since),
        (SyncMode::Incremental, Some(backfilled))
    );
    assert_eq!(polled_through(&w, id, CHANGES).await, Some(retry));
}

#[tokio::test]
async fn reconcile_does_not_touch_polled_through() {
    let w = World::new().await;
    let id = granola(&w).await;
    let backfilled = w.now();
    w.advance(3600);
    let started = w.now();
    w.svc.run_reconcile().await.unwrap();
    drain(&w).await;
    let calls = w.connectors.granola.state().sync_calls();
    let reconciles: Vec<_> = calls
        .iter()
        .filter(|c| c.mode == SyncMode::Reconcile)
        .collect();
    assert_eq!(reconciles.len(), 2);
    for call in reconciles {
        assert_eq!(
            call.since,
            Some(before(started, 7 * 24 * 3600)),
            "the reconcile window is reconciled_at logic (seven days on the first run)"
        );
    }
    assert_eq!(polled_through(&w, id, CHANGES).await, Some(backfilled));
    assert_eq!(polled_through(&w, id, NOTES).await, Some(backfilled));
}
