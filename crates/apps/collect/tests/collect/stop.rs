//! The collector stops as a whole (ADR-0133 section 2): once it says `quiesced`, a purge empties
//! the tables and the archive, so nothing may be written after that. Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use crate::support::fixtures::{consent, page};
use crate::support::sinks::{FakeSink, FakeStore};
use crate::support::whole::{Wanted, Whole};
use wrapt_collect::counters::REPORT_INTERVAL;
use wrapt_collect::sinks::Table;

const JAPAN: [(&str, &str); 2] = [
    ("x-wrapt-site-host", "www.shop.example"),
    ("x-wrapt-visitor-address", "203.0.113.9"),
];

async fn visit(whole: &Whole, n: u32) -> u16 {
    let answer = whole
        .visit(&JAPAN, &[page(n, consent("not_required"))])
        .await;
    answer.status.as_u16()
}

fn written(sink: &FakeSink, store: &FakeStore) -> (usize, usize) {
    (sink.attempts(), store.attempts())
}

#[tokio::test(start_paused = true)]
async fn after_quiesced_nothing_is_written_not_even_a_counter_or_a_marker() {
    let whole = Whole::start(Wanted::default()).await;
    assert_eq!(visit(&whole, 1).await, 202);
    // The last counters take their time; the collector waits for them before it says so.
    whole.counters.slow(Duration::from_secs(4));
    whole.source.accepting(false);
    whole.client.refresh().await;
    assert_eq!(whole.counters.sum("accepted"), 1);
    whole.client.refresh().await;
    assert_eq!(whole.source.last_state(), "quiesced");

    let before = (written(&whole.sink, &whole.store), whole.counters.len());
    // A browser is never told: it gets its 202, and the visit is dropped.
    assert_eq!(visit(&whole, 2).await, 202);
    tokio::time::sleep(REPORT_INTERVAL * 3).await;
    whole.collector.shutdown().await;
    tokio::time::sleep(REPORT_INTERVAL).await;
    let after = (written(&whole.sink, &whole.store), whole.counters.len());
    assert_eq!(after, before);
}

#[tokio::test(start_paused = true)]
async fn counters_that_are_still_being_written_keep_it_from_saying_quiesced() {
    let whole = Whole::start(Wanted::default()).await;
    visit(&whole, 1).await;
    whole.counters.slow(Duration::from_secs(25));
    whole.source.accepting(false);
    // The grace period is ten seconds, so the third attempt sees the write come back.
    for _ in 0..2 {
        whole.client.refresh().await;
        assert_eq!(whole.source.last_state(), "accepting");
        assert_eq!(whole.counters.len(), 0);
    }
    whole.client.refresh().await;
    whole.client.refresh().await;
    assert_eq!(whole.source.last_state(), "quiesced");
    assert_eq!(whole.counters.sum("accepted"), 1);
}

#[tokio::test(start_paused = true)]
async fn it_starts_again_without_what_was_counted_while_it_stood_still() {
    let whole = Whole::start(Wanted::default()).await;
    visit(&whole, 1).await;
    whole.source.accepting(false);
    whole.client.refresh().await;
    whole.client.refresh().await;
    assert_eq!(whole.source.last_state(), "quiesced");
    visit(&whole, 2).await;

    whole.source.accepting(true);
    whole.client.refresh().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(visit(&whole, 3).await, 202);
    tokio::time::sleep(REPORT_INTERVAL).await;
    assert_eq!(whole.counters.sum("received"), 2, "the first and the third");
    assert_eq!(whole.sink.inserted_into(Table::Events).len(), 2);
    whole.client.refresh().await;
    assert_eq!(whole.source.last_state(), "accepting");
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_writes_the_open_batch_the_counters_and_the_marker_and_is_final() {
    let whole = Whole::start(Wanted::default()).await;
    let messages = [page(1, consent("not_required"))];
    let sent = whole.visit(&JAPAN, &messages);
    // Before the batch seals by itself.
    let shutdown = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        whole.collector.shutdown().await;
        assert_eq!(whole.sink.inserted_into(Table::Events).len(), 1);
        assert_eq!(whole.counters.sum("accepted"), 1);
        let closed = whole.store.puts();
        assert!(
            closed.iter().any(|p| p.key.contains("closed")),
            "{closed:?}"
        );
    };
    tokio::join!(sent, shutdown);

    // A snapshot that was on its way does not wake it up again.
    whole.source.accepting(false);
    whole.client.refresh().await;
    whole.source.accepting(true);
    whole.client.refresh().await;
    let before = written(&whole.sink, &whole.store);
    visit(&whole, 2).await;
    tokio::time::sleep(REPORT_INTERVAL * 2).await;
    assert_eq!(written(&whole.sink, &whole.store), before);
    assert_eq!(whole.counters.sum("accepted"), 1);
}
