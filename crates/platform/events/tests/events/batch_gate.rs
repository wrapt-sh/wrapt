//! The batch gate of the consumer runner (OV4f, plan D2 step 5): a batch runs only when the gate
//! admits it and keeps the gate's hold until it has committed; a refusal leaves the cursor where
//! it is and handles nothing (the consumer is paused, not released). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_core::future::BoxFuture;
use support::{WIDGET_CREATED, WIDGETS, WidgetCreated, ctx, widget_draft};
use tokio::sync::Notify;
use wrapt_db::Tx;
use wrapt_events::{
    BatchGate, BatchHold, ConsumerSpec, Emitter, Event, EventFilter, EventHandler, EventSpec,
    Events, HandlerCtx, HandlerError, ModuleEvents, RunStatus,
};
use wrapt_testkit::TestDb;

const NAME: &str = "fx.batch";

/// Records the events it handles and, when `block` is set, waits for `release` inside the handler.
struct Rec {
    handled: Mutex<Vec<i64>>,
    entered: Notify,
    release: Notify,
    block: AtomicBool,
}

impl EventHandler for Rec {
    fn handle<'a>(
        &'a self,
        _cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            self.handled.lock().unwrap().push(event.feed_seq);
            if self.block.load(Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(())
        })
    }
}

struct Held(Arc<AtomicUsize>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn registry(rec: &Arc<Rec>, gate: BatchGate) -> Events {
    Events::builder()
        .without_platform_consumers()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
            describer: None,
        })
        .consumer(ConsumerSpec::new(NAME, EventFilter::All, rec.clone()))
        .batch_gate(gate)
        .build()
        .unwrap()
}

async fn emit_and_publish(test: &TestDb, events: &Events) {
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    events.emit(&mut tx, widget_draft()).await.unwrap();
    tx.commit().await.unwrap();
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
}

#[tokio::test]
async fn a_refused_batch_handles_nothing_and_an_admitted_one_holds_the_gate_until_it_commits() {
    let test = TestDb::new().await.unwrap();
    let rec = Arc::new(Rec {
        handled: Mutex::new(Vec::new()),
        entered: Notify::new(),
        release: Notify::new(),
        block: AtomicBool::new(true),
    });
    let open = Arc::new(AtomicBool::new(false));
    let held = Arc::new(AtomicUsize::new(0));
    let gate: BatchGate = {
        let (open, held) = (open.clone(), held.clone());
        Arc::new(move |name| {
            assert_eq!(name, NAME);
            if !open.load(Ordering::SeqCst) {
                return None;
            }
            held.fetch_add(1, Ordering::SeqCst);
            Some(Box::new(Held(held.clone())) as BatchHold)
        })
    };
    let events = registry(&rec, gate);
    emit_and_publish(&test, &events).await;
    let runner = || {
        events
            .consumer_runner(NAME, test.db().clone(), ctx())
            .unwrap()
    };

    // Refused: nothing is handled, nothing is held, the event waits.
    let out = runner().run_once().await.unwrap();
    assert_eq!((out.handled, out.status), (0, RunStatus::CaughtUp));
    assert!(rec.handled.lock().unwrap().is_empty());
    assert_eq!(held.load(Ordering::SeqCst), 0);

    // Admitted: the batch is in progress inside the handler, and the hold is kept.
    open.store(true, Ordering::SeqCst);
    let batch = tokio::spawn({
        let runner = runner();
        async move { runner.run_once().await }
    });
    tokio::time::timeout(Duration::from_secs(10), rec.entered.notified())
        .await
        .expect("the handler started");
    assert_eq!(held.load(Ordering::SeqCst), 1, "the batch holds the gate");
    rec.release.notify_one();
    let out = batch.await.unwrap().unwrap();
    assert_eq!(out.handled, 1);
    assert_eq!(
        held.load(Ordering::SeqCst),
        0,
        "the hold ends with the batch"
    );
    assert_eq!(rec.handled.lock().unwrap().len(), 1);
}
