//! Web statistics, session aggregates and the live feed (plan DT4 B3, D8, D10, D12).
//!
//! **web_stats.** Visitors and pageviews count `$pageview` events (deduplicated by `uuid`); a
//! visitor is the WEB-FR-26 key of [`VISITOR_KEY`], so a multi-day bucket sums the daily
//! cookie-less keys and says `estimate`. Sessions, bounce rate and engaged time come from
//! `${analytics}.sessions FINAL WHERE is_deleted = 0` (WEB-FR-22: a bounce is one pageview and
//! under ten seconds engaged). The top lists of `channel`, `country`, `referrer` and `device`
//! read the sessions table alone (visitors by the session's visitor key, cookie-less hashes
//! recovered from the opening event as the rollups do, pageviews summed from the sessions); the
//! `page` list counts pageview events by path and attaches the figures of sessions that entered
//! on the page. The sessions table carries no `environment`, so a session counts when its
//! events in the range include a production event (a semi-join on the session key against
//! `${analytics}.events`); these reports are production only and have no `environment` option;
//! `include_internal` is the one opt-out.
//!
//! Default exclusions by use (D10): web reports are aggregate, so `exempt` consent is in and
//! `denied` is out; bots, internal traffic (unless opted in) and other environments are out.
//!
//! D12 additions (DT5): the `goals`, `consent_analytics` and `is_bot` dimensions of the sessions
//! table, a `goals` filter on the sessions kind (array membership), and `include_bots` (bots are
//! excluded unless it is set). `goals` joins the goal array: a session with several goals counts
//! once per goal. `denied` consent is excluded always, so it is never a value.
//!
//! **live.** The latest events, newest first, after a cursor `<epoch ms>:<event uuid>`. The
//! statement selects visitor, person, user and account ids only when the caller holds
//! `analytics.pii`; otherwise it selects empty literals in their place.

use std::collections::BTreeMap;

use serde_json::Value;
use wrapt_analytics_api::{
    Filter, FilterOp, LiveEvent, LiveQuery, SessionsQuery, SessionsRow, SqlValue, TrendGrain,
    WebStatsPoint, WebStatsQuery, WebStatsRow, WebTopList,
};
use wrapt_core::{FieldError, Timestamp};

use super::metric::{filters_at, millis};
use super::sql::{Compiled, Dbs, SqlBuilder};
use super::trend::{MAX_BUCKETS, min_bucket_ms, trend_bucket_sql, trend_bucket_starts};
use super::units::VISITOR_KEY;
use super::{CompileResult, Scan, Scope, filters, scan_sql, scan_sql_all_events};

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// The most rows a top list has.
pub const MAX_TOP: u32 = 100;
const DEFAULT_TOP: u32 = 10;
/// The most rows a sessions aggregate has.
pub const MAX_SESSION_ROWS: u32 = 1000;
const DEFAULT_SESSION_ROWS: u32 = 100;
/// The most events one live answer has.
pub const MAX_LIVE: u32 = 100;
const DEFAULT_LIVE: u32 = 50;
/// How many session rows of the `page` list are read to attach to the pageview rows.
const PAGE_SESSION_ROWS: u32 = 1000;

/// The top lists of `web_stats`, in their default order.
pub const WEB_DIMENSIONS: [&str; 5] = ["channel", "page", "country", "referrer", "device"];

/// The fields a web filter may name: columns both the events and the sessions tables have.
const FILTER_FIELDS: [&str; 10] = [
    "property",
    "namespace",
    "country",
    "device_type",
    "browser",
    "os",
    "referrer_domain",
    "utm_source",
    "utm_medium",
    "utm_campaign",
];

/// Event columns the live feed filters by besides [`FILTER_FIELDS`].
const LIVE_FILTER_FIELDS: [&str; 3] = ["user_id", "account_id", "event"];

/// Dimensions the top lists and the sessions aggregate accept beyond the five default lists.
const EXTRA_DIMENSIONS: [&str; 3] = ["goals", "consent_analytics", "is_bot"];

/// The sessions column (or expression) of a dimension, and the `ARRAY JOIN` it needs. `goals`
/// joins the goal array, so a session with several goals counts once per goal and a session with
/// none is in no row. `is_bot` splits human from bot traffic and means something only when bots
/// are included. `consent_analytics` never shows `denied`: those sessions are always excluded.
fn session_dim(dimension: &str) -> Option<(&'static str, &'static str)> {
    Some(match dimension {
        "channel" => ("channel", ""),
        "page" => ("entry_path", ""),
        "country" => ("toString(country)", ""),
        "referrer" => ("referrer_domain", ""),
        "device" => ("device_type", ""),
        "browser" => ("browser", ""),
        "os" => ("os", ""),
        "utm_source" => ("utm_source", ""),
        "utm_medium" => ("utm_medium", ""),
        "utm_campaign" => ("utm_campaign", ""),
        "goals" => ("g", " ARRAY JOIN goals AS g"),
        "consent_analytics" => ("toString(consent_analytics)", ""),
        "is_bot" => ("if(is_bot = 1, 'bot', 'human')", ""),
        _ => return None,
    })
}

fn none_label(expr: &str) -> String {
    format!("if({expr} = '', '(none)', {expr})")
}

/// `allow_goals`: the statement reads the sessions table alone (the `goals` filter has no event
/// column to apply to).
fn check_filters(filters: &[Filter], allow_goals: bool) -> CompileResult<()> {
    for (i, f) in filters.iter().enumerate() {
        if allow_goals && f.field == GOALS_FIELD {
            continue;
        }
        if !FILTER_FIELDS.contains(&f.field.as_str()) {
            return Err(fail(
                &format!("/filters/{i}/field"),
                "unsupported_filter",
                "web reports filter by property, namespace, country, device_type, browser, os, \
                 referrer_domain or a utm_* field (the sessions kind also by goals)",
            ));
        }
    }
    Ok(())
}

fn check_range(from: Timestamp, to: Timestamp) -> CompileResult<()> {
    if from >= to {
        return Err(fail(
            "/range",
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    Ok(())
}

/// The sessions-only filter field: the goals a session reached.
const GOALS_FIELD: &str = "goals";

/// `goals contains <slug>` is array membership (`has`), `not_contains` its negation.
fn goals_predicate(b: &mut SqlBuilder, filter: &Filter, pointer: &str) -> CompileResult<String> {
    let negate = match filter.op {
        FilterOp::Contains => false,
        FilterOp::NotContains => true,
        _ => {
            return Err(fail(
                &format!("{pointer}/op"),
                "invalid_value",
                "`goals` supports contains and not_contains",
            ));
        }
    };
    let Some(Value::String(slug)) = filter.value.as_ref().filter(|v| v.as_str() != Some("")) else {
        return Err(fail(
            &format!("{pointer}/value"),
            "invalid_value",
            "a goal slug is a non-empty text",
        ));
    };
    let p = b.param(SqlValue::String(slug.clone()));
    Ok(if negate {
        format!("NOT has(goals, {p})")
    } else {
        format!("has(goals, {p})")
    })
}

/// The filtered sessions relation: sessions in `[from, to)` after the default exclusions, with
/// the visitor key `vk`. `${analytics}.sessions` is read `FINAL` with deleted rows dropped; the
/// cookie-less hash of a session is recovered from the event that opened it (its key is the hash
/// of the visitor hash and the first event time).
fn sessions_relation(
    b: &mut SqlBuilder,
    scope: &Scope,
    request_filters: &[Filter],
    from: Timestamp,
    to: Timestamp,
    extra_columns: &str,
) -> CompileResult<String> {
    let analytics = &scope.dbs.analytics;
    let ids = b.param(SqlValue::UInt16Array(scope.property_ids.clone()));
    let ns = b.param(SqlValue::String(scope.namespace.clone()));
    let lo = b.param(SqlValue::DateTime64(millis(from)));
    let hi = b.param(SqlValue::DateTime64(millis(to)));
    let mut wheres = vec![
        format!("property_id IN {ids}"),
        format!("namespace = {ns}"),
        "is_deleted = 0".to_owned(),
        format!("start >= {lo}"),
        format!("start < {hi}"),
        format!("key_date >= toDate({lo}) - 2"),
        format!("key_date <= toDate({hi}) + 1"),
        "consent_analytics != 'denied'".to_owned(),
        // The sessions table carries no environment: a session counts when the events of its
        // key in the range include a production event (the key is the client session id, or the
        // hash of the visitor hash and the time of the opening event for a cookie-less session).
        format!(
            "s.session_key IN (SELECT if(id_mode = 'cookieless', \
             toString(cityHash64(visitor_hash, toUnixTimestamp64Milli(timestamp))), session_id) \
             FROM {analytics}.events WHERE property_id IN {ids} AND namespace = {ns} \
             AND environment = 'production' AND timestamp >= {lo} AND timestamp < {hi})"
        ),
    ];
    if !scope.include_bots {
        wheres.push("is_bot = 0".to_owned());
    }
    if !scope.include_internal {
        wheres.push("is_internal = 0".to_owned());
    }
    for at in filters_at(request_filters, "/filters") {
        if at.filter.field == GOALS_FIELD {
            wheres.push(goals_predicate(b, at.filter, &at.pointer)?);
        } else {
            wheres.push(filters::predicate(b, scope, at.filter, &at.pointer)?);
        }
    }
    Ok(format!(
        "SELECT s.*, {VISITOR_KEY_SESSION} AS vk{extra_columns} FROM {analytics}.sessions AS s FINAL \
         LEFT JOIN (SELECT DISTINCT toString(cityHash64(visitor_hash, \
         toUnixTimestamp64Milli(timestamp))) AS hk, visitor_hash AS vh \
         FROM {analytics}.events WHERE property_id IN {ids} AND namespace = {ns} \
         AND id_mode = 'cookieless' AND visitor_hash != 0 AND timestamp >= {lo} \
         AND timestamp < {hi}) AS h ON s.session_key = h.hk WHERE {}",
        wheres.join(" AND ")
    ))
}

/// WEB-FR-26 over a session row joined to its recovered cookie-less hash `vh`; the same order
/// as [`VISITOR_KEY`].
const VISITOR_KEY_SESSION: &str = "if(anonymous_id != '', concat('a:', anonymous_id), \
if(id_mode = 'cookieless' AND vh != 0, concat('h:', toString(vh), ':', toString(person_id)), \
concat('p:', toString(person_id))))";

fn web_scope(
    input_dbs: &Dbs,
    namespace: &str,
    ids: &[u16],
    slugs: &BTreeMap<String, u16>,
    internal: bool,
    bots: bool,
) -> Scope {
    // Aggregate use: `exempt` stays in (person_level = false); the pageviews are deduplicated.
    let mut scope = Scope::series(
        input_dbs.clone(),
        namespace,
        ids.to_vec(),
        slugs.clone(),
        false,
    );
    scope.include_internal = internal;
    scope.include_bots = bots;
    scope
}

// ---------------------------------------------------------------------------------------------
// web_stats.

/// What compiling web stats needs.
#[derive(Debug, Clone)]
pub struct WebInput<'a> {
    /// The query.
    pub query: &'a WebStatsQuery,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The identity namespace.
    pub namespace: &'a str,
    /// The properties of the namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// IANA zone.
    pub timezone: &'a str,
    /// Range start.
    pub from: Timestamp,
    /// Range end.
    pub to: Timestamp,
}

/// The statements of one top list.
#[derive(Debug, Clone)]
pub struct WebTopSql {
    /// The dimension.
    pub dimension: String,
    /// Pageview events by value (`page` only).
    pub events: Option<Compiled>,
    /// Sessions by value.
    pub sessions: Compiled,
}

/// What shaping needs.
#[derive(Debug, Clone)]
pub struct WebShape {
    /// Bucket starts.
    pub starts: Vec<Timestamp>,
    /// The grain.
    pub grain: TrendGrain,
    /// Rows per list.
    pub top: usize,
    /// The dimensions, in order.
    pub dimensions: Vec<String>,
}

/// A compiled web stats query.
#[derive(Debug, Clone)]
pub struct CompiledWebStats {
    /// Pageview events per bucket.
    pub series_events: Compiled,
    /// Sessions per bucket.
    pub series_sessions: Compiled,
    /// The top lists.
    pub tops: Vec<WebTopSql>,
    /// Shaping.
    pub shape: WebShape,
}

/// Events per bucket.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct WebEventRow {
    /// Bucket start, epoch seconds.
    pub b: u32,
    /// Visitors.
    pub visitors: u64,
    /// Cookie-less keys among them.
    pub cookieless: u64,
    /// Pageviews.
    pub pageviews: u64,
}

/// Sessions per bucket.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct WebSessionRow {
    /// Bucket start, epoch seconds.
    pub b: u32,
    /// Sessions.
    pub sessions: u64,
    /// Bounced sessions.
    pub bounces: u64,
    /// Engaged milliseconds.
    pub engaged_ms: u64,
}

/// Pageview events by dimension value.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct WebDimEventRow {
    /// The value.
    pub v: String,
    /// Visitors.
    pub visitors: u64,
    /// Cookie-less keys among them.
    pub cookieless: u64,
    /// Pageviews.
    pub pageviews: u64,
}

/// Sessions by dimension value.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct WebDimSessionRow {
    /// The value.
    pub v: String,
    /// Visitors.
    pub visitors: u64,
    /// Sessions.
    pub sessions: u64,
    /// Pageviews.
    pub pageviews: u64,
    /// Bounced sessions.
    pub bounces: u64,
    /// Engaged milliseconds.
    pub engaged_ms: u64,
}

/// The rows of every statement of a web stats query.
#[derive(Debug, Clone, Default)]
pub struct WebRows {
    /// Events per bucket.
    pub series_events: Vec<WebEventRow>,
    /// Sessions per bucket.
    pub series_sessions: Vec<WebSessionRow>,
    /// Per top list: events and sessions by value.
    pub tops: Vec<(Vec<WebDimEventRow>, Vec<WebDimSessionRow>)>,
}

/// A shaped web stats answer.
#[derive(Debug, Clone)]
pub struct WebShaped {
    /// The series.
    pub series: Vec<WebStatsPoint>,
    /// The top lists.
    pub top: Vec<WebTopList>,
    /// A multi-day bucket counted cookie-less keys.
    pub estimate: bool,
    /// The cookie-less share behind it.
    pub cookieless_share: Option<f64>,
}

fn dimensions_of(query: &WebStatsQuery) -> CompileResult<Vec<String>> {
    let known = |d: &str| WEB_DIMENSIONS.contains(&d) || EXTRA_DIMENSIONS.contains(&d);
    let Some(list) = &query.dimensions else {
        return Ok(WEB_DIMENSIONS.iter().map(|d| (*d).to_owned()).collect());
    };
    if list.is_empty() {
        return Err(fail(
            "/dimensions",
            "invalid_dimensions",
            "name at least one top list, or leave `dimensions` out",
        ));
    }
    let mut out: Vec<String> = Vec::new();
    for (i, d) in list.iter().enumerate() {
        if !known(d) {
            return Err(fail(
                &format!("/dimensions/{i}"),
                "unknown_dimension",
                "a top list is channel, page, country, referrer, device, goals, \
                 consent_analytics or is_bot",
            ));
        }
        if d == "is_bot" && !query.include_bots {
            return Err(fail(
                &format!("/dimensions/{i}"),
                "requires_include_bots",
                "the bot split needs `include_bots`: bots are excluded by default",
            ));
        }
        if !out.contains(d) {
            out.push(d.clone());
        }
    }
    Ok(out)
}

/// Compiles web stats.
///
/// # Errors
/// A query that does not validate: range, timezone, `top` (1 to 100), dimensions, filters (the
/// fields in [`FILTER_FIELDS`]) or too many buckets.
pub fn compile_web_stats(input: &WebInput<'_>) -> CompileResult<CompiledWebStats> {
    let query = input.query;
    let grain = query.grain.unwrap_or(TrendGrain::Day);
    check_range(input.from, input.to)?;
    if (millis(input.to) - millis(input.from)) / min_bucket_ms(grain) > MAX_BUCKETS {
        return Err(fail(
            "/range",
            "too_many_buckets",
            "the range holds too many buckets; use a coarser grain or a shorter range",
        ));
    }
    let starts = trend_bucket_starts(input.from, input.to, grain, input.timezone)?;
    let top = match query.top {
        None => DEFAULT_TOP,
        Some(n) if (1..=MAX_TOP).contains(&n) => n,
        Some(_) => {
            return Err(fail(
                "/top",
                "invalid_limit",
                "a top list has 1 to 100 rows",
            ));
        }
    };
    let dimensions = dimensions_of(query)?;
    check_filters(&query.filters, false)?;
    let scope = web_scope(
        input.dbs,
        input.namespace,
        &input.property_ids,
        &input.property_slugs,
        query.include_internal,
        query.include_bots,
    );
    let pageviews = ["$pageview".to_owned()];

    // Events per bucket.
    let events_scan = |b: &mut SqlBuilder, select: Vec<(String, String)>| {
        scan_sql(
            b,
            &scope,
            &Scan {
                select,
                events: &pageviews,
                events_pointer: "/event".to_owned(),
                filters: filters_at(&query.filters, "/filters"),
                from: Some(input.from),
                to: input.to,
                extra: Vec::new(),
                joins: Vec::new(),
            },
        )
    };
    let mut b = SqlBuilder::new();
    let tz = b.param(SqlValue::String(input.timezone.to_owned()));
    let scan = events_scan(
        &mut b,
        vec![
            ("b".to_owned(), trend_bucket_sql("timestamp", grain, &tz)),
            ("k".to_owned(), VISITOR_KEY.to_owned()),
        ],
    )?;
    let series_events = b.finish_with(format!(
        "WITH scan AS ({scan}) SELECT b, toUInt64(uniqExact(k)) AS visitors, \
         toUInt64(uniqExactIf(k, startsWith(k, 'h:'))) AS cookieless, toUInt64(count()) AS pageviews \
         FROM scan GROUP BY b ORDER BY b"
    ));

    // Sessions per bucket.
    let mut b = SqlBuilder::new();
    let tz = b.param(SqlValue::String(input.timezone.to_owned()));
    let relation = sessions_relation(&mut b, &scope, &query.filters, input.from, input.to, "")?;
    let series_sessions = b.finish_with(format!(
        "WITH sess AS ({relation}) SELECT {} AS b, toUInt64(count()) AS sessions, \
         toUInt64(sum(is_bounce)) AS bounces, toUInt64(sum(engaged_ms)) AS engaged_ms \
         FROM sess GROUP BY b ORDER BY b",
        trend_bucket_sql("start", grain, &tz)
    ));

    // The top lists.
    let mut tops = Vec::new();
    for dimension in &dimensions {
        let is_page = dimension == "page";
        let events = if is_page {
            let mut b = SqlBuilder::new();
            let scan = events_scan(
                &mut b,
                vec![
                    ("v".to_owned(), none_label("path")),
                    ("k".to_owned(), VISITOR_KEY.to_owned()),
                ],
            )?;
            Some(b.finish_with(format!(
                "WITH scan AS ({scan}) SELECT v, toUInt64(uniqExact(k)) AS visitors, \
                 toUInt64(uniqExactIf(k, startsWith(k, 'h:'))) AS cookieless, \
                 toUInt64(count()) AS pageviews FROM scan GROUP BY v \
                 ORDER BY visitors DESC, v ASC LIMIT {top}"
            )))
        } else {
            None
        };
        let (expr, join) = session_dim(dimension)
            .ok_or_else(|| fail("/dimensions", "unknown_dimension", "an unknown top list"))?;
        let mut b = SqlBuilder::new();
        let relation = sessions_relation(&mut b, &scope, &query.filters, input.from, input.to, "")?;
        let (order, limit) = if is_page {
            ("sessions DESC, v ASC", PAGE_SESSION_ROWS)
        } else {
            ("visitors DESC, v ASC", top)
        };
        let sessions = b.finish_with(format!(
            "WITH sess AS ({relation}) SELECT {} AS v, toUInt64(uniqExact(vk)) AS visitors, \
             toUInt64(count()) AS sessions, toUInt64(sum(pageviews)) AS pageviews, \
             toUInt64(sum(is_bounce)) AS bounces, toUInt64(sum(engaged_ms)) AS engaged_ms \
             FROM sess{join} GROUP BY v ORDER BY {order} LIMIT {limit}",
            none_label(expr)
        ));
        tops.push(WebTopSql {
            dimension: dimension.clone(),
            events,
            sessions,
        });
    }
    Ok(CompiledWebStats {
        series_events,
        series_sessions,
        tops,
        shape: WebShape {
            starts,
            grain,
            top: top as usize,
            dimensions,
        },
    })
}

#[allow(clippy::cast_precision_loss)]
fn rate(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

/// Shapes the rows of web stats: one point per bucket (zeros where nothing happened), the top
/// lists, and the estimate flag of a multi-day visitor count.
#[must_use]
pub fn shape_web_stats(shape: &WebShape, rows: &WebRows) -> WebShaped {
    let events: BTreeMap<u32, &WebEventRow> = rows.series_events.iter().map(|r| (r.b, r)).collect();
    let sessions: BTreeMap<u32, &WebSessionRow> =
        rows.series_sessions.iter().map(|r| (r.b, r)).collect();
    let series = shape
        .starts
        .iter()
        .map(|start| {
            let secs = u32::try_from(start.as_jiff().as_second()).unwrap_or(0);
            let (visitors, pageviews) = events
                .get(&secs)
                .map_or((0, 0), |r| (r.visitors, r.pageviews));
            let (count, bounces, engaged) = sessions
                .get(&secs)
                .map_or((0, 0, 0), |r| (r.sessions, r.bounces, r.engaged_ms));
            WebStatsPoint {
                t: *start,
                visitors,
                sessions: count,
                pageviews,
                bounce_rate: rate(bounces, count),
                engaged_time_ms: rate(engaged, count),
            }
        })
        .collect();

    let top = shape
        .dimensions
        .iter()
        .zip(&rows.tops)
        .map(|(dimension, (by_event, by_session))| {
            let session_row = |r: &WebDimSessionRow| WebStatsRow {
                value: r.v.clone(),
                visitors: r.visitors,
                sessions: r.sessions,
                pageviews: r.pageviews,
                bounce_rate: rate(r.bounces, r.sessions),
                engaged_time_ms: rate(r.engaged_ms, r.sessions),
            };
            let list: Vec<WebStatsRow> = if dimension == "page" {
                by_event
                    .iter()
                    .map(|e| {
                        let s = by_session.iter().find(|s| s.v == e.v);
                        WebStatsRow {
                            value: e.v.clone(),
                            visitors: e.visitors,
                            sessions: s.map_or(0, |s| s.sessions),
                            pageviews: e.pageviews,
                            bounce_rate: s.and_then(|s| rate(s.bounces, s.sessions)),
                            engaged_time_ms: s.and_then(|s| rate(s.engaged_ms, s.sessions)),
                        }
                    })
                    .collect()
            } else {
                by_session.iter().map(session_row).collect()
            };
            WebTopList {
                dimension: dimension.clone(),
                rows: list.into_iter().take(shape.top).collect(),
            }
        })
        .collect();

    let multi_day = shape.grain != TrendGrain::Hour && shape.grain != TrendGrain::Day;
    let (cookieless, visitors) = rows.series_events.iter().fold((0_u64, 0_u64), |(c, v), r| {
        (c + r.cookieless, v + r.visitors)
    });
    let estimate = multi_day && cookieless > 0;
    WebShaped {
        series,
        top,
        estimate,
        cookieless_share: (estimate && visitors > 0).then(|| {
            #[allow(clippy::cast_precision_loss)]
            let share = cookieless as f64 / visitors as f64;
            share
        }),
    }
}

// ---------------------------------------------------------------------------------------------
// sessions.

/// What compiling a sessions aggregate needs.
#[derive(Debug, Clone)]
pub struct SessionsInput<'a> {
    /// The query.
    pub query: &'a SessionsQuery,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The identity namespace.
    pub namespace: &'a str,
    /// The properties of the namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// Range start.
    pub from: Timestamp,
    /// Range end.
    pub to: Timestamp,
}

/// A compiled sessions aggregate.
#[derive(Debug, Clone)]
pub struct CompiledSessions {
    /// The statement.
    pub compiled: Compiled,
}

/// One aggregate row.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct SessionsSqlRow {
    /// The value.
    pub v: String,
    /// Sessions.
    pub sessions: u64,
    /// Pageviews.
    pub pageviews: u64,
    /// Bounced sessions.
    pub bounces: u64,
    /// Engaged sessions.
    pub engaged_sessions: u64,
    /// Summed duration.
    pub duration_ms: u64,
    /// Summed engaged time.
    pub engaged_ms: u64,
}

/// Compiles a sessions aggregate by one dimension, most sessions first.
///
/// # Errors
/// An unknown `dimension` (`/dimension`), a `limit` outside 1 to 1000 (`/limit`), a filter on an
/// unsupported field, or a bad range.
pub fn compile_sessions(input: &SessionsInput<'_>) -> CompileResult<CompiledSessions> {
    let query = input.query;
    check_range(input.from, input.to)?;
    let (expr, join) = session_dim(&query.dimension).ok_or_else(|| {
        fail(
            "/dimension",
            "unknown_dimension",
            "a dimension is channel, page, country, referrer, device, browser, os, utm_source, \
             utm_medium, utm_campaign, goals, consent_analytics or is_bot",
        )
    })?;
    if query.dimension == "is_bot" && !query.include_bots {
        return Err(fail(
            "/dimension",
            "requires_include_bots",
            "the bot split needs `include_bots`: bots are excluded by default",
        ));
    }
    let limit = match query.limit {
        None => DEFAULT_SESSION_ROWS,
        Some(n) if (1..=MAX_SESSION_ROWS).contains(&n) => n,
        Some(_) => {
            return Err(fail(
                "/limit",
                "invalid_limit",
                "a sessions aggregate has 1 to 1000 rows",
            ));
        }
    };
    check_filters(&query.filters, true)?;
    let scope = web_scope(
        input.dbs,
        input.namespace,
        &input.property_ids,
        &input.property_slugs,
        query.include_internal,
        query.include_bots,
    );
    let mut b = SqlBuilder::new();
    let relation = sessions_relation(&mut b, &scope, &query.filters, input.from, input.to, "")?;
    let sql = format!(
        "WITH sess AS ({relation}) SELECT {} AS v, toUInt64(count()) AS sessions, \
         toUInt64(sum(pageviews)) AS pageviews, toUInt64(sum(is_bounce)) AS bounces, \
         toUInt64(sum(is_engaged)) AS engaged_sessions, \
         toUInt64(sum(dateDiff('millisecond', start, `end`))) AS duration_ms, \
         toUInt64(sum(engaged_ms)) AS engaged_ms FROM sess{join} GROUP BY v \
         ORDER BY sessions DESC, v ASC LIMIT {limit}",
        none_label(expr)
    );
    Ok(CompiledSessions {
        compiled: b.finish_with(sql),
    })
}

/// Shapes the aggregate rows (the statement orders them).
#[must_use]
pub fn shape_sessions(rows: &[SessionsSqlRow]) -> Vec<SessionsRow> {
    rows.iter()
        .map(|r| SessionsRow {
            value: r.v.clone(),
            sessions: r.sessions,
            pageviews: r.pageviews,
            bounce_rate: rate(r.bounces, r.sessions),
            engaged_rate: rate(r.engaged_sessions, r.sessions),
            avg_duration_ms: rate(r.duration_ms, r.sessions),
            engaged_time_ms: rate(r.engaged_ms, r.sessions),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// live.

/// What compiling the live feed needs.
#[derive(Debug, Clone)]
pub struct LiveInput<'a> {
    /// The query.
    pub query: &'a LiveQuery,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The identity namespace.
    pub namespace: &'a str,
    /// The properties of the namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// Oldest event time read.
    pub from: Timestamp,
    /// Newest event time read, exclusive.
    pub to: Timestamp,
    /// The caller holds `analytics.pii`.
    pub with_ids: bool,
}

/// One live event row.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct LiveSqlRow {
    /// The event id.
    pub id: String,
    /// Epoch milliseconds.
    pub ms: i64,
    /// The event.
    pub event: String,
    /// The path.
    pub path: String,
    /// Country.
    pub country: String,
    /// Device.
    pub device_type: String,
    /// Referrer.
    pub referrer_domain: String,
    /// The cookie id (empty without the class).
    pub visitor_id: String,
    /// The person (empty without the class).
    pub person_id: String,
    /// The user id (empty without the class).
    pub user_id: String,
    /// The account id (empty without the class).
    pub account_id: String,
}

fn parse_cursor(text: &str) -> CompileResult<(i64, uuid::Uuid)> {
    let bad = || {
        fail(
            "/after",
            "invalid_cursor",
            "the cursor is the one a previous answer returned",
        )
    };
    let (ms, id) = text.split_once(':').ok_or_else(bad)?;
    let ms: i64 = ms.parse().map_err(|_| bad())?;
    let id = uuid::Uuid::parse_str(id).map_err(|_| bad())?;
    Ok((ms, id))
}

/// Compiles the live feed: the latest events of the namespace after the cursor, deduplicated,
/// newest first, with the aggregate default exclusions.
///
/// # Errors
/// A `limit` outside 1 to 100 (`/limit`), a malformed cursor (`/after`), a filter on an
/// unsupported field, or a bad range.
pub fn compile_live(input: &LiveInput<'_>) -> CompileResult<Compiled> {
    let query = input.query;
    check_range(input.from, input.to)?;
    let limit = match query.limit {
        None => DEFAULT_LIVE,
        Some(n) if (1..=MAX_LIVE).contains(&n) => n,
        Some(_) => {
            return Err(fail(
                "/limit",
                "invalid_limit",
                "a live answer has 1 to 100 events",
            ));
        }
    };
    let cursor = query.after.as_deref().map(parse_cursor).transpose()?;
    // The feed of one user or one account (`product.user_activity`) also filters by these event
    // columns; `user_id` needs `analytics.pii`, which the query service checks.
    let web: Vec<Filter> = query
        .filters
        .iter()
        .filter(|f| !LIVE_FILTER_FIELDS.contains(&f.field.as_str()))
        .cloned()
        .collect();
    check_filters(&web, false)?;
    let mut scope = web_scope(
        input.dbs,
        input.namespace,
        &input.property_ids,
        &input.property_slugs,
        query.include_internal,
        false,
    );
    scope.environment.clone_from(&query.environment);
    let mut b = SqlBuilder::new();
    let mut extra = Vec::new();
    if let Some((ms, id)) = cursor {
        let ms = b.param(SqlValue::Int64(ms));
        let id = b.param(SqlValue::String(id.to_string()));
        extra.push(format!(
            "(toUnixTimestamp64Milli(timestamp), uuid) > ({ms}, toUUID({id}))"
        ));
    }
    let ids = |expr: &str| {
        if input.with_ids {
            expr.to_owned()
        } else {
            "''".to_owned()
        }
    };
    let select = vec![
        ("uu".to_owned(), "uuid".to_owned()),
        ("id".to_owned(), "toString(uuid)".to_owned()),
        (
            "ms".to_owned(),
            "toInt64(toUnixTimestamp64Milli(timestamp))".to_owned(),
        ),
        ("event".to_owned(), "event".to_owned()),
        ("path".to_owned(), "path".to_owned()),
        ("country".to_owned(), "toString(country)".to_owned()),
        ("device_type".to_owned(), "device_type".to_owned()),
        ("referrer_domain".to_owned(), "referrer_domain".to_owned()),
        ("visitor_id".to_owned(), ids("anonymous_id")),
        (
            "person_id".to_owned(),
            ids(
                "if(person_id = toUUID('00000000-0000-0000-0000-000000000000'), '', toString(person_id))",
            ),
        ),
        ("user_id".to_owned(), ids("user_id")),
        ("account_id".to_owned(), ids("account_id")),
    ];
    let scan = scan_sql_all_events(
        &mut b,
        &scope,
        &Scan {
            select,
            events: &[],
            events_pointer: String::new(),
            filters: filters_at(&query.filters, "/filters"),
            from: Some(input.from),
            to: input.to,
            extra,
            joins: Vec::new(),
        },
    )?;
    Ok(b.finish_with(format!(
        "SELECT id, ms, event, path, country, device_type, referrer_domain, visitor_id, \
         person_id, user_id, account_id FROM ({scan}) ORDER BY ms DESC, uu DESC LIMIT {limit}"
    )))
}

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// Shapes live rows and the cursor to ask again with: that of the newest event, else the one
/// that was passed in. Ids are dropped unless `with_ids`.
#[must_use]
pub fn shape_live(
    rows: &[LiveSqlRow],
    with_ids: bool,
    after: Option<&str>,
) -> (Vec<LiveEvent>, Option<String>) {
    let events = rows
        .iter()
        .map(|r| LiveEvent {
            uuid: r.id.clone(),
            timestamp: jiff::Timestamp::from_millisecond(r.ms)
                .map(Timestamp::from)
                .unwrap_or_else(|_| Timestamp::from(jiff::Timestamp::UNIX_EPOCH)),
            event: r.event.clone(),
            path: r.path.clone(),
            country: r.country.clone(),
            device_type: r.device_type.clone(),
            referrer_domain: r.referrer_domain.clone(),
            visitor_id: if with_ids {
                non_empty(&r.visitor_id)
            } else {
                None
            },
            person_id: if with_ids {
                non_empty(&r.person_id)
            } else {
                None
            },
            user_id: if with_ids {
                non_empty(&r.user_id)
            } else {
                None
            },
            account_id: if with_ids {
                non_empty(&r.account_id)
            } else {
                None
            },
        })
        .collect();
    let cursor = rows
        .first()
        .map(|r| format!("{}:{}", r.ms, r.id))
        .or_else(|| after.map(str::to_owned));
    (events, cursor)
}
