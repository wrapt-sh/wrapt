//! Metric series (plan DT4 D7, D8, D16): one SQL per metric query that returns
//! `(bucket, sa, sb, numerator, denominator, units, cookieless_units)` rows, and the pure
//! functions that shape those rows into [`Series`].
//!
//! Event metrics (`count`, `unique`, `sum`, `mean`, `ratio`) scan each measure's events,
//! pre-aggregate per unit, fold segment combinations beyond the top 20 into `other` before
//! aggregating (so distinct counts stay correct), resolve merged persons once per distinct
//! person (unit `user`) and aggregate per bucket. Cohort metrics (`conversion`, `retention`)
//! find each unit's first anchor event, put the unit in the bucket of that anchor and look for
//! an outcome inside the window.

use std::collections::BTreeMap;

use jiff::Span;
use jiff::tz::TimeZone;
use wrapt_analytics_api::{
    DefinitionChange, EventSelector, Filter, Grain, Measure, MeasureKind, MetricSource, MetricSpec,
    MetricType, MetricUnit, Outcome, Point, Series, SqlValue,
};
use wrapt_core::{FieldError, Timestamp};

use super::filters::{Segment, segment};
use super::sql::{Compiled, Dbs, SqlBuilder, json_path};
use super::units::{ZERO_UUID, resolved_person, unit_expr};
use super::{CompileResult, FilterAt, Scan, Scope, scan_sql};
use crate::fields::valid_property_path;

pub(crate) fn millis(ts: Timestamp) -> i64 {
    ts.as_jiff().as_millisecond()
}

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

// ---------------------------------------------------------------------------------------------
// Calendar buckets.

pub(crate) fn zone(timezone: &str) -> CompileResult<TimeZone> {
    TimeZone::get(timezone).map_err(|_| {
        fail(
            "/timezone",
            "invalid_timezone",
            "the timezone is not an IANA name such as Europe/Berlin",
        )
    })
}

pub(crate) fn date_start(date: jiff::civil::Date, tz: &TimeZone) -> CompileResult<Timestamp> {
    date.to_zoned(tz.clone())
        .and_then(|z| z.start_of_day())
        .map(|z| Timestamp::from(z.timestamp()))
        .map_err(|_| fail("/timezone", "invalid_timezone", "the date is out of range"))
}

pub(crate) fn bucket_date(ts: Timestamp, grain: Grain, tz: &TimeZone) -> jiff::civil::Date {
    let date = ts.as_jiff().to_zoned(tz.clone()).date();
    match grain {
        Grain::Day => date,
        Grain::Week => date
            .checked_sub(Span::new().days(i64::from(date.weekday().to_monday_zero_offset())))
            .unwrap_or(date),
        Grain::Month => date.first_of_month(),
    }
}

pub(crate) fn next_date(date: jiff::civil::Date, grain: Grain) -> Option<jiff::civil::Date> {
    let span = match grain {
        Grain::Day => Span::new().days(1),
        Grain::Week => Span::new().weeks(1),
        Grain::Month => Span::new().months(1),
    };
    date.checked_add(span).ok()
}

/// The start of the bucket of `ts`: days, Monday weeks and months in `timezone`.
///
/// # Errors
/// `/timezone` when the zone is not an IANA name.
pub fn bucket_start(ts: Timestamp, grain: Grain, timezone: &str) -> CompileResult<Timestamp> {
    let tz = zone(timezone)?;
    date_start(bucket_date(ts, grain, &tz), &tz)
}

/// The bucket starts of `[from, to)`, the first one at or before `from`.
///
/// # Errors
/// `/timezone` when the zone is not an IANA name.
pub fn bucket_starts(
    from: Timestamp,
    to: Timestamp,
    grain: Grain,
    timezone: &str,
) -> CompileResult<Vec<Timestamp>> {
    let tz = zone(timezone)?;
    let mut date = bucket_date(from, grain, &tz);
    let mut out = Vec::new();
    loop {
        let start = date_start(date, &tz)?;
        if start >= to {
            break;
        }
        out.push(start);
        match next_date(date, grain) {
            Some(next) => date = next,
            None => break,
        }
    }
    Ok(out)
}

pub(crate) fn bucket_end(start: Timestamp, grain: Grain, timezone: &str) -> Option<Timestamp> {
    let tz = zone(timezone).ok()?;
    let date = bucket_date(start, grain, &tz);
    date_start(next_date(date, grain)?, &tz).ok()
}

/// The SQL of a bucket start (unix seconds) of the DateTime `column` in the zone `tz`, a
/// placeholder of the validated zone name.
pub(crate) fn bucket_sql(column: &str, grain: Grain, tz: &str) -> String {
    // ClickHouse accepts a query parameter as the timezone argument (checked on 26.8): the
    // parameter is substituted as a constant, so the zone name is never SQL text.
    let start = match grain {
        Grain::Day => format!("toStartOfDay({column}, {tz})"),
        Grain::Week => format!("toDateTime(toStartOfWeek({column}, 1, {tz}), {tz})"),
        Grain::Month => format!("toDateTime(toStartOfMonth({column}, {tz}), {tz})"),
    };
    format!("toUInt32(toUnixTimestamp({start}))")
}

// ---------------------------------------------------------------------------------------------
// Compiling.

/// What a metric query needs.
#[derive(Debug, Clone)]
pub struct MetricInput<'a> {
    /// The definition.
    pub spec: &'a MetricSpec,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The properties of the metric's namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// Up to two fields to split by.
    pub segments: &'a [String],
    /// Extra filters of the request.
    pub filters: &'a [Filter],
    /// The bucket.
    pub grain: Grain,
    /// IANA zone of the buckets.
    pub timezone: &'a str,
    /// Inclusive start.
    pub from: Timestamp,
    /// Exclusive end.
    pub to: Timestamp,
}

/// What shaping needs to know about the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesShape {
    /// The metric type.
    pub metric_type: MetricType,
    /// The unit.
    pub unit: MetricUnit,
    /// The bucket.
    pub grain: Grain,
    /// IANA zone.
    pub timezone: String,
    /// The segment fields, in order.
    pub segments: Vec<String>,
    /// Inclusive start.
    pub from: Timestamp,
    /// Exclusive end.
    pub to: Timestamp,
    /// Offset plus length of a cohort window, in minutes; 0 for event metrics.
    pub window_minutes: u64,
}

/// A compiled metric query.
#[derive(Debug, Clone)]
pub struct CompiledMetric {
    /// The SQL and its parameters.
    pub compiled: Compiled,
    /// What to shape the rows with.
    pub shape: SeriesShape,
}

/// One result row.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
pub struct MetricRow {
    /// Bucket start, unix seconds.
    pub bucket: u32,
    /// First segment value (empty without segments).
    pub sa: String,
    /// Second segment value.
    pub sb: String,
    /// The numerator (or the value of `count`, `sum` and `unique`).
    pub numerator: f64,
    /// The denominator (0 where the type has none).
    pub denominator: f64,
    /// Distinct units.
    pub units: u64,
    /// Distinct cookie-less visitor keys (unit `visitor`).
    pub cookieless_units: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stat {
    Count,
    Unique,
    Sum,
}

pub(crate) struct MeasureSql<'a> {
    pub(crate) stat: Stat,
    pub(crate) events: Vec<String>,
    pub(crate) events_pointer: String,
    pub(crate) filters: Vec<FilterAt<'a>>,
    /// The numeric property expression, for sums.
    pub(crate) amount: Option<String>,
}

pub(crate) fn event_names(selector: &EventSelector) -> Vec<String> {
    selector.names().iter().map(|s| (*s).to_owned()).collect()
}

pub(crate) fn filters_at<'a>(filters: &'a [Filter], pointer: &str) -> Vec<FilterAt<'a>> {
    filters
        .iter()
        .enumerate()
        .map(|(i, filter)| FilterAt {
            filter,
            pointer: format!("{pointer}/{i}"),
        })
        .collect()
}

pub(crate) fn amount_expr(property: Option<&String>, pointer: &str) -> CompileResult<String> {
    let path = property
        .and_then(|p| p.strip_prefix("properties."))
        .filter(|p| valid_property_path(p))
        .ok_or_else(|| {
            fail(
                pointer,
                "invalid_property",
                "a numeric property is `properties.<path>`",
            )
        })?;
    let segments: Vec<String> = path.split('.').map(str::to_owned).collect();
    Ok(format!(
        "toFloat64OrNull(toString({}))",
        json_path("properties", &segments)?
    ))
}

pub(crate) fn required<'a, T>(value: Option<&'a T>, pointer: &str) -> CompileResult<&'a T> {
    value.ok_or_else(|| fail(pointer, "required", "the definition lacks this field"))
}

fn measure_of<'a>(m: &'a Measure, pointer: &str) -> CompileResult<MeasureSql<'a>> {
    let stat = match m.kind {
        MeasureKind::Count => Stat::Count,
        MeasureKind::Unique => Stat::Unique,
        MeasureKind::Sum => Stat::Sum,
        MeasureKind::Mean => {
            return Err(fail(
                &format!("{pointer}/type"),
                "invalid_measure",
                "a ratio measure is count, unique or sum",
            ));
        }
    };
    Ok(MeasureSql {
        stat,
        events: event_names(&m.event),
        events_pointer: format!("{pointer}/event"),
        filters: filters_at(&m.filters, &format!("{pointer}/filters")),
        amount: if stat == Stat::Sum {
            Some(amount_expr(
                m.property.as_ref(),
                &format!("{pointer}/property"),
            )?)
        } else {
            None
        },
    })
}

pub(crate) fn measures_of(spec: &MetricSpec) -> CompileResult<Vec<MeasureSql<'_>>> {
    let single = |stat: Stat, amount: bool| -> CompileResult<Vec<MeasureSql<'_>>> {
        let event = required(spec.event.as_ref(), "/event")?;
        Ok(vec![MeasureSql {
            stat,
            events: event_names(event),
            events_pointer: "/event".to_owned(),
            filters: Vec::new(),
            amount: if amount {
                Some(amount_expr(spec.property.as_ref(), "/property")?)
            } else {
                None
            },
        }])
    };
    match spec.metric_type {
        MetricType::Count => single(Stat::Count, false),
        MetricType::Unique => single(Stat::Unique, false),
        MetricType::Sum | MetricType::Mean => single(Stat::Sum, true),
        MetricType::Ratio => Ok(vec![
            measure_of(
                required(spec.numerator.as_ref(), "/numerator")?,
                "/numerator",
            )?,
            measure_of(
                required(spec.denominator.as_ref(), "/denominator")?,
                "/denominator",
            )?,
        ]),
        other => Err(fail(
            "/type",
            "unsupported_metric_type",
            &format!("{} metrics are not computed yet", other.as_str()),
        )),
    }
}

struct Segs {
    exprs: [String; 2],
    joins: Vec<String>,
    count: usize,
}

fn segments_of(scope: &Scope, fields: &[String]) -> CompileResult<Segs> {
    if fields.len() > 2 {
        return Err(fail("/segments", "too_many", "at most two segments"));
    }
    let mut exprs = ["''".to_owned(), "''".to_owned()];
    let mut joins = Vec::new();
    for (i, field) in fields.iter().enumerate() {
        let Segment { expr, join } = segment(scope, field, i + 1, &format!("/segments/{i}"))?;
        exprs[i] = expr;
        joins.extend(join);
    }
    Ok(Segs {
        exprs,
        joins,
        count: fields.len(),
    })
}

/// The `sa` and `sb` of a folded row: the top combinations stay, the rest read `other`.
pub(crate) fn fold_exprs(
    count: usize,
    tuple: &str,
    sa: &str,
    sb: &str,
    top: &str,
) -> (String, String) {
    if count == 0 {
        return (sa.to_owned(), sb.to_owned());
    }
    let keep = format!("{tuple} IN (SELECT {tuple} FROM {top})");
    let first = format!("if({keep}, {sa}, 'other')");
    let second = if count >= 2 {
        format!("if({keep}, {sb}, 'other')")
    } else {
        sb.to_owned()
    };
    (first, second)
}

/// Compiles a metric query.
///
/// # Errors
/// An unsupported type, a missing field of the definition, an unknown field or operand in a
/// filter or segment, an invalid event name or timezone.
pub fn compile_metric(input: &MetricInput<'_>) -> CompileResult<CompiledMetric> {
    compile_metric_top(input, TOP_SEGMENTS)
}

/// The segment combinations a metric query keeps before it folds the rest into `other`.
pub const TOP_SEGMENTS: usize = 20;

/// [`compile_metric`] keeping the `top` most frequent segment combinations (precomputation keeps
/// 500, plan DT4 D19).
///
/// # Errors
/// As [`compile_metric`].
pub fn compile_metric_top(input: &MetricInput<'_>, top: usize) -> CompileResult<CompiledMetric> {
    let spec = input.spec;
    zone(input.timezone)?;
    if input.from >= input.to {
        return Err(fail(
            "/range",
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    if spec.source == MetricSource::Revenue {
        super::revenue::check_series(spec, input.segments)?;
    }
    let unit = unit_expr(spec.unit, input.dbs);
    let cohort = matches!(
        spec.metric_type,
        MetricType::Conversion | MetricType::Retention
    );
    // D10, ADR-0068: conversion and retention stitch events of one unit across days, so they are
    // person-level by use, whatever the unit; the other types follow the unit.
    let scope = Scope::series(
        input.dbs.clone(),
        &spec.namespace,
        input.property_ids.clone(),
        input.property_slugs.clone(),
        cohort || unit.person_level,
    );
    let segs = segments_of(&scope, input.segments)?;
    let mut b = SqlBuilder::new();
    let tz = b.param(SqlValue::String(input.timezone.to_owned()));
    let (sql, window_minutes) = if cohort {
        cohort_sql(&mut b, &scope, input, &segs, &tz, top)?
    } else if spec.source == MetricSource::Revenue {
        (super::revenue::series_sql(&mut b, input, &tz)?, 0)
    } else {
        (series_sql(&mut b, &scope, input, &segs, &tz, top)?, 0)
    };
    Ok(CompiledMetric {
        compiled: b.finish_with(sql),
        shape: SeriesShape {
            metric_type: spec.metric_type,
            unit: spec.unit,
            grain: input.grain,
            timezone: input.timezone.to_owned(),
            segments: input.segments.to_vec(),
            from: input.from,
            to: input.to,
            window_minutes,
        },
    })
}

/// An `ASOF LEFT JOIN` that gives each cookie-less event the key (`cs_key`) of the derived
/// session (`analytics.sessions`, recovered visitor hash) that started at or before it.
fn cookieless_session_join(b: &mut SqlBuilder, scope: &Scope) -> String {
    let ids = b.param(SqlValue::UInt16Array(scope.property_ids.clone()));
    let ns = b.param(SqlValue::String(scope.namespace.clone()));
    let db = &scope.dbs.analytics;
    format!(
        "ASOF LEFT JOIN (SELECT s.property_id AS cs_p, h.vh AS cs_vh, s.start AS cs_start, \
         s.session_key AS cs_key FROM {db}.sessions AS s FINAL \
         INNER JOIN (SELECT DISTINCT toString(cityHash64(visitor_hash, \
         toUnixTimestamp64Milli(timestamp))) AS hk, visitor_hash AS vh FROM {db}.events \
         WHERE property_id IN {ids} AND namespace = {ns} AND id_mode = 'cookieless' \
         AND visitor_hash != 0) AS h ON s.session_key = h.hk \
         WHERE s.property_id IN {ids} AND s.namespace = {ns}) AS cs \
         ON e.property_id = cs.cs_p AND e.visitor_hash = cs.cs_vh AND e.timestamp >= cs.cs_start"
    )
}

fn series_sql(
    b: &mut SqlBuilder,
    scope: &Scope,
    input: &MetricInput<'_>,
    segs: &Segs,
    tz: &str,
    top: usize,
) -> CompileResult<String> {
    let spec = input.spec;
    let mut unit = unit_expr(spec.unit, &scope.dbs);
    let mut session_joins: Vec<String> = Vec::new();
    if spec.unit == MetricUnit::Session {
        // Cookie-less events carry no `session_id`; they take the key of the derived session
        // they fall in (A2-3), the same boundaries as the web session report.
        session_joins.push(cookieless_session_join(b, scope));
        unit.key = "if(session_id != '', session_id, cs_key)".to_owned();
        unit.valid = Some("(session_id != '' OR cs_key != '')".to_owned());
    }
    let measures = measures_of(spec)?;
    let bucket = bucket_sql("timestamp", input.grain, tz);
    let mut scans = Vec::new();
    for (k, m) in measures.iter().enumerate() {
        let mut filters = filters_at(&spec.filters, "/filters");
        filters.extend(filters_at(input.filters, "/request/filters"));
        filters.extend(m.filters.iter().cloned());
        let mut extra: Vec<String> = unit.valid.iter().cloned().collect();
        let value = match &m.amount {
            Some(expr) => {
                extra.push(format!("{expr} IS NOT NULL"));
                format!("ifNull({expr}, 0)")
            }
            None => "toFloat64(0)".to_owned(),
        };
        let sql = scan_sql(
            b,
            scope,
            &Scan {
                select: vec![
                    ("k".to_owned(), format!("toUInt8({k})")),
                    ("b".to_owned(), bucket.clone()),
                    ("sa".to_owned(), segs.exprs[0].clone()),
                    ("sb".to_owned(), segs.exprs[1].clone()),
                    ("u".to_owned(), unit.key.clone()),
                    ("v".to_owned(), value),
                ],
                events: &m.events,
                events_pointer: m.events_pointer.clone(),
                filters,
                from: Some(input.from),
                to: input.to,
                extra,
                joins: segs.joins.iter().chain(&session_joins).cloned().collect(),
            },
        )?;
        scans.push(sql);
    }
    let mut ctes = vec![format!("scan AS ({})", scans.join(" UNION ALL "))];
    if segs.count > 0 {
        ctes.push(format!(
            "top AS (SELECT sa, sb FROM scan GROUP BY sa, sb ORDER BY count() DESC, sa ASC, \
                 sb ASC LIMIT {top})"
        ));
    }
    let (sa_o, sb_o) = fold_exprs(segs.count, "(sa, sb)", "sa", "sb", "top");
    ctes.push(format!(
        "per_unit AS (SELECT k, b, {sa_o} AS sa_o, {sb_o} AS sb_o, u, count() AS c, sum(v) AS sv \
         FROM scan GROUP BY k, b, sa_o, sb_o, u)"
    ));
    let (last, u, c, sv) = if unit.needs_resolution {
        ctes.push(format!(
            "resolved AS (SELECT k, b, sa_o, sb_o, {} AS u2, sum(c) AS c2, sum(sv) AS sv2 \
             FROM per_unit GROUP BY k, b, sa_o, sb_o, u2)",
            resolved_person(&scope.dbs, "u")
        ));
        ("resolved", "u2", "c2", "sv2")
    } else {
        ("per_unit", "u", "c", "sv")
    };
    let stat = |k: usize| -> String {
        match measures[k].stat {
            Stat::Count => format!("toFloat64(sumIf({c}, k = {k}))"),
            Stat::Sum => format!("toFloat64(sumIf({sv}, k = {k}))"),
            Stat::Unique => format!("toFloat64(countIf(k = {k}))"),
        }
    };
    let (numerator, denominator) = match spec.metric_type {
        MetricType::Mean => (stat(0), format!("toFloat64(uniqExact({u}))")),
        MetricType::Ratio => (stat(0), stat(1)),
        _ => (stat(0), "toFloat64(0)".to_owned()),
    };
    let cookieless = if unit.visitor {
        format!("toUInt64(uniqExactIf({u}, startsWith({u}, 'h:')))")
    } else {
        "toUInt64(0)".to_owned()
    };
    Ok(format!(
        "WITH {} SELECT b AS bucket, sa_o AS sa, sb_o AS sb, {numerator} AS numerator, \
         {denominator} AS denominator, toUInt64(uniqExact({u})) AS units, {cookieless} AS cookieless_units \
         FROM {last} GROUP BY b, sa_o, sb_o ORDER BY bucket, sa, sb",
        ctes.join(", ")
    ))
}

fn cohort_sql(
    b: &mut SqlBuilder,
    scope: &Scope,
    input: &MetricInput<'_>,
    segs: &Segs,
    tz: &str,
    top: usize,
) -> CompileResult<(String, u64)> {
    let spec = input.spec;
    let unit = unit_expr(spec.unit, &scope.dbs);
    let revenue = spec.source == MetricSource::Revenue;
    let anchor = &required(spec.population.as_ref(), "/population")?.anchor;
    let outcome = match (spec.outcome.as_ref(), revenue) {
        (Some(Outcome::Event(outcome)), false) => Some(outcome),
        (Some(Outcome::RevenueFact { .. }), true) => None,
        _ => {
            return Err(fail(
                "/outcome",
                "required",
                "an outcome of the metric's source is required",
            ));
        }
    };
    // A revenue conversion keys its population events by `account_ref` (plan D20).
    let key = if revenue {
        super::revenue::ANCHOR_KEY.to_owned()
    } else {
        unit.key.clone()
    };
    let window = required(spec.window.as_ref(), "/window")?;
    let offset = window
        .offset
        .map_or(0, wrapt_analytics_api::SpecDuration::as_minutes);
    let length = window.length.as_minutes();
    let window_minutes = offset + length;
    let window_ms = i64::try_from(window_minutes).unwrap_or(0) * 60_000;
    let outcome_upper =
        jiff::Timestamp::from_millisecond(millis(input.to).saturating_add(window_ms))
            .map(Timestamp::from)
            .map_err(|_| fail("/range", "invalid_range", "the range is too far out"))?;

    let anchor_names = event_names(&anchor.event);
    let outcome_names = outcome.map(|o| event_names(&o.event)).unwrap_or_default();
    let mut anchor_filters = filters_at(&spec.filters, "/filters");
    anchor_filters.extend(filters_at(input.filters, "/request/filters"));
    let mut outcome_filters = anchor_filters.clone();
    anchor_filters.extend(filters_at(&anchor.filters, "/population/anchor/filters"));
    if let Some(outcome) = outcome {
        outcome_filters.extend(filters_at(&outcome.filters, "/outcome/filters"));
    }
    let extra: Vec<String> = unit.valid.iter().cloned().collect();

    let anchors = scan_sql(
        b,
        scope,
        &Scan {
            select: vec![
                ("u".to_owned(), key.clone()),
                ("ts".to_owned(), "timestamp".to_owned()),
                ("id".to_owned(), "uuid".to_owned()),
                ("sa".to_owned(), segs.exprs[0].clone()),
                ("sb".to_owned(), segs.exprs[1].clone()),
            ],
            events: &anchor_names,
            events_pointer: "/population/anchor/event".to_owned(),
            filters: anchor_filters,
            from: None,
            to: input.to,
            extra: extra.clone(),
            joins: segs.joins.clone(),
        },
    )?;
    let outcomes = if revenue {
        super::revenue::conversion_outcomes(
            b,
            &scope.dbs,
            spec,
            millis(input.from),
            millis(outcome_upper),
        )?
    } else {
        scan_sql(
            b,
            scope,
            &Scan {
                select: vec![
                    ("u".to_owned(), key.clone()),
                    ("ts".to_owned(), "timestamp".to_owned()),
                ],
                events: &outcome_names,
                events_pointer: "/outcome/event".to_owned(),
                filters: outcome_filters,
                from: Some(input.from),
                to: outcome_upper,
                extra,
                joins: Vec::new(),
            },
        )?
    };
    let from = b.param(SqlValue::DateTime64(millis(input.from)));
    let to = b.param(SqlValue::DateTime64(millis(input.to)));
    let offset_p = b.param(SqlValue::UInt64(offset));
    let end_p = b.param(SqlValue::UInt64(window_minutes));
    let resolved = if unit.needs_resolution {
        resolved_person(&scope.dbs, "u")
    } else {
        "u".to_owned()
    };
    let mut ctes = vec![
        format!("anchors AS ({anchors})"),
        format!("outcomes AS ({outcomes})"),
        format!(
            "raw AS (SELECT u, minIf(ts, k = 0) AS a_ts, countIf(k = 0) AS n_a, \
             argMinIf((sa, sb), (ts, id), k = 0) AS seg, groupArrayIf(ts, k = 1) AS outs \
             FROM (SELECT toUInt8(0) AS k, u, ts, id, sa, sb FROM anchors \
             UNION ALL SELECT toUInt8(1) AS k, u, ts, {ZERO_UUID} AS id, '' AS sa, '' AS sb FROM outcomes) \
             GROUP BY u)"
        ),
        format!(
            "merged AS (SELECT {resolved} AS ru, minIf(a_ts, n_a > 0) AS a2, sum(n_a) AS n2, \
             argMinIf(seg, (a_ts, u), n_a > 0) AS seg2, arrayFlatten(groupArray(outs)) AS outs2 \
             FROM raw GROUP BY ru)"
        ),
        format!(
            "cohort AS (SELECT ru, a2 AS a_ts, seg2 AS seg, outs2 AS outs FROM merged \
             WHERE n2 > 0 AND a2 >= {from} AND a2 < {to})"
        ),
    ];
    if segs.count > 0 {
        ctes.push(format!(
            "top AS (SELECT seg FROM cohort GROUP BY seg ORDER BY count() DESC, seg ASC \
                 LIMIT {top})"
        ));
    }
    let (sa_o, sb_o) = fold_exprs(segs.count, "seg", "seg.1", "seg.2", "top");
    let cookieless = if unit.visitor {
        "toUInt64(countIf(startsWith(ru, 'h:')))"
    } else {
        "toUInt64(0)"
    };
    let bucket = bucket_sql("a_ts", input.grain, tz);
    Ok((
        format!(
            "WITH {} SELECT {bucket} AS bucket, {sa_o} AS sa, {sb_o} AS sb, \
             toFloat64(countIf(arrayExists(t -> t >= a_ts + toIntervalMinute({offset_p}) \
             AND t < a_ts + toIntervalMinute({end_p}), outs))) AS numerator, \
             toFloat64(count()) AS denominator, toUInt64(count()) AS units, {cookieless} AS cookieless_units \
             FROM cohort GROUP BY bucket, sa, sb ORDER BY bucket, sa, sb",
            ctes.join(", ")
        ),
        window_minutes,
    ))
}

// ---------------------------------------------------------------------------------------------
// Shaping.

/// Series and what they say about themselves.
#[derive(Debug, Clone, PartialEq)]
pub struct Shaped {
    /// One series per segment combination (one without segments).
    pub series: Vec<Series>,
    /// A multi-day visitor bucket counted cookie-less keys (plan D8).
    pub estimate: bool,
    /// The cookie-less share behind the estimate.
    pub cookieless_share: Option<f64>,
}

fn ratio(numerator: f64, denominator: f64) -> Option<f64> {
    (denominator > 0.0).then(|| numerator / denominator)
}

fn point(shape: &SeriesShape, t: Timestamp, row: Option<&MetricRow>, complete: bool) -> Point {
    let (num, den, units) = row.map_or((0.0, 0.0, 0), |r| (r.numerator, r.denominator, r.units));
    let (value, numerator, denominator) = match shape.metric_type {
        MetricType::Count | MetricType::Sum => (Some(num), Some(num), None),
        MetricType::Unique => (Some(num), None, None),
        _ => (ratio(num, den), Some(num), Some(den)),
    };
    Point {
        t,
        value,
        numerator,
        denominator,
        units: Some(units),
        complete,
    }
}

/// Shapes rows into series: every bucket of the range has a point (counts read zero where
/// nothing happened, ratios read null), segment combinations are ordered with `other` last, and
/// cohort points are `complete` once every unit's window has ended by `data_through`.
#[must_use]
pub fn shape_series(shape: &SeriesShape, rows: &[MetricRow], data_through: Timestamp) -> Shaped {
    let starts =
        bucket_starts(shape.from, shape.to, shape.grain, &shape.timezone).unwrap_or_default();
    let cohort = matches!(
        shape.metric_type,
        MetricType::Conversion | MetricType::Retention
    );
    let window_ms = i64::try_from(shape.window_minutes).unwrap_or(0) * 60_000;
    let complete_at = |start: Timestamp| -> bool {
        let end = bucket_end(start, shape.grain, &shape.timezone).unwrap_or(shape.to);
        if !cohort {
            // The bucket in progress is not complete: it ends after `data_through`.
            return millis(end) <= millis(data_through);
        }
        let last_anchor = end.min(shape.to);
        millis(last_anchor).saturating_add(window_ms) <= millis(data_through)
    };

    let mut by_segment: BTreeMap<(bool, String, String), BTreeMap<u32, &MetricRow>> =
        BTreeMap::new();
    for row in rows {
        let other = row.sa == "other";
        by_segment
            .entry((other, row.sa.clone(), row.sb.clone()))
            .or_default()
            .insert(row.bucket, row);
    }
    if by_segment.is_empty() && shape.segments.is_empty() {
        by_segment.insert((false, String::new(), String::new()), BTreeMap::new());
    }
    let series = by_segment
        .into_iter()
        .map(|((_, sa, sb), by_bucket)| {
            let mut segment = BTreeMap::new();
            if let Some(field) = shape.segments.first() {
                segment.insert(field.clone(), sa);
            }
            if let Some(field) = shape.segments.get(1) {
                segment.insert(field.clone(), sb);
            }
            let points = starts
                .iter()
                .map(|start| {
                    let secs = u32::try_from(start.as_jiff().as_second()).unwrap_or(0);
                    point(
                        shape,
                        *start,
                        by_bucket.get(&secs).copied(),
                        complete_at(*start),
                    )
                })
                .collect();
            Series {
                id: None,
                segment,
                points,
            }
        })
        .collect();

    let multi_day = shape.grain != Grain::Day;
    let (cookieless, units) = rows.iter().fold((0_u64, 0_u64), |(c, u), r| {
        (c + r.cookieless_units, u + r.units)
    });
    let estimate = shape.unit == MetricUnit::Visitor && multi_day && cookieless > 0;
    #[allow(clippy::cast_precision_loss)]
    let share = (estimate && units > 0).then(|| cookieless as f64 / units as f64);
    Shaped {
        series,
        estimate,
        cookieless_share: share,
    }
}

/// The versions created inside `[from, to)`, version 1 excluded: creating a metric is not a
/// change of its definition.
#[must_use]
pub fn definition_changes(
    versions: &[(u32, Timestamp)],
    from: Timestamp,
    to: Timestamp,
) -> Vec<DefinitionChange> {
    versions
        .iter()
        .filter(|(version, at)| *version >= 2 && *at >= from && *at < to)
        .map(|(version, at)| DefinitionChange {
            version: *version,
            at: *at,
        })
        .collect()
}
