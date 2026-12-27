//! `compile_unit_values` and evaluate against ClickHouse (plan DT4 A8, D7, D10, D11, D13, D18):
//! per-unit values anchored at the exposure, the unit mapping for account, user and visitor
//! units, crossovers, the exposure exclusions, `data_through`, and the arm sums of ADR-0072's
//! snapshot. The naive reference evaluator computes the same numbers over the same rows. Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (those tests skip without it and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::fixture;
use crate::reference;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::compile::unit_values::{
    ArmDayRow, ArmSumsRow, ArmUnitsRow, CountRow, EvaluateInput, PropertyRow, UnitValueRow,
    UnitValuesInput, compile_evaluate, compile_unit_values, data_through_of,
    exposure_properties_sql, raw_exposure_source, shape_arms, shape_diagnostics,
    shape_units_without_data,
};
use wrapt_analytics::compile::{Compiled, Dbs, exec_rows};
use wrapt_analytics_api::{
    ArmSums, ArmUnits, Cap, Diagnostics, ExposureSource, ExposureWindow, MetricSpec, SpecDuration,
    SqlValue, UNIT_VALUE_COLUMNS, UnitType, Window, WindowFrom,
};
use wrapt_core::Timestamp;

use fixture::{
    BASE_MS, DAY_MS, Env, Ev, Fixture, NS_TOUCAN, PROP_OTHER, PROP_TOUCAN, anon_pid, build,
    exposure_props, pid,
};
use reference::{UvRef, UvRefOut, UvRefRow, arm_sums, unit_values};

// ---------------------------------------------------------------------------------------------
// Extra rows: the experiments the base fixture lacks.

const HOUR: i64 = 3_600_000;

fn at(day: i64, hour: i64) -> i64 {
    BASE_MS + day * DAY_MS + hour * HOUR
}

struct Gen(u128);

impl Gen {
    fn ev(&mut self, event: &str, ts: i64) -> Ev {
        self.0 += 1;
        Env::bare_event(self.0, NS_TOUCAN, PROP_TOUCAN, event, ts)
    }

    #[allow(clippy::too_many_arguments)]
    fn exposure(
        &mut self,
        key: &str,
        variation: (&str, u8),
        unit_type: &str,
        unit_id: &str,
        person: Uuid,
        ts: i64,
        tweak: &dyn Fn(&mut Ev),
    ) -> Ev {
        let mut e = self.ev("experiment_exposure", ts);
        if unit_type == "visitor" {
            e.anonymous_id = unit_id.to_owned();
            e.source_web = true;
        }
        e.person_id = person;
        e.raw_props = Some(exposure_props(
            key,
            "0190a5c0-0000-7000-8000-0000000000a3",
            variation,
            (unit_type, unit_id),
            "browser",
        ));
        tweak(&mut e);
        e
    }

    fn buy(
        &mut self,
        person: Uuid,
        account: &str,
        ts: i64,
        amount: f64,
        tweak: &dyn Fn(&mut Ev),
    ) -> Ev {
        let mut e = self.ev("purchase", ts);
        e.person_id = person;
        e.account_id = account.to_owned();
        e.user_id = format!("u-{person}");
        e.amount = Some(amount);
        tweak(&mut e);
        e
    }

    fn session(&mut self, person: Uuid, account: &str, ts: i64) -> Ev {
        let mut e = self.ev("import_started", ts);
        e.person_id = person;
        e.account_id = account.to_owned();
        e
    }
}

/// AB-3 (visitor), AB-4 (account) and AB-5 (user), plus the identity overrides they need.
fn extras(fx: &mut Fixture) {
    let mut g = Gen(100_000);
    let none = |_: &mut Ev| {};
    let mut add = |e: Ev| fx.events.push(e);
    let nil = Uuid::nil();

    // ---- AB-3, visitor units. Anchor of anon-61 is day 20, 10:00:00.000.
    let a61 = at(20, 10);
    // An internal treatment exposure on day 19 (on a property no metric reads): dropped before
    // the first exposure is taken, so anon-61 stays a control unit and no crossover.
    add(g.exposure(
        "AB-3",
        ("treatment", 1),
        "visitor",
        "anon-61",
        pid(61),
        at(19, 10),
        &|e| {
            e.is_internal = true;
            e.property_id = PROP_OTHER;
        },
    ));
    add(g.exposure(
        "AB-3",
        ("control", 0),
        "visitor",
        "anon-61",
        pid(61),
        a61,
        &none,
    ));
    let week = 7 * DAY_MS;
    add(g.buy(pid(61), "", a61 + week, 10.0, &none)); // exactly at the window end: out
    add(g.buy(pid(61), "", a61 + week - 1, 20.0, &none)); // the last millisecond: in
    add(g.buy(pid(61), "", a61 - DAY_MS, 5.0, &none)); // pre-period
    add(g.buy(pid(61), "", a61 + DAY_MS, 1000.0, &|e| {
        e.consent = fixture::Consent::Exempt;
    }));
    add(g.buy(pid(61), "", a61 + 2 * DAY_MS, 1000.0, &|e| {
        e.consent = fixture::Consent::Denied;
    }));
    add(g.buy(pid(61), "", a61 + 2 * DAY_MS, 1000.0, &|e| {
        e.environment = "staging".into();
    }));
    add(g.session(pid(61), "", a61 + DAY_MS));
    add(g.session(pid(61), "", a61 + 2 * DAY_MS));
    add(g.session(pid(61), "", a61 - 2 * HOUR));
    // anon-62: treatment, a staging control exposure the day after (not a crossover); no events.
    add(g.exposure(
        "AB-3",
        ("treatment", 1),
        "visitor",
        "anon-62",
        pid(62),
        at(20, 11),
        &none,
    ));
    add(g.exposure(
        "AB-3",
        ("control", 0),
        "visitor",
        "anon-62",
        pid(62),
        at(21, 11),
        &|e| {
            e.environment = "staging".into();
        },
    ));
    // anon-63: a denied control exposure the view drops, then the treatment exposure.
    add(g.exposure(
        "AB-3",
        ("control", 0),
        "visitor",
        "anon-63",
        pid(63),
        at(19, 9),
        &|e| {
            e.consent = fixture::Consent::Denied;
        },
    ));
    add(g.exposure(
        "AB-3",
        ("treatment", 1),
        "visitor",
        "anon-63",
        pid(63),
        at(22, 9),
        &none,
    ));
    add(g.buy(pid(63), "", at(23, 9), 7.0, &none));
    // anon-64: exposed late (day 30): its 7-day window ends after day 34.
    add(g.exposure(
        "AB-3",
        ("control", 0),
        "visitor",
        "anon-64",
        pid(64),
        at(30, 9),
        &none,
    ));
    add(g.buy(pid(64), "", at(31, 9), 3.0, &none));
    // anon-65: exposed anonymously, identified later as person 65 (the override), buys in the app.
    add(g.exposure(
        "AB-3",
        ("treatment", 1),
        "visitor",
        "anon-65",
        anon_pid(65),
        at(25, 9),
        &none,
    ));
    add(g.buy(pid(65), "", at(26, 9), 30.0, &none));
    // anon-66 and anon-66b: one person on two devices in two arms: a crossover.
    add(g.exposure(
        "AB-3",
        ("control", 0),
        "visitor",
        "anon-66",
        pid(66),
        at(21, 10),
        &none,
    ));
    add(g.exposure(
        "AB-3",
        ("treatment", 1),
        "visitor",
        "anon-66b",
        pid(66),
        at(21, 11),
        &none,
    ));
    add(g.buy(pid(66), "", at(22, 9), 11.0, &none));
    fx.overrides.push((anon_pid(8), pid(8)));
    fx.overrides.push((anon_pid(65), pid(65)));

    // ---- AB-4, account units xa-1 .. xa-5 (all control or treatment on day 20).
    let mut add = |e: Ev| fx.events.push(e);
    for (account, variation, day) in [
        ("xa-1", ("control", 0), 20),
        ("xa-2", ("treatment", 1), 20),
        ("xa-3", ("control", 0), 20),
        ("xa-4", ("control", 0), 20),
        ("xa-5", ("control", 0), 66),
    ] {
        add(g.exposure(
            "AB-4",
            variation,
            "account",
            account,
            nil,
            at(day, 9),
            &none,
        ));
    }
    // xa-3: a staging treatment exposure; xa-4: an exempt one on day 19.
    add(g.exposure(
        "AB-4",
        ("treatment", 1),
        "account",
        "xa-3",
        nil,
        at(20, 12),
        &|e| {
            e.environment = "staging".into();
        },
    ));
    add(g.exposure(
        "AB-4",
        ("treatment", 1),
        "account",
        "xa-4",
        nil,
        at(19, 12),
        &|e| {
            e.consent = fixture::Consent::Exempt;
        },
    ));
    add(g.buy(pid(80), "xa-1", at(21, 9), 10.0, &none));
    add(g.buy(pid(80), "xa-1", at(18, 9), 4.0, &none));
    add(g.session(pid(80), "xa-1", at(18, 10)));
    add(g.buy(pid(81), "xa-2", at(21, 9), 5.0, &none));
    add(g.buy(pid(82), "xa-2", at(22, 9), 6.0, &none));
    add(g.buy(pid(81), "xa-2", at(23, 9), 7.0, &none));
    add(g.session(pid(81), "xa-2", at(21, 10)));
    add(g.session(pid(82), "xa-2", at(21, 11)));
    add(g.buy(pid(83), "xa-3", at(24, 9), 2.0, &none));
    add(g.buy(pid(84), "xa-5", at(67, 9), 9.0, &none));

    // ---- AB-5, user units.
    let mut add = |e: Ev| fx.events.push(e);
    add(g.exposure(
        "AB-5",
        ("control", 0),
        "user",
        "user-61",
        pid(61),
        a61,
        &none,
    ));
    add(g.exposure(
        "AB-5",
        ("treatment", 1),
        "user",
        "user-68",
        pid(68),
        at(20, 12),
        &none,
    ));
    add(g.buy(pid(68), "", at(22, 12), 9.0, &none));
    add(g.exposure(
        "AB-5",
        ("control", 0),
        "user",
        "user-70",
        pid(70),
        at(21, 9),
        &none,
    ));
    add(g.exposure(
        "AB-5",
        ("treatment", 1),
        "user",
        "user-71",
        pid(71),
        at(21, 10),
        &none,
    ));
    add(g.buy(pid(71), "", at(22, 9), 4.0, &none));
    fx.overrides.push((pid(70), pid(71)));
}

struct W {
    env: Env,
    fx: Fixture,
    dbs: Dbs,
}

async fn world(name: &str) -> Option<W> {
    let env = Env::new(name).await?;
    let mut fx = build();
    extras(&mut fx);
    env.load(&fx).await;
    let dbs = env.compile_dbs();
    Some(W { env, fx, dbs })
}

// ---------------------------------------------------------------------------------------------
// Helpers.

fn spec(namespace: &str, metric_type: &str, extra: Value) -> MetricSpec {
    let mut v = json!({
        "slug": "m_test", "name": "Test", "source": "product", "namespace": namespace,
        "type": metric_type, "unit": "account", "grain": "week",
    });
    let Value::Object(map) = extra else { panic!() };
    for (k, x) in map {
        v[k] = x;
    }
    serde_json::from_value(v).unwrap()
}

/// The seven metric types over the `toucan` namespace.
fn metrics() -> Vec<(&'static str, MetricSpec)> {
    let amount = json!({"event": "purchase", "property": "properties.amount"});
    vec![
        (
            "count",
            spec(NS_TOUCAN, "count", json!({"event": "purchase"})),
        ),
        (
            "unique",
            spec(NS_TOUCAN, "unique", json!({"event": "purchase"})),
        ),
        ("sum", spec(NS_TOUCAN, "sum", amount.clone())),
        ("mean", spec(NS_TOUCAN, "mean", amount)),
        (
            "ratio",
            spec(
                NS_TOUCAN,
                "ratio",
                json!({
                    "numerator": {"type": "sum", "event": "purchase", "property": "properties.amount"},
                    "denominator": {"type": "count", "event": "import_started"},
                }),
            ),
        ),
        (
            "conversion",
            spec(
                NS_TOUCAN,
                "conversion",
                json!({
                    "population": {"anchor": {"event": "signup"}},
                    "outcome": {"event": "purchase"},
                    "window": {"from": "anchor", "length": "7d"},
                }),
            ),
        ),
        (
            "retention",
            spec(
                NS_TOUCAN,
                "retention",
                json!({
                    "population": {"anchor": {"event": "signup"}},
                    "outcome": {"event": "purchase"},
                    "window": {"from": "anchor", "offset": "7d", "length": "7d"},
                }),
            ),
        ),
    ]
}

fn metric(name: &str) -> MetricSpec {
    metrics().into_iter().find(|(n, _)| *n == name).unwrap().1
}

fn duration(minutes: u64) -> SpecDuration {
    format!("{minutes}m").parse().unwrap()
}

fn window(offset_minutes: u64, length_minutes: u64, full: bool) -> ExposureWindow {
    ExposureWindow {
        window: Window {
            from: WindowFrom::Exposure,
            offset: (offset_minutes > 0).then(|| duration(offset_minutes)),
            length: duration(length_minutes),
        },
        require_full_window: full,
    }
}

const DAY_MIN: u64 = 24 * 60;

fn ts_ms(ms: i64) -> Timestamp {
    Timestamp::from(jiff::Timestamp::from_millisecond(ms).unwrap())
}

fn source(w: &W, key: &str, unit: UnitType) -> ExposureSource {
    raw_exposure_source(&w.dbs, key, 1, unit, ts_ms(w.fx.data_through_ms))
}

fn input<'a>(
    w: &'a W,
    spec: &'a MetricSpec,
    src: &'a ExposureSource,
    unit: UnitType,
    win: ExposureWindow,
    pre: Option<u64>,
    dt_ms: i64,
) -> UnitValuesInput<'a> {
    UnitValuesInput {
        spec,
        dbs: &w.dbs,
        unit_type: unit,
        exposures: src,
        window: win,
        pre_window: pre.map(duration),
        data_through: ts_ms(dt_ms),
        property_ids: w.fx.property_ids(&spec.namespace),
        property_slugs: w.fx.property_slugs(),
    }
}

async fn run_uv(w: &W, input: &UnitValuesInput<'_>) -> Vec<UvRefRow> {
    let c = compile_unit_values(input).unwrap();
    assert_eq!(c.columns, UNIT_VALUE_COLUMNS.to_vec());
    let compiled = Compiled {
        sql: c.sql,
        params: c.params,
    };
    let rows: Vec<UnitValueRow> = exec_rows(&w.env.handle, &compiled, &[]).await.unwrap();
    let mut out: Vec<UvRefRow> = rows
        .into_iter()
        .map(|r| UvRefRow {
            namespace: r.namespace,
            unit_id: r.unit_id,
            arm: r.arm,
            value: r.value,
            numerator: r.numerator,
            denominator: r.denominator,
            pre_value: r.pre_value,
            pre_numerator: r.pre_numerator,
            pre_denominator: r.pre_denominator,
        })
        .collect();
    out.sort_by(|a, b| (&a.namespace, &a.unit_id).cmp(&(&b.namespace, &b.unit_id)));
    out
}

fn reference(
    w: &W,
    spec: &MetricSpec,
    key: &str,
    unit: UnitType,
    win: &ExposureWindow,
    pre: Option<u64>,
    dt_ms: i64,
) -> UvRefOut {
    unit_values(
        &w.fx,
        &UvRef {
            spec,
            experiment_key: key,
            phase: 1,
            unit_type: unit.as_str(),
            offset_minutes: win.window.offset.map_or(0, SpecDuration::as_minutes),
            length_minutes: win.window.length.as_minutes(),
            require_full_window: win.require_full_window,
            pre_minutes: pre,
            data_through_ms: dt_ms,
        },
    )
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * (1.0 + a.abs().max(b.abs()))
}

fn assert_rows(label: &str, got: &[UvRefRow], want: &[UvRefRow]) {
    assert_eq!(
        got.len(),
        want.len(),
        "{label}: units\n got {got:#?}\nwant {want:#?}"
    );
    for (g, x) in got.iter().zip(want) {
        let same = g.namespace == x.namespace
            && g.unit_id == x.unit_id
            && g.arm == x.arm
            && close(g.value, x.value)
            && close(g.numerator, x.numerator)
            && close(g.denominator, x.denominator)
            && close(g.pre_value, x.pre_value)
            && close(g.pre_numerator, x.pre_numerator)
            && close(g.pre_denominator, x.pre_denominator);
        assert!(same, "{label}: got {g:?} want {x:?}");
    }
}

fn row<'a>(rows: &'a [UvRefRow], unit_id: &str) -> Option<&'a UvRefRow> {
    rows.iter().find(|r| r.unit_id == unit_id)
}

fn approx_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => close(x.as_f64().unwrap(), y.as_f64().unwrap()),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|o| approx_json(v, o)))
        }
        (x, y) => x == y,
    }
}

fn assert_sums(label: &str, got: &[ArmSums], want: &[ArmSums]) {
    let g = serde_json::to_value(got).unwrap();
    let x = serde_json::to_value(want).unwrap();
    let ok = g.as_array().unwrap().len() == x.as_array().unwrap().len()
        && g.as_array()
            .unwrap()
            .iter()
            .zip(x.as_array().unwrap())
            .all(|(a, b)| approx_json(a, b));
    assert!(ok, "{label}\n got {g:#}\nwant {x:#}");
}

const EXPERIMENTS: [(&str, UnitType); 5] = [
    ("AB-1", UnitType::Account),
    ("AB-2", UnitType::Visitor),
    ("AB-3", UnitType::Visitor),
    ("AB-4", UnitType::Account),
    ("AB-5", UnitType::User),
];

// ---------------------------------------------------------------------------------------------
// Pure tests (no ClickHouse).

#[test]
fn data_through_is_the_minimum_over_the_metric_and_exposure_properties() {
    let wm = [
        (1_u16, ts_ms(BASE_MS + 10 * DAY_MS)),
        (2, ts_ms(BASE_MS + 4 * DAY_MS)),
        (3, ts_ms(BASE_MS + 9 * DAY_MS)),
        (99, ts_ms(BASE_MS)),
    ];
    // Two properties: the older of the two; an unrelated property does not count.
    assert_eq!(
        data_through_of(&wm, &[1], &[3]),
        Some(ts_ms(BASE_MS + 9 * DAY_MS))
    );
    assert_eq!(
        data_through_of(&wm, &[1, 2], &[2, 3]),
        Some(ts_ms(BASE_MS + 4 * DAY_MS))
    );
    // A property without a watermark has not been received yet: no answer.
    assert_eq!(data_through_of(&wm, &[1], &[7]), None);
    assert_eq!(data_through_of(&wm, &[], &[]), None);
}

#[test]
fn raw_source_filters_staging_and_internal_before_aggregating() {
    let dbs = Dbs::new("analytics", "dim").unwrap();
    let src = raw_exposure_source(&dbs, "AB-1", 3, UnitType::Visitor, ts_ms(BASE_MS));
    assert_eq!(src.experiment_key, "AB-1");
    assert_eq!(src.phase, 3);
    assert_eq!(src.unit_type, UnitType::Visitor);
    let sql = &src.sql;
    assert!(sql.contains("analytics.experiment_exposures"), "{sql}");
    assert!(sql.contains("environment = 'production'"), "{sql}");
    assert!(sql.contains("is_internal = 0"), "{sql}");
    let where_at = sql.find("WHERE").unwrap();
    let group_at = sql.find("GROUP BY").unwrap();
    assert!(
        sql.find("is_internal").unwrap() > where_at && sql.find("is_internal").unwrap() < group_at
    );
    assert!(sql.contains("HAVING uniqExact(variation_key) = 1"), "{sql}");
    // The `as_of` cutoff is a bound parameter, applied before the aggregation.
    assert!(
        sql.contains("timestamp < {ex_as_of:DateTime64(3, 'UTC')}"),
        "{sql}"
    );
    assert!(sql.find("ex_as_of").unwrap() < group_at);
    assert!(
        src.params
            .iter()
            .any(|p| p.name == "ex_as_of" && p.value == SqlValue::DateTime64(BASE_MS))
    );
    assert!(src.params.iter().any(|p| p.value == SqlValue::UInt16(3)));
}

/// The A/B service builds its source from `exposures_first`, with `abx_as_of`: the raw-table
/// lookups of the property list and of the person ids must cut at it too (inclusive, as its
/// own `first_ts` cutoff is).
#[test]
fn the_raw_lookups_cut_at_the_ab_sources_cutoff() {
    let dbs = Dbs::new("analytics", "dim").unwrap();
    let mut src = raw_exposure_source(&dbs, "AB-1", 3, UnitType::Visitor, ts_ms(BASE_MS));
    src.params = vec![wrapt_analytics_api::SqlParam {
        name: "abx_as_of".into(),
        value: SqlValue::DateTime64(BASE_MS + 5),
    }];
    let c = exposure_properties_sql(&dbs, &src);
    assert!(c.sql.contains("AND timestamp <= "), "{}", c.sql);
    assert!(
        c.params
            .iter()
            .any(|p| p.value == SqlValue::DateTime64(BASE_MS + 5)),
        "{:?}",
        c.params
    );
}

#[test]
fn revenue_facts_outside_the_allow_list_and_unsupported_types_are_refused() {
    let dbs = Dbs::new("analytics", "dim").unwrap();
    let src = raw_exposure_source(&dbs, "AB-1", 1, UnitType::Account, ts_ms(BASE_MS));
    let revenue = spec(
        NS_TOUCAN,
        "sum",
        json!({"source": "revenue", "fact": {"view": "facts", "column": "mrr_cents", "time": "occurred_at"}}),
    );
    let quantile = spec(NS_TOUCAN, "quantile", json!({"event": "purchase"}));
    for (s, code) in [
        (&revenue, "invalid_time_column"),
        (&quantile, "unsupported_metric_type"),
    ] {
        let input = UnitValuesInput {
            spec: s,
            dbs: &dbs,
            unit_type: UnitType::Account,
            exposures: &src,
            window: window(0, 7 * DAY_MIN, false),
            pre_window: None,
            data_through: ts_ms(BASE_MS),
            property_ids: vec![1],
            property_slugs: BTreeMap::new(),
        };
        let err = compile_unit_values(&input).unwrap_err();
        assert_eq!(err.code, code, "{err:?}");
    }
}

#[test]
fn the_compiled_sql_dedupes_excludes_exempt_and_binds_every_value() {
    let dbs = Dbs::new("analytics", "dim").unwrap();
    let src = raw_exposure_source(&dbs, "AB-1", 1, UnitType::Visitor, ts_ms(BASE_MS));
    let s = metric("sum");
    let input = UnitValuesInput {
        spec: &s,
        dbs: &dbs,
        unit_type: UnitType::Visitor,
        exposures: &src,
        window: window(0, 7 * DAY_MIN, true),
        pre_window: Some(duration(7 * DAY_MIN)),
        data_through: ts_ms(BASE_MS),
        property_ids: vec![1],
        property_slugs: BTreeMap::new(),
    };
    let c = compile_unit_values(&input).unwrap();
    assert!(c.sql.starts_with("WITH exposed AS ("), "{}", c.sql);
    assert!(c.sql.contains("LIMIT 1 BY uuid"));
    assert!(c.sql.contains("consent_analytics != 'exempt'"));
    assert!(c.sql.contains("consent_analytics != 'denied'"));
    assert!(c.sql.contains("person_overrides_dict"));
    // The experiment key never appears as SQL text.
    assert!(!c.sql.contains("'AB-1'"));
    assert_eq!(c.data_through, ts_ms(BASE_MS));
    // A source parameter that collides with the compiler's own names is refused.
    let mut clash = src.clone();
    clash.params.push(wrapt_analytics_api::SqlParam {
        name: "p1".into(),
        value: SqlValue::String("x".into()),
    });
    let input = UnitValuesInput {
        exposures: &clash,
        ..input
    };
    assert_eq!(
        compile_unit_values(&input).unwrap_err().code,
        "parameter_clash"
    );
}

// ---------------------------------------------------------------------------------------------
// ClickHouse tests.

#[tokio::test]
async fn unit_values_match_the_reference() {
    let Some(w) = world("ex_reference").await else {
        return;
    };
    let dt = w.fx.data_through_ms;
    let mut nonzero = 0;
    for (key, unit) in EXPERIMENTS {
        let src = source(&w, key, unit);
        for (name, s) in metrics() {
            for (off, len) in [(0, 7 * DAY_MIN), (7 * DAY_MIN, 14 * DAY_MIN)] {
                for pre in [None, Some(7 * DAY_MIN)] {
                    let win = window(off, len, false);
                    let label = format!("{key} {name} off={off} len={len} pre={pre:?}");
                    let got = run_uv(&w, &input(&w, &s, &src, unit, win, pre, dt)).await;
                    let want = reference(&w, &s, key, unit, &win, pre, dt);
                    assert_rows(&label, &got, &want.rows);
                    nonzero += got.iter().filter(|r| r.value > 0.0).count();
                }
            }
        }
    }
    assert!(
        nonzero > 50,
        "the fixture must exercise real values: {nonzero}"
    );
}

#[tokio::test]
async fn windows_zeros_exclusions_and_full_windows() {
    let Some(w) = world("ex_windows").await else {
        return;
    };
    let dt = w.fx.data_through_ms;
    let src = source(&w, "AB-3", UnitType::Visitor);
    let sum = metric("sum");
    let rows = run_uv(
        &w,
        &input(
            &w,
            &sum,
            &src,
            UnitType::Visitor,
            window(0, 7 * DAY_MIN, false),
            Some(7 * DAY_MIN),
            dt,
        ),
    )
    .await;

    // Zeros for exposed units without events.
    let z = row(&rows, "anon-62").unwrap();
    assert_eq!((z.arm.as_str(), z.value), ("treatment", 0.0));
    // Exactly at the window end is out, the last millisecond is in; exempt, denied and staging
    // events are ignored; the earlier internal exposure does not turn anon-61 into a treatment
    // unit or a crossover.
    let a = row(&rows, "anon-61").unwrap();
    assert_eq!(a.arm, "control");
    assert!(close(a.value, 20.0), "{a:?}");
    assert!(close(a.pre_value, 5.0), "{a:?}");
    assert_eq!(a.numerator, a.value);
    assert_eq!(a.denominator, 1.0);
    // A denied exposure is ignored: anon-63 is a treatment unit anchored on day 22.
    let c = row(&rows, "anon-63").unwrap();
    assert_eq!((c.arm.as_str(), c.value), ("treatment", 7.0));
    // Identified later: the outcome under the user's person counts for the anonymous unit.
    assert!(close(row(&rows, "anon-65").unwrap().value, 30.0));
    // The same person on two devices in two arms: neither unit is returned.
    assert!(row(&rows, "anon-66").is_none() && row(&rows, "anon-66b").is_none());
    // Without a pre-period the pre columns are zero.
    let rows0 = run_uv(
        &w,
        &input(
            &w,
            &sum,
            &src,
            UnitType::Visitor,
            window(0, 7 * DAY_MIN, false),
            None,
            dt,
        ),
    )
    .await;
    let a0 = row(&rows0, "anon-61").unwrap();
    assert_eq!(
        (a0.pre_value, a0.pre_numerator, a0.pre_denominator),
        (0.0, 0.0, 0.0)
    );

    // require_full_window: anon-64 is exposed on day 30, its window ends on day 37.
    let day34 = at(34, 0);
    let full = run_uv(
        &w,
        &input(
            &w,
            &sum,
            &src,
            UnitType::Visitor,
            window(0, 7 * DAY_MIN, true),
            None,
            day34,
        ),
    )
    .await;
    assert!(row(&full, "anon-64").is_none());
    assert!(row(&full, "anon-63").is_some());
    let partial = run_uv(
        &w,
        &input(
            &w,
            &sum,
            &src,
            UnitType::Visitor,
            window(0, 7 * DAY_MIN, false),
            None,
            day34,
        ),
    )
    .await;
    assert!(row(&partial, "anon-64").is_some());
    // A window that ends exactly at data_through is complete.
    let src4 = source(&w, "AB-4", UnitType::Account);
    let edge = run_uv(
        &w,
        &input(
            &w,
            &sum,
            &src4,
            UnitType::Account,
            window(0, 7 * DAY_MIN, true),
            None,
            at(27, 9),
        ),
    )
    .await;
    assert!(row(&edge, "xa-1").is_some());
    let before = run_uv(
        &w,
        &input(
            &w,
            &sum,
            &src4,
            UnitType::Account,
            window(0, 7 * DAY_MIN, true),
            None,
            at(27, 9) - 1,
        ),
    )
    .await;
    assert!(row(&before, "xa-1").is_none());

    // CUPED columns for a conversion and a ratio metric.
    let conv = metric("conversion");
    let rows = run_uv(
        &w,
        &input(
            &w,
            &conv,
            &src,
            UnitType::Visitor,
            window(0, 7 * DAY_MIN, false),
            Some(7 * DAY_MIN),
            dt,
        ),
    )
    .await;
    let a = row(&rows, "anon-61").unwrap();
    assert_eq!((a.value, a.pre_value), (1.0, 1.0));
    assert_eq!(row(&rows, "anon-62").unwrap().pre_value, 0.0);
    let ratio = metric("ratio");
    let rows = run_uv(
        &w,
        &input(
            &w,
            &ratio,
            &src,
            UnitType::Visitor,
            window(0, 7 * DAY_MIN, false),
            Some(7 * DAY_MIN),
            dt,
        ),
    )
    .await;
    let a = row(&rows, "anon-61").unwrap();
    assert_eq!((a.numerator, a.denominator), (20.0, 2.0));
    assert_eq!((a.pre_numerator, a.pre_denominator), (5.0, 1.0));
    assert_eq!(a.value, a.numerator);
}

#[tokio::test]
async fn crossovers_and_unit_mapping() {
    let Some(w) = world("ex_units").await else {
        return;
    };
    let dt = w.fx.data_through_ms;
    let conv = metric("conversion");
    let win = window(0, 30 * DAY_MIN, false);

    // AB-2, visitors: person 7 on two devices in two arms is excluded; visitor anon-8, exposed on
    // the site, converts in the app as person 8 (no cookie id) after the signup.
    let src = source(&w, "AB-2", UnitType::Visitor);
    let rows = run_uv(
        &w,
        &input(&w, &conv, &src, UnitType::Visitor, win, None, dt),
    )
    .await;
    assert!(row(&rows, "anon-7").is_none() && row(&rows, "anon-7b").is_none());
    let e = row(&rows, "anon-8").unwrap();
    assert_eq!((e.arm.as_str(), e.value), ("treatment", 1.0));
    assert_eq!(row(&rows, "v-1").unwrap().value, 0.0);
    let diag = diagnostics(&w, &conv, "AB-2", UnitType::Visitor, win, None, dt).await;
    assert_eq!(diag.crossover_units, 2);

    // AB-1, accounts: acme-3 changed arm (a crossover by variation), the staging and internal
    // treatment exposures of acme-1 are dropped, so it stays a control unit.
    let src = source(&w, "AB-1", UnitType::Account);
    let rows = run_uv(
        &w,
        &input(&w, &conv, &src, UnitType::Account, win, None, dt),
    )
    .await;
    assert!(row(&rows, "acme-3").is_none());
    assert_eq!(row(&rows, "acme-1").unwrap().arm, "control");
    assert_eq!(row(&rows, "acme-2").unwrap().arm, "treatment");
    let diag = diagnostics(&w, &conv, "AB-1", UnitType::Account, win, None, dt).await;
    assert_eq!(diag.crossover_units, 1);

    // AB-4: a staging exposure of the other arm and an exempt one are not crossovers.
    let src = source(&w, "AB-4", UnitType::Account);
    let rows = run_uv(
        &w,
        &input(&w, &conv, &src, UnitType::Account, win, None, dt),
    )
    .await;
    assert_eq!(row(&rows, "xa-3").unwrap().arm, "control");
    assert_eq!(row(&rows, "xa-4").unwrap().arm, "control");
    assert_eq!(
        diagnostics(&w, &conv, "AB-4", UnitType::Account, win, None, dt)
            .await
            .crossover_units,
        0
    );

    // AB-5, users: persons 70 and 71 were merged; they sit in two arms, so both are crossovers.
    let src = source(&w, "AB-5", UnitType::User);
    let rows = run_uv(&w, &input(&w, &conv, &src, UnitType::User, win, None, dt)).await;
    assert!(row(&rows, "user-70").is_none() && row(&rows, "user-71").is_none());
    assert_eq!(row(&rows, "user-68").unwrap().value, 1.0);
    assert_eq!(
        diagnostics(&w, &conv, "AB-5", UnitType::User, win, None, dt)
            .await
            .crossover_units,
        2
    );

    // AB-3: the two-device person (two units) and nothing else.
    assert_eq!(
        diagnostics(&w, &conv, "AB-3", UnitType::Visitor, win, None, dt)
            .await
            .crossover_units,
        2
    );
}

async fn diagnostics(
    w: &W,
    s: &MetricSpec,
    key: &str,
    unit: UnitType,
    win: ExposureWindow,
    pre: Option<u64>,
    dt: i64,
) -> Diagnostics {
    let src = source(w, key, unit);
    let (_, diag, _) = run_eval(w, &input(w, s, &src, unit, win, pre, dt), None).await;
    diag
}

async fn run_arms(w: &W, values: &UnitValuesInput<'_>, cap: Option<Cap>) -> Vec<ArmSums> {
    let c = compile_evaluate(&EvaluateInput {
        values: values.clone(),
        cap,
    })
    .unwrap();
    let arms: Vec<ArmSumsRow> = exec_rows(&w.env.handle, &c.arms, &[]).await.unwrap();
    shape_arms(&arms, c.ratio, c.cuped)
}

async fn run_eval(
    w: &W,
    values: &UnitValuesInput<'_>,
    cap: Option<Cap>,
) -> (Vec<ArmSums>, Diagnostics, Vec<ArmUnits>) {
    let c = compile_evaluate(&EvaluateInput {
        values: values.clone(),
        cap,
    })
    .unwrap();
    let h = &w.env.handle;
    let arms: Vec<ArmSumsRow> = exec_rows(h, &c.arms, &[]).await.unwrap();
    let days: Vec<ArmDayRow> = exec_rows(h, &c.exposures_per_day, &[]).await.unwrap();
    let cross: Vec<CountRow> = exec_rows(h, &c.crossovers, &[]).await.unwrap();
    let without: Vec<ArmUnitsRow> = exec_rows(h, &c.units_without_data, &[]).await.unwrap();
    (
        shape_arms(&arms, c.ratio, c.cuped),
        shape_diagnostics(&days, cross.first().map_or(0, |r| r.units)),
        shape_units_without_data(&without),
    )
}

#[tokio::test]
async fn evaluate_sums_caps_and_diagnostics() {
    let Some(w) = world("ex_evaluate").await else {
        return;
    };
    let dt = w.fx.data_through_ms;
    let win = window(0, 14 * DAY_MIN, false);
    for (key, unit) in EXPERIMENTS {
        let src = source(&w, key, unit);
        for (name, s) in metrics() {
            let ratio = name == "ratio";
            // Only the sums depend on the cap; the per-unit rows and the diagnostics do not.
            for (pre, cap) in [
                (None, Cap::Value(25.0)),
                (Some(7 * DAY_MIN), Cap::Percentile(90.0)),
            ] {
                let label = format!("{key} {name} pre={pre:?}");
                let values = input(&w, &s, &src, unit, win, pre, dt);
                let (arms, diag, units_without) = run_eval(&w, &values, None).await;
                let capped = run_arms(&w, &values, Some(cap)).await;
                let uv = run_uv(&w, &values).await;
                let want = reference(&w, &s, key, unit, &win, pre, dt);
                for (cap, arms) in [(None, &arms), (Some(cap), &capped)] {
                    let label = format!("{label} cap={cap:?}");
                    // The sums equal the sums computed in Rust from the per-unit rows ...
                    assert_sums(&label, arms, &arm_sums(&uv, ratio, pre.is_some(), cap));
                    // ... and from the reference evaluator's rows.
                    assert_sums(
                        &label,
                        arms,
                        &arm_sums(&want.rows, ratio, pre.is_some(), cap),
                    );
                }

                assert_eq!(diag.crossover_units, want.crossover_units, "{label}");
                let days: BTreeMap<(String, String), u64> = diag
                    .exposures_per_day
                    .iter()
                    .map(|d| ((d.arm.clone(), d.date.clone()), d.exposures))
                    .collect();
                assert_eq!(days, want.exposures_per_day, "{label}");
                let without: BTreeMap<String, u64> = units_without
                    .iter()
                    .map(|a| (a.arm.clone(), a.units))
                    .collect();
                let expected: BTreeMap<String, u64> = want
                    .units_without_data
                    .iter()
                    .filter(|(_, n)| **n > 0)
                    .map(|(a, n)| (a.clone(), *n))
                    .collect();
                assert_eq!(without, expected, "{label}");
            }
        }
    }

    // A cap really caps: AB-4 sum, treatment arm has 5 + 6 + 7 = 18 uncapped, 11 at a cap of 5.5.
    let s = metric("sum");
    let src = source(&w, "AB-4", UnitType::Account);
    let values = input(&w, &s, &src, UnitType::Account, win, None, dt);
    let plain = run_arms(&w, &values, None).await;
    let capped = run_arms(&w, &values, Some(Cap::Value(5.5))).await;
    let treatment = |a: &[ArmSums]| a.iter().find(|x| x.arm == "treatment").unwrap().sum;
    assert!(close(treatment(&plain), 18.0), "{plain:?}");
    assert!(close(treatment(&capped), 5.5), "{capped:?}");
}

#[tokio::test]
async fn a_source_with_only_the_four_columns_still_yields_persons_from_the_metadata() {
    let Some(w) = world("ex_hand_source").await else {
        return;
    };
    let dt = w.fx.data_through_ms;
    let a = w.env.analytics();
    // What DT10's `exposures_first` returns: the four columns and nothing else.
    let hand = ExposureSource {
        experiment_key: "AB-2".into(),
        phase: 1,
        unit_type: UnitType::Visitor,
        sql: format!(
            "SELECT namespace, unit_id, argMin(variation_key, timestamp) AS arm, \
             min(timestamp) AS anchor_ts FROM {a}.experiment_exposures \
             WHERE experiment_key = 'AB-2' AND phase = 1 AND unit_type = 'visitor' \
             AND environment = 'production' AND is_internal = 0 \
             GROUP BY namespace, unit_id HAVING uniqExact(variation_key) = 1"
        ),
        params: Vec::new(),
    };
    let raw = source(&w, "AB-2", UnitType::Visitor);
    let conv = metric("conversion");
    let win = window(0, 30 * DAY_MIN, false);
    let from_hand = run_uv(
        &w,
        &input(&w, &conv, &hand, UnitType::Visitor, win, None, dt),
    )
    .await;
    let from_raw = run_uv(
        &w,
        &input(&w, &conv, &raw, UnitType::Visitor, win, None, dt),
    )
    .await;
    assert_rows("hand source", &from_hand, &from_raw);
    // anon-8 converts under its person; anon-7 and anon-7b are still found as one person.
    assert_eq!(row(&from_hand, "anon-8").unwrap().value, 1.0);
    assert!(row(&from_hand, "anon-7").is_none());
}

#[tokio::test]
async fn exposure_properties_ignore_internal_and_staging_exposures() {
    let Some(w) = world("ex_properties").await else {
        return;
    };
    // AB-3's internal exposure came from property 99; the production ones from property 1.
    let src = source(&w, "AB-3", UnitType::Visitor);
    let c = exposure_properties_sql(&w.dbs, &src);
    let mut rows: Vec<PropertyRow> = exec_rows(&w.env.handle, &c, &[]).await.unwrap();
    rows.sort_by_key(|r| r.property_id);
    assert_eq!(
        rows.iter().map(|r| r.property_id).collect::<Vec<_>>(),
        vec![PROP_TOUCAN]
    );
}

#[tokio::test]
async fn the_compiled_sql_composes_into_the_snapshot_query() {
    let Some(w) = world("ex_snapshot").await else {
        return;
    };
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Snap {
        arm: String,
        n: u64,
        s: f64,
    }
    let dt = w.fx.data_through_ms;
    let s = metric("sum");
    let src = source(&w, "AB-4", UnitType::Account);
    let values = input(
        &w,
        &s,
        &src,
        UnitType::Account,
        window(0, 14 * DAY_MIN, false),
        Some(7 * DAY_MIN),
        dt,
    );
    let c = compile_unit_values(&values).unwrap();
    let wrapped = Compiled {
        sql: format!(
            "WITH uv AS ({}) SELECT arm, count() AS n, sum(value) AS s FROM uv GROUP BY arm ORDER BY arm",
            c.sql
        ),
        params: c.params,
    };
    let got: Vec<Snap> = exec_rows(&w.env.handle, &wrapped, &[]).await.unwrap();
    let uv = run_uv(&w, &values).await;
    let want = arm_sums(&uv, false, false, None);
    assert_eq!(got.len(), want.len());
    for (g, x) in got.iter().zip(&want) {
        assert_eq!((g.arm.as_str(), g.n), (x.arm.as_str(), x.n));
        assert!(close(g.s, x.sum), "{g:?} {x:?}");
    }
}

/// DT4a review M2 at the compiler level: the exposure source of an `as_of` ignores later
/// exposures (a new unit, a late opposite-arm exposure) before it aggregates.
#[tokio::test]
async fn exposures_after_as_of_change_nothing() {
    let Some(w) = world("ex_as_of").await else {
        return;
    };
    let mut g = Gen(300_000);
    let none = |_: &mut Ev| {};
    let as_of = at(30, 0);
    let expose = |g: &mut Gen, variation: (&str, u8), unit: &str, ts: i64| {
        g.exposure("AB-9", variation, "account", unit, Uuid::nil(), ts, &none)
    };
    // `kept` is exposed to control before as_of; `solo` to treatment before as_of.
    w.env
        .insert_events(&[
            expose(&mut g, ("control", 0), "kept", at(20, 9)),
            expose(&mut g, ("treatment", 1), "solo", at(21, 9)),
        ])
        .await;
    let conv = metric("conversion");
    let win = window(0, 7 * DAY_MIN, false);
    let evaluate = || async {
        let src = raw_exposure_source(&w.dbs, "AB-9", 1, UnitType::Account, ts_ms(as_of));
        let rows = run_uv(
            &w,
            &input(&w, &conv, &src, UnitType::Account, win, None, as_of),
        )
        .await;
        let diag = {
            let (_, diag, _) = run_eval(
                &w,
                &input(&w, &conv, &src, UnitType::Account, win, None, as_of),
                None,
            )
            .await;
            diag
        };
        let props = {
            let c = exposure_properties_sql(&w.dbs, &src);
            let r: Vec<PropertyRow> = exec_rows(&w.env.handle, &c, &[]).await.unwrap();
            r.into_iter().map(|p| p.property_id).collect::<Vec<_>>()
        };
        (rows, diag, props)
    };
    let before = evaluate().await;
    assert_eq!(
        before
            .0
            .iter()
            .map(|r| r.unit_id.as_str())
            .collect::<Vec<_>>(),
        vec!["kept", "solo"]
    );

    // After as_of: a new unit (a), the opposite arm for `kept` (b), and a new property.
    w.env
        .insert_events(&[
            expose(&mut g, ("treatment", 1), "late", at(31, 9)),
            expose(&mut g, ("treatment", 1), "kept", at(32, 9)),
            {
                let mut e = expose(&mut g, ("treatment", 1), "other-prop", at(33, 9));
                e.property_id = PROP_OTHER;
                e
            },
        ])
        .await;
    let after = evaluate().await;
    let ids = |r: &[UvRefRow]| {
        r.iter()
            .map(|x| (x.unit_id.clone(), x.arm.clone()))
            .collect::<Vec<_>>()
    };
    // (a) no unit added with zero outcomes, (b) `kept` stays in control, (c) nothing changed.
    assert_eq!(
        ids(&after.0),
        vec![
            ("kept".to_owned(), "control".to_owned()),
            ("solo".to_owned(), "treatment".to_owned())
        ]
    );
    assert_eq!(ids(&after.0), ids(&before.0));
    assert_eq!(after.1, before.1, "diagnostics follow the same cutoff");
    assert_eq!(after.1.crossover_units, 0);
    assert_eq!(
        after.2, before.2,
        "data_through properties follow the cutoff"
    );
    // The next evaluation, at a later as_of, sees them (and the crossover).
    let later = raw_exposure_source(&w.dbs, "AB-9", 1, UnitType::Account, ts_ms(at(40, 0)));
    let rows = run_uv(
        &w,
        &input(&w, &conv, &later, UnitType::Account, win, None, at(40, 0)),
    )
    .await;
    assert_eq!(
        rows.iter().map(|r| r.unit_id.as_str()).collect::<Vec<_>>(),
        vec!["late", "other-prop", "solo"]
    );
}
