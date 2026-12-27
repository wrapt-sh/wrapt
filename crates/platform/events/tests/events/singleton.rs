//! The publisher and the consumers as singletons (plan D14, T14): one leader at a time, fencing
//! of a leader that lost its lease, and exactly-once effects across leaders. Needs
//! `WRAPT_TEST_DATABASE_URL`.
//!
//! Real-time waits are polls with generous caps; lease times come from a manual clock wherever a
//! takeover is forced.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_core::future::BoxFuture;
use support::{WIDGET_CREATED, WIDGETS, WidgetCreated, big_db, ctx, fixture_events, widget_draft};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_db::{Db, Tx};
use wrapt_events::{
    ConsumerSpec, Emitter, Event, EventFilter, EventHandler, EventId, EventSpec, Events,
    EventsError, HandlerCtx, HandlerError, ModuleEvents, OnFailure, PublisherConfig, dedupe,
};
use wrapt_jobs::{SingletonConfig, Singletons};
use wrapt_testkit::{TestDb, manual_clock};

const NAME: &str = "fx.fenced";
const TTL: Duration = Duration::from_millis(400);
const POLL: Duration = Duration::from_millis(40);
/// A heartbeat that never fires within a test: the manual clock moves leases by hand.
const NO_BEAT: Duration = Duration::from_secs(600);
/// A lease that cannot run out within a test on the real clock.
const LONG_TTL: Duration = Duration::from_secs(120);

fn runtime_db(test: &TestDb) -> Db {
    big_db(test, 12).with_statement_timeout(Duration::from_secs(60))
}

fn singletons(
    db: &Db,
    clock: &Arc<dyn Clock>,
    holder: &str,
    ttl: Duration,
    heartbeat: Duration,
) -> Singletons {
    Singletons::new(
        db.clone(),
        Ctx::system("events-singleton-test", Arc::clone(clock)),
        Arc::clone(clock),
        SingletonConfig {
            holder: holder.to_owned(),
            ttl,
            heartbeat,
            poll: POLL,
        },
    )
}

async fn until<F, Fut>(mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let end = Instant::now() + Duration::from_secs(30);
    while !cond().await {
        assert!(Instant::now() < end, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A running task and the way to stop it.
struct Running {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), EventsError>>,
}

impl Running {
    async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }

    fn signal(&mut self) {
        self.stop.take().unwrap().send(()).unwrap();
    }

    async fn finished(self) {
        self.task.await.unwrap().unwrap();
    }
}

fn shutdown() -> (oneshot::Sender<()>, impl Future<Output = ()> + Send) {
    let (tx, rx) = oneshot::channel::<()>();
    (tx, async move {
        let _ = rx.await;
    })
}

// ---------------------------------------------------------------- the publisher

fn publisher_config() -> PublisherConfig {
    PublisherConfig {
        batch_size: 7,
        idle_poll: Duration::from_millis(15),
    }
}

fn spawn_publisher(events: &Events, db: &Db, singletons: Singletons) -> Running {
    let publisher = events.publisher_with_config(db.clone(), ctx(), publisher_config());
    let (stop, down) = shutdown();
    let task = tokio::spawn(async move { publisher.run_as_singleton(&singletons, down).await });
    Running {
        stop: Some(stop),
        task,
    }
}

async fn emit_widgets(test: &TestDb, events: &Events, n: usize) {
    for _ in 0..n {
        let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }
}

async fn count(test: &TestDb, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(test.admin())
        .await
        .unwrap()
}

async fn holder(s: &Singletons, name: &str) -> Option<(String, i64)> {
    s.list()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == name)
        .map(|r| (r.holder, r.epoch))
}

#[tokio::test]
async fn only_the_leader_publishes_and_the_standby_takes_over_without_gaps_or_repeats() {
    let test = TestDb::new().await.unwrap();
    let events = fixture_events();
    let db = runtime_db(&test);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let a = singletons(&db, &clock, "a", LONG_TTL, Duration::from_millis(100));
    let b = singletons(&db, &clock, "b", LONG_TTL, Duration::from_millis(100));

    let run_a = spawn_publisher(&events, &db, a.clone());
    until(|| async { holder(&a, "events.publisher").await.is_some() }).await;
    let run_b = spawn_publisher(&events, &db, b.clone());

    emit_widgets(&test, &events, 20).await;
    until(|| async {
        count(
            &test,
            "SELECT count(*) FROM events.outbox WHERE feed_seq IS NULL",
        )
        .await
            == 0
    })
    .await;
    // `a` led all along: `b` only waited.
    assert_eq!(
        holder(&a, "events.publisher").await,
        Some(("a".to_owned(), 1))
    );

    // The leader leaves; rows written meanwhile are published by the standby.
    run_a.stop().await;
    emit_widgets(&test, &events, 20).await;
    until(|| async {
        count(
            &test,
            "SELECT count(*) FROM events.outbox WHERE feed_seq IS NULL",
        )
        .await
            == 0
    })
    .await;
    assert_eq!(
        holder(&b, "events.publisher").await,
        Some(("b".to_owned(), 2))
    );

    // Every event has exactly one, distinct `feed_seq`, and none was skipped.
    assert_eq!(count(&test, "SELECT count(*) FROM events.outbox").await, 40);
    assert_eq!(
        count(&test, "SELECT count(DISTINCT feed_seq) FROM events.outbox").await,
        40
    );
    assert_eq!(
        count(
            &test,
            "SELECT max(feed_seq) - min(feed_seq) + 1 FROM events.outbox"
        )
        .await,
        40
    );
    run_b.stop().await;
    test.close().await.unwrap();
}

// ---------------------------------------------------------------- the consumer

/// How the handler of `block_at` behaves after it wrote its effect and before it commits.
#[derive(Clone)]
enum Hold {
    /// Never returns: the future can only be dropped.
    Forever,
    /// Returns when the gate is opened.
    Gate(Arc<Notify>),
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Writes one `fx_widgets.effect` row per event, deduplicated, in the transaction it holds.
struct Writer {
    label: &'static str,
    /// The event (by `feed_seq`) after whose write the handler holds its transaction open, once.
    hold: Option<(i64, Hold)>,
    held_once: AtomicBool,
    reached: Arc<Notify>,
    dropped: Arc<AtomicBool>,
    calls: Mutex<Vec<i64>>,
}

impl Writer {
    fn new(label: &'static str, hold: Option<(i64, Hold)>) -> Arc<Self> {
        Arc::new(Self {
            label,
            hold,
            held_once: AtomicBool::new(false),
            reached: Arc::new(Notify::new()),
            dropped: Arc::new(AtomicBool::new(false)),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn called(&self, feed_seq: i64) -> bool {
        self.calls.lock().unwrap().contains(&feed_seq)
    }
}

fn retry(e: impl std::fmt::Display) -> HandlerError {
    HandlerError::retryable(e.to_string())
}

impl EventHandler for Writer {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(event.feed_seq);
            let mut tx = Tx::begin(cx.db(), WIDGETS, cx.ctx()).await.map_err(retry)?;
            if dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retry)?
            {
                sqlx::query(
                    "INSERT INTO fx_widgets.effect (consumer, feed_seq, writer) VALUES ($1, $2, $3)",
                )
                .bind(cx.consumer())
                .bind(event.feed_seq)
                .bind(self.label)
                .execute(&mut *tx)
                .await
                .map_err(retry)?;
            }
            if let Some((at, hold)) = &self.hold
                && *at == event.feed_seq
                && !self.held_once.swap(true, Ordering::SeqCst)
            {
                let _flag = DropFlag(Arc::clone(&self.dropped));
                self.reached.notify_one();
                match hold {
                    Hold::Forever => std::future::pending::<()>().await,
                    Hold::Gate(gate) => gate.notified().await,
                }
            }
            tx.commit().await.map_err(retry)?;
            Ok(())
        })
    }
}

fn events_with(writer: &Arc<Writer>) -> Events {
    events_with_policy(writer, OnFailure::Block)
}

fn events_with_policy(writer: &Arc<Writer>, on_failure: OnFailure) -> Events {
    Events::builder()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
            describer: None,
        })
        .consumer(ConsumerSpec::new(NAME, EventFilter::All, writer.clone()).on_failure(on_failure))
        .build()
        .unwrap()
}

/// Emits and publishes `n` events (feed 1..=n) before any runner starts, so a runner handles
/// them in its first batch without waiting for a wake-up.
async fn feed(test: &TestDb, n: usize) {
    let events = fixture_events();
    emit_widgets(test, &events, n).await;
    let publisher = events.publisher(test.db().clone(), ctx());
    let mut published = 0;
    while published < n {
        published += publisher.publish_batch().await.unwrap().published;
    }
}

fn spawn_consumer(writer: &Arc<Writer>, db: &Db, singletons: Singletons) -> Running {
    spawn_consumer_with(&events_with(writer), db, singletons)
}

fn spawn_consumer_with(events: &Events, db: &Db, singletons: Singletons) -> Running {
    let runner = events.consumer_runner(NAME, db.clone(), ctx()).unwrap();
    let (stop, down) = shutdown();
    let task = tokio::spawn(async move { runner.run_as_singleton(&singletons, down).await });
    Running {
        stop: Some(stop),
        task,
    }
}

/// `(feed_seq, writer)` in the order the effects were written.
async fn effects(test: &TestDb) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT feed_seq, writer FROM fx_widgets.effect ORDER BY seq")
        .fetch_all(test.admin())
        .await
        .unwrap()
}

async fn effect_count(test: &TestDb) -> i64 {
    count(test, "SELECT count(*) FROM fx_widgets.effect").await
}

async fn cursor(test: &TestDb) -> i64 {
    count(
        test,
        &format!("SELECT last_feed_seq FROM events.consumer WHERE name = '{NAME}'"),
    )
    .await
}

fn expected(writers: &[&str]) -> Vec<(i64, String)> {
    writers
        .iter()
        .enumerate()
        .map(|(i, w)| (i64::try_from(i).unwrap() + 1, (*w).to_owned()))
        .collect()
}

#[tokio::test]
async fn a_leader_that_lost_its_lease_is_dropped_mid_handler_and_the_next_leader_continues() {
    let test = TestDb::new().await.unwrap();
    let db = runtime_db(&test);
    let m = manual_clock();
    let clock: Arc<dyn Clock> = m.clone();
    feed(&test, 6).await;

    // A leads and its handler holds event 3's transaction open after writing.
    let a = Writer::new("A", Some((3, Hold::Forever)));
    let b = Writer::new("B", None);
    let mut run_a = spawn_consumer(&a, &db, singletons(&db, &clock, "a", TTL, NO_BEAT));
    a.reached.notified().await;
    assert_eq!(
        effect_count(&test).await,
        2,
        "event 3's write is not committed"
    );
    let run_b = spawn_consumer(&b, &db, singletons(&db, &clock, "b", TTL, NO_BEAT));

    // Past A's fencing point (`lease_until - ttl/3`), before the lease ends: A stops itself and
    // its in-flight handler future is dropped.
    m.advance(jiff::SignedDuration::try_from(TTL * 2 / 3 + Duration::from_millis(20)).unwrap());
    until(|| async { a.dropped.load(Ordering::SeqCst) }).await;
    run_a.signal();
    run_a.finished().await;
    assert_eq!(cursor(&test).await, 2, "the cursor did not move");
    assert_eq!(effects(&test).await, expected(&["A", "A"]));

    // The lease ends; B takes it and continues from the committed cursor.
    m.advance(jiff::SignedDuration::try_from(TTL).unwrap());
    until(|| async { effect_count(&test).await == 6 }).await;
    assert_eq!(
        effects(&test).await,
        expected(&["A", "A", "B", "B", "B", "B"]),
        "every effect once, in feed order; A wrote nothing after B's first write"
    );
    assert_eq!(
        count(&test, "SELECT count(*) FROM fx_widgets.processed_event").await,
        6
    );
    // At-least-once: both leaders were handed event 3; only one effect exists.
    assert!(a.called(3) && b.called(3));
    run_b.stop().await;
    test.close().await.unwrap();
}

/// An old leader's commit is still in flight (`held`) when the new leader reaches its event.
async fn unresolved_commit(commit: bool) {
    let test = TestDb::new().await.unwrap();
    let db = runtime_db(&test);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    feed(&test, 4).await;

    // Stands in for the old leader's transaction: dedupe and the effect of event 3, not committed.
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM events.outbox WHERE feed_seq = 3")
        .fetch_one(test.admin())
        .await
        .unwrap();
    let mut held = Tx::begin(&db, WIDGETS, &ctx()).await.unwrap();
    assert!(
        dedupe(&mut held, NAME, EventId::from_uuid(id))
            .await
            .unwrap()
    );
    sqlx::query("INSERT INTO fx_widgets.effect (consumer, feed_seq, writer) VALUES ($1, 3, 'H')")
        .bind(NAME)
        .execute(&mut *held)
        .await
        .unwrap();

    let b = Writer::new("B", None);
    let run_b = spawn_consumer(
        &b,
        &db,
        singletons(&db, &clock, "b", LONG_TTL, Duration::from_millis(100)),
    );
    // B handles 1 and 2, then waits on the `processed_event` key of event 3.
    until(|| async { b.called(3) }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        cursor(&test).await,
        2,
        "B does not pass event 3 while the key is unresolved"
    );
    assert_eq!(effect_count(&test).await, 2);

    if commit {
        held.commit().await.unwrap();
    } else {
        held.rollback().await.unwrap();
    }
    until(|| async { cursor(&test).await == 4 }).await;
    let mut got = effects(&test).await;
    got.sort();
    let third = if commit { "H" } else { "B" };
    assert_eq!(
        got,
        vec![
            (1, "B".to_owned()),
            (2, "B".to_owned()),
            (3, third.to_owned()),
            (4, "B".to_owned()),
        ],
        "event 3's effects exist exactly once"
    );
    assert_eq!(
        count(&test, "SELECT count(*) FROM fx_widgets.processed_event").await,
        4
    );
    run_b.stop().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_new_leader_waits_for_an_unresolved_commit_and_skips_the_effects_it_made() {
    unresolved_commit(true).await;
}

#[tokio::test]
async fn a_new_leader_applies_the_event_when_the_unresolved_commit_rolls_back() {
    unresolved_commit(false).await;
}

#[tokio::test]
async fn a_graceful_stop_finishes_the_current_event_before_the_lease_is_released() {
    let test = TestDb::new().await.unwrap();
    let db = runtime_db(&test);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    feed(&test, 6).await;

    let gate = Arc::new(Notify::new());
    let a = Writer::new("A", Some((3, Hold::Gate(Arc::clone(&gate)))));
    let b = Writer::new("B", None);
    let sa = singletons(&db, &clock, "a", LONG_TTL, Duration::from_millis(100));
    let sb = singletons(&db, &clock, "b", LONG_TTL, Duration::from_millis(100));
    let mut run_a = spawn_consumer(&a, &db, sa.clone());
    a.reached.notified().await;
    let run_b = spawn_consumer(&b, &db, sb.clone());

    // Stop A while it is inside event 3: it must not return, and must keep the lease.
    run_a.signal();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !run_a.task.is_finished(),
        "A returned before its event was done"
    );
    let row = holder(&sa, "events.consumer.fx.fenced").await.unwrap();
    assert_eq!(row, ("a".to_owned(), 1));
    assert!(
        sa.list().await.unwrap()[0].lease_until > clock.now(),
        "the lease is still held"
    );
    assert!(
        !b.called(4),
        "the standby did not start while A was draining"
    );

    // A's event finishes; no other starts; the lease is released; B continues from event 4.
    gate.notify_one();
    run_a.finished().await;
    assert!(!a.called(4), "A started no event after the stop");
    until(|| async { effect_count(&test).await == 6 }).await;
    assert_eq!(
        effects(&test).await,
        expected(&["A", "A", "A", "B", "B", "B"])
    );
    assert_eq!(
        holder(&sb, "events.consumer.fx.fenced").await,
        Some(("b".to_owned(), 2))
    );
    run_b.stop().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_graceful_stop_ends_the_startup_replay_after_the_current_parked_event() {
    let test = TestDb::new().await.unwrap();
    let db = runtime_db(&test);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    feed(&test, 2).await;
    // Two events parked as `unsupported`, as an older binary would have left them.
    sqlx::query(
        "INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts) \
         SELECT gen_random_uuid(), $1, id, feed_seq, 'unsupported', 'unknown to the old binary', 1 \
         FROM events.outbox WHERE feed_seq IS NOT NULL",
    )
    .bind(NAME)
    .execute(test.admin())
    .await
    .unwrap();

    let gate = Arc::new(Notify::new());
    let a = Writer::new("A", Some((1, Hold::Gate(Arc::clone(&gate)))));
    let events = events_with_policy(&a, OnFailure::Park);
    let sa = singletons(&db, &clock, "a", LONG_TTL, Duration::from_millis(100));
    let mut run_a = spawn_consumer_with(&events, &db, sa.clone());
    // The replay is inside the first parked event.
    a.reached.notified().await;
    run_a.signal();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !run_a.task.is_finished(),
        "A returned before its event was done"
    );

    gate.notify_one();
    run_a.finished().await;
    assert!(!a.called(2), "the second parked event never started");
    let resolved: Vec<(i64, bool)> = sqlx::query_as(
        "SELECT feed_seq, resolved_at IS NOT NULL FROM events.dead_letter ORDER BY feed_seq",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(resolved, [(1, true), (2, false)]);
    assert_eq!(effects(&test).await, expected(&["A"]));
    test.close().await.unwrap();
}
