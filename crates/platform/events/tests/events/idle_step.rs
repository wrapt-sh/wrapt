//! Consumer steps cost what they do (performance plan PF-04): an idle step is one statement in
//! one transaction, an ignored range moves the cursor with one UPDATE (never zero, never one per
//! event), a consumer with no matching events does not read payloads, and a crash between
//! handling and the cursor advance replays the event (ADR-0006, at-least-once). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::Row;
use support::{
    GADGET_UPDATED, GADGETS, GadgetUpdatedV1, WIDGET_CREATED, WIDGETS, WidgetCreated, as_migrator,
    ctx, ok, outbox_row, subject, widget_draft,
};
use tokio::time::timeout;
use wrapt_core::time::Date;
use wrapt_db::Tx;
use wrapt_events::maintenance::{PartitionsConfig, maintain_for};
use wrapt_events::partitions::weekly_outbox;
use wrapt_events::{
    ConsumerSpec, Emitter, Event, EventFilter, EventHandler, EventSpec, Events, HandlerCtx,
    HandlerError, ModuleEvents, RunStatus,
};
use wrapt_testkit::TestDb;
use wrapt_testkit::statements::{begin_count, capture};

const NAMES: [&str; 5] = ["fx.a", "fx.b", "fx.c", "fx.d", "fx.e"];

/// Records the `feed_seq`s it handled; can hang after recording one (a crash before the cursor
/// moves).
struct Rec {
    seen: Mutex<Vec<i64>>,
    hang_on: Mutex<Option<i64>>,
}

impl Rec {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            hang_on: Mutex::new(None),
        })
    }
    fn seen(&self) -> Vec<i64> {
        self.seen.lock().unwrap().clone()
    }
}

impl EventHandler for Rec {
    fn handle<'a>(
        &'a self,
        _cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(event.feed_seq);
            let hang = *self.hang_on.lock().unwrap() == Some(event.feed_seq);
            if hang {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
}

fn events(consumers: Vec<ConsumerSpec>) -> Events {
    let mut b = Events::builder()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
            describer: None,
        })
        .module(ModuleEvents {
            schema: GADGETS,
            module: "gadgets",
            emitter: Emitter::Module,
            events: vec![EventSpec::new(GADGET_UPDATED).version::<GadgetUpdatedV1>(1)],
            describer: None,
        });
    for c in consumers {
        b = b.consumer(c);
    }
    b.build().unwrap()
}

async fn emit_widgets(test: &TestDb, events: &Events, n: usize) {
    for _ in 0..n {
        let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }
}

async fn emit_gadget(test: &TestDb, events: &Events) {
    let draft = wrapt_events::EventDraft::new(
        GADGET_UPDATED,
        subject(),
        &GadgetUpdatedV1 { title: "t".into() },
        wrapt_events::AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
    events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

async fn publish(test: &TestDb, events: &Events) -> i64 {
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap()
        .max_feed_seq
        .expect("something to publish")
}

fn runner(test: &TestDb, events: &Events, name: &str) -> wrapt_events::ConsumerRunner {
    events
        .consumer_runner(name, test.db().clone(), ctx())
        .unwrap()
}

async fn cursor(test: &TestDb, name: &str) -> i64 {
    sqlx::query("SELECT last_feed_seq FROM events.consumer WHERE name = $1")
        .bind(name)
        .fetch_one(test.admin())
        .await
        .unwrap()
        .get(0)
}

/// The statements of a capture without the `COMMIT`/`ROLLBACK` that ends each transaction.
fn work(statements: &[String]) -> Vec<&String> {
    statements
        .iter()
        .filter(|s| {
            let s = s.trim().trim_end_matches(';').trim_end();
            !s.eq_ignore_ascii_case("COMMIT") && !s.eq_ignore_ascii_case("ROLLBACK")
        })
        .collect()
}

fn cursor_updates(statements: &[String]) -> usize {
    statements
        .iter()
        .filter(|s| s.contains("consumer_done("))
        .count()
}

fn gadget_consumer(name: &'static str, rec: &Arc<Rec>) -> ConsumerSpec {
    ConsumerSpec::new(name, EventFilter::Types(vec![GADGET_UPDATED]), rec.clone())
}

/// Old behaviour for reference (measured before the change): an idle step ran `ensure_cursor`
/// (2 statements, 1 transaction), the feed read (1, 1) and `head_and_cursor` (1, 1): 4 and 3.
#[tokio::test]
async fn an_idle_step_is_one_statement_in_one_transaction() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = events(vec![gadget_consumer(NAMES[0], &rec)]);
    emit_widgets(&test, &events, 3).await;
    let head = publish(&test, &events).await;
    let r = runner(&test, &events, NAMES[0]);
    r.run_once().await.unwrap();
    assert_eq!(cursor(&test, NAMES[0]).await, head);

    let cap = capture();
    let out = r.run_once().await.unwrap();
    let statements = cap.finish();
    assert_eq!(out.status, RunStatus::CaughtUp);
    assert_eq!(out.cursor, head);
    assert_eq!(work(&statements).len(), 1, "{statements:#?}");
    assert_eq!(begin_count(&statements), 1, "{statements:#?}");

    // A runner built later (a restart) finds its cursor in the same one statement.
    let again = runner(&test, &events, NAMES[0]);
    let cap = capture();
    again.run_once().await.unwrap();
    let statements = cap.finish();
    assert_eq!(work(&statements).len(), 1, "{statements:#?}");
    assert_eq!(begin_count(&statements), 1, "{statements:#?}");
    test.close().await.unwrap();
}

/// Old behaviour: a consumer that ignores every event advanced once per batch, but woke and read
/// payload and ACL columns of every event; see the payload test below.
#[tokio::test]
async fn an_ignored_range_moves_the_cursor_with_one_update() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = events(vec![gadget_consumer(NAMES[0], &rec)]);
    emit_widgets(&test, &events, 20).await;
    let head = publish(&test, &events).await;
    let r = runner(&test, &events, NAMES[0]);
    r.run_once().await.unwrap(); // creates the cursor row at 0 if it is absent

    // New unmatched events: one UPDATE for the whole range, not one per event.
    emit_widgets(&test, &events, 30).await;
    let head2 = publish(&test, &events).await;
    assert!(head2 > head);
    let cap = capture();
    let out = r.run_once().await.unwrap();
    let statements = cap.finish();
    assert_eq!((out.handled, out.skipped), (0, 30));
    assert_eq!(cursor_updates(&statements), 1, "{statements:#?}");
    assert_eq!(cursor(&test, NAMES[0]).await, head2);
    assert!(rec.seen().is_empty());
    test.close().await.unwrap();
}

#[tokio::test]
async fn matches_among_ignored_events_cost_one_update_each_and_one_for_the_tail() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = events(vec![gadget_consumer(NAMES[0], &rec)]);
    emit_widgets(&test, &events, 5).await;
    emit_gadget(&test, &events).await;
    emit_widgets(&test, &events, 5).await;
    emit_gadget(&test, &events).await;
    emit_widgets(&test, &events, 5).await;
    let head = publish(&test, &events).await;
    let cap = capture();
    let out = runner(&test, &events, NAMES[0]).run_once().await.unwrap();
    let statements = cap.finish();
    assert_eq!((out.handled, out.skipped, out.cursor), (2, 15, head));
    // One per handled event, one for the ignored tail.
    assert_eq!(cursor_updates(&statements), 3, "{statements:#?}");
    assert_eq!(rec.seen().len(), 2);
    test.close().await.unwrap();
}

/// Old behaviour: every consumer's feed read selected `payload` for every event.
#[tokio::test]
async fn consumers_with_no_matching_events_do_not_read_payload_columns() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = events(NAMES.iter().map(|n| gadget_consumer(n, &rec)).collect());
    emit_widgets(&test, &events, 10).await;
    publish(&test, &events).await;
    let cap = capture();
    for name in NAMES {
        let out = runner(&test, &events, name).run_once().await.unwrap();
        assert_eq!((out.handled, out.skipped), (0, 10));
    }
    let statements = cap.finish();
    assert!(!statements.is_empty());
    for s in &statements {
        // Only this function reads whole events; `consumer_batch` returns their positions.
        assert!(!s.contains("consumer_events("), "{s}");
    }
    test.close().await.unwrap();
}

/// A range that no consumer matches must still move the cursor, or the outbox partition stays
/// pinned: after one step the old partition is droppable.
#[tokio::test]
async fn an_unmatched_only_range_becomes_eligible_for_retention() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = events(vec![gadget_consumer(NAMES[0], &rec)]);
    let admin = test.admin();
    as_migrator(
        admin,
        &[&weekly_outbox("2026-09-07".parse::<Date>().unwrap())
            .unwrap()
            .sql],
    )
    .await;
    for (n, id) in [
        "00000000-0000-7000-8000-0000000000b1",
        "00000000-0000-7000-8000-0000000000b2",
    ]
    .into_iter()
    .enumerate()
    {
        ok(admin, &outbox_row(id, "2026-09-08 10:00:00+00")).await;
        ok(
            admin,
            &format!(
                "UPDATE events.outbox SET feed_seq = {}, published_at = now() WHERE id = '{id}'",
                n + 1
            ),
        )
        .await;
    }
    let cfg = PartitionsConfig::default();
    let consumers = vec![NAMES[0].to_owned()];
    let today = "2026-10-19".parse::<Date>().unwrap();
    // Before the consumer ran (cursor 0 once created), the partition is kept and reported.
    ok(
        admin,
        "INSERT INTO events.consumer (name, last_feed_seq) VALUES ('fx.a', 0)",
    )
    .await;
    let report = maintain_for(admin, &cfg, today, Some(&consumers))
        .await
        .unwrap();
    assert_eq!(report.kept_unconsumed, ["events.outbox_p20260907"]);

    let out = runner(&test, &events, NAMES[0]).run_once().await.unwrap();
    assert_eq!((out.handled, out.cursor), (0, 2));
    let report = maintain_for(admin, &cfg, today, Some(&consumers))
        .await
        .unwrap();
    assert!(report.kept_unconsumed.is_empty(), "{report:?}");
    assert_eq!(report.dropped, ["events.outbox_p20260907"]);
    test.close().await.unwrap();
}

/// ADR-0006: delivery is at-least-once. A crash after the handler ran and before the cursor
/// moved replays that event (handlers are idempotent); events before it do not replay.
#[tokio::test]
async fn a_crash_between_handling_and_the_cursor_advance_replays_the_event() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = events(vec![gadget_consumer(NAMES[0], &rec)]);
    emit_gadget(&test, &events).await;
    emit_gadget(&test, &events).await;
    emit_gadget(&test, &events).await;
    let head = publish(&test, &events).await;
    let (first, second) = (head - 2, head - 1);
    *rec.hang_on.lock().unwrap() = Some(second);
    {
        let r = runner(&test, &events, NAMES[0]);
        let step = r.run_once();
        tokio::pin!(step);
        let recorded = async {
            while rec.seen().len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        // The handler hangs after recording, like a killed process; dropping the step is the crash.
        tokio::select! {
            result = &mut step => panic!("the step ended: {result:?}"),
            r = timeout(Duration::from_secs(30), recorded) => r.expect("the handler ran"),
        }
    }
    assert_eq!(rec.seen(), [first, second]);
    assert_eq!(cursor(&test, NAMES[0]).await, first);

    *rec.hang_on.lock().unwrap() = None;
    let out = runner(&test, &events, NAMES[0]).run_once().await.unwrap();
    assert_eq!((out.handled, out.cursor), (2, head));
    assert_eq!(rec.seen(), [first, second, second, head]);
    test.close().await.unwrap();
}

/// An idle publisher is one statement too.
#[tokio::test]
async fn an_idle_publisher_batch_is_one_statement() {
    let test = TestDb::new().await.unwrap();
    let events = events(vec![]);
    emit_widgets(&test, &events, 2).await;
    publish(&test, &events).await;
    let p = events.publisher(test.db().clone(), ctx());
    let cap = capture();
    let out = p.publish_batch().await.unwrap();
    let statements = cap.finish();
    assert_eq!(out.published, 0);
    assert_eq!(work(&statements).len(), 1, "{statements:#?}");
    test.close().await.unwrap();
}

// ---------------------------------------------------------------------------------------------
// The typed wake (perf audit F9). Counting is structural: a count of consumer scans in a window,
// never a latency.

mod typed {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;
    use support::wired::{
        Seen, Wired, consumer, cursor, emit_gadget, emit_widget, events_with, eventually, publish,
        scans,
    };

    const TEN_MINUTES: Duration = Duration::from_secs(600);

    /// Before the change: every caught-up consumer ran a scan every second (at least five in the
    /// window).
    #[tokio::test]
    async fn idle_typed_consumers_issue_no_statements() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(
            NAMES
                .iter()
                .map(|n| consumer(n, &[GADGET_UPDATED], &seen))
                .collect(),
            None,
        );
        let mut wired = Wired::new();
        wired.listener(&test);
        for name in NAMES {
            wired.runner(&test, &events, name, TEN_MINUTES);
        }
        wired.settle(&test, &NAMES).await;

        let cap = capture();
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let statements = cap.finish();
        assert_eq!(scans(&statements), 0, "{statements:#?}");
        wired.stop().await;
        test.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_batch_wakes_only_the_consumers_of_its_types() {
        let test = TestDb::new().await.unwrap();
        let a = Seen::new();
        let b = Seen::new();
        let mut specs = vec![consumer("fx.a", &[GADGET_UPDATED], &a)];
        specs.extend(
            NAMES
                .iter()
                .skip(1)
                .map(|n| consumer(n, &[WIDGET_CREATED], &b)),
        );
        let events = events_with(specs, None);
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        for name in NAMES.iter().skip(1) {
            wired.runner(&test, &events, name, TEN_MINUTES);
        }
        let mut all = vec!["fx.a"];
        all.extend(NAMES.iter().skip(1).copied());
        wired.settle(&test, &all).await;

        emit_gadget(&test, &events).await;
        let cap = capture();
        let head = publish(&test, &events).await;
        eventually("consumer A handled the event", || async {
            a.handled() == [head]
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let statements = cap.finish();

        for name in NAMES.iter().skip(1) {
            assert_eq!(cursor(&test, name).await, Some(0), "{name} was woken");
        }
        assert!(b.handled().is_empty());
        assert!(scans(&statements) < 5, "{statements:#?}");
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// A consumer of a rare type: the head moving 1,000 events past its cursor wakes it, so its
    /// cursor does not lag without bound (and no fallback poll is needed).
    #[tokio::test]
    async fn the_head_rule_moves_a_rare_consumers_cursor() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(vec![consumer("fx.a", &[GADGET_UPDATED], &seen)], None);
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        wired.settle(&test, &["fx.a"]).await;

        support::insert_rows(test.admin(), 1_001).await;
        let head = publish(&test, &events).await;
        assert!(head >= 1_001);
        // The head rule bounds the lag: once the head is 1,000 past the cursor it steps (the head
        // it sees may be 1,000 or 1,001, depending on which batch had committed).
        eventually("the cursor jumped over the ignored range", || async {
            cursor(&test, "fx.a").await.is_some_and(|c| c >= 1_000)
        })
        .await;
        assert!(seen.handled().is_empty());
        wired.stop().await;
        test.close().await.unwrap();
    }

    #[tokio::test]
    async fn the_fallback_poll_steps_without_any_listener() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(vec![consumer("fx.a", &[WIDGET_CREATED], &seen)], None);
        let mut wired = Wired::new();
        wired.runner(&test, &events, "fx.a", Duration::from_millis(200));
        eventually("the cursor row", || async {
            cursor(&test, "fx.a").await.is_some()
        })
        .await;
        emit_widget(&test, &events).await;
        let head = publish(&test, &events).await;
        eventually("the event was handled", || async {
            seen.handled() == [head]
        })
        .await;
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// A deferred event is offered again after a second, without any further notification.
    #[tokio::test]
    async fn a_deferred_event_is_offered_again_after_a_second_without_a_wake() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::deferring_once();
        let events = events_with(vec![consumer("fx.a", &[WIDGET_CREATED], &seen)], None);
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        wired.settle(&test, &["fx.a"]).await;

        emit_widget(&test, &events).await;
        let head = publish(&test, &events).await;
        eventually("the event was handled after the deferral", || async {
            seen.handled() == [head]
        })
        .await;
        assert_eq!(seen.calls(), 2, "deferred once, then accepted");
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// Before the change a gated consumer ran `head_and_cursor` every second.
    #[tokio::test]
    async fn a_gated_consumer_sends_no_statement_and_resumes_when_the_gate_opens() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let open = std::sync::Arc::new(AtomicBool::new(false));
        let gate: wrapt_events::ConsumerGate = {
            let open = open.clone();
            std::sync::Arc::new(move |_name: &str| open.load(Ordering::SeqCst))
        };
        let events = events_with(vec![consumer("fx.a", &[WIDGET_CREATED], &seen)], Some(gate));
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        wired.settle(&test, &[]).await;

        let cap = capture();
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let statements = cap.finish();
        assert!(statements.is_empty(), "{statements:#?}");

        emit_widget(&test, &events).await;
        let head = publish(&test, &events).await;
        open.store(true, Ordering::SeqCst);
        eventually("the waiting event was handled", || async {
            seen.handled() == [head]
        })
        .await;
        wired.stop().await;
        test.close().await.unwrap();
    }

    /// A head the database no longer has (retention dropped the newest events, an admin reset the
    /// cursor): the head rule fires once for it, then the consumer waits for something new.
    #[tokio::test]
    async fn a_stale_head_does_not_make_a_consumer_scan_continuously() {
        let test = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(vec![consumer("fx.a", &[GADGET_UPDATED], &seen)], None);
        let mut wired = Wired::new();
        wired.listener(&test);
        wired.runner(&test, &events, "fx.a", TEN_MINUTES);
        wired.settle(&test, &["fx.a"]).await;

        // A head far above anything in the database, with no event behind it.
        sqlx::query("SELECT pg_notify('events_feed', '5000')")
            .execute(test.admin())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let cap = capture();
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        let statements = cap.finish();
        assert!(scans(&statements) <= 2, "{} scans", scans(&statements));
        assert_eq!(cursor(&test, "fx.a").await, Some(0));
        wired.stop().await;
        test.close().await.unwrap();
    }
}
