//! `MetricSource` over C3 on real Postgres and ClickHouse (DT10 A20, plan D13 and D20): the
//! catalog lookup, and the per-unit values query that `compile_unit_values` builds over the
//! module's `exposed` CTE on `experiments.exposures_first`. Per-arm sums formed in SQL equal the
//! sums computed in Rust from the unit values; crossovers, staging and internal exposures and
//! exposures after the cutoff are excluded. Needs `WRAPT_TEST_DATABASE_URL` and
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without ClickHouse and fail under `CI`).
//!
//! Fictional data only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::type_complexity
)]

use crate::support;

use std::collections::BTreeMap;

use serde_json::json;
use support::{TOM, TestApp, grant_platform_roles, load_fixture_people, session_cx};
use wrapt_ab::{Capping, ExposureSpec, MetricSource, QueryValue, UnitWindow, exposed_units};
use wrapt_ab_api::{AbError, ExperimentUnit};
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics::compile::{Compiled, exec_rows};
use wrapt_analytics_api::{CatalogService, CreateMetric, SqlParam, SqlValue};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, Timestamp};
use wrapt_testkit::TestDb;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

struct World {
    t: TestApp,
    _ch: TestClickHouse,
    handle: ClickHouse,
    property_id: u16,
    source: std::sync::Arc<dyn MetricSource>,
    cx: Ctx,
}

async fn world(name: &str) -> Option<World> {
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
    let handle = ch.handle(dbs);
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: std::sync::Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = Box::pin(build_with(
        support::config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clickhouse: Some(handle.clone()),
            clock: Some(dyn_clock),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    for spec in &app.clickhouse_schemas {
        run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    t.app
        .platform
        .graph
        .sync_registry(
            t.test.db(),
            &Ctx::system("ab.metric_source.tests", t.clock.clone()),
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
         VALUES ('web', 'Fictional site', 'web', 'toucan', 'UTC', 1, now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let property_id: i16 =
        sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = 'web'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    let source = wrapt_app::metric_source(&t.app.platform);
    let cx = session_cx(&t, TOM, Role::Member, 60);
    Some(World {
        t,
        _ch: ch,
        handle,
        property_id: u16::try_from(property_id).unwrap(),
        source,
        cx,
    })
}

impl World {
    fn now_ms(&self) -> i64 {
        use wrapt_core::time::Clock;
        self.t.clock.now().as_jiff().as_millisecond()
    }

    fn analytics_db(&self) -> String {
        self.handle.databases().get("analytics").unwrap().to_owned()
    }

    fn experiments_db(&self) -> String {
        self.handle
            .databases()
            .get("experiments")
            .unwrap()
            .to_owned()
    }

    /// The catalog service the adapter wraps, to create metrics.
    fn catalog(&self) -> wrapt_analytics::Service {
        let p = &self.t.app.platform;
        wrapt_analytics::service(AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: p.clickhouse.clone(),
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        })
    }

    async fn create_metric(&self, spec: serde_json::Value) -> String {
        CatalogService::create(
            &self.catalog(),
            &self.cx,
            CreateMetric {
                spec: Some(serde_json::from_value(spec).unwrap()),
                yaml: None,
            },
        )
        .await
        .unwrap()
        .key
    }

    async fn exposure(
        &self,
        key: &str,
        arm: &str,
        account: &str,
        at: i64,
        env: &str,
        internal: u8,
    ) {
        self.handle
            .execute(&format!(
                "INSERT INTO `{a}`.experiment_exposures (namespace, property_id, experiment_key, phase, \
                 variation_key, unit_type, unit_id, timestamp, uuid, environment, is_internal) \
                 VALUES ('toucan', {p}, '{key}', 1, '{arm}', 'account', '{account}', \
                 fromUnixTimestamp64Milli({at}, 'UTC'), generateUUIDv4(), '{env}', {internal})",
                a = self.analytics_db(),
                p = self.property_id,
            ))
            .await
            .unwrap();
    }

    async fn purchase(&self, account: &str, at: i64, amount: f64) {
        self.handle
            .execute(&format!(
                "INSERT INTO `{a}`.events (uuid, property_id, namespace, event, timestamp, received_at, \
                 environment, account_id, consent_analytics, properties) \
                 VALUES (generateUUIDv4(), {p}, 'toucan', 'purchase', fromUnixTimestamp64Milli({at}, 'UTC'), \
                 fromUnixTimestamp64Milli({at}, 'UTC'), 'production', '{account}', 'granted', '{{\"amount\": {amount}}}')",
                a = self.analytics_db(),
                p = self.property_id,
            ))
            .await
            .unwrap();
    }
}

fn sum_spec(slug: &str, unit: &str) -> serde_json::Value {
    json!({
        "slug": slug, "name": format!("Fictional {slug}"), "source": "product",
        "namespace": "toucan", "type": "sum", "unit": unit,
        "event": "purchase", "property": "properties.amount",
        "experiment": {"window": {"from": "exposure", "length": "14d"}},
    })
}

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap())
}

fn sql_param(p: wrapt_ab::QueryParam) -> SqlParam {
    SqlParam {
        name: p.name,
        value: match p.value {
            QueryValue::String(v) => SqlValue::String(v),
            QueryValue::Int64(v) => SqlValue::Int64(v),
            QueryValue::UInt64(v) => SqlValue::UInt64(v),
            QueryValue::UInt16(v) => SqlValue::UInt16(v),
            QueryValue::Float64(v) => SqlValue::Float64(v),
            QueryValue::DateTime64(v) => SqlValue::DateTime64(v),
            QueryValue::Float64Array(v) => SqlValue::Float64Array(v),
            QueryValue::StringArray(v) => SqlValue::StringArray(v),
            QueryValue::UInt16Array(v) => SqlValue::UInt16Array(v),
            QueryValue::UuidArray(v) => SqlValue::UuidArray(v),
        },
    }
}

#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct UnitRow {
    namespace: String,
    unit_id: String,
    arm: String,
    value: f64,
    numerator: f64,
    denominator: f64,
    pre_value: f64,
    pre_numerator: f64,
    pre_denominator: f64,
}

#[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct ArmRow {
    arm: String,
    n: u64,
    s: f64,
    ss: f64,
}

#[tokio::test]
async fn metric_returns_the_pinned_catalog_definition_and_maps_the_errors() {
    let Some(w) = world("ab_ms_metric").await else {
        return;
    };
    let key = w.create_metric(sum_spec("order_value", "account")).await;
    let info = w.source.metric(&w.cx, &key, 1).await.unwrap();
    assert_eq!(info.key, key);
    assert_eq!(info.version, 1);
    assert_eq!(info.name, "Fictional order_value");
    assert_eq!(info.unit, "account");
    assert_eq!(info.metric_type, "sum");
    assert_eq!(info.direction, wrapt_ab_api::MetricDirection::Increase);
    // Unknown version, unknown metric, malformed key and a non-positive version.
    for (k, v) in [
        (key.as_str(), 2),
        ("MET-99", 1),
        ("order_value", 1),
        (key.as_str(), 0),
    ] {
        assert_eq!(
            w.source.metric(&w.cx, k, v).await.unwrap_err(),
            AbError::NotFound,
            "{k} {v}"
        );
    }
}

#[tokio::test]
async fn unit_values_over_exposures_first_equal_the_sums_computed_in_rust() {
    let Some(w) = world("ab_ms_golden").await else {
        return;
    };
    let key = w.create_metric(sum_spec("order_value", "account")).await;
    let now = w.now_ms();
    let t0 = now - 10 * DAY;
    let exp = "AB-9";
    let as_of = now - HOUR;

    // a1 and a2 are in A, b1 and b2 in B.
    w.exposure(exp, "A", "acct-a1", t0, "production", 0).await;
    w.exposure(exp, "A", "acct-a1", t0 + HOUR, "production", 0)
        .await; // a repeat exposure
    w.exposure(exp, "A", "acct-a2", t0 + DAY, "production", 0)
        .await;
    w.exposure(exp, "B", "acct-b1", t0, "production", 0).await;
    w.exposure(exp, "B", "acct-b2", t0 + 2 * HOUR, "production", 0)
        .await;
    // A crossover: excluded with its purchases.
    w.exposure(exp, "A", "acct-x", t0, "production", 0).await;
    w.exposure(exp, "B", "acct-x", t0 + DAY, "production", 0)
        .await;
    // Internal and staging exposures never reach exposures_first.
    w.exposure(exp, "A", "acct-i", t0, "production", 1).await;
    w.exposure(exp, "B", "acct-s", t0, "staging", 0).await;
    // First exposed after the cutoff.
    w.exposure(exp, "A", "acct-late", now - 10 * 60_000, "production", 0)
        .await;

    w.purchase("acct-a1", t0 + HOUR, 10.0).await;
    w.purchase("acct-a1", t0 + 2 * DAY, 5.0).await;
    w.purchase("acct-a1", t0 - DAY, 1000.0).await; // before the exposure: not counted
    w.purchase("acct-b1", t0 + 3 * HOUR, 40.0).await;
    w.purchase("acct-b2", t0 + 5 * HOUR, 7.0).await;
    w.purchase("acct-b2", t0 + DAY, 3.0).await;
    w.purchase("acct-x", t0 + 2 * HOUR, 99.0).await;
    w.purchase("acct-i", t0 + 2 * HOUR, 500.0).await;
    w.purchase("acct-s", t0 + 2 * HOUR, 500.0).await;
    w.purchase("acct-late", now - 5 * 60_000, 77.0).await;

    let info = w.source.metric(&w.cx, &key, 1).await.unwrap();
    let spec: ExposureSpec = exposed_units(
        &w.experiments_db(),
        exp,
        1,
        ExperimentUnit::Account,
        ts(as_of),
    );
    let compiled = w
        .source
        .unit_values(&w.cx, &info, ExperimentUnit::Account, spec, None, None)
        .await
        .unwrap();
    assert_eq!(
        compiled.columns,
        [
            "namespace",
            "unit_id",
            "arm",
            "value",
            "numerator",
            "denominator",
            "pre_value",
            "pre_numerator",
            "pre_denominator"
        ]
    );
    assert!(compiled.data_through.as_jiff().as_millisecond() >= as_of - HOUR);
    let run = Compiled {
        sql: compiled.sql.clone(),
        params: compiled.params.iter().cloned().map(sql_param).collect(),
    };
    let rows: Vec<UnitRow> = exec_rows(&w.handle, &run, &[]).await.unwrap();
    let got: BTreeMap<String, (String, f64)> = rows
        .iter()
        .map(|r| (r.unit_id.clone(), (r.arm.clone(), r.value)))
        .collect();
    assert_eq!(rows.len(), got.len(), "one row per unit: {rows:?}");
    assert!(
        rows.iter()
            .all(|r| r.namespace == "toucan" && r.denominator == 1.0)
    );
    assert!(rows.iter().all(|r| r.numerator == r.value
        && r.pre_value == 0.0
        && r.pre_numerator == 0.0
        && r.pre_denominator == 0.0));
    let expected: BTreeMap<String, (String, f64)> = [
        ("acct-a1", "A", 15.0),
        ("acct-a2", "A", 0.0),
        ("acct-b1", "B", 40.0),
        ("acct-b2", "B", 10.0),
    ]
    .into_iter()
    .map(|(u, a, v)| (u.to_owned(), (a.to_owned(), v)))
    .collect();
    assert_eq!(got, expected);

    // The per-arm sums formed in SQL over the unit-values query equal the Rust sums.
    let wrapped = Compiled {
        sql: format!(
            "SELECT arm, count() AS n, sum(value) AS s, sum(value * value) AS ss \
             FROM ({}) GROUP BY arm ORDER BY arm",
            compiled.sql
        ),
        params: run.params.clone(),
    };
    let sums: Vec<ArmRow> = exec_rows(&w.handle, &wrapped, &[]).await.unwrap();
    let mut rust: BTreeMap<&str, (u64, f64, f64)> = BTreeMap::new();
    for r in &rows {
        let e = rust.entry(r.arm.as_str()).or_default();
        e.0 += 1;
        e.1 += r.value;
        e.2 += r.value * r.value;
    }
    let expected_sums: Vec<ArmRow> = rust
        .into_iter()
        .map(|(arm, (n, s, ss))| ArmRow {
            arm: arm.to_owned(),
            n,
            s,
            ss,
        })
        .collect();
    assert_eq!(sums, expected_sums);
    assert_eq!(
        sums,
        [
            ArmRow {
                arm: "A".into(),
                n: 2,
                s: 15.0,
                ss: 225.0
            },
            ArmRow {
                arm: "B".into(),
                n: 2,
                s: 50.0,
                ss: 1700.0
            },
        ]
    );
}

#[tokio::test]
async fn unit_values_map_the_catalog_errors() {
    let Some(w) = world("ab_ms_errors").await else {
        return;
    };
    let now = w.now_ms();
    let account = w.create_metric(sum_spec("order_value", "account")).await;
    let no_window = {
        let mut spec = sum_spec("no_window", "account");
        spec.as_object_mut().unwrap().remove("experiment");
        w.create_metric(spec).await
    };
    let exposed = |unit| exposed_units(&w.experiments_db(), "AB-9", 1, unit, ts(now - HOUR));
    // A metric with no experiment window: a field error, unless the caller gives a window.
    let info = w.source.metric(&w.cx, &no_window, 1).await.unwrap();
    let err = w
        .source
        .unit_values(
            &w.cx,
            &info,
            ExperimentUnit::Account,
            exposed(ExperimentUnit::Account),
            None,
            None,
        )
        .await
        .unwrap_err();
    let AbError::Invalid(fields) = err else {
        panic!("{err:?}")
    };
    assert_eq!(fields[0].code, "no_experiment_window");
    let window = UnitWindow {
        length: "7d".into(),
        offset: None,
        require_full_window: false,
    };
    w.source
        .unit_values(
            &w.cx,
            &info,
            ExperimentUnit::Account,
            exposed(ExperimentUnit::Account),
            Some(window),
            None,
        )
        .await
        .unwrap();
    // A bad duration is a field error on the window.
    let bad = UnitWindow {
        length: "soon".into(),
        offset: None,
        require_full_window: false,
    };
    let err = w
        .source
        .unit_values(
            &w.cx,
            &info,
            ExperimentUnit::Account,
            exposed(ExperimentUnit::Account),
            Some(bad),
            None,
        )
        .await
        .unwrap_err();
    let AbError::Invalid(fields) = err else {
        panic!("{err:?}")
    };
    assert_eq!(fields[0].pointer, "/window/length");
    // A metric version that does not exist.
    let mut missing = w.source.metric(&w.cx, &account, 1).await.unwrap();
    missing.version = 5;
    let err = w
        .source
        .unit_values(
            &w.cx,
            &missing,
            ExperimentUnit::Account,
            exposed(ExperimentUnit::Account),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, AbError::NotFound);
}

impl World {
    /// `count` accounts `prefix0..` exposed to `arm` at `at`, each with one purchase of `amount`
    /// (account 0 of the prefix buys `first_amount`).
    async fn bulk(
        &self,
        key: &str,
        arm: &str,
        prefix: &str,
        count: u32,
        at: i64,
        amount: f64,
        first_amount: f64,
    ) {
        self.handle
            .execute(&format!(
                "INSERT INTO `{a}`.experiment_exposures (namespace, property_id, experiment_key, phase, \
                 variation_key, unit_type, unit_id, timestamp, uuid, environment, is_internal) \
                 SELECT 'toucan', {p}, '{key}', 1, '{arm}', 'account', concat('{prefix}', toString(number)), \
                 fromUnixTimestamp64Milli({at}, 'UTC'), generateUUIDv4(), 'production', 0 FROM numbers({count})",
                a = self.analytics_db(),
                p = self.property_id,
            ))
            .await
            .unwrap();
        self.handle
            .execute(&format!(
                "INSERT INTO `{a}`.events (uuid, property_id, namespace, event, timestamp, received_at, \
                 environment, account_id, consent_analytics, properties) \
                 SELECT generateUUIDv4(), {p}, 'toucan', 'purchase', fromUnixTimestamp64Milli({t}, 'UTC'), \
                 fromUnixTimestamp64Milli({t}, 'UTC'), 'production', concat('{prefix}', toString(number)), \
                 'granted', concat('{{\"amount\": ', toString(if(number = 0, {first_amount}, {amount})), '}}') \
                 FROM numbers({count})",
                a = self.analytics_db(),
                p = self.property_id,
                t = at + HOUR,
            ))
            .await
            .unwrap();
    }
}

/// Sums of the unit rows in Rust: `n`, `Σy`, `Σy²` with `y` capped at `cap`.
fn rust_sums(rows: &[UnitRow], arm: &str, cap: Option<f64>) -> (u64, f64, f64) {
    let mut out = (0_u64, 0.0, 0.0);
    for r in rows.iter().filter(|r| r.arm == arm) {
        let y = cap.map_or(r.value, |c| r.value.min(c));
        out.0 += 1;
        out.1 += y;
        out.2 += y * y;
    }
    out
}

#[tokio::test]
async fn arm_sums_cap_at_the_99th_percentile_of_positive_values_and_equal_the_rust_sums() {
    let Some(w) = world("ab_ms_cap").await else {
        return;
    };
    let key = w.create_metric(sum_spec("order_value", "account")).await;
    let now = w.now_ms();
    let t0 = now - 10 * DAY;
    let exp = "AB-11";
    // A: 199 orders of 10 and one of 10,000. B: 200 orders of 12. The pooled 99th percentile of
    // the 400 positive values is 12, so the outlier is capped to 12.
    w.bulk(exp, "A", "acct-a", 200, t0, 10.0, 10_000.0).await;
    w.bulk(exp, "B", "acct-b", 200, t0, 12.0, 12.0).await;

    let info = w.source.metric(&w.cx, &key, 1).await.unwrap();
    let spec = exposed_units(
        &w.experiments_db(),
        exp,
        1,
        ExperimentUnit::Account,
        ts(now - HOUR),
    );
    let values = w
        .source
        .unit_values(&w.cx, &info, ExperimentUnit::Account, spec, None, None)
        .await
        .unwrap();
    let rows: Vec<UnitRow> = exec_rows(
        &w.handle,
        &Compiled {
            sql: values.sql.clone(),
            params: values.params.iter().cloned().map(sql_param).collect(),
        },
        &[],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 400);

    // Uncapped: the raw sums, no cap value.
    let raw = w
        .source
        .arm_sums(&w.cx, &values, None, false, false)
        .await
        .unwrap();
    assert_eq!(raw.len(), 2);
    for a in &raw {
        let (n, s, ss) = rust_sums(&rows, &a.arm, None);
        assert_eq!(
            (a.stats.n, a.stats.sum, a.stats.sum_sq),
            (n, s, ss),
            "{}",
            a.arm
        );
        assert_eq!(a.cap, None);
        assert!(a.stats.cov.is_none() && a.stats.ratio.is_none());
    }
    assert_eq!(raw[0].stats.sum, 11_990.0);

    // Capped at the 99th percentile of the positives: 12.
    let capped = w
        .source
        .arm_sums(
            &w.cx,
            &values,
            Some(Capping::Percentile(99.0)),
            false,
            false,
        )
        .await
        .unwrap();
    for a in &capped {
        assert_eq!(a.cap, Some(12.0), "{}", a.arm);
        let (n, s, ss) = rust_sums(&rows, &a.arm, Some(12.0));
        assert_eq!(
            (a.stats.n, a.stats.sum, a.stats.sum_sq),
            (n, s, ss),
            "{}",
            a.arm
        );
    }
    assert_eq!(capped[0].arm, "A");
    assert_eq!(capped[0].stats.sum, 199.0 * 10.0 + 12.0);
    assert_eq!(capped[1].stats.sum, 2_400.0);

    // A fixed cap.
    let fixed = w
        .source
        .arm_sums(&w.cx, &values, Some(Capping::Value(11.0)), false, false)
        .await
        .unwrap();
    assert_eq!(fixed[0].cap, Some(11.0));
    assert_eq!(fixed[0].stats.sum, 199.0 * 10.0 + 11.0);
    assert_eq!(fixed[1].stats.sum, 2_200.0);
}

#[tokio::test]
async fn arm_sums_form_the_ratio_and_cuped_cross_products() {
    let Some(w) = world("ab_ms_ratio").await else {
        return;
    };
    // Per-unit rows as C3 returns them: value = numerator y, denominator d, pre_value = x
    // (pre-period numerator), pre_denominator = z.
    // (unit, arm, y, d, x, z)
    let units: [(&str, &str, f64, f64, f64, f64); 6] = [
        ("u1", "A", 3.0, 2.0, 1.0, 1.5),
        ("u2", "A", 0.0, 1.0, 2.0, 1.0),
        ("u3", "A", 5.0, 4.0, 0.5, 2.0),
        ("u4", "B", 4.0, 2.0, 1.5, 1.0),
        ("u5", "B", 6.0, 3.0, 0.0, 0.5),
        ("u6", "B", 1.0, 1.0, 2.5, 3.0),
    ];
    let literal: Vec<String> = units
        .iter()
        .map(|(u, a, y, d, x, z)| format!("('toucan', '{u}', '{a}', {y}, {y}, {d}, {x}, {x}, {z})"))
        .collect();
    let values = wrapt_ab::UnitValuesSql {
        sql: format!(
            "SELECT * FROM values('namespace String, unit_id String, arm String, value Float64, \
             numerator Float64, denominator Float64, pre_value Float64, pre_numerator Float64, \
             pre_denominator Float64', {})",
            literal.join(", ")
        ),
        params: Vec::new(),
        data_through: ts(w.now_ms()),
        columns: Vec::new(),
    };
    let got = w
        .source
        .arm_sums(&w.cx, &values, None, true, true)
        .await
        .unwrap();
    assert_eq!(got.len(), 2);
    for a in &got {
        let of: Vec<_> = units.iter().filter(|u| u.1 == a.arm).collect();
        let sum = |f: &dyn Fn(&(&str, &str, f64, f64, f64, f64)) -> f64| -> f64 {
            of.iter().map(|u| f(u)).sum()
        };
        let s = &a.stats;
        assert_eq!(s.n, 3);
        assert!((s.sum - sum(&|u| u.2)).abs() < 1e-9);
        assert!((s.sum_sq - sum(&|u| u.2 * u.2)).abs() < 1e-9);
        let r = s.ratio.unwrap();
        assert!((r.den_sum - sum(&|u| u.3)).abs() < 1e-9);
        assert!((r.den_sum_sq - sum(&|u| u.3 * u.3)).abs() < 1e-9);
        assert!((r.num_den_sum - sum(&|u| u.2 * u.3)).abs() < 1e-9);
        let c = s.cov.unwrap();
        assert!((c.sum - sum(&|u| u.4)).abs() < 1e-9);
        assert!((c.sum_sq - sum(&|u| u.4 * u.4)).abs() < 1e-9);
        assert!((c.sum_xy - sum(&|u| u.4 * u.2)).abs() < 1e-9);
        let rc = c.ratio.unwrap();
        assert!((rc.pre_den_sum - sum(&|u| u.5)).abs() < 1e-9);
        assert!((rc.pre_den_sum_sq - sum(&|u| u.5 * u.5)).abs() < 1e-9);
        assert!((rc.pre_num_pre_den_sum - sum(&|u| u.4 * u.5)).abs() < 1e-9);
        assert!((rc.num_pre_den_sum - sum(&|u| u.2 * u.5)).abs() < 1e-9);
        assert!((rc.den_pre_num_sum - sum(&|u| u.3 * u.4)).abs() < 1e-9);
        assert!((rc.den_pre_den_sum - sum(&|u| u.3 * u.5)).abs() < 1e-9);
        assert_eq!(a.cap, None);
    }
    // Without ratio or CUPED the extra sums are not returned.
    let plain = w
        .source
        .arm_sums(&w.cx, &values, None, false, false)
        .await
        .unwrap();
    assert!(
        plain
            .iter()
            .all(|a| a.stats.ratio.is_none() && a.stats.cov.is_none())
    );
    // CUPED on a non-ratio metric: the covariate without the ratio cross products.
    let cuped = w
        .source
        .arm_sums(&w.cx, &values, None, false, true)
        .await
        .unwrap();
    assert!(cuped.iter().all(|a| a.stats.cov.unwrap().ratio.is_none()));
    // The database of the exposure SQL is the handle's.
    assert_eq!(w.source.experiments_database(), w.experiments_db());
}

impl World {
    /// An event of `account` with this consent state.
    async fn event(&self, name: &str, account: &str, at: i64, consent: &str) {
        self.handle
            .execute(&format!(
                "INSERT INTO `{a}`.events (uuid, property_id, namespace, event, timestamp, received_at, \
                 environment, account_id, consent_analytics, properties) \
                 VALUES (generateUUIDv4(), {p}, 'toucan', '{name}', fromUnixTimestamp64Milli({at}, 'UTC'), \
                 fromUnixTimestamp64Milli({at}, 'UTC'), 'production', '{account}', '{consent}', '{{}}')",
                a = self.analytics_db(),
                p = self.property_id,
            ))
            .await
            .unwrap();
    }
}

fn conversion_spec(slug: &str) -> serde_json::Value {
    json!({
        "slug": slug, "name": format!("Fictional {slug}"), "source": "product",
        "namespace": "toucan", "type": "conversion", "unit": "account",
        "population": {"anchor": {"event": "signup"}},
        "outcome": {"event": "purchase"},
        "window": {"from": "anchor", "length": "7d"},
    })
}

#[tokio::test]
async fn the_baseline_of_a_conversion_metric_comes_from_c3_and_leaves_out_denied_consent() {
    let Some(w) = world("ab_ms_baseline").await else {
        return;
    };
    let key = w.create_metric(conversion_spec("signup_to_paid")).await;
    let now = w.now_ms();
    // Ten accounts signed up 15 to 24 days ago (complete 7-day windows); three bought inside
    // the window. Five more signed up with analytics consent denied and bought: C3 does not
    // see them, so they are not eligible traffic.
    for i in 0..10_i64 {
        let at = now - (15 + i) * DAY;
        w.event("signup", &format!("base-{i}"), at, "granted").await;
        if i < 3 {
            w.event("purchase", &format!("base-{i}"), at + 2 * DAY, "granted")
                .await;
        }
    }
    for i in 0..5_i64 {
        let at = now - (16 + i) * DAY;
        w.event("signup", &format!("denied-{i}"), at, "denied")
            .await;
        w.event("purchase", &format!("denied-{i}"), at + DAY, "denied")
            .await;
    }
    let info = w.source.metric(&w.cx, &key, 1).await.unwrap();
    let b = w.source.baseline(&w.cx, &info, None, 28).await.unwrap();
    assert!((b.mean - 0.3).abs() < 1e-12, "{b:?}");
    assert!((b.variance - 0.21).abs() < 1e-12, "p(1-p): {b:?}");
    assert_eq!(b.units, 10, "denied consent is not counted: {b:?}");
    assert!(
        (b.eligible_units_per_day - 10.0 / 28.0).abs() < 1e-12,
        "{b:?}"
    );
    assert!(!b.audience_applied);

    // A metric type without a per-unit variance in C3 is a field error, not a guess.
    let sum = w.create_metric(sum_spec("order_value", "account")).await;
    let info = w.source.metric(&w.cx, &sum, 1).await.unwrap();
    let AbError::Invalid(fields) = w.source.baseline(&w.cx, &info, None, 28).await.unwrap_err()
    else {
        panic!("expected a field error");
    };
    assert_eq!(fields[0].code, "baseline_unavailable");
}
