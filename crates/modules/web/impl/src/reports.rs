//! The Overview and live reports (plan DT5 B1, B2, D12). Nothing here touches ClickHouse: every
//! number is a C3 query through [`QueryService`] with the caller's `Ctx`, so C3's authorization,
//! data classes and caching apply. The functions below build the C3 requests, run them for the
//! range and its comparison period, and shape the answers for the mockup's screen.
//!
//! What C3 gives and how the tiles use it (plan Review log, "DT5b start"):
//! - `web_stats` (day grain) gives visitors per day, sessions, pageviews and the top lists, but no
//!   range total of distinct visitors, so the Visitors tile is a `breakdown` of `unique(visitor)`
//!   over `$pageview` by `namespace` under the property filter (one row), which also says whether the count is an estimate;
//! - signups are `signup_completed` events (WEB-FR-43) of the property's whole **namespace**,
//!   counted by a day `trend`;
//! - the bot share is its own `web_stats` query with `include_bots`, so the other numbers keep
//!   bots out.
//!
//! Filters are the fields C3's web kinds filter by. `channel`, `path` and `entry_path` are not
//! among them yet: they answer `422 unsupported_filter` instead of being dropped.

use std::collections::BTreeMap;

use jiff::Span;
use jiff::civil::Date as CivilDate;
use jiff::tz::TimeZone;
use serde_json::Value;
use wrapt_analytics_api::{
    AdHocQuery, AdHocResult, AnalyticsError, BreakdownQuery, EventMatch, EventSelector, Filter,
    FilterOp, LiveQuery, MatchOp, MeasureKind, MetricUnit, QueryService, SeriesDef, SeriesMeasure,
    SessionsQuery, SpecDuration, TimeRange, TrendGrain, TrendQuery, WebStatsPoint, WebStatsQuery,
    WebTopList,
};
use wrapt_authz::Action;
use wrapt_core::{Ctx, Date, FieldError, Timestamp};
use wrapt_web_api::{
    ComparePeriod, ConsentShare, CountTile, GoalCount, Live, LiveTopPage, Overview, OverviewDay,
    OverviewTiles, PageRow, RateTile, ReportRange, VisitorShare, VisitorsEstimate, WebError,
};

use crate::goals;
use crate::service::{Prop, Service, unavailable};

/// The app backend's signup event (WEB-FR-43).
pub(crate) const SIGNUP_EVENT: &str = "signup_completed";
pub(crate) const PAGEVIEW: &str = "$pageview";
/// The breakdown field of a range total. Under the property filter it is constant, so the
/// breakdown has one row. (`property` itself would read better, but C3 fails a breakdown by it:
/// DT4 follow-up.)
const TOTAL_FIELD: &str = "namespace";
/// The most filters a report takes.
pub const MAX_FILTERS: usize = 10;
/// The longest custom range, in months.
const MAX_MONTHS: i64 = 25;
/// Rows in the Channels, Top pages, Countries and consent panels.
const TOP_ROWS: u32 = 10;
/// The live events returned at once.
const LIVE_EVENTS: u32 = 50;

/// The filter fields C3's web kinds accept.
const FILTER_FIELDS: [&str; 8] = [
    "country",
    "device_type",
    "browser",
    "os",
    "referrer_domain",
    "utm_source",
    "utm_medium",
    "utm_campaign",
];
/// Fields the Overview request knows but C3 cannot filter web reports by yet.
const UNSUPPORTED_FIELDS: [&str; 3] = ["channel", "path", "entry_path"];

/// The query string of the Overview, before validation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverviewRequest {
    /// `7d`, `30d` or `90d`.
    pub range: Option<String>,
    /// First day of a custom range.
    pub from: Option<String>,
    /// Last day of a custom range.
    pub to: Option<String>,
    /// `previous` (default) or `none`.
    pub compare: Option<String>,
    /// Repeated `{field}:{op}:{value}` items.
    pub filters: Vec<String>,
}

impl OverviewRequest {
    /// Reads the raw query string: `filter` may repeat, values are URL-decoded.
    ///
    /// # Errors
    /// An unknown parameter or one given twice (`422` at `/{name}`).
    pub fn from_query(query: &str) -> Result<Self, WebError> {
        let mut out = Self::default();
        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            let value = value.into_owned();
            let slot = match name.as_ref() {
                "filter" => {
                    out.filters.push(value);
                    continue;
                }
                "range" => &mut out.range,
                "from" => &mut out.from,
                "to" => &mut out.to,
                "compare" => &mut out.compare,
                other => {
                    return Err(bad(
                        &format!("/{other}"),
                        "unknown_parameter",
                        "unknown query parameter",
                    ));
                }
            };
            if slot.replace(value).is_some() {
                return Err(bad(
                    &format!("/{name}"),
                    "duplicate_parameter",
                    "give this parameter once",
                ));
            }
        }
        Ok(out)
    }
}

fn bad(pointer: &str, code: &str, message: &str) -> WebError {
    WebError::Validation(vec![FieldError::new(pointer, code, message)])
}

/// A validated Overview request.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plan {
    pub(crate) range: ReportRange,
    pub(crate) compare: Option<ComparePeriod>,
    pub(crate) filters: Vec<Filter>,
    pub(crate) raw_filters: Vec<String>,
}

/// Validates a request against `today` (in the property's time zone).
pub(crate) fn plan(req: &OverviewRequest, today: CivilDate) -> Result<Plan, WebError> {
    let range = resolve_range(
        req.range.as_deref(),
        req.from.as_deref(),
        req.to.as_deref(),
        today,
    )?;
    let compare = match req.compare.as_deref() {
        None | Some("previous") => Some(previous_period(&range)?),
        Some("none") => None,
        Some(_) => {
            return Err(bad(
                "/compare",
                "invalid_value",
                "`compare` is `previous` or `none`",
            ));
        }
    };
    let filters = parse_filters(&req.filters)?;
    Ok(Plan {
        range,
        compare,
        filters,
        raw_filters: req.filters.clone(),
    })
}

pub(crate) fn civil(d: Date) -> CivilDate {
    d.as_jiff()
}

fn date(d: CivilDate) -> Result<Date, WebError> {
    Date::from_jiff(d).map_err(unavailable)
}

fn day_count(from: CivilDate, to: CivilDate) -> u32 {
    u32::try_from(to.since(from).map_or(0, |s| s.get_days()) + 1).unwrap_or(0)
}

/// `range=7d|30d|90d` (default `30d`) ending today, or `from`/`to` inclusive days.
pub(crate) fn resolve_range(
    range: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    today: CivilDate,
) -> Result<ReportRange, WebError> {
    let days: i64 = match (range, from, to) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(bad(
                "/range",
                "conflicting_range",
                "give `range`, or `from` and `to`, not both",
            ));
        }
        (None, Some(from), Some(to)) => return custom_range(from, to, today),
        (None, Some(_), None) => {
            return Err(bad("/to", "required", "`from` needs `to`"));
        }
        (None, None, Some(_)) => {
            return Err(bad("/from", "required", "`to` needs `from`"));
        }
        (None, None, None) => 30,
        (Some("7d"), None, None) => 7,
        (Some("30d"), None, None) => 30,
        (Some("90d"), None, None) => 90,
        (Some(_), None, None) => {
            return Err(bad("/range", "invalid_value", "`range` is 7d, 30d or 90d"));
        }
    };
    let start = today
        .checked_sub(Span::new().days(days - 1))
        .map_err(unavailable)?;
    Ok(ReportRange {
        from: date(start)?,
        to: date(today)?,
        days: u32::try_from(days).unwrap_or(30),
    })
}

fn custom_range(from: &str, to: &str, today: CivilDate) -> Result<ReportRange, WebError> {
    let parse = |text: &str, pointer: &str| {
        text.parse::<Date>()
            .map_err(|_| bad(pointer, "invalid_value", "a day is YYYY-MM-DD"))
    };
    let (f, t) = (parse(from, "/from")?, parse(to, "/to")?);
    let (fc, tc) = (civil(f), civil(t));
    if tc > today {
        return Err(bad("/to", "in_future", "`to` is today or earlier"));
    }
    if fc > tc {
        return Err(bad("/from", "after_to", "`from` is not after `to`"));
    }
    let limit = fc
        .checked_add(Span::new().months(MAX_MONTHS))
        .map_err(unavailable)?;
    if tc >= limit {
        return Err(bad(
            "/to",
            "range_too_long",
            "a custom range is at most 25 months",
        ));
    }
    Ok(ReportRange {
        from: f,
        to: t,
        days: day_count(fc, tc),
    })
}

/// The period of the same length just before `range`.
pub(crate) fn previous_period(range: &ReportRange) -> Result<ComparePeriod, WebError> {
    let days = i64::from(range.days);
    let to = civil(range.from).yesterday().map_err(unavailable)?;
    let from = civil(range.from)
        .checked_sub(Span::new().days(days))
        .map_err(unavailable)?;
    Ok(ComparePeriod {
        from: date(from)?,
        to: date(to)?,
    })
}

/// `{field}:{op}:{value}` items. `in` and `not_in` values are comma-separated; `is_set` and
/// `is_not_set` take no value.
pub(crate) fn parse_filters(items: &[String]) -> Result<Vec<Filter>, WebError> {
    if items.len() > MAX_FILTERS {
        return Err(bad("/filter", "too_many", "at most 10 filters"));
    }
    let mut unsupported = Vec::new();
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let pointer = format!("/filter/{i}");
        let mut parts = item.splitn(3, ':');
        let field = parts.next().unwrap_or_default();
        let (Some(op), value) = (parts.next(), parts.next()) else {
            return Err(bad(
                &pointer,
                "invalid_filter",
                "a filter is field:op:value",
            ));
        };
        if UNSUPPORTED_FIELDS.contains(&field) {
            unsupported.push(FieldError::new(
                format!("{pointer}/field"),
                "unsupported_filter",
                format!(
                    "the query layer does not filter web reports by `{field}` yet; \
                     the report is not filtered silently"
                ),
            ));
            continue;
        }
        if !FILTER_FIELDS.contains(&field) {
            return Err(bad(
                &format!("{pointer}/field"),
                "unknown_filter_field",
                "filter by country, device_type, browser, os, referrer_domain, utm_source, \
                 utm_medium or utm_campaign",
            ));
        }
        let op: FilterOp = serde_json::from_value(Value::String(op.to_owned())).map_err(|_| {
            bad(
                &format!("{pointer}/op"),
                "invalid_op",
                "an operator of the query layer, for example eq, neq, in, contains",
            )
        })?;
        let value = match (op, value) {
            (FilterOp::IsSet | FilterOp::IsNotSet, None) => None,
            (FilterOp::IsSet | FilterOp::IsNotSet, Some(_)) => {
                return Err(bad(
                    &format!("{pointer}/value"),
                    "unexpected_field",
                    "this operator takes no value",
                ));
            }
            (_, None) => {
                return Err(bad(
                    &format!("{pointer}/value"),
                    "required",
                    "this operator needs a value",
                ));
            }
            (FilterOp::In | FilterOp::NotIn, Some(v)) => Some(Value::Array(
                v.split(',').map(|s| Value::String(s.to_owned())).collect(),
            )),
            (_, Some(v)) => Some(Value::String(v.to_owned())),
        };
        out.push(Filter {
            field: field.to_owned(),
            op,
            value,
        });
    }
    if unsupported.is_empty() {
        Ok(out)
    } else {
        Err(WebError::UnsupportedFilter(unsupported))
    }
}

/// UTC bounds of the days `from..=to` in `tz`: midnight of `from`, exclusive midnight after `to`.
pub(crate) fn bounds(
    tz: &TimeZone,
    from: CivilDate,
    to: CivilDate,
) -> Result<(Timestamp, Timestamp), WebError> {
    let start = from.to_zoned(tz.clone()).map_err(unavailable)?;
    let end = to
        .tomorrow()
        .map_err(unavailable)?
        .to_zoned(tz.clone())
        .map_err(unavailable)?;
    Ok((
        Timestamp::from_jiff(start.timestamp()),
        Timestamp::from_jiff(end.timestamp()),
    ))
}

pub(crate) fn query_error(error: AnalyticsError) -> WebError {
    match error {
        AnalyticsError::Forbidden => WebError::Forbidden,
        AnalyticsError::NotFound => WebError::NotFound,
        AnalyticsError::Disabled => WebError::AnalyticsUnavailable,
        other => WebError::Query(other),
    }
}

pub(crate) fn wrong_kind(kind: &str) -> WebError {
    tracing::error!(
        kind,
        "the query layer answered with another kind than asked"
    );
    WebError::Internal
}

/// What one report query is scoped to.
pub(crate) struct Scope<'a> {
    pub(crate) prop: &'a Prop,
    /// The caller's filters.
    pub(crate) filters: &'a [Filter],
}

impl Scope<'_> {
    pub(crate) fn property_filter(&self) -> Filter {
        Filter {
            field: "property".to_owned(),
            op: FilterOp::Eq,
            value: Some(Value::String(self.prop.slug.clone())),
        }
    }

    /// The property plus the caller's filters.
    pub(crate) fn property_filters(&self) -> Vec<Filter> {
        let mut all = vec![self.property_filter()];
        all.extend(self.filters.iter().cloned());
        all
    }
}

pub(crate) fn between((from, to): (Timestamp, Timestamp)) -> TimeRange {
    TimeRange::Between { from, to }
}

fn pageviews(unit_filter: Vec<Filter>) -> SeriesDef {
    SeriesDef {
        id: "A".to_owned(),
        event: EventSelector::Name(PAGEVIEW.to_owned()),
        measure: SeriesMeasure {
            kind: MeasureKind::Unique,
            unit: Some(MetricUnit::Visitor),
            property: None,
        },
        filters: unit_filter,
    }
}

fn web_stats_query(
    sc: &Scope<'_>,
    range: (Timestamp, Timestamp),
    dimensions: &[&str],
    top: u32,
    include_bots: bool,
) -> AdHocQuery {
    AdHocQuery::WebStats(WebStatsQuery {
        range: between(range),
        grain: Some(TrendGrain::Day),
        timezone: Some(sc.prop.timezone.clone()),
        dimensions: Some(dimensions.iter().map(|d| (*d).to_owned()).collect()),
        top: Some(top),
        filters: sc.property_filters(),
        include_internal: false,
        include_bots,
        explain: false,
        namespace: None,
    })
}

/// Distinct visitors over the whole range, one row for the property.
fn visitors_query(sc: &Scope<'_>, range: (Timestamp, Timestamp)) -> AdHocQuery {
    AdHocQuery::Breakdown(BreakdownQuery {
        measure: pageviews(Vec::new()),
        fields: vec![TOTAL_FIELD.to_owned()],
        range: between(range),
        limit: Some(5),
        timezone: Some(sc.prop.timezone.clone()),
        filters: sc.property_filters(),
        include_internal: false,
        environment: None,
        explain: false,
        namespace: None,
    })
}

/// `signup_completed` per day in the property's namespace.
pub(crate) fn signups_query(sc: &Scope<'_>, range: (Timestamp, Timestamp)) -> AdHocQuery {
    AdHocQuery::Trend(TrendQuery {
        series: vec![SeriesDef {
            id: "A".to_owned(),
            event: EventSelector::Name(SIGNUP_EVENT.to_owned()),
            measure: SeriesMeasure {
                kind: MeasureKind::Count,
                unit: None,
                property: None,
            },
            filters: Vec::new(),
        }],
        formula: None,
        range: between(range),
        grain: TrendGrain::Day,
        breakdown: Vec::new(),
        compare: None,
        timezone: Some(sc.prop.timezone.clone()),
        filters: sc.filters.to_vec(),
        include_internal: false,
        environment: None,
        explain: false,
        namespace: Some(sc.prop.namespace.clone()),
    })
}

pub(crate) async fn ask(
    q: &dyn QueryService,
    cx: &Ctx,
    query: AdHocQuery,
) -> Result<AdHocResult, WebError> {
    q.query(cx, query).await.map_err(query_error)
}

/// Everything one period contributes.
struct PeriodData {
    points: Vec<WebStatsPoint>,
    top: Vec<WebTopList>,
    freshness: Timestamp,
    visitors: u64,
    estimate: bool,
    cookieless_share: Option<f64>,
    /// Signups by reporting day.
    signups: BTreeMap<CivilDate, u64>,
}

impl PeriodData {
    fn sessions(&self) -> u64 {
        self.points.iter().map(|p| p.sessions).sum()
    }

    fn pageviews(&self) -> u64 {
        self.points.iter().map(|p| p.pageviews).sum()
    }

    fn signup_total(&self) -> u64 {
        self.signups.values().sum()
    }
}

/// A count out of a series value or a breakdown value.
pub(crate) fn count(value: Option<f64>) -> u64 {
    value.map_or(0, |v| {
        if v.is_finite() && v > 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let n = v.round() as u64;
            n
        } else {
            0
        }
    })
}

async fn run_period(
    q: &dyn QueryService,
    cx: &Ctx,
    sc: &Scope<'_>,
    tz: &TimeZone,
    range: (Timestamp, Timestamp),
    full: bool,
) -> Result<PeriodData, WebError> {
    let (dims, top): (&[&str], u32) = if full {
        (
            &["channel", "page", "country", "consent_analytics"],
            TOP_ROWS,
        )
    } else {
        (&["channel"], 1)
    };
    let (stats, visitors, signups) = tokio::join!(
        ask(q, cx, web_stats_query(sc, range, dims, top, false)),
        ask(q, cx, visitors_query(sc, range)),
        ask(q, cx, signups_query(sc, range)),
    );
    let AdHocResult::WebStats {
        series: points,
        top,
        meta,
    } = stats?
    else {
        return Err(wrong_kind("web_stats"));
    };
    let AdHocResult::Breakdown { rows, meta: vmeta } = visitors? else {
        return Err(wrong_kind("breakdown"));
    };
    let AdHocResult::Trend { series, .. } = signups? else {
        return Err(wrong_kind("trend"));
    };
    let mut by_day = BTreeMap::new();
    for point in series.iter().flat_map(|s| &s.points) {
        let day = point.t.as_jiff().to_zoned(tz.clone()).date();
        *by_day.entry(day).or_insert(0) += count(point.value);
    }
    Ok(PeriodData {
        points,
        top,
        freshness: meta.freshness,
        visitors: rows.iter().map(|r| count(r.value)).sum(),
        estimate: vmeta.estimate,
        cookieless_share: vmeta.cookieless_share,
        signups: by_day,
    })
}

fn tz_of(prop: &Prop) -> Result<TimeZone, WebError> {
    TimeZone::get(&prop.timezone).map_err(unavailable)
}

fn rate(signups: u64, visitors: u64) -> Option<f64> {
    (visitors > 0).then(|| signups as f64 / visitors as f64)
}

fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64).min(1.0)
    }
}

fn list<'a>(top: &'a [WebTopList], dimension: &str) -> &'a [wrapt_analytics_api::WebStatsRow] {
    top.iter()
        .find(|l| l.dimension == dimension)
        .map_or(&[], |l| l.rows.as_slice())
}

/// Bot sessions over all sessions, from its own query that includes bots.
async fn bot_share(
    q: &dyn QueryService,
    cx: &Ctx,
    sc: &Scope<'_>,
    range: (Timestamp, Timestamp),
) -> Result<Option<f64>, WebError> {
    let AdHocResult::WebStats { top, .. } =
        ask(q, cx, web_stats_query(sc, range, &["is_bot"], 2, true)).await?
    else {
        return Err(wrong_kind("web_stats"));
    };
    let rows = list(&top, "is_bot");
    let all: u64 = rows.iter().map(|r| r.sessions).sum();
    let bots: u64 = rows
        .iter()
        .filter(|r| r.value == "bot")
        .map(|r| r.sessions)
        .sum();
    Ok((all > 0).then(|| bots as f64 / all as f64))
}

/// The Overview for one property.
pub(crate) async fn overview(
    q: &dyn QueryService,
    cx: &Ctx,
    prop: &Prop,
    plan: &Plan,
) -> Result<Overview, WebError> {
    let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
    let sc = Scope {
        prop,
        filters: &plan.filters,
    };
    let now = bounds(&tz, civil(plan.range.from), civil(plan.range.to))?;
    let before = match plan.compare {
        Some(c) => Some(bounds(&tz, civil(c.from), civil(c.to))?),
        None => None,
    };
    let previous = async {
        match before {
            Some(range) => run_period(q, cx, &sc, &tz, range, false).await.map(Some),
            None => Ok(None),
        }
    };
    let (current, previous, bots) = tokio::join!(
        run_period(q, cx, &sc, &tz, now, true),
        previous,
        bot_share(q, cx, &sc, now),
    );
    let (current, previous, bot_share) = (current?, previous?, bots?);

    let total_views = current.pageviews();
    let first = civil(plan.range.from);
    let mut visitors_by_day: BTreeMap<CivilDate, u64> = BTreeMap::new();
    for p in &current.points {
        let day = p.t.as_jiff().to_zoned(tz.clone()).date();
        visitors_by_day.insert(day, p.visitors);
    }
    let mut series = Vec::new();
    for offset in 0..i64::from(plan.range.days) {
        let day = first
            .checked_add(Span::new().days(offset))
            .map_err(unavailable)?;
        series.push(OverviewDay {
            day: date(day)?,
            visitors: visitors_by_day.get(&day).copied().unwrap_or(0),
            signups: current.signups.get(&day).copied().unwrap_or(0),
        });
    }

    let sessions_total = current.sessions();
    let consent_rows = list(&current.top, "consent_analytics");
    let consent_all: u64 = consent_rows.iter().map(|r| r.sessions).sum();
    let signups = current.signup_total();
    let prev_visitors = previous.as_ref().map(|p| p.visitors);
    let prev_signups = previous.as_ref().map(PeriodData::signup_total);
    let has_data = total_views > 0
        || sessions_total > 0
        || signups > 0
        || previous
            .as_ref()
            .is_some_and(|p| p.pageviews() > 0 || p.sessions() > 0 || p.signup_total() > 0);

    Ok(Overview {
        property: prop.slug.clone(),
        has_data,
        range: plan.range,
        compare: plan.compare,
        filters: plan.raw_filters.clone(),
        tiles: OverviewTiles {
            visitors: CountTile {
                value: current.visitors,
                previous: prev_visitors,
            },
            sessions: CountTile {
                value: sessions_total,
                previous: previous.as_ref().map(PeriodData::sessions),
            },
            signups: CountTile {
                value: signups,
                previous: prev_signups,
            },
            signup_rate: RateTile {
                value: rate(signups, current.visitors),
                previous: previous
                    .as_ref()
                    .and_then(|p| rate(p.signup_total(), p.visitors)),
            },
            visitors_estimate: VisitorsEstimate {
                estimate: current.estimate,
                cookieless_share: current.cookieless_share,
            },
        },
        series,
        channels: list(&current.top, "channel")
            .iter()
            .map(|r| VisitorShare {
                value: r.value.clone(),
                visitors: r.visitors,
                share: share(r.visitors, current.visitors),
            })
            .collect(),
        pages: list(&current.top, "page")
            .iter()
            .map(|r| PageRow {
                path: r.value.clone(),
                pageviews: r.pageviews,
                share: share(r.pageviews, total_views),
                bounce_rate: r.bounce_rate,
            })
            .collect(),
        countries: list(&current.top, "country")
            .iter()
            .map(|r| VisitorShare {
                value: r.value.clone(),
                visitors: r.visitors,
                share: share(r.visitors, current.visitors),
            })
            .collect(),
        consent_mix: consent_rows
            .iter()
            .map(|r| ConsentShare {
                state: r.value.clone(),
                sessions: r.sessions,
                share: share(r.sessions, consent_all),
            })
            .collect(),
        bot_share,
        freshness: current.freshness,
    })
}

/// The Overview of a property when no analytics store is configured: nothing happened, over the
/// requested range, so the screen keeps its empty state.
fn empty_overview(cx: &Ctx, prop: &Prop, plan: &Plan) -> Result<Overview, WebError> {
    let first = civil(plan.range.from);
    let mut series = Vec::new();
    for offset in 0..i64::from(plan.range.days) {
        let day = first
            .checked_add(Span::new().days(offset))
            .map_err(unavailable)?;
        series.push(OverviewDay {
            day: date(day)?,
            visitors: 0,
            signups: 0,
        });
    }
    let zero = |has_previous: bool| CountTile {
        value: 0,
        previous: has_previous.then_some(0),
    };
    let compared = plan.compare.is_some();
    Ok(Overview {
        property: prop.slug.clone(),
        has_data: false,
        range: plan.range,
        compare: plan.compare,
        filters: plan.raw_filters.clone(),
        tiles: OverviewTiles {
            visitors: zero(compared),
            sessions: zero(compared),
            signups: zero(compared),
            signup_rate: RateTile {
                value: None,
                previous: None,
            },
            visitors_estimate: VisitorsEstimate {
                estimate: false,
                cookieless_share: None,
            },
        },
        series,
        channels: Vec::new(),
        pages: Vec::new(),
        countries: Vec::new(),
        consent_mix: Vec::new(),
        bot_share: None,
        freshness: cx.now(),
    })
}

// -- live -------------------------------------------------------------------------------------

fn last_five_minutes() -> Result<TimeRange, WebError> {
    let last: SpecDuration = "5m".parse().map_err(unavailable)?;
    Ok(TimeRange::Last { last })
}

/// The most event names one C3 selector takes.
const MAX_SELECTOR_EVENTS: usize = 100;

/// A valid C3 event name (`^[a-z_$][a-z0-9_.]{0,63}$`).
fn valid_event_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_' || c == '$')
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
}

/// The events "on the site now" counts: `$pageview` and every event seen in the last 7 days, the
/// most frequent first when there are more than a selector takes. The flag says some were left
/// out.
pub(crate) fn live_event_names(seen: &[wrapt_analytics_api::SeenEvent]) -> (Vec<String>, bool) {
    let mut ranked: Vec<&wrapt_analytics_api::SeenEvent> = seen
        .iter()
        .filter(|e| e.event != PAGEVIEW && valid_event_name(&e.event))
        .collect();
    ranked.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.event.cmp(&b.event)));
    let left_out = ranked.len() + 1 > MAX_SELECTOR_EVENTS;
    let mut names = vec![PAGEVIEW.to_owned()];
    names.extend(
        ranked
            .into_iter()
            .take(MAX_SELECTOR_EVENTS - 1)
            .map(|e| e.event.clone()),
    );
    (names, left_out)
}

/// Distinct visitors with one of `events` (`$pageview` only for the top page).
fn live_breakdown(
    sc: &Scope<'_>,
    events: EventSelector,
    field: &str,
    limit: u32,
) -> Result<AdHocQuery, WebError> {
    let mut measure = pageviews(Vec::new());
    measure.event = events;
    Ok(AdHocQuery::Breakdown(BreakdownQuery {
        measure,
        fields: vec![field.to_owned()],
        range: last_five_minutes()?,
        limit: Some(limit),
        timezone: Some(sc.prop.timezone.clone()),
        filters: vec![sc.property_filter()],
        include_internal: false,
        environment: None,
        explain: false,
        namespace: None,
    }))
}

/// On the site now, its top page and the newest events.
pub(crate) async fn live(
    q: &dyn QueryService,
    cx: &Ctx,
    prop: &Prop,
    after: Option<String>,
    names: Vec<String>,
) -> Result<Live, WebError> {
    let sc = Scope { prop, filters: &[] };
    let any_event = EventSelector::List(names);
    let pageview = EventSelector::Name(PAGEVIEW.to_owned());
    let events = AdHocQuery::Live(LiveQuery {
        after,
        limit: Some(LIVE_EVENTS),
        filters: vec![sc.property_filter()],
        include_internal: false,
        environment: None,
        explain: false,
        namespace: None,
    });
    let (now, top, events) = tokio::join!(
        ask(q, cx, live_breakdown(&sc, any_event, TOTAL_FIELD, 5)?),
        ask(q, cx, live_breakdown(&sc, pageview, "path", 1)?),
        ask(q, cx, events),
    );
    let AdHocResult::Breakdown { rows, .. } = now? else {
        return Err(wrong_kind("breakdown"));
    };
    let AdHocResult::Breakdown { rows: top_rows, .. } = top? else {
        return Err(wrong_kind("breakdown"));
    };
    let AdHocResult::Live {
        events,
        cursor,
        meta,
    } = events?
    else {
        return Err(wrong_kind("live"));
    };
    let top_page = top_rows.first().and_then(|row| {
        let visitors = count(row.value);
        let path = row.values.get("path")?.clone();
        (visitors > 0).then_some(LiveTopPage { path, visitors })
    });
    Ok(Live {
        property: prop.slug.clone(),
        now: rows.iter().map(|r| count(r.value)).sum(),
        top_page,
        events,
        cursor,
        freshness: meta.freshness,
    })
}

// -- goals ------------------------------------------------------------------------------------

fn match_op(op: MatchOp) -> FilterOp {
    match op {
        MatchOp::Eq => FilterOp::Eq,
        MatchOp::Neq => FilterOp::Neq,
        MatchOp::Contains => FilterOp::Contains,
        MatchOp::NotContains => FilterOp::NotContains,
        MatchOp::StartsWith => FilterOp::StartsWith,
    }
}

/// A goal's event match as a trend series of event counts. `starts_with` stays `starts_with`:
/// a prefix goal is never answered as an exact path.
fn goal_trend(sc: &Scope<'_>, matches: &EventMatch, range: (Timestamp, Timestamp)) -> AdHocQuery {
    match_trend(sc, matches, between(range))
}

/// The same trend over any range (the Events tab counts virtual events over the last 7 days).
pub(crate) fn match_trend(sc: &Scope<'_>, matches: &EventMatch, range: TimeRange) -> AdHocQuery {
    let mut filters = vec![sc.property_filter()];
    let series_filters = matches
        .filters
        .iter()
        .map(|f| Filter {
            field: f.field.clone(),
            op: match_op(f.op),
            value: Some(Value::String(f.value.clone())),
        })
        .collect();
    filters.extend(sc.filters.iter().cloned());
    AdHocQuery::Trend(TrendQuery {
        series: vec![SeriesDef {
            id: "A".to_owned(),
            event: EventSelector::Name(matches.event.clone()),
            measure: SeriesMeasure {
                kind: MeasureKind::Count,
                unit: None,
                property: None,
            },
            filters: series_filters,
        }],
        formula: None,
        range,
        grain: TrendGrain::Day,
        breakdown: Vec::new(),
        compare: None,
        timezone: Some(sc.prop.timezone.clone()),
        filters,
        include_internal: false,
        environment: None,
        explain: false,
        namespace: None,
    })
}

pub(crate) fn goal_sessions_query(sc: &Scope<'_>, range: (Timestamp, Timestamp)) -> AdHocQuery {
    AdHocQuery::Sessions(SessionsQuery {
        range: between(range),
        dimension: "goals".to_owned(),
        limit: Some(1000),
        filters: sc.property_filters(),
        include_internal: false,
        include_bots: false,
        explain: false,
        namespace: None,
    })
}

impl Service {
    /// The Overview of a property (members and `web:read`).
    ///
    /// # Errors
    /// Disabled, not found, an invalid request, an unsupported filter, or a failed query.
    pub async fn overview(
        &self,
        cx: &Ctx,
        property: &str,
        request: OverviewRequest,
    ) -> Result<Overview, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
        let today = cx.now().as_jiff().to_zoned(tz).date();
        let plan = plan(&request, today)?;
        if !self.deps.catalog_reads.store_configured() {
            // No analytics store means no data, not a failure (the analytics module's rule).
            return empty_overview(cx, &prop, &plan);
        }
        let mut report = overview(self.deps.query.as_ref(), cx, &prop, &plan).await?;
        if !report.has_data {
            // A quiet range is not a missing tracker: has data means the property ever got an
            // event, whatever the range (WEB-FR-27).
            report.has_data = self
                .ever_had_events(cx, &prop, &tz_of(&prop)?, today)
                .await?;
        }
        Ok(report)
    }

    /// Whether the property received an event in the last 7 days (the seen events) or in the 25
    /// months of retention (a C3 count of its pageviews and signups).
    pub(crate) async fn ever_had_events(
        &self,
        cx: &Ctx,
        prop: &Prop,
        tz: &TimeZone,
        today: CivilDate,
    ) -> Result<bool, WebError> {
        let seen = self
            .deps
            .catalog_reads
            .seen_events(cx, &prop.slug)
            .await
            .map_err(query_error)?;
        if !seen.is_empty() {
            return Ok(true);
        }
        let from = today
            .checked_sub(Span::new().months(MAX_MONTHS))
            .map_err(unavailable)?;
        let sc = Scope { prop, filters: &[] };
        let mut measure = pageviews(Vec::new());
        measure.event = EventSelector::List(vec![PAGEVIEW.to_owned(), SIGNUP_EVENT.to_owned()]);
        measure.measure.kind = MeasureKind::Count;
        measure.measure.unit = None;
        let query = AdHocQuery::Breakdown(BreakdownQuery {
            measure,
            fields: vec![TOTAL_FIELD.to_owned()],
            range: between(bounds(tz, from, today)?),
            limit: Some(1),
            timezone: Some(prop.timezone.clone()),
            filters: vec![sc.property_filter()],
            include_internal: false,
            environment: None,
            explain: false,
            namespace: None,
        });
        let AdHocResult::Breakdown { rows, .. } = ask(self.deps.query.as_ref(), cx, query).await?
        else {
            return Err(wrong_kind("breakdown"));
        };
        Ok(rows.iter().any(|r| count(r.value) > 0))
    }

    /// On the site now, its top page and the latest events of a property.
    ///
    /// # Errors
    /// Disabled, not found or a failed query.
    pub async fn live(
        &self,
        cx: &Ctx,
        property: &str,
        after: Option<String>,
    ) -> Result<Live, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        if !self.deps.catalog_reads.store_configured() {
            return Ok(Live {
                property: prop.slug,
                now: 0,
                top_page: None,
                events: Vec::new(),
                cursor: after,
                freshness: cx.now(),
            });
        }
        let seen = self
            .deps
            .catalog_reads
            .seen_events(cx, &prop.slug)
            .await
            .map_err(query_error)?;
        let (names, left_out) = live_event_names(&seen);
        if left_out {
            tracing::warn!(
                property = %prop.slug,
                counted = names.len(),
                "on the site now counts the most frequent events only"
            );
        }
        live(self.deps.query.as_ref(), cx, &prop, after, names).await
    }

    /// Sessions that reached each goal in the range (days in the property's time zone).
    ///
    /// # Errors
    /// Disabled, not found, an invalid range or a failed query.
    pub async fn goal_counts(
        &self,
        cx: &Ctx,
        property: &str,
        range: ReportRange,
    ) -> Result<Vec<GoalCount>, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
        let b = bounds(&tz, civil(range.from), civil(range.to))?;
        let sc = Scope {
            prop: &prop,
            filters: &[],
        };
        let AdHocResult::Sessions { rows, .. } =
            ask(self.deps.query.as_ref(), cx, goal_sessions_query(&sc, b)).await?
        else {
            return Err(wrong_kind("sessions"));
        };
        Ok(rows
            .into_iter()
            .map(|r| GoalCount {
                goal: r.value,
                sessions: r.sessions,
            })
            .collect())
    }

    /// Events that match a goal's definition in the range, through a C3 trend over the goal's
    /// resolved event match (a `/docs/*` goal uses `starts_with`).
    ///
    /// # Errors
    /// Disabled, not found, an invalid range or a failed query.
    pub async fn goal_event_count(
        &self,
        cx: &Ctx,
        property: &str,
        goal: &str,
        range: ReportRange,
    ) -> Result<u64, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        let (_, goal) = goals::load_one(&mut tx, prop.id, goal).await?;
        drop(tx);
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;
        let b = bounds(&tz, civil(range.from), civil(range.to))?;
        let sc = Scope {
            prop: &prop,
            filters: &[],
        };
        let AdHocResult::Trend { series, .. } = ask(
            self.deps.query.as_ref(),
            cx,
            goal_trend(&sc, &goal.matches, b),
        )
        .await?
        else {
            return Err(wrong_kind("trend"));
        };
        Ok(series
            .iter()
            .flat_map(|s| &s.points)
            .map(|p| count(p.value))
            .sum())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use wrapt_analytics_api::{
        BreakdownRow, CompiledUnitValues, DataThrough, EvaluateRequest, EvaluateResult,
        ExposureSource, ExposureWindow, MatchFilter, MetricQueryRequest, MetricQueryResponse,
        MetricRef, Point, QueryMeta, Series, UnitType, WebStatsRow,
    };
    use wrapt_core::time::SystemClock;

    use super::*;

    fn day(text: &str) -> CivilDate {
        text.parse().unwrap()
    }

    fn range(
        range: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
    ) -> Result<ReportRange, WebError> {
        resolve_range(range, from, to, day("2026-10-28"))
    }

    fn pointers(error: &WebError) -> Vec<String> {
        match error {
            WebError::Validation(e) | WebError::UnsupportedFilter(e) => {
                e.iter().map(|f| f.pointer.clone()).collect()
            }
            other => panic!("not a validation error: {other:?}"),
        }
    }

    #[test]
    fn ranges_end_today_and_default_to_thirty_days() {
        let r = range(None, None, None).unwrap();
        assert_eq!(
            (r.from.to_string(), r.to.to_string(), r.days),
            ("2026-09-29".into(), "2026-10-28".into(), 30)
        );
        let r = range(Some("7d"), None, None).unwrap();
        assert_eq!((r.from.to_string(), r.days), ("2026-10-22".into(), 7));
        let r = range(Some("90d"), None, None).unwrap();
        assert_eq!((r.from.to_string(), r.days), ("2026-07-31".into(), 90));
    }

    #[test]
    fn custom_ranges_are_inclusive_days_and_checked() {
        let r = range(None, Some("2026-10-01"), Some("2026-10-28")).unwrap();
        assert_eq!(r.days, 28);
        let one = range(None, Some("2026-10-28"), Some("2026-10-28")).unwrap();
        assert_eq!(one.days, 1);
        // 25 months: the last allowed `to` is the day before from + 25 months.
        assert!(range(None, Some("2024-09-29"), Some("2026-10-28")).is_ok());
        let long = range(None, Some("2024-09-28"), Some("2026-10-28")).unwrap_err();
        assert_eq!(pointers(&long), ["/to"]);
        let future = range(None, Some("2026-10-01"), Some("2026-10-29")).unwrap_err();
        assert_eq!(pointers(&future), ["/to"]);
        let backwards = range(None, Some("2026-10-10"), Some("2026-10-09")).unwrap_err();
        assert_eq!(pointers(&backwards), ["/from"]);
        let junk = range(None, Some("yesterday"), Some("2026-10-09")).unwrap_err();
        assert_eq!(pointers(&junk), ["/from"]);
    }

    #[test]
    fn invalid_combinations_are_refused() {
        for (r, f, t, at) in [
            (Some("7d"), Some("2026-10-01"), Some("2026-10-02"), "/range"),
            (Some("7d"), None, Some("2026-10-02"), "/range"),
            (None, Some("2026-10-01"), None, "/to"),
            (None, None, Some("2026-10-01"), "/from"),
            (Some("14d"), None, None, "/range"),
        ] {
            assert_eq!(
                pointers(&range(r, f, t).unwrap_err()),
                [at],
                "{r:?} {f:?} {t:?}"
            );
        }
    }

    #[test]
    fn the_previous_period_is_the_same_length_just_before() {
        let r = range(Some("7d"), None, None).unwrap();
        let p = previous_period(&r).unwrap();
        assert_eq!(
            (p.from.to_string(), p.to.to_string()),
            ("2026-10-15".into(), "2026-10-21".into())
        );
    }

    #[test]
    fn filters_parse_into_c3_filters() {
        let items = [
            "country:eq:DE".to_owned(),
            "utm_source:in:a,b".to_owned(),
            "referrer_domain:eq:news.example:8080".to_owned(),
            "browser:is_set".to_owned(),
        ];
        let f = parse_filters(&items).unwrap();
        assert_eq!(f[0].op, FilterOp::Eq);
        assert_eq!(f[0].value, Some(Value::String("DE".into())));
        assert_eq!(f[1].value, Some(serde_json::json!(["a", "b"])));
        assert_eq!(f[2].value, Some(Value::String("news.example:8080".into())));
        assert_eq!(f[3].value, None);
    }

    #[test]
    fn channel_path_and_entry_path_are_unsupported_not_dropped() {
        for field in ["channel", "path", "entry_path"] {
            let e = parse_filters(&[format!("{field}:eq:x")]).unwrap_err();
            assert!(
                matches!(e, WebError::UnsupportedFilter(_)),
                "{field}: {e:?}"
            );
            assert_eq!(pointers(&e), ["/filter/0/field"]);
        }
        let e = parse_filters(&["bogus:eq:x".to_owned()]).unwrap_err();
        assert!(matches!(e, WebError::Validation(_)));
        let e = parse_filters(&["country:wat:x".to_owned()]).unwrap_err();
        assert_eq!(pointers(&e), ["/filter/0/op"]);
        let many: Vec<String> = (0..11).map(|_| "country:eq:DE".to_owned()).collect();
        assert_eq!(pointers(&parse_filters(&many).unwrap_err()), ["/filter"]);
    }

    #[test]
    fn the_query_string_repeats_filter_and_decodes_values() {
        let r = OverviewRequest::from_query(
            "range=7d&filter=country%3Aeq%3ADE&filter=utm_source%3Ain%3Aa%2Cb&compare=none",
        )
        .unwrap();
        assert_eq!(r.range.as_deref(), Some("7d"));
        assert_eq!(r.filters, ["country:eq:DE", "utm_source:in:a,b"]);
        assert!(OverviewRequest::from_query("range=7d&range=30d").is_err());
        assert!(OverviewRequest::from_query("nope=1").is_err());
    }

    /// Records every query and answers with small canned results.
    #[derive(Default)]
    struct Stub {
        seen: Mutex<Vec<AdHocQuery>>,
    }

    fn meta() -> QueryMeta {
        QueryMeta {
            version: None,
            freshness: "2026-10-28T09:58:00Z".parse().unwrap(),
            sampled: false,
            query_id: String::new(),
            direction: None,
            format: None,
            unit: None,
            data_class: None,
            deprecated: false,
            definition_changes: Vec::new(),
            estimate: false,
            cookieless_share: None,
            duplicate_rate: None,
            description: String::new(),
            notes: Vec::new(),
            sql: None,
        }
    }

    fn row(value: &str, visitors: u64, sessions: u64, pageviews: u64) -> WebStatsRow {
        WebStatsRow {
            value: value.to_owned(),
            visitors,
            sessions,
            pageviews,
            bounce_rate: None,
            engaged_time_ms: None,
        }
    }

    #[async_trait]
    impl QueryService for Stub {
        async fn data_through(&self, _: &Ctx, _: &str) -> Result<DataThrough, AnalyticsError> {
            Err(AnalyticsError::Internal)
        }
        async fn query_metric(
            &self,
            _: &Ctx,
            _: &str,
            _: MetricQueryRequest,
        ) -> Result<MetricQueryResponse, AnalyticsError> {
            Err(AnalyticsError::Internal)
        }
        async fn query(&self, _: &Ctx, query: AdHocQuery) -> Result<AdHocResult, AnalyticsError> {
            self.seen.lock().unwrap().push(query.clone());
            Ok(match query {
                AdHocQuery::WebStats(q) => AdHocResult::WebStats {
                    series: vec![WebStatsPoint {
                        t: "2026-10-27T22:00:00Z".parse().unwrap(),
                        visitors: 10,
                        sessions: 12,
                        pageviews: 30,
                        bounce_rate: None,
                        engaged_time_ms: None,
                    }],
                    top: q
                        .dimensions
                        .unwrap()
                        .into_iter()
                        .map(|dimension| WebTopList {
                            rows: vec![row("x", 5, 6, 15)],
                            dimension,
                        })
                        .collect(),
                    meta: meta(),
                },
                AdHocQuery::Breakdown(_) => AdHocResult::Breakdown {
                    rows: vec![BreakdownRow {
                        values: BTreeMap::new(),
                        value: Some(8.0),
                        units: Some(8),
                    }],
                    meta: meta(),
                },
                AdHocQuery::Trend(_) => AdHocResult::Trend {
                    series: vec![Series {
                        id: Some("A".into()),
                        segment: BTreeMap::new(),
                        points: vec![Point {
                            t: "2026-10-27T22:00:00Z".parse().unwrap(),
                            value: Some(2.0),
                            numerator: None,
                            denominator: None,
                            units: None,
                            complete: true,
                        }],
                    }],
                    compare: None,
                    meta: meta(),
                },
                _ => return Err(AnalyticsError::Internal),
            })
        }
        async fn evaluate(
            &self,
            _: &Ctx,
            _: &str,
            _: EvaluateRequest,
        ) -> Result<EvaluateResult, AnalyticsError> {
            Err(AnalyticsError::Internal)
        }
        async fn compile_unit_values(
            &self,
            _: &Ctx,
            _: MetricRef,
            _: UnitType,
            _: ExposureSource,
            _: ExposureWindow,
            _: Option<SpecDuration>,
        ) -> Result<CompiledUnitValues, AnalyticsError> {
            Err(AnalyticsError::Internal)
        }
    }

    fn prop() -> Prop {
        Prop {
            id: 1,
            slug: "acme-web".into(),
            timezone: "Europe/Berlin".into(),
            namespace: "acme".into(),
            project: None,
        }
    }

    fn cx() -> Ctx {
        Ctx::system("reports-test", std::sync::Arc::new(SystemClock))
    }

    fn filters_of(q: &AdHocQuery) -> &[Filter] {
        match q {
            AdHocQuery::WebStats(q) => &q.filters,
            AdHocQuery::Breakdown(q) => &q.filters,
            AdHocQuery::Trend(q) => &q.filters,
            AdHocQuery::Sessions(q) => &q.filters,
            AdHocQuery::Live(q) => &q.filters,
            _ => &[],
        }
    }

    fn request(compare: &str) -> OverviewRequest {
        OverviewRequest {
            range: Some("7d".into()),
            compare: Some(compare.into()),
            filters: vec!["country:eq:DE".into()],
            ..OverviewRequest::default()
        }
    }

    #[tokio::test]
    async fn one_filter_reaches_every_query_of_both_periods() {
        let stub = Stub::default();
        let p = plan(&request("previous"), day("2026-10-28")).unwrap();
        let out = overview(&stub, &cx(), &prop(), &p).await.unwrap();
        let seen = stub.seen.lock().unwrap();
        // Current: web_stats, visitors, signups; previous: the same three; the bot share.
        assert_eq!(seen.len(), 7);
        for q in seen.iter() {
            assert!(
                filters_of(q)
                    .iter()
                    .any(|f| f.field == "country" && f.op == FilterOp::Eq),
                "{q:?}"
            );
        }
        // Everything but the signups trend is scoped to the property; signups to the namespace.
        let scoped = |q: &&AdHocQuery| filters_of(q).iter().any(|f| f.field == "property");
        assert_eq!(seen.iter().filter(scoped).count(), 5);
        assert!(
            seen.iter().any(
                |q| matches!(q, AdHocQuery::Trend(t) if t.namespace.as_deref() == Some("acme"))
            )
        );
        // The bot share is the one query that includes bots.
        let bots: Vec<_> = seen
            .iter()
            .filter(|q| matches!(q, AdHocQuery::WebStats(w) if w.include_bots))
            .collect();
        assert_eq!(bots.len(), 1);
        assert_eq!(out.filters, ["country:eq:DE"]);
        assert_eq!(out.tiles.visitors.previous, Some(8));
        assert_eq!(out.tiles.sessions.value, 12);
        assert_eq!(out.tiles.signups.value, 2);
        assert_eq!(out.tiles.signup_rate.value, Some(0.25));
        assert_eq!(out.series.len(), 7);
        assert!(out.has_data);
    }

    #[tokio::test]
    async fn compare_none_runs_one_period() {
        let stub = Stub::default();
        let p = plan(&request("none"), day("2026-10-28")).unwrap();
        let out = overview(&stub, &cx(), &prop(), &p).await.unwrap();
        assert_eq!(stub.seen.lock().unwrap().len(), 4);
        assert!(out.compare.is_none());
        assert_eq!(out.tiles.visitors.previous, None);
    }

    #[tokio::test]
    async fn live_asks_for_five_minutes_by_property_and_by_path() {
        let stub = Stub::default();
        let names = vec!["$pageview".to_owned(), "$click".to_owned()];
        let err = live(&stub, &cx(), &prop(), Some("1:2".into()), names).await;
        // The stub has no live answer; the three requests were still built.
        assert!(err.is_err());
        let seen = stub.seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        for q in seen.iter() {
            assert_eq!(filters_of(q).len(), 1);
            assert_eq!(filters_of(q)[0].field, "property");
        }
        let AdHocQuery::Breakdown(b) = &seen[0] else {
            panic!()
        };
        assert_eq!(b.fields, ["namespace"]);
        assert!(matches!(&b.range, TimeRange::Last { last } if last.as_minutes() == 5));
        assert_eq!(b.measure.event.names(), ["$pageview", "$click"]);
        // The top page stays over pageviews.
        let AdHocQuery::Breakdown(top) = &seen[1] else {
            panic!()
        };
        assert_eq!(top.measure.event.names(), ["$pageview"]);
        let AdHocQuery::Live(l) = &seen[2] else {
            panic!()
        };
        assert_eq!((l.after.as_deref(), l.limit), (Some("1:2"), Some(50)));
    }

    fn seen(event: &str, count: u64) -> wrapt_analytics_api::SeenEvent {
        let t = Timestamp::from_microsecond(0).unwrap();
        wrapt_analytics_api::SeenEvent {
            event: event.to_owned(),
            count,
            first_seen: t,
            last_seen: t,
        }
    }

    #[test]
    fn the_live_events_are_the_seen_ones_and_always_the_pageview() {
        let (names, left_out) = live_event_names(&[
            seen("$click", 5),
            seen("signup_completed", 9),
            seen("Bad Name", 99),
        ]);
        // Most frequent first, the pageview always in, invalid names out.
        assert_eq!(names, ["$pageview", "signup_completed", "$click"]);
        assert!(!left_out);
        let (names, _) = live_event_names(&[]);
        assert_eq!(names, ["$pageview"]);
    }

    #[test]
    fn more_events_than_a_selector_takes_keep_the_most_frequent() {
        let many: Vec<_> = (0..150)
            .map(|i| seen(&format!("ev_{i:03}"), 1000 - i))
            .collect();
        let (names, left_out) = live_event_names(&many);
        assert!(left_out);
        assert_eq!(names.len(), MAX_SELECTOR_EVENTS);
        assert_eq!(names[0], "$pageview");
        assert_eq!(names[1], "ev_000");
        assert_eq!(names[99], "ev_098");
    }

    #[test]
    fn a_prefix_goal_trend_uses_starts_with() {
        let p = prop();
        let sc = Scope {
            prop: &p,
            filters: &[],
        };
        let m = EventMatch {
            event: "$pageview".into(),
            filters: vec![MatchFilter {
                field: "path".into(),
                op: MatchOp::StartsWith,
                value: "/docs/".into(),
            }],
        };
        let t = bounds(&TimeZone::UTC, day("2026-10-01"), day("2026-10-02")).unwrap();
        let AdHocQuery::Trend(q) = goal_trend(&sc, &m, t) else {
            panic!()
        };
        assert_eq!(q.series[0].filters[0].op, FilterOp::StartsWith);
        assert_eq!(
            q.series[0].filters[0].value,
            Some(Value::String("/docs/".into()))
        );
    }

    #[test]
    fn bounds_follow_the_property_time_zone() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let (from, to) = bounds(&berlin, day("2026-10-25"), day("2026-10-26")).unwrap();
        // 2026-10-25 is the day the clocks go back: it has 25 hours.
        assert_eq!(from.to_string(), "2026-10-24T22:00:00Z");
        assert_eq!(to.to_string(), "2026-10-26T23:00:00Z");
    }
}
