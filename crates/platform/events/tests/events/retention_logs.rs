//! Retention of resolved dead letters and of the audit dedupe ledger (retention plan D1, keys
//! `events_dead_letter_days` and `audit_processed_event_days`). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::{as_migrator, audit_row};
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::{Date, ManualClock, Timestamp};
use wrapt_events::partitions::weekly_outbox;
use wrapt_events::retention_logs::purge_logs;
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

fn config() -> RetentionConfig {
    RetentionConfig::approved()
}

async fn weeks(test: &TestDb, starts: &[&str]) {
    for w in starts {
        as_migrator(test.admin(), &[&weekly_outbox(date(w)).unwrap().sql]).await;
    }
}

async fn dead_letter(test: &TestDb, n: u32, parked: &str, resolved: Option<&str>) {
    sqlx::query(
        "INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts, \
           parked_at, resolved_at) \
         VALUES ($1::text::uuid, 'fx.c', $1::text::uuid, $2, 'failed', 'boom', 3, \
           $3::text::timestamptz, $4::text::timestamptz)",
    )
    .bind(id(n))
    .bind(i64::from(n))
    .bind(parked)
    .bind(resolved)
    .execute(test.admin())
    .await
    .unwrap();
}

async fn dead_letters(test: &TestDb) -> Vec<String> {
    sqlx::query_scalar("SELECT id::text FROM events.dead_letter ORDER BY id")
        .fetch_all(test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn resolved_dead_letters_past_90_days_go_and_unresolved_ones_stay() {
    let test = TestDb::new().await.unwrap();
    // Today is 2026-11-02: 90 days ago is 2026-08-04.
    dead_letter(
        &test,
        1,
        "2026-05-01 10:00:00+00",
        Some("2026-07-01 10:00:00+00"),
    )
    .await;
    dead_letter(
        &test,
        2,
        "2026-05-01 10:00:00+00",
        Some("2026-10-20 10:00:00+00"),
    )
    .await;
    // Parked long ago but resolved only recently: kept by the resolve date.
    dead_letter(
        &test,
        3,
        "2026-01-01 10:00:00+00",
        Some("2026-10-30 10:00:00+00"),
    )
    .await;
    // Unresolved, however old: kept.
    dead_letter(&test, 4, "2025-01-01 10:00:00+00", None).await;
    let dsn = test.admin().clone();
    let report = purge_logs(test.db(), &dsn, &system(), &config())
        .await
        .unwrap();
    assert_eq!(report.dead_letters.deleted, 1, "{report:?}");
    assert_eq!(dead_letters(&test).await, [id(2), id(3), id(4)]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn horizon_zero_keeps_dead_letters_and_the_audit_ledger() {
    let test = TestDb::new().await.unwrap();
    weeks(&test, &["2026-10-26"]).await;
    dead_letter(
        &test,
        1,
        "2025-01-01 10:00:00+00",
        Some("2025-02-01 10:00:00+00"),
    )
    .await;
    seed_audit(&test, &[(1, "2025-01-01 10:00:00+00")]).await;
    let cfg = RetentionConfig {
        events_dead_letter_days: 0,
        audit_processed_event_days: 0,
        ..config()
    };
    let report = purge_logs(test.db(), &test.admin().clone(), &system(), &cfg)
        .await
        .unwrap();
    assert!(report.dead_letters.kept, "{report:?}");
    assert_eq!(dead_letters(&test).await, [id(1)]);
    assert_eq!(audit_ledger(&test).await, [id(1)]);
    test.close().await.unwrap();
}

async fn register_consumer(test: &TestDb, name: &str) {
    sqlx::query("INSERT INTO events.consumer (name) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(name)
        .execute(test.admin())
        .await
        .unwrap();
}

async fn seed_audit(test: &TestDb, rows: &[(u32, &str)]) {
    register_consumer(test, "audit").await;
    for (n, at) in rows {
        sqlx::query(
            "INSERT INTO audit.processed_event (consumer, event_id, processed_at) \
             VALUES ('audit', $1::text::uuid, $2::text::timestamptz)",
        )
        .bind(id(*n))
        .bind(*at)
        .execute(test.admin())
        .await
        .unwrap();
    }
}

async fn audit_ledger(test: &TestDb) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT event_id::text FROM audit.processed_event ORDER BY processed_at, event_id",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
}

/// The audit role cannot delete from its dedupe ledger (append-only), which is why the job uses
/// the migrator pool.
#[tokio::test]
async fn the_audit_ledger_is_purged_only_below_the_replay_bound_and_past_90_days() {
    let test = TestDb::new().await.unwrap();
    // Oldest retained partition starts Monday 2026-07-27 (a lagging consumer keeps it), so the
    // replay bound is 2026-07-26.
    weeks(&test, &["2026-07-27", "2026-10-26"]).await;
    seed_audit(
        &test,
        &[
            // Past 90 days and below the bound: goes.
            (1, "2026-07-01 10:00:00+00"),
            // Past 90 days (93 days) but above the bound: its event can still replay, stays.
            (2, "2026-08-01 10:00:00+00"),
            // Younger than 90 days: stays.
            (3, "2026-10-30 10:00:00+00"),
        ],
    )
    .await;
    let report = purge_logs(test.db(), &test.admin().clone(), &system(), &config())
        .await
        .unwrap();
    assert_eq!(report.audit_processed, 1, "{report:?}");
    assert_eq!(audit_ledger(&test).await, [id(2), id(3)]);

    // Once the lagging partition is gone the retained range starts later and row 2 may go.
    sqlx::query("DROP TABLE events.outbox_p20260727")
        .execute(test.admin())
        .await
        .unwrap();
    purge_logs(test.db(), &test.admin().clone(), &system(), &config())
        .await
        .unwrap();
    assert_eq!(audit_ledger(&test).await, [id(3)]);
    test.close().await.unwrap();
}

#[tokio::test]
async fn audit_entries_are_never_deleted() {
    let test = TestDb::new().await.unwrap();
    weeks(&test, &["2026-10-26"]).await;
    as_migrator(
        test.admin(),
        &[
            &audit_row("audit.entry", &id(1), "2026-01-01 00:00:00+00"),
            &audit_row("audit.entry", &id(2), "2026-10-30 00:00:00+00"),
        ],
    )
    .await;
    seed_audit(&test, &[(1, "2026-01-01 10:00:00+00")]).await;
    purge_logs(test.db(), &test.admin().clone(), &system(), &config())
        .await
        .unwrap();
    assert!(audit_ledger(&test).await.is_empty());
    let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(entries, 2);
    test.close().await.unwrap();
}
