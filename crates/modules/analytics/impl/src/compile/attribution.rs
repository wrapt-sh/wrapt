//! The `attribution` kind (plan DT5c D6, WEB-FR-33, ADR-0068 "Attribution on persons"):
//! conversions by the traffic source of the converting person's touch.
//!
//! A **conversion** is a person's first event matching the request in the range (the person is
//! resolved through the merge overrides, so an anonymous history counts for the person). Its
//! **touch** is chosen among the person's sessions that started at or before the conversion and
//! no earlier than `lookback_days` before it:
//!
//! * `first`: the earliest of them;
//! * `last`: the latest of them;
//! * `last_non_direct`: the latest whose channel is not `Direct`, else the latest (all direct).
//!
//! Only consented persons count (events and sessions with consent `granted` or `not_required`;
//! `exempt` and `denied` traffic is aggregate only). Bots, internal traffic and deleted sessions
//! are out. A person without a session in the window is `(none)`. The answer carries values and
//! counts only: no person and no company.

use std::collections::BTreeMap;

use wrapt_analytics_api::{
    AttributionDimension, AttributionModel, AttributionQuery, AttributionRow, MetricSource,
    MetricSpec, MetricType, MetricUnit, SqlValue,
};
use wrapt_core::{FieldError, Timestamp};

use super::metric::{event_names, filters_at, millis};
use super::sql::{Compiled, Dbs, SqlBuilder};
use super::units::{ZERO_UUID, resolved_person};
use super::{CompileResult, FilterAt, Scan, Scope, scan_sql};

/// The default lookback window.
pub const DEFAULT_LOOKBACK_DAYS: u32 = 90;
/// The longest lookback window.
pub const MAX_LOOKBACK_DAYS: u32 = 180;
/// The most rows an answer has.
pub const MAX_ROWS: u32 = 1000;
/// The value of a conversion without a session in the window.
pub const NONE_VALUE: &str = "(none)";

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// What compiling needs.
#[derive(Debug, Clone)]
pub struct AttributionInput<'a> {
    /// The query.
    pub query: &'a AttributionQuery,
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
    /// The pinned definition of `query.metric` (the service resolves it); `None` without one.
    pub metric: Option<&'a MetricSpec>,
}

/// A compiled attribution query.
#[derive(Debug, Clone)]
pub struct CompiledAttribution {
    /// The statement.
    pub compiled: Compiled,
}

/// One row of the statement.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct AttributionSqlRow {
    /// The dimension value.
    pub v: String,
    /// Conversions with it.
    pub conversions: u64,
    /// All conversions.
    pub total: u64,
}

fn dimension_sql(dimension: AttributionDimension, normalised: bool) -> String {
    let source = "if(utm_source != '', toString(utm_source), \
                  if(referrer_domain != '', toString(referrer_domain), '(direct)'))";
    match dimension {
        AttributionDimension::Channel => "toString(channel)".to_owned(),
        AttributionDimension::Source => source.to_owned(),
        AttributionDimension::SourceMedium => {
            format!("concat({source}, ' / ', if(utm_medium != '', toString(utm_medium), '(none)'))")
        }
        // With a campaign filter the values are compared and grouped without case or edge spaces,
        // so `Spring` and `spring ` are one row and a person of both counts once.
        AttributionDimension::Campaign if normalised => {
            "if(trim(toString(utm_campaign)) != '', lower(trim(toString(utm_campaign))), '(not set)')"
                .to_owned()
        }
        AttributionDimension::Campaign => {
            "if(utm_campaign != '', utm_campaign, '(not set)')".to_owned()
        }
    }
}

/// Checks that a catalog metric can be a campaign conversion: the attribution path counts
/// distinct persons, so only a `unique` metric with a person unit over events qualifies. Every
/// other shape (`count` counts events, `ratio`, `sum`, a conversion with a cohort window, an
/// account or visitor unit, a Revenue fact) is refused with the reason.
///
/// # Errors
/// The reason, as text.
pub fn check_metric_shape(spec: &MetricSpec) -> Result<(), String> {
    if spec.source == MetricSource::Revenue || spec.fact.is_some() {
        return Err("a Revenue metric has no person-level events".to_owned());
    }
    if spec.metric_type != MetricType::Unique {
        return Err(format!(
            "the metric type is `{}`; only `unique` counts distinct persons",
            spec.metric_type.as_str()
        ));
    }
    if spec.unit != MetricUnit::User {
        return Err(format!(
            "the metric unit is `{}`; only a person unit (`user`) is accepted",
            spec.unit.as_str()
        ));
    }
    if spec.event.as_ref().is_none_or(|e| e.names().is_empty()) {
        return Err("the metric names no event".to_owned());
    }
    Ok(())
}

/// The conversion a query asks for: its events, filters and where they came from.
struct Conversion<'a> {
    events: Vec<String>,
    events_pointer: String,
    filters: Vec<FilterAt<'a>>,
}

fn conversion_of<'a>(input: &AttributionInput<'a>) -> CompileResult<Conversion<'a>> {
    let query = input.query;
    let mut conversion = match (&query.conversion, &query.metric, input.metric) {
        (Some(c), None, _) => {
            if c.event.names().is_empty() {
                return Err(fail(
                    "/conversion/event",
                    "invalid_event",
                    "name the conversion event",
                ));
            }
            Conversion {
                events: event_names(&c.event),
                events_pointer: "/conversion/event".to_owned(),
                filters: filters_at(&c.filters, "/conversion/filters"),
            }
        }
        (None, Some(_), Some(spec)) => {
            check_metric_shape(spec)
                .map_err(|why| fail("/metric", "unsupported_metric_shape", &why))?;
            let event = spec.event.as_ref().ok_or_else(|| {
                fail(
                    "/metric",
                    "unsupported_metric_shape",
                    "the metric names no event",
                )
            })?;
            Conversion {
                events: event_names(event),
                events_pointer: "/metric/event".to_owned(),
                filters: filters_at(&spec.filters, "/metric/filters"),
            }
        }
        (None, Some(_), None) => {
            return Err(fail(
                "/metric",
                "metric_not_loaded",
                "the metric definition was not resolved",
            ));
        }
        _ => {
            return Err(fail(
                "/conversion",
                "conversion_or_metric",
                "give exactly one of `conversion` and `metric`",
            ));
        }
    };
    conversion
        .filters
        .extend(filters_at(&query.filters, "/filters"));
    Ok(conversion)
}

/// The statement's shared front: the converting persons and the sessions around them. The
/// aggregate answer and the person list both build on it, so they count the same persons.
struct Base {
    builder: SqlBuilder,
    /// `WITH conv AS (...), sess AS (...)` without the closing `pick`.
    ctes: String,
    in_window: String,
    non_direct: String,
    /// The lower-cased campaign slug placeholder, when a campaign was asked for.
    slug: Option<String>,
}

const KEY: &str = "(s.start, s.session_key)";

fn base(input: &AttributionInput<'_>, campaign: Option<&str>) -> CompileResult<Base> {
    let query = input.query;
    if input.from >= input.to {
        return Err(fail(
            "/range",
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    let lookback = query.lookback_days.unwrap_or(DEFAULT_LOOKBACK_DAYS);
    if !(1..=MAX_LOOKBACK_DAYS).contains(&lookback) {
        return Err(fail(
            "/lookback_days",
            "invalid_lookback",
            "the lookback window is 1 to 180 days",
        ));
    }
    let mut ids = Vec::new();
    for (i, slug) in query.properties.iter().enumerate() {
        let Some(id) = input.property_slugs.get(slug) else {
            return Err(fail(
                &format!("/properties/{i}"),
                "unknown_property",
                "no property of the namespace has that slug",
            ));
        };
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    if ids.is_empty() {
        ids.clone_from(&input.property_ids);
    }
    let conversion = conversion_of(input)?;

    // Person level: `exempt` consent is out of the scan; `unknown` and `denied` are out too.
    let scope = Scope::series(
        input.dbs.clone(),
        input.namespace,
        ids.clone(),
        input.property_slugs.clone(),
        true,
    );
    let mut b = SqlBuilder::new();
    let person = resolved_person(input.dbs, "person_id");
    let scan = Scan {
        select: vec![
            ("rp".to_owned(), person),
            ("ts".to_owned(), "timestamp".to_owned()),
        ],
        events: &conversion.events,
        events_pointer: conversion.events_pointer.clone(),
        filters: conversion.filters,
        from: Some(input.from),
        to: input.to,
        extra: vec!["consent_analytics IN ('granted', 'not_required')".to_owned()],
        joins: Vec::new(),
    };
    let conversions = scan_sql(&mut b, &scope, &scan)?;

    let analytics = &input.dbs.analytics;
    let sess_ids = b.param(SqlValue::UInt16Array(ids));
    let ns = b.param(SqlValue::String(input.namespace.to_owned()));
    let lo = b.param(SqlValue::DateTime64(
        millis(input.from) - i64::from(lookback) * 86_400_000,
    ));
    let hi = b.param(SqlValue::DateTime64(millis(input.to)));
    let slug = campaign.map(|c| b.param(SqlValue::String(c.to_lowercase())));
    let session_person = resolved_person(input.dbs, "person_id");
    let value = dimension_sql(query.dimension, campaign.is_some());
    let in_window = format!("s.start <= c.cts AND s.start >= c.cts - toIntervalDay({lookback})");
    let non_direct = format!("{in_window} AND s.channel != 'Direct'");
    let ctes = format!(
        "WITH conv AS (SELECT rp, min(ts) AS cts FROM ({conversions}) \
         WHERE rp != {ZERO_UUID} GROUP BY rp), \
         sess AS (SELECT {session_person} AS rp, start, session_key, channel, {value} AS dv, \
         lower(trim(toString(utm_campaign))) AS cmp \
         FROM {analytics}.sessions AS s0 FINAL \
         WHERE is_deleted = 0 AND is_bot = 0 AND is_internal = 0 \
         AND consent_analytics IN ('granted', 'not_required') \
         AND property_id IN {sess_ids} AND namespace = {ns} \
         AND start >= {lo} AND start < {hi} \
         AND key_date >= toDate({lo}) - 2 AND key_date <= toDate({hi}) + 1)"
    );
    Ok(Base {
        builder: b,
        ctes,
        in_window,
        non_direct,
        slug,
    })
}

/// The value of `column` at the touch the model picks.
fn picked(base: &Base, model: AttributionModel, column: &str) -> String {
    let w = &base.in_window;
    let nd = &base.non_direct;
    let col = format!("s.{column}");
    match model {
        AttributionModel::First => format!("argMinIf({col}, {KEY}, {w})"),
        AttributionModel::Last => format!("argMaxIf({col}, {KEY}, {w})"),
        // Every session direct: the latest one (a `Direct` value).
        AttributionModel::LastNonDirect => format!(
            "if(countIf({nd}) = 0, argMaxIf({col}, {KEY}, {w}), argMaxIf({col}, {KEY}, {nd}))"
        ),
        // Not a single pick: the callers handle it before asking.
        AttributionModel::Influenced => format!("argMaxIf({col}, {KEY}, {w})"),
    }
}

fn campaign_slug(query: &AttributionQuery) -> CompileResult<Option<String>> {
    match query.campaign.as_deref().map(str::trim) {
        None => Ok(None),
        Some(c) if c.is_empty() || c.chars().count() > 200 => Err(fail(
            "/campaign",
            "invalid_campaign",
            "a campaign is 1 to 200 characters",
        )),
        Some(c) => Ok(Some(c.to_owned())),
    }
}

/// The final statement over the shaped rows `inner` (with an optional `ARRAY JOIN`): the rows by
/// value, each with the total of converting persons. With a campaign filter the total is read
/// from its own scalar and joined, so a filter that matches nobody still reports it (ADR-0065);
/// that case returns one row with an empty value and no conversions, which shaping drops.
fn output(inner: &str, array_join: &str, filtered: bool) -> String {
    if filtered {
        format!(
            "SELECT r.v AS v, r.conversions AS conversions, t.total AS total \
             FROM (SELECT toUInt64(count()) AS total, 1 AS k FROM pick) AS t \
             LEFT JOIN (SELECT v, toUInt64(count()) AS conversions, 1 AS k \
             FROM ({inner}) {array_join} GROUP BY v ORDER BY conversions DESC, v ASC LIMIT {MAX_ROWS}) AS r USING k \
             ORDER BY conversions DESC, v ASC"
        )
    } else {
        format!(
            "SELECT v, toUInt64(count()) AS conversions, toUInt64(any(total)) AS total \
             FROM ({inner}) {array_join} \
             GROUP BY v ORDER BY conversions DESC, v ASC LIMIT {MAX_ROWS}"
        )
    }
}

/// Compiles an attribution query.
///
/// # Errors
/// An unknown property, a lookback outside 1 to 180 days, an invalid event name, filter or
/// campaign, both or neither of `conversion` and `metric`, an unsupported metric shape.
pub fn compile_attribution(input: &AttributionInput<'_>) -> CompileResult<CompiledAttribution> {
    let query = input.query;
    let campaign = campaign_slug(query)?;
    let base = base(input, campaign.as_deref())?;
    let w = &base.in_window.clone();
    let ctes = &base.ctes.clone();
    let sql = if query.model == AttributionModel::Influenced {
        // Every distinct value of the in-window sessions; with a campaign, of its sessions only.
        let (hit, keep) = match &base.slug {
            Some(slug) => (format!("{w} AND s.cmp = {slug}"), "k > 0"),
            None => (w.clone(), "1"),
        };
        let out = output(
            &format!("SELECT if(n = 0, ['{NONE_VALUE}'], vs) AS arr, total FROM pt WHERE {keep}"),
            "ARRAY JOIN arr AS v",
            base.slug.is_some(),
        );
        format!(
            "{ctes}, pick AS (SELECT c.rp AS rp, countIf({w}) AS n, countIf({hit}) AS k, \
             groupUniqArrayIf(s.dv, {hit}) AS vs \
             FROM conv AS c LEFT JOIN sess AS s ON s.rp = c.rp GROUP BY c.rp, c.cts) \
             , pt AS (SELECT n, k, vs, count() OVER () AS total FROM pick) \
             {out}"
        )
    } else {
        let dv = picked(&base, query.model, "dv");
        let (pc, keep) = match &base.slug {
            Some(slug) => (picked(&base, query.model, "cmp"), format!("pc = {slug}")),
            None => ("''".to_owned(), "1".to_owned()),
        };
        let out = output(
            &format!("SELECT if(n = 0, '{NONE_VALUE}', v) AS v, total FROM pt WHERE {keep}"),
            "",
            base.slug.is_some(),
        );
        format!(
            "{ctes}, pick AS (SELECT c.rp AS rp, countIf({w}) AS n, {dv} AS v, {pc} AS pc \
             FROM conv AS c LEFT JOIN sess AS s ON s.rp = c.rp GROUP BY c.rp, c.cts) \
             , pt AS (SELECT n, v, pc, count() OVER () AS total FROM pick) \
             {out}"
        )
    };
    Ok(CompiledAttribution {
        compiled: base.builder.finish_with(sql),
    })
}

/// One converting person with the touches of one campaign (the membership read).
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct TouchedSqlRow {
    /// The canonical person.
    #[serde(with = "clickhouse::serde::uuid")]
    pub person_id: uuid::Uuid,
    /// The first conversion, milliseconds since the epoch.
    pub converted_ms: i64,
    /// The earliest in-window session of the campaign.
    pub first_ms: i64,
    /// The latest in-window session of the campaign.
    pub last_ms: i64,
    /// In-window sessions of the campaign.
    pub touches: u64,
    /// The first in-window session is the campaign's.
    pub sourced: u8,
    /// The latest non-direct in-window session is the campaign's.
    pub last_non_direct: u8,
}

/// Compiles the person list behind `campaign` for the query's conversion: the same conversion,
/// window and consent rules as [`compile_attribution`], so the list and the aggregate reconcile
/// (`influenced` = every row, `sourced` and `last_non_direct` = rows with the flag).
///
/// # Errors
/// As [`compile_attribution`]; the query must name a campaign.
pub fn compile_touched(input: &AttributionInput<'_>) -> CompileResult<CompiledAttribution> {
    let campaign = campaign_slug(input.query)?
        .ok_or_else(|| fail("/campaign", "required", "name the campaign"))?;
    let base = base(input, Some(&campaign))?;
    let w = &base.in_window.clone();
    let ctes = &base.ctes.clone();
    let slug = base.slug.clone().unwrap_or_default();
    let hit = format!("{w} AND s.cmp = {slug}");
    let first = picked(&base, AttributionModel::First, "cmp");
    let lnd = picked(&base, AttributionModel::LastNonDirect, "cmp");
    let sql = format!(
        "{ctes}, pick AS (SELECT c.rp AS rp, c.cts AS cts, countIf({hit}) AS touches, \
         minIf(s.start, {hit}) AS ft, maxIf(s.start, {hit}) AS lt, \
         {first} = {slug} AS sourced, {lnd} = {slug} AS lnd \
         FROM conv AS c LEFT JOIN sess AS s ON s.rp = c.rp GROUP BY c.rp, c.cts) \
         SELECT rp AS person_id, toUnixTimestamp64Milli(cts) AS converted_ms, \
         toUnixTimestamp64Milli(ft) AS first_ms, toUnixTimestamp64Milli(lt) AS last_ms, \
         toUInt64(touches) AS touches, toUInt8(sourced) AS sourced, toUInt8(lnd) AS last_non_direct \
         FROM pick WHERE touches > 0 ORDER BY person_id ASC"
    );
    Ok(CompiledAttribution {
        compiled: base.builder.finish_with(sql),
    })
}

/// Shapes the statement's rows (it orders them); the shares sum to 1.
#[must_use]
pub fn shape_attribution(rows: &[AttributionSqlRow]) -> (Vec<AttributionRow>, u64) {
    let total = rows.first().map_or(0, |r| r.total);
    #[allow(clippy::cast_precision_loss)]
    let out = rows
        .iter()
        // The no-match row of a campaign filter carries only the total.
        .filter(|r| r.conversions > 0)
        .map(|r| AttributionRow {
            value: r.v.clone(),
            conversions: r.conversions,
            share: if total == 0 {
                0.0
            } else {
                r.conversions as f64 / total as f64
            },
        })
        .collect();
    (out, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_analytics_api::{EventRef, EventSelector, TimeRange};

    fn query(lookback: Option<u32>, properties: &[&str]) -> AttributionQuery {
        AttributionQuery {
            properties: properties.iter().map(|s| (*s).to_owned()).collect(),
            conversion: Some(EventRef {
                event: EventSelector::Name("signup".to_owned()),
                filters: Vec::new(),
            }),
            metric: None,
            filters: Vec::new(),
            campaign: None,
            model: AttributionModel::LastNonDirect,
            dimension: AttributionDimension::Channel,
            range: TimeRange::Last {
                last: "7d".parse().unwrap(),
            },
            lookback_days: lookback,
            explain: false,
            namespace: None,
        }
    }

    fn compile(q: &AttributionQuery) -> CompileResult<CompiledAttribution> {
        compile_with(q, None)
    }

    fn compile_with(
        q: &AttributionQuery,
        metric: Option<&MetricSpec>,
    ) -> CompileResult<CompiledAttribution> {
        let dbs = Dbs::new("a_db", "d_db").unwrap();
        compile_attribution(&AttributionInput {
            query: q,
            metric,
            dbs: &dbs,
            namespace: "acme",
            property_ids: vec![1, 2],
            property_slugs: [("web".to_owned(), 1_u16)].into_iter().collect(),
            from: "2026-10-01T00:00:00Z".parse().unwrap(),
            to: "2026-10-08T00:00:00Z".parse().unwrap(),
        })
    }

    #[test]
    fn the_lookback_is_one_to_one_eighty_days() {
        assert!(compile(&query(Some(0), &[])).is_err());
        assert!(compile(&query(Some(181), &[])).is_err());
        assert!(compile(&query(Some(180), &[])).is_ok());
        assert!(compile(&query(None, &[])).is_ok());
    }

    #[test]
    fn an_unknown_property_is_refused_at_its_pointer() {
        let e = compile(&query(None, &["web", "ghost"])).unwrap_err();
        assert_eq!(e.pointer, "/properties/1");
    }

    #[test]
    fn the_statement_counts_consented_persons_only() {
        let c = compile(&query(None, &[])).unwrap().compiled.sql;
        assert!(c.contains("consent_analytics IN ('granted', 'not_required')"));
        assert!(c.contains("a_db.person_overrides_dict"));
    }

    fn spec(kind: &str, unit: &str) -> MetricSpec {
        serde_json::from_value(serde_json::json!({
            "slug": "signups", "name": "Signups", "source": "web", "namespace": "acme",
            "type": kind, "unit": unit, "event": "signup_completed",
            "filters": [{"field": "properties.plan", "op": "eq", "value": "team"}],
        }))
        .unwrap()
    }

    fn metric_query(model: AttributionModel, campaign: Option<&str>) -> AttributionQuery {
        AttributionQuery {
            conversion: None,
            metric: Some(wrapt_analytics_api::MetricRef {
                key: "MET-1".to_owned(),
                version: 2,
            }),
            campaign: campaign.map(str::to_owned),
            model,
            ..query(None, &[])
        }
    }

    fn strings(c: &CompiledAttribution) -> Vec<String> {
        c.compiled
            .params
            .iter()
            .filter_map(|p| match &p.value {
                SqlValue::String(s) => Some(vec![s.clone()]),
                SqlValue::StringArray(v) => Some(v.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn influenced_credits_every_distinct_value_of_the_window() {
        let q = AttributionQuery {
            model: AttributionModel::Influenced,
            dimension: AttributionDimension::Campaign,
            ..query(None, &[])
        };
        let sql = compile(&q).unwrap().compiled.sql;
        assert!(sql.contains("groupUniqArrayIf(s.dv"), "{sql}");
        assert!(sql.contains("ARRAY JOIN arr AS v"), "{sql}");
        // A person without a session is `(none)`, and the share base is converting persons.
        assert!(sql.contains("['(none)']"), "{sql}");
        assert!(sql.contains("count() OVER ()"), "{sql}");
        // `first` picks one touch.
        let first = AttributionQuery {
            model: AttributionModel::First,
            ..q
        };
        let sql = compile(&first).unwrap().compiled.sql;
        assert!(sql.contains("argMinIf(s.dv"), "{sql}");
        assert!(!sql.contains("ARRAY JOIN"), "{sql}");
    }

    #[test]
    fn a_campaign_filters_by_the_picked_touch_or_by_any_session() {
        let influenced = AttributionQuery {
            model: AttributionModel::Influenced,
            campaign: Some(" Spring ".to_owned()),
            ..query(None, &[])
        };
        let c = compile(&influenced).unwrap();
        assert!(c.compiled.sql.contains("s.cmp = {p"), "{}", c.compiled.sql);
        assert!(c.compiled.sql.contains("WHERE k > 0"));
        // The slug is a bound, lower-cased parameter, never text in the statement.
        assert!(strings(&c).contains(&"spring".to_owned()));
        assert!(!c.compiled.sql.to_lowercase().contains("'spring'"));
        let first = AttributionQuery {
            model: AttributionModel::First,
            campaign: Some("spring".to_owned()),
            ..query(None, &[])
        };
        let sql = compile(&first).unwrap().compiled.sql;
        assert!(sql.contains("argMinIf(s.cmp"), "{sql}");
        assert!(sql.contains("WHERE pc = {p"), "{sql}");
        let last = AttributionQuery {
            campaign: Some("spring".to_owned()),
            ..query(None, &[])
        };
        assert!(
            compile(&last)
                .unwrap()
                .compiled
                .sql
                .contains("WHERE pc = {p")
        );
    }

    #[test]
    fn an_empty_or_long_campaign_is_refused() {
        for bad in ["", "   ", &"x".repeat(201)] {
            let q = AttributionQuery {
                campaign: Some(bad.to_owned()),
                ..query(None, &[])
            };
            assert_eq!(compile(&q).unwrap_err().pointer, "/campaign");
        }
    }

    #[test]
    fn the_none_value_and_consent_stay_without_a_campaign() {
        let sql = compile(&query(None, &[])).unwrap().compiled.sql;
        assert!(sql.contains("'(none)'"));
        assert!(sql.contains("WHERE 1"));
        assert_eq!(
            sql.matches("consent_analytics IN ('granted', 'not_required')")
                .count(),
            2
        );
    }

    #[test]
    fn exactly_one_of_conversion_and_metric() {
        let both = AttributionQuery {
            metric: metric_query(AttributionModel::First, None).metric,
            ..query(None, &[])
        };
        let s = spec("unique", "user");
        assert_eq!(
            compile_with(&both, Some(&s)).unwrap_err().pointer,
            "/conversion"
        );
        let neither = AttributionQuery {
            conversion: None,
            ..query(None, &[])
        };
        assert_eq!(compile(&neither).unwrap_err().code, "conversion_or_metric");
    }

    #[test]
    fn a_metric_conversion_takes_its_event_and_filters_from_the_pinned_spec() {
        let s = spec("unique", "user");
        let q = metric_query(AttributionModel::First, Some("spring"));
        let c = compile_with(&q, Some(&s)).unwrap();
        let names = strings(&c);
        assert!(names.contains(&"signup_completed".to_owned()), "{names:?}");
        assert!(names.contains(&"team".to_owned()), "{names:?}");
        // The metric must be resolved by the service.
        assert_eq!(compile(&q).unwrap_err().code, "metric_not_loaded");
    }

    #[test]
    fn only_a_unique_person_metric_is_a_campaign_conversion() {
        assert!(check_metric_shape(&spec("unique", "user")).is_ok());
        for (kind, unit) in [
            ("count", "user"),
            ("sum", "user"),
            ("mean", "user"),
            ("unique", "account"),
            ("unique", "visitor"),
            ("unique", "session"),
            ("unique", "company"),
            ("conversion", "user"),
            ("retention", "user"),
        ] {
            let why = check_metric_shape(&spec(kind, unit)).unwrap_err();
            assert!(why.contains("only"), "{kind}/{unit}: {why}");
            let q = metric_query(AttributionModel::First, None);
            let e = compile_with(&q, Some(&spec(kind, unit))).unwrap_err();
            assert_eq!(e.code, "unsupported_metric_shape");
            assert_eq!(e.pointer, "/metric");
        }
        let mut ratio = spec("ratio", "user");
        ratio.event = None;
        assert!(check_metric_shape(&ratio).is_err());
        let mut revenue = spec("unique", "user");
        revenue.source = MetricSource::Revenue;
        assert!(
            check_metric_shape(&revenue)
                .unwrap_err()
                .contains("Revenue")
        );
        let mut no_event = spec("unique", "user");
        no_event.event = None;
        assert!(check_metric_shape(&no_event).is_err());
    }

    #[test]
    fn the_person_list_needs_a_campaign_and_shares_the_conversion() {
        let s = spec("unique", "user");
        let dbs = Dbs::new("a_db", "d_db").unwrap();
        let input = |q: &AttributionQuery| {
            compile_touched(&AttributionInput {
                query: q,
                metric: Some(&s),
                dbs: &dbs,
                namespace: "acme",
                property_ids: vec![1],
                property_slugs: BTreeMap::new(),
                from: "2026-10-01T00:00:00Z".parse().unwrap(),
                to: "2026-10-08T00:00:00Z".parse().unwrap(),
            })
        };
        assert_eq!(
            input(&metric_query(AttributionModel::Influenced, None))
                .unwrap_err()
                .code,
            "required"
        );
        let list = input(&metric_query(AttributionModel::Influenced, Some("spring"))).unwrap();
        let agg = compile_with(
            &metric_query(AttributionModel::Influenced, Some("spring")),
            Some(&s),
        )
        .unwrap();
        // The same conversion and session CTEs, so the list and the aggregate count one set.
        let head = |sql: &str| sql[..sql.find("pick AS").unwrap()].to_owned();
        assert_eq!(head(&list.compiled.sql), head(&agg.compiled.sql));
        assert!(list.compiled.sql.contains("WHERE touches > 0"));
    }
}
