//! The explorer's trend and breakdown (plan DT4 D10 to D12): up to six series with their own
//! measure, an optional formula evaluated in Rust, up to two breakdown fields with the top 20
//! combinations kept and the rest folded into `other` before aggregation.
//!
//! The explorer does not dedupe (`Scope::dedupe = false`, D11) and applies the aggregate consent
//! rule: `denied` rows are out, `exempt` rows only for a person-level unit. Its opt-outs
//! `include_internal` and `environment` apply here and nowhere else.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Span;
use wrapt_analytics_api::{
    BreakdownQuery, BreakdownRow, Compare, Filter, Grain, MeasureKind, MetricUnit, Point, Series,
    SeriesDef, SqlValue, TrendGrain, TrendQuery,
};
use wrapt_core::{FieldError, Timestamp};

use super::filters::{Segment, segment};
use super::formula::Formula;
use super::metric::{
    amount_expr, bucket_end, bucket_sql, bucket_starts, event_names, filters_at, fold_exprs,
    millis, zone,
};
use super::sql::{Compiled, Dbs, SqlBuilder};
use super::units::{UnitExpr, resolved_person, unit_expr};
use super::{CompileResult, Scan, Scope, scan_sql};

/// The most buckets a trend may return.
pub const MAX_BUCKETS: i64 = 10_000;

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

// ---------------------------------------------------------------------------------------------
// Buckets.

fn calendar_grain(grain: TrendGrain) -> Option<Grain> {
    match grain {
        TrendGrain::Hour => None,
        TrendGrain::Day => Some(Grain::Day),
        TrendGrain::Week => Some(Grain::Week),
        TrendGrain::Month => Some(Grain::Month),
    }
}

const HOUR_MS: i64 = 3_600_000;

/// The bucket starts of `[from, to)`, the first one at or before `from`: hours of the local
/// clock, days, Monday weeks and months in `timezone`.
///
/// # Errors
/// `/timezone` for a zone that is not an IANA name.
pub fn trend_bucket_starts(
    from: Timestamp,
    to: Timestamp,
    grain: TrendGrain,
    timezone: &str,
) -> CompileResult<Vec<Timestamp>> {
    if let Some(calendar) = calendar_grain(grain) {
        return bucket_starts(from, to, calendar, timezone);
    }
    let tz = zone(timezone)?;
    let zoned = from.as_jiff().to_zoned(tz);
    let into = i64::from(zoned.minute()) * 60 + i64::from(zoned.second());
    let mut at = from.as_jiff().as_second() - into;
    let mut out = Vec::new();
    while at * 1000 < millis(to) {
        let ts = jiff::Timestamp::from_second(at)
            .map_err(|_| fail("/range", "invalid_range", "the range is out of bounds"))?;
        out.push(Timestamp::from(ts));
        at += 3600;
    }
    Ok(out)
}

fn trend_bucket_end(start: Timestamp, grain: TrendGrain, timezone: &str) -> Option<Timestamp> {
    match calendar_grain(grain) {
        Some(calendar) => bucket_end(start, calendar, timezone),
        None => jiff::Timestamp::from_millisecond(millis(start) + HOUR_MS)
            .ok()
            .map(Timestamp::from),
    }
}

pub(crate) fn trend_bucket_sql(column: &str, grain: TrendGrain, tz: &str) -> String {
    match calendar_grain(grain) {
        Some(calendar) => bucket_sql(column, calendar, tz),
        None => format!("toUInt32(toUnixTimestamp(toStartOfHour({column}, {tz})))"),
    }
}

pub(crate) fn min_bucket_ms(grain: TrendGrain) -> i64 {
    match grain {
        TrendGrain::Hour => HOUR_MS,
        TrendGrain::Day => 24 * HOUR_MS,
        TrendGrain::Week => 7 * 24 * HOUR_MS,
        TrendGrain::Month => 28 * 24 * HOUR_MS,
    }
}

/// The range a comparison reads: the same length just before, or a year earlier.
///
/// # Errors
/// `/range` when the shifted range is out of bounds.
pub fn compare_range(
    from: Timestamp,
    to: Timestamp,
    compare: Compare,
) -> CompileResult<(Timestamp, Timestamp)> {
    let out_of_range = || {
        fail(
            "/compare",
            "invalid_range",
            "the comparison range is out of bounds",
        )
    };
    match compare {
        Compare::PreviousPeriod => {
            let length = millis(to) - millis(from);
            let start = jiff::Timestamp::from_millisecond(millis(from) - length)
                .map_err(|_| out_of_range())?;
            Ok((Timestamp::from(start), from))
        }
        Compare::PreviousYear => {
            let shift = |ts: Timestamp| -> CompileResult<Timestamp> {
                ts.as_jiff()
                    .to_zoned(jiff::tz::TimeZone::UTC)
                    .checked_sub(Span::new().years(1))
                    .map(|z| Timestamp::from(z.timestamp()))
                    .map_err(|_| out_of_range())
            };
            Ok((shift(from)?, shift(to)?))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Measures and scopes shared with the breakdown.

/// A series' measure after validation.
struct Measure {
    kind: MeasureKind,
    unit: Option<(MetricUnit, UnitExpr)>,
    /// The numeric property expression, for `sum` and `mean`.
    amount: Option<String>,
}

fn analyse(def: &SeriesDef, pointer: &str, dbs: &Dbs) -> CompileResult<Measure> {
    let m = &def.measure;
    let unit_pointer = format!("{pointer}/measure/unit");
    let property_pointer = format!("{pointer}/measure/property");
    let amount = match m.kind {
        MeasureKind::Sum | MeasureKind::Mean => {
            Some(amount_expr(m.property.as_ref(), &property_pointer)?)
        }
        MeasureKind::Count | MeasureKind::Unique => {
            if m.property.is_some() {
                return Err(fail(
                    &property_pointer,
                    "unexpected_field",
                    "only `sum` and `mean` take a property",
                ));
            }
            None
        }
    };
    let unit = match (m.kind, m.unit) {
        (MeasureKind::Unique, None) => {
            return Err(fail(&unit_pointer, "required", "`unique` needs a unit"));
        }
        (MeasureKind::Count | MeasureKind::Sum, Some(_)) => {
            return Err(fail(
                &unit_pointer,
                "unexpected_field",
                "only `unique` and `mean` take a unit",
            ));
        }
        (_, Some(unit)) => Some((unit, unit_expr(unit, dbs))),
        (_, None) => None,
    };
    Ok(Measure {
        kind: m.kind,
        unit,
        amount,
    })
}

/// The explorer's scope: no dedupe, the opt-outs of the query, person-level only for a `user`
/// unit.
fn explorer_scope(
    dbs: &Dbs,
    namespace: &str,
    property_ids: &[u16],
    property_slugs: &BTreeMap<String, u16>,
    include_internal: bool,
    environment: Option<&str>,
) -> CompileResult<Scope> {
    if let Some(env) = environment {
        let valid = !env.is_empty()
            && env.len() <= 64
            && env
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !valid {
            return Err(fail(
                "/environment",
                "invalid_environment",
                "an environment is letters, digits, `_`, `-` or `.`",
            ));
        }
    }
    let mut scope = Scope::series(
        dbs.clone(),
        namespace,
        property_ids.to_vec(),
        property_slugs.clone(),
        false,
    );
    scope.dedupe = false;
    scope.include_internal = include_internal;
    scope.environment = environment.map(str::to_owned);
    Ok(scope)
}

struct Segs {
    exprs: [String; 2],
    joins: Vec<String>,
    count: usize,
}

fn breakdown_segs(scope: &Scope, fields: &[String], pointer: &str) -> CompileResult<Segs> {
    let mut exprs = ["''".to_owned(), "''".to_owned()];
    let mut joins = Vec::new();
    for (i, field) in fields.iter().enumerate() {
        let Segment { expr, join } = segment(scope, field, i + 1, &format!("{pointer}/{i}"))?;
        exprs[i] = expr;
        joins.extend(join);
    }
    Ok(Segs {
        exprs,
        joins,
        count: fields.len(),
    })
}

/// The scan of one series: `(k, b, sa, sb, u, v)` rows.
#[allow(clippy::too_many_arguments)]
fn series_scan(
    b: &mut SqlBuilder,
    base: &Scope,
    def: &SeriesDef,
    m: &Measure,
    k: usize,
    pointer: &str,
    request_filters: &[Filter],
    segs: &Segs,
    bucket: &str,
    from: Timestamp,
    to: Timestamp,
) -> CompileResult<String> {
    let mut scope = base.clone();
    scope.person_level = m.unit.as_ref().is_some_and(|(_, u)| u.person_level);
    let names = event_names(&def.event);
    let mut filters = filters_at(request_filters, "/filters");
    filters.extend(filters_at(&def.filters, &format!("{pointer}/filters")));
    let mut extra: Vec<String> = m.unit.iter().filter_map(|(_, u)| u.valid.clone()).collect();
    let value = match &m.amount {
        Some(expr) => {
            extra.push(format!("{expr} IS NOT NULL"));
            format!("ifNull({expr}, 0)")
        }
        None => "toFloat64(0)".to_owned(),
    };
    let u = m
        .unit
        .as_ref()
        .map_or_else(|| "''".to_owned(), |(_, u)| format!("toString({})", u.key));
    scan_sql(
        b,
        &scope,
        &Scan {
            select: vec![
                ("k".to_owned(), format!("toUInt8({k})")),
                ("b".to_owned(), bucket.to_owned()),
                ("sa".to_owned(), segs.exprs[0].clone()),
                ("sb".to_owned(), segs.exprs[1].clone()),
                ("u".to_owned(), u),
                ("v".to_owned(), value),
            ],
            events: &names,
            events_pointer: format!("{pointer}/event"),
            filters,
            from: Some(from),
            to,
            extra,
            joins: segs.joins.clone(),
        },
    )
}

/// The CTE that resolves merged persons once per distinct person for the series whose unit is
/// `user` (`ks`), after pre-aggregation. `keys` are the group columns before `u`.
fn resolve_cte(dbs: &Dbs, keys: &str, ks: &[usize]) -> String {
    let resolved = resolved_person(dbs, "toUUIDOrZero(u)");
    let is_user = if keys.contains("k,") {
        let list = ks
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!("k IN ({list})")
    } else {
        "true".to_owned()
    };
    format!(
        "resolved AS (SELECT {keys}, if({is_user}, toString({resolved}), u) AS u2, sum(c) AS c2, \
         sum(sv) AS sv2 FROM per_unit GROUP BY {keys}, u2)"
    )
}

// ---------------------------------------------------------------------------------------------
// Trend.

/// What compiling a trend needs.
#[derive(Debug, Clone)]
pub struct TrendInput<'a> {
    /// The query.
    pub query: &'a TrendQuery,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The identity namespace.
    pub namespace: &'a str,
    /// The properties of the namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// IANA zone of the buckets.
    pub timezone: &'a str,
    /// Inclusive start.
    pub from: Timestamp,
    /// Exclusive end.
    pub to: Timestamp,
}

/// What shaping needs to know about a series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesInfo {
    /// `A` to `F`.
    pub id: String,
    /// The aggregate.
    pub kind: MeasureKind,
    /// The measure counts a unit (`unique`, or `mean` per unit).
    pub has_unit: bool,
}

/// What shaping needs to know about the query.
#[derive(Debug, Clone)]
pub struct TrendShape {
    /// The series, in query order.
    pub series: Vec<SeriesInfo>,
    /// The parsed formula.
    pub formula: Option<Formula>,
    /// The bucket.
    pub grain: TrendGrain,
    /// IANA zone.
    pub timezone: String,
    /// The breakdown fields, in order.
    pub breakdown: Vec<String>,
    /// Inclusive start.
    pub from: Timestamp,
    /// Exclusive end.
    pub to: Timestamp,
}

/// A compiled trend.
#[derive(Debug, Clone)]
pub struct CompiledTrend {
    /// The SQL and its parameters.
    pub compiled: Compiled,
    /// What to shape the rows with.
    pub shape: TrendShape,
}

/// One result row.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
pub struct TrendRow {
    /// The series index in the query.
    pub k: u8,
    /// Bucket start, unix seconds.
    pub bucket: u32,
    /// First breakdown value (empty without a breakdown).
    pub sa: String,
    /// Second breakdown value.
    pub sb: String,
    /// The value, or the numerator of a mean.
    pub numerator: f64,
    /// The denominator of a mean (0 for the other measures).
    pub denominator: f64,
    /// Distinct units (a single empty key for a measure without a unit).
    pub units: u64,
}

fn validate_series(query: &TrendQuery) -> CompileResult<Vec<String>> {
    if query.series.is_empty() || query.series.len() > 6 {
        return Err(fail(
            "/series",
            "invalid_series_count",
            "a trend has one to six series",
        ));
    }
    let mut ids = Vec::new();
    for (i, def) in query.series.iter().enumerate() {
        let valid = def.id.len() == 1 && matches!(def.id.as_bytes()[0], b'A'..=b'F');
        if !valid {
            return Err(fail(
                &format!("/series/{i}/id"),
                "invalid_series_id",
                "a series id is one of A to F",
            ));
        }
        if ids.contains(&def.id) {
            return Err(fail(
                &format!("/series/{i}/id"),
                "duplicate_series_id",
                "a series id is used once",
            ));
        }
        ids.push(def.id.clone());
    }
    Ok(ids)
}

/// Compiles a trend.
///
/// # Errors
/// A query that does not validate: series, measures, formula, breakdown fields, filters, event
/// names, timezone or range.
pub fn compile_trend(input: &TrendInput<'_>) -> CompileResult<CompiledTrend> {
    let query = input.query;
    zone(input.timezone)?;
    if input.from >= input.to {
        return Err(fail(
            "/range",
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    if (millis(input.to) - millis(input.from)) / min_bucket_ms(query.grain) > MAX_BUCKETS {
        return Err(fail(
            "/range",
            "too_many_buckets",
            "the range holds too many buckets; use a coarser grain or a shorter range",
        ));
    }
    let ids = validate_series(query)?;
    if query.breakdown.len() > 2 {
        return Err(fail(
            "/breakdown",
            "too_many",
            "at most two breakdown fields",
        ));
    }
    let formula = match &query.formula {
        Some(text) => {
            let known: Vec<&str> = ids.iter().map(String::as_str).collect();
            Some(Formula::parse(text, &known)?)
        }
        None => None,
    };
    let scope = explorer_scope(
        input.dbs,
        input.namespace,
        &input.property_ids,
        &input.property_slugs,
        query.include_internal,
        query.environment.as_deref(),
    )?;
    let segs = breakdown_segs(&scope, &query.breakdown, "/breakdown")?;
    let measures = query
        .series
        .iter()
        .enumerate()
        .map(|(i, def)| analyse(def, &format!("/series/{i}"), input.dbs))
        .collect::<CompileResult<Vec<_>>>()?;

    let mut b = SqlBuilder::new();
    let tz = b.param(SqlValue::String(input.timezone.to_owned()));
    let bucket = trend_bucket_sql("timestamp", query.grain, &tz);
    let mut scans = Vec::new();
    for (k, (def, m)) in query.series.iter().zip(&measures).enumerate() {
        scans.push(series_scan(
            &mut b,
            &scope,
            def,
            m,
            k,
            &format!("/series/{k}"),
            &query.filters,
            &segs,
            &bucket,
            input.from,
            input.to,
        )?);
    }
    let mut ctes = vec![format!("scan AS ({})", scans.join(" UNION ALL "))];
    if segs.count > 0 {
        ctes.push(
            "top AS (SELECT sa, sb FROM scan GROUP BY sa, sb ORDER BY count() DESC, sa ASC, sb ASC \
             LIMIT 20)"
                .to_owned(),
        );
    }
    let (sa_o, sb_o) = fold_exprs(segs.count, "(sa, sb)", "sa", "sb", "top");
    ctes.push(format!(
        "per_unit AS (SELECT k, b, {sa_o} AS sa_o, {sb_o} AS sb_o, u, count() AS c, sum(v) AS sv \
         FROM scan GROUP BY k, b, sa_o, sb_o, u)"
    ));
    let user_ks: Vec<usize> = measures
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.unit
                .as_ref()
                .is_some_and(|(unit, _)| *unit == MetricUnit::User)
        })
        .map(|(k, _)| k)
        .collect();
    let (last, u, c, sv) = if user_ks.is_empty() {
        ("per_unit", "u", "c", "sv")
    } else {
        ctes.push(resolve_cte(input.dbs, "k, b, sa_o, sb_o", &user_ks));
        ("resolved", "u2", "c2", "sv2")
    };
    let mut numerator = Vec::new();
    let mut denominator = Vec::new();
    for (k, m) in measures.iter().enumerate() {
        numerator.push(match m.kind {
            MeasureKind::Count => format!("k = {k}, toFloat64(sum({c}))"),
            MeasureKind::Unique => format!("k = {k}, toFloat64(uniqExact({u}))"),
            MeasureKind::Sum | MeasureKind::Mean => format!("k = {k}, toFloat64(sum({sv}))"),
        });
        if m.kind == MeasureKind::Mean {
            denominator.push(if m.unit.is_some() {
                format!("k = {k}, toFloat64(uniqExact({u}))")
            } else {
                format!("k = {k}, toFloat64(sum({c}))")
            });
        }
    }
    let sql = format!(
        "WITH {} SELECT k, b AS bucket, sa_o AS sa, sb_o AS sb, \
         multiIf({}, toFloat64(0)) AS numerator, {} AS denominator, \
         toUInt64(uniqExact({u})) AS units FROM {last} GROUP BY k, b, sa_o, sb_o \
         ORDER BY k, bucket, sa, sb",
        ctes.join(", "),
        numerator.join(", "),
        if denominator.is_empty() {
            "toFloat64(0)".to_owned()
        } else {
            format!("multiIf({}, toFloat64(0))", denominator.join(", "))
        },
    );
    Ok(CompiledTrend {
        compiled: b.finish_with(sql),
        shape: TrendShape {
            series: query
                .series
                .iter()
                .zip(&measures)
                .map(|(def, m)| SeriesInfo {
                    id: def.id.clone(),
                    kind: m.kind,
                    has_unit: m.unit.is_some(),
                })
                .collect(),
            formula,
            grain: query.grain,
            timezone: input.timezone.to_owned(),
            breakdown: query.breakdown.clone(),
            from: input.from,
            to: input.to,
        },
    })
}

fn ratio(numerator: f64, denominator: f64) -> Option<f64> {
    (denominator > 0.0).then(|| numerator / denominator)
}

fn point(info: &SeriesInfo, t: Timestamp, row: Option<&TrendRow>, complete: bool) -> Point {
    let (num, den, units) = row.map_or((0.0, 0.0, 0), |r| (r.numerator, r.denominator, r.units));
    let units = info.has_unit.then_some(units);
    match info.kind {
        MeasureKind::Count | MeasureKind::Sum => Point {
            t,
            value: Some(num),
            numerator: Some(num),
            denominator: None,
            units,
            complete,
        },
        MeasureKind::Unique => Point {
            t,
            value: Some(num),
            numerator: None,
            denominator: None,
            units,
            complete,
        },
        MeasureKind::Mean => Point {
            t,
            value: ratio(num, den),
            numerator: Some(num),
            denominator: Some(den),
            units,
            complete,
        },
    }
}

/// Shapes rows into series: one per query series (in query order) and breakdown combination
/// (`other` last), every bucket of the range present, then the formula's series. A point is
/// `complete` once its bucket has ended by `data_through`.
#[must_use]
pub fn shape_trend(shape: &TrendShape, rows: &[TrendRow], data_through: Timestamp) -> Vec<Series> {
    let starts =
        trend_bucket_starts(shape.from, shape.to, shape.grain, &shape.timezone).unwrap_or_default();
    let complete: Vec<bool> = starts
        .iter()
        .map(|start| {
            let end = trend_bucket_end(*start, shape.grain, &shape.timezone).unwrap_or(shape.to);
            millis(end) <= millis(data_through)
        })
        .collect();
    let mut segments: BTreeSet<(bool, String, String)> = rows
        .iter()
        .map(|r| (r.sa == "other", r.sa.clone(), r.sb.clone()))
        .collect();
    if segments.is_empty() && shape.breakdown.is_empty() {
        segments.insert((false, String::new(), String::new()));
    }
    let mut by_key: BTreeMap<(usize, &str, &str, u32), &TrendRow> = BTreeMap::new();
    for row in rows {
        by_key.insert(
            (
                usize::from(row.k),
                row.sa.as_str(),
                row.sb.as_str(),
                row.bucket,
            ),
            row,
        );
    }
    let segment_map = |sa: &str, sb: &str| -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        if let Some(field) = shape.breakdown.first() {
            map.insert(field.clone(), sa.to_owned());
        }
        if let Some(field) = shape.breakdown.get(1) {
            map.insert(field.clone(), sb.to_owned());
        }
        map
    };
    let mut out = Vec::new();
    for (k, info) in shape.series.iter().enumerate() {
        for (_, sa, sb) in &segments {
            let points = starts
                .iter()
                .zip(&complete)
                .map(|(start, done)| {
                    let secs = u32::try_from(start.as_jiff().as_second()).unwrap_or(0);
                    point(
                        info,
                        *start,
                        by_key.get(&(k, sa.as_str(), sb.as_str(), secs)).copied(),
                        *done,
                    )
                })
                .collect();
            out.push(Series {
                id: Some(info.id.clone()),
                segment: segment_map(sa, sb),
                points,
            });
        }
    }
    if let Some(formula) = &shape.formula {
        for (_, sa, sb) in &segments {
            let segment = segment_map(sa, sb);
            let sources: BTreeMap<&str, &Series> = out
                .iter()
                .filter(|s| s.segment == segment)
                .filter_map(|s| s.id.as_deref().map(|id| (id, s)))
                .collect();
            let points = (0..starts.len())
                .map(|i| {
                    let value = formula.eval(|id| sources.get(id).and_then(|s| s.points[i].value));
                    let done = formula.ids().iter().all(|id| {
                        sources
                            .get(id.as_str())
                            .is_none_or(|s| s.points[i].complete)
                    });
                    Point {
                        t: starts[i],
                        value,
                        numerator: None,
                        denominator: None,
                        units: None,
                        complete: done,
                    }
                })
                .collect();
            out.push(Series {
                id: Some("formula".to_owned()),
                segment,
                points,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Breakdown.

/// What compiling a breakdown needs.
#[derive(Debug, Clone)]
pub struct BreakdownInput<'a> {
    /// The query.
    pub query: &'a BreakdownQuery,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The identity namespace.
    pub namespace: &'a str,
    /// The properties of the namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// Inclusive start.
    pub from: Timestamp,
    /// Exclusive end.
    pub to: Timestamp,
}

/// What shaping needs to know about a breakdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakdownShape {
    /// The fields, in order.
    pub fields: Vec<String>,
    /// The measure counts a unit.
    pub has_unit: bool,
    /// The row limit applied.
    pub limit: u32,
}

/// A compiled breakdown.
#[derive(Debug, Clone)]
pub struct CompiledBreakdown {
    /// The SQL and its parameters.
    pub compiled: Compiled,
    /// What to shape the rows with.
    pub shape: BreakdownShape,
}

/// One result row.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
pub struct BreakdownSqlRow {
    /// First field's value.
    pub sa: String,
    /// Second field's value (empty with one field).
    pub sb: String,
    /// The measure.
    pub value: f64,
    /// Distinct units.
    pub units: u64,
}

/// The default and the largest row limit.
pub const DEFAULT_LIMIT: u32 = 100;
/// The largest `limit`.
pub const MAX_LIMIT: u32 = 1000;

/// Compiles a breakdown: one measure over the whole range, split by one or two fields, sorted by
/// value descending (then by the values) and cut at `limit`.
///
/// # Errors
/// A query that does not validate.
pub fn compile_breakdown(input: &BreakdownInput<'_>) -> CompileResult<CompiledBreakdown> {
    let query = input.query;
    if input.from >= input.to {
        return Err(fail(
            "/range",
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    if query.fields.is_empty() || query.fields.len() > 2 {
        return Err(fail(
            "/fields",
            "invalid_fields",
            "a breakdown has one or two fields",
        ));
    }
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if limit == 0 || limit > MAX_LIMIT {
        return Err(fail("/limit", "invalid_limit", "the limit is 1 to 1000"));
    }
    let scope = explorer_scope(
        input.dbs,
        input.namespace,
        &input.property_ids,
        &input.property_slugs,
        query.include_internal,
        query.environment.as_deref(),
    )?;
    let segs = breakdown_segs(&scope, &query.fields, "/fields")?;
    let m = analyse(&query.measure, "/measure", input.dbs)?;
    let mut b = SqlBuilder::new();
    let scan = series_scan(
        &mut b,
        &scope,
        &query.measure,
        &m,
        0,
        "/measure",
        &query.filters,
        &segs,
        "toUInt32(0)",
        input.from,
        input.to,
    )?;
    let mut ctes = vec![
        format!("scan AS ({scan})"),
        "per_unit AS (SELECT sa, sb, u, count() AS c, sum(v) AS sv FROM scan GROUP BY sa, sb, u)"
            .to_owned(),
    ];
    let user = m
        .unit
        .as_ref()
        .is_some_and(|(unit, _)| *unit == MetricUnit::User);
    let (last, u, c, sv) = if user {
        ctes.push(resolve_cte(input.dbs, "sa, sb", &[]));
        ("resolved", "u2", "c2", "sv2")
    } else {
        ("per_unit", "u", "c", "sv")
    };
    let value = match m.kind {
        MeasureKind::Count => format!("toFloat64(sum({c}))"),
        MeasureKind::Unique => format!("toFloat64(uniqExact({u}))"),
        MeasureKind::Sum => format!("toFloat64(sum({sv}))"),
        MeasureKind::Mean if m.unit.is_some() => {
            format!("toFloat64(sum({sv})) / toFloat64(uniqExact({u}))")
        }
        MeasureKind::Mean => format!("toFloat64(sum({sv})) / toFloat64(sum({c}))"),
    };
    let sql = format!(
        "WITH {} SELECT sa, sb, {value} AS value, toUInt64(uniqExact({u})) AS units FROM {last} \
         GROUP BY sa, sb ORDER BY value DESC, sa ASC, sb ASC LIMIT {limit}",
        ctes.join(", ")
    );
    Ok(CompiledBreakdown {
        compiled: b.finish_with(sql),
        shape: BreakdownShape {
            fields: query.fields.clone(),
            has_unit: m.unit.is_some(),
            limit,
        },
    })
}

/// Shapes rows into [`BreakdownRow`]s, in the order the SQL returned them.
#[must_use]
pub fn shape_breakdown(shape: &BreakdownShape, rows: &[BreakdownSqlRow]) -> Vec<BreakdownRow> {
    rows.iter()
        .map(|row| {
            let mut values = BTreeMap::new();
            if let Some(field) = shape.fields.first() {
                values.insert(field.clone(), row.sa.clone());
            }
            if let Some(field) = shape.fields.get(1) {
                values.insert(field.clone(), row.sb.clone());
            }
            BreakdownRow {
                values,
                value: Some(row.value),
                units: shape.has_unit.then_some(row.units),
            }
        })
        .collect()
}
