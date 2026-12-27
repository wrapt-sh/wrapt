//! The query model: the metric series request and response, and the ad hoc query kinds
//! (plan DT4 D12, D14): `trend`, `breakdown`, `funnel` and `retention`, and the web kinds
//! `web_stats`, `sessions` and `live`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Timestamp;

use crate::experiment::MetricRef;
use crate::metric::{
    Direction, EventRef, EventSelector, Filter, MeasureKind, MetricFormat, MetricUnit, SpecDuration,
};

/// A time range: explicit bounds, or the last stretch up to now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum TimeRange {
    /// `{from, to}`, `to` exclusive.
    Between {
        /// Start, inclusive.
        from: Timestamp,
        /// End, exclusive.
        to: Timestamp,
    },
    /// `{last: 30d}`.
    Last {
        /// How far back from now.
        last: SpecDuration,
    },
}

/// What a comparison series is shifted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Compare {
    /// The range of the same length just before.
    PreviousPeriod,
    /// The same range a year earlier.
    PreviousYear,
}

/// The bucket of an ad hoc trend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrendGrain {
    /// Hour.
    Hour,
    /// Day.
    Day,
    /// Week.
    Week,
    /// Month.
    Month,
}

/// `POST /analytics/metrics/{key}:query`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MetricQueryRequest {
    /// A pinned version; absent means the certified one, or the current one for a draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// The range.
    pub range: TimeRange,
    /// Overrides the metric's grain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grain: Option<crate::metric::Grain>,
    /// Up to two fields to split by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<String>,
    /// Extra filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Adds a comparison series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare: Option<Compare>,
    /// IANA zone of the buckets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Returns the SQL in `meta.sql`.
    #[serde(default)]
    pub explain: bool,
}

/// One point of a series (plan D7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Point {
    /// Bucket start.
    pub t: Timestamp,
    /// The value.
    pub value: Option<f64>,
    /// The numerator, where the metric has one.
    pub numerator: Option<f64>,
    /// The denominator, where the metric has one.
    pub denominator: Option<f64>,
    /// How many units the value covers (null for rolled-up buckets).
    pub units: Option<u64>,
    /// False while a unit's window ends after `data_through`.
    pub complete: bool,
}

/// A series, one per segment value combination.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Series {
    /// The ad hoc trend series this is: `A` to `F`, or `formula`; absent for metric series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Segment field to value; empty for the total.
    pub segment: BTreeMap<String, String>,
    /// Points in time order.
    pub points: Vec<Point>,
}

/// A version change of the metric inside the range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DefinitionChange {
    /// The new version.
    pub version: u32,
    /// When it was created.
    pub at: Timestamp,
}

/// What a response says about itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct QueryMeta {
    /// The metric version served; absent for ad hoc queries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// `data_through` of the properties read.
    pub freshness: Timestamp,
    /// Always false: nothing is sampled.
    pub sampled: bool,
    /// The ClickHouse query id.
    pub query_id: String,
    /// Which direction is good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    /// How values are displayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<MetricFormat>,
    /// The unit counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<MetricUnit>,
    /// The data class of the values (`revenue` for revenue metrics), null for none.
    pub data_class: Option<String>,
    /// The metric is deprecated.
    #[serde(default)]
    pub deprecated: bool,
    /// Version changes inside the range.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub definition_changes: Vec<DefinitionChange>,
    /// A multi-day visitor count is an estimate (plan D8).
    #[serde(default)]
    pub estimate: bool,
    /// The cookieless share behind an estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookieless_share: Option<f64>,
    /// Measured duplicate rate of explorer queries (null until measured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_rate: Option<f64>,
    /// The metric's sentence.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Notes, for example about same-millisecond ties.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The SQL, for `explain` callers who may read the data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
}

/// The answer to a metric query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MetricQueryResponse {
    /// The series.
    pub series: Vec<Series>,
    /// The comparison series, when asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare: Option<Vec<Series>>,
    /// What the response says about itself.
    pub meta: QueryMeta,
}

/// The aggregate of an ad hoc series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SeriesMeasure {
    /// What to aggregate.
    #[serde(rename = "type")]
    pub kind: MeasureKind,
    /// The unit, for `unique`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<MetricUnit>,
    /// The numeric property, for `sum` and `mean`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
}

/// One series of a trend or the measure of a breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SeriesDef {
    /// `A` to `F`.
    pub id: String,
    /// The events.
    pub event: EventSelector,
    /// The aggregate.
    pub measure: SeriesMeasure,
    /// Filters on this series only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
}

/// Up to six series, an optional formula and breakdowns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrendQuery {
    /// The series.
    pub series: Vec<SeriesDef>,
    /// A formula over the series ids (`+ - * /`, parentheses, numbers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    /// The range.
    pub range: TimeRange,
    /// The bucket.
    pub grain: TrendGrain,
    /// Up to two fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breakdown: Vec<String>,
    /// Adds a comparison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare: Option<Compare>,
    /// IANA zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Filters on every series.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Keeps internal traffic (explorer only; certified series never do).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_internal: bool,
    /// Reads this environment instead of `production` (explorer only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read. Optional: without it the service takes it from a `namespace`
    /// or `property` equality filter, else the only namespace there is, else answers 422
    /// `namespace_required`. A value that contradicts such a filter is a 422 at `/namespace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// One measure over the range, split by one or two fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BreakdownQuery {
    /// The measure.
    pub measure: SeriesDef,
    /// One or two fields.
    pub fields: Vec<String>,
    /// The range.
    pub range: TimeRange,
    /// At most 1000 rows (default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// IANA zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Extra filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Keeps internal traffic (explorer only; certified series never do).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_internal: bool,
    /// Reads this environment instead of `production` (explorer only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read. Optional: without it the service takes it from a `namespace`
    /// or `property` equality filter, else the only namespace there is, else answers 422
    /// `namespace_required`. A value that contradicts such a filter is a 422 at `/namespace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// One step of a funnel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FunnelStep {
    /// The events.
    pub event: EventSelector,
    /// Filters on this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
}

/// The unit of a funnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FunnelUnit {
    /// A resolved person.
    User,
    /// An account.
    Account,
    /// A visitor.
    Visitor,
}

/// How steps must follow each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FunnelOrder {
    /// In order, other events may intervene.
    Ordered,
    /// In order with no other event of the unit between steps.
    Strict,
    /// Any order after the first step.
    AnyOrder,
}

/// A funnel of 2 to 10 steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FunnelQuery {
    /// The steps.
    pub steps: Vec<FunnelStep>,
    /// One minute to 90 days.
    pub window: SpecDuration,
    /// The unit.
    pub unit: FunnelUnit,
    /// The order mode.
    pub order: FunnelOrder,
    /// The entry range.
    pub range: TimeRange,
    /// A step-1 field to split by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakdown: Option<String>,
    /// IANA zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Extra filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read. Optional: without it the service takes it from a `namespace`
    /// or `property` equality filter, else the only namespace there is, else answers 422
    /// `namespace_required`. A value that contradicts such a filter is a 422 at `/namespace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Lists the units that reached a step and went no further (DT4b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropoff: Option<DropoffRequest>,
}

/// The drop-off list of a funnel: the units whose deepest step is `step`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DropoffRequest {
    /// The step from 1 to the number of steps minus one: units that reached it but not the next.
    pub step: u32,
    /// At most 100 units (default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// The return event of a retention query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum ReturnEvent {
    /// The event selector of a `unique` or `count` metric.
    Metric {
        /// The metric key, `MET-n`.
        metric: String,
    },
    /// Events.
    Event {
        /// The events.
        event: EventSelector,
        /// Filters on them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        filters: Vec<Filter>,
    },
    /// Any event of the unit: `{any_event: true}`.
    Any {
        /// Must be true.
        any_event: bool,
        /// Filters on the events.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        filters: Vec<Filter>,
    },
}

fn default_cohort() -> EventSelector {
    EventSelector::Name("account_created".to_owned())
}

/// The period of a retention table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionPeriod {
    /// Day.
    Day,
    /// Week.
    Week,
    /// Month.
    Month,
}

/// Bounded counts the return in that period only; unbounded counts it and any later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionMode {
    /// Return in exactly that period.
    Bounded,
    /// Return in that period or later.
    Unbounded,
}

/// The unit of a retention table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetentionUnit {
    /// A resolved person.
    User,
    /// An account.
    Account,
}

/// Cohort by period retention.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RetentionQuery {
    /// The event that starts a cohort (default `account_created`).
    #[serde(default = "default_cohort")]
    pub cohort: EventSelector,
    /// Filters on the cohort event.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cohort_filters: Vec<Filter>,
    /// The event that counts as a return.
    #[serde(rename = "return")]
    pub return_event: ReturnEvent,
    /// The period.
    pub period: RetentionPeriod,
    /// 1 to 24.
    pub periods: u8,
    /// Bounded or unbounded.
    pub mode: RetentionMode,
    /// The unit.
    pub unit: RetentionUnit,
    /// A field to split by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakdown: Option<String>,
    /// The cohort range.
    pub range: TimeRange,
    /// IANA zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Extra filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read. Optional: without it the service takes it from a `namespace`
    /// or `property` equality filter, else the only namespace there is, else answers 422
    /// `namespace_required`. A value that contradicts such a filter is a 422 at `/namespace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Web statistics over `$pageview` events and the sessions table (DT4b).
///
/// Visitors and pageviews count `$pageview` events with the WEB-FR-26 visitor key; sessions,
/// bounce rate and engaged time come from the sessions table (WEB-FR-22). Reports are
/// aggregate: `exempt` consent is counted, `denied` is not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WebStatsQuery {
    /// The range.
    pub range: TimeRange,
    /// The bucket of the series (default `day`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grain: Option<TrendGrain>,
    /// IANA zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// The top lists to return: `channel`, `page`, `country`, `referrer`, `device`, and on
    /// request `goals`, `consent_analytics` and `is_bot`. Default: the first five. `goals` counts
    /// a session once per goal it reached (sessions without goals are in no row); `is_bot`
    /// needs `include_bots`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<Vec<String>>,
    /// Rows per top list, at most 100 (default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<u32>,
    /// Filters on `property`, `namespace`, `country`, `device_type`, `browser`, `os`,
    /// `referrer_domain`, `utm_source`, `utm_medium` and `utm_campaign`; on the `sessions` kind
    /// also `goals` (`contains` or `not_contains` a goal slug).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Keeps internal traffic.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_internal: bool,
    /// Keeps bot traffic (off by default: bots are excluded).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_bots: bool,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read (see the other kinds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Session aggregates by one dimension (DT4b).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionsQuery {
    /// The range of session starts.
    pub range: TimeRange,
    /// `channel`, `page` (entry page), `country`, `referrer`, `device`, `browser`, `os`,
    /// `utm_source`, `utm_medium`, `utm_campaign`, `goals` (a session counts once per goal it
    /// reached), `consent_analytics` (`granted`, `exempt`, `not_required` or `unknown`; `denied`
    /// is never counted) or `is_bot` (`human` or `bot`; needs `include_bots`).
    pub dimension: String,
    /// At most 1000 rows (default 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Filters, as for `web_stats`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Keeps internal traffic.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_internal: bool,
    /// Keeps bot traffic (off by default: bots are excluded).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_bots: bool,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read (see the other kinds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// The latest events, newest first (DT4b). Ids of visitors, people and accounts come back only
/// to callers with the `analytics.pii` data class.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveQuery {
    /// The cursor of a previous answer: only events after it are returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// At most 100 events (default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Filters, as for `web_stats`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Keeps internal traffic.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_internal: bool,
    /// Reads this environment instead of `production`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read (see the other kinds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Which touch of a converting person gets the credit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttributionModel {
    /// The earliest session in the lookback window before the conversion.
    First,
    /// The latest session at or before the conversion.
    Last,
    /// The latest session at or before the conversion whose channel is not `Direct`; `Direct`
    /// when there is none.
    LastNonDirect,
    /// Every distinct value in the lookback window gets the credit (a person is counted once per
    /// value, so shares may exceed 100% when summed; each share is against converting persons).
    Influenced,
}

/// What the credit is split by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttributionDimension {
    /// The session's channel.
    Channel,
    /// The UTM source, else the referrer domain.
    Source,
    /// Source and medium as `source / medium`.
    SourceMedium,
    /// The UTM campaign.
    Campaign,
}

/// Conversions by touch (DT5c D6): a conversion is a person's first matching event in the range;
/// its touch is chosen by the model among that person's sessions in the lookback window. Only
/// consented persons are counted (ADR-0068); a person without a session in the window is
/// `(none)`. The answer has no company and no person.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AttributionQuery {
    /// Property slugs to read; empty or absent means every property of the namespace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<String>,
    /// The converting event and its filters. Exactly one of `conversion` and `metric` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion: Option<EventRef>,
    /// A catalog metric (key and pinned version) whose event and filters define the conversion.
    /// Only a `unique` metric with a person unit is accepted (`unsupported_metric_shape`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<MetricRef>,
    /// Further filters on the conversion events, added to those of `conversion` or of the metric.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    /// Restricts the answer to this campaign (UTM campaign, case-insensitive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub campaign: Option<String>,
    /// Which touch gets the credit.
    pub model: AttributionModel,
    /// What the credit is split by.
    pub dimension: AttributionDimension,
    /// The range of conversions.
    pub range: TimeRange,
    /// How far before the conversion a session still counts, 1 to 180 days (default 90).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookback_days: Option<u32>,
    /// Returns the SQL.
    #[serde(default)]
    pub explain: bool,
    /// The namespace to read (see the other kinds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// One row of an attribution answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AttributionRow {
    /// The channel, source, source and medium, or campaign (`(none)` without a session).
    pub value: String,
    /// Conversions credited to it.
    pub conversions: u64,
    /// Its share of all conversions.
    pub share: f64,
}

/// `POST /analytics:query`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AdHocQuery {
    /// Series over time.
    Trend(TrendQuery),
    /// Totals split by fields.
    Breakdown(BreakdownQuery),
    /// A funnel.
    Funnel(FunnelQuery),
    /// A retention table.
    Retention(RetentionQuery),
    /// Visitors, sessions, pageviews, bounce rate and engaged time, with top lists.
    WebStats(WebStatsQuery),
    /// Session aggregates by one dimension.
    Sessions(SessionsQuery),
    /// The latest events.
    Live(LiveQuery),
    /// Conversions by the traffic source of the converting person's touch (DT5c, WEB-FR-33).
    Attribution(AttributionQuery),
}

/// A row of a breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BreakdownRow {
    /// Field to value.
    pub values: BTreeMap<String, String>,
    /// The measure.
    pub value: Option<f64>,
    /// Units behind it.
    pub units: Option<u64>,
}

/// A step of a funnel result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FunnelStepResult {
    /// The step, from 1.
    pub step: u32,
    /// Units that reached it.
    pub count: u64,
    /// Share of the previous step.
    pub from_previous: Option<f64>,
    /// Share of the first step.
    pub from_first: Option<f64>,
}

/// A funnel, once per breakdown value (one entry with an empty value without a breakdown).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FunnelResult {
    /// The breakdown value, empty for the total.
    pub segment: Option<String>,
    /// The steps.
    pub steps: Vec<FunnelStepResult>,
}

/// A cohort row of a retention table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CohortRow {
    /// The breakdown value, empty for the total.
    pub segment: Option<String>,
    /// Cohort period start.
    pub cohort: Timestamp,
    /// Units in the cohort.
    pub size: u64,
    /// Units returned at offsets 0 and up.
    pub returned: Vec<u64>,
    /// Shares at the same offsets.
    pub share: Vec<Option<f64>>,
}

/// One bucket of a web stats series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WebStatsPoint {
    /// Bucket start.
    pub t: Timestamp,
    /// Distinct visitors (WEB-FR-26).
    pub visitors: u64,
    /// Sessions that started in the bucket.
    pub sessions: u64,
    /// Pageviews.
    pub pageviews: u64,
    /// Bounced sessions over sessions (null without sessions).
    pub bounce_rate: Option<f64>,
    /// Engaged milliseconds per session (null without sessions).
    pub engaged_time_ms: Option<f64>,
}

/// One row of a web stats top list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WebStatsRow {
    /// The dimension value (`(none)` when empty). For `page` the visitors and pageviews are of
    /// the page viewed and the session figures of sessions that entered on it.
    pub value: String,
    /// Distinct visitors.
    pub visitors: u64,
    /// Sessions.
    pub sessions: u64,
    /// Pageviews.
    pub pageviews: u64,
    /// Bounced sessions over sessions.
    pub bounce_rate: Option<f64>,
    /// Engaged milliseconds per session.
    pub engaged_time_ms: Option<f64>,
}

/// A top list of one dimension, most visitors first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WebTopList {
    /// `channel`, `page`, `country`, `referrer` or `device`.
    pub dimension: String,
    /// The rows.
    pub rows: Vec<WebStatsRow>,
}

/// One row of a sessions aggregate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SessionsRow {
    /// The dimension value (`(none)` when empty).
    pub value: String,
    /// Sessions.
    pub sessions: u64,
    /// Pageviews in them.
    pub pageviews: u64,
    /// Bounced sessions over sessions.
    pub bounce_rate: Option<f64>,
    /// Engaged sessions over sessions.
    pub engaged_rate: Option<f64>,
    /// Mean session length in milliseconds.
    pub avg_duration_ms: Option<f64>,
    /// Mean engaged milliseconds.
    pub engaged_time_ms: Option<f64>,
}

/// One event of the live feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LiveEvent {
    /// The event id.
    pub uuid: String,
    /// When it happened.
    pub timestamp: Timestamp,
    /// The event name.
    pub event: String,
    /// The page path.
    pub path: String,
    /// Country code.
    pub country: String,
    /// Device type.
    pub device_type: String,
    /// Referrer domain.
    pub referrer_domain: String,
    /// The cookie id; only with `analytics.pii`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visitor_id: Option<String>,
    /// The person; only with `analytics.pii`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    /// The user id; only with `analytics.pii`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// The account id; only with `analytics.pii`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// A unit that reached a funnel step and went no further.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DropoffUnit {
    /// The unit: an account id, a resolved person, or a visitor key.
    pub unit: String,
    /// The user id of a resolved person, where there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// What to show instead of the id: the account's name; for a person, the name or the email
    /// and only with `analytics.pii`. Absent when none is known (rule 6: names, never raw ids).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The drop-off list of a funnel step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Dropoff {
    /// The step the units reached.
    pub step: u32,
    /// How many units stopped there.
    pub total: u64,
    /// Up to `limit` of them, by unit. Empty when the unit is a person or a visitor and the
    /// caller lacks `analytics.pii`.
    pub units: Vec<DropoffUnit>,
}

/// The result of an ad hoc query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AdHocResult {
    /// Trend series, with the formula series last when there is a formula.
    Trend {
        /// The series.
        series: Vec<Series>,
        /// The comparison series.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compare: Option<Vec<Series>>,
        /// Meta.
        meta: QueryMeta,
    },
    /// Breakdown rows.
    Breakdown {
        /// The rows.
        rows: Vec<BreakdownRow>,
        /// Meta.
        meta: QueryMeta,
    },
    /// Funnel steps.
    Funnel {
        /// One funnel per breakdown value.
        funnels: Vec<FunnelResult>,
        /// The drop-off list, when asked for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dropoff: Option<Dropoff>,
        /// Meta.
        meta: QueryMeta,
    },
    /// Retention cohorts.
    Retention {
        /// The rows.
        cohorts: Vec<CohortRow>,
        /// Meta.
        meta: QueryMeta,
    },
    /// Web statistics.
    WebStats {
        /// One point per bucket.
        series: Vec<WebStatsPoint>,
        /// The top lists.
        top: Vec<WebTopList>,
        /// Meta.
        meta: QueryMeta,
    },
    /// Session aggregates.
    Sessions {
        /// The rows, most sessions first.
        rows: Vec<SessionsRow>,
        /// Meta.
        meta: QueryMeta,
    },
    /// The latest events.
    Live {
        /// Newest first.
        events: Vec<LiveEvent>,
        /// Pass it as `after` to get what came since.
        cursor: Option<String>,
        /// Meta.
        meta: QueryMeta,
    },
    /// Conversions by touch.
    Attribution {
        /// The rows, most conversions first.
        rows: Vec<AttributionRow>,
        /// All conversions counted.
        total: u64,
        /// Meta.
        meta: QueryMeta,
    },
}
