//! The analytics maintenance jobs (DT3b B4; plan DT3 D16, D22): the daily duplicate
//! rate, the nightly `OPTIMIZE` of this and last week, the weekly override compaction and the
//! weekly PII scan.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*` (each
//! test skips without them and fails under `CI`). Time is a manual clock; ClickHouse keeps its own
//! `_inserted_at` (the real time), so the compaction tests put the manual clock 45 days after it.
//! Every id, address and number is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::analytics_world::{World, event as base_event, ms, world};
use uuid::Uuid;
use wrapt_analytics::{
    IdentityDeps, optimize_statements, run_compaction, run_dedupe, run_identity, run_optimize,
    run_pii_scan,
};
use wrapt_analytics_ingest::ids::{person_id_for_anonymous, person_id_for_user};
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_core::{Ctx, Timestamp};

const NS: &str = "acme.example";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

struct Fx {
    w: World,
    cx: Ctx,
    web: u16,
    app: u16,
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).unwrap().to_string()
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world(name).await?;
        let cx = Ctx::system("maintenance-test", w.t.clock.clone());
        let mut ids = Vec::new();
        for (slug, label) in [("acme-web", "Acme web"), ("acme-app", "Acme app")] {
            let id: i16 = sqlx::query_scalar(
                "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
                 VALUES ($1, $2, 'web', 'acme.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01') RETURNING id",
            )
            .bind(slug)
            .bind(label)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
            ids.push(u16::try_from(id).unwrap());
        }
        Some(Self {
            w,
            cx,
            web: ids[0],
            app: ids[1],
        })
    }

    fn deps(&self) -> wrapt_analytics::AnalyticsDeps {
        self.w.deps_with(self.w.handle.clone())
    }

    fn identity_deps(&self) -> IdentityDeps {
        let p = &self.w.t.app.platform;
        IdentityDeps {
            base: self.deps(),
            events: p.events.clone(),
            privacy: Some(Arc::new(p.privacy.clone())),
            email_pepper: None,
        }
    }

    fn pg(&self) -> &sqlx::PgPool {
        self.w.t.test.admin()
    }

    async fn ch<T>(&self, sql: &str) -> Vec<T>
    where
        T: for<'a> clickhouse::Row<Value<'a> = T> + serde::de::DeserializeOwned + 'static,
    {
        self.w
            .handle
            .client()
            .query_raw(&sql.replace("{db}", &self.w.db))
            .fetch_all::<T>()
            .await
            .unwrap()
    }

    async fn exec(&self, sql: &str) {
        self.w
            .handle
            .execute(&sql.replace("{db}", &self.w.db))
            .await
            .unwrap();
    }

    async fn count(&self, sql: &str) -> u64 {
        self.w.ch_u64(sql).await
    }

    /// An event of the web property at `at_ms`.
    fn ev(&self, n: u128, event: &str, anon: &str, user: &str, at_ms: i64) -> EventRow {
        let mut e = base_event(n, self.web, n, &iso(at_ms), 1);
        e.event = event.into();
        e.anonymous_id = anon.into();
        e.user_id = user.into();
        e.timestamp = at_ms;
        e.received_at = at_ms;
        e.session_id = format!("s-{n}");
        e.person_id = if user.is_empty() {
            person_id_for_anonymous(NS, anon)
        } else {
            person_id_for_user(NS, user)
        };
        e
    }

    /// Puts the manual clock `days` after ClickHouse's own clock (so a row inserted now has an
    /// `_inserted_at` that old), moved on to a Wednesday noon when `wednesday` (the quiet-period
    /// cutoff is then a Monday noon, 30 days earlier).
    async fn clock_after_ch(&self, days: i64, wednesday: bool) -> i64 {
        let now: Vec<i64> = self
            .ch("SELECT toInt64(toUnixTimestamp64Milli(now64(3)))")
            .await;
        let mut at = now[0] + days * DAY_MS;
        if wednesday {
            let zoned = jiff::Timestamp::from_millisecond(at)
                .unwrap()
                .to_zoned(jiff::tz::TimeZone::UTC);
            let forward = i64::from(jiff::civil::Weekday::Wednesday.since(zoned.date().weekday()));
            let day = zoned
                .date()
                .at(12, 0, 0, 0)
                .to_zoned(jiff::tz::TimeZone::UTC)
                .unwrap();
            at = day.timestamp().as_millisecond() + forward * DAY_MS;
        }
        self.w.t.clock.set(Timestamp::from_jiff(
            jiff::Timestamp::from_millisecond(at).unwrap(),
        ));
        at
    }

    /// Whether the override dictionary has the anonymous person of `anon` as a key.
    async fn dict_has(&self, anon: &str) -> bool {
        let x = person_id_for_anonymous(NS, anon);
        let has: Vec<u8> = self
            .ch(&format!(
                "SELECT dictHas('{{db}}.person_overrides_dict', tuple(toUUID('{x}')))"
            ))
            .await;
        has[0] == 1
    }

    async fn reload(&self) {
        self.exec("SYSTEM RELOAD DICTIONARY `{db}`.person_overrides_dict")
            .await;
    }

    async fn session(&self, key: &str, person: Uuid, anon: &str, at_ms: i64) {
        self.exec(&format!(
            "INSERT INTO `{{db}}`.sessions
               (property_id, namespace, session_key, key_date, person_id, anonymous_id, start, `end`, version, is_deleted)
             VALUES ({p}, '{NS}', '{key}', toDate(fromUnixTimestamp64Milli({at_ms}, 'UTC')), '{person}', '{anon}',
                     fromUnixTimestamp64Milli({at_ms}, 'UTC'), fromUnixTimestamp64Milli({end}, 'UTC'), 1, 0)",
            p = self.web,
            end = at_ms + 60_000,
        ))
        .await;
    }

    async fn exposure(&self, n: u128, person: Uuid, anon: &str, at_ms: i64) {
        self.exec(&format!(
            "INSERT INTO `{{db}}`.experiment_exposures
               (namespace, property_id, experiment_key, person_id, unit_type, unit_id, timestamp, uuid)
             VALUES ('{NS}', {p}, 'pricing-page', '{person}', 'visitor', '{anon}',
                     fromUnixTimestamp64Milli({at_ms}, 'UTC'), '{id}')",
            p = self.web,
            id = support::analytics_world::uuid(n),
        ))
        .await;
    }

    /// The canonical person of every event, through the override dictionary.
    async fn canonical_events(&self) -> Vec<(String, String)> {
        self.ch(
            "SELECT toString(uuid), toString(dictGetOrDefault('{db}.person_overrides_dict', 'person_id', tuple(person_id), person_id))
               FROM `{db}`.events ORDER BY uuid LIMIT 1 BY uuid",
        )
        .await
    }

    async fn canonical_sessions(&self) -> Vec<(String, String)> {
        self.ch(
            "SELECT session_key, toString(dictGetOrDefault('{db}.person_overrides_dict', 'person_id', tuple(person_id), person_id))
               FROM `{db}`.sessions FINAL WHERE is_deleted = 0 ORDER BY session_key",
        )
        .await
    }

    async fn canonical_exposures(&self) -> Vec<(String, String)> {
        self.ch(
            "SELECT toString(uuid), toString(dictGetOrDefault('{db}.person_overrides_dict', 'person_id', tuple(person_id), person_id))
               FROM `{db}`.experiment_exposures FINAL ORDER BY uuid",
        )
        .await
    }

    async fn compacted(&self, anon: &str) -> bool {
        sqlx::query_scalar::<_, bool>(
            "SELECT compacted_at IS NOT NULL FROM analytics.identity_link WHERE namespace = $1 AND anonymous_id = $2",
        )
        .bind(NS)
        .bind(anon)
        .fetch_one(self.pg())
        .await
        .unwrap()
    }

    async fn raw_events_of(&self, person: Uuid) -> u64 {
        self.count(&format!(
            "SELECT count() FROM `{{db}}`.events WHERE person_id = '{person}'"
        ))
        .await
    }
}

// -- dedupe rate -------------------------------------------------------------------------------

#[tokio::test]
async fn the_dedupe_rate_of_d_minus_1_is_stored_per_property_and_flagged_above_a_tenth_of_a_percent()
 {
    let Some(fx) = Fx::new("maint_dedupe").await else {
        return;
    };
    // The manual clock is 2026-10-27T10:00:00Z: D-1 is 2026-10-26.
    let day = ms("2026-10-26T12:00:00Z");
    let mut rows = Vec::new();
    // Web: 2000 distinct events and 10 repeats (0.5 %).
    for n in 1..=2000u128 {
        rows.push(fx.ev(n, "$pageview", "v", "", day + i64::try_from(n).unwrap()));
    }
    // App: 3000 distinct events and one repeat (0.033 %).
    for n in 1..=3000u128 {
        let mut e = fx.ev(
            10_000 + n,
            "$pageview",
            "w",
            "",
            day + i64::try_from(n).unwrap(),
        );
        e.property_id = fx.app;
        rows.push(e);
    }
    // Other days do not count.
    rows.push(fx.ev(20_001, "$pageview", "v", "", ms("2026-10-25T23:59:59Z")));
    rows.push(fx.ev(20_002, "$pageview", "v", "", ms("2026-10-27T00:00:00Z")));
    fx.w.ch_events(&rows).await;
    let repeats: Vec<EventRow> = (1..=10u128)
        .map(|n| fx.ev(n, "$pageview", "v", "", day + i64::try_from(n).unwrap()))
        .collect();
    fx.w.ch_events(&repeats).await;
    let mut one = fx.ev(10_001, "$pageview", "w", "", day + 1);
    one.property_id = fx.app;
    fx.w.ch_events(&[one]).await;

    let report = run_dedupe(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(report.day, "2026-10-26");
    let by: Vec<(u16, u64, u64, u64)> = report
        .rows
        .iter()
        .map(|r| (r.property_id, r.total, r.unique, r.duplicates))
        .collect();
    assert_eq!(by, [(fx.web, 2010, 2000, 10), (fx.app, 3001, 3000, 1)]);
    // Only the web property is above 0.1 %.
    assert_eq!(report.flagged.len(), 1);
    assert_eq!(report.flagged[0].0, fx.web);
    assert!((report.flagged[0].1 - 10.0 / 2010.0).abs() < 1e-9);

    let stored: Vec<(i16, String, i64, i64, i64, f64)> = sqlx::query_as(
        "SELECT property_id, day::text, total_rows, unique_rows, duplicate_rows, rate
           FROM analytics.dedupe_rate ORDER BY property_id",
    )
    .fetch_all(fx.pg())
    .await
    .unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(
        (stored[0].1.as_str(), stored[0].2, stored[0].3, stored[0].4),
        ("2026-10-26", 2010, 2000, 10)
    );

    // A second run the same day is an upsert, not a second row.
    run_dedupe(&fx.deps(), &fx.cx).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics.dedupe_rate")
        .fetch_one(fx.pg())
        .await
        .unwrap();
    assert_eq!(rows, 2);
    fx.w.cleanup().await;
}

// -- optimise ----------------------------------------------------------------------------------

#[tokio::test]
async fn optimise_targets_this_and_last_week_only() {
    let Some(fx) = Fx::new("maint_optimize").await else {
        return;
    };
    // 2026-10-27 is a Tuesday: this week is 2026-10-26, last week 2026-10-19.
    let now: Timestamp = "2026-10-27T10:00:00Z".parse().unwrap();
    assert_eq!(
        optimize_statements("analytics", now),
        [
            "OPTIMIZE TABLE `analytics`.events PARTITION '2026-10-19' FINAL",
            "OPTIMIZE TABLE `analytics`.events PARTITION '2026-10-26' FINAL",
        ]
    );

    // A repeated row in each of: this week, last week and an older week.
    let times = [
        ms("2026-10-27T08:00:00Z"),
        ms("2026-10-20T08:00:00Z"),
        ms("2026-09-08T08:00:00Z"),
    ];
    for (n, at) in times.iter().enumerate() {
        let row = fx.ev(n as u128 + 1, "$pageview", "v", "", *at);
        fx.w.ch_events(std::slice::from_ref(&row)).await;
        fx.w.ch_events(std::slice::from_ref(&row)).await;
    }
    let partition_rows = |week: &'static str| {
        format!("SELECT count() FROM `{{db}}`.events WHERE toMonday(timestamp) = toDate('{week}')")
    };
    assert_eq!(fx.count(&partition_rows("2026-10-26")).await, 2);

    let ran = run_optimize(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(ran.len(), 2);
    assert!(ran.iter().all(|s| s.contains(&fx.w.db)));
    assert_eq!(fx.count(&partition_rows("2026-10-26")).await, 1);
    assert_eq!(fx.count(&partition_rows("2026-10-19")).await, 1);
    // The older week was not optimised: its repeat is still there.
    assert_eq!(fx.count(&partition_rows("2026-09-07")).await, 2);
    fx.w.cleanup().await;
}

// -- compaction --------------------------------------------------------------------

/// The scenario every compaction test starts from. Times are relative to the manual clock `now`
/// (a Wednesday noon), so the quiet-period cutoff is the Monday noon 30 days before it.
struct Scenario {
    now: i64,
    cutoff: i64,
}

impl Scenario {
    fn at(&self, days_before_now: i64) -> i64 {
        self.now - days_before_now * DAY_MS
    }
}

async fn scenario(fx: &Fx) -> Scenario {
    let now = fx.clock_after_ch(45, true).await;
    let s = Scenario {
        now,
        cutoff: now - 30 * DAY_MS,
    };
    // Compactable: x1 and x2 identify as u1, x3 as u2; histories in two sealed weeks. Persons of
    // other visitors share the same partitions.
    let mut rows = vec![
        fx.ev(1, "$pageview", "x1", "", s.at(70)),
        fx.ev(2, "$pageview", "x1", "", s.at(85)),
        fx.ev(3, "$identify", "x1", "u1", s.at(69)),
        fx.ev(4, "$pageview", "x2", "", s.at(70)),
        fx.ev(5, "$identify", "x2", "u1", s.at(69)),
        fx.ev(6, "$pageview", "x3", "", s.at(85)),
        fx.ev(7, "$identify", "x3", "u2", s.at(84)),
        fx.ev(8, "$pageview", "bystander", "", s.at(70)),
        fx.ev(9, "$pageview", "bystander", "", s.at(85)),
    ];
    // Kept: x4 has an event 5 days ago, x5 an exposure, x6 a session 3 days ago.
    rows.extend([
        fx.ev(10, "$pageview", "x4", "", s.at(70)),
        fx.ev(11, "$pageview", "x4", "", s.at(5)),
        fx.ev(12, "$identify", "x4", "u3", s.at(69)),
        fx.ev(13, "$pageview", "x5", "", s.at(70)),
        fx.ev(14, "$identify", "x5", "u4", s.at(69)),
        fx.ev(15, "$pageview", "x6", "", s.at(70)),
        fx.ev(16, "$identify", "x6", "u5", s.at(69)),
        // Waits: its newest event is one hour before the cutoff, in a week that ends after it.
        fx.ev(17, "$pageview", "x7", "", s.cutoff - 3_600_000),
        fx.ev(18, "$identify", "x7", "u6", s.cutoff - 3_000_000),
        // A link younger than 30 days is not looked at.
        fx.ev(19, "$pageview", "x8", "", s.at(10)),
        fx.ev(20, "$identify", "x8", "u7", s.at(9)),
    ]);
    fx.w.ch_events(&rows).await;
    for (key, anon, days) in [("sx1", "x1", 70), ("sx2", "x2", 70), ("sx3", "x3", 85)] {
        fx.session(key, person_id_for_anonymous(NS, anon), anon, s.at(days))
            .await;
    }
    fx.session("sx6", person_id_for_anonymous(NS, "x6"), "x6", s.at(3))
        .await;
    fx.exposure(30, person_id_for_anonymous(NS, "x5"), "x5", s.at(70))
        .await;
    let report = run_identity(&fx.identity_deps(), &fx.cx).await.unwrap();
    assert_eq!(report.links_written, 8);
    fx.reload().await;
    s
}

#[tokio::test]
async fn compaction_keeps_the_canonical_identity_of_events_sessions_and_exposures() {
    let Some(fx) = Fx::new("maint_compaction").await else {
        return;
    };
    let _s = scenario(&fx).await;
    let events_before = fx.canonical_events().await;
    let sessions_before = fx.canonical_sessions().await;
    let exposures_before = fx.canonical_exposures().await;
    let total = fx.count("SELECT count() FROM `{db}`.events").await;
    assert_eq!(events_before.len(), 20);
    // Before: the anonymous history resolves to its user.
    let u1 = person_id_for_user(NS, "u1").to_string();
    assert!(events_before.iter().filter(|(_, p)| *p == u1).count() >= 5);

    let report = run_compaction(&fx.deps(), &fx.cx).await.unwrap();
    // x1, x2, x3 compact; x4 (recent event), x5 (exposure), x6 (recent session) stay; x7 waits
    // for its week to be sealed; x8's link is too young to be a candidate.
    assert_eq!(report.candidates, 7);
    assert_eq!(report.kept, 3);
    assert_eq!(report.deferred, 1);
    assert_eq!(report.compacted, 3);
    assert_eq!(report.partitions, 2);

    for (anon, done) in [
        ("x1", true),
        ("x2", true),
        ("x3", true),
        ("x4", false),
        ("x5", false),
        ("x6", false),
        ("x7", false),
        ("x8", false),
    ] {
        assert_eq!(fx.compacted(anon).await, done, "{anon}");
    }
    // The history of a compacted id now carries the user.
    for anon in ["x1", "x2", "x3"] {
        assert_eq!(
            fx.raw_events_of(person_id_for_anonymous(NS, anon)).await,
            0,
            "{anon}"
        );
    }
    // Kept ids still carry their anonymous person.
    for anon in ["x4", "x5", "x6", "x7", "x8"] {
        assert!(
            fx.raw_events_of(person_id_for_anonymous(NS, anon)).await > 0,
            "{anon}"
        );
    }
    // Nothing was lost or changed but the person id; the staging tables are gone.
    assert_eq!(fx.count("SELECT count() FROM `{db}`.events").await, total);
    assert_eq!(
        fx.count("SELECT count() FROM system.tables WHERE database = '{db}' AND name LIKE 'events_compact_%'")
            .await,
        0
    );
    assert_eq!(
        fx.count("SELECT count() FROM `{db}`.events WHERE user_id = '' AND person_id = toUUID('00000000-0000-0000-0000-000000000000')")
            .await,
        0
    );

    // The tombstones reach the dictionary: the compacted ids resolve to themselves, and every
    // event, session and exposure keeps its canonical person.
    fx.reload().await;
    assert_eq!(fx.canonical_events().await, events_before);
    assert_eq!(fx.canonical_sessions().await, sessions_before);
    assert_eq!(fx.canonical_exposures().await, exposures_before);
    let x1 = person_id_for_anonymous(NS, "x1");
    let resolved: Vec<String> = fx
        .ch(&format!(
            "SELECT toString(dictGetOrDefault('{{db}}.person_overrides_dict', 'person_id', tuple(toUUID('{x1}')), toUUID('{x1}')))"
        ))
        .await;
    assert_eq!(resolved, [x1.to_string()]);
    // The retired keys leave the dictionary and the table (ADR-0062 "drops those overrides"): a
    // self-mapping would still be a key, so ask `dictHas`. Kept ids keep their override.
    for anon in ["x1", "x2", "x3"] {
        assert!(!fx.dict_has(anon).await, "{anon} is still a dictionary key");
        assert_eq!(
            fx.count(&format!(
                "SELECT count() FROM `{{db}}`.person_overrides WHERE old_person_id = toUUID('{}')",
                person_id_for_anonymous(NS, anon)
            ))
            .await,
            0,
            "{anon}"
        );
    }
    for anon in ["x4", "x5", "x6"] {
        assert!(fx.dict_has(anon).await, "{anon} lost its override");
    }
    // The sessions of a compacted id were rewritten to the user (a newer version).
    let raw_sessions: Vec<(String, String)> = fx
        .ch("SELECT session_key, toString(person_id) FROM `{db}`.sessions FINAL WHERE is_deleted = 0 ORDER BY session_key")
        .await;
    assert_eq!(raw_sessions[0], ("sx1".to_owned(), u1.clone()));
    assert_eq!(
        raw_sessions[3],
        (
            "sx6".to_owned(),
            person_id_for_anonymous(NS, "x6").to_string()
        )
    );

    // A re-run is idempotent: the kept ones are still kept, nothing else happens.
    let again = run_compaction(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!((again.compacted, again.partitions), (0, 0));
    assert_eq!(again.kept, 3);
    fx.reload().await;
    assert_eq!(fx.canonical_events().await, events_before);
    assert_eq!(fx.canonical_sessions().await, sessions_before);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_compacted_anonymous_id_that_comes_back_gets_its_override_after_the_next_identity_run() {
    let Some(fx) = Fx::new("maint_compaction_return").await else {
        return;
    };
    let s = scenario(&fx).await;
    run_compaction(&fx.deps(), &fx.cx).await.unwrap();
    assert!(fx.compacted("x1").await);
    let x1 = person_id_for_anonymous(NS, "x1");
    let u1 = person_id_for_user(NS, "u1");
    let tombstone: i64 = sqlx::query_scalar("SELECT last_value FROM analytics.identity_seq")
        .fetch_one(fx.pg())
        .await
        .unwrap();

    // The device kept its cookie: x1 identifies as u1 again.
    fx.w.ch_events(&[fx.ev(40, "$identify", "x1", "u1", s.at(1))])
        .await;
    // (The two-minute overlap of the cursor reads the seeded identifies again, so the other
    // compacted ids come back in this run too; only x1 is asserted.)
    let report = run_identity(&fx.identity_deps(), &fx.cx).await.unwrap();
    assert!(report.links_written >= 1);
    assert!(!fx.compacted("x1").await);
    let seq: i64 = sqlx::query_scalar(
        "SELECT seq FROM analytics.identity_link WHERE namespace = $1 AND anonymous_id = 'x1'",
    )
    .bind(NS)
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert!(seq > tombstone);
    fx.reload().await;
    let resolved: Vec<String> = fx
        .ch(&format!(
            "SELECT toString(dictGetOrDefault('{{db}}.person_overrides_dict', 'person_id', tuple(toUUID('{x1}')), toUUID('{x1}')))"
        ))
        .await;
    assert_eq!(resolved, [u1.to_string()]);
    assert!(fx.dict_has("x1").await, "a revived id is a key again");
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_recent_insert_keeps_the_override_even_when_the_event_time_is_old() {
    let Some(fx) = Fx::new("maint_compaction_inserted").await else {
        return;
    };
    // The rows are inserted now; the clock is only ten days later, so `_inserted_at` is inside
    // the 30 days although every timestamp is months old (a late replay).
    let now = fx.clock_after_ch(10, false).await;
    fx.w.ch_events(&[
        fx.ev(1, "$pageview", "x1", "", now - 100 * DAY_MS),
        fx.ev(2, "$identify", "x1", "u1", now - 99 * DAY_MS),
    ])
    .await;
    run_identity(&fx.identity_deps(), &fx.cx).await.unwrap();
    let report = run_compaction(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(
        (report.candidates, report.kept, report.compacted),
        (1, 1, 0)
    );
    assert!(!fx.compacted("x1").await);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_failing_clickhouse_leaves_the_links_and_the_events_alone() {
    let Some(fx) = Fx::new("maint_compaction_down").await else {
        return;
    };
    let s = scenario(&fx).await;
    let events_before = fx.canonical_events().await;
    let down = fx.w.deps_with(fx.w.down());
    assert!(run_compaction(&down, &fx.cx).await.is_err());
    assert!(!fx.compacted("x1").await);
    assert_eq!(fx.canonical_events().await, events_before);

    // A staging table left by a crashed run is replaced, not an obstacle.
    fx.exec("CREATE TABLE `{db}`.`events_compact_20260713` (x UInt8) ENGINE = Memory")
        .await;
    let week = jiff::Timestamp::from_millisecond(s.at(70))
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    let monday = week
        .checked_sub(jiff::ToSpan::days(i32::from(
            week.weekday().since(jiff::civil::Weekday::Monday),
        )))
        .unwrap()
        .to_string()
        .replace('-', "");
    fx.exec(&format!(
        "CREATE TABLE `{{db}}`.`events_compact_{monday}` (x UInt8) ENGINE = Memory"
    ))
    .await;
    let report = run_compaction(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(report.compacted, 3);
    fx.exec("DROP TABLE IF EXISTS `{db}`.`events_compact_20260713`")
        .await;
    fx.w.cleanup().await;
}

// -- PII scan ----------------------------------------------------------------------------------

#[tokio::test]
async fn the_pii_scan_reports_seeded_hits_per_property_and_changes_nothing() {
    let Some(fx) = Fx::new("maint_pii_scan").await else {
        return;
    };
    let at = ms("2026-10-25T12:00:00Z");
    let mut dirty = fx.ev(1, "$pageview", "v", "", at);
    dirty.path = "/profile/jane.doe@mail.example".into();
    let mut card = fx.ev(2, "signup", "v", "", at + 1);
    card.properties = r#"{"note":"card 4111 1111 1111 1111","plan":"team"}"#.into();
    let mut ip = fx.ev(3, "$pageview", "v", "", at + 2);
    ip.referrer = "https://relay.example/?from=192.0.2.44".into();
    let clean = fx.ev(4, "$pageview", "v", "", at + 3);
    let mut other = fx.ev(5, "$pageview", "w", "", at + 4);
    other.property_id = fx.app;
    // Older than seven days: not sampled.
    let mut old = fx.ev(6, "$pageview", "v", "", ms("2026-10-01T12:00:00Z"));
    old.path = "/profile/old.person@mail.example".into();
    fx.w.ch_events(&[dirty, card, ip, clean, other, old]).await;
    let before: Vec<(String, String)> = fx
        .ch("SELECT toString(uuid), concat(path, referrer, toString(properties)) FROM `{db}`.events ORDER BY uuid")
        .await;

    let found = run_pii_scan(&fx.deps(), &fx.cx).await.unwrap();
    assert_eq!(found.len(), 2);
    let web = &found[0];
    assert_eq!((web.property_id, web.sampled), (fx.web, 4));
    assert_eq!(web.hits.get("email"), Some(&1));
    assert_eq!(web.hits.get("card"), Some(&1));
    assert_eq!(web.hits.get("ip"), Some(&1));
    let app = &found[1];
    assert_eq!((app.property_id, app.sampled), (fx.app, 1));
    assert!(app.hits.is_empty());

    let after: Vec<(String, String)> = fx
        .ch("SELECT toString(uuid), concat(path, referrer, toString(properties)) FROM `{db}`.events ORDER BY uuid")
        .await;
    assert_eq!(before, after);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_plain_pageview_of_a_compacted_anonymous_id_gets_its_override_back() {
    let Some(fx) = Fx::new("maint_compaction_pageview").await else {
        return;
    };
    let now = fx.clock_after_ch(45, true).await;
    // u1 exists through an old identify of another device.
    fx.w.ch_events(&[fx.ev(1, "$identify", "z1", "u1", now - 70 * DAY_MS)])
        .await;
    run_identity(&fx.identity_deps(), &fx.cx).await.unwrap();
    let u1 = person_id_for_user(NS, "u1");
    // y1 was linked to u1 and compacted a while ago: the link is marked, its override is gone.
    sqlx::query(
        "INSERT INTO analytics.identity_link (namespace, anonymous_id, person_id, source, seq, first_seen, compacted_at)
         VALUES ($1, 'y1', $2, 'identify', nextval('analytics.identity_seq'), now() - interval '90 days', now() - interval '10 days')",
    )
    .bind(NS)
    .bind(u1)
    .execute(fx.pg())
    .await
    .unwrap();
    let before: i64 = sqlx::query_scalar("SELECT last_value FROM analytics.identity_seq")
        .fetch_one(fx.pg())
        .await
        .unwrap();

    // The device kept its cookie: a plain pageview with the anonymous id only.
    fx.w.ch_events(&[fx.ev(2, "$pageview", "y1", "", now - DAY_MS)])
        .await;
    let report = run_identity(&fx.identity_deps(), &fx.cx).await.unwrap();
    assert_eq!(report.revived, 1);
    assert!(!fx.compacted("y1").await);
    let seq: i64 = sqlx::query_scalar(
        "SELECT seq FROM analytics.identity_link WHERE namespace = $1 AND anonymous_id = 'y1'",
    )
    .bind(NS)
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert!(seq > before);
    fx.reload().await;
    let y1 = person_id_for_anonymous(NS, "y1");
    let resolved: Vec<String> = fx
        .ch(&format!(
            "SELECT toString(dictGetOrDefault('{{db}}.person_overrides_dict', 'person_id', tuple(toUUID('{y1}')), toUUID('{y1}')))"
        ))
        .await;
    assert_eq!(resolved, [u1.to_string()]);

    // An erased visitor is never revived.
    sqlx::query(
        "INSERT INTO analytics.identity_link (namespace, anonymous_id, person_id, source, seq, first_seen, compacted_at)
         VALUES ($1, 'y2', $2, 'identify', nextval('analytics.identity_seq'), now() - interval '90 days', now() - interval '10 days')",
    )
    .bind(NS)
    .bind(u1)
    .execute(fx.pg())
    .await
    .unwrap();
    let mut tx = fx.pg().begin().await.unwrap();
    wrapt_analytics::lock_namespaces(&mut tx, [NS])
        .await
        .unwrap();
    wrapt_analytics::insert_tombstone(
        &mut tx,
        wrapt_analytics::TombstoneKind::AnonymousId,
        NS,
        "y2",
        Timestamp::from_jiff(jiff::Timestamp::from_millisecond(now).unwrap()),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    fx.w.ch_events(&[fx.ev(3, "$pageview", "y2", "", now - DAY_MS)])
        .await;
    let again = run_identity(&fx.identity_deps(), &fx.cx).await.unwrap();
    assert_eq!(again.revived, 0);
    assert!(fx.compacted("y2").await);
    fx.w.cleanup().await;
}
