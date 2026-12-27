//! The A/B tests ClickHouse schema and the exposure reader (DT10 A3 and A13, plan D14, review
//! M1): `experiments.exposures_first` and its view, chained on the raw exposure table, with the
//! production and non-internal filter; the backfill of earlier raw rows that does not count twice;
//! and `ExposureReader` over it. Needs `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_DATABASE_URL`
//! (the tests skip without ClickHouse and fail under `CI`).
//!
//! Fictional data only: invented experiment keys and unit ids.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use wrapt_ab::ExposureReader;
use wrapt_ab_api::ExperimentUnit;
use wrapt_app::{ClickHouseExposureReader, Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::{Databases, render, run, split_statements};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Timestamp;
use wrapt_testkit::TestDb;

const DAY: i64 = 86_400_000;
/// 2026-10-01T00:00:00Z.
const BASE: i64 = 1_790_812_800_000;

struct Env {
    _ch: TestClickHouse,
    handle: ClickHouse,
    dbs: Databases,
    app: wrapt_app::App,
    _test: TestDb,
}

impl Env {
    /// Builds the app and migrates the analytics schema; the A/B schema only when `with_ab`.
    async fn new(name: &str, with_ab: bool) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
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
        let app = Box::pin(build_with(
            support::config(&test, &[]),
            ProcessRole::Server,
            Overrides {
                db: Some(support::app_pool(&test).await),
                clickhouse: Some(handle.clone()),
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        let handle = app.platform.clickhouse.clone().unwrap();
        let owners: Vec<&str> = app.clickhouse_schemas.iter().map(|s| s.owner).collect();
        assert_eq!(
            owners,
            ["analytics", "ab", "revenue"],
            "the A/B schema comes after analytics"
        );
        for spec in app
            .clickhouse_schemas
            .iter()
            .filter(|s| with_ab || s.owner != "ab")
        {
            run(&handle, spec, handle.databases(), &ch.lock())
                .await
                .unwrap();
        }
        Some(Self {
            _ch: ch,
            handle,
            dbs,
            app,
            _test: test,
        })
    }

    fn a(&self) -> String {
        self.dbs.get("analytics").unwrap().to_owned()
    }

    fn x(&self) -> String {
        self.dbs.get("experiments").unwrap().to_owned()
    }

    async fn exec(&self, sql: &str) {
        self.handle
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.handle
            .client()
            .query_raw(sql)
            .fetch_all::<String>()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    /// One raw exposure row. `uuid` is a counter so rows are distinct.
    #[allow(clippy::too_many_arguments)]
    async fn raw(
        &self,
        n: u64,
        key: &str,
        phase: u16,
        variation: &str,
        unit: &str,
        ts_ms: i64,
        environment: &str,
        internal: u8,
    ) {
        self.exec(&format!(
            "INSERT INTO `{a}`.experiment_exposures (namespace, property_id, experiment_key, phase, \
             variation_key, unit_type, unit_id, timestamp, uuid, environment, is_internal) \
             VALUES ('toucan', 7, '{key}', {phase}, '{variation}', 'visitor', '{unit}', \
             fromUnixTimestamp64Milli({ts_ms}, 'UTC'), generateUUIDv4(), '{environment}', {internal})",
            a = self.a(),
        ))
        .await;
        let _ = n;
    }

    async fn prod(&self, key: &str, phase: u16, variation: &str, unit: &str, ts_ms: i64) {
        self.raw(0, key, phase, variation, unit, ts_ms, "production", 0)
            .await;
    }

    /// `unit|first variation|distinct variations|exposures|first_ts_ms` per unit of the key.
    async fn first(&self, key: &str) -> Vec<String> {
        self.strings(&format!(
            "SELECT concat(unit_id, '|', argMinMerge(first_variation), '|', \
             toString(length(groupUniqArrayMerge(variations))), '|', toString(sum(exposures)), '|', \
             toString(toUnixTimestamp64Milli(min(first_ts)))) \
             FROM `{x}`.exposures_first WHERE experiment_key = '{key}' GROUP BY unit_id ORDER BY unit_id",
            x = self.x(),
        ))
        .await
    }
}

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap())
}

#[tokio::test]
async fn the_ab_schema_registers_after_analytics_and_reads_only_through_the_contract() {
    let Some(env) = Env::new("ab_ch_registered", true).await else {
        return;
    };
    let tables = env
        .strings(&format!(
            "SELECT concat(name, ':', engine) FROM system.tables WHERE database = '{}' ORDER BY name",
            env.x()
        ))
        .await;
    assert!(
        tables.contains(&"exposures_first:AggregatingMergeTree".to_owned()),
        "{tables:?}"
    );
    assert!(
        tables.contains(&"exposures_first_mv:MaterializedView".to_owned()),
        "{tables:?}"
    );
    assert!(
        tables.contains(&"schema_migrations:MergeTree".to_owned())
            || tables.iter().any(|t| t.starts_with("schema_migrations")),
        "{tables:?}"
    );
    // The 25-month analytics retention is the table's TTL (A19b).
    let ttl = env
        .strings(&format!(
            "SELECT engine_full FROM system.tables WHERE database = '{}' AND name = 'exposures_first'",
            env.x()
        ))
        .await;
    assert!(
        ttl[0].contains("TTL toDateTime(first_ts) + toIntervalMonth(25)"),
        "{ttl:?}"
    );
}

#[tokio::test]
async fn a_exposure_makes_one_row_per_unit_with_first_variation_and_count() {
    let Some(env) = Env::new("ab_ch_first", true).await else {
        return;
    };
    env.prod("AB-1", 1, "B", "v-1", BASE + 5_000).await;
    env.prod("AB-1", 1, "B", "v-1", BASE + 1_000).await;
    env.prod("AB-1", 1, "B", "v-1", BASE + 9_000).await;
    env.prod("AB-1", 1, "A", "v-2", BASE + 2_000).await;
    let rows = env.first("AB-1").await;
    assert_eq!(
        rows,
        [
            format!("v-1|B|1|3|{}", BASE + 1_000),
            format!("v-2|A|1|1|{}", BASE + 2_000)
        ]
    );
}

#[tokio::test]
async fn a_second_variation_makes_a_crossover_and_phases_are_separate() {
    let Some(env) = Env::new("ab_ch_cross", true).await else {
        return;
    };
    env.prod("AB-1", 1, "A", "v-1", BASE + 1_000).await;
    env.prod("AB-1", 1, "B", "v-1", BASE + 2_000).await;
    // Phase 2 is another group: a unit seen in B there is not a crossover.
    env.prod("AB-1", 2, "B", "v-2", BASE + 3_000).await;
    let rows = env.first("AB-1").await;
    assert!(
        rows.contains(&format!("v-1|A|2|2|{}", BASE + 1_000)),
        "{rows:?}"
    );
    let phases = env
        .strings(&format!(
            "SELECT concat(toString(phase), ':', unit_id) FROM `{}`.exposures_first WHERE experiment_key = 'AB-1' GROUP BY phase, unit_id ORDER BY phase, unit_id",
            env.x()
        ))
        .await;
    assert_eq!(phases, ["1:v-1", "2:v-2"]);
}

#[tokio::test]
async fn staging_and_internal_exposures_never_reach_it() {
    let Some(env) = Env::new("ab_ch_filter", true).await else {
        return;
    };
    env.raw(0, "AB-1", 1, "A", "v-1", BASE + 1_000, "staging", 0)
        .await;
    env.raw(0, "AB-1", 1, "A", "v-2", BASE + 1_000, "production", 1)
        .await;
    env.raw(0, "AB-1", 1, "A", "v-3", BASE + 1_000, "", 0).await;
    // v-4: a production A exposure, then a staging B and an internal B: one variation only.
    env.prod("AB-1", 1, "A", "v-4", BASE + 2_000).await;
    env.raw(0, "AB-1", 1, "B", "v-4", BASE + 3_000, "staging", 0)
        .await;
    env.raw(0, "AB-1", 1, "B", "v-4", BASE + 4_000, "production", 1)
        .await;
    assert_eq!(
        env.first("AB-1").await,
        [format!("v-4|A|1|1|{}", BASE + 2_000)]
    );
}

#[tokio::test]
async fn earlier_raw_exposures_are_backfilled_with_the_filter_and_a_rerun_does_not_double_count() {
    let Some(env) = Env::new("ab_ch_backfill", false).await else {
        return;
    };
    env.prod("AB-1", 1, "A", "v-1", BASE + 1_000).await;
    env.prod("AB-1", 1, "A", "v-1", BASE + 2_000).await;
    env.prod("AB-1", 1, "B", "v-2", BASE + 3_000).await;
    env.raw(0, "AB-1", 1, "B", "v-3", BASE + 4_000, "staging", 0)
        .await;
    env.raw(0, "AB-1", 1, "B", "v-4", BASE + 4_000, "production", 1)
        .await;
    // Now the A/B schema is migrated over the existing raw rows.
    let spec = env
        .app
        .clickhouse_schemas
        .iter()
        .find(|s| s.owner == "ab")
        .unwrap();
    let lock = wrapt_clickhouse::testing::InProcessLock::default();
    run(&env.handle, spec, env.handle.databases(), &lock)
        .await
        .unwrap();
    let expected = [
        format!("v-1|A|1|2|{}", BASE + 1_000),
        format!("v-2|B|1|1|{}", BASE + 3_000),
    ];
    assert_eq!(env.first("AB-1").await, expected);
    // The same file again (the ledger would skip it): the guard keeps the target as it is.
    let sql = render(spec.migrations[0].sql, env.handle.databases()).unwrap();
    for statement in split_statements(&sql) {
        env.exec(&statement).await;
    }
    assert_eq!(env.first("AB-1").await, expected);
    // A new exposure after the migration goes through the view.
    env.prod("AB-1", 1, "A", "v-5", BASE + 6_000).await;
    assert_eq!(env.first("AB-1").await.len(), 3);
}

// ---------------------------------------------------------------------------------------------
// A13: the exposure reader.

async fn reader_fixture(env: &Env) {
    // Phase 1 of AB-1: A units v-1 (day 0), v-2 (day 0), v-3 (day 1); B units v-4 (day 1),
    // v-5 (day 2); v-6 crossed over (A on day 0, B on day 2); v-7 internal only.
    env.prod("AB-1", 1, "A", "v-1", BASE + 1_000).await;
    env.prod("AB-1", 1, "A", "v-2", BASE + 2_000).await;
    env.prod("AB-1", 1, "A", "v-3", BASE + DAY + 3_000).await;
    env.prod("AB-1", 1, "B", "v-4", BASE + DAY + 4_000).await;
    env.prod("AB-1", 1, "B", "v-5", BASE + 2 * DAY + 5_000)
        .await;
    env.prod("AB-1", 1, "A", "v-6", BASE + 6_000).await;
    env.prod("AB-1", 1, "B", "v-6", BASE + 2 * DAY + 7_000)
        .await;
    env.raw(0, "AB-1", 1, "B", "v-7", BASE + 8_000, "production", 1)
        .await;
    // Another phase and another experiment are ignored.
    env.prod("AB-1", 2, "B", "v-8", BASE + 9_000).await;
    env.prod("AB-2", 1, "B", "v-9", BASE + 10_000).await;
}

#[tokio::test]
async fn the_reader_counts_units_per_arm_crossovers_daily_units_and_first_and_last_exposure() {
    let Some(env) = Env::new("ab_ch_reader", true).await else {
        return;
    };
    reader_fixture(&env).await;
    let reader = ClickHouseExposureReader::new(env.handle.clone());
    let got = reader
        .read("AB-1", 1, ExperimentUnit::Visitor, ts(BASE + 10 * DAY))
        .await
        .unwrap();
    assert_eq!(got.units_per_arm.get("A"), Some(&3));
    assert_eq!(got.units_per_arm.get("B"), Some(&2));
    assert_eq!(got.crossover_units, 1);
    let mut daily: Vec<(i64, String, u64)> = got
        .daily
        .iter()
        .map(|d| (d.day, d.variant_key.clone(), d.units))
        .collect();
    daily.sort();
    let day0 = BASE / DAY;
    assert_eq!(
        daily,
        [
            (day0, "A".to_owned(), 2),
            (day0 + 1, "A".to_owned(), 1),
            (day0 + 1, "B".to_owned(), 1),
            (day0 + 2, "B".to_owned(), 1),
        ]
    );
    assert_eq!(got.first_exposure_at, Some(ts(BASE + 1_000)));
    // The table keeps each unit's first exposure only, so "last" is the latest first exposure
    // (v-5's), not a later repeat or a crossover's second exposure.
    assert_eq!(got.last_exposure_at, Some(ts(BASE + 2 * DAY + 5_000)));
}

#[tokio::test]
async fn the_reader_excludes_units_first_exposed_after_as_of_and_other_units_and_phases() {
    let Some(env) = Env::new("ab_ch_reader_asof", true).await else {
        return;
    };
    reader_fixture(&env).await;
    let reader = ClickHouseExposureReader::new(env.handle.clone());
    // As of the middle of day 1: v-5 (day 2) is not yet exposed. v-6's second variation (day 2)
    // is already in its aggregate, so v-6 stays a crossover whatever the cutoff: the table keeps
    // no per-exposure times.
    let got = reader
        .read(
            "AB-1",
            1,
            ExperimentUnit::Visitor,
            ts(BASE + DAY + 43_200_000),
        )
        .await
        .unwrap();
    assert_eq!(got.units_per_arm.get("A"), Some(&3));
    assert_eq!(got.units_per_arm.get("B"), Some(&1));
    assert_eq!(got.crossover_units, 1);
    assert_eq!(got.last_exposure_at, Some(ts(BASE + DAY + 4_000)));
    // Nothing yet at the very start.
    let none = reader
        .read("AB-1", 1, ExperimentUnit::Visitor, ts(BASE - 1))
        .await
        .unwrap();
    assert!(none.units_per_arm.is_empty());
    assert_eq!(none.first_exposure_at, None);
    // Phase 2 has its own unit; other unit types have none.
    let two = reader
        .read("AB-1", 2, ExperimentUnit::Visitor, ts(BASE + 10 * DAY))
        .await
        .unwrap();
    assert_eq!(two.units_per_arm.get("B"), Some(&1));
    assert_eq!(two.units_per_arm.len(), 1);
    let user = reader
        .read("AB-1", 1, ExperimentUnit::User, ts(BASE + 10 * DAY))
        .await
        .unwrap();
    assert!(user.units_per_arm.is_empty());
}
