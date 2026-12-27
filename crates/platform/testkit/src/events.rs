//! Test helpers for domain events (ADR-0006, ADR-0010, plan D14): [`drain`] and [`replay`] run
//! the publisher and the consumers to the head of the feed, [`assert_emitted!`] checks what a
//! transaction wrote to the outbox.
//!
//! Behind the `events` feature, so crates that only need the database kit do not build
//! `wrapt-events`. `wrapt-events`' own unit tests must not use this module (they would link
//! a second copy of the crate); its integration tests and every other crate's tests may.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use sqlx::{AssertSqlSafe, Row};
use wrapt_core::Ctx;
use wrapt_core::time::SystemClock;
use wrapt_db::{Db, Tx};
use wrapt_events::consumers::reset_cursor;
use wrapt_events::{ConsumerRunner, Events, EventsError, RunStatus};

use crate::TestKitError;

/// The most rounds [`drain`] runs, the last one included.
pub const MAX_ROUNDS: u32 = 10;

/// What [`drain`] or [`replay`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainReport {
    /// Outbox rows that got a `feed_seq`.
    pub published: usize,
    /// Rounds run, including the final one in which nothing happened (1 for [`replay`]).
    pub rounds: u32,
    /// Events each consumer accepted, by consumer name (every consumer has an entry).
    pub handled: BTreeMap<String, u32>,
    /// Events each consumer parked as dead letters, by consumer name.
    pub parked: BTreeMap<String, u32>,
    /// Consumers that were blocked when they were last run.
    pub blocked: Vec<String>,
}

fn system_ctx() -> Ctx {
    Ctx::system("testkit.drain", Arc::new(SystemClock))
}

async fn publish_all(events: &Events, db: &Db, cx: &Ctx) -> Result<usize, EventsError> {
    let publisher = events.publisher(db.clone(), cx.clone());
    let mut total = 0;
    loop {
        let batch = publisher.publish_batch().await?;
        if batch.published == 0 {
            return Ok(total);
        }
        total += batch.published;
    }
}

/// Runs `runner` until it is caught up or blocked, adding to `report`; returns what it handled.
async fn run_to_head(
    name: &str,
    runner: &ConsumerRunner,
    report: &mut DrainReport,
) -> Result<u32, EventsError> {
    let mut handled = 0;
    loop {
        let out = runner.run_once().await?;
        handled += out.handled;
        *report.handled.entry(name.to_owned()).or_default() += out.handled;
        *report.parked.entry(name.to_owned()).or_default() += out.parked;
        match out.status {
            RunStatus::More => {}
            RunStatus::CaughtUp | RunStatus::Interrupted => return Ok(handled),
            RunStatus::Blocked => {
                if !report.blocked.iter().any(|b| b == name) {
                    report.blocked.push(name.to_owned());
                }
                return Ok(handled);
            }
        }
    }
}

/// The consumers a run would do nothing for: at the head of the feed, not blocked, and with no
/// expired events left to report. The application registers about 65, and an idle run is a
/// transaction of its own.
async fn settled(db: &Db, cx: &Ctx) -> Result<HashSet<String>, EventsError> {
    let mut tx = Tx::begin(db, wrapt_events::SCHEMA, cx).await?;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT c.name FROM events.consumer c \
         WHERE c.state = 'active' \
           AND c.last_feed_seq >= (SELECT COALESCE(max(feed_seq), 0) FROM events.outbox) \
           AND NOT EXISTS (SELECT 1 FROM events.consumer_gap g \
                           WHERE g.consumer = c.name AND g.reported_at IS NULL)",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(names.into_iter().collect())
}

/// Publishes every unpublished outbox row, then runs every registered consumer that has something
/// to do (in registration order) until it is caught up or blocked, and repeats while something new
/// was published or handled, because consumers may emit events. A round in which nothing was
/// published and no consumer handled anything ends the drain.
///
/// # Errors
/// [`TestKitError::Events`] for an error of the publisher or a consumer run;
/// [`TestKitError::NotSettled`] when the feed has not settled after [`MAX_ROUNDS`] rounds.
pub async fn drain(events: &Events, db: &Db) -> Result<DrainReport, TestKitError> {
    let cx = system_ctx();
    let mut report = DrainReport::default();
    for name in events.consumer_names() {
        report.handled.insert(name.to_owned(), 0);
        report.parked.insert(name.to_owned(), 0);
    }
    for round in 1..=MAX_ROUNDS {
        let published = publish_all(events, db, &cx).await?;
        report.published += published;
        let mut handled = 0;
        let settled = settled(db, &cx).await?;
        for name in events.consumer_names() {
            if settled.contains(name) {
                continue;
            }
            let runner = events
                .consumer_runner(name, db.clone(), cx.clone())
                .ok_or_else(|| {
                    TestKitError::Events(EventsError::UnknownConsumer(name.to_owned()))
                })?;
            handled += run_to_head(name, &runner, &mut report).await?;
        }
        report.rounds = round;
        if published == 0 && handled == 0 {
            return Ok(report);
        }
    }
    Err(TestKitError::NotSettled { rounds: MAX_ROUNDS })
}

/// Moves the cursor of `consumer` to 0 and runs it to the head again (after publishing what is
/// unpublished): every event is handled twice over the consumer's life, as ADR-0010 requires.
///
/// # Errors
/// [`TestKitError::Events`] (an unknown consumer is `EventsError::UnknownConsumer`).
pub async fn replay(events: &Events, db: &Db, consumer: &str) -> Result<DrainReport, TestKitError> {
    let cx = system_ctx();
    let runner = events
        .consumer_runner(consumer, db.clone(), cx.clone())
        .ok_or_else(|| TestKitError::Events(EventsError::UnknownConsumer(consumer.to_owned())))?;
    let mut report = DrainReport::default();
    report.handled.insert(consumer.to_owned(), 0);
    report.parked.insert(consumer.to_owned(), 0);
    report.published = publish_all(events, db, &cx).await?;
    reset_cursor(db, &cx, consumer, 0).await?;
    report.rounds = 1;
    run_to_head(consumer, &runner, &mut report).await?;
    Ok(report)
}

/// The `(type, subject_ref)` of every outbox row this transaction wrote, oldest first.
///
/// Module roles may only `INSERT` into `events.outbox`, so this switches the transaction to
/// `harness_events` with `SET LOCAL ROLE`, reads, and switches back to the transaction's own
/// role, also when the read fails.
///
/// # Errors
/// The database's error.
pub async fn emitted_in(tx: &mut Tx) -> Result<Vec<(String, String)>, sqlx::Error> {
    let back = format!("SET LOCAL ROLE \"{}\"", tx.schema().role());
    sqlx::raw_sql("SET LOCAL ROLE harness_events")
        .execute(&mut **tx)
        .await?;
    let rows = sqlx::query(
        "SELECT type, subject_ref FROM events.outbox WHERE xmin = pg_current_xact_id()::xid \
         ORDER BY id",
    )
    .fetch_all(&mut **tx)
    .await;
    // Switch back first; a failed read has aborted the transaction and this fails too, which
    // says nothing more than the read's own error.
    let restored = sqlx::raw_sql(AssertSqlSafe(back)).execute(&mut **tx).await;
    let rows = rows?;
    restored?;
    Ok(rows
        .iter()
        .map(|r| (r.get("type"), r.get("subject_ref")))
        .collect())
}

/// Checks that `tx` wrote an outbox row of `event_type` (and, when given, with `subject_ref`).
/// The `Tx` runs as its own role afterwards.
///
/// # Errors
/// A message listing the types and subjects `tx` did emit; or the database's error as text.
pub async fn check_emitted(
    tx: &mut Tx,
    event_type: &str,
    subject: Option<&str>,
) -> Result<(), String> {
    let emitted = emitted_in(tx)
        .await
        .map_err(|e| format!("could not read the outbox rows of this transaction: {e}"))?;
    if emitted
        .iter()
        .any(|(t, s)| t == event_type && subject.is_none_or(|want| want == s))
    {
        return Ok(());
    }
    let wanted = subject.map_or_else(
        || format!("`{event_type}`"),
        |s| format!("`{event_type}` with subject `{s}`"),
    );
    let list = if emitted.is_empty() {
        "nothing".to_owned()
    } else {
        emitted
            .iter()
            .map(|(t, s)| format!("{t} ({s})"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(format!(
        "expected {wanted} to be emitted in this transaction; emitted: {list}"
    ))
}

/// Asserts that the transaction wrote an event to the outbox, panicking with the list of what
/// it did write otherwise. Use it inside the writing transaction, before commit:
///
/// ```ignore
/// wrapt_testkit::assert_emitted!(tx, "widgets.widget.created");
/// wrapt_testkit::assert_emitted!(tx, "widgets.widget.created", subject = "WG-1");
/// ```
#[macro_export]
macro_rules! assert_emitted {
    ($tx:expr, $event_type:expr $(,)?) => {
        if let ::core::result::Result::Err(message) =
            $crate::events::check_emitted(&mut $tx, $event_type, ::core::option::Option::None).await
        {
            ::core::panic!("{}", message);
        }
    };
    ($tx:expr, $event_type:expr, subject = $subject:expr $(,)?) => {
        if let ::core::result::Result::Err(message) = $crate::events::check_emitted(
            &mut $tx,
            $event_type,
            ::core::option::Option::Some($subject),
        )
        .await
        {
            ::core::panic!("{}", message);
        }
    };
}
