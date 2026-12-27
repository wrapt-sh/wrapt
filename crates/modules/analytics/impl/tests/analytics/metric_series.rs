//! Metric series against ClickHouse (plan DT4 A6, D7, D8, D10, D11, D18, D21): the compiled SQL
//! returns what the naive reference evaluator computes over the same fixture rows, for the seven
//! metric types and the five units, with segments, filters, grains and timezones; one number per
//! type is pinned by hand on the `pin` namespace. Needs `WRAPT_TEST_CLICKHOUSE_*` (the tests
//! skip without it and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::fixture;
use crate::reference;

use serde_json::{Value, json};
use wrapt_analytics::compile::metric::{MetricInput, MetricRow, compile_metric, shape_series};
use wrapt_analytics::compile::{Dbs, exec_rows};
use wrapt_analytics_api::{Filter, FilterOp, Grain, MetricSpec};
use wrapt_core::Timestamp;

use fixture::{Env, Fixture, NS_PIN, NS_QUINCE, NS_TOUCAN, build};
use reference::{RefQuery, RefRow, metric_rows};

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

fn filter(field: &str, op: FilterOp, value: Option<Value>) -> Filter {
    Filter {
        field: field.to_owned(),
        op,
        value,
    }
}

const FROM: &str = "2026-08-03T00:00:00Z";
const TO: &str = "2026-10-12T00:00:00Z";
const UNITS: [&str; 5] = ["account", "company", "user", "visitor", "session"];

fn base(namespace: &str, metric_type: &str, unit: &str) -> Value {
    json!({
        "slug": "m_test", "name": "Test", "source": "product", "namespace": namespace,
        "type": metric_type, "unit": unit, "grain": "week",
    })
}

fn with(mut spec: Value, extra: Value) -> Value {
    let Value::Object(map) = extra else {
        panic!("an object")
    };
    for (key, value) in map {
        spec[key] = value;
    }
    spec
}

fn event_specs(namespace: &str, unit: &str) -> Vec<(String, Value)> {
    let b = |t: &str| base(namespace, t, unit);
    vec![
        (
            "count".into(),
            with(b("count"), json!({"event": "purchase"})),
        ),
        (
            "sum".into(),
            with(
                b("sum"),
                json!({"event": "purchase", "property": "properties.amount"}),
            ),
        ),
        (
            "mean".into(),
            with(
                b("mean"),
                json!({"event": "purchase", "property": "properties.amount"}),
            ),
        ),
        (
            "unique".into(),
            with(b("unique"), json!({"event": "purchase"})),
        ),
        (
            "unique_any_of".into(),
            with(
                b("unique"),
                json!({"event": {"any_of": ["purchase", "signup", "$pageview"]}}),
            ),
        ),
        (
            "ratio".into(),
            with(
                b("ratio"),
                json!({
                    "numerator": {"type": "count", "event": "purchase"},
                    "denominator": {"type": "unique", "event": ["signup", "workspace_created"]},
                }),
            ),
        ),
        (
            "ratio_sum_count".into(),
            with(
                b("ratio"),
                json!({
                    "numerator": {"type": "sum", "event": "purchase", "property": "properties.amount",
                        "filters": [{"field": "properties.source", "op": "neq", "value": "demo"}]},
                    "denominator": {"type": "count", "event": "purchase"},
                }),
            ),
        ),
    ]
}

fn cohort_specs(namespace: &str, unit: &str) -> Vec<(String, Value)> {
    let b = |t: &str| base(namespace, t, unit);
    vec![
        (
            "conversion".into(),
            with(
                b("conversion"),
                json!({
                    "population": {"anchor": {"event": "signup"}},
                    "outcome": {"event": "purchase"},
                    "window": {"from": "anchor", "length": "14d"},
                }),
            ),
        ),
        (
            "conversion_filtered".into(),
            with(
                b("conversion"),
                json!({
                    "population": {"anchor": {"event": ["signup", "workspace_created"]}},
                    "outcome": {"event": "import_started",
                        "filters": [{"field": "properties.source", "op": "neq", "value": "demo"}]},
                    "window": {"from": "anchor", "length": "3d"},
                }),
            ),
        ),
        (
            "retention".into(),
            with(
                b("retention"),
                json!({
                    "population": {"anchor": {"event": "signup"}},
                    "outcome": {"event": ["import_started", "purchase"]},
                    "window": {"from": "anchor", "offset": "7d", "length": "7d"},
                }),
            ),
        ),
    ]
}

struct Case {
    label: String,
    spec: Value,
    segments: Vec<&'static str>,
    filters: Vec<Filter>,
    grain: Grain,
    tz: &'static str,
    from: &'static str,
    to: &'static str,
}

impl Case {
    fn new(label: impl Into<String>, spec: Value) -> Self {
        Self {
            label: label.into(),
            spec,
            segments: Vec::new(),
            filters: Vec::new(),
            grain: Grain::Week,
            tz: "UTC",
            from: FROM,
            to: TO,
        }
    }

    fn segments(mut self, segments: &[&'static str]) -> Self {
        self.segments = segments.to_vec();
        self
    }

    fn filters(mut self, filters: Vec<Filter>) -> Self {
        self.filters = filters;
        self
    }

    fn grain(mut self, grain: Grain, tz: &'static str) -> Self {
        self.grain = grain;
        self.tz = tz;
        self
    }

    fn range(mut self, from: &'static str, to: &'static str) -> Self {
        self.from = from;
        self.to = to;
        self
    }
}

fn input_for<'a>(
    w: &'a World,
    spec: &'a MetricSpec,
    segments: &'a [String],
    c: &'a Case,
) -> MetricInput<'a> {
    MetricInput {
        spec,
        dbs: &w.dbs,
        property_ids: w.fx.property_ids(&spec.namespace),
        property_slugs: w.fx.property_slugs(),
        segments,
        filters: &c.filters,
        grain: c.grain,
        timezone: c.tz,
        from: ts(c.from),
        to: ts(c.to),
    }
}

fn from_ref(rows: Vec<RefRow>) -> Vec<(u32, String, String, f64, f64, u64, u64)> {
    rows.into_iter()
        .map(|r| {
            (
                r.bucket,
                r.sa,
                r.sb,
                r.numerator,
                r.denominator,
                r.units,
                r.cookieless_units,
            )
        })
        .collect()
}

fn from_ch(rows: Vec<MetricRow>) -> Vec<(u32, String, String, f64, f64, u64, u64)> {
    rows.into_iter()
        .map(|r| {
            (
                r.bucket,
                r.sa,
                r.sb,
                r.numerator,
                r.denominator,
                r.units,
                r.cookieless_units,
            )
        })
        .collect()
}

/// Runs the case on ClickHouse and in the reference and asserts the rows are equal; returns them.
async fn check(w: &World, c: &Case) -> Vec<MetricRow> {
    let spec: MetricSpec = serde_json::from_value(c.spec.clone()).unwrap();
    let segments: Vec<String> = c.segments.iter().map(|s| (*s).to_owned()).collect();
    let compiled = compile_metric(&input_for(w, &spec, &segments, c))
        .unwrap_or_else(|e| panic!("{}: compile: {e:?}", c.label));
    let mut got: Vec<MetricRow> = exec_rows(&w.env.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{}: {e}\n{}", c.label, compiled.compiled.sql));
    got.sort_by(|a, b| (a.bucket, &a.sa, &a.sb).cmp(&(b.bucket, &b.sa, &b.sb)));
    let want = metric_rows(
        &w.fx,
        &RefQuery {
            spec: &spec,
            segments: &c
                .segments
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>(),
            filters: &c.filters,
            tz: c.tz,
            grain: c.grain,
            from_ms: ts(c.from).as_jiff().as_millisecond(),
            to_ms: ts(c.to).as_jiff().as_millisecond(),
        },
    );
    let (g, r) = (from_ch(got.clone()), from_ref(want));
    assert_eq!(
        g.len(),
        r.len(),
        "{}: row count\nclickhouse: {g:#?}\nreference: {r:#?}\n{}",
        c.label,
        compiled.compiled.sql
    );
    for (got_row, want_row) in g.iter().zip(&r) {
        let same = got_row.0 == want_row.0
            && got_row.1 == want_row.1
            && got_row.2 == want_row.2
            && (got_row.3 - want_row.3).abs() < 1e-9
            && (got_row.4 - want_row.4).abs() < 1e-9
            && got_row.5 == want_row.5
            && got_row.6 == want_row.6;
        assert!(
            same,
            "{}: {got_row:?} != {want_row:?}\n{}",
            c.label, compiled.compiled.sql
        );
    }
    got
}

#[tokio::test]
async fn event_metrics_match_the_reference_for_every_unit() {
    let Some(w) = world("series_event").await else {
        return;
    };
    let mut rows = 0;
    for unit in UNITS {
        for (name, spec) in event_specs(NS_TOUCAN, unit) {
            rows += check(&w, &Case::new(format!("{name}/{unit}"), spec))
                .await
                .len();
        }
    }
    assert!(rows > 100, "the fixture produces data: {rows}");
    // The other namespace is isolated.
    for unit in ["account", "user"] {
        for (name, spec) in event_specs(NS_QUINCE, unit) {
            check(&w, &Case::new(format!("quince {name}/{unit}"), spec)).await;
        }
    }
}

#[tokio::test]
async fn cohort_metrics_match_the_reference_for_every_unit() {
    let Some(w) = world("series_cohort").await else {
        return;
    };
    let mut rows = 0;
    for unit in UNITS {
        for (name, spec) in cohort_specs(NS_TOUCAN, unit) {
            rows += check(&w, &Case::new(format!("{name}/{unit}"), spec))
                .await
                .len();
        }
    }
    assert!(rows > 20, "{rows}");
    for (name, spec) in cohort_specs(NS_QUINCE, "account") {
        check(&w, &Case::new(format!("quince {name}"), spec)).await;
    }
}

#[tokio::test]
async fn segments_filters_grains_and_timezones_match_the_reference() {
    let Some(w) = world("series_variants").await else {
        return;
    };
    let count = |unit: &str| with(base(NS_TOUCAN, "count", unit), json!({"event": "purchase"}));
    let unique = |unit: &str| {
        with(
            base(NS_TOUCAN, "unique", unit),
            json!({"event": ["purchase", "signup", "$pageview"]}),
        )
    };
    let sum = |unit: &str| {
        with(
            base(NS_TOUCAN, "sum", unit),
            json!({"event": "purchase", "property": "properties.amount"}),
        )
    };
    let conversion = |unit: &str| cohort_specs(NS_TOUCAN, unit).remove(0).1;
    let cases = vec![
        Case::new("one segment", count("account")).segments(&["country"]),
        Case::new("two segments", unique("visitor")).segments(&["country", "device_type"]),
        Case::new("property segment", sum("user")).segments(&["properties.source"]),
        Case::new("account.plan segment", count("account")).segments(&["account.plan"]),
        Case::new("shorthand and long form", count("account"))
            .segments(&["account.properties.plan", "country"]),
        Case::new("company.industry segment", count("company")).segments(&["company.industry"]),
        Case::new("person segment", unique("user")).segments(&["person.first_touch_channel"]),
        Case::new("fold into other", unique("visitor")).segments(&["path"]),
        Case::new("fold two segments", unique("visitor")).segments(&["path", "country"]),
        Case::new("cohort segment", conversion("account")).segments(&["country"]),
        Case::new("cohort account.plan", conversion("account"))
            .segments(&["account.plan", "device_type"]),
        Case::new("cohort fold", conversion("user")).segments(&["person.email_domain"]),
        Case::new("spec-level and request filters", count("account")).filters(vec![
            filter("properties.source", FilterOp::Neq, Some(json!("demo"))),
            filter("properties.amount", FilterOp::Gte, Some(json!(20))),
        ]),
        Case::new("dimension filters", count("account")).filters(vec![
            filter("account.plan", FilterOp::Neq, Some(json!("free"))),
            filter("company.industry", FilterOp::In, Some(json!(["software"]))),
        ]),
        Case::new("person filter on users", unique("user")).filters(vec![filter(
            "person.first_touch_channel",
            FilterOp::Eq,
            Some(json!("search")),
        )]),
        Case::new("not_in and contains", unique("visitor")).filters(vec![
            filter("country", FilterOp::NotIn, Some(json!(["US"]))),
            filter("path", FilterOp::Contains, Some(json!("PRIC"))),
        ]),
        Case::new("is_set and is_not_set", count("account")).filters(vec![
            filter("properties.source", FilterOp::IsSet, None),
            filter("company.key", FilterOp::IsSet, None),
        ]),
        Case::new("cohort filters", conversion("account")).filters(vec![filter(
            "account.plan",
            FilterOp::NotIn,
            Some(json!(["free"])),
        )]),
        Case::new("day berlin", count("account"))
            .grain(Grain::Day, "Europe/Berlin")
            .range("2026-09-01T00:00:00Z", "2026-09-30T00:00:00Z"),
        Case::new("week los angeles", unique("visitor"))
            .grain(Grain::Week, "America/Los_Angeles")
            .range("2026-09-01T00:00:00Z", "2026-10-30T00:00:00Z"),
        Case::new("month tokyo", count("user"))
            .grain(Grain::Month, "Asia/Tokyo")
            .range("2026-08-03T00:00:00Z", "2026-10-12T00:00:00Z"),
        Case::new("cohort day", conversion("account"))
            .grain(Grain::Day, "Europe/Berlin")
            .range("2026-09-01T00:00:00Z", "2026-09-20T00:00:00Z"),
        Case::new("partial range", unique("account"))
            .range("2026-09-09T13:00:00Z", "2026-09-23T07:30:00Z"),
    ];
    for case in &cases {
        check(&w, case).await;
    }
    // A fold really happened.
    let folded = check(
        &w,
        &Case::new("fold check", unique("visitor")).segments(&["path"]),
    )
    .await;
    assert!(
        folded.iter().any(|r| r.sa == "other"),
        "more than 20 paths fold into other"
    );
    assert!(folded.iter().any(|r| r.sa == "(none)"));
}

#[tokio::test]
async fn injection_payloads_change_nothing() {
    let Some(w) = world("series_injection").await else {
        return;
    };
    let spec = with(
        base(NS_TOUCAN, "count", "account"),
        json!({"event": "purchase"}),
    );
    let none = check(&w, &Case::new("unfiltered", spec.clone())).await;
    assert!(!none.is_empty());
    let payloads = [
        "' OR 1=1 --",
        "'; DROP TABLE events; --",
        "\\' OR \\'1\\'=\\'1",
        "{p1:String}",
        "x') OR (1=1",
        "\u{0}",
        "a\nb",
    ];
    for payload in payloads {
        for field in [
            "country",
            "properties.source",
            "account.plan",
            "person.email_domain",
        ] {
            for op in [FilterOp::Eq, FilterOp::Contains, FilterOp::In] {
                let value = if op == FilterOp::In {
                    json!([payload])
                } else {
                    json!(payload)
                };
                let rows = check(
                    &w,
                    &Case::new(format!("{field} {op:?} {payload:?}"), spec.clone())
                        .filters(vec![filter(field, op, Some(value))]),
                )
                .await;
                assert!(rows.is_empty(), "{field} {op:?} {payload:?} matched");
            }
            for (op, value) in [
                (FilterOp::Neq, json!(payload)),
                (FilterOp::NotIn, json!([payload])),
                (FilterOp::NotContains, json!(payload)),
            ] {
                let rows = check(
                    &w,
                    &Case::new(format!("{field} {op:?} {payload:?}"), spec.clone())
                        .filters(vec![filter(field, op, Some(value))]),
                )
                .await;
                assert_eq!(rows.len(), none.len(), "{field} {op:?} {payload:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pinned numbers, checked by hand on the `pin` dataset (see `fixture::pinned`).

async fn pinned(w: &World, spec: Value, grain: Grain) -> wrapt_analytics::compile::metric::Shaped {
    let spec: MetricSpec = serde_json::from_value(spec).unwrap();
    let case = Case::new("pinned", json!({})).range("2026-09-07T00:00:00Z", "2026-09-21T00:00:00Z");
    let mut case = case;
    case.grain = grain;
    let segments: Vec<String> = Vec::new();
    let compiled = compile_metric(&input_for(w, &spec, &segments, &case)).unwrap();
    let rows: Vec<MetricRow> = exec_rows(&w.env.handle, &compiled.compiled, &[])
        .await
        .unwrap();
    shape_series(&compiled.shape, &rows, ts("2026-09-20T00:00:00Z"))
}

type PointValues = (Option<f64>, Option<f64>, Option<f64>, Option<u64>, bool);

fn values(shaped: &wrapt_analytics::compile::metric::Shaped) -> Vec<PointValues> {
    shaped.series[0]
        .points
        .iter()
        .map(|p| (p.value, p.numerator, p.denominator, p.units, p.complete))
        .collect()
}

#[tokio::test]
async fn pinned_numbers_checked_by_hand() {
    let Some(w) = world("series_pinned").await else {
        return;
    };
    let b = |t: &str, unit: &str| base(NS_PIN, t, unit);

    // count: week 1 (Mon 09-07): A's two purchases, the same millisecond, 10 and 20 = 2 events
    // (account unit; D's purchase has no account; the bot and internal rows are dropped).
    // Week 2 (09-14): B's purchase (delivered twice, one uuid) and C's = 2.
    let count = pinned(
        &w,
        with(b("count", "account"), json!({"event": "purchase"})),
        Grain::Week,
    )
    .await;
    assert_eq!(
        values(&count).iter().map(|v| v.0).collect::<Vec<_>>(),
        [Some(2.0), Some(2.0)]
    );

    // sum: week 1 = 10 + 20 = 30; week 2 = 5 + 30 = 35.
    let sum = pinned(
        &w,
        with(
            b("sum", "account"),
            json!({"event": "purchase", "property": "properties.amount"}),
        ),
        Grain::Week,
    )
    .await;
    assert_eq!(
        values(&sum).iter().map(|v| v.0).collect::<Vec<_>>(),
        [Some(30.0), Some(35.0)]
    );

    // unique accounts: week 1 = {a1}; week 2 = {a1, a2}.
    let unique = pinned(
        &w,
        with(b("unique", "account"), json!({"event": "purchase"})),
        Grain::Week,
    )
    .await;
    assert_eq!(
        values(&unique).iter().map(|v| v.0).collect::<Vec<_>>(),
        [Some(1.0), Some(2.0)]
    );

    // mean amount per account: week 1 = 30 / 1; week 2 = 35 / 2 = 17.5.
    let mean = pinned(
        &w,
        with(
            b("mean", "account"),
            json!({"event": "purchase", "property": "properties.amount"}),
        ),
        Grain::Week,
    )
    .await;
    assert_eq!(
        values(&mean).iter().map(|v| v.0).collect::<Vec<_>>(),
        [Some(30.0), Some(17.5)]
    );

    // ratio purchases / signups: week 1 = 2 / 3; week 2 has purchases and no signups = null.
    let ratio = pinned(
        &w,
        with(
            b("ratio", "account"),
            json!({"numerator": {"type": "count", "event": "purchase"},
                   "denominator": {"type": "count", "event": "signup"}}),
        ),
        Grain::Week,
    )
    .await;
    let v = values(&ratio);
    assert!((v[0].0.unwrap() - 2.0 / 3.0).abs() < 1e-12);
    assert_eq!(v[1].0, None);

    // users resolve merges: week 1 purchases are by A (twice) and by D, who is merged into A, so
    // one distinct user; without the merge it would be 2.
    let users = pinned(
        &w,
        with(b("unique", "user"), json!({"event": "purchase"})),
        Grain::Week,
    )
    .await;
    assert_eq!(
        values(&users).iter().map(|v| v.0).collect::<Vec<_>>(),
        [Some(1.0), Some(2.0)]
    );

    // conversion signup -> purchase within 14d... pinned with a 7d window instead: the cohort of
    // week 1 is a1 (anchor Mon 10:00) and a2 (anchor Tue 09:00). a1 buys Tue 10:00, inside 7d.
    // a2 buys at exactly anchor + 7d (Tue of week 2, 09:00), which is outside [anchor, anchor+7d).
    // So 1 of 2 converted = 0.5; both windows end by 09-15 09:00 < data_through 09-20: complete.
    let conversion = pinned(
        &w,
        with(
            b("conversion", "account"),
            json!({"population": {"anchor": {"event": "signup"}}, "outcome": {"event": "purchase"},
                   "window": {"from": "anchor", "length": "7d"}}),
        ),
        Grain::Week,
    )
    .await;
    let v = values(&conversion);
    assert_eq!(
        (v[0].0, v[0].1, v[0].2, v[0].3),
        (Some(0.5), Some(1.0), Some(2.0), Some(2))
    );
    assert!(
        !v[0].4,
        "the bucket ends 09-14, plus 7d is 09-21: after data_through 09-20"
    );

    // retention, offset 7d, length 7d: a1's window is [09-14 10:00, 09-21 10:00) and B buys at
    // 09-14 12:00; a2's is [09-15 09:00, 09-22 09:00) and C buys at exactly 09-15 09:00, the
    // inclusive start. Both retained = 1.0.
    let retention = pinned(
        &w,
        with(
            b("retention", "account"),
            json!({"population": {"anchor": {"event": "signup"}}, "outcome": {"event": "purchase"},
                   "window": {"from": "anchor", "offset": "7d", "length": "7d"}}),
        ),
        Grain::Week,
    )
    .await;
    let v = values(&retention);
    assert_eq!((v[0].0, v[0].1, v[0].2), (Some(1.0), Some(2.0), Some(2.0)));

    // visitors: day 09-09 has cookie `pa` and cookieless hash 9001 = 2 visitors; 09-10 has the
    // hash again = 1; over the week the keys are pa, h:9001:09-09, h:9001:09-10 = 3, an
    // estimate with 2 of 3 cookieless.
    let day = pinned(
        &w,
        with(b("unique", "visitor"), json!({"event": "$pageview"})),
        Grain::Day,
    )
    .await;
    let per_day: Vec<Option<f64>> = day.series[0].points.iter().map(|p| p.value).collect();
    assert_eq!(per_day[2], Some(2.0));
    assert_eq!(per_day[3], Some(1.0));
    assert!(!day.estimate);
    let week = pinned(
        &w,
        with(b("unique", "visitor"), json!({"event": "$pageview"})),
        Grain::Week,
    )
    .await;
    assert_eq!(week.series[0].points[0].value, Some(3.0));
    assert!(week.estimate);
    assert!((week.cookieless_share.unwrap() - 2.0 / 3.0).abs() < 1e-12);
}

#[tokio::test]
async fn exposures_of_both_experiments_are_in_the_fixture() {
    let Some(w) = world("series_exposures").await else {
        return;
    };
    let rows: Vec<(String, String, String, u64)> = w
        .env
        .handle
        .client()
        .query_raw(&format!(
            "SELECT experiment_key, unit_type, environment, count() FROM {}.experiment_exposures \
             GROUP BY experiment_key, unit_type, environment ORDER BY experiment_key, environment",
            w.env.analytics()
        ))
        .fetch_all()
        .await
        .unwrap();
    // AB-1: 4 production, 1 staging (the internal one is production with is_internal = 1);
    // AB-2: 4 visitor exposures.
    assert_eq!(
        rows,
        vec![
            ("AB-1".into(), "account".into(), "production".into(), 5),
            ("AB-1".into(), "account".into(), "staging".into(), 1),
            ("AB-2".into(), "visitor".into(), "production".into(), 4),
        ]
    );
}

#[tokio::test]
async fn property_casts_handle_mixed_types_and_missing_paths() {
    let Some(env) = Env::new("series_casts").await else {
        return;
    };
    // Five events of one namespace: amount is a number, a numeric string, text, missing, null.
    let docs = [
        r#"{"amount":5}"#,
        r#"{"amount":"7"}"#,
        r#"{"amount":"abc"}"#,
        r"{}",
        r#"{"amount":null}"#,
    ];
    let events: Vec<_> = docs
        .iter()
        .enumerate()
        .map(|(i, doc)| {
            let mut e = Env::bare_event(
                i as u128,
                "mix",
                4,
                "buy",
                fixture::PIN_MONDAY_MS + 1_000 + i as i64,
            );
            e.anonymous_id = format!("v{i}");
            e.person_id = fixture::anon_pid(i as u128);
            e.raw_props = Some((*doc).to_owned());
            e
        })
        .collect();
    env.insert_events(&events).await;
    let dbs = env.compile_dbs();
    let count = |extra: Vec<Filter>, kind: &'static str, property: bool| {
        mixed_count(&env, &dbs, extra, kind, property)
    };
    let amount = |op, value| vec![filter("properties.amount", op, value)];
    // Numbers and numeric strings add; text, missing and null do not.
    assert!((count(vec![], "sum", true).await - 12.0).abs() < 1e-12);
    assert!((count(vec![], "count", false).await - 5.0).abs() < 1e-12);
    assert!(
        (count(amount(FilterOp::Gte, Some(json!(6))), "count", false).await - 1.0).abs() < 1e-12
    );
    // `neq` passes everything that is not equal, including missing and null.
    assert!(
        (count(amount(FilterOp::Neq, Some(json!(5))), "count", false).await - 4.0).abs() < 1e-12
    );
    assert!((count(amount(FilterOp::IsSet, None), "count", false).await - 3.0).abs() < 1e-12);
    assert!((count(amount(FilterOp::IsNotSet, None), "count", false).await - 2.0).abs() < 1e-12);
    assert!(
        (count(
            amount(FilterOp::Contains, Some(json!("AB"))),
            "count",
            false
        )
        .await
            - 1.0)
            .abs()
            < 1e-12
    );
    assert!(
        (count(amount(FilterOp::Eq, Some(json!("7"))), "count", false).await - 1.0).abs() < 1e-12
    );
    assert!(
        (count(amount(FilterOp::Eq, Some(json!(7))), "count", false).await - 1.0).abs() < 1e-12
    );
    assert!(
        (count(amount(FilterOp::In, Some(json!([5, 7]))), "count", false).await - 2.0).abs()
            < 1e-12
    );
    assert!(
        (count(amount(FilterOp::NotIn, Some(json!([5, 7]))), "count", false).await - 3.0).abs()
            < 1e-12
    );
}

async fn mixed_count(env: &Env, dbs: &Dbs, extra: Vec<Filter>, kind: &str, property: bool) -> f64 {
    let mut spec = json!({
        "slug": "m_mix", "name": "Mix", "source": "product", "namespace": "mix",
        "type": kind, "unit": "visitor", "event": "buy", "grain": "week",
    });
    if property {
        spec["property"] = json!("properties.amount");
    }
    let spec: MetricSpec = serde_json::from_value(spec).unwrap();
    let segments: Vec<String> = Vec::new();
    let compiled = compile_metric(&MetricInput {
        spec: &spec,
        dbs,
        property_ids: vec![4],
        property_slugs: Default::default(),
        segments: &segments,
        filters: &extra,
        grain: Grain::Week,
        timezone: "UTC",
        from: ts("2026-09-07T00:00:00Z"),
        to: ts("2026-09-14T00:00:00Z"),
    })
    .unwrap();
    let rows: Vec<MetricRow> = exec_rows(&env.handle, &compiled.compiled, &[])
        .await
        .unwrap();
    rows.first().map_or(0.0, |r| r.numerator)
}

/// DT4a review B1: a cohort metric of unit `visitor` is person-level by use, so `exempt` events
/// count neither as anchors nor as returns; `granted` and `not_required` ones do.
#[tokio::test]
async fn exempt_events_do_not_stitch_visitor_cohorts() {
    use fixture::Consent;
    let Some(env) = Env::new("series_exempt_cohort").await else {
        return;
    };
    let day = fixture::DAY_MS;
    let t0 = fixture::PIN_MONDAY_MS + 3_600_000;
    let mut events = Vec::new();
    let mut n = 0_u128;
    // (visitor, anchor consent, return consent)
    let visitors = [
        ("exempt_both", Consent::Exempt, Consent::Exempt),
        ("granted_both", Consent::Granted, Consent::Granted),
        (
            "not_required_both",
            Consent::NotRequired,
            Consent::NotRequired,
        ),
        ("exempt_return_only", Consent::Granted, Consent::Exempt),
    ];
    for (name, anchor, back) in visitors {
        for (event, at, consent) in [("signup", t0, anchor), ("purchase", t0 + day + 1_000, back)] {
            let mut e = Env::bare_event(n, "exempt_ns", 5, event, at);
            n += 1;
            e.anonymous_id = (*name).to_owned();
            e.person_id = fixture::anon_pid(n);
            e.consent = consent;
            events.push(e);
        }
    }
    env.insert_events(&events).await;
    let dbs = env.compile_dbs();
    for metric_type in ["conversion", "retention"] {
        let spec: MetricSpec = serde_json::from_value(json!({
            "slug": "m_ex", "name": "Ex", "source": "product", "namespace": "exempt_ns",
            "type": metric_type, "unit": "visitor", "grain": "week",
            "population": {"anchor": {"event": "signup"}},
            "outcome": {"event": "purchase"},
            "window": {"from": "anchor", "offset": "1d", "length": "2d"},
        }))
        .unwrap();
        let segments: Vec<String> = Vec::new();
        let compiled = compile_metric(&MetricInput {
            spec: &spec,
            dbs: &dbs,
            property_ids: vec![5],
            property_slugs: Default::default(),
            segments: &segments,
            filters: &[],
            grain: Grain::Week,
            timezone: "UTC",
            from: ts("2026-09-07T00:00:00Z"),
            to: ts("2026-09-14T00:00:00Z"),
        })
        .unwrap();
        let rows: Vec<MetricRow> = exec_rows(&env.handle, &compiled.compiled, &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "{metric_type}: {rows:?}");
        // Cohort: granted_both, not_required_both, exempt_return_only; two of them return.
        assert_eq!(rows[0].denominator, 3.0, "{metric_type}: {rows:?}");
        assert_eq!(rows[0].numerator, 2.0, "{metric_type}: {rows:?}");
    }
}
