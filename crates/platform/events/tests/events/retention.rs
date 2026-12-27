//! Retention of the `processed_event` dedupe ledgers (performance plan PF-25): a dedupe row goes
//! only when its event is confirmed out of the replayable feed. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use futures_core::future::BoxFuture;
use support::{WIDGET_CREATED, WIDGETS, WidgetCreated, as_migrator, ctx, outbox_row, widget_draft};
use wrapt_core::Ctx;
use wrapt_core::time::{Date, ManualClock, Timestamp};
use wrapt_db::Tx;
use wrapt_events::consumers::reset_cursor;
use wrapt_events::partitions::weekly_outbox;
use wrapt_events::retention::{
    BATCH, processed_event_purge_job, purge_batch_sql, purge_processed_events, purgeable_before,
};
use wrapt_events::{
    ConsumerSpec, Emitter, Event, EventFilter, EventHandler, EventSpec, Events, HandlerCtx,
    HandlerError, ModuleEvents, dedupe,
};
use wrapt_testkit::explain::{assert_plan_uses_index, explain};
use wrapt_testkit::{TestDb, manual_clock, system_ctx};

fn id(n: u32) -> String {
    format!("00000000-0000-7000-8000-{n:012x}")
}

fn date(s: &str) -> Date {
    s.parse().unwrap()
}

/// 2026-11-02 12:00 UTC, a Monday.
fn clock() -> Arc<ManualClock> {
    let c = manual_clock();
    c.set("2026-11-02T12:00:00Z".parse::<Timestamp>().unwrap());
    c
}

fn system() -> Ctx {
    system_ctx(clock())
}

async fn weeks(test: &TestDb, starts: &[&str]) {
    for w in starts {
        as_migrator(test.admin(), &[&weekly_outbox(date(w)).unwrap().sql]).await;
    }
}

/// `fx.c` is a registered feed consumer, as the runner registers one before it handles an event.
async fn register_consumer(test: &TestDb, name: &str) {
    sqlx::query("INSERT INTO events.consumer (name) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(name)
        .execute(test.admin())
        .await
        .unwrap();
}

async fn seed(test: &TestDb, rows: &[(u32, &str)]) {
    register_consumer(test, "fx.c").await;
    for (n, at) in rows {
        sqlx::query(
            "INSERT INTO fx_widgets.processed_event (consumer, event_id, processed_at) \
             VALUES ('fx.c', $1::text::uuid, $2::text::timestamptz)",
        )
        .bind(id(*n))
        .bind(*at)
        .execute(test.admin())
        .await
        .unwrap();
    }
}

async fn remaining(test: &TestDb) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT event_id::text FROM fx_widgets.processed_event ORDER BY processed_at, event_id",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn old_dedupe_rows_of_events_out_of_the_feed_go_and_new_ones_stay() {
    let test = TestDb::new().await.unwrap();
    // The oldest retained partition starts on Monday 2026-10-26.
    weeks(&test, &["2026-10-26", "2026-11-02"]).await;
    seed(
        &test,
        &[
            (1, "2026-08-01 10:00:00+00"),
            (2, "2026-09-15 10:00:00+00"),
            (3, "2026-10-30 10:00:00+00"),
        ],
    )
    .await;
    let report = purge_processed_events(test.db(), &system()).await.unwrap();
    assert_eq!(report.deleted, 2, "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(remaining(&test).await, [id(3)]);
    let again = purge_processed_events(test.db(), &system()).await.unwrap();
    assert_eq!(again.deleted, 0);
    assert_eq!(remaining(&test).await, [id(3)]);
    test.close().await.unwrap();
}

/// Modules also keep synthetic markers in `processed_event` (Threads: `sandbox.state`,
/// `threads.provisioned`, `threads.contain`, sweep keys). Their `event_id` is a hash of a key, not
/// an outbox event, and their consumer is not a feed consumer, so the purge leaves them to their
/// own lifecycle: deleting one would let a repeated sandbox report emit its event again.
#[tokio::test]
async fn synthetic_markers_of_non_feed_consumers_are_not_purged() {
    let test = TestDb::new().await.unwrap();
    weeks(&test, &["2026-10-26", "2026-11-02"]).await;
    seed(&test, &[(1, "2026-07-01 10:00:00+00")]).await;
    for (consumer, n) in [
        ("sandbox.state", 2),
        ("threads.provisioned", 3),
        ("threads.contain", 4),
    ] {
        sqlx::query(
            "INSERT INTO fx_widgets.processed_event (consumer, event_id, processed_at) \
             VALUES ($1, $2::text::uuid, '2026-07-01 10:00:00+00')",
        )
        .bind(consumer)
        .bind(id(n))
        .execute(test.admin())
        .await
        .unwrap();
    }
    let report = purge_processed_events(test.db(), &system()).await.unwrap();
    assert_eq!(report.deleted, 1, "{report:?}");
    let left: Vec<String> =
        sqlx::query_scalar("SELECT consumer FROM fx_widgets.processed_event ORDER BY consumer")
            .fetch_all(test.admin())
            .await
            .unwrap();
    assert_eq!(
        left,
        ["sandbox.state", "threads.contain", "threads.provisioned"]
    );
    test.close().await.unwrap();
}

#[tokio::test]
async fn more_rows_than_one_batch_are_all_deleted() {
    let test = TestDb::new().await.unwrap();
    weeks(&test, &["2026-10-26"]).await;
    sqlx::query(
        "INSERT INTO fx_widgets.processed_event (consumer, event_id, processed_at) \
         SELECT 'fx.c', md5('e' || g)::uuid, timestamptz '2026-08-01 00:00:00+00' + g * interval '1 second' \
         FROM generate_series(1, $1) g",
    )
    .bind(BATCH + 7)
    .execute(test.admin())
    .await
    .unwrap();
    seed(&test, &[(1, "2026-10-30 10:00:00+00")]).await;
    let report = purge_processed_events(test.db(), &system()).await.unwrap();
    assert_eq!(report.deleted, u64::try_from(BATCH + 7).unwrap());
    assert_eq!(remaining(&test).await, [id(1)]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_old_row_in_the_default_partition_holds_the_bound_back() {
    let test = TestDb::new().await.unwrap();
    weeks(&test, &["2026-10-26"]).await;
    // An old event no partition covers sits in the default partition.
    sqlx::query(sqlx::AssertSqlSafe(outbox_row(
        &id(100),
        "2026-09-01 00:00:00+00",
    )))
    .execute(test.admin())
    .await
    .unwrap();
    seed(
        &test,
        &[(1, "2026-08-01 10:00:00+00"), (2, "2026-09-10 10:00:00+00")],
    )
    .await;
    let bound = purgeable_before(test.db(), &system())
        .await
        .unwrap()
        .unwrap();
    assert!(bound <= "2026-09-01T00:00:00Z".parse::<Timestamp>().unwrap());
    purge_processed_events(test.db(), &system()).await.unwrap();
    assert_eq!(remaining(&test).await, [id(2)]);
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
async fn a_retained_old_event_keeps_its_dedupe_row_and_a_replay_does_not_repeat_the_effect() {
    const NAME: &str = "fx.tally";
    let test = TestDb::new().await.unwrap();
    // A lagging consumer keeps the September partition, so the event is older than 35 days and
    // still replayable.
    weeks(&test, &["2026-08-31", "2026-10-26"]).await;
    let events = Events::builder()
        .module(ModuleEvents {
            schema: WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
            describer: None,
        })
        .consumer(ConsumerSpec::new(NAME, EventFilter::All, Arc::new(Tally)))
        .build()
        .unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    events.emit(&mut tx, widget_draft()).await.unwrap();
    tx.commit().await.unwrap();
    events
        .publisher(test.db().clone(), ctx())
        .publish_batch()
        .await
        .unwrap();
    let runner = events
        .consumer_runner(NAME, test.db().clone(), ctx())
        .unwrap();
    runner.run_once().await.unwrap();
    // Make the event and its dedupe row 60 days old; the row moves into the September partition.
    sqlx::query("UPDATE events.outbox SET occurred_at = '2026-09-02 08:00:00+00'")
        .execute(test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE fx_widgets.processed_event SET processed_at = '2026-09-02 08:00:01+00'")
        .execute(test.admin())
        .await
        .unwrap();
    // A row of an event that left the feed long ago goes.
    seed(&test, &[(1, "2026-07-01 10:00:00+00")]).await;
    let report = purge_processed_events(test.db(), &system()).await.unwrap();
    assert_eq!(report.deleted, 1, "{report:?}");
    assert_eq!(
        remaining(&test).await.len(),
        1,
        "the retained event's row stays"
    );
    // Replay the retained event through the consumer.
    reset_cursor(test.db(), &ctx(), NAME, 0).await.unwrap();
    let out = runner.run_once().await.unwrap();
    assert_eq!(out.handled, 1, "delivered again");
    let n: i64 = sqlx::query_scalar("SELECT n FROM fx_widgets.tally WHERE event_type = $1")
        .bind(WIDGET_CREATED)
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1, "the effect is not repeated");
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_purge_batch_reads_the_processed_at_index() {
    let test = TestDb::new().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO fx_widgets.processed_event (consumer, event_id, processed_at) \
         SELECT 'fx.c', md5('e' || g)::uuid, timestamptz '2026-01-01 00:00:00+00' + g * interval '1 minute' \
         FROM generate_series(1, 20000) g; \
         ANALYZE fx_widgets.processed_event",
    )
    .execute(test.admin())
    .await
    .unwrap();
    let sql = purge_batch_sql(&WIDGETS)
        .replace("$1", "timestamptz '2026-02-01 00:00:00+00'")
        .replace("$2", "ARRAY['fx.c']");
    let plan = explain(&mut test.admin().acquire().await.unwrap(), &sql).await;
    assert_plan_uses_index(&plan, "processed_event_at_idx");
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_job_runs_the_purge() {
    use wrapt_jobs::{Generation, JobDraft, Jobs, QueueSpec};
    use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
    let test = TestDb::new().await.unwrap();
    weeks(&test, &["2026-10-26"]).await;
    seed(
        &test,
        &[(1, "2026-08-01 10:00:00+00"), (2, "2026-10-30 10:00:00+00")],
    )
    .await;
    let clock = clock();
    let (spec, handler) = processed_event_purge_job();
    let jobs = Jobs::builder(clock.clone())
        .queue(QueueSpec::new("maintenance", 1))
        .job_kind(spec, handler)
        .build()
        .unwrap();
    jobs.sync(test.db(), &Ctx::system("t", clock.clone()), Generation(1))
        .await
        .unwrap();
    let mut tx = Tx::begin(test.db(), WIDGETS, &ctx()).await.unwrap();
    jobs.enqueue(
        &mut tx,
        JobDraft::new("events.processed_event.purge", &serde_json::json!({})),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &jobs,
        test.db(),
        DrainOptions::new().with_clock(clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.completed, 1, "{report:?}");
    assert_eq!(remaining(&test).await, [id(2)]);
    test.close().await.unwrap();
}
