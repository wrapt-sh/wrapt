//! The consumer runtime against a real database (plan T10). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row;
use support::{
    FXPLAT, GADGET_UPDATED, GADGETS, GadgetUpdatedV1, GadgetUpdatedV2, THING_HAPPENED,
    ThingHappened, WIDGET_CREATED, WIDGETS, WidgetCreated, ctx, gadget_v1_to_v2, subject,
    widget_draft,
};
use tokio::sync::oneshot;
use tokio::time::timeout;
use wrapt_core::id::CorrelationId;
use wrapt_db::Tx;
use wrapt_events::consumers::{replay_parked, reset_cursor, unblock};
use wrapt_events::feed::{Payloads, read_after};
use wrapt_events::{
    AclSnapshot, Backoff, ConsumerSpec, Emitter, Event, EventDraft, EventFilter, EventHandler,
    EventId, EventSpec, Events, HandlerCtx, HandlerError, ModuleEvents, OnFailure, RunStatus,
    StartFrom, dedupe,
};
use wrapt_testkit::TestDb;

const NAME: &str = "fx.rec";

// ---------------------------------------------------------------- the recording handler

#[derive(Debug, Clone)]
struct Seen {
    feed_seq: i64,
    event_id: EventId,
    event_type: String,
    attempt: u32,
    version: u16,
    known: bool,
    payload: Value,
    correlation: CorrelationId,
    ctx_correlation: CorrelationId,
    causation: EventId,
    consumer: String,
    ok: bool,
}

type Behaviour = Arc<dyn Fn(&Event, u32) -> Result<(), HandlerError> + Send + Sync>;

struct Rec {
    seen: Mutex<Vec<Seen>>,
    behaviour: RwLock<Behaviour>,
    /// Return `Unsupported` for events this binary does not know (what the platform handlers do).
    strict: bool,
}

impl Rec {
    fn new() -> Arc<Self> {
        Self::with(|_, _| Ok(()))
    }

    fn with(
        f: impl Fn(&Event, u32) -> Result<(), HandlerError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            behaviour: RwLock::new(Arc::new(f)),
            strict: true,
        })
    }

    fn calls(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn handled(&self) -> Vec<i64> {
        self.calls()
            .iter()
            .filter(|s| s.ok)
            .map(|s| s.feed_seq)
            .collect()
    }
}

impl EventHandler for Rec {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let behaviour = self.behaviour.read().unwrap().clone();
            let result = if self.strict && !event.known {
                Err(HandlerError::unsupported(format!(
                    "{} v{} is unknown to this binary",
                    event.event_type, event.schema_version
                )))
            } else {
                behaviour(event, cx.attempt())
            };
            self.seen.lock().unwrap().push(Seen {
                feed_seq: event.feed_seq,
                event_id: event.id,
                event_type: event.event_type.clone(),
                attempt: cx.attempt(),
                version: event.schema_version,
                known: event.known,
                payload: event.payload.clone(),
                correlation: event.correlation_id,
                ctx_correlation: cx.ctx().correlation_id(),
                causation: cx.causation_id(),
                consumer: cx.consumer().to_owned(),
                ok: result.is_ok(),
            });
            result
        })
    }
}

fn spec(rec: &Arc<Rec>, filter: EventFilter) -> ConsumerSpec {
    ConsumerSpec::new(NAME, filter, rec.clone()).backoff(Backoff {
        initial: Duration::from_millis(1),
        max: Duration::from_millis(4),
    })
}

// ---------------------------------------------------------------- registries and events

/// The fixture registry. `gadget_v2`: gadgets has versions 1 and 2, else only 1. `platform`:
/// whether the `fxplat` module is known.
fn events_with(gadget_v2: bool, platform: bool, consumers: Vec<ConsumerSpec>) -> Events {
    let gadget = if gadget_v2 {
        EventSpec::new(GADGET_UPDATED)
            .version::<GadgetUpdatedV1>(1)
            .version_upcast::<GadgetUpdatedV2>(2, gadget_v1_to_v2)
    } else {
        EventSpec::new(GADGET_UPDATED).version::<GadgetUpdatedV1>(1)
    };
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
            events: vec![gadget],
            describer: None,
        });
    if platform {
        b = b.module(ModuleEvents {
            schema: FXPLAT,
            module: "fxplat",
            emitter: Emitter::Platform,
            events: vec![EventSpec::new(THING_HAPPENED).version::<support::ThingHappened>(1)],
            describer: None,
        });
    }
    for c in consumers {
        b = b.consumer(c);
    }
    b.build().unwrap()
}

/// Everything known: widgets, gadgets v1 and v2, fxplat.
fn full(consumers: Vec<ConsumerSpec>) -> Events {
    events_with(true, true, consumers)
}

/// A binary that is one deploy behind: gadgets v1 only, no `fxplat`.
fn old(consumers: Vec<ConsumerSpec>) -> Events {
    events_with(false, false, consumers)
}

async fn emit_widgets(test: &TestDb, events: &Events, n: usize) {
    for _ in 0..n {
        let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }
}

async fn emit_gadget_v1(test: &TestDb, events: &Events) {
    let draft = EventDraft::new(
        GADGET_UPDATED,
        subject(),
        &GadgetUpdatedV1 { title: "t".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
    events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

/// Emitted by the newest binary (`full`): schema version 2.
async fn emit_gadget_v2(test: &TestDb, events: &Events) {
    let draft = EventDraft::new(
        GADGET_UPDATED,
        subject(),
        &GadgetUpdatedV2 { name: "n".into() },
        AclSnapshot::org(),
    )
    .unwrap();
    let mut tx = Tx::begin(test.db(), GADGETS, &ctx()).await.unwrap();
    events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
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

async fn publish(test: &TestDb, events: &Events) -> i64 {
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap()
        .max_feed_seq
        .expect("something to publish")
}

/// Emits and publishes `n` widget events; returns the head.
async fn widgets(test: &TestDb, events: &Events, n: usize) -> i64 {
    emit_widgets(test, events, n).await;
    publish(test, events).await
}

async fn feed(test: &TestDb) -> Vec<Event> {
    read_after(test.db(), &ctx(), 0, 1000, Payloads::With)
        .await
        .unwrap()
}

// ---------------------------------------------------------------- database inspection

#[derive(Debug)]
struct Cursor {
    seq: i64,
    state: String,
    reason: Option<String>,
    error: Option<String>,
}

async fn cursor(test: &TestDb, name: &str) -> Cursor {
    let r = sqlx::query(
        "SELECT last_feed_seq, state, blocked_reason, last_error FROM events.consumer WHERE name = $1",
    )
    .bind(name)
    .fetch_one(test.admin())
    .await
    .unwrap();
    Cursor {
        seq: r.get(0),
        state: r.get(1),
        reason: r.get(2),
        error: r.get(3),
    }
}

#[derive(Debug)]
struct Dead {
    feed_seq: i64,
    reason: String,
    error: String,
    attempts: i64,
    resolved: bool,
}

async fn dead(test: &TestDb, name: &str) -> Vec<Dead> {
    sqlx::query(
        "SELECT feed_seq, reason, error, attempts, resolved_at IS NOT NULL FROM events.dead_letter \
         WHERE consumer = $1 ORDER BY feed_seq",
    )
    .bind(name)
    .fetch_all(test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| Dead {
        feed_seq: r.get(0),
        reason: r.get(1),
        error: r.get(2),
        attempts: r.get(3),
        resolved: r.get(4),
    })
    .collect()
}

async fn wait_until<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while !f().await {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn shutdown_signal() -> (
    oneshot::Sender<()>,
    impl std::future::Future<Output = ()> + Send,
) {
    let (tx, rx) = oneshot::channel::<()>();
    (tx, async move {
        let _ = rx.await;
    })
}

// ---------------------------------------------------------------- filters, order, cursor

#[tokio::test]
async fn a_consumer_sees_only_matching_events_in_order_and_the_cursor_passes_the_rest() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::Types(vec![GADGET_UPDATED]))]);
    emit_gadget_v2(&test, &events).await;
    emit_widgets(&test, &events, 1).await;
    emit_gadget_v2(&test, &events).await;
    emit_widgets(&test, &events, 1).await;
    let head = publish(&test, &events).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!((out.handled, out.skipped, out.parked), (2, 2, 0));
    assert_eq!(out.status, RunStatus::CaughtUp);
    assert_eq!(out.cursor, head);
    let all = feed(&test).await;
    let gadget_seqs: Vec<i64> = all
        .iter()
        .filter(|e| e.event_type == GADGET_UPDATED)
        .map(|e| e.feed_seq)
        .collect();
    assert_eq!(rec.handled(), gadget_seqs);
    assert_eq!(cursor(&test, NAME).await.seq, head);
    test.close().await.unwrap();
}

#[tokio::test]
async fn all_and_module_filters_match_as_documented() {
    let test = TestDb::new().await.unwrap();
    let all = Rec::new();
    let by_module = Rec::new();
    let events = full(vec![
        ConsumerSpec::new("fx.all", EventFilter::All, all.clone()),
        ConsumerSpec::new(
            "fx.mod",
            EventFilter::Modules(vec!["gadgets"]),
            by_module.clone(),
        ),
    ]);
    emit_widgets(&test, &events, 1).await;
    emit_gadget_v1(&test, &events).await;
    emit_thing(&test, &events).await;
    publish(&test, &events).await;
    for name in ["fx.all", "fx.mod"] {
        let runner = events
            .consumer_runner(name, test.db().clone(), ctx())
            .unwrap();
        runner.run_once().await.unwrap();
    }
    assert_eq!(all.calls().len(), 3);
    let types: Vec<String> = by_module
        .calls()
        .into_iter()
        .map(|s| s.event_type)
        .collect();
    assert_eq!(types, [GADGET_UPDATED]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_unknown_consumer_name_has_no_runner() {
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::All)]);
    let test = TestDb::new().await.unwrap();
    assert!(
        events
            .consumer_runner("fx.nope", test.db().clone(), ctx())
            .is_none()
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_cursor_survives_a_dropped_runner() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::All).batch_size(3)]);
    let head = widgets(&test, &events, 6).await;
    let first = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = first.run_once().await.unwrap();
    assert_eq!((out.handled, out.status), (3, RunStatus::More));
    drop(first);
    assert_eq!(rec.calls().len(), 3);
    let second = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = second.run_once().await.unwrap();
    assert_eq!(out.handled, 3);
    let seqs = rec.handled();
    assert_eq!(seqs.len(), 6);
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    assert_eq!(cursor(&test, NAME).await.seq, head);
    test.close().await.unwrap();
}

#[tokio::test]
async fn start_from_head_skips_older_events() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::All).start(StartFrom::Head)]);
    let old_head = widgets(&test, &events, 2).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.handled, 0);
    assert_eq!(cursor(&test, NAME).await.seq, old_head);
    let head = widgets(&test, &events, 1).await;
    runner.run_once().await.unwrap();
    assert_eq!(rec.handled(), [head]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_lag_gauge_is_head_minus_cursor() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::All).batch_size(2)]);
    let head = widgets(&test, &events, 5).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    let c = cursor(&test, NAME).await.seq;
    assert_eq!(events.metrics().snapshot().consumer_lag[NAME], head - c);
    assert_eq!(head - c, 3);
    runner.run_once().await.unwrap();
    runner.run_once().await.unwrap();
    assert_eq!(events.metrics().snapshot().consumer_lag[NAME], 0);
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- failures

#[tokio::test]
async fn a_retryable_failure_is_retried_and_handled_once() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::with(|_, attempt| {
        if attempt < 3 {
            Err(HandlerError::retryable("not yet"))
        } else {
            Ok(())
        }
    });
    let events = full(vec![spec(&rec, EventFilter::All).max_attempts(5)]);
    widgets(&test, &events, 1).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!((out.handled, out.parked), (1, 0));
    let attempts: Vec<u32> = rec.calls().iter().map(|s| s.attempt).collect();
    assert_eq!(attempts, [1, 2, 3]);
    assert_eq!(rec.handled().len(), 1);
    assert!(dead(&test, NAME).await.is_empty());
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_deferred_event_keeps_the_cursor_burns_no_attempt_and_is_offered_again() {
    let test = TestDb::new().await.unwrap();
    let open = Arc::new(AtomicBool::new(false));
    let o = open.clone();
    let rec = Rec::with(move |_, _| {
        if o.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(HandlerError::defer("a neighbour is not enabled"))
        }
    });
    let events = full(vec![spec(&rec, EventFilter::All).max_attempts(2)]);
    let head = widgets(&test, &events, 1).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    // More often than the attempts allow: nothing is parked and the cursor does not move.
    for _ in 0..5 {
        let out = runner.run_once().await.unwrap();
        assert_eq!((out.handled, out.parked), (0, 0));
    }
    assert!(dead(&test, NAME).await.is_empty());
    assert!(cursor(&test, NAME).await.seq < head);
    assert_eq!(rec.calls().iter().map(|c| c.attempt).max(), Some(1));
    open.store(true, Ordering::SeqCst);
    let out = runner.run_once().await.unwrap();
    assert_eq!((out.handled, out.parked), (1, 0));
    assert_eq!(cursor(&test, NAME).await.seq, head);
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_exhausted_retry_parks_the_event_and_the_consumer_goes_on() {
    let test = TestDb::new().await.unwrap();
    let fail_seq = Arc::new(Mutex::new(0_i64));
    let f = fail_seq.clone();
    let rec = Rec::with(move |e, _| {
        if e.feed_seq == *f.lock().unwrap() {
            Err(HandlerError::retryable("database is down"))
        } else {
            Ok(())
        }
    });
    let events = full(vec![spec(&rec, EventFilter::All).max_attempts(3)]);
    let head = widgets(&test, &events, 2).await;
    *fail_seq.lock().unwrap() = head - 1;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!((out.handled, out.parked), (1, 1));
    let letters = dead(&test, NAME).await;
    assert_eq!(letters.len(), 1);
    let d = &letters[0];
    assert_eq!(
        (d.feed_seq, d.attempts, d.reason.as_str()),
        (head - 1, 3, "failed")
    );
    assert!(d.error.contains("database is down"), "{}", d.error);
    assert!(!d.resolved);
    assert_eq!(cursor(&test, NAME).await.seq, head);
    assert_eq!(rec.handled(), [head]);
    assert_eq!(events.metrics().snapshot().dead_letters_total[NAME], 1);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_permanent_failure_parks_after_one_attempt() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::with(|_, _| Err(HandlerError::permanent("cannot decode")));
    let events = full(vec![spec(&rec, EventFilter::All).max_attempts(5)]);
    widgets(&test, &events, 1).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.parked, 1);
    assert_eq!(rec.calls().len(), 1);
    let letters = dead(&test, NAME).await;
    assert_eq!(
        (letters[0].attempts, letters[0].reason.as_str()),
        (1, "failed")
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_long_error_is_truncated() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::with(|_, _| Err(HandlerError::permanent("é".repeat(50_000))));
    let events = full(vec![spec(&rec, EventFilter::All)]);
    widgets(&test, &events, 1).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    let letters = dead(&test, NAME).await;
    assert!(
        letters[0].error.len() < 10_000,
        "{}",
        letters[0].error.len()
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn block_stops_at_the_failing_event_until_unblock() {
    let test = TestDb::new().await.unwrap();
    let broken = Arc::new(AtomicBool::new(true));
    let target = Arc::new(Mutex::new(0_i64));
    let (b, t) = (broken.clone(), target.clone());
    let rec = Rec::with(move |e, _| {
        if b.load(Ordering::SeqCst) && e.feed_seq == *t.lock().unwrap() {
            Err(HandlerError::retryable("still broken"))
        } else {
            Ok(())
        }
    });
    let events = full(vec![
        spec(&rec, EventFilter::All)
            .on_failure(OnFailure::Block)
            .max_attempts(2),
    ]);
    let head = widgets(&test, &events, 3).await;
    *target.lock().unwrap() = head - 1;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.status, RunStatus::Blocked);
    assert_eq!(out.handled, 1);
    let c = cursor(&test, NAME).await;
    assert_eq!(c.seq, head - 2, "the cursor stays before the failing event");
    assert_eq!(c.state, "blocked");
    assert_eq!(c.reason.as_deref(), Some("failed"));
    assert!(c.error.unwrap().contains("still broken"));
    assert!(dead(&test, NAME).await.is_empty());
    let calls = rec.calls().len();
    assert_eq!(calls, 3, "one success and two attempts");
    // Blocked: no handler call.
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.status, RunStatus::Blocked);
    assert_eq!(rec.calls().len(), calls);
    // Unblock and the event is retried, then the rest follows.
    broken.store(false, Ordering::SeqCst);
    unblock(test.db(), &ctx(), NAME).await.unwrap();
    let c = cursor(&test, NAME).await;
    assert_eq!(
        (c.state.as_str(), c.reason, c.error),
        ("active", None, None)
    );
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.status, RunStatus::CaughtUp);
    assert_eq!(rec.handled(), [head - 2, head - 1, head]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_spawned_run_stays_alive_while_blocked_and_resumes_after_unblock() {
    let test = TestDb::new().await.unwrap();
    let broken = Arc::new(AtomicBool::new(true));
    let b = broken.clone();
    let rec = Rec::with(move |_, _| {
        if b.load(Ordering::SeqCst) {
            Err(HandlerError::permanent("broken"))
        } else {
            Ok(())
        }
    });
    let events = full(vec![
        spec(&rec, EventFilter::All).on_failure(OnFailure::Block),
    ]);
    let first = widgets(&test, &events, 1).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let (stop, signal) = shutdown_signal();
    let task = tokio::spawn(runner.run(signal));
    wait_until("the block", || async {
        cursor_state(&test).await == "blocked"
    })
    .await;
    assert!(!task.is_finished(), "run stays alive while blocked");
    // A second event arrives while blocked; fix the handler and unblock.
    let second = widgets(&test, &events, 1).await;
    broken.store(false, Ordering::SeqCst);
    unblock(test.db(), &ctx(), NAME).await.unwrap();
    wait_until("both events", || async {
        cursor(&test, NAME).await.seq == second
    })
    .await;
    let handled = rec.handled();
    assert_eq!(handled, [first, second]);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    test.close().await.unwrap();
}

async fn cursor_state(test: &TestDb) -> String {
    sqlx::query_scalar("SELECT state FROM events.consumer WHERE name = $1")
        .bind(NAME)
        .fetch_optional(test.admin())
        .await
        .unwrap()
        .unwrap_or_default()
}

// ---------------------------------------------------------------- admin

#[tokio::test]
async fn replay_parked_rehandles_a_parked_event_and_resolves_it() {
    let test = TestDb::new().await.unwrap();
    let broken = Arc::new(AtomicBool::new(true));
    let b = broken.clone();
    let rec = Rec::with(move |_, _| {
        if b.load(Ordering::SeqCst) {
            Err(HandlerError::permanent("broken"))
        } else {
            Ok(())
        }
    });
    let events = full(vec![spec(&rec, EventFilter::All)]);
    let head = widgets(&test, &events, 1).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    // Still broken: the replay leaves it parked.
    let out = replay_parked(&events, test.db(), &ctx(), NAME)
        .await
        .unwrap();
    assert_eq!((out.replayed, out.resolved, out.still_parked), (1, 0, 1));
    assert!(!dead(&test, NAME).await[0].resolved);
    broken.store(false, Ordering::SeqCst);
    let out = replay_parked(&events, test.db(), &ctx(), NAME)
        .await
        .unwrap();
    assert_eq!((out.replayed, out.resolved, out.still_parked), (1, 1, 0));
    let letters = dead(&test, NAME).await;
    assert!(letters[0].resolved);
    assert_eq!(rec.handled(), [head]);
    // Nothing unresolved is left.
    let out = replay_parked(&events, test.db(), &ctx(), NAME)
        .await
        .unwrap();
    assert_eq!(out.replayed, 0);
    // The cursor is not touched.
    assert_eq!(cursor(&test, NAME).await.seq, head);
    test.close().await.unwrap();
}

#[tokio::test]
async fn replay_parked_of_an_unknown_consumer_is_an_error() {
    let test = TestDb::new().await.unwrap();
    let events = full(vec![]);
    assert!(
        replay_parked(&events, test.db(), &ctx(), "fx.nope")
            .await
            .is_err()
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn reset_cursor_redelivers_the_events_after_the_new_position() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::All)]);
    let head = widgets(&test, &events, 4).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    assert_eq!(rec.calls().len(), 4);
    reset_cursor(test.db(), &ctx(), NAME, head - 2)
        .await
        .unwrap();
    runner.run_once().await.unwrap();
    let seqs = rec.handled();
    assert_eq!(&seqs[4..], [head - 1, head]);
    assert_eq!(cursor(&test, NAME).await.seq, head);
    // Reset to the beginning.
    reset_cursor(test.db(), &ctx(), NAME, 0).await.unwrap();
    runner.run_once().await.unwrap();
    assert_eq!(rec.calls().len(), 10);
    test.close().await.unwrap();
}

/// Resets the cursor to 0 the first time it handles a given event.
struct ResetOnce {
    at: i64,
    done: AtomicBool,
    calls: AtomicUsize,
}

impl EventHandler for ResetOnce {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if event.feed_seq == self.at && !self.done.swap(true, Ordering::SeqCst) {
                reset_cursor(cx.db(), cx.ctx(), cx.consumer(), 0)
                    .await
                    .map_err(|e| HandlerError::permanent(e.to_string()))?;
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_lost_compare_and_set_ends_the_batch_without_moving_the_cursor_back() {
    let test = TestDb::new().await.unwrap();
    // Publish first so the third event's `feed_seq` is known to the handler.
    let plain = full(vec![]);
    let head = widgets(&test, &plain, 5).await;
    let handler = Arc::new(ResetOnce {
        at: head - 2,
        done: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let events = full(vec![ConsumerSpec::new(
        NAME,
        EventFilter::All,
        handler.clone(),
    )]);
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    // Events 1 and 2 were committed, the third reset the cursor to 0 and lost its update.
    assert_eq!(handler.calls.load(Ordering::SeqCst), 3);
    assert_eq!(out.handled, 2);
    assert_eq!(cursor(&test, NAME).await.seq, 0);
    assert_eq!(out.cursor, 0);
    // The next run starts over from the reset position.
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.cursor, head);
    assert_eq!(handler.calls.load(Ordering::SeqCst), 3 + 5);
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- context

#[tokio::test]
async fn the_handler_context_carries_the_correlation_and_causation_ids() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::All)]);
    widgets(&test, &events, 2).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    let stored = feed(&test).await;
    let calls = rec.calls();
    assert_eq!(calls.len(), 2);
    for (call, event) in calls.iter().zip(&stored) {
        assert_eq!(call.correlation, event.correlation_id);
        assert_eq!(call.ctx_correlation, event.correlation_id);
        assert_eq!(call.causation, event.id);
        assert_eq!(call.event_id, event.id);
        assert_eq!(call.consumer, NAME);
        assert_eq!(call.attempt, 1);
    }
    assert_ne!(calls[0].ctx_correlation, calls[1].ctx_correlation);
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- upcasting and rolling deploys

#[tokio::test]
async fn an_old_event_arrives_upcast_and_the_stored_row_stays() {
    let test = TestDb::new().await.unwrap();
    let producer = old(vec![]);
    emit_gadget_v1(&test, &producer).await;
    publish(&test, &producer).await;
    let rec = Rec::new();
    let events = full(vec![spec(&rec, EventFilter::Types(vec![GADGET_UPDATED]))]);
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    let calls = rec.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].known);
    assert_eq!(calls[0].version, 2);
    assert_eq!(calls[0].payload, json!({"name": "t"}));
    let r = sqlx::query("SELECT schema_version, payload FROM events.outbox")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(r.get::<i16, _>(0), 1);
    assert_eq!(r.get::<Value, _>(1), json!({"title": "t"}));
    test.close().await.unwrap();
}

/// A gadget v2, a platform event unknown to `old`, and a widget, published by the newest binary.
async fn rolling_world(test: &TestDb) -> (i64, i64, i64) {
    let newest = full(vec![]);
    emit_gadget_v2(test, &newest).await;
    let gadget = publish(test, &newest).await;
    emit_thing(test, &newest).await;
    let thing = publish(test, &newest).await;
    emit_widgets(test, &newest, 1).await;
    let widget = publish(test, &newest).await;
    (gadget, thing, widget)
}

#[tokio::test]
async fn under_park_unsupported_events_are_parked_at_once_and_replayed_after_the_upgrade() {
    let test = TestDb::new().await.unwrap();
    let (gadget, thing, widget) = rolling_world(&test).await;

    // The old binary: three consumers.
    let (a, b, c) = (Rec::new(), Rec::new(), Rec::new());
    let events = old(vec![
        ConsumerSpec::new(
            "fx.named",
            EventFilter::Types(vec![GADGET_UPDATED]),
            a.clone(),
        ),
        ConsumerSpec::new("fx.every", EventFilter::All, b.clone()),
        ConsumerSpec::new(
            "fx.other",
            EventFilter::Types(vec![WIDGET_CREATED]),
            c.clone(),
        ),
    ]);
    for name in ["fx.named", "fx.every", "fx.other"] {
        let runner = events
            .consumer_runner(name, test.db().clone(), ctx())
            .unwrap();
        let out = runner.run_once().await.unwrap();
        assert_eq!(out.status, RunStatus::CaughtUp, "{name}");
        assert_eq!(out.cursor, widget, "{name}: the cursor moves on");
    }
    let named = dead(&test, "fx.named").await;
    assert_eq!(named.len(), 1);
    assert_eq!(
        (
            named[0].feed_seq,
            named[0].reason.as_str(),
            named[0].attempts
        ),
        (gadget, "unsupported", 1)
    );
    assert_eq!(
        a.calls().len(),
        1,
        "the type filter names the gadget; the rest is skipped"
    );
    assert!(!a.calls()[0].known);
    let every = dead(&test, "fx.every").await;
    let seqs: Vec<i64> = every.iter().map(|d| d.feed_seq).collect();
    assert_eq!(seqs, [gadget, thing]);
    assert!(
        every
            .iter()
            .all(|d| d.reason == "unsupported" && !d.resolved)
    );
    assert_eq!(b.handled(), [widget]);
    // A filter that does not name the unknown types skips them: nothing parked, nothing seen.
    assert!(dead(&test, "fx.other").await.is_empty());
    assert_eq!(c.handled(), [widget]);
    assert_eq!(c.calls().len(), 1);
    assert_eq!(
        events.metrics().snapshot().dead_letters_total["fx.every"],
        2
    );

    // The upgraded binary: `run` replays at its start, in feed_seq order, once.
    let b2 = Rec::new();
    let a2 = Rec::new();
    let events = full(vec![
        ConsumerSpec::new(
            "fx.named",
            EventFilter::Types(vec![GADGET_UPDATED]),
            a2.clone(),
        ),
        ConsumerSpec::new("fx.every", EventFilter::All, b2.clone()),
    ]);
    let (stop, signal) = shutdown_signal();
    let runner = events
        .consumer_runner("fx.every", test.db().clone(), ctx())
        .unwrap();
    let task = tokio::spawn(runner.run(signal));
    wait_until("the replay", || async {
        dead(&test, "fx.every").await.iter().all(|d| d.resolved)
    })
    .await;
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(b2.handled(), [gadget, thing]);
    assert!(b2.calls().iter().all(|s| s.known));
    assert_eq!(b2.calls()[0].version, 2);
    // Through `replay_parked` for the other one.
    let out = replay_parked(&events, test.db(), &ctx(), "fx.named")
        .await
        .unwrap();
    assert_eq!((out.replayed, out.resolved, out.still_parked), (1, 1, 0));
    assert_eq!(a2.handled(), [gadget]);
    assert!(dead(&test, "fx.named").await[0].resolved);
    // A second run does not replay again.
    let (stop, signal) = shutdown_signal();
    let runner = events
        .consumer_runner("fx.every", test.db().clone(), ctx())
        .unwrap();
    let task = tokio::spawn(runner.run(signal));
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(b2.handled(), [gadget, thing]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_still_unsupported_event_stays_parked_after_a_replay() {
    let test = TestDb::new().await.unwrap();
    let (gadget, thing, _widget) = rolling_world(&test).await;
    let rec = Rec::new();
    let events = old(vec![spec(&rec, EventFilter::All)]);
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    assert_eq!(dead(&test, NAME).await.len(), 2);
    let out = replay_parked(&events, test.db(), &ctx(), NAME)
        .await
        .unwrap();
    assert_eq!((out.replayed, out.resolved, out.still_parked), (2, 0, 2));
    let letters = dead(&test, NAME).await;
    assert_eq!(
        letters.iter().map(|d| d.feed_seq).collect::<Vec<_>>(),
        [gadget, thing]
    );
    assert!(
        letters
            .iter()
            .all(|d| !d.resolved && d.reason == "unsupported")
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn under_block_an_unsupported_event_blocks_and_the_upgraded_runner_recovers_in_order() {
    let test = TestDb::new().await.unwrap();
    let (gadget, _thing, _widget) = rolling_world(&test).await;
    // Order-dependent consumer on exactly the gadget and the widget.
    let filter = || EventFilter::Types(vec![GADGET_UPDATED, WIDGET_CREATED]);
    let before = Rec::new();
    let events = old(vec![spec(&before, filter()).on_failure(OnFailure::Block)]);
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.status, RunStatus::Blocked);
    let c = cursor(&test, NAME).await;
    assert_eq!(
        (c.state.as_str(), c.reason.as_deref()),
        ("blocked", Some("unsupported"))
    );
    assert_eq!(c.seq, 0, "the cursor stays before the unsupported event");
    assert_eq!(
        before.calls().len(),
        1,
        "the widget behind it was not handled"
    );
    assert!(dead(&test, NAME).await.is_empty());
    // Still blocked on the old binary, without a handler call.
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.status, RunStatus::Blocked);
    assert_eq!(before.calls().len(), 1);

    // The upgraded binary handles the gadget and then the widget, with no admin call.
    let after = Rec::new();
    let events = full(vec![spec(&after, filter()).on_failure(OnFailure::Block)]);
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.status, RunStatus::CaughtUp);
    let handled = after.handled();
    assert_eq!(handled.len(), 2);
    assert_eq!(handled[0], gadget);
    assert!(handled[0] < handled[1]);
    let c = cursor(&test, NAME).await;
    assert_eq!(
        (c.state.as_str(), c.reason, c.error),
        ("active", None, None)
    );
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- shutdown and idempotence

#[tokio::test]
async fn run_stops_promptly_during_a_backoff_and_the_event_is_redelivered() {
    let test = TestDb::new().await.unwrap();
    let rec = Rec::with(|_, _| Err(HandlerError::retryable("later")));
    let slow = ConsumerSpec::new(NAME, EventFilter::All, rec.clone()).backoff(Backoff {
        initial: Duration::from_secs(30),
        max: Duration::from_secs(30),
    });
    let events = full(vec![slow]);
    let head = widgets(&test, &events, 1).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    let (stop, signal) = shutdown_signal();
    let task = tokio::spawn(runner.run(signal));
    wait_until("the first attempt", || async { !rec.calls().is_empty() }).await;
    let started = Instant::now();
    stop.send(()).unwrap();
    timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(
        cursor(&test, NAME).await.seq,
        0,
        "the event was not advanced past"
    );
    assert!(dead(&test, NAME).await.is_empty());

    // The next run redelivers it.
    let again = Rec::new();
    let events = full(vec![spec(&again, EventFilter::All)]);
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    assert_eq!(again.handled(), [head]);
    test.close().await.unwrap();
}

struct Tally;

impl EventHandler for Tally {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let fail = |e: &dyn std::fmt::Display| HandlerError::retryable(e.to_string());
            let mut tx = Tx::begin(cx.db(), WIDGETS, cx.ctx())
                .await
                .map_err(|e| fail(&e))?;
            if dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(|e| fail(&e))?
            {
                sqlx::query(
                    "INSERT INTO fx_widgets.tally (event_type, n) VALUES ($1, 1) \
                     ON CONFLICT (event_type) DO UPDATE SET n = fx_widgets.tally.n + 1",
                )
                .bind(&event.event_type)
                .execute(&mut *tx)
                .await
                .map_err(|e| fail(&e))?;
            }
            tx.commit().await.map_err(|e| fail(&e))?;
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_consumer_that_deduplicates_changes_its_tally_once_over_a_rerun() {
    let test = TestDb::new().await.unwrap();
    let events = full(vec![ConsumerSpec::new(
        NAME,
        EventFilter::All,
        Arc::new(Tally),
    )]);
    widgets(&test, &events, 2).await;
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    reset_cursor(test.db(), &ctx(), NAME, 0).await.unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.handled, 2, "delivered twice");
    let n: i64 = sqlx::query_scalar("SELECT n FROM fx_widgets.tally WHERE event_type = $1")
        .bind(WIDGET_CREATED)
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(n, 2, "two events, each counted once");
    test.close().await.unwrap();
}

/// Records its calls; the first one waits for `gate`.
struct Gated {
    calls: Mutex<Vec<i64>>,
    reached: tokio::sync::Notify,
    gate: tokio::sync::Notify,
}

impl EventHandler for Gated {
    fn handle<'a>(
        &'a self,
        _cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let first = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(event.feed_seq);
                calls.len() == 1
            };
            if first {
                self.reached.notify_one();
                self.gate.notified().await;
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_shutdown_during_the_startup_replay_finishes_the_current_event_and_starts_no_other() {
    let test = TestDb::new().await.unwrap();
    let (gadget, thing, _widget) = rolling_world(&test).await;
    let events = old(vec![ConsumerSpec::new(
        "fx.every",
        EventFilter::All,
        Rec::new(),
    )]);
    let runner = events
        .consumer_runner("fx.every", test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    assert_eq!(dead(&test, "fx.every").await.len(), 2);

    let handler = Arc::new(Gated {
        calls: Mutex::new(Vec::new()),
        reached: tokio::sync::Notify::new(),
        gate: tokio::sync::Notify::new(),
    });
    let events = full(vec![ConsumerSpec::new(
        "fx.every",
        EventFilter::All,
        handler.clone(),
    )]);
    let (stop, signal) = shutdown_signal();
    let runner = events
        .consumer_runner("fx.every", test.db().clone(), ctx())
        .unwrap();
    let task = tokio::spawn(runner.run(signal));
    // The replay is inside the first parked event; the shutdown arrives now.
    handler.reached.notified().await;
    stop.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !task.is_finished(),
        "the runner returned before its event was done"
    );
    handler.gate.notify_one();
    timeout(Duration::from_secs(30), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(*handler.calls.lock().unwrap(), [gadget]);
    let parked: Vec<(i64, bool)> = dead(&test, "fx.every")
        .await
        .iter()
        .map(|d| (d.feed_seq, d.resolved))
        .collect();
    assert_eq!(parked, [(gadget, true), (thing, false)]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_dead_letter_whose_replay_errors_does_not_stop_the_startup_replay_of_the_others() {
    let test = TestDb::new().await.unwrap();
    let (gadget, thing, _widget) = rolling_world(&test).await;
    let events = old(vec![ConsumerSpec::new(
        "fx.every",
        EventFilter::All,
        Rec::new(),
    )]);
    let runner = events
        .consumer_runner("fx.every", test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    assert_eq!(dead(&test, "fx.every").await.len(), 2);
    // Resolving the first letter fails in the database, again and again.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE events.dead_letter ADD CONSTRAINT fail_first \
         CHECK (resolved_at IS NULL OR feed_seq <> {gadget})"
    )))
    .execute(test.admin())
    .await
    .unwrap();

    let events = full(vec![ConsumerSpec::new(
        "fx.every",
        EventFilter::All,
        Rec::new(),
    )]);
    let (stop, signal) = shutdown_signal();
    let runner = events
        .consumer_runner("fx.every", test.db().clone(), ctx())
        .unwrap();
    let task = tokio::spawn(runner.run(signal));
    wait_until("the second letter to resolve", || async {
        dead(&test, "fx.every")
            .await
            .iter()
            .any(|d| d.feed_seq == thing && d.resolved)
    })
    .await;
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    test.close().await.unwrap();
}
