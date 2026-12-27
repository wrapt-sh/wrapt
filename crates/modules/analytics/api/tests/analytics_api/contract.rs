//! The metric catalog contract (plan DT4 A1): the YAML of ADR-0065, durations, the computation
//! hash, the evaluate field names and the error statuses.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_analytics_api::{
    ARM_SUM_FIELDS, AnalyticsError, ArmSums, CreateMetric, MetricSpec, NewMetricVersion,
    SpecDuration, UpdateMetric,
};
use wrapt_core::{FieldError, Version};

const CONVERSION: &str = r#"
slug: activation_7d
name: "Activation: first import within 7 days"
source: product
namespace: toucan
type: conversion
unit: account
population:
  anchor: { event: workspace_created }
outcome:
  event: import_started
  filters: [{ field: properties.source, op: neq, value: demo }]
window: { from: anchor, length: 7d }
filters:
  - { field: is_internal, op: eq, value: false }
  - { field: account.plan, op: neq, value: internal }
grain: week
format: percent
direction: increase
experiment:
  window: { from: exposure, length: 7d }
  require_full_window: true
owner: "@pr"
tags: [activation]
"#;

const RATIO: &str = r#"
slug: quality_check_pass_rate
name: Quality Check pass rate
source: product
namespace: toucan
type: ratio
unit: account
numerator:   { type: count, event: quality_check_passed }
denominator: { type: count, event: [quality_check_passed, quality_check_failed] }
"#;

const UNIQUE: &str = r#"
slug: weekly_active_workspaces
name: Weekly active workspaces
source: product
namespace: toucan
type: unique
unit: account
event: { any_of: [import_started, quality_check_run, source_linked, report_generated] }
grain: week
"#;

const REVENUE: &str = r#"
slug: paid_conversion_45d
name: Paid conversion within 45 days
source: revenue
namespace: toucan
type: conversion
unit: account
population: { anchor: { event: workspace_created } }
outcome: { revenue_fact: first_paid_at }
window: { from: anchor, length: 45d }
"#;

const NEW_MRR: &str = r#"
slug: new_mrr
name: New MRR
source: revenue
namespace: toucan
type: sum
unit: account
fact:
  view: facts
  column: mrr_delta_cents
  time: event_ts
  filters: [{ field: kind, op: eq, value: new }]
"#;

fn parse(yaml: &str) -> MetricSpec {
    serde_norway::from_str(yaml).expect("the example parses")
}

fn as_json(yaml: &str) -> Value {
    serde_norway::from_str::<Value>(yaml).expect("yaml as json")
}

/// The spec re-serialised equals the YAML as JSON, once the defaults the spec fills in are
/// taken out of the comparison.
fn assert_round_trips(yaml: &str) {
    let spec = parse(yaml);
    let again = serde_json::to_value(&spec).unwrap();
    let mut original = as_json(yaml);
    // Defaults that the YAML omits and the typed spec states.
    for (key, default) in [
        ("grain", json!("day")),
        ("format", json!("number")),
        ("direction", json!("increase")),
    ] {
        original
            .as_object_mut()
            .unwrap()
            .entry(key)
            .or_insert(default);
    }
    assert_eq!(again, original);
    // And back through JSON.
    let back: MetricSpec = serde_json::from_value(again).unwrap();
    assert_eq!(back, spec);
}

#[test]
fn the_four_adr_examples_parse_and_round_trip() {
    for yaml in [CONVERSION, RATIO, UNIQUE, REVENUE] {
        assert_round_trips(yaml);
    }
}

#[test]
fn a_revenue_fact_selector_parses() {
    let spec = parse(NEW_MRR);
    let fact = spec.fact.as_ref().expect("fact");
    assert_eq!(fact.column, "mrr_delta_cents");
    assert_eq!(fact.time, "event_ts");
    assert_round_trips(NEW_MRR);
}

#[test]
fn unknown_fields_are_refused() {
    let mut value = as_json(UNIQUE);
    value["surprise"] = json!(1);
    assert!(serde_json::from_value::<MetricSpec>(value).is_err());
    assert!(
        serde_json::from_value::<CreateMetric>(json!({"yaml": "slug: a", "extra": true})).is_err()
    );
    assert!(
        serde_json::from_value::<NewMetricVersion>(json!({"yaml": "slug: a", "extra": true}))
            .is_err()
    );
    assert!(serde_json::from_value::<UpdateMetric>(json!({"type": "sum"})).is_err());
    assert!(serde_json::from_value::<UpdateMetric>(json!({"name": "New name"})).is_ok());
}

#[test]
fn quantile_parses_and_is_refused_later() {
    let yaml = "slug: q\nname: Q\nsource: product\nnamespace: toucan\ntype: quantile\nunit: user\nevent: a\n";
    let spec = parse(yaml);
    assert!(!spec.metric_type.is_supported());
    let tte = yaml.replace("quantile", "time_to_event");
    assert!(!parse(&tte).metric_type.is_supported());
    assert!(parse(UNIQUE).metric_type.is_supported());
}

#[test]
fn durations_parse_with_bounds() {
    for ok in ["1m", "90m", "36h", "7d", "45d", "2w", "400d"] {
        ok.parse::<SpecDuration>()
            .unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for bad in [
        "0d",
        "0",
        "401d",
        "58w",
        "",
        "d",
        "7",
        "7x",
        "-1d",
        "1.5d",
        " 7d",
        "9999999999999999999d",
    ] {
        assert!(
            bad.parse::<SpecDuration>().is_err(),
            "{bad} must be refused"
        );
    }
    assert_eq!(
        "7d".parse::<SpecDuration>().unwrap().as_minutes(),
        7 * 24 * 60
    );
    assert_eq!(
        "7d".parse::<SpecDuration>().unwrap().as_minutes(),
        "1w".parse::<SpecDuration>().unwrap().as_minutes()
    );
    assert_eq!(
        serde_json::to_value("45d".parse::<SpecDuration>().unwrap()).unwrap(),
        json!("45d")
    );
    assert!(serde_json::from_value::<SpecDuration>(json!("401d")).is_err());
}

#[test]
fn the_computation_hash_ignores_display_fields_and_key_order() {
    let base = parse(CONVERSION);
    let mut display = base.clone();
    display.name = "Another name".into();
    display.description = "Words".into();
    display.format = wrapt_analytics_api::MetricFormat::Number;
    display.owner = Some("@someone".into());
    display.tags = vec!["other".into()];
    assert_eq!(base.computation_hash(), display.computation_hash());

    // Key order of the source document does not matter.
    let value = as_json(CONVERSION);
    let reversed: serde_json::Map<String, Value> = value
        .as_object()
        .unwrap()
        .iter()
        .rev()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let shuffled: MetricSpec = serde_json::from_value(Value::Object(reversed)).unwrap();
    assert_eq!(base.computation_hash(), shuffled.computation_hash());

    // 7d and 1w are the same duration.
    let weekly = parse(&CONVERSION.replace("length: 7d }\nfilters", "length: 1w }\nfilters"));
    assert_eq!(base.computation_hash(), weekly.computation_hash());
}

#[test]
fn the_computation_hash_changes_with_every_computation_field() {
    let base = parse(CONVERSION);
    let hash = base.computation_hash();
    type Edit = Box<dyn Fn(&mut MetricSpec)>;
    let edits: Vec<(&str, Edit)> = vec![
        ("slug", Box::new(|s| s.slug = "other_slug".into())),
        ("namespace", Box::new(|s| s.namespace = "other".into())),
        (
            "source",
            Box::new(|s| s.source = wrapt_analytics_api::MetricSource::Web),
        ),
        (
            "unit",
            Box::new(|s| s.unit = wrapt_analytics_api::MetricUnit::User),
        ),
        (
            "type",
            Box::new(|s| s.metric_type = wrapt_analytics_api::MetricType::Retention),
        ),
        (
            "grain",
            Box::new(|s| s.grain = wrapt_analytics_api::Grain::Month),
        ),
        (
            "direction",
            Box::new(|s| s.direction = wrapt_analytics_api::Direction::Decrease),
        ),
        ("filters", Box::new(|s| s.filters.clear())),
        (
            "window",
            Box::new(|s| s.window.as_mut().unwrap().length = "8d".parse().unwrap()),
        ),
        ("outcome", Box::new(|s| s.outcome = None)),
        ("population", Box::new(|s| s.population = None)),
        ("experiment", Box::new(|s| s.experiment = None)),
        (
            "event",
            Box::new(|s| s.event = Some(wrapt_analytics_api::EventSelector::Name("x".into()))),
        ),
        (
            "property",
            Box::new(|s| s.property = Some("properties.amount".into())),
        ),
    ];
    for (name, edit) in edits {
        let mut changed = base.clone();
        edit(&mut changed);
        assert_ne!(
            changed.computation_hash(),
            hash,
            "{name} must change the hash"
        );
    }
    let ratio = parse(RATIO);
    let mut denominator = ratio.clone();
    denominator.denominator.as_mut().unwrap().event =
        wrapt_analytics_api::EventSelector::Name("x".into());
    assert_ne!(ratio.computation_hash(), denominator.computation_hash());
    let mut numerator = ratio.clone();
    numerator.numerator = None;
    assert_ne!(ratio.computation_hash(), numerator.computation_hash());
    let mrr = parse(NEW_MRR);
    let mut fact = mrr.clone();
    fact.fact.as_mut().unwrap().column = "mrr_after_cents".into();
    assert_ne!(mrr.computation_hash(), fact.computation_hash());
}

#[test]
fn evaluate_arm_fields_are_the_ab_stats_sums() {
    // ADR-0072: `ArmStats { n, sum, sum_sq, cov, ratio }`, with `RatioStats { den_sum,
    // den_sum_sq, num_den_sum }`, `CovStats { sum, sum_sq, sum_xy, ratio }` and the ratio
    // covariate sums (plan D13 names). Compared by name; no dependency on wrapt-ab-stats.
    let expected = [
        "n",
        "sum",
        "sum_sq",
        "sum_num",
        "sum_den",
        "sum_num_sq",
        "sum_den_sq",
        "sum_num_den",
        "sum_x",
        "sum_x_sq",
        "sum_xy",
        "sum_z",
        "sum_z_sq",
        "sum_xz",
        "sum_yz",
        "sum_dx",
        "sum_dz",
    ];
    assert_eq!(ARM_SUM_FIELDS, expected);
    let full = ArmSums::all_populated("control");
    let value = serde_json::to_value(&full).unwrap();
    let mut names: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "arm")
        .collect();
    let mut want = expected.to_vec();
    names.sort_unstable();
    want.sort_unstable();
    assert_eq!(names, want);
    // A plain mean metric carries only the first three sums.
    let plain = serde_json::to_value(ArmSums::plain("control", 10, 4.0, 4.0)).unwrap();
    let mut plain_names: Vec<&str> = plain
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    plain_names.sort_unstable();
    assert_eq!(plain_names, ["arm", "n", "sum", "sum_sq"]);
}

#[test]
fn new_error_codes_map_to_statuses() {
    let cases: [(AnalyticsError, &str, u16); 11] = [
        (
            AnalyticsError::UnsupportedMetricType("quantile".into()),
            "unsupported_metric_type",
            422,
        ),
        (
            AnalyticsError::NoComputationChange,
            "no_computation_change",
            422,
        ),
        (AnalyticsError::QueryTimeout, "query_timeout", 503),
        (AnalyticsError::Unavailable, "service_unavailable", 503),
        (AnalyticsError::QueryTooLarge, "query_too_large", 422),
        (
            AnalyticsError::Busy {
                retry_after_secs: 5,
            },
            "busy",
            503,
        ),
        (
            AnalyticsError::RevenueUnavailable,
            "revenue_unavailable",
            503,
        ),
        (
            AnalyticsError::AgentWriteUnavailable,
            "agent_write_unavailable",
            403,
        ),
        (
            AnalyticsError::CertifiersNotConfigured,
            "certifiers_not_configured",
            409,
        ),
        (
            AnalyticsError::MetricNotCertified,
            "metric_not_certified",
            409,
        ),
        (AnalyticsError::ReadoutsDisabled, "readouts_disabled", 409),
    ];
    for (error, reason, status) in cases {
        assert_eq!(error.reason(), reason);
        assert_eq!(error.http_status(), status, "{reason}");
        // The platform code the error travels as is a registered one of the same class.
        assert_eq!(
            wrapt_core::HasErrorCode::error_code(&error).status() / 100,
            status / 100,
            "{reason}"
        );
    }
    // The old variants keep their statuses.
    assert_eq!(AnalyticsError::NotFound.http_status(), 404);
    assert_eq!(AnalyticsError::Forbidden.http_status(), 403);
    assert_eq!(
        AnalyticsError::Invalid(vec![FieldError::new("/a", "x", "y")]).http_status(),
        422
    );
    assert_eq!(AnalyticsError::Conflict("c".into()).http_status(), 409);
    assert_eq!(AnalyticsError::Disabled.http_status(), 503);
    assert_eq!(
        AnalyticsError::VersionConflict {
            current: Version::INITIAL
        }
        .http_status(),
        412
    );
    assert_eq!(AnalyticsError::Internal.http_status(), 500);
}

#[test]
fn string_enums_serialise_as_their_wire_text() {
    use wrapt_analytics_api::{
        Direction, FactView, FilterOp, Grain, MeasureKind, MetricFormat, MetricSource, MetricType,
        MetricUnit, WindowFrom,
    };
    fn check<T: serde::Serialize + Copy>(all: &[T], text: impl Fn(T) -> &'static str) {
        for value in all {
            assert_eq!(serde_json::to_value(value).unwrap(), json!(text(*value)));
        }
    }
    check(
        &[
            MetricSource::Product,
            MetricSource::Web,
            MetricSource::Revenue,
        ],
        MetricSource::as_str,
    );
    check(
        &[
            MetricType::Count,
            MetricType::Unique,
            MetricType::Sum,
            MetricType::Mean,
            MetricType::Ratio,
            MetricType::Conversion,
            MetricType::Retention,
            MetricType::Quantile,
            MetricType::TimeToEvent,
        ],
        MetricType::as_str,
    );
    check(
        &[
            MetricUnit::Visitor,
            MetricUnit::User,
            MetricUnit::Account,
            MetricUnit::Company,
            MetricUnit::Session,
        ],
        MetricUnit::as_str,
    );
    check(&[Grain::Day, Grain::Week, Grain::Month], Grain::as_str);
    check(
        &[
            MetricFormat::Number,
            MetricFormat::Percent,
            MetricFormat::Currency,
            MetricFormat::Duration,
        ],
        MetricFormat::as_str,
    );
    check(
        &[Direction::Increase, Direction::Decrease],
        Direction::as_str,
    );
    check(
        &[
            FilterOp::Eq,
            FilterOp::Neq,
            FilterOp::In,
            FilterOp::NotIn,
            FilterOp::Gt,
            FilterOp::Gte,
            FilterOp::Lt,
            FilterOp::Lte,
            FilterOp::Contains,
            FilterOp::NotContains,
            FilterOp::StartsWith,
            FilterOp::IsSet,
            FilterOp::IsNotSet,
        ],
        FilterOp::as_str,
    );
    check(
        &[
            WindowFrom::Calendar,
            WindowFrom::Anchor,
            WindowFrom::Exposure,
        ],
        WindowFrom::as_str,
    );
    check(
        &[
            MeasureKind::Count,
            MeasureKind::Unique,
            MeasureKind::Sum,
            MeasureKind::Mean,
        ],
        MeasureKind::as_str,
    );
    check(&[FactView::Facts, FactView::Summary], FactView::as_str);
}

#[test]
fn ad_hoc_query_shapes() {
    use wrapt_analytics_api::{AdHocQuery, ReturnEvent, Series};

    // Explorer opt-outs default off and stay out of the JSON when off.
    let trend: AdHocQuery = serde_json::from_value(json!({
        "kind": "trend", "grain": "hour",
        "series": [{"id": "A", "event": "signup", "measure": {"type": "count"}}],
        "range": {"last": "7d"},
    }))
    .unwrap();
    let AdHocQuery::Trend(t) = &trend else {
        panic!("a trend")
    };
    assert!(!t.include_internal && t.environment.is_none());
    let back = serde_json::to_value(&trend).unwrap();
    assert!(back.get("include_internal").is_none() && back.get("environment").is_none());
    let opted: AdHocQuery = serde_json::from_value(json!({
        "kind": "breakdown", "fields": ["country"], "range": {"last": "7d"},
        "measure": {"id": "A", "event": "signup", "measure": {"type": "count"}},
        "include_internal": true, "environment": "staging",
    }))
    .unwrap();
    let AdHocQuery::Breakdown(b) = opted else {
        panic!("a breakdown")
    };
    assert!(b.include_internal);
    assert_eq!(b.environment.as_deref(), Some("staging"));
    // Unknown fields are refused.
    assert!(
        serde_json::from_value::<AdHocQuery>(json!({
            "kind": "trend", "grain": "day", "series": [], "range": {"last": "7d"}, "nope": 1,
        }))
        .is_err()
    );

    // The three kinds of return event.
    for (value, expect) in [
        (json!({"metric": "MET-4"}), "metric"),
        (json!({"event": ["a", "b"], "filters": []}), "event"),
        (json!({"any_event": true}), "any"),
    ] {
        let ret: ReturnEvent = serde_json::from_value(value).unwrap();
        let kind = match ret {
            ReturnEvent::Metric { .. } => "metric",
            ReturnEvent::Event { .. } => "event",
            ReturnEvent::Any { .. } => "any",
        };
        assert_eq!(kind, expect);
    }
    // A retention query defaults its cohort event.
    let q: AdHocQuery = serde_json::from_value(json!({
        "kind": "retention", "return": {"any_event": true}, "period": "day", "periods": 7,
        "mode": "unbounded", "unit": "account", "range": {"last": "30d"},
    }))
    .unwrap();
    let AdHocQuery::Retention(r) = q else {
        panic!("a retention")
    };
    assert_eq!(r.cohort.names(), ["account_created"]);
    assert_eq!(r.namespace, None);
    // Every ad hoc kind accepts an explicit namespace.
    for body in [
        json!({"kind": "trend", "series": [], "grain": "day", "range": {"last": "7d"}, "namespace": "web"}),
        json!({"kind": "breakdown", "measure": {"id": "A", "event": "e", "measure": {"type": "count"}},
               "fields": ["country"], "range": {"last": "7d"}, "namespace": "web"}),
        json!({"kind": "retention", "return": {"any_event": true}, "period": "day", "periods": 7,
               "mode": "unbounded", "unit": "account", "range": {"last": "30d"}, "namespace": "web"}),
    ] {
        let q: AdHocQuery = serde_json::from_value(body).unwrap();
        assert_eq!(serde_json::to_value(&q).unwrap()["namespace"], "web");
    }

    // A series names itself in a trend and not in a metric query.
    let series: Series = serde_json::from_value(json!({"segment": {}, "points": []})).unwrap();
    assert_eq!(series.id, None);
    assert!(serde_json::to_value(&series).unwrap().get("id").is_none());
    let named = Series {
        id: Some("formula".to_owned()),
        ..series
    };
    assert_eq!(serde_json::to_value(&named).unwrap()["id"], "formula");
}

#[test]
fn the_data_class_of_a_response_is_null_without_one() {
    use wrapt_analytics_api::QueryMeta;
    let meta = QueryMeta {
        version: Some(1),
        freshness: "2026-10-01T00:00:00Z".parse().unwrap(),
        sampled: false,
        query_id: "q".into(),
        direction: None,
        format: None,
        unit: None,
        data_class: None,
        deprecated: false,
        definition_changes: vec![],
        estimate: false,
        cookieless_share: None,
        duplicate_rate: None,
        description: String::new(),
        notes: vec![],
        sql: None,
    };
    let json = serde_json::to_value(&meta).unwrap();
    assert!(json["data_class"].is_null(), "present and null: {json}");
    assert!(json.as_object().unwrap().contains_key("data_class"));
}

#[test]
fn event_references_name_every_event_with_its_pointer() {
    let conversion = parse(CONVERSION);
    let refs: Vec<(String, String)> = conversion
        .event_references()
        .into_iter()
        .map(|r| (r.pointer, r.name))
        .collect();
    assert_eq!(
        refs,
        vec![
            (
                "/population/anchor/event".to_owned(),
                "workspace_created".to_owned()
            ),
            ("/outcome/event".to_owned(), "import_started".to_owned()),
        ]
    );
    let ratio: MetricSpec = serde_json::from_value(json!({
        "slug": "ratio_one", "name": "A ratio", "source": "product", "namespace": "toucan",
        "type": "ratio", "unit": "account",
        "numerator": {"type": "count", "event": ["a_b", "c_d"]},
        "denominator": {"type": "count", "event": {"any_of": ["e_f"]}},
    }))
    .unwrap();
    let pointers: Vec<String> = ratio
        .event_references()
        .into_iter()
        .map(|r| r.pointer)
        .collect();
    assert_eq!(
        pointers,
        vec![
            "/numerator/event/0",
            "/numerator/event/1",
            "/denominator/event/any_of/0"
        ]
    );
}
