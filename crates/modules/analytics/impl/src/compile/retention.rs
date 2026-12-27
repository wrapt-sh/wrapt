//! Retention (plan DT4 D8, D10 to D12): a cohort of units by the period of their FIRST cohort
//! event, and how many of them return in the periods after.
//!
//! - The cohort event is the unit's first one (no lower bound), and the unit is a member when
//!   that event falls in `[from, to)`. Its cohort period is the calendar period (day, Monday
//!   week, month in the request timezone) of that event.
//! - A return is a return event at or after the cohort event. Its offset is the number of
//!   calendar periods between the cohort period and its own period. The cohort event counts as
//!   a return when it matches the return selector (offset 0).
//! - `bounded` counts a unit at offset k when it returns in period k; `unbounded` when it
//!   returns in period k or in a later column of the table: returns beyond offset `periods` are
//!   not read.
//! - Offsets whose period ends after `data_through` are omitted: a cohort row's `returned` and
//!   `share` stop at the last complete period.
//! - The unit is a resolved person (`user`) or an account; retention is person-level, so
//!   `exempt` consent is out, and it reads the deduplicated event set.

use std::collections::BTreeMap;

use wrapt_analytics_api::{
    CohortRow, EventSelector, Filter, Grain, MetricSpec, MetricType, RetentionMode,
    RetentionPeriod, RetentionQuery, RetentionUnit, ReturnEvent, SqlValue,
};
use wrapt_core::{FieldError, Timestamp};

use super::filters::{Segment, segment};
use super::metric::{
    bucket_date, bucket_sql, date_start, event_names, filters_at, millis, next_date, zone,
};
use super::sql::{Compiled, Dbs, SqlBuilder};
use super::units::{resolved_person, unit_expr};
use super::{CompileResult, Scan, Scope, scan_sql, scan_sql_all_events};

const MAX_PERIODS: u8 = 24;

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// A return event once the service has resolved it: a metric reference is already an event
/// selector with filters.
#[derive(Debug, Clone, PartialEq)]
pub enum ReturnSelector {
    /// Any event of the unit.
    Any {
        /// Filters on the events.
        filters: Vec<Filter>,
    },
    /// These events.
    Events {
        /// The events.
        event: EventSelector,
        /// Filters on them.
        filters: Vec<Filter>,
    },
}

impl ReturnSelector {
    /// The selector of a request's return event, or `None` for `{metric: MET-n}`, which the
    /// service resolves with [`return_from_metric`].
    ///
    /// # Errors
    /// `/return/any_event` when `any_event` is false.
    pub fn of_event(ret: &ReturnEvent) -> CompileResult<Option<Self>> {
        Ok(match ret {
            ReturnEvent::Metric { .. } => None,
            ReturnEvent::Event { event, filters } => Some(Self::Events {
                event: event.clone(),
                filters: filters.clone(),
            }),
            ReturnEvent::Any { any_event, filters } => {
                if !*any_event {
                    return Err(fail(
                        "/return/any_event",
                        "invalid_return",
                        "`any_event` must be true; name the events otherwise",
                    ));
                }
                Some(Self::Any {
                    filters: filters.clone(),
                })
            }
        })
    }
}

/// The return selector of a metric: the events and filters of a `count` or `unique` metric.
///
/// # Errors
/// `/return/metric` for another metric type.
pub fn return_from_metric(spec: &MetricSpec) -> CompileResult<ReturnSelector> {
    let event = match (spec.metric_type, spec.event.as_ref()) {
        (MetricType::Count | MetricType::Unique, Some(event)) => event.clone(),
        _ => {
            return Err(fail(
                "/return/metric",
                "unsupported_return_metric",
                "only a count or unique metric can be the return event of a retention table",
            ));
        }
    };
    Ok(ReturnSelector::Events {
        event,
        filters: spec.filters.clone(),
    })
}

/// What compiling a retention table needs.
#[derive(Debug, Clone)]
pub struct RetentionInput<'a> {
    /// The query.
    pub query: &'a RetentionQuery,
    /// The resolved return event.
    pub ret: ReturnSelector,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The identity namespace.
    pub namespace: &'a str,
    /// The properties of the namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// IANA zone of the periods.
    pub timezone: &'a str,
    /// Cohort range start, inclusive.
    pub from: Timestamp,
    /// Cohort range end, exclusive.
    pub to: Timestamp,
    /// The observation cutoff: unbounded retention counts returns up to here, so its values do
    /// not depend on the number of displayed periods. The service passes the table's
    /// `data_through`, the same instant that decides which columns are complete.
    pub data_through: Timestamp,
}

/// What shaping needs to know about a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionShape {
    /// The period.
    pub period: RetentionPeriod,
    /// The number of periods after the cohort's (offsets run 0 to this).
    pub periods: u8,
    /// IANA zone.
    pub timezone: String,
    /// The table is split by a field.
    pub breakdown: bool,
}

/// A compiled table.
#[derive(Debug, Clone)]
pub struct CompiledRetention {
    /// The SQL and its parameters.
    pub compiled: Compiled,
    /// What to shape the rows with.
    pub shape: RetentionShape,
}

/// One result row: `k = -1` is the size of a cohort, `k >= 0` the units that returned at offset
/// `k`.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
pub struct RetentionRow {
    /// Cohort period start, unix seconds.
    pub bucket: u32,
    /// The breakdown value (empty without a breakdown).
    pub sa: String,
    /// The offset, or -1 for the cohort size.
    pub k: i32,
    /// The units.
    pub n: u64,
}

fn grain_of(period: RetentionPeriod) -> Grain {
    match period {
        RetentionPeriod::Day => Grain::Day,
        RetentionPeriod::Week => Grain::Week,
        RetentionPeriod::Month => Grain::Month,
    }
}

/// The start of the period `n` periods after the one that starts at `start`.
fn add_periods(
    start: Timestamp,
    grain: Grain,
    n: u64,
    tz: &jiff::tz::TimeZone,
) -> Option<Timestamp> {
    let mut date = bucket_date(start, grain, tz);
    for _ in 0..n {
        date = next_date(date, grain)?;
    }
    date_start(date, tz).ok()
}

/// The SQL offset between the cohort time `c` and the return time `r`: calendar periods.
fn offset_sql(period: RetentionPeriod, c: &str, r: &str, tz: &str) -> String {
    let (dc, dr) = (format!("toDate({c}, {tz})"), format!("toDate({r}, {tz})"));
    match period {
        RetentionPeriod::Day => format!("toInt32(dateDiff('day', {dc}, {dr}))"),
        RetentionPeriod::Week => {
            format!("toInt32(intDiv(dateDiff('day', toMonday({dc}), toMonday({dr})), 7))")
        }
        RetentionPeriod::Month => format!(
            "toInt32((toYear({dr}) * 12 + toMonth({dr})) - (toYear({dc}) * 12 + toMonth({dc})))"
        ),
    }
}

/// Compiles a retention table.
///
/// # Errors
/// A query that does not validate: periods, return event, event names, filters, breakdown
/// field, timezone or range.
pub fn compile_retention(input: &RetentionInput<'_>) -> CompileResult<CompiledRetention> {
    let query = input.query;
    let tz_zone = zone(input.timezone)?;
    if input.from >= input.to {
        return Err(fail(
            "/range",
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    if query.periods == 0 || query.periods > MAX_PERIODS {
        return Err(fail("/periods", "invalid_periods", "periods is 1 to 24"));
    }
    let grain = grain_of(query.period);
    let periods = u64::from(query.periods);
    // The return events are read up to the end of the last offset of the last cohort.
    let last_ms = jiff::Timestamp::from_millisecond(millis(input.to) - 1)
        .map(Timestamp::from)
        .map_err(|_| fail("/range", "invalid_range", "the range is out of bounds"))?;
    let last_cohort = date_start(bucket_date(last_ms, grain, &tz_zone), &tz_zone)?;
    let upper = add_periods(last_cohort, grain, periods + 1, &tz_zone)
        .ok_or_else(|| fail("/range", "invalid_range", "the range is too far out"))?;

    let mut scope = Scope::series(
        input.dbs.clone(),
        input.namespace,
        input.property_ids.clone(),
        input.property_slugs.clone(),
        true,
    );
    scope.dedupe = true;
    let expr = unit_expr(
        match query.unit {
            RetentionUnit::User => wrapt_analytics_api::MetricUnit::User,
            RetentionUnit::Account => wrapt_analytics_api::MetricUnit::Account,
        },
        input.dbs,
    );
    let key = if expr.needs_resolution {
        format!("toString({})", resolved_person(input.dbs, "person_id"))
    } else {
        format!("toString({})", expr.key)
    };
    let extra: Vec<String> = expr.valid.iter().cloned().collect();
    let (seg_expr, seg_join) = match &query.breakdown {
        Some(field) => {
            let Segment { expr, join } = segment(&scope, field, 1, "/breakdown")?;
            (expr, join)
        }
        None => ("''".to_owned(), None),
    };

    let mut b = SqlBuilder::new();
    let tz = b.param(SqlValue::String(input.timezone.to_owned()));
    let cohort_names = event_names(&query.cohort);
    let mut cohort_filters = filters_at(&query.cohort_filters, "/cohort_filters");
    cohort_filters.extend(filters_at(&query.filters, "/filters"));
    let cohort_scan = scan_sql(
        &mut b,
        &scope,
        &Scan {
            select: vec![
                ("u".to_owned(), key.clone()),
                ("ts".to_owned(), "timestamp".to_owned()),
                ("id".to_owned(), "uuid".to_owned()),
                ("sa".to_owned(), seg_expr),
            ],
            events: &cohort_names,
            events_pointer: "/cohort".to_owned(),
            filters: cohort_filters,
            from: None,
            to: input.to,
            extra: extra.clone(),
            joins: seg_join.into_iter().collect(),
        },
    )?;
    let (ret_filters, ret_names): (&[Filter], Option<Vec<String>>) = match &input.ret {
        ReturnSelector::Any { filters } => (filters, None),
        ReturnSelector::Events { event, filters } => (filters, Some(event_names(event))),
    };
    let mut return_filters = filters_at(ret_filters, "/return/filters");
    return_filters.extend(filters_at(&query.filters, "/filters"));
    // Unbounded retention reads every return up to the observation cutoff; bounded retention
    // reads the offsets it shows (the end of the last offset of the last cohort).
    let ret_to = match query.mode {
        RetentionMode::Bounded => upper,
        RetentionMode::Unbounded => input.data_through,
    };
    let ret_scan = Scan {
        select: vec![
            ("u".to_owned(), key),
            ("ts".to_owned(), "timestamp".to_owned()),
        ],
        events: ret_names.as_deref().unwrap_or(&[]),
        events_pointer: "/return/event".to_owned(),
        filters: return_filters,
        from: Some(input.from),
        to: ret_to,
        extra,
        joins: Vec::new(),
    };
    let ret_scan = if ret_names.is_some() {
        scan_sql(&mut b, &scope, &ret_scan)?
    } else {
        scan_sql_all_events(&mut b, &scope, &ret_scan)?
    };
    let from = b.param(SqlValue::DateTime64(millis(input.from)));
    let max = query.periods;
    let kept = format!("arrayFilter(x -> x <= {max}, os)");
    let ks = match query.mode {
        // Offsets are 0..=max already; a unit counts where it has a return.
        RetentionMode::Bounded => kept,
        // From column 0 up to the unit's deepest return before the cutoff, limited to the
        // columns of the table: a return beyond the last column still counts in all of them.
        RetentionMode::Unbounded => {
            format!("arrayMap(x -> toInt32(x), range(0, toUInt64(least(arrayMax(os), {max})) + 1))")
        }
    };
    let offset = offset_sql(query.period, "c.c_ts", "r.ts", &tz);
    let cohort_bucket = bucket_sql("c.c_ts", grain, &tz);
    let ctes = [
        format!("cohort_scan AS ({cohort_scan})"),
        format!(
            "cohort AS (SELECT u, min(ts) AS c_ts, argMin(sa, (ts, id)) AS seg FROM cohort_scan \
             GROUP BY u HAVING c_ts >= {from})"
        ),
        format!("ret_scan AS ({ret_scan})"),
        format!(
            "offs AS (SELECT r.u AS u, groupUniqArray({offset}) AS os FROM ret_scan AS r \
             INNER JOIN cohort AS c ON r.u = c.u WHERE r.ts >= c.c_ts GROUP BY r.u)"
        ),
        format!("ks AS (SELECT u, k FROM (SELECT u, {ks} AS ks FROM offs) ARRAY JOIN ks AS k)"),
    ];
    let sql = format!(
        "WITH {} SELECT {cohort_bucket} AS bucket, c.seg AS sa, toInt32(-1) AS k, \
         toUInt64(count()) AS n FROM cohort AS c GROUP BY bucket, sa \
         UNION ALL SELECT {cohort_bucket} AS bucket, c.seg AS sa, ks.k AS k, \
         toUInt64(count()) AS n FROM cohort AS c INNER JOIN ks ON c.u = ks.u \
         GROUP BY bucket, sa, k",
        ctes.join(", ")
    );
    Ok(CompiledRetention {
        compiled: b.finish_with(sql),
        shape: RetentionShape {
            period: query.period,
            periods: query.periods,
            timezone: input.timezone.to_owned(),
            breakdown: query.breakdown.is_some(),
        },
    })
}

#[allow(clippy::cast_precision_loss)]
fn share(count: u64, size: u64) -> Option<f64> {
    (size > 0).then(|| count as f64 / size as f64)
}

/// Shapes rows into cohort rows: by cohort period, then breakdown value. The offsets whose
/// period ends after `data_through` are left out, so `returned` and `share` are the same
/// length and may be shorter than `periods + 1`.
#[must_use]
pub fn shape_retention(
    shape: &RetentionShape,
    rows: &[RetentionRow],
    data_through: Timestamp,
) -> Vec<CohortRow> {
    let Ok(tz) = zone(&shape.timezone) else {
        return Vec::new();
    };
    let grain = grain_of(shape.period);
    let width = usize::from(shape.periods) + 1;
    let mut cohorts: BTreeMap<(u32, &str), (u64, Vec<u64>)> = BTreeMap::new();
    for row in rows {
        let entry = cohorts
            .entry((row.bucket, row.sa.as_str()))
            .or_insert_with(|| (0, vec![0; width]));
        match usize::try_from(row.k) {
            Ok(k) if k < width => entry.1[k] = row.n,
            Ok(_) => {}
            Err(_) => entry.0 = row.n,
        }
    }
    cohorts
        .into_iter()
        .filter(|(_, (size, _))| *size > 0)
        .filter_map(|((bucket, segment), (size, returned))| {
            let start = jiff::Timestamp::from_second(i64::from(bucket)).ok()?;
            let start = Timestamp::from(start);
            let complete = (0..width)
                .take_while(|k| {
                    add_periods(start, grain, *k as u64 + 1, &tz)
                        .is_some_and(|end| millis(end) <= millis(data_through))
                })
                .count();
            let returned: Vec<u64> = returned.into_iter().take(complete).collect();
            Some(CohortRow {
                segment: shape.breakdown.then(|| segment.to_owned()),
                cohort: start,
                size,
                share: returned.iter().map(|n| share(*n, size)).collect(),
                returned,
            })
        })
        .collect()
}
