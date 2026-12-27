//! The `events.partitions` maintenance job (plan D14, T15): weekly outbox and monthly audit
//! partitions, guarded retention, run through `drain_until_idle` with a manual clock and the
//! superuser pool as the DDL pool. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use support::{WIDGETS, as_migrator, audit_row, big_db, ok, outbox_row};
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Date, ManualClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_events::maintenance::{
    PartitionsConfig, PartitionsError, maintain, maintain_for, partitions_job, partitions_schedule,
};
use wrapt_events::partitions::weekly_outbox;
use wrapt_jobs::{Generation, JobDraft, Jobs, QueueSpec};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

const KIND: &str = "events.partitions";

struct Env {
    test: TestDb,
    db: Db,
    clock: Arc<ManualClock>,
    cx: Ctx,
    jobs: Jobs,
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn date(s: &str) -> Date {
    s.parse().unwrap()
}

async fn env_with(ddl: Option<PgPool>, now: &str) -> Env {
    env_job(ddl, now, |ddl| {
        partitions_job(ddl, PartitionsConfig::default())
    })
    .await
}

async fn env_job(
    ddl: Option<PgPool>,
    now: &str,
    make: impl FnOnce(PgPool) -> (wrapt_jobs::JobSpec, Arc<dyn wrapt_jobs::JobHandler>),
) -> Env {
    let test = TestDb::new().await.unwrap();
    let clock = manual_clock();
    clock.set(ts(now));
    let ddl = ddl.unwrap_or_else(|| test.admin().clone());
    let (spec, handler) = make(ddl);
    let jobs = Jobs::builder(clock.clone())
        .queue(QueueSpec::new("maintenance", 1))
        .job_kind(spec, handler)
        .schedule(partitions_schedule())
        .build()
        .unwrap();
    let db = big_db(&test, 6);
    let cx = user_ctx(clock.clone());
    jobs.sync(
        &db,
        &Ctx::system("maintenance-test", clock.clone()),
        Generation(1),
    )
    .await
    .unwrap();
    Env {
        test,
        db,
        clock,
        cx,
        jobs,
    }
}

async fn env(now: &str) -> Env {
    env_with(None, now).await
}

impl Env {
    async fn run(&self) -> DrainReport {
        let mut tx = Tx::begin(&self.db, WIDGETS, &self.cx).await.unwrap();
        self.jobs
            .enqueue(&mut tx, JobDraft::new(KIND, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let at = self.clock.now();
        let report = drain_until_idle(
            &self.jobs,
            &self.db,
            DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap();
        self.clock.set(at);
        report
    }

    async fn run_completes(&self) {
        let report = self.run().await;
        assert_eq!(
            (report.completed, report.retried, report.discarded),
            (1, 0, 0),
            "{report:?}"
        );
    }

    fn admin(&self) -> &PgPool {
        self.test.admin()
    }
}

/// The names of the partitions of `parent`, without the default.
async fn children(pool: &PgPool, parent: &str) -> BTreeSet<String> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = $1::regclass AND c.relname !~ '_default$'",
    )
    .bind(parent)
    .fetch_all(pool)
    .await
    .unwrap();
    names.into_iter().collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn id(n: u32) -> String {
    format!("00000000-0000-7000-8000-{n:012x}")
}

/// Creates the weekly partitions starting on `weeks` as `harness_migrator`.
async fn weeks(pool: &PgPool, weeks: &[&str]) {
    for w in weeks {
        as_migrator(pool, &[&weekly_outbox(date(w)).unwrap().sql]).await;
    }
}

/// Inserts an outbox row at `at`, published with `feed_seq` (`None` leaves it unpublished).
async fn row(pool: &PgPool, n: u32, at: &str, feed_seq: Option<i64>) {
    ok(pool, &outbox_row(&id(n), at)).await;
    if let Some(seq) = feed_seq {
        ok(
            pool,
            &format!(
                "UPDATE events.outbox SET feed_seq = {seq}, published_at = now() WHERE id = '{}'",
                id(n)
            ),
        )
        .await;
    }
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

async fn outbox_ids(pool: &PgPool) -> BTreeSet<String> {
    sqlx::query_scalar::<_, String>("SELECT id::text FROM events.outbox")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

#[tokio::test]
async fn an_empty_outbox_gets_this_and_the_next_partitions_and_a_second_run_creates_nothing() {
    let e = env("2026-10-21T09:30:00Z").await;
    e.run_completes().await;

    let weekly = set(&["outbox_p20261019", "outbox_p20261026", "outbox_p20261102"]);
    assert_eq!(children(e.admin(), "events.outbox").await, weekly);
    for parent in ["audit.entry", "audit.agent_call"] {
        let table = parent.split('.').nth(1).unwrap();
        let expected = set(&[
            &format!("{table}_p202610"),
            &format!("{table}_p202611"),
            &format!("{table}_p202612"),
        ]);
        assert_eq!(children(e.admin(), parent).await, expected, "{parent}");
    }

    let before = children(e.admin(), "events.outbox").await;
    let report = maintain(e.admin(), &PartitionsConfig::default(), date("2026-10-21"))
        .await
        .unwrap();
    assert!(report.created.is_empty(), "{report:?}");
    assert!(report.dropped.is_empty(), "{report:?}");
    e.run_completes().await;
    assert_eq!(children(e.admin(), "events.outbox").await, before);
}

#[tokio::test]
async fn ranges_that_would_contain_default_rows_are_skipped_without_failing() {
    let e = env("2026-10-19T00:00:00Z").await;
    // Next Wednesday, in the week of 2026-10-26.
    row(e.admin(), 1, "2026-10-28 12:00:00+00", None).await;
    e.run_completes().await;
    assert_eq!(
        children(e.admin(), "events.outbox").await,
        set(&["outbox_p20261102"])
    );
    // The audit tables are not affected by the outbox rows.
    assert_eq!(children(e.admin(), "audit.entry").await.len(), 3);
}

#[tokio::test]
async fn audit_ranges_with_default_rows_are_not_created() {
    let e = env("2026-10-19T00:00:00Z").await;
    ok(
        e.admin(),
        &audit_row("audit.entry", &id(1), "2026-11-10 09:00:00+00"),
    )
    .await;
    e.run_completes().await;
    assert_eq!(
        children(e.admin(), "audit.entry").await,
        set(&["entry_p202612"])
    );
    assert_eq!(children(e.admin(), "audit.agent_call").await.len(), 3);
}

#[tokio::test]
async fn retention_keeps_this_week_and_the_four_before_it() {
    let e = env("2026-10-19T00:00:00Z").await;
    weeks(
        e.admin(),
        &["2026-09-07", "2026-09-14", "2026-09-21", "2026-09-28"],
    )
    .await;
    cursor(e.admin(), "fx.a", 100).await;
    cursor(e.admin(), "fx.b", 50).await;
    row(e.admin(), 1, "2026-09-08 10:00:00+00", Some(10)).await;
    row(e.admin(), 2, "2026-09-20 23:59:59+00", Some(11)).await;
    row(e.admin(), 3, "2026-09-21 00:00:00+00", Some(12)).await;
    row(e.admin(), 4, "2026-09-30 10:00:00+00", Some(13)).await;

    e.run_completes().await;
    let kept = |week: &str| format!("outbox_p{week}");
    let remaining = children(e.admin(), "events.outbox").await;
    assert!(!remaining.contains(&kept("20260907")), "{remaining:?}");
    assert!(!remaining.contains(&kept("20260914")), "{remaining:?}");
    assert!(remaining.contains(&kept("20260921")), "{remaining:?}");
    assert!(remaining.contains(&kept("20260928")), "{remaining:?}");
    assert_eq!(
        outbox_ids(e.admin()).await,
        [id(3), id(4)].into_iter().collect()
    );

    // On the Sunday of the same week the cutoff is the same.
    e.clock.set(ts("2026-10-25T23:00:00Z"));
    e.run_completes().await;
    let remaining = children(e.admin(), "events.outbox").await;
    assert!(remaining.contains(&kept("20260921")), "{remaining:?}");
    assert_eq!(outbox_ids(e.admin()).await.len(), 2);

    // The next Monday moves the cutoff to 2026-09-28: 09-21 goes, 09-28 stays.
    e.clock.set(ts("2026-10-26T00:00:00Z"));
    e.run_completes().await;
    let remaining = children(e.admin(), "events.outbox").await;
    assert!(!remaining.contains(&kept("20260921")), "{remaining:?}");
    assert!(remaining.contains(&kept("20260928")), "{remaining:?}");
}

#[tokio::test]
async fn default_partition_rows_are_deleted_at_the_exact_cutoff() {
    let e = env("2026-10-19T00:00:00Z").await;
    cursor(e.admin(), "fx.a", 100).await;
    row(e.admin(), 1, "2026-09-20 23:59:59+00", Some(1)).await;
    row(e.admin(), 2, "2026-09-21 00:00:00+00", Some(2)).await;
    e.run_completes().await;
    assert_eq!(outbox_ids(e.admin()).await, [id(2)].into_iter().collect());
}

#[tokio::test]
async fn old_default_rows_are_deleted_only_when_published_and_consumed() {
    let e = env("2026-10-19T00:00:00Z").await;
    cursor(e.admin(), "fx.a", 100).await;
    cursor(e.admin(), "fx.slow", 5).await;
    row(e.admin(), 1, "2026-08-01 00:00:00+00", Some(5)).await; // at the lowest cursor
    row(e.admin(), 2, "2026-08-01 00:00:00+00", Some(6)).await; // above it
    row(e.admin(), 3, "2026-08-01 00:00:00+00", None).await; // unpublished
    e.run_completes().await;
    assert_eq!(
        outbox_ids(e.admin()).await,
        [id(2), id(3)].into_iter().collect()
    );

    let report = maintain(e.admin(), &PartitionsConfig::default(), date("2026-10-19"))
        .await
        .unwrap();
    assert_eq!(report.default_rows_deleted, 0);
    assert_eq!(report.default_rows_kept, 2, "{report:?}");

    cursor(e.admin(), "fx.slow", 100).await;
    e.run_completes().await;
    assert_eq!(outbox_ids(e.admin()).await, [id(3)].into_iter().collect());
}

#[tokio::test]
async fn an_old_partition_with_an_unconsumed_row_is_kept_and_reported() {
    let e = env("2026-10-19T00:00:00Z").await;
    weeks(e.admin(), &["2026-09-07", "2026-09-14"]).await;
    cursor(e.admin(), "fx.a", 10).await;
    row(e.admin(), 1, "2026-09-08 10:00:00+00", None).await; // unpublished
    row(e.admin(), 2, "2026-09-15 10:00:00+00", Some(11)).await; // above the cursor
    e.run_completes().await;
    assert_eq!(
        children(e.admin(), "events.outbox").await,
        set(&[
            "outbox_p20260907",
            "outbox_p20260914",
            "outbox_p20261019",
            "outbox_p20261026",
            "outbox_p20261102"
        ])
    );
    let report = maintain(e.admin(), &PartitionsConfig::default(), date("2026-10-19"))
        .await
        .unwrap();
    assert!(report.dropped.is_empty());
    assert_eq!(
        report.kept_unconsumed,
        ["events.outbox_p20260907", "events.outbox_p20260914"]
    );

    // Once the consumer has caught up and the row is published, both go.
    row_publish(e.admin(), 1, 9).await;
    cursor(e.admin(), "fx.a", 20).await;
    e.run_completes().await;
    let remaining = children(e.admin(), "events.outbox").await;
    assert!(!remaining.contains("outbox_p20260907"), "{remaining:?}");
    assert!(!remaining.contains("outbox_p20260914"), "{remaining:?}");
}

async fn row_publish(pool: &PgPool, n: u32, seq: i64) {
    ok(
        pool,
        &format!(
            "UPDATE events.outbox SET feed_seq = {seq}, published_at = now() WHERE id = '{}'",
            id(n)
        ),
    )
    .await;
}

#[tokio::test]
async fn no_audit_partition_is_ever_dropped() {
    let e = env("2026-10-19T00:00:00Z").await;
    as_migrator(
        e.admin(),
        &[
            "CREATE TABLE audit.entry_p202001 PARTITION OF audit.entry \
             FOR VALUES FROM ('2020-01-01 00:00:00+00') TO ('2020-02-01 00:00:00+00')",
            "CREATE TABLE audit.agent_call_p202001 PARTITION OF audit.agent_call \
             FOR VALUES FROM ('2020-01-01 00:00:00+00') TO ('2020-02-01 00:00:00+00')",
        ],
    )
    .await;
    ok(
        e.admin(),
        &audit_row("audit.entry", &id(1), "2020-01-15 09:00:00+00"),
    )
    .await;
    e.run_completes().await;
    for (parent, table) in [("audit.entry", "entry"), ("audit.agent_call", "agent_call")] {
        assert!(
            children(e.admin(), parent)
                .await
                .contains(&format!("{table}_p202001")),
            "{parent}"
        );
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry")
        .fetch_one(e.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn the_statements_run_as_the_migrator_and_a_pool_without_membership_fails_clearly() {
    // The superuser pool is a member of harness_migrator; the partitions it creates are owned by it.
    let e = env("2026-10-19T00:00:00Z").await;
    e.run_completes().await;
    let owner: String = sqlx::query_scalar(
        "SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid = 'events.outbox_p20261019'::regclass",
    )
    .fetch_one(e.admin())
    .await
    .unwrap();
    assert_eq!(owner, "harness_migrator");

    // A pool that logs in as the application role cannot SET ROLE harness_migrator.
    let test = TestDb::new().await.unwrap();
    let app = PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(test.connect_options());
    let err = maintain(&app, &PartitionsConfig::default(), date("2026-10-19"))
        .await
        .unwrap_err();
    assert!(matches!(err, PartitionsError::NotMigrator), "{err:?}");
    assert!(err.to_string().contains("harness_migrator"), "{err}");

    let e = env_with(Some(app), "2026-10-19T00:00:00Z").await;
    let report = e.run().await;
    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (0, 0, 1),
        "a permanent failure is discarded without retries: {report:?}"
    );
    assert!(children(e.admin(), "events.outbox").await.is_empty());
}

#[tokio::test]
async fn the_static_schedule_validates_in_a_registry() {
    let clock = manual_clock();
    let (spec, handler) = partitions_job(
        PgPoolOptions::new()
            .connect_lazy("postgres://harness@127.0.0.1:1/x")
            .unwrap(),
        PartitionsConfig::default(),
    );
    assert_eq!(spec.kind, KIND);
    assert_eq!(spec.queue, "maintenance");
    assert_eq!(spec.max_attempts, 5);
    assert_eq!(spec.timeout, std::time::Duration::from_secs(300));
    assert!(spec.critical);
    let schedule = partitions_schedule();
    assert_eq!(schedule.name, KIND);
    assert_eq!(schedule.cron, "7 2 * * *");
    assert_eq!(schedule.timezone, "UTC");
    let jobs = Jobs::builder(clock)
        .queue(QueueSpec::new("maintenance", 1))
        .job_kind(spec, handler)
        .schedule(schedule)
        .build()
        .unwrap();
    assert_eq!(jobs.schedules().len(), 1);
}

/// F4-1: the cursor row of a removed or renamed consumer does not pin outbox retention.
#[tokio::test]
async fn a_cursor_row_of_an_unregistered_consumer_does_not_pin_retention() {
    let e = env("2026-10-19T00:00:00Z").await;
    weeks(e.admin(), &["2026-09-07"]).await;
    cursor(e.admin(), "fx.a", 100).await;
    cursor(e.admin(), "ghost", 0).await;
    row(e.admin(), 1, "2026-09-08 10:00:00+00", Some(50)).await;
    row(e.admin(), 2, "2026-08-01 00:00:00+00", Some(60)).await; // the default partition
    let registered = vec!["fx.a".to_owned()];
    let report = maintain_for(
        e.admin(),
        &PartitionsConfig::default(),
        date("2026-10-19"),
        Some(&registered),
    )
    .await
    .unwrap();
    assert!(
        report
            .dropped
            .contains(&"events.outbox_p20260907".to_owned()),
        "{report:?}"
    );
    assert!(report.kept_unconsumed.is_empty(), "{report:?}");
    assert_eq!(report.default_rows_deleted, 1, "{report:?}");
    assert_eq!(report.unregistered_consumers, ["ghost"]);
}

// ------------------------------------------------------------- D8: gated consumers hold no retention

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// An old weekly partition and an old default row, both consumed up to feed_seq 50; `fx.a` lags at 10.
async fn lagging_fixture(e: &Env) {
    weeks(e.admin(), &["2026-09-07"]).await;
    cursor(e.admin(), "fx.a", 10).await;
    cursor(e.admin(), "fx.b", 100).await;
    row(e.admin(), 1, "2026-09-08 10:00:00+00", Some(50)).await;
    row(e.admin(), 2, "2026-08-01 00:00:00+00", Some(60)).await;
}

async fn run_counting(e: &Env, counting: &[&str]) -> wrapt_events::maintenance::PartitionsReport {
    let counting = names(counting);
    maintain_for(
        e.admin(),
        &PartitionsConfig::default(),
        date("2026-10-19"),
        Some(&counting),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_gated_lagging_consumer_does_not_hold_retention() {
    let e = env("2026-10-19T00:00:00Z").await;
    lagging_fixture(&e).await;
    let report = run_counting(&e, &["fx.b"]).await;
    assert_eq!(report.dropped, ["events.outbox_p20260907"], "{report:?}");
    assert!(report.kept_unconsumed.is_empty(), "{report:?}");
    assert_eq!(report.default_rows_deleted, 1, "{report:?}");
}

#[tokio::test]
async fn an_open_gate_lagging_consumer_still_holds_retention() {
    let e = env("2026-10-19T00:00:00Z").await;
    lagging_fixture(&e).await;
    let report = run_counting(&e, &["fx.a", "fx.b"]).await;
    assert!(report.dropped.is_empty(), "{report:?}");
    assert_eq!(report.kept_unconsumed, ["events.outbox_p20260907"]);
    assert_eq!(report.default_rows_deleted, 0, "{report:?}");
    assert_eq!(report.default_rows_kept, 1, "{report:?}");
}

#[tokio::test]
async fn with_every_consumer_gated_old_published_rows_go_but_unpublished_rows_still_block() {
    let e = env("2026-10-19T00:00:00Z").await;
    lagging_fixture(&e).await;
    weeks(e.admin(), &["2026-09-14"]).await;
    row(e.admin(), 3, "2026-09-15 10:00:00+00", None).await; // unpublished
    row(e.admin(), 4, "2026-08-02 00:00:00+00", None).await; // unpublished, default partition
    let report = run_counting(&e, &[]).await;
    assert_eq!(report.dropped, ["events.outbox_p20260907"], "{report:?}");
    assert_eq!(report.kept_unconsumed, ["events.outbox_p20260914"]);
    assert_eq!(report.default_rows_deleted, 1, "{report:?}");
    assert_eq!(report.default_rows_kept, 1, "{report:?}");
}

struct Nop;
impl wrapt_events::EventHandler for Nop {
    fn handle<'a>(
        &'a self,
        _cx: &'a wrapt_events::HandlerCtx,
        _event: &'a wrapt_events::Event,
    ) -> futures_core::future::BoxFuture<'a, Result<(), wrapt_events::HandlerError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Registered consumers `fx.a` and `fx.b`; the gate of `fx.a` follows `open_a`.
fn gated_events(open_a: Arc<std::sync::atomic::AtomicBool>) -> wrapt_events::Events {
    use std::sync::atomic::Ordering;
    use wrapt_events::{ConsumerSpec, EventFilter};
    wrapt_events::Events::builder()
        .without_platform_consumers()
        .consumer(ConsumerSpec::new("fx.a", EventFilter::All, Arc::new(Nop)))
        .consumer(ConsumerSpec::new("fx.b", EventFilter::All, Arc::new(Nop)))
        .consumer_gate(Arc::new(move |name| {
            name != "fx.a" || open_a.load(Ordering::SeqCst)
        }))
        .build()
        .unwrap()
}

#[test]
fn retaining_consumer_names_follow_the_gate_between_calls() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let open = Arc::new(AtomicBool::new(true));
    let events = gated_events(open.clone());
    assert_eq!(events.retaining_consumer_names(), ["fx.a", "fx.b"]);
    open.store(false, Ordering::SeqCst);
    assert_eq!(events.retaining_consumer_names(), ["fx.b"]);
    assert_eq!(events.gated_consumer_names(), ["fx.a"]);
    open.store(true, Ordering::SeqCst);
    assert_eq!(events.retaining_consumer_names(), ["fx.a", "fx.b"]);
    assert!(events.gated_consumer_names().is_empty());
}

/// A gate that flips on every call must not drop a consumer from both lists: the gate of each
/// consumer is evaluated once and the result partitioned.
#[test]
fn the_partition_evaluates_each_gate_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wrapt_events::{ConsumerSpec, EventFilter};
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let events = wrapt_events::Events::builder()
        .without_platform_consumers()
        .consumer(ConsumerSpec::new("fx.a", EventFilter::All, Arc::new(Nop)))
        .consumer(ConsumerSpec::new("fx.b", EventFilter::All, Arc::new(Nop)))
        .consumer_gate(Arc::new(move |_| c.fetch_add(1, Ordering::SeqCst) % 2 == 1))
        .build()
        .unwrap();
    let (counting, gated) = events.consumer_partition();
    let mut all: Vec<String> = counting.iter().chain(gated.iter()).cloned().collect();
    all.sort();
    assert_eq!(all, ["fx.a", "fx.b"], "{counting:?} {gated:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_job_built_from_events_reads_the_gate_at_every_run() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let open = Arc::new(AtomicBool::new(true));
    let events = gated_events(open.clone());
    let e = env_job(None, "2026-10-19T00:00:00Z", |ddl| {
        wrapt_events::maintenance::partitions_job_for_events(
            ddl,
            PartitionsConfig::default(),
            events,
        )
    })
    .await;
    weeks(e.admin(), &["2026-09-07"]).await;
    cursor(e.admin(), "fx.a", 10).await;
    cursor(e.admin(), "fx.b", 100).await;
    row(e.admin(), 1, "2026-09-08 10:00:00+00", Some(50)).await;
    e.run_completes().await; // gate open: the lagging consumer holds the partition
    assert!(
        children(e.admin(), "events.outbox")
            .await
            .contains("outbox_p20260907")
    );
    open.store(false, Ordering::SeqCst);
    e.run_completes().await; // gate closed: it no longer does
    assert!(
        !children(e.admin(), "events.outbox")
            .await
            .contains("outbox_p20260907")
    );
}

#[tokio::test]
async fn a_job_run_leaves_every_outbox_partition_with_a_valid_attached_causation_index() {
    // A partition that predates the index: drop the migrations' parent and default indexes and
    // the weekly one, then let the job restore them.
    let e = env("2026-11-04T10:00:00Z").await;
    e.run_completes().await;
    ok(e.admin(), "DROP INDEX events.outbox_causation_id_idx").await;
    let unindexed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid \
         WHERE c.relname LIKE 'outbox%causation_id_idx'",
    )
    .fetch_one(e.admin())
    .await
    .unwrap();
    assert_eq!(
        unindexed, 0,
        "dropping the parent index drops the partitions' indexes"
    );
    // Nothing to attach to while the parent index is missing: the step does nothing.
    e.run_completes().await;
    as_migrator(
        e.admin(),
        &[
            "CREATE INDEX outbox_causation_id_idx ON ONLY events.outbox (causation_id) \
             WHERE causation_id IS NOT NULL",
        ],
    )
    .await;
    e.run_completes().await;
    let valid: bool = sqlx::query_scalar(
        "SELECT indisvalid FROM pg_index WHERE indexrelid = 'events.outbox_causation_id_idx'::regclass",
    )
    .fetch_one(e.admin())
    .await
    .unwrap();
    assert!(valid);
    let partitions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_inherits WHERE inhparent = 'events.outbox'::regclass",
    )
    .fetch_one(e.admin())
    .await
    .unwrap();
    let attached: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_inherits WHERE inhparent = 'events.outbox_causation_id_idx'::regclass",
    )
    .fetch_one(e.admin())
    .await
    .unwrap();
    assert_eq!(attached, partitions);
    e.test.close().await.unwrap();
}
