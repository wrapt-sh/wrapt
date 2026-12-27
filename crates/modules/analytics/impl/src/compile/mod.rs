//! The query compiler (plan DT4 D7 to D11, D21): pure functions from a metric definition or an
//! ad hoc query to ClickHouse SQL with typed parameters. `sql` holds the builder, `filters` the
//! field and operator rules, `units` the unit expressions, `metric` the series of a catalog
//! metric. The executor (a later task) runs a [`Compiled`] with [`exec_rows`].

pub mod attribution;
pub mod filters;
pub mod formula;
pub mod funnel;
pub mod metric;
pub mod retention;
pub mod revenue;
pub mod sql;
pub mod trend;
pub mod unit_values;
pub mod units;
pub mod web;

use std::collections::BTreeMap;

use wrapt_analytics_api::{Filter, SqlValue, TimeRange};
use wrapt_clickhouse::{ClickHouse, ClickHouseError};
use wrapt_core::{FieldError, Timestamp};

pub use self::sql::{Compiled, Dbs, SqlBuilder};
use crate::fields::valid_event_name;

/// The result of a compile step: a problem names its JSON pointer.
pub type CompileResult<T> = Result<T, FieldError>;

/// What a scan may read and which events it drops by default (plan D10, D11).
#[derive(Debug, Clone)]
pub struct Scope {
    /// The database names.
    pub dbs: Dbs,
    /// The identity namespace.
    pub namespace: String,
    /// The properties the namespace reads (`property_id IN`).
    pub property_ids: Vec<u16>,
    /// Property slug to id, for `property` filters.
    pub property_slugs: BTreeMap<String, u16>,
    /// Person-level use (unit `user`, funnels, retention, experiments): drop `exempt` consent.
    pub person_level: bool,
    /// Read the filtered set with `LIMIT 1 BY uuid` (certified paths).
    pub dedupe: bool,
    /// Explorer only: keep internal traffic.
    pub include_internal: bool,
    /// Web reports only: keep bot traffic.
    pub include_bots: bool,
    /// Explorer only: an environment other than `production`.
    pub environment: Option<String>,
}

impl Scope {
    /// The scope of a certified series: deduplicated, production, no internal traffic.
    #[must_use]
    pub fn series(
        dbs: Dbs,
        namespace: &str,
        property_ids: Vec<u16>,
        property_slugs: BTreeMap<String, u16>,
        person_level: bool,
    ) -> Self {
        Self {
            dbs,
            namespace: namespace.to_owned(),
            property_ids,
            property_slugs,
            person_level,
            dedupe: true,
            include_internal: false,
            include_bots: false,
            environment: None,
        }
    }
}

/// A filter and the JSON pointer errors are reported at.
#[derive(Debug, Clone)]
pub struct FilterAt<'a> {
    /// The filter.
    pub filter: &'a Filter,
    /// Its pointer, for example `/filters/0`.
    pub pointer: String,
}

/// One scan of `${analytics}.events`.
#[derive(Debug)]
pub struct Scan<'a> {
    /// `(alias, expression)` pairs: code-built expressions only.
    pub select: Vec<(String, String)>,
    /// The event names (any of).
    pub events: &'a [String],
    /// Where the names came from, for errors (`/event`).
    pub events_pointer: String,
    /// The filters.
    pub filters: Vec<FilterAt<'a>>,
    /// Inclusive lower bound on the event time, if any.
    pub from: Option<Timestamp>,
    /// Exclusive upper bound.
    pub to: Timestamp,
    /// Further code-built predicates.
    pub extra: Vec<String>,
    /// Code-built `LEFT JOIN` clauses (segment dimensions).
    pub joins: Vec<String>,
}

fn millis(ts: Timestamp) -> i64 {
    ts.as_jiff().as_millisecond()
}

/// Rounds a timestamp down to the minute (plan D16: "now"-relative bounds).
#[must_use]
pub fn floor_minute(ts: Timestamp) -> Timestamp {
    let ms = millis(ts);
    let floored = ms - ms.rem_euclid(60_000);
    jiff::Timestamp::from_millisecond(floored)
        .map(Timestamp::from)
        .unwrap_or(ts)
}

/// Resolves a range to absolute `[from, to)`; `now` is rounded down to the minute.
///
/// # Errors
/// `from` is not before `to`.
pub fn resolve_range(
    range: &TimeRange,
    now: Timestamp,
    pointer: &str,
) -> CompileResult<(Timestamp, Timestamp)> {
    let (from, to) = match range {
        TimeRange::Between { from, to } => (*from, *to),
        TimeRange::Last { last } => {
            let to = floor_minute(now);
            let minutes = i64::try_from(last.as_minutes()).unwrap_or(i64::MAX);
            let from = jiff::Timestamp::from_millisecond(millis(to) - minutes * 60_000)
                .map(Timestamp::from)
                .map_err(|_| FieldError::new(pointer, "invalid_range", "the range is too long"))?;
            (from, to)
        }
    };
    if from >= to {
        return Err(FieldError::new(
            pointer,
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    Ok((from, to))
}

/// The SELECT of one scan: the select list, the scope's default exclusions, the event names, the
/// time bounds and the filters; `LIMIT 1 BY uuid` last when the scope dedupes.
///
/// # Errors
/// An invalid event name (`{events_pointer}/{i}`) or filter.
pub fn scan_sql(b: &mut SqlBuilder, scope: &Scope, scan: &Scan<'_>) -> CompileResult<String> {
    scan_events(b, scope, scan, false)
}

/// [`scan_sql`] over every event of the namespace: `scan.events` is not used (a strict funnel
/// must see the events between its steps).
///
/// # Errors
/// An invalid filter.
pub fn scan_sql_all_events(
    b: &mut SqlBuilder,
    scope: &Scope,
    scan: &Scan<'_>,
) -> CompileResult<String> {
    scan_events(b, scope, scan, true)
}

fn scan_events(
    b: &mut SqlBuilder,
    scope: &Scope,
    scan: &Scan<'_>,
    any_event: bool,
) -> CompileResult<String> {
    let names: &[String] = if any_event { &[] } else { scan.events };
    for (i, name) in names.iter().enumerate() {
        if !valid_event_name(name) {
            return Err(FieldError::new(
                format!("{}/{i}", scan.events_pointer),
                "invalid_event",
                "an event name is lower-case letters, digits, `_`, `.` or `$`",
            ));
        }
    }
    let mut wheres = vec![
        format!(
            "property_id IN {}",
            b.param(SqlValue::UInt16Array(scope.property_ids.clone()))
        ),
        format!(
            "namespace = {}",
            b.param(SqlValue::String(scope.namespace.clone()))
        ),
    ];
    if !any_event {
        wheres.push(format!(
            "event IN {}",
            b.param(SqlValue::StringArray(scan.events.to_vec()))
        ));
    }
    if let Some(from) = scan.from {
        wheres.push(format!(
            "timestamp >= {}",
            b.param(SqlValue::DateTime64(millis(from)))
        ));
    }
    wheres.push(format!(
        "timestamp < {}",
        b.param(SqlValue::DateTime64(millis(scan.to)))
    ));
    if !scope.include_bots {
        wheres.push("is_bot = 0".to_owned());
    }
    if !scope.include_internal {
        wheres.push("is_internal = 0".to_owned());
    }
    let environment = scope
        .environment
        .clone()
        .unwrap_or_else(|| "production".to_owned());
    wheres.push(format!(
        "environment = {}",
        b.param(SqlValue::String(environment))
    ));
    wheres.push("consent_analytics != 'denied'".to_owned());
    if scope.person_level {
        wheres.push("consent_analytics != 'exempt'".to_owned());
    }
    wheres.extend(scan.extra.iter().cloned());
    for at in &scan.filters {
        wheres.push(filters::predicate(b, scope, at.filter, &at.pointer)?);
    }
    let select = scan
        .select
        .iter()
        .map(|(alias, expr)| format!("{expr} AS {alias}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = format!("SELECT {select} FROM {}.events AS e", scope.dbs.analytics);
    for join in &scan.joins {
        sql.push(' ');
        sql.push_str(join);
    }
    sql.push_str(" WHERE ");
    sql.push_str(&wheres.join(" AND "));
    if scope.dedupe {
        sql.push_str(" LIMIT 1 BY uuid");
    }
    Ok(sql)
}

/// Runs a compiled statement and reads its rows (the executor builder reuses this). Each
/// parameter travels as a server-side `param_<name>`.
///
/// # Errors
/// A [`ClickHouseError`] from the server or the call timeout.
pub async fn exec_rows<T>(
    handle: &ClickHouse,
    compiled: &Compiled,
    settings: &[(&str, &str)],
) -> Result<Vec<T>, ClickHouseError>
where
    T: clickhouse::Row + clickhouse::RowOwned + clickhouse::RowRead,
{
    let mut query = handle.client().query_raw(&compiled.sql);
    for param in &compiled.params {
        query = bind(query, &param.name, &param.value);
    }
    for (name, value) in settings {
        query = query.with_setting(*name, *value);
    }
    match tokio::time::timeout(handle.timeout(), query.fetch_all::<T>()).await {
        Ok(rows) => rows.map_err(|e| handle.map_error(&e)),
        Err(_) => Err(ClickHouseError::Timeout {
            url: handle.url().to_owned(),
            secs: handle.timeout().as_secs(),
        }),
    }
}

/// Runs a compiled statement that returns no rows (an `INSERT ... SELECT`); parameters travel
/// as in [`exec_rows`].
///
/// # Errors
/// A [`ClickHouseError`] from the server or the call timeout.
pub async fn exec_statement(
    handle: &ClickHouse,
    compiled: &Compiled,
) -> Result<(), ClickHouseError> {
    let mut query = handle.client().query_raw(&compiled.sql);
    for param in &compiled.params {
        query = bind(query, &param.name, &param.value);
    }
    match tokio::time::timeout(handle.timeout(), query.execute()).await {
        Ok(done) => done.map_err(|e| handle.map_error(&e)),
        Err(_) => Err(ClickHouseError::Timeout {
            url: handle.url().to_owned(),
            secs: handle.timeout().as_secs(),
        }),
    }
}

pub(crate) fn bind(
    query: clickhouse::query::Query,
    name: &str,
    value: &SqlValue,
) -> clickhouse::query::Query {
    match value {
        SqlValue::String(v) => query.param(name, v),
        SqlValue::Int64(v) => query.param(name, v),
        SqlValue::UInt64(v) => query.param(name, v),
        SqlValue::UInt16(v) => query.param(name, v),
        SqlValue::Float64(v) => query.param(name, v),
        SqlValue::DateTime64(ms) => query.param(name, format_datetime(*ms)),
        SqlValue::Float64Array(v) => query.param(name, v),
        SqlValue::StringArray(v) | SqlValue::UuidArray(v) => query.param(name, v),
        SqlValue::UInt16Array(v) => query.param(name, v),
    }
}

/// `YYYY-MM-DD HH:MM:SS.mmm`, UTC.
fn format_datetime(ms: i64) -> String {
    let ts = jiff::Timestamp::from_millisecond(ms).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    ts.strftime("%Y-%m-%d %H:%M:%S%.3f").to_string()
}
