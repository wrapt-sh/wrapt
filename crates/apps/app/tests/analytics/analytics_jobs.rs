//! The analytics maintenance jobs (DT3a A4, plan D11): daily salts per property time zone with a
//! manual clock, idempotence and the 48-hour deletion; the trailing seven-day peak rate from
//! ClickHouse. Needs `WRAPT_TEST_DATABASE_URL`; the peak test also needs
//! `WRAPT_TEST_CLICKHOUSE_*` (it skips without them and fails under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{TestApp, build_on, config, grant_platform_roles, load_fixture_people};
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics_api::{CreateProperty, PropertyKind};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_testkit::TestDb;

fn deps(t: &TestApp, clickhouse: Option<ClickHouse>) -> AnalyticsDeps {
    let p = &t.app.platform;
    AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse,
        archive: None,
        jobs: wrapt_jobs::LateJobs::new(),
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

async fn property(t: &TestApp, slug: &str, tz: &str) -> u16 {
    let service = wrapt_analytics::service(deps(t, None));
    let cx = Ctx::system("jobs-test", t.clock.clone());
    service
        .create(
            &cx,
            CreateProperty {
                slug: slug.into(),
                name: format!("Fictional {slug}"),
                kind: PropertyKind::Web,
                namespace: None,
                timezone: Some(tz.into()),
                cookie_domain: None,
                hosts: vec![],
                internal_networks: vec![],
                write_key_label: None,
            },
        )
        .await
        .unwrap()
        .property
        .id
}

async fn days(t: &TestApp, id: u16) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT day::text FROM analytics.daily_salt WHERE property_id = $1 ORDER BY day",
    )
    .bind(i16::try_from(id).unwrap())
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

async fn world() -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    t
}

#[tokio::test]
async fn the_salts_job_deletes_annotation_replay_rows_older_than_a_day() {
    let t = world().await;
    t.clock.set(at("2026-03-10T03:00:00Z"));
    let cx = Ctx::system("jobs-test", t.clock.clone());
    for (key, created) in [
        ("old", "2026-03-09T02:00:00Z"),
        ("recent", "2026-03-09T04:00:00Z"),
    ] {
        sqlx::query(
            "INSERT INTO analytics.tool_request \
             (actor_key, idempotency_key, tool, request_hash, result, created_at) \
             VALUES ('TH-1:u', $1, 'product.create_annotation', 'h', '{}', $2::timestamptz)",
        )
        .bind(key)
        .bind(created)
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    wrapt_analytics::ensure_salts(&deps(&t, None), &cx)
        .await
        .unwrap();
    let left: Vec<String> =
        sqlx::query_scalar("SELECT idempotency_key FROM analytics.tool_request")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(left, ["recent"]);
}

#[tokio::test]
async fn salts_cover_each_local_today_and_tomorrow_idempotently_and_expire_after_48_hours() {
    let t = world().await;
    // 03:00 UTC on 10 March: it is already the 10th in Berlin and still the 9th in Los Angeles.
    t.clock.set(at("2026-03-10T03:00:00Z"));
    let berlin = property(&t, "berlin", "Europe/Berlin").await;
    let la = property(&t, "la", "America/Los_Angeles").await;
    let cx = Ctx::system("jobs-test", t.clock.clone());
    let d = deps(&t, None);

    // Creating a property creates its salts; the job then has nothing to add.
    assert_eq!(days(&t, berlin).await, ["2026-03-10", "2026-03-11"]);
    assert_eq!(days(&t, la).await, ["2026-03-09", "2026-03-10"]);
    let done = wrapt_analytics::ensure_salts(&d, &cx).await.unwrap();
    assert_eq!((done.created, done.deleted), (0, 0));
    // The job creates what is missing (a day rolled over, or salts were lost).
    sqlx::query("DELETE FROM analytics.daily_salt")
        .execute(t.test.admin())
        .await
        .unwrap();
    let done = wrapt_analytics::ensure_salts(&d, &cx).await.unwrap();
    assert_eq!((done.created, done.deleted), (4, 0));
    assert_eq!(days(&t, berlin).await, ["2026-03-10", "2026-03-11"]);
    assert_eq!(days(&t, la).await, ["2026-03-09", "2026-03-10"]);
    let before: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT salt FROM analytics.daily_salt ORDER BY property_id, day")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert!(before.iter().all(|s| s.len() == 16));
    assert_ne!(before[0], before[1], "salts differ");

    // Idempotent: nothing is created or changed.
    let done = wrapt_analytics::ensure_salts(&d, &cx).await.unwrap();
    assert_eq!((done.created, done.deleted), (0, 0));
    let again: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT salt FROM analytics.daily_salt ORDER BY property_id, day")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(before, again);

    // Old Berlin salts: 7 March ended 52 hours ago, 8 March ended 28 hours ago.
    for day in ["2026-03-07", "2026-03-08"] {
        sqlx::query(
            "INSERT INTO analytics.daily_salt (property_id, day, salt, created_at)
             VALUES ($1, $2::text::date, $3, now())",
        )
        .bind(i16::try_from(berlin).unwrap())
        .bind(day)
        .bind(vec![7u8; 16])
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    wrapt_analytics::ensure_salts(&d, &cx).await.unwrap();
    assert_eq!(
        days(&t, berlin).await,
        ["2026-03-08", "2026-03-10", "2026-03-11"],
        "the 7th is gone, the 8th stays until 48 hours after its end"
    );

    // 22:59 UTC on the 10th: 8 March (ended 8 March 23:00 UTC) ended 47h59m ago: kept.
    t.clock.set(at("2026-03-10T22:59:00Z"));
    wrapt_analytics::ensure_salts(&d, &cx).await.unwrap();
    assert!(days(&t, berlin).await.contains(&"2026-03-08".to_owned()));
    // 23:00 UTC: 48 hours.
    t.clock.set(at("2026-03-10T23:00:00Z"));
    wrapt_analytics::ensure_salts(&d, &cx).await.unwrap();
    let after = days(&t, berlin).await;
    assert!(!after.contains(&"2026-03-08".to_owned()), "{after:?}");
    assert!(after.contains(&"2026-03-11".to_owned()) && after.contains(&"2026-03-12".to_owned()));
}

#[tokio::test]
async fn without_clickhouse_the_peak_job_does_nothing() {
    let t = world().await;
    property(&t, "shop", "UTC").await;
    let cx = Ctx::system("jobs-test", t.clock.clone());
    assert_eq!(
        wrapt_analytics::compute_peak_rates(&deps(&t, None), &cx)
            .await
            .unwrap(),
        0
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics.peak_rate")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn the_peak_rate_is_the_busiest_minute_of_the_last_seven_days_per_second() {
    let Some(ch) = TestClickHouse::require("analytics_peak") else {
        return;
    };
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "experiments",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
    ]);
    let handle = ch.handle(dbs.clone());
    let test = TestDb::new().await.unwrap();
    // The rows are seeded relative to the real now (ClickHouse's own clock), so the manual clock
    // starts there.
    let clock = wrapt_testkit::manual_clock();
    clock.set(wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock));
    let dyn_clock: std::sync::Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = Box::pin(build_with(
        config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clickhouse: Some(handle),
            clock: Some(dyn_clock),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let handle = app.platform.clickhouse.clone().unwrap();
    for spec in &app.clickhouse_schemas {
        run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    let t = TestApp { test, app, clock };
    let busy = property(&t, "busy", "UTC").await;
    let quiet = property(&t, "quiet", "UTC").await;
    let silent = property(&t, "silent", "UTC").await;
    let db = dbs.get("analytics").unwrap().to_owned();
    // `rows` events of property `id`, spread over the minute that starts `days` days ago.
    for (id, days, rows) in [
        (busy, 2, 120),
        (busy, 3, 30),
        (busy, 9, 6000), // outside the window
        (quiet, 1, 60),
    ] {
        handle
            .execute(&format!(
                "INSERT INTO `{db}`.events (uuid, property_id, event, timestamp, received_at) \
                 WITH toStartOfMinute(now64(3) - INTERVAL {days} DAY) AS m \
                 SELECT generateUUIDv4(), {id}, 'e', m + toIntervalMillisecond(number), \
                 m + toIntervalMillisecond(number) FROM numbers({rows})"
            ))
            .await
            .unwrap();
    }
    let cx = Ctx::system("jobs-test", t.clock.clone());
    let d = deps(&t, Some(handle.clone()));
    assert_eq!(
        wrapt_analytics::compute_peak_rates(&d, &cx).await.unwrap(),
        2
    );
    // Twice: an upsert.
    assert_eq!(
        wrapt_analytics::compute_peak_rates(&d, &cx).await.unwrap(),
        2
    );
    let rows: Vec<(i16, f64)> = sqlx::query_as(
        "SELECT property_id, events_per_second FROM analytics.peak_rate ORDER BY property_id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let id = |p: u16| i16::try_from(p).unwrap();
    assert_eq!(rows, [(id(busy), 2.0), (id(quiet), 1.0)]);
    assert!(!rows.iter().any(|(p, _)| *p == id(silent)));
}
