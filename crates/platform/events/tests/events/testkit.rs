//! The event test helpers of `wrapt_testkit::events` (plan T13). An integration test, so one
//! copy of `wrapt-events` is linked. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use futures_core::future::BoxFuture;
use sqlx::Row;
use support::{
    GADGET_UPDATED, GADGETS, GadgetUpdatedV1, WIDGET_CREATED, WIDGETS, WidgetCreated, ctx, subject,
    widget_draft,
};
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Emitter, Event, EventFilter, EventHandler, EventSpec, Events, HandlerCtx,
    HandlerError, ModuleEvents,
};
use wrapt_testkit::TestDb;
use wrapt_testkit::events::{DrainReport, check_emitted, drain, emitted_in, replay};

/// Counts what it handles; optionally emits a follow-up through the events handle it is given
/// after the registry is built.
struct Counter {
    handled: AtomicU32,
    emit: Option<Emit>,
    events: OnceLock<Events>,
}

#[derive(Clone, Copy)]
enum Emit {
    Gadget,
    Widget,
}

impl Counter {
    fn new(emit: Option<Emit>) -> Arc<Self> {
        Arc::new(Self {
            handled: AtomicU32::new(0),
            emit,
            events: OnceLock::new(),
        })
    }

    fn count(&self) -> u32 {
        self.handled.load(Ordering::SeqCst)
    }
}

impl EventHandler for Counter {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        _event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            self.handled.fetch_add(1, Ordering::SeqCst);
            let Some(emit) = self.emit else {
                return Ok(());
            };
            let events = self.events.get().expect("events set");
            let retry = |e: &dyn std::fmt::Debug| HandlerError::retryable(format!("{e:?}"));
            match emit {
                Emit::Gadget => {
                    let draft = wrapt_events::EventDraft::new(
                        GADGET_UPDATED,
                        subject(),
                        &GadgetUpdatedV1 { title: "t".into() },
                        wrapt_events::AclSnapshot::org(),
                    )
                    .unwrap();
                    let mut tx = Tx::begin(cx.db(), GADGETS, cx.ctx())
                        .await
                        .map_err(|e| retry(&e))?;
                    events.emit(&mut tx, draft).await.map_err(|e| retry(&e))?;
                    tx.commit().await.map_err(|e| retry(&e))?;
                }
                Emit::Widget => {
                    let mut tx = Tx::begin(cx.db(), WIDGETS, cx.ctx())
                        .await
                        .map_err(|e| retry(&e))?;
                    events
                        .emit(&mut tx, widget_draft())
                        .await
                        .map_err(|e| retry(&e))?;
                    tx.commit().await.map_err(|e| retry(&e))?;
                }
            }
            Ok(())
        })
    }
}

fn consumer(name: &'static str, filter: EventFilter, h: &Arc<Counter>) -> ConsumerSpec {
    ConsumerSpec::new(name, filter, h.clone())
}

fn build(consumers: Vec<ConsumerSpec>, handlers: &[&Arc<Counter>]) -> Events {
    let mut b = Events::builder()
        .without_platform_consumers()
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
    let events = b.build().unwrap();
    for h in handlers {
        h.events.set(events.clone()).ok();
    }
    events
}

async fn emit_widgets(test: &TestDb, events: &Events, n: usize) {
    for _ in 0..n {
        let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
        events.emit(&mut tx, widget_draft()).await.unwrap();
        tx.commit().await.unwrap();
    }
}

async fn unpublished(test: &TestDb) -> i64 {
    sqlx::query("SELECT count(*) FROM events.outbox WHERE feed_seq IS NULL")
        .fetch_one(test.admin())
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn drain_publishes_and_runs_every_consumer_to_the_head() {
    let test = TestDb::new().await.unwrap();
    let (a, b) = (Counter::new(None), Counter::new(None));
    let events = build(
        vec![
            consumer("fx.a", EventFilter::All, &a),
            consumer("fx.b", EventFilter::Types(vec![WIDGET_CREATED]), &b),
        ],
        &[&a, &b],
    );
    emit_widgets(&test, &events, 3).await;

    let report = drain(&events, test.db()).await.unwrap();
    assert_eq!(report.published, 3);
    assert_eq!(report.handled["fx.a"], 3);
    assert_eq!(report.handled["fx.b"], 3);
    assert_eq!(report.parked["fx.a"], 0);
    assert!(report.blocked.is_empty());
    assert_eq!(report.rounds, 2, "one working round and the quiet one");
    assert_eq!((a.count(), b.count()), (3, 3));
    assert_eq!(unpublished(&test).await, 0);

    // Nothing left: the next drain does nothing.
    let again = drain(&events, test.db()).await.unwrap();
    assert_eq!(again.published, 0);
    assert_eq!(again.rounds, 1);
    assert_eq!(again.handled["fx.a"], 0);
    assert_eq!(a.count(), 3);
}

#[tokio::test]
async fn a_consumer_that_emits_is_drained_in_a_second_round() {
    let test = TestDb::new().await.unwrap();
    let chain = Counter::new(Some(Emit::Gadget));
    let follow = Counter::new(None);
    let events = build(
        vec![
            consumer("fx.chain", EventFilter::Types(vec![WIDGET_CREATED]), &chain),
            consumer(
                "fx.follow",
                EventFilter::Types(vec![GADGET_UPDATED]),
                &follow,
            ),
        ],
        &[&chain, &follow],
    );
    emit_widgets(&test, &events, 1).await;

    let report = drain(&events, test.db()).await.unwrap();
    assert_eq!(report.published, 2, "the widget event and the gadget event");
    assert_eq!(report.rounds, 3, "two working rounds and the quiet one");
    assert_eq!(report.handled["fx.chain"], 1);
    assert_eq!(report.handled["fx.follow"], 1);
    assert_eq!(unpublished(&test).await, 0);
}

#[tokio::test]
async fn a_consumer_that_always_emits_stops_after_ten_rounds() {
    let test = TestDb::new().await.unwrap();
    let echo = Counter::new(Some(Emit::Widget));
    let events = build(vec![consumer("fx.echo", EventFilter::All, &echo)], &[&echo]);
    emit_widgets(&test, &events, 1).await;

    let error = drain(&events, test.db()).await.unwrap_err();
    assert!(
        matches!(
            error,
            wrapt_testkit::TestKitError::NotSettled { rounds: 10 }
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("10 rounds"), "{error}");
    assert_eq!(echo.count(), 10, "one event per round");
}

#[tokio::test]
async fn replay_resets_one_consumer_and_handles_its_events_again() {
    let test = TestDb::new().await.unwrap();
    let (a, b) = (Counter::new(None), Counter::new(None));
    let events = build(
        vec![
            consumer("fx.a", EventFilter::All, &a),
            consumer("fx.b", EventFilter::All, &b),
        ],
        &[&a, &b],
    );
    emit_widgets(&test, &events, 2).await;
    drain(&events, test.db()).await.unwrap();
    assert_eq!((a.count(), b.count()), (2, 2));

    let report = replay(&events, test.db(), "fx.a").await.unwrap();
    assert_eq!(report.handled["fx.a"], 2);
    assert_eq!((a.count(), b.count()), (4, 2), "only fx.a ran again");

    let missing = replay(&events, test.db(), "fx.nope").await.unwrap_err();
    assert!(matches!(
        missing,
        wrapt_testkit::TestKitError::Events(wrapt_events::EventsError::UnknownConsumer(_))
    ));
}

#[tokio::test]
async fn assert_emitted_passes_in_the_writing_tx_and_the_tx_keeps_its_role() {
    let test = TestDb::new().await.unwrap();
    let events = build(vec![], &[]);
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    events.emit(&mut tx, widget_draft()).await.unwrap();

    wrapt_testkit::assert_emitted!(tx, "widgets.widget.created");
    wrapt_testkit::assert_emitted!(tx, "widgets.widget.created", subject = "WG-1");
    assert_eq!(
        emitted_in(&mut tx).await.unwrap(),
        [("widgets.widget.created".to_owned(), "WG-1".to_owned())]
    );

    // A wrong subject or type is an error with the list, and still leaves the role in place.
    let message = check_emitted(&mut tx, WIDGET_CREATED, Some("WG-9"))
        .await
        .unwrap_err();
    assert!(
        message.contains("widgets.widget.created (WG-1)"),
        "{message}"
    );
    assert!(message.contains("`WG-9`"), "{message}");
    assert!(
        check_emitted(&mut tx, "gadgets.gadget.updated", None)
            .await
            .is_err()
    );

    let role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(role, "harness_fx_widgets");
    sqlx::query("INSERT INTO fx_widgets.widget (id, title) VALUES (gen_random_uuid(), 'w')")
        .execute(&mut *tx)
        .await
        .unwrap();
    let denied = sqlx::query("SELECT 1 FROM events.outbox")
        .fetch_all(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(denied.as_database_error().unwrap().code().unwrap(), "42501");
}

#[tokio::test]
async fn assert_emitted_sees_only_this_transactions_rows() {
    let test = TestDb::new().await.unwrap();
    let events = build(vec![], &[]);
    emit_widgets(&test, &events, 2).await;
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    assert!(emitted_in(&mut tx).await.unwrap().is_empty());
    let message = check_emitted(&mut tx, WIDGET_CREATED, None)
        .await
        .unwrap_err();
    assert!(message.contains("nothing"), "{message}");
}

#[tokio::test]
#[should_panic(expected = "emitted: widgets.widget.created (WG-1)")]
async fn assert_emitted_panics_with_the_list_for_a_wrong_subject() {
    let test = TestDb::new().await.unwrap();
    let events = build(vec![], &[]);
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    events.emit(&mut tx, widget_draft()).await.unwrap();
    wrapt_testkit::assert_emitted!(tx, "widgets.widget.created", subject = "WG-2");
}

#[allow(dead_code)]
fn _report_is_public(_: DrainReport) {}
