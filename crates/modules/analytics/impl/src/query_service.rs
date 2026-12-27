//! The read service (plan DT4 A10, D13 to D16): metric series, ad hoc queries, experiment
//! evaluation, `compile_unit_values` and the event catalog. Each method authorizes first (D15),
//! loads what it needs from Postgres in one short transaction, compiles with `compile::*`, runs
//! the statements through the [`Executor`](crate::exec::Executor), shapes the rows and caches the
//! shaped response.
//!
//! `data_through` of a query is the minimum of the per-property watermarks (`watermark.rs`) of the
//! properties it reads; it is computed here from the Postgres tables directly, so system use
//! (the stats engine) is never refused by the public watermark route's scope check.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_analytics_api::{
    AdHocQuery, AdHocResult, AnalyticsError, AttributionQuery, BreakdownQuery, CompiledUnitValues,
    DataThrough, EvaluateRequest, EvaluateResult, ExposureSource, ExposureWindow, Filter, FilterOp,
    FunnelQuery, FunnelUnit, LiveQuery, MetricEvaluation, MetricQueryRequest, MetricQueryResponse,
    MetricRef, MetricSource, MetricType, QueryMeta, QueryService, RetentionQuery, ReturnEvent,
    SeenEvent, SessionsQuery, SpecDuration, TimeRange, TrendQuery, UnitType, WebStatsQuery,
};
use wrapt_core::{Ctx, FieldError, Timestamp};

use crate::catalog::{LoadedMetric, may_read_module};
use crate::compile::attribution::{
    AttributionInput, AttributionSqlRow, compile_attribution, shape_attribution,
};
use crate::compile::funnel::{
    DropoffRow, DropoffTotalRow, FunnelInput, FunnelRow, SAME_MS_NOTE, compile_funnel_with,
    shape_dropoff, shape_funnel,
};
use crate::compile::metric::{MetricInput, compile_metric, definition_changes, shape_series};
use crate::compile::retention::{
    RetentionInput, RetentionRow, ReturnSelector, compile_retention, return_from_metric,
    shape_retention,
};
use crate::compile::trend::{
    BreakdownInput, BreakdownSqlRow, TrendInput, TrendRow, compare_range, compile_breakdown,
    compile_trend, shape_breakdown, shape_trend,
};
use crate::compile::unit_values::{
    ArmDayRow, ArmSumsRow, ArmUnitsRow, CountRow, EvaluateInput, MixedArmRow, PropertyRow,
    UnitValuesInput, compile_evaluate, compile_unit_values, data_through_of,
    exposure_properties_sql, raw_exposure_source, shape_arms, shape_diagnostics, shape_mixed_arm,
    shape_units_without_data,
};
use crate::compile::web::{
    LiveInput, LiveSqlRow, SessionsInput, SessionsSqlRow, WebDimEventRow, WebDimSessionRow,
    WebEventRow, WebInput, WebRows, WebSessionRow, compile_live, compile_sessions,
    compile_web_stats, shape_live, shape_sessions, shape_web_stats,
};
use crate::compile::{Compiled, Dbs, floor_minute, resolve_range};
use crate::exec::Caller;
use crate::exec::cache::{CacheKey, KeyParts, Kind, key as cache_key, ttl};
use crate::precompute::clear_units;
use crate::project::ANALYTICS;
use crate::service::Service;
use crate::watermark::{PropertyInfo, all_properties_in, watermarks};

/// The most metrics one evaluation takes.
const MAX_EVALUATE_METRICS: usize = 20;
/// The most events `GET /analytics/catalog/events` lists.
const MAX_SEEN_EVENTS: u32 = 1000;
const DAY_MS: i64 = 86_400_000;
/// How far back the live feed reads, and how far past "now" a client clock may run.
const LIVE_LOOKBACK_MS: i64 = DAY_MS;
const LIVE_SKEW_MS: i64 = 5 * 60_000;

fn invalid_one(error: FieldError) -> AnalyticsError {
    match error.code.as_str() {
        "revenue_unavailable" => AnalyticsError::RevenueUnavailable,
        _ => AnalyticsError::Invalid(vec![error]),
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> AnalyticsError {
    AnalyticsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn ms(ts: Timestamp) -> i64 {
    ts.as_jiff().as_millisecond()
}

fn from_ms(ms: i64) -> Timestamp {
    jiff::Timestamp::from_millisecond(ms)
        .map(Timestamp::from)
        .unwrap_or_else(|_| Timestamp::from(jiff::Timestamp::UNIX_EPOCH))
}

/// The statements of a web stats query, one after the other.
fn web_explain(compiled: &crate::compile::web::CompiledWebStats) -> String {
    let mut all = vec![
        explain_sql(&compiled.series_events),
        explain_sql(&compiled.series_sessions),
    ];
    for top in &compiled.tops {
        if let Some(events) = &top.events {
            all.push(explain_sql(events));
        }
        all.push(explain_sql(&top.sessions));
    }
    all.join("\n\n")
}

/// The SQL of an `explain` answer: the statement, then its parameters as comments.
fn explain_sql(compiled: &Compiled) -> String {
    let mut out = compiled.sql.clone();
    for p in &compiled.params {
        let value = serde_json::to_string(&p.value).unwrap_or_default();
        out.push_str(&format!("\n-- {} = {value}", p.name));
    }
    out
}

/// The properties a query reads and how far their data is complete.
pub(crate) struct Reach {
    pub(crate) property_ids: Vec<u16>,
    pub(crate) property_slugs: BTreeMap<String, u16>,
    pub(crate) through: Timestamp,
}

fn reach_of(
    properties: &[PropertyInfo],
    namespace: &str,
    marks: &[(u16, Timestamp)],
    now: Timestamp,
) -> Reach {
    let own: Vec<&PropertyInfo> = properties
        .iter()
        .filter(|p| p.namespace == namespace)
        .collect();
    let through = own
        .iter()
        .filter_map(|p| marks.iter().find(|(id, _)| *id == p.id).map(|(_, t)| *t))
        .min()
        .unwrap_or_else(|| from_ms(ms(now) - 120_000));
    Reach {
        property_ids: own.iter().map(|p| p.id).collect(),
        property_slugs: own.iter().map(|p| (p.slug.clone(), p.id)).collect(),
        through,
    }
}

fn str_value(filter: &Filter) -> Option<&str> {
    filter.value.as_ref().and_then(Value::as_str)
}

/// The namespace an ad hoc query reads: the explicit `namespace` field, else a `namespace`
/// equality filter, the namespace of a `property` equality filter, or the only namespace
/// there is. An explicit namespace that contradicts a filter is refused at `/namespace`.
fn namespace_of<'a>(
    explicit: Option<&str>,
    filters: &[Filter],
    properties: &'a [PropertyInfo],
) -> Result<(&'a str, Option<&'a PropertyInfo>), AnalyticsError> {
    let mut found: Option<(&'a str, Option<&'a PropertyInfo>)> = None;
    for f in filters.iter().filter(|f| f.op == FilterOp::Eq) {
        match (f.field.as_str(), str_value(f)) {
            ("namespace", Some(ns)) => {
                let hit = properties
                    .iter()
                    .find(|p| p.namespace == ns)
                    .map(|p| (p.namespace.as_str(), None));
                match hit {
                    Some(hit) => found = Some(hit),
                    None if explicit.is_some() => {
                        return Err(conflict(ns));
                    }
                    None => {
                        return Err(invalid(
                            "/filters",
                            "unknown_namespace",
                            "no property has that namespace",
                        ));
                    }
                }
            }
            ("property", Some(slug)) => {
                let hit = properties
                    .iter()
                    .find(|p| p.slug == slug)
                    .map(|p| (p.namespace.as_str(), Some(p)));
                match hit {
                    Some(hit) => found = Some(hit),
                    None => {
                        return Err(invalid(
                            "/filters",
                            "unknown_property",
                            "no property has that slug",
                        ));
                    }
                }
            }
            _ => continue,
        }
        break;
    }
    if let Some(name) = explicit {
        let Some(own) = properties.iter().find(|p| p.namespace == name) else {
            return Err(invalid(
                "/namespace",
                "unknown_namespace",
                "no property has that namespace",
            ));
        };
        return match found {
            Some((ns, _)) if ns != name => Err(conflict(ns)),
            Some(hit) => Ok(hit),
            None => Ok((own.namespace.as_str(), None)),
        };
    }
    if let Some(hit) = found {
        return Ok(hit);
    }
    let mut namespaces: Vec<&str> = properties.iter().map(|p| p.namespace.as_str()).collect();
    namespaces.sort_unstable();
    namespaces.dedup();
    match namespaces.as_slice() {
        [only] => Ok((only, None)),
        _ => Err(invalid(
            "/namespace",
            "namespace_required",
            "name the namespace with `namespace`, a filter `namespace eq <name>` or `property eq <slug>`",
        )),
    }
}

fn conflict(filter_namespace: &str) -> AnalyticsError {
    invalid(
        "/namespace",
        "namespace_conflict",
        &format!(
            "a filter reads the namespace `{filter_namespace}`, which differs from `namespace`"
        ),
    )
}

fn namespace_field(query: &AdHocQuery) -> Option<&str> {
    match query {
        AdHocQuery::Trend(q) => q.namespace.as_deref(),
        AdHocQuery::Breakdown(q) => q.namespace.as_deref(),
        AdHocQuery::Funnel(q) => q.namespace.as_deref(),
        AdHocQuery::Retention(q) => q.namespace.as_deref(),
        AdHocQuery::WebStats(q) => q.namespace.as_deref(),
        AdHocQuery::Sessions(q) => q.namespace.as_deref(),
        AdHocQuery::Live(q) => q.namespace.as_deref(),
        AdHocQuery::Attribution(q) => q.namespace.as_deref(),
    }
}

fn base_meta(freshness: Timestamp, query_id: String) -> QueryMeta {
    QueryMeta {
        version: None,
        freshness,
        sampled: false,
        query_id,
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

fn filters_of(query: &AdHocQuery) -> &[Filter] {
    match query {
        AdHocQuery::Trend(q) => &q.filters,
        AdHocQuery::Breakdown(q) => &q.filters,
        AdHocQuery::Funnel(q) => &q.filters,
        AdHocQuery::Retention(q) => &q.filters,
        AdHocQuery::WebStats(q) => &q.filters,
        AdHocQuery::Sessions(q) => &q.filters,
        AdHocQuery::Live(q) => &q.filters,
        AdHocQuery::Attribution(_) => &[],
    }
}

/// The range of a query; the live feed has none (it reads the last day).
fn range_of(query: &AdHocQuery) -> Option<&TimeRange> {
    match query {
        AdHocQuery::Trend(q) => Some(&q.range),
        AdHocQuery::Breakdown(q) => Some(&q.range),
        AdHocQuery::Funnel(q) => Some(&q.range),
        AdHocQuery::Retention(q) => Some(&q.range),
        AdHocQuery::WebStats(q) => Some(&q.range),
        AdHocQuery::Sessions(q) => Some(&q.range),
        AdHocQuery::Attribution(q) => Some(&q.range),
        AdHocQuery::Live(_) => None,
    }
}

fn timezone_of(query: &AdHocQuery) -> Option<&str> {
    match query {
        AdHocQuery::Trend(q) => q.timezone.as_deref(),
        AdHocQuery::Breakdown(q) => q.timezone.as_deref(),
        AdHocQuery::Funnel(q) => q.timezone.as_deref(),
        AdHocQuery::Retention(q) => q.timezone.as_deref(),
        AdHocQuery::WebStats(q) => q.timezone.as_deref(),
        AdHocQuery::Sessions(_) | AdHocQuery::Live(_) | AdHocQuery::Attribution(_) => None,
    }
}

fn explain_of(query: &AdHocQuery) -> bool {
    match query {
        AdHocQuery::Trend(q) => q.explain,
        AdHocQuery::Breakdown(q) => q.explain,
        AdHocQuery::Funnel(q) => q.explain,
        AdHocQuery::Retention(q) => q.explain,
        AdHocQuery::WebStats(q) => q.explain,
        AdHocQuery::Sessions(q) => q.explain,
        AdHocQuery::Live(q) => q.explain,
        AdHocQuery::Attribution(q) => q.explain,
    }
}

/// The query as JSON without its range (the range is in the key as rounded bounds).
fn normalised(query: &impl serde::Serialize) -> Value {
    let mut value = serde_json::to_value(query).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        map.remove("range");
    }
    value
}

impl Service {
    /// The ids of the properties the caller's projects reach, for a read that names no property;
    /// `None` when no project term applies (isolation off, the system principal). An unfiltered
    /// event read is constrained to these (ADR-0112): the events table has no project column.
    async fn reachable_property_ids(&self, cx: &Ctx) -> Result<Option<Vec<u16>>, AnalyticsError> {
        let term = Self::read_term(cx, ANALYTICS);
        if matches!(term, crate::project::Term::Legacy) {
            return Ok(None);
        }
        let mut tx = self.begin(cx).await?;
        let properties = all_properties_in(&mut tx, &term).await?;
        Ok(Some(properties.into_iter().map(|p| p.id).collect()))
    }
}

/// `property_id IN (...)` over reachable property ids (plain integers, so safe as text).
fn property_in(ids: &[u16]) -> String {
    let list: Vec<String> = ids.iter().map(u16::to_string).collect();
    format!("property_id IN ({})", list.join(", "))
}

impl Service {
    fn dbs(&self) -> Result<Dbs, AnalyticsError> {
        let handle = self.exec.clickhouse().ok_or(AnalyticsError::Unavailable)?;
        Dbs::from_handle(handle).map_err(invalid_one)
    }

    /// Revenue's published build watermark (plan D20): revenue-source metrics are answered only
    /// when a provider is plugged in and has a build.
    async fn revenue_through(&self, cx: &Ctx) -> Result<Timestamp, AnalyticsError> {
        let provider = self
            .revenue
            .as_ref()
            .ok_or(AnalyticsError::RevenueUnavailable)?;
        provider
            .data_through(cx)
            .await?
            .ok_or(AnalyticsError::RevenueUnavailable)
    }

    /// Product or web data (ad hoc queries and the event catalog).
    pub(crate) fn may_ad_hoc(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        self.enabled(cx)?;
        if may_read_module(cx, "product") || may_read_module(cx, "web") {
            Ok(())
        } else {
            Err(AnalyticsError::Forbidden)
        }
    }

    /// Refuses a query, request or definition that names a person-id field (`user_id`) unless the
    /// caller holds `analytics.pii`. One gate for every query kind and position.
    pub(crate) fn person_gate(
        &self,
        cx: &Ctx,
        shape: &impl serde::Serialize,
    ) -> Result<(), AnalyticsError> {
        if crate::fields::names_person_field(shape)
            && !cx
                .principal()
                .data_classes
                .contains(wrapt_core::principal::DataClass::AnalyticsPii)
        {
            return Err(AnalyticsError::Forbidden);
        }
        Ok(())
    }

    async fn cached<T: serde::de::DeserializeOwned>(&self, key: &CacheKey) -> Option<T> {
        self.exec.cache().get(key).await
    }

    async fn remember<T: serde::Serialize>(
        &self,
        key: CacheKey,
        value: &T,
        kind: Kind,
        to: Timestamp,
        now: Timestamp,
    ) {
        self.exec.cache().put(key, value, ttl(kind, to, now)).await;
    }

    /// The pinned metric of a campaign goal and the properties of its namespace, for the
    /// membership read ([`crate::campaign_touch`]).
    pub(crate) async fn goal_reach(
        &self,
        cx: &Ctx,
        key: &str,
        version: u32,
    ) -> Result<(LoadedMetric, Reach), AnalyticsError> {
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .load_metric(&mut tx, cx, key, Some(version), false)
            .await?;
        crate::compile::attribution::check_metric_shape(&loaded.spec)
            .map_err(AnalyticsError::UnsupportedMetricShape)?;
        let properties = all_properties_in(&mut tx, &Self::read_term(cx, ANALYTICS)).await?;
        let ids: Vec<u16> = properties
            .iter()
            .filter(|p| p.namespace == loaded.spec.namespace)
            .map(|p| p.id)
            .collect();
        let marks = self.marks(&mut tx, &properties, &ids, now).await?;
        let reach = reach_of(&properties, &loaded.spec.namespace, &marks, now);
        Ok((loaded, reach))
    }

    pub(crate) fn clickhouse_dbs(&self) -> Result<Dbs, AnalyticsError> {
        self.dbs()
    }

    /// Runs one compiled statement for the caller.
    pub(crate) async fn rows<T>(
        &self,
        caller: Caller,
        kind: &str,
        compiled: &Compiled,
    ) -> Result<crate::exec::Rows<T>, AnalyticsError>
    where
        T: clickhouse::Row + clickhouse::RowOwned + clickhouse::RowRead,
    {
        self.exec.rows(caller, kind, compiled).await
    }

    /// [`Service::rows`] without ClickHouse's query cache (the live feed).
    pub(crate) async fn rows_fresh<T>(
        &self,
        caller: Caller,
        kind: &str,
        compiled: &Compiled,
    ) -> Result<crate::exec::Rows<T>, AnalyticsError>
    where
        T: clickhouse::Row + clickhouse::RowOwned + clickhouse::RowRead,
    {
        self.exec.rows_fresh(caller, kind, compiled).await
    }

    /// The watermarks of the properties in `ids`.
    async fn marks(
        &self,
        tx: &mut wrapt_db::Tx,
        properties: &[PropertyInfo],
        ids: &[u16],
        now: Timestamp,
    ) -> Result<Vec<(u16, Timestamp)>, AnalyticsError> {
        let wanted: Vec<&PropertyInfo> =
            properties.iter().filter(|p| ids.contains(&p.id)).collect();
        watermarks(tx, &wanted, now).await
    }

    // -----------------------------------------------------------------------------------------
    // Metric series.

    async fn metric_series(
        &self,
        cx: &Ctx,
        key: &str,
        request: MetricQueryRequest,
    ) -> Result<MetricQueryResponse, AnalyticsError> {
        self.enabled(cx)?;
        self.person_gate(cx, &request)?;
        let now = cx.now();
        let (loaded, reach) = {
            let mut tx = self.begin(cx).await?;
            let loaded = self
                .load_metric(&mut tx, cx, key, request.version, true)
                .await?;
            let properties = all_properties_in(&mut tx, &Self::read_term(cx, ANALYTICS)).await?;
            let ids: Vec<u16> = properties
                .iter()
                .filter(|p| p.namespace == loaded.spec.namespace)
                .map(|p| p.id)
                .collect();
            let marks = self.marks(&mut tx, &properties, &ids, now).await?;
            let reach = reach_of(&properties, &loaded.spec.namespace, &marks, now);
            (loaded, reach)
        };
        let revenue = if loaded.source == MetricSource::Revenue {
            Some(self.revenue_through(cx).await?)
        } else {
            None
        };
        // The Revenue build bounds what a revenue metric may claim to be complete through.
        let reach = Reach {
            through: revenue.map_or(reach.through, |r| reach.through.min(r)),
            ..reach
        };
        if matches!(
            loaded.spec.metric_type,
            MetricType::Quantile | MetricType::TimeToEvent
        ) {
            return Err(AnalyticsError::UnsupportedMetricType(
                loaded.spec.metric_type.as_str().to_owned(),
            ));
        }
        let dbs = self.dbs()?;
        let (from, to) = resolve_range(&request.range, now, "/range").map_err(invalid_one)?;
        let grain = request.grain.unwrap_or(loaded.spec.grain);
        let timezone = request.timezone.as_deref().unwrap_or("UTC");

        let versions = [(loaded.key.clone(), loaded.version)];
        let query = json!({
            "metric": loaded.key, "grain": grain, "segments": request.segments,
            "filters": request.filters, "compare": request.compare,
            "timezone": timezone, "explain": request.explain,
            "revenue_through": revenue.map(ms),
        });
        let ck = cache_key(&KeyParts {
            kind: "metric",
            query: &query,
            versions: &versions,
            classes: cx.principal().data_classes,
            from,
            to,
        });
        if let Some(hit) = self.cached::<MetricQueryResponse>(&ck).await {
            return Ok(hit);
        }

        let caller = self.exec.caller(cx);
        let run = |from: Timestamp, to: Timestamp| {
            let input = MetricInput {
                spec: &loaded.spec,
                dbs: &dbs,
                property_ids: reach.property_ids.clone(),
                property_slugs: reach.property_slugs.clone(),
                segments: &request.segments,
                filters: &request.filters,
                grain,
                timezone,
                from,
                to,
            };
            compile_metric(&input).map_err(invalid_one)
        };
        // Compiled up front so a bad request is refused before anything is read.
        let compiled = run(from, to)?;
        let window = compiled.shape.window_minutes;
        let main = self
            .metric_rows(
                caller,
                "metric",
                &loaded,
                &request,
                grain,
                timezone,
                &dbs,
                (from, to),
                window,
                &run,
            )
            .await?;
        let mut shaped = shape_series(&compiled.shape, &main.rows, reach.through);
        clear_units(&mut shaped.series, &main.rolled_up);
        let compare = match request.compare {
            None => None,
            Some(kind) => {
                let (cfrom, cto) = compare_range(from, to, kind).map_err(invalid_one)?;
                let other = run(cfrom, cto)?;
                let rows = self
                    .metric_rows(
                        caller,
                        "metric_compare",
                        &loaded,
                        &request,
                        grain,
                        timezone,
                        &dbs,
                        (cfrom, cto),
                        window,
                        &run,
                    )
                    .await?;
                let mut series = shape_series(&other.shape, &rows.rows, reach.through).series;
                clear_units(&mut series, &rows.rolled_up);
                Some(series)
            }
        };

        let spec = &loaded.spec;
        let mut meta = base_meta(reach.through, main.query_id);
        meta.version = Some(loaded.version);
        meta.direction = Some(spec.direction);
        meta.format = Some(spec.format);
        meta.unit = Some(spec.unit);
        meta.data_class = (loaded.source == MetricSource::Revenue).then(|| "revenue".to_owned());
        meta.deprecated = loaded.deprecated;
        meta.definition_changes = definition_changes(&loaded.versions, from, to);
        meta.estimate = shaped.estimate;
        meta.cookieless_share = shaped.cookieless_share;
        meta.description = crate::catalog::describe::sentence(spec);
        // The caller has read access (checked above) and holds the metric's data class.
        meta.sql = request.explain.then(|| explain_sql(&compiled.compiled));
        let response = MetricQueryResponse {
            series: shaped.series,
            compare,
            meta,
        };
        self.remember(ck, &response, Kind::Series, to, now).await;
        Ok(response)
    }

    // -----------------------------------------------------------------------------------------
    // Ad hoc queries.

    async fn ad_hoc(&self, cx: &Ctx, query: AdHocQuery) -> Result<AdHocResult, AnalyticsError> {
        self.may_ad_hoc(cx)?;
        self.person_gate(cx, &query)?;
        let now = cx.now();
        let mut return_metric: Option<LoadedMetric> = None;
        let mut attribution_metric: Option<LoadedMetric> = None;
        let (namespace, timezone, reach) = {
            let mut tx = self.begin(cx).await?;
            let properties = all_properties_in(&mut tx, &Self::read_term(cx, ANALYTICS)).await?;
            // A metric conversion (C3 `attribution`): the pinned definition decides the events
            // and, without an explicit namespace, the namespace.
            if let AdHocQuery::Attribution(AttributionQuery {
                metric: Some(m), ..
            }) = &query
            {
                let loaded = self
                    .load_metric(&mut tx, cx, &m.key, Some(m.version), false)
                    .await?;
                crate::compile::attribution::check_metric_shape(&loaded.spec)
                    .map_err(AnalyticsError::UnsupportedMetricShape)?;
                attribution_metric = Some(loaded);
            }
            let metric_namespace = attribution_metric
                .as_ref()
                .map(|m| m.spec.namespace.as_str());
            if let (Some(asked), Some(of_metric)) = (namespace_field(&query), metric_namespace)
                && asked != of_metric
            {
                return Err(invalid(
                    "/namespace",
                    "namespace_conflict",
                    &format!("the metric reads the namespace `{of_metric}`"),
                ));
            }
            let (namespace, property) = namespace_of(
                namespace_field(&query).or(metric_namespace),
                filters_of(&query),
                &properties,
            )?;
            let namespace = namespace.to_owned();
            let timezone = timezone_of(&query)
                .map(str::to_owned)
                .or_else(|| property.map(|p| p.timezone.clone()))
                .unwrap_or_else(|| "UTC".to_owned());
            let ids: Vec<u16> = properties
                .iter()
                .filter(|p| p.namespace == namespace)
                .map(|p| p.id)
                .collect();
            let marks = self.marks(&mut tx, &properties, &ids, now).await?;
            let reach = reach_of(&properties, &namespace, &marks, now);
            if let AdHocQuery::Retention(RetentionQuery {
                return_event: ReturnEvent::Metric { metric },
                ..
            }) = &query
            {
                return_metric = Some(self.load_metric(&mut tx, cx, metric, None, false).await?);
            }
            (namespace, timezone, reach)
        };
        let dbs = self.dbs()?;
        let (from, to) = match range_of(&query) {
            Some(range) => resolve_range(range, now, "/range").map_err(invalid_one)?,
            None => (
                from_ms(ms(now) - LIVE_LOOKBACK_MS),
                from_ms(ms(now) + LIVE_SKEW_MS),
            ),
        };
        let versions: Vec<(String, u32)> = return_metric
            .iter()
            .chain(attribution_metric.iter())
            .map(|m| (m.key.clone(), m.version))
            .collect();
        let kind = match &query {
            AdHocQuery::Trend(_) => "trend",
            AdHocQuery::Breakdown(_) => "breakdown",
            AdHocQuery::Funnel(_) => "funnel",
            AdHocQuery::Retention(_) => "retention",
            AdHocQuery::WebStats(_) => "web_stats",
            AdHocQuery::Sessions(_) => "sessions",
            AdHocQuery::Live(_) => "live",
            AdHocQuery::Attribution(_) => "attribution",
        };
        let pii = cx
            .principal()
            .data_classes
            .contains(wrapt_core::principal::DataClass::AnalyticsPii);
        let body =
            json!({"namespace": namespace, "timezone": timezone, "query": normalised(&query)});
        let ck = cache_key(&KeyParts {
            kind,
            query: &body,
            versions: &versions,
            classes: cx.principal().data_classes,
            from,
            to,
        });
        // The live feed is never cached: its point is what happened a moment ago.
        let cacheable = !matches!(query, AdHocQuery::Live(_));
        if cacheable && let Some(hit) = self.cached::<AdHocResult>(&ck).await {
            return Ok(hit);
        }
        let caller = self.exec.caller(cx);
        let explain = explain_of(&query);
        let result = match &query {
            AdHocQuery::Trend(q) => {
                self.trend(
                    caller,
                    &dbs,
                    &namespace,
                    &timezone,
                    &reach,
                    q,
                    (from, to),
                    explain,
                )
                .await?
            }
            AdHocQuery::Breakdown(q) => {
                self.breakdown(caller, &dbs, &namespace, &reach, q, (from, to), explain)
                    .await?
            }
            AdHocQuery::Funnel(q) => {
                let mut result = self
                    .funnel(
                        caller,
                        &dbs,
                        &namespace,
                        &reach,
                        q,
                        (from, to),
                        explain,
                        pii,
                    )
                    .await?;
                self.name_dropoff(cx, &namespace, q.unit, pii, &mut result)
                    .await?;
                result
            }
            AdHocQuery::WebStats(q) => {
                self.web_stats(
                    caller,
                    &dbs,
                    &namespace,
                    &timezone,
                    &reach,
                    q,
                    (from, to),
                    explain,
                )
                .await?
            }
            AdHocQuery::Sessions(q) => {
                self.sessions(caller, &dbs, &namespace, &reach, q, (from, to), explain)
                    .await?
            }
            AdHocQuery::Attribution(q) => {
                let spec = attribution_metric.as_ref().map(|m| &m.spec);
                self.attribution(
                    caller,
                    &dbs,
                    &namespace,
                    &reach,
                    (q, spec),
                    (from, to),
                    explain,
                )
                .await?
            }
            AdHocQuery::Live(q) => {
                self.live(
                    caller,
                    &dbs,
                    &namespace,
                    &reach,
                    q,
                    (from, to),
                    explain,
                    pii,
                )
                .await?
            }
            AdHocQuery::Retention(q) => {
                let ret = match (&q.return_event, &return_metric) {
                    (ReturnEvent::Metric { .. }, Some(metric)) => {
                        return_from_metric(&metric.spec).map_err(invalid_one)?
                    }
                    (event, _) => ReturnSelector::of_event(event)
                        .map_err(invalid_one)?
                        .ok_or(AnalyticsError::Internal)?,
                };
                self.retention(
                    caller,
                    &dbs,
                    &namespace,
                    &timezone,
                    &reach,
                    q,
                    ret,
                    (from, to),
                    explain,
                )
                .await?
            }
        };
        if cacheable {
            self.remember(ck, &result, Kind::Series, to, now).await;
        }
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    async fn trend(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        timezone: &str,
        reach: &Reach,
        query: &TrendQuery,
        (from, to): (Timestamp, Timestamp),
        explain: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let run = |from: Timestamp, to: Timestamp| {
            compile_trend(&TrendInput {
                query,
                dbs,
                namespace,
                property_ids: reach.property_ids.clone(),
                property_slugs: reach.property_slugs.clone(),
                timezone,
                from,
                to,
            })
            .map_err(invalid_one)
        };
        let compiled = run(from, to)?;
        let main = self
            .rows::<TrendRow>(caller, "trend", &compiled.compiled)
            .await?;
        let series = shape_trend(&compiled.shape, &main.rows, reach.through);
        let compare = match query.compare {
            None => None,
            Some(kind) => {
                let (cfrom, cto) = compare_range(from, to, kind).map_err(invalid_one)?;
                let other = run(cfrom, cto)?;
                let rows = self
                    .rows::<TrendRow>(caller, "trend_compare", &other.compiled)
                    .await?;
                Some(shape_trend(&other.shape, &rows.rows, reach.through))
            }
        };
        let mut meta = base_meta(reach.through, main.query_id);
        meta.sql = explain.then(|| explain_sql(&compiled.compiled));
        Ok(AdHocResult::Trend {
            series,
            compare,
            meta,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn breakdown(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        reach: &Reach,
        query: &BreakdownQuery,
        (from, to): (Timestamp, Timestamp),
        explain: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let compiled = compile_breakdown(&BreakdownInput {
            query,
            dbs,
            namespace,
            property_ids: reach.property_ids.clone(),
            property_slugs: reach.property_slugs.clone(),
            from,
            to,
        })
        .map_err(invalid_one)?;
        let out = self
            .rows::<BreakdownSqlRow>(caller, "breakdown", &compiled.compiled)
            .await?;
        let mut meta = base_meta(reach.through, out.query_id);
        meta.sql = explain.then(|| explain_sql(&compiled.compiled));
        Ok(AdHocResult::Breakdown {
            rows: shape_breakdown(&compiled.shape, &out.rows),
            meta,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn funnel(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        reach: &Reach,
        query: &FunnelQuery,
        (from, to): (Timestamp, Timestamp),
        explain: bool,
        pii: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let compiled = compile_funnel_with(
            &FunnelInput {
                query,
                dbs,
                namespace,
                property_ids: reach.property_ids.clone(),
                property_slugs: reach.property_slugs.clone(),
                from,
                to,
            },
            pii,
        )
        .map_err(invalid_one)?;
        let out = self
            .rows::<FunnelRow>(caller, "funnel", &compiled.compiled)
            .await?;
        let mut meta = base_meta(reach.through, out.query_id);
        meta.notes = vec![SAME_MS_NOTE.to_owned()];
        meta.sql = explain.then(|| explain_sql(&compiled.compiled));
        let dropoff = match &compiled.dropoff {
            None => None,
            Some(d) => {
                let units = match &d.units {
                    Some(c) => {
                        self.rows::<DropoffRow>(caller, "funnel_dropoff", c)
                            .await?
                            .rows
                    }
                    None => Vec::new(),
                };
                let total = self
                    .rows::<DropoffTotalRow>(caller, "funnel_dropoff_total", &d.total)
                    .await?
                    .rows;
                if d.units.is_some() && !matches!(query.unit, FunnelUnit::Account) {
                    meta.data_class = Some("analytics.pii".to_owned());
                }
                if d.units.is_none() {
                    meta.notes.push(
                        "Drop-off ids for people and visitors need analytics.pii.".to_owned(),
                    );
                }
                Some(shape_dropoff(d, &units, &total))
            }
        };
        Ok(AdHocResult::Funnel {
            funnels: shape_funnel(&compiled.shape, &out.rows),
            dropoff,
            meta,
        })
    }

    /// Adds display names to the drop-off units (rule 6, DT6b I3): an account's name from the
    /// identity graph, for everyone who may run the query; a person's name, else email, only
    /// with `analytics.pii` (the units of a person list are empty without it). Visitors have no
    /// name. A unit without a stored name keeps `name: None`.
    async fn name_dropoff(
        &self,
        cx: &Ctx,
        namespace: &str,
        unit: FunnelUnit,
        pii: bool,
        result: &mut AdHocResult,
    ) -> Result<(), AnalyticsError> {
        let AdHocResult::Funnel {
            dropoff: Some(dropoff),
            ..
        } = result
        else {
            return Ok(());
        };
        if dropoff.units.is_empty() {
            return Ok(());
        }
        let keys: Vec<String> = dropoff.units.iter().map(|u| u.unit.clone()).collect();
        let names: std::collections::HashMap<String, String> = match unit {
            FunnelUnit::Account => {
                let mut tx = self.begin(cx).await?;
                let rows: Vec<(String, Option<String>)> = sqlx::query_as(
                    "SELECT account_id, name FROM analytics.account
                      WHERE namespace = $1 AND account_id = ANY($2)",
                )
                .bind(namespace)
                .bind(&keys)
                .fetch_all(&mut *tx)
                .await
                .map_err(crate::service::unavailable)?;
                rows.into_iter()
                    .filter_map(|(id, name)| Some((id, name.filter(|n| !n.trim().is_empty())?)))
                    .collect()
            }
            FunnelUnit::User if pii => {
                let ids: Vec<uuid::Uuid> = keys.iter().filter_map(|k| k.parse().ok()).collect();
                let mut tx = self.begin(cx).await?;
                let rows: Vec<(uuid::Uuid, Option<String>, Option<String>)> = sqlx::query_as(
                    "SELECT person_id, name, email FROM analytics.person
                      WHERE namespace = $1 AND person_id = ANY($2)",
                )
                .bind(namespace)
                .bind(&ids)
                .fetch_all(&mut *tx)
                .await
                .map_err(crate::service::unavailable)?;
                rows.into_iter()
                    .filter_map(|(id, name, email)| {
                        let shown = name
                            .filter(|n| !n.trim().is_empty())
                            .or_else(|| email.filter(|e| !e.trim().is_empty()))?;
                        Some((id.to_string(), shown))
                    })
                    .collect()
            }
            _ => return Ok(()),
        };
        for u in &mut dropoff.units {
            u.name = names.get(&u.unit).cloned();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn web_stats(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        timezone: &str,
        reach: &Reach,
        query: &WebStatsQuery,
        (from, to): (Timestamp, Timestamp),
        explain: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let compiled = compile_web_stats(&WebInput {
            query,
            dbs,
            namespace,
            property_ids: reach.property_ids.clone(),
            property_slugs: reach.property_slugs.clone(),
            timezone,
            from,
            to,
        })
        .map_err(invalid_one)?;
        let events = self
            .rows::<WebEventRow>(caller, "web_series", &compiled.series_events)
            .await?;
        let sessions = self
            .rows::<WebSessionRow>(caller, "web_series_sessions", &compiled.series_sessions)
            .await?;
        let mut tops = Vec::new();
        for top in &compiled.tops {
            let by_event = match &top.events {
                Some(c) => {
                    self.rows::<WebDimEventRow>(caller, "web_top_events", c)
                        .await?
                        .rows
                }
                None => Vec::new(),
            };
            let by_session = self
                .rows::<WebDimSessionRow>(caller, "web_top_sessions", &top.sessions)
                .await?
                .rows;
            tops.push((by_event, by_session));
        }
        let shaped = shape_web_stats(
            &compiled.shape,
            &WebRows {
                series_events: events.rows,
                series_sessions: sessions.rows,
                tops,
            },
        );
        let mut meta = base_meta(reach.through, events.query_id);
        meta.unit = Some(wrapt_analytics_api::MetricUnit::Visitor);
        meta.estimate = shaped.estimate;
        meta.cookieless_share = shaped.cookieless_share;
        if explain {
            meta.sql = Some(web_explain(&compiled));
        }
        Ok(AdHocResult::WebStats {
            series: shaped.series,
            top: shaped.top,
            meta,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn sessions(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        reach: &Reach,
        query: &SessionsQuery,
        (from, to): (Timestamp, Timestamp),
        explain: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let compiled = compile_sessions(&SessionsInput {
            query,
            dbs,
            namespace,
            property_ids: reach.property_ids.clone(),
            property_slugs: reach.property_slugs.clone(),
            from,
            to,
        })
        .map_err(invalid_one)?;
        let out = self
            .rows::<SessionsSqlRow>(caller, "sessions", &compiled.compiled)
            .await?;
        let mut meta = base_meta(reach.through, out.query_id);
        meta.unit = Some(wrapt_analytics_api::MetricUnit::Session);
        meta.sql = explain.then(|| explain_sql(&compiled.compiled));
        Ok(AdHocResult::Sessions {
            rows: shape_sessions(&out.rows),
            meta,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn attribution(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        reach: &Reach,
        (query, metric): (&AttributionQuery, Option<&wrapt_analytics_api::MetricSpec>),
        (from, to): (Timestamp, Timestamp),
        explain: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let compiled = compile_attribution(&AttributionInput {
            query,
            metric,
            dbs,
            namespace,
            property_ids: reach.property_ids.clone(),
            property_slugs: reach.property_slugs.clone(),
            from,
            to,
        })
        .map_err(invalid_one)?;
        let out = self
            .rows::<AttributionSqlRow>(caller, "attribution", &compiled.compiled)
            .await?;
        let (rows, total) = shape_attribution(&out.rows);
        let mut meta = base_meta(reach.through, out.query_id);
        meta.unit = Some(wrapt_analytics_api::MetricUnit::User);
        meta.sql = explain.then(|| explain_sql(&compiled.compiled));
        Ok(AdHocResult::Attribution { rows, total, meta })
    }

    #[allow(clippy::too_many_arguments)]
    async fn live(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        reach: &Reach,
        query: &LiveQuery,
        (from, to): (Timestamp, Timestamp),
        explain: bool,
        pii: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let compiled = compile_live(&LiveInput {
            query,
            dbs,
            namespace,
            property_ids: reach.property_ids.clone(),
            property_slugs: reach.property_slugs.clone(),
            from,
            to,
            with_ids: pii,
        })
        .map_err(invalid_one)?;
        let out = self
            .rows_fresh::<LiveSqlRow>(caller, "live", &compiled)
            .await?;
        let (events, cursor) = shape_live(&out.rows, pii, query.after.as_deref());
        let mut meta = base_meta(reach.through, out.query_id);
        meta.data_class = pii.then(|| "analytics.pii".to_owned());
        meta.sql = explain.then(|| explain_sql(&compiled));
        Ok(AdHocResult::Live {
            events,
            cursor,
            meta,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn retention(
        &self,
        caller: Caller,
        dbs: &Dbs,
        namespace: &str,
        timezone: &str,
        reach: &Reach,
        query: &RetentionQuery,
        ret: ReturnSelector,
        (from, to): (Timestamp, Timestamp),
        explain: bool,
    ) -> Result<AdHocResult, AnalyticsError> {
        let compiled = compile_retention(&RetentionInput {
            query,
            ret,
            dbs,
            namespace,
            property_ids: reach.property_ids.clone(),
            property_slugs: reach.property_slugs.clone(),
            timezone,
            from,
            to,
            data_through: reach.through,
        })
        .map_err(invalid_one)?;
        let out = self
            .rows::<RetentionRow>(caller, "retention", &compiled.compiled)
            .await?;
        let mut meta = base_meta(reach.through, out.query_id);
        meta.sql = explain.then(|| explain_sql(&compiled.compiled));
        Ok(AdHocResult::Retention {
            cohorts: shape_retention(&compiled.shape, &out.rows, reach.through),
            meta,
        })
    }

    // -----------------------------------------------------------------------------------------
    // Experiments.

    /// `data_through` of an evaluation of `metric`: the metric's properties and the exposures'.
    fn evaluation_through(
        properties: &[PropertyInfo],
        marks: &[(u16, Timestamp)],
        namespace: &str,
        exposure_ids: &[u16],
        now: Timestamp,
    ) -> Timestamp {
        let own: Vec<u16> = properties
            .iter()
            .filter(|p| p.namespace == namespace)
            .map(|p| p.id)
            .collect();
        data_through_of(marks, &own, exposure_ids).unwrap_or_else(|| from_ms(ms(now) - 120_000))
    }

    async fn exposure_properties(
        &self,
        caller: Caller,
        dbs: &Dbs,
        source: &ExposureSource,
    ) -> Result<Vec<u16>, AnalyticsError> {
        let compiled = exposure_properties_sql(dbs, source);
        let rows = self
            .rows::<PropertyRow>(caller, "exposure_properties", &compiled)
            .await?;
        Ok(rows.rows.into_iter().map(|r| r.property_id).collect())
    }

    async fn evaluation(
        &self,
        cx: &Ctx,
        experiment_key: &str,
        request: EvaluateRequest,
    ) -> Result<EvaluateResult, AnalyticsError> {
        self.enabled(cx)?;
        if !(may_read_module(cx, "ab") || may_read_module(cx, "product")) {
            return Err(AnalyticsError::Forbidden);
        }
        if request.metrics.is_empty() || request.metrics.len() > MAX_EVALUATE_METRICS {
            return Err(invalid(
                "/metrics",
                "invalid_metric_count",
                "an evaluation takes 1 to 20 metrics",
            ));
        }
        let now = cx.now();
        let (loaded, properties, marks) = {
            let mut tx = self.begin(cx).await?;
            let mut loaded = Vec::new();
            for metric in &request.metrics {
                loaded.push(
                    self.load_metric(&mut tx, cx, &metric.key, Some(metric.version), false)
                        .await?,
                );
            }
            let properties = all_properties_in(&mut tx, &Self::read_term(cx, ANALYTICS)).await?;
            let marks = self
                .marks(
                    &mut tx,
                    &properties,
                    &properties.iter().map(|p| p.id).collect::<Vec<_>>(),
                    now,
                )
                .await?;
            (loaded, properties, marks)
        };
        let revenue = if loaded.iter().any(|m| m.source == MetricSource::Revenue) {
            Some(self.revenue_through(cx).await?)
        } else {
            None
        };
        let dbs = self.dbs()?;
        let as_of = floor_minute(request.as_of);
        let versions: Vec<(String, u32)> =
            loaded.iter().map(|m| (m.key.clone(), m.version)).collect();
        let body = json!({
            "experiment": experiment_key, "phase": request.phase, "unit_type": request.unit_type,
            "cap": request.cap, "covariate": request.covariate,
            "revenue_through": revenue.map(ms),
        });
        let ck = cache_key(&KeyParts {
            kind: "evaluate",
            query: &body,
            versions: &versions,
            classes: cx.principal().data_classes,
            from: as_of,
            to: as_of,
        });
        if let Some(hit) = self.cached::<EvaluateResult>(&ck).await {
            return Ok(hit);
        }

        let caller = self.exec.caller(cx);
        let source = raw_exposure_source(
            &dbs,
            experiment_key,
            request.phase,
            request.unit_type,
            as_of,
        );
        let exposure_ids = self.exposure_properties(caller, &dbs, &source).await?;
        let mut metrics = Vec::new();
        let mut diagnostics = None;
        let mut overall: Option<Timestamp> = None;
        for (i, metric) in loaded.iter().enumerate() {
            let spec = &metric.spec;
            let window = exposure_window(spec, i)?;
            let mut through =
                Self::evaluation_through(&properties, &marks, &spec.namespace, &exposure_ids, now)
                    .min(as_of);
            if let Some(r) = revenue.filter(|_| metric.source == MetricSource::Revenue) {
                through = through.min(r);
            }
            overall = Some(overall.map_or(through, |o| o.min(through)));
            let own: Vec<&PropertyInfo> = properties
                .iter()
                .filter(|p| p.namespace == spec.namespace)
                .collect();
            let compiled = compile_evaluate(&EvaluateInput {
                values: UnitValuesInput {
                    spec,
                    dbs: &dbs,
                    unit_type: request.unit_type,
                    exposures: &source,
                    window,
                    pre_window: request.covariate.map(|c| c.pre_period),
                    data_through: through,
                    property_ids: own.iter().map(|p| p.id).collect(),
                    property_slugs: own.iter().map(|p| (p.slug.clone(), p.id)).collect(),
                },
                cap: request.cap,
            })
            .map_err(|e| prefix_pointer(e, &format!("/metrics/{i}")))?;
            let arms = self
                .rows::<ArmSumsRow>(caller, "evaluate_arms", &compiled.arms)
                .await?;
            if i == 0 {
                let days = self
                    .rows::<ArmDayRow>(caller, "evaluate_days", &compiled.exposures_per_day)
                    .await?;
                let crossed = self
                    .rows::<CountRow>(caller, "evaluate_crossovers", &compiled.crossovers)
                    .await?;
                diagnostics = Some(shape_diagnostics(
                    &days.rows,
                    crossed.rows.first().map_or(0, |r| r.units),
                ));
            }
            if let Some(mixed) = &compiled.mixed_arm {
                let rows = self
                    .rows::<MixedArmRow>(caller, "evaluate_mixed_arm", mixed)
                    .await?;
                if let Some(done) = diagnostics.take() {
                    diagnostics = Some(shape_mixed_arm(done, rows.rows.first()));
                }
            }
            let without = self
                .rows::<ArmUnitsRow>(
                    caller,
                    "evaluate_without_data",
                    &compiled.units_without_data,
                )
                .await?;
            metrics.push(MetricEvaluation {
                metric: MetricRef {
                    key: metric.key.clone(),
                    version: metric.version,
                },
                arms: shape_arms(&arms.rows, compiled.ratio, compiled.cuped),
                units_without_data: shape_units_without_data(&without.rows),
            });
        }
        let result = EvaluateResult {
            data_through: overall.unwrap_or(as_of),
            metrics,
            diagnostics: diagnostics.ok_or(AnalyticsError::Internal)?,
        };
        self.remember(ck, &result, Kind::Evaluation, as_of, now)
            .await;
        Ok(result)
    }

    async fn unit_values(
        &self,
        cx: &Ctx,
        metric: MetricRef,
        unit_type: UnitType,
        exposures: ExposureSource,
        window: ExposureWindow,
        pre_window: Option<SpecDuration>,
    ) -> Result<CompiledUnitValues, AnalyticsError> {
        self.enabled(cx)?;
        let now = cx.now();
        let (loaded, properties, marks) = {
            let mut tx = self.begin(cx).await?;
            let loaded = self
                .load_metric(&mut tx, cx, &metric.key, Some(metric.version), false)
                .await?;
            let properties = all_properties_in(&mut tx, &Self::read_term(cx, ANALYTICS)).await?;
            let marks = self
                .marks(
                    &mut tx,
                    &properties,
                    &properties.iter().map(|p| p.id).collect::<Vec<_>>(),
                    now,
                )
                .await?;
            (loaded, properties, marks)
        };
        let revenue = if loaded.source == MetricSource::Revenue {
            Some(self.revenue_through(cx).await?)
        } else {
            None
        };
        let dbs = self.dbs()?;
        // The only statements that run: which properties supplied the exposures.
        let exposure_ids = self
            .exposure_properties(self.exec.caller(cx), &dbs, &exposures)
            .await?;
        let spec = &loaded.spec;
        let mut through =
            Self::evaluation_through(&properties, &marks, &spec.namespace, &exposure_ids, now);
        if let Some(r) = revenue {
            through = through.min(r);
        }
        let own: Vec<&PropertyInfo> = properties
            .iter()
            .filter(|p| p.namespace == spec.namespace)
            .collect();
        compile_unit_values(&UnitValuesInput {
            spec,
            dbs: &dbs,
            unit_type,
            exposures: &exposures,
            window,
            pre_window,
            data_through: through,
            property_ids: own.iter().map(|p| p.id).collect(),
            property_slugs: own.iter().map(|p| (p.slug.clone(), p.id)).collect(),
        })
        .map_err(invalid_one)
    }

    // -----------------------------------------------------------------------------------------
    // The event catalog.

    /// Events seen in the last seven days with counts and first and last seen
    /// (`GET /analytics/catalog/events`), optionally of one namespace or property.
    ///
    /// # Errors
    /// Disabled, forbidden, an unknown property, `unavailable` or a store failure.
    pub async fn seen_events(
        &self,
        cx: &Ctx,
        namespace: Option<&str>,
        property: Option<&str>,
    ) -> Result<Vec<SeenEvent>, AnalyticsError> {
        self.may_ad_hoc(cx)?;
        let property_id = match property {
            None => None,
            Some(slug) => {
                let mut tx = self.begin(cx).await?;
                let properties =
                    all_properties_in(&mut tx, &Self::read_term(cx, ANALYTICS)).await?;
                Some(
                    properties
                        .iter()
                        .find(|p| p.slug == slug)
                        .map(|p| p.id)
                        .ok_or(AnalyticsError::NotFound)?,
                )
            }
        };
        let reachable = if property_id.is_none() {
            self.reachable_property_ids(cx).await?
        } else {
            None
        };
        if reachable.as_ref().is_some_and(Vec::is_empty) {
            return Ok(Vec::new());
        }
        let dbs = self.dbs()?;
        let since = from_ms(ms(floor_minute(cx.now())) - 7 * DAY_MS);
        let mut b = crate::compile::SqlBuilder::new();
        let mut wheres = vec![
            format!(
                "timestamp >= {}",
                b.param(wrapt_analytics_api::SqlValue::DateTime64(ms(since)))
            ),
            "is_bot = 0".to_owned(),
            "environment = 'production'".to_owned(),
            "consent_analytics != 'denied'".to_owned(),
        ];
        if let Some(ids) = &reachable {
            wheres.push(property_in(ids));
        }
        if let Some(ns) = namespace {
            wheres.push(format!(
                "namespace = {}",
                b.param(wrapt_analytics_api::SqlValue::String(ns.to_owned()))
            ));
        }
        if let Some(id) = property_id {
            wheres.push(format!(
                "property_id = {}",
                b.param(wrapt_analytics_api::SqlValue::UInt16(id))
            ));
        }
        let sql = format!(
            "SELECT event, toUInt64(count()) AS count, toInt64(toUnixTimestamp64Milli(min(timestamp))) AS first_ms, \
             toInt64(toUnixTimestamp64Milli(max(timestamp))) AS last_ms FROM {}.events WHERE {} \
             GROUP BY event ORDER BY count DESC, event LIMIT {MAX_SEEN_EVENTS}",
            dbs.analytics,
            wheres.join(" AND ")
        );
        let compiled = b.finish_with(sql);
        let out = self
            .rows::<SeenRow>(self.exec.caller(cx), "seen_events", &compiled)
            .await?;
        Ok(out
            .rows
            .into_iter()
            .map(|r| SeenEvent {
                event: r.event,
                count: r.count,
                first_seen: from_ms(r.first_ms),
                last_seen: from_ms(r.last_ms),
            })
            .collect())
    }
}

impl Service {
    /// The event catalog (`GET /analytics/catalog/events`, PA-FR-08): every registry definition
    /// of the namespace (all when none is given) and every event seen in the last seven days,
    /// with the registry's status, owner and description and the seven-day volume. Events the
    /// registry does not know are `registered: false`. Without ClickHouse only the registry
    /// answers, with no volumes. Most frequent first, then by name.
    ///
    /// # Errors
    /// Disabled, forbidden, an unknown property, `unavailable` or a store failure.
    pub async fn catalog_events(
        &self,
        cx: &Ctx,
        namespace: Option<&str>,
        property: Option<&str>,
    ) -> Result<Vec<wrapt_analytics_api::CatalogEvent>, AnalyticsError> {
        use wrapt_analytics_api::{CatalogEvent, ListEventDefinitions, RegistryService};
        self.may_ad_hoc(cx)?;
        let (property_id, property_namespace) = match property {
            None => (None, None),
            Some(slug) => {
                let mut tx = self.begin(cx).await?;
                let properties =
                    all_properties_in(&mut tx, &Self::read_term(cx, ANALYTICS)).await?;
                let found = properties
                    .iter()
                    .find(|p| p.slug == slug)
                    .ok_or(AnalyticsError::NotFound)?;
                (Some(found.id), Some(found.namespace.clone()))
            }
        };
        let namespace = namespace.map(str::to_owned).or(property_namespace);
        let reachable = if property_id.is_none() {
            self.reachable_property_ids(cx).await?
        } else {
            None
        };
        let definitions = RegistryService::list_definitions(
            self,
            cx,
            ListEventDefinitions {
                namespace: namespace.clone(),
                status: None,
            },
        )
        .await?;
        let mut by_key: BTreeMap<(String, String), CatalogEvent> = definitions
            .into_iter()
            .map(|d| {
                (
                    (d.namespace.clone(), d.name.clone()),
                    CatalogEvent {
                        namespace: d.namespace,
                        event: d.name,
                        registered: true,
                        status: Some(d.status),
                        description: d.description,
                        owner_id: d.owner_id,
                        property_count: u32::try_from(d.properties.len()).unwrap_or(u32::MAX),
                        volume_7d: 0,
                        count: 0,
                        first_seen: None,
                        last_seen: None,
                    },
                )
            })
            .collect();
        match self.dbs() {
            Err(AnalyticsError::Unavailable) => {}
            Err(e) => return Err(e),
            Ok(_) if reachable.as_ref().is_some_and(Vec::is_empty) => {}
            Ok(dbs) => {
                let since = from_ms(ms(floor_minute(cx.now())) - 7 * DAY_MS);
                let mut b = crate::compile::SqlBuilder::new();
                let mut wheres = vec![
                    format!(
                        "timestamp >= {}",
                        b.param(wrapt_analytics_api::SqlValue::DateTime64(ms(since)))
                    ),
                    "is_bot = 0".to_owned(),
                    "environment = 'production'".to_owned(),
                    "consent_analytics != 'denied'".to_owned(),
                ];
                if let Some(ids) = &reachable {
                    wheres.push(property_in(ids));
                }
                if let Some(ns) = &namespace {
                    wheres.push(format!(
                        "namespace = {}",
                        b.param(wrapt_analytics_api::SqlValue::String(ns.clone()))
                    ));
                }
                if let Some(id) = property_id {
                    wheres.push(format!(
                        "property_id = {}",
                        b.param(wrapt_analytics_api::SqlValue::UInt16(id))
                    ));
                }
                let sql = format!(
                    "SELECT namespace, event, toUInt64(count()) AS count, \
                     toInt64(toUnixTimestamp64Milli(min(timestamp))) AS first_ms, \
                     toInt64(toUnixTimestamp64Milli(max(timestamp))) AS last_ms \
                     FROM {}.events WHERE {} GROUP BY namespace, event \
                     ORDER BY count DESC, namespace, event LIMIT {MAX_SEEN_EVENTS}",
                    dbs.analytics,
                    wheres.join(" AND ")
                );
                let compiled = b.finish_with(sql);
                let out = self
                    .rows::<CatalogSeenRow>(self.exec.caller(cx), "catalog_events", &compiled)
                    .await?;
                for r in out.rows {
                    let entry = by_key
                        .entry((r.namespace.clone(), r.event.clone()))
                        .or_insert_with(|| CatalogEvent {
                            namespace: r.namespace.clone(),
                            event: r.event.clone(),
                            registered: false,
                            status: None,
                            description: String::new(),
                            owner_id: None,
                            property_count: 0,
                            volume_7d: 0,
                            count: 0,
                            first_seen: None,
                            last_seen: None,
                        });
                    entry.volume_7d = r.count;
                    entry.count = r.count;
                    entry.first_seen = Some(from_ms(r.first_ms));
                    entry.last_seen = Some(from_ms(r.last_ms));
                }
            }
        }
        let mut rows: Vec<CatalogEvent> = by_key.into_values().collect();
        rows.sort_by(|a, b| {
            b.volume_7d
                .cmp(&a.volume_7d)
                .then_with(|| a.namespace.cmp(&b.namespace))
                .then_with(|| a.event.cmp(&b.event))
        });
        Ok(rows)
    }
}

/// One row of the catalog's seen-events query.
#[derive(Debug, Clone, clickhouse::Row, serde::Deserialize)]
struct CatalogSeenRow {
    namespace: String,
    event: String,
    count: u64,
    first_ms: i64,
    last_ms: i64,
}

/// One row of the event catalog query.
#[derive(Debug, Clone, clickhouse::Row, serde::Deserialize)]
struct SeenRow {
    event: String,
    count: u64,
    first_ms: i64,
    last_ms: i64,
}

/// The exposure-anchored window of a metric in an experiment: its `experiment` block, else its
/// own window.
fn exposure_window(
    spec: &wrapt_analytics_api::MetricSpec,
    index: usize,
) -> Result<ExposureWindow, AnalyticsError> {
    if let Some(experiment) = spec.experiment {
        return Ok(ExposureWindow {
            window: experiment.window,
            require_full_window: experiment.require_full_window,
        });
    }
    match spec.window {
        Some(window) if window.from == wrapt_analytics_api::WindowFrom::Exposure => {
            Ok(ExposureWindow {
                window,
                require_full_window: false,
            })
        }
        _ => Err(invalid(
            &format!("/metrics/{index}"),
            "no_experiment_window",
            "the metric defines no `experiment` window to evaluate in an experiment",
        )),
    }
}

fn prefix_pointer(mut error: FieldError, prefix: &str) -> AnalyticsError {
    if error.code == "revenue_unavailable" {
        return AnalyticsError::RevenueUnavailable;
    }
    error.pointer = format!("{prefix}{}", error.pointer);
    AnalyticsError::Invalid(vec![error])
}

#[async_trait]
impl QueryService for Service {
    async fn data_through(&self, cx: &Ctx, property: &str) -> Result<DataThrough, AnalyticsError> {
        self.property_data_through(cx, property).await
    }

    async fn query_metric(
        &self,
        cx: &Ctx,
        key: &str,
        request: MetricQueryRequest,
    ) -> Result<MetricQueryResponse, AnalyticsError> {
        self.metric_series(cx, key, request).await
    }

    async fn query(&self, cx: &Ctx, query: AdHocQuery) -> Result<AdHocResult, AnalyticsError> {
        self.ad_hoc(cx, query).await
    }

    async fn evaluate(
        &self,
        cx: &Ctx,
        experiment_key: &str,
        request: EvaluateRequest,
    ) -> Result<EvaluateResult, AnalyticsError> {
        self.evaluation(cx, experiment_key, request).await
    }

    async fn compile_unit_values(
        &self,
        cx: &Ctx,
        metric: MetricRef,
        unit_type: UnitType,
        exposures: ExposureSource,
        window: ExposureWindow,
        pre_window: Option<SpecDuration>,
    ) -> Result<CompiledUnitValues, AnalyticsError> {
        self.unit_values(cx, metric, unit_type, exposures, window, pre_window)
            .await
    }
}
