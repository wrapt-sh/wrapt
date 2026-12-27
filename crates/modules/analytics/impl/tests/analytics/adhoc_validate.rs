//! Validation and shaping of the ad hoc queries (plan DT4 A7, D12) without a database: a bad
//! query is a 422 with the JSON pointer of the problem, and nothing a user typed becomes SQL
//! text. Pure.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::too_many_arguments
)]

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wrapt_analytics::compile::Dbs;
use wrapt_analytics::compile::formula::Formula;
use wrapt_analytics::compile::trend::{
    BreakdownInput, SeriesInfo, TrendInput, TrendRow, TrendShape, compare_range, compile_breakdown,
    compile_trend, shape_trend, trend_bucket_starts,
};
use wrapt_analytics_api::{BreakdownQuery, Compare, MeasureKind, TrendGrain, TrendQuery};
use wrapt_core::{FieldError, Timestamp};

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn dbs() -> Dbs {
    Dbs::new("analytics", "dim").unwrap()
}

fn one(id: &str) -> Value {
    json!({"id": id, "event": "purchase", "measure": {"type": "count"}})
}

fn query(extra: Value) -> Value {
    let mut q = json!({
        "series": [one("A")], "grain": "day",
        "range": {"from": "2026-10-01T00:00:00Z", "to": "2026-10-08T00:00:00Z"},
    });
    let Value::Object(map) = extra else {
        panic!("an object")
    };
    for (key, value) in map {
        q[key] = value;
    }
    q
}

fn compile(q: &Value) -> Result<(), FieldError> {
    let query: TrendQuery = serde_json::from_value(q.clone()).unwrap();
    compile_trend(&TrendInput {
        query: &query,
        dbs: &dbs(),
        namespace: "toucan",
        property_ids: vec![1],
        property_slugs: BTreeMap::new(),
        timezone: "UTC",
        from: ts("2026-10-01T00:00:00Z"),
        to: ts("2026-10-08T00:00:00Z"),
    })
    .map(|_| ())
}

fn pointer_of(q: &Value) -> (String, String) {
    let e = compile(q).unwrap_err();
    (e.pointer, e.code)
}

#[test]
fn a_valid_trend_compiles() {
    compile(&query(json!({}))).unwrap();
    let full = query(json!({
        "series": [
            one("A"),
            {"id": "F", "event": {"any_of": ["signup", "purchase"]},
             "measure": {"type": "unique", "unit": "user"}},
            {"id": "C", "event": "purchase",
             "measure": {"type": "mean", "property": "properties.amount", "unit": "account"}},
        ],
        "formula": "A + F * 2 - C", "breakdown": ["country", "device_type"],
    }));
    compile(&full).unwrap();
}

#[test]
fn series_are_a_to_f_and_at_most_six() {
    let seven: Vec<Value> = "ABCDEFA".chars().map(|c| one(&c.to_string())).collect();
    assert_eq!(pointer_of(&query(json!({"series": seven}))).0, "/series");
    assert_eq!(pointer_of(&query(json!({"series": []}))).0, "/series");
    assert_eq!(
        pointer_of(&query(json!({"series": [one("G")]}))),
        ("/series/0/id".into(), "invalid_series_id".into())
    );
    assert_eq!(
        pointer_of(&query(json!({"series": [one("A"), one("a")]}))).0,
        "/series/1/id"
    );
    assert_eq!(
        pointer_of(&query(json!({"series": [one("A"), one("A")]}))),
        ("/series/1/id".into(), "duplicate_series_id".into())
    );
}

#[test]
fn measures_need_their_parts() {
    let with = |measure: Value| {
        query(json!({"series": [{"id": "A", "event": "purchase", "measure": measure}]}))
    };
    assert_eq!(
        pointer_of(&with(json!({"type": "unique"}))),
        ("/series/0/measure/unit".into(), "required".into())
    );
    assert_eq!(
        pointer_of(&with(json!({"type": "sum"}))).0,
        "/series/0/measure/property"
    );
    assert_eq!(
        pointer_of(&with(json!({"type": "sum", "property": "country"}))).0,
        "/series/0/measure/property"
    );
    assert_eq!(
        pointer_of(&with(json!({"type": "count", "unit": "user"}))).0,
        "/series/0/measure/unit"
    );
    assert_eq!(
        pointer_of(&with(
            json!({"type": "count", "property": "properties.amount"})
        ))
        .0,
        "/series/0/measure/property"
    );
}

#[test]
fn the_formula_is_checked_against_the_series() {
    assert_eq!(
        pointer_of(&query(json!({"formula": "A / B"}))),
        ("/formula".into(), "unknown_series".into())
    );
    assert_eq!(
        pointer_of(&query(json!({"formula": "A +"}))),
        ("/formula".into(), "invalid_formula".into())
    );
    // Nothing of the formula reaches SQL: the compiled text does not contain it.
    let q: TrendQuery = serde_json::from_value(query(json!({"formula": "A * 123456789"}))).unwrap();
    let compiled = compile_trend(&TrendInput {
        query: &q,
        dbs: &dbs(),
        namespace: "toucan",
        property_ids: vec![1],
        property_slugs: BTreeMap::new(),
        timezone: "UTC",
        from: ts("2026-10-01T00:00:00Z"),
        to: ts("2026-10-08T00:00:00Z"),
    })
    .unwrap();
    assert!(!compiled.compiled.sql.contains("123456789"));
}

#[test]
fn breakdown_fields_range_event_and_timezone_are_checked() {
    assert_eq!(
        pointer_of(&query(
            json!({"breakdown": ["country", "device_type", "path"]})
        ))
        .0,
        "/breakdown"
    );
    assert_eq!(
        pointer_of(&query(json!({"breakdown": ["nope"]}))).0,
        "/breakdown/0"
    );
    assert_eq!(
        pointer_of(&query(json!({"environment": "x'; DROP TABLE y"}))).0,
        "/environment"
    );
    let bad_event = json!({"id": "A", "event": "Purchase'; --", "measure": {"type": "count"}});
    assert_eq!(
        pointer_of(&query(json!({"series": [bad_event]}))).0,
        "/series/0/event/0"
    );
    let q: TrendQuery = serde_json::from_value(query(json!({}))).unwrap();
    let run = |tz: &str, from: &str, to: &str| {
        compile_trend(&TrendInput {
            query: &q,
            dbs: &dbs(),
            namespace: "toucan",
            property_ids: vec![1],
            property_slugs: BTreeMap::new(),
            timezone: tz,
            from: ts(from),
            to: ts(to),
        })
        .map(|_| ())
        .unwrap_err()
    };
    assert_eq!(
        run("Mars/Base", "2026-10-01T00:00:00Z", "2026-10-02T00:00:00Z").pointer,
        "/timezone"
    );
    assert_eq!(
        run("UTC", "2026-10-02T00:00:00Z", "2026-10-01T00:00:00Z").pointer,
        "/range"
    );
    assert_eq!(
        run("UTC", "1990-01-01T00:00:00Z", "2026-10-01T00:00:00Z").code,
        "too_many_buckets"
    );
}

#[test]
fn breakdown_limit_and_fields() {
    let make = |extra: Value| -> Result<(), FieldError> {
        let mut q = json!({
            "measure": one("A"), "fields": ["country"],
            "range": {"from": "2026-10-01T00:00:00Z", "to": "2026-10-08T00:00:00Z"},
        });
        let Value::Object(map) = extra else {
            panic!("an object")
        };
        for (key, value) in map {
            q[key] = value;
        }
        let query: BreakdownQuery = serde_json::from_value(q).unwrap();
        compile_breakdown(&BreakdownInput {
            query: &query,
            dbs: &dbs(),
            namespace: "toucan",
            property_ids: vec![1],
            property_slugs: BTreeMap::new(),
            from: ts("2026-10-01T00:00:00Z"),
            to: ts("2026-10-08T00:00:00Z"),
        })
        .map(|c| {
            assert!(c.compiled.sql.contains("LIMIT"));
        })
    };
    make(json!({})).unwrap();
    make(json!({"limit": 1000})).unwrap();
    assert_eq!(make(json!({"limit": 1001})).unwrap_err().pointer, "/limit");
    assert_eq!(make(json!({"limit": 0})).unwrap_err().pointer, "/limit");
    assert_eq!(make(json!({"fields": []})).unwrap_err().pointer, "/fields");
    assert_eq!(
        make(json!({"fields": ["country", "path", "device_type"]}))
            .unwrap_err()
            .pointer,
        "/fields"
    );
    assert_eq!(
        make(json!({"fields": ["bogus.field"]}))
            .unwrap_err()
            .pointer,
        "/fields/0"
    );
}

fn info(id: &str, kind: MeasureKind, has_unit: bool) -> SeriesInfo {
    SeriesInfo {
        id: id.to_owned(),
        kind,
        has_unit,
    }
}

fn trow(k: u8, bucket: &str, sa: &str, numerator: f64, denominator: f64, units: u64) -> TrendRow {
    TrendRow {
        k,
        bucket: u32::try_from(ts(bucket).as_jiff().as_second()).unwrap(),
        sa: sa.to_owned(),
        sb: String::new(),
        numerator,
        denominator,
        units,
    }
}

#[test]
fn shaping_fills_buckets_orders_series_and_segments_and_flags_the_open_bucket() {
    let shape = TrendShape {
        series: vec![
            info("A", MeasureKind::Count, false),
            info("B", MeasureKind::Mean, false),
            info("C", MeasureKind::Unique, true),
        ],
        formula: Some(Formula::parse("A + C", &["A", "B", "C"]).unwrap()),
        grain: TrendGrain::Day,
        timezone: "UTC".to_owned(),
        breakdown: vec!["country".to_owned()],
        from: ts("2026-10-05T00:00:00Z"),
        to: ts("2026-10-08T00:00:00Z"),
    };
    let rows = [
        trow(0, "2026-10-05T00:00:00Z", "other", 1.0, 0.0, 0),
        trow(0, "2026-10-05T00:00:00Z", "DE", 4.0, 0.0, 0),
        trow(0, "2026-10-07T00:00:00Z", "DE", 2.0, 0.0, 0),
        trow(1, "2026-10-06T00:00:00Z", "DE", 30.0, 4.0, 0),
        trow(2, "2026-10-05T00:00:00Z", "DE", 3.0, 0.0, 3),
    ];
    // data_through is the middle of 10-07: the last day is still open.
    let series = shape_trend(&shape, &rows, ts("2026-10-07T12:00:00Z"));
    let order: Vec<(Option<&str>, &str)> = series
        .iter()
        .map(|s| (s.id.as_deref(), s.segment["country"].as_str()))
        .collect();
    assert_eq!(
        order,
        [
            (Some("A"), "DE"),
            (Some("A"), "other"),
            (Some("B"), "DE"),
            (Some("B"), "other"),
            (Some("C"), "DE"),
            (Some("C"), "other"),
            (Some("formula"), "DE"),
            (Some("formula"), "other"),
        ]
    );
    let a = &series[0];
    assert_eq!(
        a.points.iter().map(|p| p.value).collect::<Vec<_>>(),
        [Some(4.0), Some(0.0), Some(2.0)]
    );
    assert_eq!(
        a.points.iter().map(|p| p.complete).collect::<Vec<_>>(),
        [true, true, false]
    );
    // A mean has a null value where there is no denominator; a unique counts units.
    let b = &series[2];
    assert_eq!(b.points[1].value, Some(7.5));
    assert_eq!(b.points[0].value, None);
    assert_eq!(b.points[1].denominator, Some(4.0));
    let c = &series[4];
    assert_eq!(c.points[0].units, Some(3));
    assert_eq!(c.points[0].numerator, None);
    // The formula A + C per point and segment; incomplete where an input is incomplete.
    let f = &series[6];
    assert_eq!(
        f.points.iter().map(|p| p.value).collect::<Vec<_>>(),
        [Some(7.0), Some(0.0), Some(2.0)]
    );
    assert_eq!(
        f.points.iter().map(|p| p.complete).collect::<Vec<_>>(),
        [true, true, false]
    );
    assert!(
        f.points
            .iter()
            .all(|p| p.units.is_none() && p.numerator.is_none())
    );
}

#[test]
fn an_empty_result_still_has_every_bucket_without_a_breakdown() {
    let shape = TrendShape {
        series: vec![info("A", MeasureKind::Count, false)],
        formula: None,
        grain: TrendGrain::Hour,
        timezone: "UTC".to_owned(),
        breakdown: Vec::new(),
        from: ts("2026-10-05T00:00:00Z"),
        to: ts("2026-10-05T03:00:00Z"),
    };
    let series = shape_trend(&shape, &[], ts("2026-11-01T00:00:00Z"));
    assert_eq!(series.len(), 1);
    assert!(series[0].segment.is_empty());
    assert_eq!(series[0].points.len(), 3);
    assert!(series[0].points.iter().all(|p| p.value == Some(0.0)));
}

#[test]
fn hour_buckets_follow_the_local_clock() {
    // India is at +05:30: local hours start at :30 UTC.
    let starts = trend_bucket_starts(
        ts("2026-10-05T10:10:00Z"),
        ts("2026-10-05T12:00:00Z"),
        TrendGrain::Hour,
        "Asia/Kolkata",
    )
    .unwrap();
    let text: Vec<String> = starts.iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "2026-10-05T09:30:00Z",
            "2026-10-05T10:30:00Z",
            "2026-10-05T11:30:00Z"
        ]
    );
}

#[test]
fn comparison_ranges() {
    let (from, to) = compare_range(
        ts("2026-10-08T00:00:00Z"),
        ts("2026-10-15T00:00:00Z"),
        Compare::PreviousPeriod,
    )
    .unwrap();
    assert_eq!(
        (from.to_string(), to.to_string()),
        ("2026-10-01T00:00:00Z".into(), "2026-10-08T00:00:00Z".into())
    );
    let (from, to) = compare_range(
        ts("2026-10-08T00:00:00Z"),
        ts("2026-10-15T00:00:00Z"),
        Compare::PreviousYear,
    )
    .unwrap();
    assert_eq!(
        (from.to_string(), to.to_string()),
        ("2025-10-08T00:00:00Z".into(), "2025-10-15T00:00:00Z".into())
    );
}

// ---------------------------------------------------------------------------------------------
// Funnels and retention.

use wrapt_analytics::compile::funnel::{
    FunnelInput, FunnelRow, FunnelShape, compile_funnel, shape_funnel,
};
use wrapt_analytics::compile::retention::{
    RetentionInput, RetentionRow, RetentionShape, ReturnSelector, compile_retention,
    shape_retention,
};
use wrapt_analytics_api::{FunnelQuery, RetentionPeriod, RetentionQuery, ReturnEvent};

fn funnel_query(extra: Value) -> Value {
    let mut q = json!({
        "steps": [{"event": "a"}, {"event": "b"}], "window": "1h", "unit": "user",
        "order": "ordered",
        "range": {"from": "2026-10-01T00:00:00Z", "to": "2026-10-08T00:00:00Z"},
    });
    let Value::Object(map) = extra else {
        panic!("an object")
    };
    for (key, value) in map {
        q[key] = value;
    }
    q
}

fn compile_funnel_json(q: &Value) -> Result<String, FieldError> {
    let query: FunnelQuery = serde_json::from_value(q.clone()).unwrap();
    compile_funnel(&FunnelInput {
        query: &query,
        dbs: &dbs(),
        namespace: "toucan",
        property_ids: vec![1],
        property_slugs: BTreeMap::new(),
        from: ts("2026-10-01T00:00:00Z"),
        to: ts("2026-10-08T00:00:00Z"),
    })
    .map(|c| c.compiled.sql)
}

#[test]
fn funnels_validate_steps_window_events_and_breakdown() {
    compile_funnel_json(&funnel_query(json!({}))).unwrap();
    let ten: Vec<Value> = (0..10).map(|i| json!({"event": format!("e{i}")})).collect();
    compile_funnel_json(&funnel_query(json!({"steps": ten, "window": "90d"}))).unwrap();
    compile_funnel_json(&funnel_query(json!({"window": "1m"}))).unwrap();
    let eleven: Vec<Value> = (0..11).map(|i| json!({"event": format!("e{i}")})).collect();
    for (extra, pointer) in [
        (json!({"steps": [{"event": "a"}]}), "/steps"),
        (json!({"steps": eleven}), "/steps"),
        (json!({"window": "91d"}), "/window"),
        (
            json!({"steps": [{"event": "a"}, {"event": "Bad'; --"}]}),
            "/steps/1/event/0",
        ),
        (json!({"breakdown": "nope"}), "/breakdown"),
        (
            json!({"steps": [{"event": "a"}, {"event": "b", "filters": [{"field": "nope", "op": "eq", "value": 1}]}]}),
            "/steps/1/filters/0/field",
        ),
    ] {
        assert_eq!(
            compile_funnel_json(&funnel_query(extra.clone()))
                .unwrap_err()
                .pointer,
            pointer,
            "{extra}"
        );
    }
}

#[test]
fn funnel_shares_and_empty_results() {
    let shape = FunnelShape {
        steps: 3,
        breakdown: false,
    };
    let row = |level: u8, units: u64| FunnelRow {
        sa: String::new(),
        level,
        units,
    };
    let r = shape_funnel(&shape, &[row(1, 4), row(2, 2), row(3, 2)]);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].segment, None);
    let counts: Vec<u64> = r[0].steps.iter().map(|s| s.count).collect();
    assert_eq!(counts, [8, 4, 2]);
    assert_eq!(r[0].steps[0].from_previous, None);
    assert_eq!(r[0].steps[1].from_previous, Some(0.5));
    assert_eq!(r[0].steps[2].from_first, Some(0.25));
    // Nobody entered: zeros and no shares, but still one funnel.
    let r = shape_funnel(&shape, &[]);
    assert_eq!(r.len(), 1);
    assert!(
        r[0].steps
            .iter()
            .all(|s| s.count == 0 && s.from_first.is_none())
    );
    // With a breakdown no entry means no funnels.
    let split = FunnelShape {
        steps: 2,
        breakdown: true,
    };
    assert!(shape_funnel(&split, &[]).is_empty());
}

fn retention_query(extra: Value) -> Value {
    let mut q = json!({
        "cohort": "signup", "return": {"event": "purchase"}, "period": "week", "periods": 4,
        "mode": "bounded", "unit": "user",
        "range": {"from": "2026-10-01T00:00:00Z", "to": "2026-10-08T00:00:00Z"},
    });
    let Value::Object(map) = extra else {
        panic!("an object")
    };
    for (key, value) in map {
        q[key] = value;
    }
    q
}

fn compile_retention_json(q: &Value) -> Result<String, FieldError> {
    let query: RetentionQuery = serde_json::from_value(q.clone()).unwrap();
    let ret = ReturnSelector::of_event(&query.return_event)?.unwrap_or(ReturnSelector::Any {
        filters: Vec::new(),
    });
    compile_retention(&RetentionInput {
        query: &query,
        ret,
        dbs: &dbs(),
        namespace: "toucan",
        property_ids: vec![1],
        property_slugs: BTreeMap::new(),
        timezone: "UTC",
        from: ts("2026-10-01T00:00:00Z"),
        to: ts("2026-10-08T00:00:00Z"),
        data_through: ts("2026-12-01T00:00:00Z"),
    })
    .map(|c| c.compiled.sql)
}

#[test]
fn retention_validates_periods_return_and_breakdown() {
    compile_retention_json(&retention_query(json!({}))).unwrap();
    compile_retention_json(&retention_query(
        json!({"periods": 24, "return": {"any_event": true}}),
    ))
    .unwrap();
    for (extra, pointer) in [
        (json!({"periods": 0}), "/periods"),
        (json!({"periods": 25}), "/periods"),
        (json!({"return": {"any_event": false}}), "/return/any_event"),
        (json!({"cohort": "Bad'; --"}), "/cohort/0"),
        (json!({"breakdown": "nope"}), "/breakdown"),
        (
            json!({"return": {"event": "purchase", "filters": [{"field": "nope", "op": "eq", "value": 1}]}}),
            "/return/filters/0/field",
        ),
    ] {
        assert_eq!(
            compile_retention_json(&retention_query(extra.clone()))
                .unwrap_err()
                .pointer,
            pointer,
            "{extra}"
        );
    }
    // A metric reference is the service's to resolve.
    let q: RetentionQuery =
        serde_json::from_value(retention_query(json!({"return": {"metric": "MET-3"}}))).unwrap();
    assert!(matches!(q.return_event, ReturnEvent::Metric { .. }));
    assert_eq!(ReturnSelector::of_event(&q.return_event).unwrap(), None);
}

#[test]
fn retention_omits_offsets_after_data_through() {
    let shape = RetentionShape {
        period: RetentionPeriod::Week,
        periods: 3,
        timezone: "UTC".to_owned(),
        breakdown: false,
    };
    let bucket = u32::try_from(ts("2026-10-05T00:00:00Z").as_jiff().as_second()).unwrap();
    let row = |k: i32, n: u64| RetentionRow {
        bucket,
        sa: String::new(),
        k,
        n,
    };
    let rows = [row(-1, 4), row(0, 4), row(1, 2), row(2, 1), row(3, 0)];
    // The cohort week ends 10-12, offset 1 ends 10-19, offset 2 ends 10-26, offset 3 ends 11-02.
    let through = |t: &str| shape_retention(&shape, &rows, ts(t));
    assert_eq!(through("2026-10-19T00:00:00Z")[0].returned, [4, 2]);
    assert_eq!(through("2026-10-18T23:59:59Z")[0].returned, [4]);
    let all = through("2026-11-02T00:00:00Z");
    assert_eq!(all[0].returned, [4, 2, 1, 0]);
    assert_eq!(all[0].share, [Some(1.0), Some(0.5), Some(0.25), Some(0.0)]);
    assert_eq!(all[0].size, 4);
    assert_eq!(all[0].segment, None);
    assert!(through("2026-10-05T00:00:00Z")[0].returned.is_empty());
}

#[test]
fn only_the_explorer_reads_duplicates() {
    // The explorer counts every stored row (D11); funnels and retention read the deduplicated
    // set. The golden tests assert the numbers; this pins the SQL.
    let trend: TrendQuery = serde_json::from_value(query(json!({}))).unwrap();
    let sql = compile_trend(&TrendInput {
        query: &trend,
        dbs: &dbs(),
        namespace: "toucan",
        property_ids: vec![1],
        property_slugs: BTreeMap::new(),
        timezone: "UTC",
        from: ts("2026-10-01T00:00:00Z"),
        to: ts("2026-10-08T00:00:00Z"),
    })
    .unwrap()
    .compiled
    .sql;
    assert!(!sql.contains("LIMIT 1 BY uuid"));
    for order in ["ordered", "strict", "any_order"] {
        let sql = compile_funnel_json(&funnel_query(json!({"order": order}))).unwrap();
        assert!(sql.contains("LIMIT 1 BY uuid"), "{order}");
        // Person-level: exempt consent is out.
        assert!(sql.contains("consent_analytics != 'exempt'"), "{order}");
    }
    let sql = compile_retention_json(&retention_query(json!({}))).unwrap();
    assert!(sql.contains("LIMIT 1 BY uuid") && sql.contains("consent_analytics != 'exempt'"));
}
