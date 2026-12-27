//! Ad hoc trend and breakdown (plan DT4 A7, D10 to D12, D18): the compiled SQL returns what the
//! naive reference evaluator computes over the same fixture rows, with breakdowns, filters,
//! grains, the explorer opt-outs and a formula; the explorer does not dedupe. One set of numbers
//! is pinned by hand on the `pin` namespace. Needs `WRAPT_TEST_CLICKHOUSE_*`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::too_many_arguments
)]

use crate::fixture;
use crate::reference;

use serde_json::{Value, json};
use wrapt_analytics::compile::trend::{
    BreakdownInput, BreakdownSqlRow, TrendInput, TrendRow, compile_breakdown, compile_trend,
    shape_breakdown, shape_trend,
};
use wrapt_analytics::compile::{Dbs, exec_rows};
use wrapt_analytics_api::{BreakdownQuery, Series, TrendQuery};
use wrapt_core::Timestamp;

use fixture::{DATA_THROUGH_MS, Env, Fixture, NS_PIN, NS_TOUCAN, build};
use reference::{TrendRef, TrendRefRow, breakdown_rows, trend_rows};

struct World {
    env: Env,
    fx: Fixture,
    dbs: Dbs,
}

async fn world(name: &str) -> Option<World> {
    let env = Env::new(name).await?;
    let fx = build();
    env.load(&fx).await;
    let dbs = env.compile_dbs();
    Some(World { env, fx, dbs })
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn ms(text: &str) -> i64 {
    ts(text).as_jiff().as_millisecond()
}

const FROM: &str = "2026-08-03T00:00:00Z";
const TO: &str = "2026-10-12T00:00:00Z";

fn series(id: &str, event: Value, measure: Value) -> Value {
    json!({"id": id, "event": event, "measure": measure})
}

fn trend(series: Vec<Value>, grain: &str) -> Value {
    json!({
        "series": series, "grain": grain,
        "range": {"from": FROM, "to": TO},
    })
}

fn with(mut q: Value, extra: Value) -> Value {
    let Value::Object(map) = extra else {
        panic!("an object")
    };
    for (key, value) in map {
        q[key] = value;
    }
    q
}

fn input<'a>(
    w: &'a World,
    query: &'a TrendQuery,
    namespace: &'a str,
    tz: &'a str,
    from: &str,
    to: &str,
) -> TrendInput<'a> {
    TrendInput {
        query,
        dbs: &w.dbs,
        namespace,
        property_ids: w.fx.property_ids(namespace),
        property_slugs: w.fx.property_slugs(),
        timezone: tz,
        from: ts(from),
        to: ts(to),
    }
}

struct Run {
    rows: Vec<TrendRow>,
    series: Vec<Series>,
}

#[allow(clippy::too_many_arguments)]
async fn run_trend(
    w: &World,
    label: &str,
    q: &Value,
    namespace: &str,
    tz: &str,
    from: &str,
    to: &str,
) -> Run {
    let query: TrendQuery = serde_json::from_value(q.clone()).unwrap();
    let compiled = compile_trend(&input(w, &query, namespace, tz, from, to))
        .unwrap_or_else(|e| panic!("{label}: compile: {e:?}"));
    let mut rows: Vec<TrendRow> = exec_rows(&w.env.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{label}: {e}\n{}", compiled.compiled.sql));
    rows.sort_by(|a, b| (a.k, a.bucket, &a.sa, &a.sb).cmp(&(b.k, b.bucket, &b.sa, &b.sb)));
    let want = trend_rows(
        &w.fx,
        &TrendRef {
            query: &query,
            namespace,
            tz,
            from_ms: ms(from),
            to_ms: ms(to),
        },
    );
    assert_eq!(
        rows.len(),
        want.len(),
        "{label}: row count\nclickhouse: {rows:#?}\nreference: {want:#?}\n{}",
        compiled.compiled.sql
    );
    for (got, want) in rows.iter().zip(&want) {
        let same = got.k == want.k
            && got.bucket == want.bucket
            && got.sa == want.sa
            && got.sb == want.sb
            && (got.numerator - want.numerator).abs() < 1e-9
            && (got.denominator - want.denominator).abs() < 1e-9
            && got.units == want.units;
        assert!(
            same,
            "{label}: {got:?} != {want:?}\n{}",
            compiled.compiled.sql
        );
    }
    let data_through = jiff::Timestamp::from_millisecond(DATA_THROUGH_MS).unwrap();
    let shaped = shape_trend(&compiled.shape, &rows, Timestamp::from(data_through));
    Run {
        rows,
        series: shaped,
    }
}

fn values(s: &Series) -> Vec<Option<f64>> {
    s.points.iter().map(|p| p.value).collect()
}

fn _unused(_: TrendRefRow) {}

#[tokio::test]
async fn trends_match_the_reference() {
    let Some(w) = world("adhoc_trend").await else {
        return;
    };
    let purchase = || json!("purchase");
    let all_measures = || {
        vec![
            series("A", purchase(), json!({"type": "count"})),
            series("B", purchase(), json!({"type": "unique", "unit": "user"})),
            series(
                "C",
                purchase(),
                json!({"type": "sum", "property": "properties.amount"}),
            ),
            series(
                "D",
                purchase(),
                json!({"type": "mean", "property": "properties.amount"}),
            ),
            series(
                "E",
                purchase(),
                json!({"type": "mean", "property": "properties.amount", "unit": "account"}),
            ),
            series(
                "F",
                json!({"any_of": ["signup", "workspace_created", "$pageview"]}),
                json!({"type": "unique", "unit": "visitor"}),
            ),
        ]
    };
    let mut total_rows = 0;
    for grain in ["day", "week", "month"] {
        let r = run_trend(
            &w,
            &format!("all measures/{grain}"),
            &trend(all_measures(), grain),
            NS_TOUCAN,
            "UTC",
            FROM,
            TO,
        )
        .await;
        total_rows += r.rows.len();
    }
    assert!(total_rows > 100, "the fixture produces data: {total_rows}");

    let breakdowns: [(&str, Vec<&str>); 5] = [
        ("one", vec!["country"]),
        ("two", vec!["country", "device_type"]),
        ("property", vec!["properties.source"]),
        ("dimension", vec!["account.plan"]),
        ("fold", vec!["path"]),
    ];
    for (name, fields) in breakdowns {
        let q = with(trend(all_measures(), "week"), json!({"breakdown": fields}));
        run_trend(
            &w,
            &format!("breakdown {name}"),
            &q,
            NS_TOUCAN,
            "UTC",
            FROM,
            TO,
        )
        .await;
    }
    let fold = run_trend(
        &w,
        "breakdown fold has other",
        &with(
            trend(
                vec![series("A", json!("$pageview"), json!({"type": "count"}))],
                "month",
            ),
            json!({"breakdown": ["path"]}),
        ),
        NS_TOUCAN,
        "UTC",
        FROM,
        TO,
    )
    .await;
    assert!(
        fold.series.iter().any(|s| s.segment["path"] == "other"),
        "more than 20 paths fold into other"
    );
    let last = fold.series.last().unwrap();
    assert_eq!(last.segment["path"], "other", "other sorts last");
    assert!(fold.series.len() <= 21);

    // Filters on the query and on one series, other timezones and the hour grain.
    let filtered = with(
        trend(
            vec![
                with(
                    series("A", purchase(), json!({"type": "count"})),
                    json!({"filters": [{"field": "properties.source", "op": "neq", "value": "demo"}]}),
                ),
                series("B", json!("signup"), json!({"type": "count"})),
            ],
            "day",
        ),
        json!({"filters": [{"field": "account.plan", "op": "neq", "value": "free"}]}),
    );
    run_trend(
        &w,
        "filters berlin day",
        &filtered,
        NS_TOUCAN,
        "Europe/Berlin",
        "2026-09-01T00:00:00Z",
        "2026-09-30T00:00:00Z",
    )
    .await;
    let hourly = trend(
        vec![
            series("A", json!("signup"), json!({"type": "count"})),
            series("B", json!("$pageview"), json!({"type": "count"})),
        ],
        "hour",
    );
    let hours = run_trend(
        &w,
        "hour berlin",
        &hourly,
        NS_TOUCAN,
        "Europe/Berlin",
        "2026-08-04T00:00:00Z",
        "2026-08-14T00:00:00Z",
    )
    .await;
    assert_eq!(hours.series[0].points.len(), 240);
    run_trend(
        &w,
        "hour kolkata",
        &hourly,
        NS_TOUCAN,
        "Asia/Kolkata",
        "2026-08-04T00:00:00Z",
        "2026-08-06T00:00:00Z",
    )
    .await;
    run_trend(
        &w,
        "week berlin across the end of summer time",
        &trend(all_measures(), "week"),
        NS_TOUCAN,
        "Europe/Berlin",
        "2026-10-05T00:00:00Z",
        "2026-11-02T00:00:00Z",
    )
    .await;

    // The opt-outs apply to the explorer: internal traffic and another environment.
    let internal = with(
        trend(
            vec![series("A", json!("signup"), json!({"type": "count"}))],
            "week",
        ),
        json!({"include_internal": true}),
    );
    let with_internal = run_trend(
        &w,
        "include_internal",
        &internal,
        NS_TOUCAN,
        "UTC",
        FROM,
        TO,
    )
    .await;
    let without = run_trend(
        &w,
        "default",
        &trend(
            vec![series("A", json!("signup"), json!({"type": "count"}))],
            "week",
        ),
        NS_TOUCAN,
        "UTC",
        FROM,
        TO,
    )
    .await;
    let total = |r: &Run| {
        r.series[0]
            .points
            .iter()
            .filter_map(|p| p.value)
            .sum::<f64>()
    };
    assert!(
        total(&with_internal) > total(&without),
        "the internal signup is counted only with the opt-out"
    );
    let staging = with(
        trend(
            vec![series(
                "A",
                json!("experiment_exposure"),
                json!({"type": "count"}),
            )],
            "month",
        ),
        json!({"environment": "staging"}),
    );
    let staged = run_trend(&w, "staging", &staging, NS_TOUCAN, "UTC", FROM, TO).await;
    assert_eq!(
        staged.series[0]
            .points
            .iter()
            .filter_map(|p| p.value)
            .sum::<f64>(),
        1.0
    );

    // A formula over two series, per breakdown value.
    let formula = with(
        trend(
            vec![
                series("A", purchase(), json!({"type": "count"})),
                series("B", json!("signup"), json!({"type": "count"})),
            ],
            "week",
        ),
        json!({"formula": "A / B * 100", "breakdown": ["country"]}),
    );
    let f = run_trend(&w, "formula", &formula, NS_TOUCAN, "UTC", FROM, TO).await;
    let ids: Vec<Option<&str>> = f.series.iter().map(|s| s.id.as_deref()).collect();
    assert_eq!(ids.iter().filter(|i| **i == Some("A")).count(), 4);
    let formulas: Vec<&Series> = f
        .series
        .iter()
        .filter(|s| s.id.as_deref() == Some("formula"))
        .collect();
    assert_eq!(formulas.len(), 4, "one formula series per country");
    assert_eq!(f.series.last().unwrap().id.as_deref(), Some("formula"));
    for formula in formulas {
        let a = f
            .series
            .iter()
            .find(|s| s.id.as_deref() == Some("A") && s.segment == formula.segment)
            .unwrap();
        let b = f
            .series
            .iter()
            .find(|s| s.id.as_deref() == Some("B") && s.segment == formula.segment)
            .unwrap();
        for ((fp, ap), bp) in formula.points.iter().zip(&a.points).zip(&b.points) {
            let want = match (ap.value, bp.value) {
                (Some(x), Some(y)) if y != 0.0 => Some(x / y * 100.0),
                _ => None,
            };
            assert_eq!(fp.value, want);
            assert_eq!(fp.t, ap.t);
            assert_eq!((fp.numerator, fp.denominator, fp.units), (None, None, None));
        }
    }
}

#[tokio::test]
async fn pinned_trend_numbers_checked_by_hand() {
    let Some(w) = world("adhoc_trend_pin").await else {
        return;
    };
    let range = ("2026-09-07T00:00:00Z", "2026-09-21T00:00:00Z");
    let purchase = || json!("purchase");
    let q = with(
        trend(
            vec![
                series("A", purchase(), json!({"type": "count"})),
                series(
                    "B",
                    purchase(),
                    json!({"type": "sum", "property": "properties.amount"}),
                ),
                series(
                    "C",
                    purchase(),
                    json!({"type": "unique", "unit": "account"}),
                ),
                series("D", purchase(), json!({"type": "unique", "unit": "user"})),
                series(
                    "E",
                    purchase(),
                    json!({"type": "mean", "property": "properties.amount"}),
                ),
                series("F", json!("signup"), json!({"type": "count"})),
            ],
            "week",
        ),
        json!({"range": {"from": range.0, "to": range.1}, "formula": "A / F"}),
    );
    let r = run_trend(&w, "pin", &q, NS_PIN, "UTC", range.0, range.1).await;
    let by_id = |id: &str| {
        r.series
            .iter()
            .find(|s| s.id.as_deref() == Some(id))
            .unwrap_or_else(|| panic!("series {id}"))
    };
    // Week 1: A buys twice at one millisecond (10, 20), D (merged into A) buys 1; the bot and
    // the internal purchases are out. Week 2: B's purchase of 5 arrives twice and the explorer
    // counts both rows (no dedupe), C buys 30.
    assert_eq!(values(by_id("A")), [Some(3.0), Some(3.0)]);
    assert_eq!(values(by_id("B")), [Some(31.0), Some(40.0)]);
    assert_eq!(values(by_id("C")), [Some(1.0), Some(2.0)]);
    assert_eq!(values(by_id("D")), [Some(1.0), Some(2.0)]);
    let mean = values(by_id("E"));
    assert!((mean[0].unwrap() - 31.0 / 3.0).abs() < 1e-12);
    assert!((mean[1].unwrap() - 40.0 / 3.0).abs() < 1e-12);
    assert_eq!(values(by_id("F")), [Some(3.0), Some(0.0)]);
    // A / F: 3 / 3 in week 1, and a division by zero (no signups) in week 2.
    assert_eq!(values(by_id("formula")), [Some(1.0), None]);
    assert!(by_id("A").points.iter().all(|p| p.complete));

    // The opt-out brings back the internal purchase of 100 (and nothing else).
    let q = with(
        trend(
            vec![
                series("A", purchase(), json!({"type": "count"})),
                series(
                    "B",
                    purchase(),
                    json!({"type": "sum", "property": "properties.amount"}),
                ),
            ],
            "week",
        ),
        json!({"range": {"from": range.0, "to": range.1}, "include_internal": true}),
    );
    let r = run_trend(&w, "pin internal", &q, NS_PIN, "UTC", range.0, range.1).await;
    assert_eq!(values(&r.series[0]), [Some(4.0), Some(3.0)]);
    assert_eq!(values(&r.series[1]), [Some(131.0), Some(40.0)]);
    // Another environment: nothing there.
    let q = with(
        trend(
            vec![series("A", purchase(), json!({"type": "count"}))],
            "week",
        ),
        json!({"range": {"from": range.0, "to": range.1}, "environment": "staging"}),
    );
    let r = run_trend(&w, "pin staging", &q, NS_PIN, "UTC", range.0, range.1).await;
    assert_eq!(values(&r.series[0]), [Some(0.0), Some(0.0)]);
}

async fn run_breakdown(
    w: &World,
    label: &str,
    q: &Value,
    namespace: &str,
    from: &str,
    to: &str,
) -> Vec<wrapt_analytics_api::BreakdownRow> {
    let query: BreakdownQuery = serde_json::from_value(q.clone()).unwrap();
    let compiled = compile_breakdown(&BreakdownInput {
        query: &query,
        dbs: &w.dbs,
        namespace,
        property_ids: w.fx.property_ids(namespace),
        property_slugs: w.fx.property_slugs(),
        from: ts(from),
        to: ts(to),
    })
    .unwrap_or_else(|e| panic!("{label}: compile: {e:?}"));
    let rows: Vec<BreakdownSqlRow> = exec_rows(&w.env.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{label}: {e}\n{}", compiled.compiled.sql));
    let mut want = breakdown_rows(&w.fx, &query, namespace, ms(from), ms(to));
    want.truncate(compiled.shape.limit as usize);
    assert_eq!(
        rows.len(),
        want.len(),
        "{label}: row count\n{rows:#?}\n{want:#?}"
    );
    for (got, want) in rows.iter().zip(&want) {
        assert!(
            got.sa == want.sa
                && got.sb == want.sb
                && (got.value - want.value).abs() < 1e-9
                && got.units == want.units,
            "{label}: {got:?} != {want:?}\n{}",
            compiled.compiled.sql
        );
    }
    shape_breakdown(&compiled.shape, &rows)
}

#[tokio::test]
async fn breakdowns_match_the_reference_and_the_pinned_numbers() {
    let Some(w) = world("adhoc_breakdown").await else {
        return;
    };
    let purchase = || json!("purchase");
    let base = |measure: Value, fields: Vec<&str>| {
        json!({
            "measure": {"id": "A", "event": purchase(), "measure": measure},
            "fields": fields,
            "range": {"from": FROM, "to": TO},
        })
    };
    for (name, measure) in [
        ("count", json!({"type": "count"})),
        ("unique user", json!({"type": "unique", "unit": "user"})),
        (
            "sum",
            json!({"type": "sum", "property": "properties.amount"}),
        ),
        (
            "mean",
            json!({"type": "mean", "property": "properties.amount"}),
        ),
        (
            "mean per account",
            json!({"type": "mean", "property": "properties.amount", "unit": "account"}),
        ),
    ] {
        for fields in [vec!["country"], vec!["properties.source", "device_type"]] {
            run_breakdown(
                &w,
                &format!("{name}/{fields:?}"),
                &base(measure.clone(), fields),
                NS_TOUCAN,
                FROM,
                TO,
            )
            .await;
        }
    }
    let limited = with(
        base(json!({"type": "count"}), vec!["path"]),
        json!({
            "measure": {"id": "A", "event": "$pageview", "measure": {"type": "count"}},
            "limit": 5,
        }),
    );
    let rows = run_breakdown(&w, "limit", &limited, NS_TOUCAN, FROM, TO).await;
    assert_eq!(rows.len(), 5);
    assert!(rows.windows(2).all(|p| p[0].value >= p[1].value));
    let internal = with(
        base(json!({"type": "count"}), vec!["account.plan"]),
        json!({"include_internal": true, "filters": [{"field": "properties.source", "op": "is_set"}]}),
    );
    run_breakdown(&w, "internal and filters", &internal, NS_TOUCAN, FROM, TO).await;

    // Pinned: purchases of the `pin` namespace by account plan over both weeks; the duplicated
    // row counts twice. a1 (team): A twice, B twice = 4; a2 (free): C = 1; D has no account.
    let pin = json!({
        "measure": {"id": "A", "event": "purchase", "measure": {"type": "count"}},
        "fields": ["account.plan"],
        "range": {"from": "2026-09-07T00:00:00Z", "to": "2026-09-21T00:00:00Z"},
    });
    let rows = run_breakdown(
        &w,
        "pin",
        &pin,
        NS_PIN,
        "2026-09-07T00:00:00Z",
        "2026-09-21T00:00:00Z",
    )
    .await;
    let got: Vec<(String, Option<f64>)> = rows
        .iter()
        .map(|r| (r.values["account.plan"].clone(), r.value))
        .collect();
    assert_eq!(
        got,
        [
            ("team".to_owned(), Some(4.0)),
            ("(none)".to_owned(), Some(1.0)),
            ("free".to_owned(), Some(1.0)),
        ]
    );
}
