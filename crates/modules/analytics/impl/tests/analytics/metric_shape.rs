//! Shaping metric rows into series (plan DT4 A6, D7, D16): buckets in a timezone, zero fill,
//! segment order, `complete` flags, the visitor estimate and `definition_changes`. Pure.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use wrapt_analytics::compile::metric::{
    MetricRow, SeriesShape, bucket_start, bucket_starts, definition_changes, shape_series,
};
use wrapt_analytics_api::{Grain, MetricType, MetricUnit};
use wrapt_core::Timestamp;

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn secs(text: &str) -> u32 {
    u32::try_from(ts(text).as_jiff().as_second()).unwrap()
}

fn shape(
    metric_type: MetricType,
    unit: MetricUnit,
    grain: Grain,
    from: &str,
    to: &str,
) -> SeriesShape {
    SeriesShape {
        metric_type,
        unit,
        grain,
        timezone: "UTC".to_owned(),
        segments: Vec::new(),
        from: ts(from),
        to: ts(to),
        window_minutes: 0,
    }
}

fn row(bucket: &str, sa: &str, numerator: f64, denominator: f64, units: u64, cl: u64) -> MetricRow {
    MetricRow {
        bucket: secs(bucket),
        sa: sa.to_owned(),
        sb: String::new(),
        numerator,
        denominator,
        units,
        cookieless_units: cl,
    }
}

#[test]
fn buckets_follow_the_timezone_and_the_calendar() {
    // Monday weeks in Berlin across the end of summer time (2026-10-25).
    let starts = bucket_starts(
        ts("2026-10-14T12:00:00Z"),
        ts("2026-11-03T00:00:00Z"),
        Grain::Week,
        "Europe/Berlin",
    )
    .unwrap();
    let text: Vec<String> = starts.iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        [
            "2026-10-11T22:00:00Z",
            "2026-10-18T22:00:00Z",
            "2026-10-25T23:00:00Z",
            "2026-11-01T23:00:00Z"
        ]
    );
    let month = bucket_start(ts("2026-02-28T23:30:00Z"), Grain::Month, "Europe/Berlin").unwrap();
    assert_eq!(month.to_string(), "2026-02-28T23:00:00Z");
    let day = bucket_start(ts("2026-10-28T23:30:00Z"), Grain::Day, "UTC").unwrap();
    assert_eq!(day.to_string(), "2026-10-28T00:00:00Z");
    let err = bucket_start(ts("2026-10-28T00:00:00Z"), Grain::Day, "Mars/Base").unwrap_err();
    assert_eq!(err.pointer, "/timezone");
}

#[test]
fn counts_fill_gaps_with_zero_and_means_with_null() {
    let rows = [
        row("2026-10-05T00:00:00Z", "", 4.0, 0.0, 3, 0),
        row("2026-10-19T00:00:00Z", "", 6.0, 0.0, 2, 0),
    ];
    let s = shape(
        MetricType::Count,
        MetricUnit::Account,
        Grain::Week,
        "2026-10-05T00:00:00Z",
        "2026-10-26T00:00:00Z",
    );
    let shaped = shape_series(&s, &rows, ts("2026-11-01T00:00:00Z"));
    assert_eq!(shaped.series.len(), 1);
    let points = &shaped.series[0].points;
    let values: Vec<Option<f64>> = points.iter().map(|p| p.value).collect();
    assert_eq!(values, [Some(4.0), Some(0.0), Some(6.0)]);
    assert_eq!(points[0].numerator, Some(4.0));
    assert_eq!(points[0].denominator, None);
    assert_eq!(points[1].units, Some(0));
    assert!(points.iter().all(|p| p.complete));
    assert!(!shaped.estimate);

    let mean = shape(
        MetricType::Mean,
        MetricUnit::Account,
        Grain::Week,
        "2026-10-05T00:00:00Z",
        "2026-10-19T00:00:00Z",
    );
    let shaped = shape_series(
        &mean,
        &[row("2026-10-05T00:00:00Z", "", 35.0, 2.0, 2, 0)],
        ts("2026-11-01T00:00:00Z"),
    );
    let p = &shaped.series[0].points;
    assert_eq!(p[0].value, Some(17.5));
    assert_eq!((p[0].numerator, p[0].denominator), (Some(35.0), Some(2.0)));
    assert_eq!(p[1].value, None);

    // Unique: the value is the distinct units, with no numerator.
    let unique = shape(
        MetricType::Unique,
        MetricUnit::Account,
        Grain::Day,
        "2026-10-05T00:00:00Z",
        "2026-10-06T00:00:00Z",
    );
    let shaped = shape_series(
        &unique,
        &[row("2026-10-05T00:00:00Z", "", 2.0, 0.0, 2, 0)],
        ts("2026-11-01T00:00:00Z"),
    );
    let p = &shaped.series[0].points[0];
    assert_eq!(
        (p.value, p.numerator, p.denominator, p.units),
        (Some(2.0), None, None, Some(2))
    );
}

#[test]
fn ratios_divide_and_a_zero_denominator_is_null() {
    let s = shape(
        MetricType::Ratio,
        MetricUnit::Account,
        Grain::Week,
        "2026-10-05T00:00:00Z",
        "2026-10-19T00:00:00Z",
    );
    let rows = [
        row("2026-10-05T00:00:00Z", "", 2.0, 3.0, 2, 0),
        row("2026-10-12T00:00:00Z", "", 2.0, 0.0, 1, 0),
    ];
    let shaped = shape_series(&s, &rows, ts("2026-11-01T00:00:00Z"));
    let p = &shaped.series[0].points;
    assert!((p[0].value.unwrap() - 2.0 / 3.0).abs() < 1e-12);
    assert_eq!(p[1].value, None);
    assert_eq!(p[1].numerator, Some(2.0));
}

#[test]
fn cohort_points_are_complete_once_every_window_has_ended() {
    // A 7d window from the anchor: the week of 09-07 closes its windows by 09-21.
    let mut s = shape(
        MetricType::Conversion,
        MetricUnit::Account,
        Grain::Week,
        "2026-09-07T00:00:00Z",
        "2026-09-21T00:00:00Z",
    );
    s.window_minutes = 7 * 24 * 60;
    let rows = [
        row("2026-09-07T00:00:00Z", "", 1.0, 2.0, 2, 0),
        row("2026-09-14T00:00:00Z", "", 0.0, 1.0, 1, 0),
    ];
    // data_through 09-22: the first week's windows all end by 09-21, the second week's by 09-28.
    let shaped = shape_series(&s, &rows, ts("2026-09-22T00:00:00Z"));
    let p = &shaped.series[0].points;
    assert_eq!(p[0].value, Some(0.5));
    assert_eq!(
        (p[0].numerator, p[0].denominator, p[0].units),
        (Some(1.0), Some(2.0), Some(2))
    );
    assert!(p[0].complete);
    assert!(!p[1].complete);
}

#[test]
fn segments_sort_with_other_last_and_name_their_fields() {
    let mut s = shape(
        MetricType::Count,
        MetricUnit::Account,
        Grain::Day,
        "2026-10-05T00:00:00Z",
        "2026-10-06T00:00:00Z",
    );
    s.segments = vec!["country".to_owned()];
    let rows = [
        row("2026-10-05T00:00:00Z", "other", 1.0, 0.0, 1, 0),
        row("2026-10-05T00:00:00Z", "FR", 2.0, 0.0, 2, 0),
        row("2026-10-05T00:00:00Z", "DE", 3.0, 0.0, 3, 0),
    ];
    let shaped = shape_series(&s, &rows, ts("2026-11-01T00:00:00Z"));
    let order: Vec<BTreeMap<String, String>> =
        shaped.series.iter().map(|x| x.segment.clone()).collect();
    let values: Vec<&str> = order.iter().map(|m| m["country"].as_str()).collect();
    assert_eq!(values, ["DE", "FR", "other"]);
}

#[test]
fn a_multi_day_visitor_bucket_with_cookieless_keys_is_an_estimate() {
    let mut s = shape(
        MetricType::Unique,
        MetricUnit::Visitor,
        Grain::Week,
        "2026-09-07T00:00:00Z",
        "2026-09-14T00:00:00Z",
    );
    let shaped = shape_series(
        &s,
        &[row("2026-09-07T00:00:00Z", "", 3.0, 0.0, 3, 2)],
        ts("2026-11-01T00:00:00Z"),
    );
    assert!(shaped.estimate);
    assert!((shaped.cookieless_share.unwrap() - 2.0 / 3.0).abs() < 1e-12);
    // A day bucket is exact, and so is a week without cookieless keys.
    s.grain = Grain::Day;
    let exact = shape_series(
        &s,
        &[row("2026-09-07T00:00:00Z", "", 3.0, 0.0, 3, 2)],
        ts("2026-11-01T00:00:00Z"),
    );
    assert!(!exact.estimate && exact.cookieless_share.is_none());
    s.grain = Grain::Week;
    let none = shape_series(
        &s,
        &[row("2026-09-07T00:00:00Z", "", 3.0, 0.0, 3, 0)],
        ts("2026-11-01T00:00:00Z"),
    );
    assert!(!none.estimate);
}

#[test]
fn definition_changes_are_the_versions_created_inside_the_range() {
    let versions = [
        (1, ts("2026-09-01T00:00:00Z")),
        (2, ts("2026-10-01T12:00:00Z")),
        (3, ts("2026-10-10T00:00:00Z")),
    ];
    let changes = definition_changes(
        &versions,
        ts("2026-10-01T00:00:00Z"),
        ts("2026-10-10T00:00:00Z"),
    );
    let seen: Vec<u32> = changes.iter().map(|c| c.version).collect();
    assert_eq!(seen, [2]);
}

#[test]
fn the_creation_of_version_one_is_not_a_definition_change() {
    let versions = [
        (1, ts("2026-10-02T00:00:00Z")),
        (2, ts("2026-10-03T00:00:00Z")),
    ];
    let changes = definition_changes(
        &versions,
        ts("2026-10-01T00:00:00Z"),
        ts("2026-10-10T00:00:00Z"),
    );
    let seen: Vec<u32> = changes.iter().map(|c| c.version).collect();
    assert_eq!(seen, [2]);
}

#[test]
fn the_bucket_in_progress_of_an_event_metric_is_not_complete() {
    // Weekly counts; data_through is Wednesday 2026-10-21: the week of 10-19 ends 10-26.
    let s = shape(
        MetricType::Count,
        MetricUnit::Account,
        Grain::Week,
        "2026-10-05T00:00:00Z",
        "2026-10-26T00:00:00Z",
    );
    let rows = [row("2026-10-19T00:00:00Z", "", 6.0, 0.0, 2, 0)];
    let shaped = shape_series(&s, &rows, ts("2026-10-21T00:00:00Z"));
    let flags: Vec<bool> = shaped.series[0].points.iter().map(|p| p.complete).collect();
    assert_eq!(flags, [true, true, false]);
    // A bucket that ends exactly at data_through is complete.
    let shaped = shape_series(&s, &rows, ts("2026-10-26T00:00:00Z"));
    assert!(shaped.series[0].points.iter().all(|p| p.complete));
}
