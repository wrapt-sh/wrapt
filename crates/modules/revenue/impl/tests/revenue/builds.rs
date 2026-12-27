//! Build state, the tick and the manual path (plan DT7c D11, task F1). The clock is the manual
//! clock of the world; no test sleeps.

use sqlx::Row;
use wrapt_core::Timestamp;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_revenue::Service;
use wrapt_revenue_api::{
    BuildKind, BuildStatus, QueueBuild, RevenueAdmin, RevenueError, RevenueService,
};

use crate::support::{World, admin, member};

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn svc(w: &World) -> Service {
    wrapt_revenue::service(w.deps.clone())
}

async fn state(w: &World, dirty: Option<&str>, last: Option<&str>, nightly: bool) {
    sqlx::query(
        "UPDATE revenue.build_state SET dirty_since = $1::timestamptz, last_started_at = $2::timestamptz, nightly_pending = $3",
    )
    .bind(dirty)
    .bind(last)
    .bind(nightly)
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn state_row(w: &World) -> (Option<Timestamp>, Option<Timestamp>, bool) {
    let r = sqlx::query(
        "SELECT dirty_since, last_started_at, nightly_pending FROM revenue.build_state",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    (r.get(0), r.get(1), r.get(2))
}

async fn reset(w: &World) {
    sqlx::query("DELETE FROM revenue.build")
        .execute(w.test.admin())
        .await
        .unwrap();
}

async fn finish_in_flight(w: &World) {
    sqlx::query("UPDATE revenue.build SET status = 'failed' WHERE status IN ('queued', 'running', 'testing', 'publishing')")
        .execute(w.test.admin())
        .await
        .unwrap();
}

/// Whether a tick at `now` starts a build when the last one started `minutes_ago` minutes earlier
/// and data has been dirty since just before `now`.
async fn starts(w: &World, now: &str, minutes_ago: i64) -> bool {
    reset(w).await;
    let now = at(now);
    w.clock.set(now);
    let last = now.as_jiff() - jiff::SignedDuration::from_mins(minutes_ago);
    let dirty = now.as_jiff() - jiff::SignedDuration::from_secs(30);
    state(w, Some(&dirty.to_string()), Some(&last.to_string()), false).await;
    svc(w).run_build_tick().await.unwrap().is_some()
}

#[tokio::test]
async fn dirty_idle_and_cadence_elapsed_queue_one_build_and_start_it() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(
        &w,
        Some("2026-07-01T09:59:00Z"),
        Some("2026-07-01T09:20:00Z"),
        false,
    )
    .await;
    let build = svc(&w).run_build_tick().await.unwrap().unwrap();
    assert_eq!((build.number, build.kind), (1, BuildKind::Incremental));
    assert_eq!(build.status, BuildStatus::Queued);
    // Frozen inputs: the cutoff is two minutes before the start.
    assert_eq!(build.data_through, Some(at("2026-07-01T09:58:00Z")));
    let row = sqlx::query(
        "SELECT database, trigger, reporting_timezone, dbt_vars_hash FROM revenue.build",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>(0), "revenue_b1");
    assert_eq!(row.get::<String, _>(1), "dirty");
    assert_eq!(row.get::<String, _>(2), "Europe/London");
    assert_eq!(row.get::<Option<String>, _>(3).unwrap().len(), 64);
    // The workflow starter was called once, with the build.
    let started = w.starter.started();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].id, build.id);
    assert_eq!(started[0].database, "revenue_b1");
    // The write at 09:59 is newer than the cutoff, so the build does not cover it: it stays
    // pending. The start is recorded.
    let (dirty, last, nightly) = state_row(&w).await;
    assert_eq!(dirty, Some(at("2026-07-01T09:59:00Z")));
    assert!(!nightly);
    assert_eq!(last, Some(at("2026-07-01T10:00:00Z")));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_tick_while_a_build_is_in_flight_does_nothing() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(&w, Some("2026-07-01T09:59:00Z"), None, false).await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_some());
    // More writes arrive, a lot of time passes, the build is still running.
    w.clock.set(at("2026-07-01T13:00:00Z"));
    state(
        &w,
        Some("2026-07-01T12:59:00Z"),
        Some("2026-07-01T10:00:00Z"),
        false,
    )
    .await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_none());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.build")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!((count, w.starter.started().len()), (1, 1));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn nothing_to_do_when_clean_or_when_the_cadence_has_not_elapsed() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(&w, None, Some("2026-07-01T08:00:00Z"), false).await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_none());
    // Never built, dirty: starts at once.
    state(&w, Some("2026-07-01T09:59:00Z"), None, false).await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_some());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn inside_business_hours_the_cadence_is_thirty_minutes() {
    let w = World::with_runner().await;
    // 10:00Z is 11:00 in London (BST): business hours.
    assert!(!starts(&w, "2026-07-01T10:00:00Z", 29).await);
    assert!(starts(&w, "2026-07-01T10:00:00Z", 30).await);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn outside_business_hours_the_cadence_is_sixty_minutes() {
    let w = World::with_runner().await;
    // 20:00Z is 21:00 in London (BST): after 20:00.
    assert!(!starts(&w, "2026-07-01T20:00:00Z", 59).await);
    assert!(starts(&w, "2026-07-01T20:00:00Z", 60).await);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn business_hours_follow_the_reporting_zone_across_daylight_saving() {
    let w = World::with_runner().await;
    // 07:30Z is 07:30 in London in winter (before 08:00) and 08:30 in summer (inside).
    assert!(!starts(&w, "2026-01-15T07:30:00Z", 45).await);
    assert!(starts(&w, "2026-07-01T07:30:00Z", 45).await);
    // 19:30Z is 19:30 in London in winter (inside) and 20:30 in summer (outside).
    assert!(starts(&w, "2026-01-15T19:30:00Z", 45).await);
    assert!(!starts(&w, "2026-07-01T19:30:00Z", 45).await);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn nightly_pending_wins_over_an_incremental_build_when_the_slot_frees() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(&w, Some("2026-07-01T09:59:00Z"), None, false).await;
    let first = svc(&w).run_build_tick().await.unwrap().unwrap();
    assert_eq!(first.kind, BuildKind::Incremental);
    // The nightly cron (02:00 UTC) fires while the build runs: pending is set, nothing starts.
    w.clock.set(at("2026-07-02T02:00:30Z"));
    state(
        &w,
        Some("2026-07-02T01:50:00Z"),
        Some("2026-07-01T10:00:00Z"),
        false,
    )
    .await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_none());
    assert!(state_row(&w).await.2);
    // The slot frees; the dirty flag and the cadence would allow an incremental build, but the
    // nightly one goes first.
    finish_in_flight(&w).await;
    let second = svc(&w).run_build_tick().await.unwrap().unwrap();
    assert_eq!(second.kind, BuildKind::Nightly);
    let trigger: String = sqlx::query_scalar("SELECT trigger FROM revenue.build WHERE number = 2")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(trigger, "nightly");
    assert!(!state_row(&w).await.2);
    // The nightly build is not started again for the same cron time, and dirty is cleared.
    finish_in_flight(&w).await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_none());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_nightly_cron_starts_a_nightly_build_when_idle_even_if_clean() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-02T02:00:30Z"));
    state(&w, None, Some("2026-07-02T01:00:00Z"), false).await;
    let build = svc(&w).run_build_tick().await.unwrap().unwrap();
    assert_eq!(build.kind, BuildKind::Nightly);
    // Out of the window nothing fires.
    finish_in_flight(&w).await;
    w.clock.set(at("2026-07-02T09:00:00Z"));
    assert!(svc(&w).run_build_tick().await.unwrap().is_none());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_manual_build_goes_through_the_same_path() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(
        &w,
        Some("2026-07-01T09:59:00Z"),
        Some("2026-07-01T09:59:00Z"),
        false,
    )
    .await;
    let s = svc(&w);
    let cx = w.cx(admin(&[Revenue]));
    let build = s.queue_build(&cx, QueueBuild::default()).await.unwrap();
    assert_eq!(
        (build.kind, build.status),
        (BuildKind::Manual, BuildStatus::Queued)
    );
    assert_eq!(build.data_through, Some(at("2026-07-01T09:58:00Z")));
    assert_eq!(w.starter.started().len(), 1);
    let (dirty, last, _) = state_row(&w).await;
    assert_eq!(
        dirty,
        Some(at("2026-07-01T09:59:00Z")),
        "newer than the cutoff"
    );
    assert_eq!(last, Some(at("2026-07-01T10:00:00Z")));
    // One in flight at a time: the answer is the conflict.
    let again = s.queue_build(&cx, QueueBuild::default()).await.unwrap_err();
    assert_eq!(again, RevenueError::BuildInFlight);
    assert_eq!(w.starter.started().len(), 1);
    // A manual build may be asked for a nightly one.
    finish_in_flight(&w).await;
    let nightly = s
        .queue_build(
            &cx,
            QueueBuild {
                kind: Some(BuildKind::Nightly),
            },
        )
        .await
        .unwrap();
    assert_eq!((nightly.kind, nightly.number), (BuildKind::Nightly, 2));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn queueing_a_build_needs_an_admin_and_a_runner() {
    let w = World::with_runner().await;
    let s = svc(&w);
    assert_eq!(
        s.queue_build(&w.cx(member(&[Revenue])), QueueBuild::default())
            .await
            .unwrap_err(),
        RevenueError::Forbidden
    );
    assert_eq!(
        s.queue_build(&w.cx(admin(&[])), QueueBuild::default())
            .await
            .unwrap_err(),
        RevenueError::DataClassRequired
    );
    w.test.close().await.unwrap();

    let none = World::new().await;
    none.clock.set(at("2026-07-01T10:00:00Z"));
    state(&none, Some("2026-07-01T09:59:00Z"), None, false).await;
    let s = svc(&none);
    assert_eq!(
        s.queue_build(&none.cx(admin(&[Revenue])), QueueBuild::default())
            .await
            .unwrap_err(),
        RevenueError::RunnerUnavailable
    );
    // No runner: the tick leaves the flag alone and creates nothing.
    assert!(s.run_build_tick().await.unwrap().is_none());
    assert!(state_row(&none).await.0.is_some());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.build")
        .fetch_one(none.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    none.test.close().await.unwrap();
}

#[tokio::test]
async fn the_gate_off_stops_the_tick() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(&w, Some("2026-07-01T09:59:00Z"), None, false).await;
    w.gate(false).await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_none());
    assert!(w.starter.started().is_empty());
    assert_eq!(
        svc(&w)
            .queue_build(&w.cx(admin(&[Revenue])), QueueBuild::default())
            .await
            .unwrap_err(),
        RevenueError::Disabled
    );
    w.gate(true).await;
    assert!(svc(&w).run_build_tick().await.unwrap().is_some());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn two_concurrent_manual_builds_leave_exactly_one() {
    let w = World::with_runner().await;
    let s = svc(&w);
    let cx = w.cx(admin(&[Revenue]));
    let (a, b) = tokio::join!(
        s.queue_build(&cx, QueueBuild::default()),
        s.queue_build(&cx, QueueBuild::default())
    );
    let mut results = [a, b];
    results.sort_by_key(Result::is_err);
    assert!(results[0].is_ok());
    assert_eq!(
        results[1].as_ref().unwrap_err(),
        &RevenueError::BuildInFlight
    );
    assert_eq!(w.starter.started().len(), 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_second_in_flight_insert_in_a_second_transaction_fails_on_the_index() {
    let w = World::with_runner().await;
    let insert = "INSERT INTO revenue.build (id, number, database, kind, status, trigger) VALUES (gen_random_uuid(), $1, $2, 'incremental', 'queued', 'dirty')";
    let mut first = w.test.admin().begin().await.unwrap();
    sqlx::query(insert)
        .bind(1_i64)
        .bind("revenue_b1")
        .execute(&mut *first)
        .await
        .unwrap();
    let pool = w.test.admin().clone();
    let second = tokio::spawn(async move {
        let mut tx = pool.begin().await.unwrap();
        // Blocks on the first transaction's uncommitted index entry.
        sqlx::query(insert)
            .bind(2_i64)
            .bind("revenue_b2")
            .execute(&mut *tx)
            .await
    });
    tokio::task::yield_now().await;
    first.commit().await.unwrap();
    let error = second.await.unwrap().unwrap_err();
    let db = error.as_database_error().unwrap();
    assert_eq!(db.constraint(), Some("build_one_in_flight"));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn builds_list_newest_first_with_a_limit() {
    let w = World::with_runner().await;
    let s = svc(&w);
    let cx = w.cx(admin(&[Revenue]));
    for _ in 0..3 {
        s.queue_build(&cx, QueueBuild::default()).await.unwrap();
        finish_in_flight(&w).await;
    }
    let all = s.list_builds(&cx, None).await.unwrap();
    let numbers: Vec<_> = all.items.iter().map(|b| b.number).collect();
    assert_eq!(numbers, [3, 2, 1]);
    let two = s.list_builds(&cx, Some(2)).await.unwrap();
    assert_eq!(two.items.len(), 2);
    // Reading needs only revenue:read.
    assert_eq!(
        s.list_builds(&w.cx(member(&[Revenue])), None)
            .await
            .unwrap()
            .items
            .len(),
        3
    );
    assert_eq!(
        s.list_builds(&w.cx(member(&[])), None).await.unwrap_err(),
        RevenueError::DataClassRequired
    );
    // The status sees the in-flight build.
    s.queue_build(&cx, QueueBuild::default()).await.unwrap();
    let status = s.status(&cx, None).await.unwrap();
    assert_eq!(status.in_flight_build.unwrap().number, 4);
    assert!(status.runner_configured);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_build_database_is_named_from_the_registered_raw_database() {
    let Some(w) = World::with_clickhouse_and_runner("build_db").await else {
        return;
    };
    let s = svc(&w);
    let build = s
        .queue_build(&w.cx(admin(&[Revenue])), QueueBuild::default())
        .await
        .unwrap();
    let raw = w.ch.as_ref().unwrap().raw();
    let expected = format!("{}_b{}", raw.strip_suffix("_raw").unwrap(), build.number);
    assert_eq!(w.starter.started()[0].database, expected);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn work_newer_than_the_build_cutoff_stays_pending_for_the_next_idle_tick() {
    let w = World::with_runner().await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    // One write at 09:59; nothing else happens: no other write, no nightly.
    state(&w, Some("2026-07-01T09:59:00Z"), None, false).await;
    let first = svc(&w).run_build_tick().await.unwrap().unwrap();
    assert_eq!(first.data_through, Some(at("2026-07-01T09:58:00Z")));
    let (dirty, _, _) = state_row(&w).await;
    assert!(dirty.is_some(), "the 09:59 write is not in the 09:58 build");
    // The build finishes; a later idle tick, past the cadence, starts the follow-up.
    finish_in_flight(&w).await;
    w.clock.set(at("2026-07-01T10:31:00Z"));
    let second = svc(&w)
        .run_build_tick()
        .await
        .unwrap()
        .expect("a follow-up build");
    assert_eq!(second.number, 2);
    assert_eq!(second.data_through, Some(at("2026-07-01T10:29:00Z")));
    // That build covers the write: nothing is left.
    let (dirty, _, _) = state_row(&w).await;
    assert!(dirty.is_none());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_latest_write_not_the_first_decides_what_the_cutoff_leaves_pending() {
    use wrapt_revenue_api::{CreateExclusion, RevenueConfig};
    let w = World::with_runner().await;
    w.gate(true).await;
    w.bare_source("toucan").await;
    let svc = svc(&w);
    let boss = w.cx(admin(&[Revenue]));
    let exclusion = |pattern: &str| CreateExclusion {
        source: "toucan".to_owned(),
        pattern: pattern.to_owned(),
        note: None,
    };
    // An early write, then one at 09:59, then an idle tick at 10:00.
    state(&w, None, None, false).await;
    w.clock.set(at("2026-07-01T09:00:00Z"));
    svc.create_exclusion(&boss, exclusion("%@early.example"))
        .await
        .unwrap();
    w.clock.set(at("2026-07-01T09:59:00Z"));
    svc.create_exclusion(&boss, exclusion("%@late.example"))
        .await
        .unwrap();
    w.clock.set(at("2026-07-01T10:00:00Z"));
    let build = svc.run_build_tick().await.unwrap().expect("a build");
    assert_eq!(build.data_through, Some(at("2026-07-01T09:58:00Z")));
    let (dirty, _, _) = state_row(&w).await;
    assert!(dirty.is_some(), "the 09:59 write is newer than the cutoff");
    w.test.close().await.unwrap();
}

/// Puts the import of `key` in a state: `started` while it runs, `done` when it finished.
async fn import(w: &World, key: &str, started: Option<&str>, done: Option<&str>, status: &str) {
    sqlx::query(
        "UPDATE revenue.source SET backfill_started_at = $2::timestamptz, last_backfill_at = $3::timestamptz, status = $4 WHERE key = $1",
    )
    .bind(key)
    .bind(started)
    .bind(done)
    .bind(status)
    .execute(w.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn the_first_build_waits_for_the_whole_first_import() {
    let w = World::with_runner().await;
    w.bare_source("toucan").await;
    let svc = svc(&w);
    // The import has run for ten minutes, and its rows made the data dirty.
    import(&w, "toucan", Some("2026-07-01T09:50:00Z"), None, "active").await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(&w, Some("2026-07-01T09:55:00Z"), None, false).await;
    assert!(svc.run_build_tick().await.unwrap().is_none());
    // Neither the nightly build nor a source that stopped half-way publishes half the history.
    state(&w, Some("2026-07-01T09:55:00Z"), None, true).await;
    assert!(svc.run_build_tick().await.unwrap().is_none());
    import(
        &w,
        "toucan",
        Some("2026-07-01T09:50:00Z"),
        None,
        "invalid_credentials",
    )
    .await;
    assert!(svc.run_build_tick().await.unwrap().is_none());

    // The import ends at 10:05. A build cuts its data two minutes before its start, so one that
    // starts at 10:06 would miss the import's end.
    import(&w, "toucan", None, Some("2026-07-01T10:05:00Z"), "active").await;
    state(
        &w,
        Some("2026-07-01T10:05:00Z"),
        Some("2026-07-01T09:49:00Z"),
        false,
    )
    .await;
    w.clock.set(at("2026-07-01T10:06:00Z"));
    assert!(svc.run_build_tick().await.unwrap().is_none());
    // At 10:07 it covers all of it, and it does not wait for the half hour since the last start.
    w.clock.set(at("2026-07-01T10:07:00Z"));
    let first = svc
        .run_build_tick()
        .await
        .unwrap()
        .expect("the first build");
    assert_eq!(first.data_through, Some(at("2026-07-01T10:05:00Z")));

    // It fails: the next one follows the usual rhythm, not every minute.
    finish_in_flight(&w).await;
    state(
        &w,
        Some("2026-07-01T10:07:30Z"),
        Some("2026-07-01T10:07:00Z"),
        false,
    )
    .await;
    w.clock.set(at("2026-07-01T10:12:00Z"));
    assert!(svc.run_build_tick().await.unwrap().is_none());
    w.clock.set(at("2026-07-01T10:37:00Z"));
    assert!(svc.run_build_tick().await.unwrap().is_some());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_second_account_does_not_hold_the_numbers_of_the_first() {
    let w = World::with_runner().await;
    w.bare_source("toucan").await;
    w.bare_source("quince").await;
    let svc = svc(&w);
    import(&w, "toucan", None, Some("2026-07-01T08:00:00Z"), "active").await;
    import(&w, "quince", Some("2026-07-01T09:50:00Z"), None, "active").await;
    w.clock.set(at("2026-07-01T10:00:00Z"));
    state(&w, Some("2026-07-01T09:55:00Z"), None, false).await;
    // Nothing is published yet: the first numbers wait for both.
    assert!(svc.run_build_tick().await.unwrap().is_none());
    // An account that stopped half-way does not hold the finished one for ever.
    import(
        &w,
        "quince",
        Some("2026-07-01T09:50:00Z"),
        None,
        "invalid_credentials",
    )
    .await;
    assert!(svc.run_build_tick().await.unwrap().is_some());
    // With numbers on the page, a running import holds nothing.
    reset(&w).await;
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, is_current)
         VALUES ($1, 1, 'revenue_b1', 'incremental', 'published', 'dirty', true)",
    )
    .bind(uuid::Uuid::now_v7())
    .execute(w.test.admin())
    .await
    .unwrap();
    import(&w, "quince", Some("2026-07-01T09:50:00Z"), None, "active").await;
    state(&w, Some("2026-07-01T09:55:00Z"), None, false).await;
    assert!(svc.run_build_tick().await.unwrap().is_some());
    w.test.close().await.unwrap();
}
