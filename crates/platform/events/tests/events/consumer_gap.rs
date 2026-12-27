//! D8: a consumer whose plugin is off does not hold outbox retention; when retention trims events
//! past its cursor the `events.partitions` job records the loss in `events.consumer_gap`, and the
//! consumer reports it when it resumes. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use sqlx::PgPool;
use support::{
    FXPLAT, GADGETS, THING_HAPPENED, ThingHappened, WIDGET_CREATED, WIDGETS, WidgetCreated,
    as_migrator, ctx, ok, outbox_row, subject, widget_draft,
};
use wrapt_core::time::Date;
use wrapt_db::Tx;
use wrapt_events::consumers::unblock;
use wrapt_events::maintenance::{PartitionsConfig, PartitionsReport, maintain_for_gated};
use wrapt_events::partitions::weekly_outbox;
use wrapt_events::{
    AclSnapshot, ConsumerSpec, Emitter, Event, EventDraft, EventFilter, EventHandler, EventSpec,
    Events, HandlerCtx, HandlerError, ModuleEvents, OnFailure, RunStatus,
};
use wrapt_testkit::TestDb;

fn date(s: &str) -> Date {
    s.parse().unwrap()
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

fn id(n: u32) -> String {
    format!("00000000-0000-7000-8000-{n:012x}")
}

/// An outbox row at `at`, published with `feed_seq` (the row number is the sequence number).
async fn row(pool: &PgPool, seq: u32, at: &str) {
    ok(pool, &outbox_row(&id(seq), at)).await;
    ok(
        pool,
        &format!(
            "UPDATE events.outbox SET feed_seq = {seq}, published_at = now() WHERE id = '{}'",
            id(seq)
        ),
    )
    .await;
}

async fn cursor(pool: &PgPool, name: &str, at: i64) {
    ok(
        pool,
        &format!(
            "INSERT INTO events.consumer (name, last_feed_seq) VALUES ('{name}', {at}) \
             ON CONFLICT (name) DO UPDATE SET last_feed_seq = {at}"
        ),
    )
    .await;
}

#[derive(Debug, PartialEq, Eq)]
struct Gap {
    from: i64,
    through: i64,
    reported: bool,
}

async fn gap(pool: &PgPool, name: &str) -> Option<Gap> {
    sqlx::query_as::<_, (i64, i64, bool)>(
        "SELECT from_feed_seq, through_feed_seq, reported_at IS NOT NULL \
         FROM events.consumer_gap WHERE consumer = $1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    .unwrap()
    .map(|(from, through, reported)| Gap {
        from,
        through,
        reported,
    })
}

async fn run(pool: &PgPool, counting: &[&str], gated: &[&str]) -> PartitionsReport {
    maintain_for_gated(
        pool,
        &PartitionsConfig::default(),
        date("2026-10-19"),
        &names(counting),
        &names(gated),
    )
    .await
    .unwrap()
}

const OLD: &str = "2026-08-01 00:00:00+00";
const RECENT: &str = "2026-10-18 00:00:00+00";

#[tokio::test]
async fn deleting_default_rows_records_a_gap_for_a_gated_consumer_below_the_range_only() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    for seq in 1..=5 {
        row(pool, seq, OLD).await;
    }
    cursor(pool, "fx.live", 100).await;
    cursor(pool, "fx.off", 2).await;
    cursor(pool, "fx.past", 7).await;
    let report = run(pool, &["fx.live"], &["fx.off", "fx.past"]).await;
    assert_eq!(report.default_rows_deleted, 5, "{report:?}");
    assert_eq!(report.gaps_recorded, ["fx.off"], "{report:?}");
    assert_eq!(
        gap(pool, "fx.off").await,
        Some(Gap {
            from: 3,
            through: 5,
            reported: false
        })
    );
    assert_eq!(gap(pool, "fx.past").await, None);
    assert_eq!(gap(pool, "fx.live").await, None);

    // A later deletion widens the same row and clears a report.
    ok(
        pool,
        "UPDATE events.consumer_gap SET reported_at = now() WHERE consumer = 'fx.off'",
    )
    .await;
    row(pool, 6, OLD).await;
    row(pool, 7, OLD).await;
    run(pool, &["fx.live"], &["fx.off", "fx.past"]).await;
    assert_eq!(
        gap(pool, "fx.off").await,
        Some(Gap {
            from: 3,
            through: 7,
            reported: false
        })
    );
}

#[tokio::test]
async fn dropping_a_partition_records_a_gap_for_a_gated_consumer() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    as_migrator(pool, &[&weekly_outbox(date("2026-09-07")).unwrap().sql]).await;
    for seq in 1..=3 {
        row(pool, seq, "2026-09-08 10:00:00+00").await;
    }
    cursor(pool, "fx.live", 100).await;
    cursor(pool, "fx.off", 1).await;
    let report = run(pool, &["fx.live"], &["fx.off"]).await;
    assert_eq!(report.dropped, ["events.outbox_p20260907"], "{report:?}");
    assert_eq!(
        gap(pool, "fx.off").await,
        Some(Gap {
            from: 2,
            through: 3,
            reported: false
        })
    );
}

#[tokio::test]
async fn out_of_order_expiry_records_a_gap_but_sequence_holes_and_new_consumers_do_not() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    // Event 11 is still young, event 12 is old and gets deleted; the consumer is at 10.
    row(pool, 11, RECENT).await;
    row(pool, 12, OLD).await;
    cursor(pool, "fx.live", 100).await;
    cursor(pool, "fx.off", 10).await;
    run(pool, &["fx.live"], &["fx.off", "fx.new"]).await;
    assert_eq!(
        gap(pool, "fx.off").await,
        Some(Gap {
            from: 11,
            through: 12,
            reported: false
        })
    );
    assert_eq!(gap(pool, "fx.new").await, None, "no cursor row, no gap");

    // Holes in the sequence (nothing is deleted above the cursor) record nothing.
    ok(pool, "DELETE FROM events.consumer_gap").await;
    row(pool, 30, RECENT).await; // 13..29 never existed
    cursor(pool, "fx.off", 29).await;
    run(pool, &["fx.live"], &["fx.off"]).await;
    assert_eq!(gap(pool, "fx.off").await, None);
}

#[tokio::test]
async fn reported_gap_rows_are_pruned_after_the_retention_window() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(
        pool,
        "INSERT INTO events.consumer_gap (consumer, from_feed_seq, through_feed_seq, reported_at) VALUES \
         ('fx.old', 1, 2, '2026-08-01 00:00:00+00'), ('fx.fresh', 1, 2, '2026-10-18 00:00:00+00'), \
         ('fx.unreported', 1, 2, NULL)",
    )
    .await;
    run(pool, &[], &[]).await;
    assert_eq!(gap(pool, "fx.old").await, None);
    assert!(gap(pool, "fx.fresh").await.is_some());
    assert!(gap(pool, "fx.unreported").await.is_some());
}

// ------------------------------------------------------------------ resume: the consumer reports

const NAME: &str = "fx.rec";

/// Records the `feed_seq` of every event it accepts; an event this binary does not know is
/// unsupported (what the platform handlers do).
#[derive(Default)]
struct Rec {
    handled: Mutex<Vec<i64>>,
}

impl EventHandler for Rec {
    fn handle<'a>(
        &'a self,
        _cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported("unknown to this binary"));
            }
            self.handled.lock().unwrap().push(event.feed_seq);
            Ok(())
        })
    }
}

impl Rec {
    fn seen(&self) -> Vec<i64> {
        self.handled.lock().unwrap().clone()
    }
}

/// `platform`: whether the `fxplat` module is known (a binary one deploy behind lacks it).
fn registry(rec: &Arc<Rec>, open: &Arc<AtomicBool>, platform: bool, batch: u32) -> Events {
    let open = open.clone();
    let mut b = Events::builder()
        .without_platform_consumers()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
            describer: None,
        })
        // Always registered so the emitting side can write the module's events.
        .module(ModuleEvents {
            schema: GADGETS,
            module: "gadgets",
            emitter: Emitter::Module,
            events: vec![],
            describer: None,
        });
    if platform {
        b = b.module(ModuleEvents {
            schema: FXPLAT,
            module: "fxplat",
            emitter: Emitter::Platform,
            events: vec![EventSpec::new(THING_HAPPENED).version::<ThingHappened>(1)],
            describer: None,
        });
    }
    b.consumer(
        ConsumerSpec::new(NAME, EventFilter::All, rec.clone())
            .on_failure(OnFailure::Block)
            .batch_size(batch),
    )
    .consumer_gate(Arc::new(move |_| open.load(Ordering::SeqCst)))
    .build()
    .unwrap()
}

async fn emit_widgets(test: &TestDb, events: &Events, n: usize) {
    for _ in 0..n {
        let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }
}

async fn emit_thing(test: &TestDb, events: &Events) {
    let draft = EventDraft::new(
        THING_HAPPENED,
        subject(),
        &ThingHappened { what: "w".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    events.emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

async fn publish(test: &TestDb, events: &Events) {
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
}

/// Moves the published events up to `through` back in time so retention may trim them.
async fn age(pool: &PgPool, through: i64) {
    ok(
        pool,
        &format!("UPDATE events.outbox SET occurred_at = '{OLD}' WHERE feed_seq <= {through}"),
    )
    .await;
}

async fn step(events: &Events, test: &TestDb) -> wrapt_events::RunOutcome {
    events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap()
        .run_once()
        .await
        .unwrap()
}

/// A test database where `harness_events` may write audit rows, as the deploy step grants it.
async fn db_with_audit() -> TestDb {
    let test = TestDb::new().await.unwrap();
    ok(
        test.admin(),
        "GRANT USAGE ON SCHEMA audit TO harness_events; GRANT INSERT ON audit.entry TO harness_events",
    )
    .await;
    test
}

/// The `details` of every gap audit entry.
async fn gap_audits(pool: &PgPool) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'events.consumer.gap' ORDER BY occurred_at",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_released_consumer_handles_retained_events_once_and_reports_the_gap_once() {
    let test = db_with_audit().await;
    let pool = test.admin();
    let rec = Arc::new(Rec::default());
    let open = Arc::new(AtomicBool::new(false));
    let events = registry(&rec, &open, true, 200);
    emit_widgets(&test, &events, 6).await;
    publish(&test, &events).await;
    cursor(pool, NAME, 2).await;
    age(pool, 4).await;
    let report = run(pool, &[], &[NAME]).await;
    assert_eq!(report.gaps_recorded, [NAME], "{report:?}");
    assert_eq!(
        gap(pool, NAME).await,
        Some(Gap {
            from: 3,
            through: 4,
            reported: false
        })
    );

    // Gated: no step runs, nothing is reported.
    assert_eq!(step(&events, &test).await.handled, 0);
    assert!(gap_audits(pool).await.is_empty());

    open.store(true, Ordering::SeqCst);
    let out = step(&events, &test).await;
    assert_eq!((out.handled, out.cursor), (2, 6));
    assert_eq!(
        rec.seen(),
        [5, 6],
        "only the retained events, in order, once"
    );
    let audits = gap_audits(pool).await;
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(
        audits[0],
        serde_json::json!({"consumer": NAME, "from_feed_seq": 3, "through_feed_seq": 4})
    );
    assert!(gap(pool, NAME).await.unwrap().reported);

    // A second step and a restarted runner write no second entry.
    step(&events, &test).await;
    let restarted = registry(&rec, &open, true, 200);
    step(&restarted, &test).await;
    assert_eq!(gap_audits(pool).await.len(), 1);
    assert_eq!(rec.seen(), [5, 6]);
}

#[tokio::test]
async fn a_held_consumer_whose_events_were_not_trimmed_reports_nothing() {
    let test = db_with_audit().await;
    let pool = test.admin();
    let rec = Arc::new(Rec::default());
    let open = Arc::new(AtomicBool::new(false));
    let events = registry(&rec, &open, true, 200);
    emit_widgets(&test, &events, 3).await;
    publish(&test, &events).await;
    cursor(pool, NAME, 0).await;
    let report = run(pool, &[], &[NAME]).await;
    assert!(report.gaps_recorded.is_empty(), "{report:?}");
    open.store(true, Ordering::SeqCst);
    let out = step(&events, &test).await;
    assert_eq!(out.handled, 3);
    assert!(gap_audits(pool).await.is_empty());
}

/// The job read the gate as closed, the consumer was released and ran a step, and only then did
/// retention delete: the deleting transaction writes the gap and the next step reports it.
#[tokio::test]
async fn events_deleted_after_the_consumer_was_released_are_still_reported() {
    let test = db_with_audit().await;
    let pool = test.admin();
    let rec = Arc::new(Rec::default());
    let open = Arc::new(AtomicBool::new(false));
    let events = registry(&rec, &open, true, 2);
    emit_widgets(&test, &events, 4).await;
    publish(&test, &events).await;
    cursor(pool, NAME, 0).await;
    let stale_gated = [NAME]; // what the job captured while the gate was closed

    open.store(true, Ordering::SeqCst);
    let out = step(&events, &test).await; // one batch of two: cursor 2, more to come
    assert_eq!(
        (out.handled, out.cursor, out.status),
        (2, 2, RunStatus::More)
    );
    assert!(gap_audits(pool).await.is_empty());

    age(pool, 4).await;
    let report = run(pool, &[], &stale_gated).await;
    assert_eq!(report.gaps_recorded, [NAME], "{report:?}");
    assert_eq!(
        gap(pool, NAME).await,
        Some(Gap {
            from: 3,
            through: 4,
            reported: false
        })
    );

    let out = step(&events, &test).await;
    assert_eq!((out.handled, out.cursor), (0, 2)); // nothing is left on the feed
    assert_eq!(rec.seen(), [1, 2]);
    assert_eq!(gap_audits(pool).await.len(), 1);
}

#[tokio::test]
async fn a_blocked_consumer_with_a_gap_stays_blocked_until_an_admin_unblocks_it() {
    let test = db_with_audit().await;
    let pool = test.admin();
    let rec = Arc::new(Rec::default());
    let open = Arc::new(AtomicBool::new(true));
    let new = registry(&rec, &open, true, 200);
    let behind = registry(&rec, &open, false, 200); // does not know fxplat

    emit_widgets(&test, &new, 1).await; // 1
    emit_thing(&test, &new).await; // 2, unknown to the old binary
    emit_widgets(&test, &new, 2).await; // 3, 4
    publish(&test, &new).await;
    let out = step(&behind, &test).await;
    assert_eq!(
        (out.handled, out.cursor, out.status),
        (1, 1, RunStatus::Blocked)
    );

    // The plugin is turned off and the blocking event expires; a later known event is retained.
    open.store(false, Ordering::SeqCst);
    age(pool, 2).await;
    let report = run(pool, &[], &[NAME]).await;
    assert_eq!(report.gaps_recorded, [NAME], "{report:?}");

    // The binary is now up to date and the plugin is back: without the guard it would resume at 3.
    open.store(true, Ordering::SeqCst);
    let out = step(&new, &test).await;
    assert_eq!((out.handled, out.status), (0, RunStatus::Blocked));
    assert_eq!(gap_audits(pool).await.len(), 1);
    assert_eq!(rec.seen(), [1]);
    assert_eq!(step(&new, &test).await.status, RunStatus::Blocked);

    // Long after the retention window the guard is still there: a blocked consumer keeps its row.
    maintain_for_gated(
        pool,
        &PartitionsConfig::default(),
        date("2030-01-01"),
        &names(&[NAME]),
        &[],
    )
    .await
    .unwrap();
    assert!(
        gap(pool, NAME).await.is_some(),
        "pruning must not remove the gap row of a blocked consumer"
    );
    assert_eq!(step(&new, &test).await.status, RunStatus::Blocked);

    unblock(test.db(), &ctx(), NAME).await.unwrap();
    assert_eq!(
        gap(pool, NAME).await,
        None,
        "the reported gap row is removed"
    );
    let out = step(&new, &test).await;
    assert_eq!((out.handled, out.cursor), (2, 4));
    assert_eq!(rec.seen(), [1, 3, 4]);
    assert_eq!(gap_audits(pool).await.len(), 1);
}

/// The automatic recovery of a blocked consumer re-checks, in the transaction that sets it active,
/// that retention did not delete the blocking event and record a gap since the scan.
#[tokio::test]
async fn recovery_stays_blocked_when_retention_recorded_a_gap_since_the_scan() {
    let test = db_with_audit().await;
    let pool = test.admin();
    let rec = Arc::new(Rec::default());
    let open = Arc::new(AtomicBool::new(true));
    let new = registry(&rec, &open, true, 200);
    let behind = registry(&rec, &open, false, 200);

    emit_widgets(&test, &new, 1).await; // 1
    emit_thing(&test, &new).await; // 2, unknown to the old binary
    emit_widgets(&test, &new, 2).await; // 3, 4
    publish(&test, &new).await;
    let out = step(&behind, &test).await;
    assert_eq!((out.cursor, out.status), (1, RunStatus::Blocked));

    // Between the scan and the recovery step, retention deletes the blocking event and records
    // the gap (the plugin was off for that run).
    open.store(false, Ordering::SeqCst);
    age(pool, 2).await;
    let report = run(pool, &[], &[NAME]).await;
    assert_eq!(report.gaps_recorded, [NAME], "{report:?}");

    let runner = new.consumer_runner(NAME, test.db().clone(), ctx()).unwrap();
    assert!(
        !runner.resume_blocked(1, 3).await.unwrap(),
        "a recorded gap keeps the consumer blocked"
    );
    open.store(true, Ordering::SeqCst);
    assert_eq!(step(&new, &test).await.status, RunStatus::Blocked);
    assert_eq!(rec.seen(), [1]);
}

#[tokio::test]
async fn gated_registered_consumers_are_not_reported_unregistered() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    cursor(pool, "fx.a", 1).await;
    cursor(pool, "fx.g", 1).await;
    cursor(pool, "ghost", 1).await;
    let report = run(pool, &["fx.a"], &["fx.g"]).await;
    assert_eq!(report.unregistered_consumers, ["ghost"], "{report:?}");
}
