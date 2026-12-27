//! Precomputed metric values (plan DT4 D19, reviews M3 to M5): `${analytics}.metric_daily` holds,
//! for every certified metric, the total and the values of its `precompute_segments` per bucket of
//! the metric's own grain (UTC buckets, `date` = bucket start).
//!
//! * **Writing.** `analytics.metric_daily_today` (every 15 minutes) recomputes yesterday and
//!   today, `analytics.metric_daily_nightly` (02:30 UTC) recomputes `window + 7 days`, and
//!   `analytics.metric_daily_backfill` (enqueued when a version is certified) fills the retained
//!   25 months in chunks. The values come from the same compiler as the raw path
//!   ([`compile_metric_top`], keeping 500 values per field and bucket, the rest as `other`), so
//!   the two paths cannot drift apart.
//! * **Generations (M4).** One refresh of one `(metric, version, segment_key, bucket)` writes its
//!   values with one `computed_at` and then a marker row (`segment_key` + `#gen`, empty
//!   `segment_value`), even when the bucket has no values. A reader keeps only the rows whose
//!   `computed_at` equals the latest marker of that bucket, so a value that vanished in a later
//!   run is not read. The values go in before the marker: a reader that sees a marker sees its
//!   values. The generation is not part of the table's sorting key, so a refresh that wrote
//!   values and failed before its marker can replace the committed generation's rows at
//!   compaction. A bucket is therefore valid only when no value row of its segment key is newer
//!   than its latest marker; otherwise it is computed from raw events, as a bucket without a
//!   marker is. This covers a refresh in flight as well.
//! * **Reading (M3, M5).** [`Service::metric_rows`] uses a stored bucket only when the version is
//!   the certified one, the request has no ad hoc filters, the zone is UTC, the segment is
//!   precomputed, the bucket lies fully inside the range, a marker exists, no value row is newer than
//!   it and the marker was written after the bucket (and its cohort window) had ended and
//!   settled. Coarser buckets are summed from days only for additive types. Every other bucket is computed from raw events
//!   in the same response.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::json;
use wrapt_analytics_api::{
    AnalyticsError, Grain, MeasureKind, MetricQueryRequest, MetricSource, MetricType, MetricUnit,
    Point, Series, SqlValue,
};
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::ENABLED;
use crate::catalog::LoadedMetric;
use crate::compile::metric::{
    CompiledMetric, MetricInput, MetricRow, TOP_SEGMENTS, bucket_end, bucket_start, bucket_starts,
    compile_metric_top,
};
use crate::compile::{Compiled, Dbs, SqlBuilder, exec_statement};
use crate::exec::Caller;
use crate::service::{AnalyticsDeps, Service, service, unavailable};
use crate::watermark::all_properties;

/// The kind of the job that recomputes yesterday and today.
pub const TODAY_KIND: &str = "analytics.metric_daily_today";
/// The kind of the nightly job.
pub const NIGHTLY_KIND: &str = "analytics.metric_daily_nightly";
/// The kind of the backfill job.
pub const BACKFILL_KIND: &str = "analytics.metric_daily_backfill";

/// Appended to a `segment_key` to name its generation markers.
pub const GEN_SUFFIX: &str = "#gen";
/// Values kept per field and bucket; the rest read `other`.
pub const MAX_VALUES: usize = 500;
/// A bucket is read from the store only when its marker was written this long after the bucket
/// (and its cohort window) ended, so late events had time to land.
pub const SETTLE_MINUTES: i64 = 60;
/// Extra days the nightly job recomputes beyond the longest cohort window.
const HORIZON_EXTRA_DAYS: i64 = 7;
/// The retention of the events table (ADR-0061): the backfill reaches back this far.
const RETAINED_DAYS: i64 = 25 * 31;

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;

fn ms(ts: Timestamp) -> i64 {
    ts.as_jiff().as_millisecond()
}

fn from_ms(value: i64) -> Timestamp {
    Timestamp::from(jiff::Timestamp::from_millisecond(value).unwrap_or(jiff::Timestamp::UNIX_EPOCH))
}

fn secs(ts: Timestamp) -> u32 {
    u32::try_from(ts.as_jiff().as_second()).unwrap_or(0)
}

fn date_of(ts: Timestamp) -> jiff::civil::Date {
    ts.as_jiff().to_zoned(TimeZone::UTC).date()
}

/// A string as a ClickHouse literal.
fn lit(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// What a precompute run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrecomputeReport {
    /// Certified metrics refreshed.
    pub metrics: u64,
    /// Generations written (one per metric, version, segment key and run).
    pub generations: u64,
    /// `metric/segment` pairs the compiler refused (a segment that no longer resolves).
    pub skipped: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Writing.

struct Target {
    metric: LoadedMetric,
    property_ids: Vec<u16>,
    property_slugs: BTreeMap<String, u16>,
}

fn window_minutes(spec: &wrapt_analytics_api::MetricSpec) -> u64 {
    spec.window.as_ref().map_or(0, |w| {
        w.offset
            .map_or(0, wrapt_analytics_api::SpecDuration::as_minutes)
            + w.length.as_minutes()
    })
}

impl Service {
    /// The certified product and web metrics with their version and properties; `only` narrows
    /// to one metric version (the backfill).
    async fn targets(
        &self,
        cx: &Ctx,
        only: Option<(&str, u32)>,
    ) -> Result<Vec<Target>, AnalyticsError> {
        let mut tx = self.begin(cx).await?;
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT key FROM analytics.metric
              WHERE status = 'certified' AND certified_version IS NOT NULL ORDER BY id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let properties = all_properties(&mut tx).await?;
        let mut out = Vec::new();
        for key in keys {
            if only.is_some_and(|(k, _)| k != key) {
                continue;
            }
            let metric = self.load_metric(&mut tx, cx, &key, None, false).await?;
            if only.is_some_and(|(_, v)| v != metric.version) {
                continue;
            }
            if metric.source == MetricSource::Revenue
                || !metric.spec.metric_type.is_supported()
                || metric.deprecated
            {
                continue;
            }
            let own: Vec<_> = properties
                .iter()
                .filter(|p| p.namespace == metric.spec.namespace)
                .collect();
            out.push(Target {
                property_ids: own.iter().map(|p| p.id).collect(),
                property_slugs: own.iter().map(|p| (p.slug.clone(), p.id)).collect(),
                metric,
            });
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(out)
    }
}

fn dates_array(starts: &[Timestamp]) -> String {
    starts
        .iter()
        .map(|s| format!("toDate('{}')", date_of(*s)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Writes one generation of every segment key of `target` for the whole buckets in
/// `[from, to)`. Returns the generations written.
async fn refresh(
    ch: &ClickHouse,
    dbs: &Dbs,
    target: &Target,
    from: Timestamp,
    to: Timestamp,
    computed: Timestamp,
    report: &mut PrecomputeReport,
) -> Result<(), AnalyticsError> {
    let spec = &target.metric.spec;
    let grain = spec.grain;
    let starts = bucket_starts(from, to, grain, "UTC").map_err(|_| AnalyticsError::Internal)?;
    let (Some(first), Some(last)) = (starts.first(), starts.last()) else {
        return Ok(());
    };
    let Some(end) = bucket_end(*last, grain, "UTC") else {
        return Ok(());
    };
    let key = lit(&target.metric.key);
    let version = target.metric.version;
    let computed_at = format!("fromUnixTimestamp64Milli({}, 'UTC')", ms(computed));
    let fields: Vec<Option<&String>> = std::iter::once(None)
        .chain(target.metric.precompute_segments.iter().map(Some))
        .collect();
    for field in fields {
        let segments: Vec<String> = field.cloned().into_iter().collect();
        let segment_key = field.map_or("", String::as_str);
        let input = MetricInput {
            spec,
            dbs,
            property_ids: target.property_ids.clone(),
            property_slugs: target.property_slugs.clone(),
            segments: &segments,
            filters: &[],
            grain,
            timezone: "UTC",
            from: *first,
            to: end,
        };
        let compiled = match compile_metric_top(&input, MAX_VALUES) {
            Ok(compiled) => compiled,
            Err(error) => {
                tracing::warn!(
                    metric = %target.metric.key, segment = segment_key, error = ?error,
                    "a precomputed segment does not compile; it is read from raw events"
                );
                report
                    .skipped
                    .push(format!("{}/{segment_key}", target.metric.key));
                continue;
            }
        };
        let columns = "(metric_key, metric_version, date, segment_key, segment_value, numerator, \
                       denominator, units, computed_at)";
        let values = Compiled {
            sql: format!(
                "INSERT INTO `{db}`.metric_daily {columns} \
                 SELECT {key}, {version}, toDate(toDateTime(bucket, 'UTC')), {segment}, sa, \
                        numerator, denominator, units, {computed_at} FROM ({inner})",
                db = dbs.analytics,
                segment = lit(segment_key),
                inner = compiled.compiled.sql,
            ),
            params: compiled.compiled.params,
        };
        exec_statement(ch, &values).await.map_err(unavailable)?;
        let marker = Compiled {
            sql: format!(
                "INSERT INTO `{db}`.metric_daily {columns} \
                 SELECT {key}, {version}, d, {segment}, '', 0, 0, 0, {computed_at} \
                 FROM (SELECT arrayJoin([{dates}]) AS d)",
                db = dbs.analytics,
                segment = lit(&format!("{segment_key}{GEN_SUFFIX}")),
                dates = dates_array(&starts),
            ),
            params: Vec::new(),
        };
        exec_statement(ch, &marker).await.map_err(unavailable)?;
        report.generations += 1;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Span {
    /// Yesterday and today.
    Recent,
    /// The longest cohort window plus seven days.
    Horizon,
}

fn span_of(
    span: Span,
    spec: &wrapt_analytics_api::MetricSpec,
    now: Timestamp,
) -> Option<(Timestamp, Timestamp)> {
    let earliest = match span {
        Span::Recent => ms(now) - ms(now).rem_euclid(DAY_MS) - DAY_MS,
        Span::Horizon => {
            let days = i64::try_from(window_minutes(spec).div_ceil(1440)).unwrap_or(0)
                + HORIZON_EXTRA_DAYS;
            ms(now) - days * DAY_MS
        }
    };
    let from = bucket_start(from_ms(earliest), spec.grain, "UTC").ok()?;
    let to = bucket_end(
        bucket_start(now, spec.grain, "UTC").ok()?,
        spec.grain,
        "UTC",
    )?;
    Some((from, to))
}

async fn run_span(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    span: Span,
) -> Result<PrecomputeReport, AnalyticsError> {
    crate::fence::check(&deps.db, cx).await?;
    let mut report = PrecomputeReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let svc = service(deps.clone());
    let dbs = Dbs::from_handle(ch).map_err(|_| AnalyticsError::Internal)?;
    let now = cx.now();
    for target in svc.targets(cx, None).await? {
        let Some((from, to)) = span_of(span, &target.metric.spec, now) else {
            continue;
        };
        refresh(ch, &dbs, &target, from, to, now, &mut report).await?;
        report.metrics += 1;
    }
    Ok(report)
}

/// Recomputes yesterday and today of every certified metric (`analytics.metric_daily_today`).
///
/// # Errors
/// A store or ClickHouse failure.
pub async fn run_metric_daily_today(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<PrecomputeReport, AnalyticsError> {
    run_span(deps, cx, Span::Recent).await
}

/// Recomputes `longest window + 7 days` of every certified metric
/// (`analytics.metric_daily_nightly`).
///
/// # Errors
/// A store or ClickHouse failure.
pub async fn run_metric_daily_nightly(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<PrecomputeReport, AnalyticsError> {
    run_span(deps, cx, Span::Horizon).await
}

/// Fills the retained history of one certified version, a chunk of buckets at a time
/// (`analytics.metric_daily_backfill`). A version that is no longer the certified one is skipped.
///
/// # Errors
/// A store or ClickHouse failure.
pub async fn run_metric_daily_backfill(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    key: &str,
    version: u32,
) -> Result<PrecomputeReport, AnalyticsError> {
    crate::fence::check(&deps.db, cx).await?;
    let mut report = PrecomputeReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let svc = service(deps.clone());
    let dbs = Dbs::from_handle(ch).map_err(|_| AnalyticsError::Internal)?;
    let now = cx.now();
    for target in svc.targets(cx, Some((key, version))).await? {
        let grain = target.metric.spec.grain;
        let Some(end) = bucket_end(
            bucket_start(now, grain, "UTC").map_err(|_| AnalyticsError::Internal)?,
            grain,
            "UTC",
        ) else {
            continue;
        };
        let begin = bucket_start(from_ms(ms(now) - RETAINED_DAYS * DAY_MS), grain, "UTC")
            .map_err(|_| AnalyticsError::Internal)?;
        let starts =
            bucket_starts(begin, end, grain, "UTC").map_err(|_| AnalyticsError::Internal)?;
        let chunk = match grain {
            Grain::Day => 31,
            Grain::Week => 5,
            Grain::Month => 1,
        };
        for buckets in starts.chunks(chunk) {
            let (Some(first), Some(last)) = (buckets.first(), buckets.last()) else {
                continue;
            };
            let Some(to) = bucket_end(*last, grain, "UTC") else {
                continue;
            };
            refresh(ch, &dbs, &target, *first, to, now, &mut report).await?;
        }
        report.metrics += 1;
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// The jobs.

#[derive(Clone, Copy)]
enum Mode {
    Today,
    Nightly,
    Backfill,
}

#[derive(Deserialize)]
struct BackfillArgs {
    key: String,
    version: u32,
}

struct Precompute {
    deps: AnalyticsDeps,
    mode: Mode,
}

impl JobHandler for Precompute {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            let args = match self.mode {
                Mode::Backfill => Some(job.args::<BackfillArgs>()?),
                _ => None,
            };
            let work = async {
                match (self.mode, &args) {
                    (Mode::Today, _) => run_metric_daily_today(&self.deps, &cx).await,
                    (Mode::Nightly, _) => run_metric_daily_nightly(&self.deps, &cx).await,
                    (Mode::Backfill, Some(a)) => {
                        run_metric_daily_backfill(&self.deps, &cx, &a.key, a.version).await
                    }
                    (Mode::Backfill, None) => Err(AnalyticsError::Internal),
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => result.map(|report| {
                    tracing::debug!(?report, "analytics metric_daily run");
                }).map_err(|e| {
                    tracing::error!(error = %e, "analytics metric_daily run failed");
                    JobError::retryable("the metric_daily run failed")
                }),
            }
        })
    }
}

fn job(
    deps: AnalyticsDeps,
    kind: &'static str,
    mode: Mode,
    max_attempts: u32,
    minutes: u64,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind,
            queue: "maintenance",
            max_attempts,
            timeout: Duration::from_secs(minutes * 60),
            critical: false,
        },
        Arc::new(Precompute { deps, mode }),
    )
}

/// `analytics.metric_daily_today`.
#[must_use]
pub fn metric_daily_today_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, TODAY_KIND, Mode::Today, 1, 10)
}

/// `analytics.metric_daily_nightly`.
#[must_use]
pub fn metric_daily_nightly_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, NIGHTLY_KIND, Mode::Nightly, 1, 60)
}

/// `analytics.metric_daily_backfill`.
#[must_use]
pub fn metric_daily_backfill_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, BACKFILL_KIND, Mode::Backfill, 3, 60)
}

fn schedule(kind: &'static str, cron: &'static str) -> StaticSchedule {
    StaticSchedule {
        name: kind,
        cron,
        timezone: "UTC",
        kind,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// Every 15 minutes.
#[must_use]
pub fn metric_daily_today_schedule() -> StaticSchedule {
    schedule(TODAY_KIND, "*/15 * * * *")
}

/// Nightly at 02:30 UTC.
#[must_use]
pub fn metric_daily_nightly_schedule() -> StaticSchedule {
    schedule(NIGHTLY_KIND, "30 2 * * *")
}

/// The job draft certification enqueues in its own transaction.
#[must_use]
pub(crate) fn backfill_draft(key: &str, version: u32) -> wrapt_jobs::JobDraft {
    wrapt_jobs::JobDraft::new(BACKFILL_KIND, &json!({"key": key, "version": version}))
        .unique_key(&format!("{BACKFILL_KIND}:{key}:{version}"))
}

// ---------------------------------------------------------------------------------------------
// Reading.

/// Whether the stored buckets can answer the request at all (M5): the certified version, no
/// ad hoc filters, UTC, at most one precomputed segment, and a grain the stored one gives.
#[must_use]
pub(crate) fn eligible(
    loaded: &LoadedMetric,
    request: &MetricQueryRequest,
    grain: Grain,
    timezone: &str,
) -> bool {
    let spec = &loaded.spec;
    let segments_ok = match request.segments.as_slice() {
        [] => true,
        [one] => loaded.precompute_segments.contains(one),
        _ => false,
    };
    let grain_ok = grain == spec.grain || (spec.grain == Grain::Day && additive(spec));
    loaded.certified
        && request.filters.is_empty()
        && timezone == "UTC"
        && segments_ok
        && grain_ok
        // A multi-day visitor bucket is an estimate when cookie-less keys are counted (D8); the
        // store keeps no cookie-less count.
        && (spec.unit != MetricUnit::Visitor || grain == Grain::Day)
}

/// Whether buckets of the type add up to a coarser bucket.
#[must_use]
pub(crate) fn additive(spec: &wrapt_analytics_api::MetricSpec) -> bool {
    let adds = |m: &Option<wrapt_analytics_api::Measure>| {
        m.as_ref()
            .is_some_and(|m| matches!(m.kind, MeasureKind::Count | MeasureKind::Sum))
    };
    match spec.metric_type {
        MetricType::Count | MetricType::Sum | MetricType::Conversion | MetricType::Retention => {
            true
        }
        MetricType::Ratio => adds(&spec.numerator) && adds(&spec.denominator),
        _ => false,
    }
}

/// Rows read from the store, as a metric series reads them.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, Deserialize)]
struct StoredRow {
    d: u32,
    sa: String,
    numerator: f64,
    denominator: f64,
    units: u64,
}

#[derive(Debug, Clone, PartialEq, clickhouse::Row, Deserialize)]
struct MarkRow {
    d: u32,
    /// The latest marker of the bucket.
    ca: i64,
    /// The latest value row of the bucket (0 when it has none).
    va: i64,
}

/// The rows of a metric query and where they came from.
pub(crate) struct Fetched {
    pub rows: Vec<MetricRow>,
    pub query_id: String,
    /// Bucket starts (unix seconds) summed from days: their `units` are unknown.
    pub rolled_up: BTreeSet<u32>,
}

/// Clears `units` of the points of rolled-up buckets.
pub(crate) fn clear_units(series: &mut [Series], rolled_up: &BTreeSet<u32>) {
    for point in series.iter_mut().flat_map(|s| s.points.iter_mut()) {
        let Point { t, units, .. } = point;
        if rolled_up.contains(&secs(*t)) {
            *units = None;
        }
    }
}

struct Wanted {
    start: Timestamp,
    end: Timestamp,
    /// Stored buckets (starts) that make it up; empty when it is not fully inside the range.
    parts: Vec<Timestamp>,
}

fn stored_sql(
    dbs: &Dbs,
    b: &mut SqlBuilder,
    loaded: &LoadedMetric,
    field: &str,
    lo: Timestamp,
    hi: Timestamp,
    values: bool,
) -> String {
    let key = b.param(SqlValue::String(loaded.key.clone()));
    let version = b.param(SqlValue::UInt64(u64::from(loaded.version)));
    let lo = b.param(SqlValue::String(date_of(lo).to_string()));
    let hi = b.param(SqlValue::String(date_of(hi).to_string()));
    let gen_key = b.param(SqlValue::String(format!("{field}{GEN_SUFFIX}")));
    let table = format!("`{}`.metric_daily", dbs.analytics);
    let range = format!(
        "metric_key = {key} AND metric_version = {version} AND date >= toDate({lo}) \
         AND date < toDate({hi})"
    );
    let seg = b.param(SqlValue::String(field.to_owned()));
    if !values {
        // The latest marker and the latest value row of each bucket: a bucket whose values are
        // newer than its marker belongs to a refresh that has not published (M1).
        return format!(
            "SELECT toUInt32(toUnixTimestamp(toDateTime(date, 'UTC'))) AS d, \
             toInt64(toUnixTimestamp64Milli(maxIf(computed_at, segment_key = {gen_key}))) AS ca, \
             toInt64(toUnixTimestamp64Milli(maxIf(computed_at, segment_key = {seg}))) AS va \
             FROM {table} WHERE {range} AND segment_key IN ({gen_key}, {seg}) GROUP BY date"
        );
    }
    format!(
        "SELECT toUInt32(toUnixTimestamp(toDateTime(v.date, 'UTC'))) AS d, v.segment_value AS sa, \
         v.numerator AS numerator, v.denominator AS denominator, v.units AS units \
         FROM {table} AS v INNER JOIN (SELECT date, max(computed_at) AS ca FROM {table} \
         WHERE {range} AND segment_key = {gen_key} GROUP BY date) AS g \
         ON v.date = g.date AND v.computed_at = g.ca \
         WHERE v.metric_key = {key} AND v.metric_version = {version} AND v.segment_key = {seg} \
         AND v.date >= toDate({lo}) AND v.date < toDate({hi})"
    )
}

impl Service {
    /// The rows of a metric query over `[from, to)`: stored buckets where they are valid, raw
    /// events for the rest, or raw events alone when the stored values cannot answer. `raw`
    /// compiles the raw query of a range.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(crate) async fn metric_rows(
        &self,
        caller: Caller,
        kind: &str,
        loaded: &LoadedMetric,
        request: &MetricQueryRequest,
        grain: Grain,
        timezone: &str,
        dbs: &Dbs,
        range: (Timestamp, Timestamp),
        window_minutes: u64,
        raw: &(dyn Fn(Timestamp, Timestamp) -> Result<CompiledMetric, AnalyticsError> + Sync),
    ) -> Result<Fetched, AnalyticsError> {
        let (from, to) = range;
        let all_raw = || async {
            let compiled = raw(from, to)?;
            let done = self
                .rows::<MetricRow>(caller, kind, &compiled.compiled)
                .await?;
            Ok::<_, AnalyticsError>(Fetched {
                rows: done.rows,
                query_id: done.query_id,
                rolled_up: BTreeSet::new(),
            })
        };
        if !eligible(loaded, request, grain, timezone) {
            return all_raw().await;
        }
        let stored = loaded.spec.grain;
        let starts = bucket_starts(from, to, grain, "UTC").map_err(|_| AnalyticsError::Internal)?;
        let mut wanted = Vec::new();
        for start in starts {
            let Some(end) = bucket_end(start, grain, "UTC") else {
                return all_raw().await;
            };
            let mut parts = Vec::new();
            if start >= from && end <= to {
                if grain == stored {
                    parts.push(start);
                } else {
                    let mut day = start;
                    while day < end {
                        parts.push(day);
                        day = from_ms(ms(day) + DAY_MS);
                    }
                }
            }
            wanted.push(Wanted { start, end, parts });
        }
        let (Some(lo), Some(hi)) = (
            wanted.iter().find(|w| !w.parts.is_empty()).map(|w| w.start),
            wanted
                .iter()
                .rev()
                .find(|w| !w.parts.is_empty())
                .map(|w| w.end),
        ) else {
            return all_raw().await;
        };
        let field = request.segments.first().map_or("", String::as_str);

        let mut b = SqlBuilder::new();
        let sql = stored_sql(dbs, &mut b, loaded, field, lo, hi, false);
        let marks = self
            .rows::<MarkRow>(caller, "metric_daily", &b.finish_with(sql))
            .await?;
        let mut b = SqlBuilder::new();
        let sql = stored_sql(dbs, &mut b, loaded, field, lo, hi, true);
        let values = self
            .rows::<StoredRow>(caller, "metric_daily", &b.finish_with(sql))
            .await?;

        // A stored bucket is valid when its marker was written after the bucket, its cohort
        // window and the settling time had passed, and no value row is newer than the marker
        // (an interrupted or running refresh; M1).
        let settle_ms = SETTLE_MINUTES * MINUTE_MS;
        let window_ms = i64::try_from(window_minutes).unwrap_or(0) * MINUTE_MS;
        let marked: BTreeMap<u32, (i64, i64)> =
            marks.rows.iter().map(|m| (m.d, (m.ca, m.va))).collect();
        let valid = |part: Timestamp| -> bool {
            let Some(end) = bucket_end(part, stored, "UTC") else {
                return false;
            };
            marked
                .get(&secs(part))
                .is_some_and(|(ca, va)| *va <= *ca && *ca >= ms(end) + window_ms + settle_ms)
        };
        let usable: Vec<bool> = wanted
            .iter()
            .map(|w| !w.parts.is_empty() && w.parts.iter().all(|p| valid(*p)))
            .collect();
        if !usable.iter().any(|u| *u) {
            return all_raw().await;
        }

        // Sum the stored values into the wanted buckets.
        let mut owner: BTreeMap<u32, u32> = BTreeMap::new();
        for (w, ok) in wanted.iter().zip(&usable) {
            if *ok {
                for part in &w.parts {
                    owner.insert(secs(*part), secs(w.start));
                }
            }
        }
        let mut sums: BTreeMap<(u32, String), (f64, f64, u64)> = BTreeMap::new();
        for row in &values.rows {
            let Some(bucket) = owner.get(&row.d) else {
                continue;
            };
            let slot = sums.entry((*bucket, row.sa.clone())).or_default();
            slot.0 += row.numerator;
            slot.1 += row.denominator;
            slot.2 += row.units;
        }
        // More values than a raw query keeps would be folded differently there.
        let distinct: BTreeSet<&str> = sums.keys().map(|(_, sa)| sa.as_str()).collect();
        if distinct.contains("other") || distinct.len() > TOP_SEGMENTS {
            return all_raw().await;
        }
        let rolled_up: BTreeSet<u32> = if grain == stored {
            BTreeSet::new()
        } else {
            wanted
                .iter()
                .zip(&usable)
                .filter(|(_, ok)| **ok)
                .map(|(w, _)| secs(w.start))
                .collect()
        };
        let mut rows: Vec<MetricRow> = sums
            .into_iter()
            .map(
                |((bucket, sa), (numerator, denominator, units))| MetricRow {
                    bucket,
                    sa,
                    sb: String::new(),
                    numerator,
                    denominator,
                    units: if rolled_up.contains(&bucket) {
                        0
                    } else {
                        units
                    },
                    cookieless_units: 0,
                },
            )
            .collect();

        // Raw events for every run of buckets that is not usable.
        let mut query_id = values.query_id;
        let mut i = 0;
        while i < wanted.len() {
            if usable[i] {
                i += 1;
                continue;
            }
            let mut j = i;
            while j + 1 < wanted.len() && !usable[j + 1] {
                j += 1;
            }
            let a = from.max(wanted[i].start);
            let z = to.min(wanted[j].end);
            if a < z {
                let compiled = raw(a, z)?;
                let done = self
                    .rows::<MetricRow>(caller, kind, &compiled.compiled)
                    .await?;
                if done
                    .rows
                    .iter()
                    .any(|r| r.sa == "other" && !field.is_empty())
                {
                    return all_raw().await;
                }
                query_id = done.query_id;
                rows.extend(done.rows);
            }
            i = j + 1;
        }
        if !field.is_empty() {
            let merged: BTreeSet<&str> = rows.iter().map(|r| r.sa.as_str()).collect();
            if merged.len() > TOP_SEGMENTS {
                return all_raw().await;
            }
        }
        Ok(Fetched {
            rows,
            query_id,
            rolled_up,
        })
    }
}
