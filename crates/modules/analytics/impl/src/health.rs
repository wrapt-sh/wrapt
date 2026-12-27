//! Tracking health and ingestion health (DT6b I4, PRD-07 PA-FR-48 and PA-FR-55).
//!
//! **Ingestion health** (`GET /analytics/health`): what the edge counted for a namespace, read
//! back from `analytics.ingest_counters` (the edge flushes its process-local counters there each
//! minute, review M6), and what the stored events say about lateness and SDK versions; the
//! duplicate rate is the daily `analytics.dedupe_rate`. Administrators only.
//!
//! **Tracking health** (job `analytics.tracking_health`, every 15 minutes): every active event
//! definition with an owner is a key event. It is compared with the same two hours on the same
//! weekday of the previous four weeks; under 30 % of a baseline of at least 20 events is a
//! `volume` alert. Separately, more than 5 % of its stored messages in the last two hours
//! (of at least 20) stamped `violation` is a `violations` alert. An alert is raised once: a row of
//! `analytics.tracking_alert`, the event `product.tracking.health_degraded` and, through the
//! event's describer, an Inbox item for the owner. It stays open without being raised again, is
//! resolved by the first run that finds the event healthy, and the same subject is raised again
//! only after a cooldown of 24 hours since the last raise.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::events::{TRACKING_HEALTH_DEGRADED, TrackingHealthDegradedV1};
use wrapt_analytics_api::{
    AnalyticsError, HEALTH_HOURS_DEFAULT, HEALTH_HOURS_MAX, HEALTH_HOURS_MIN, HealthKind,
    IngestHealth, LATE_AFTER_SECS, ReasonCount, SDK_VERSIONS_MAX, SdkVersionCount,
};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::ENABLED;
use crate::dedupe::database;
use crate::identity::events::{EVENTS_MODULE, sanitize};
use crate::service::{AnalyticsDeps, Service, unavailable};

/// The kind of the tracking-health job.
pub const TRACKING_HEALTH_KIND: &str = "analytics.tracking_health";
/// A key event whose baseline is under this many events in the window is too quiet to judge.
pub const MIN_BASELINE: f64 = 20.0;
/// A key event is degraded under this fraction of its baseline.
pub const ALERT_FRACTION: f64 = 0.30;
/// How many earlier weeks make the baseline.
pub const BASELINE_WEEKS: i64 = 4;
/// The compared window, in hours.
pub const WINDOW_HOURS: i64 = 2;
/// An event with fewer stored messages than this in the window is too few to judge by violation
/// rate.
pub const MIN_VIOLATION_SAMPLE: u64 = 20;
/// Violations above this share of the stored messages degrade the event.
pub const VIOLATION_RATE: f64 = 0.05;
/// The same subject is raised again at the earliest this long after its last raise.
pub const COOLDOWN: Duration = Duration::from_secs(24 * 3600);
/// Data newer than this is not judged: the edge and the loader are still writing it.
const SETTLE_SECS: i64 = 120;
/// The oldest timestamp counted for late events and SDK versions: lateness beyond it is not seen.
const LATE_LOOKBACK_DAYS: i64 = 30;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;

// -- the judgement -----------------------------------------------------------------------------

/// The mean of the counts of the earlier weeks (zero when there are none).
#[must_use]
pub fn baseline(weeks: &[u64]) -> f64 {
    if weeks.is_empty() {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let (sum, n) = (weeks.iter().sum::<u64>() as f64, weeks.len() as f64);
    sum / n
}

/// What the numbers say about one subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Too little data to judge (a baseline under [`MIN_BASELINE`], or a sample under
    /// [`MIN_VIOLATION_SAMPLE`]).
    Quiet,
    /// Within bounds.
    Healthy,
    /// Degraded.
    Degraded,
}

/// A key event's volume: under [`ALERT_FRACTION`] of a baseline of at least [`MIN_BASELINE`].
#[must_use]
pub fn volume_verdict(current: u64, baseline: f64) -> Verdict {
    if baseline < MIN_BASELINE {
        return Verdict::Quiet;
    }
    #[allow(clippy::cast_precision_loss)]
    if (current as f64) < ALERT_FRACTION * baseline {
        Verdict::Degraded
    } else {
        Verdict::Healthy
    }
}

/// A key event's violations: more than [`VIOLATION_RATE`] of at least [`MIN_VIOLATION_SAMPLE`]
/// stored messages.
#[must_use]
pub fn violation_verdict(violations: u64, total: u64) -> Verdict {
    if total < MIN_VIOLATION_SAMPLE {
        return Verdict::Quiet;
    }
    #[allow(clippy::cast_precision_loss)]
    if (violations as f64) / (total as f64) > VIOLATION_RATE {
        Verdict::Degraded
    } else {
        Verdict::Healthy
    }
}

/// What a run does with a subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Open an alert and raise it.
    Open,
    /// Resolve the open alert.
    Resolve,
    /// Nothing changes: healthy with none open, or degraded and already raised.
    Keep,
    /// Degraded, nothing open, but the last raise is within the cooldown: stay quiet.
    Cooldown,
}

/// The debounce and the cooldown. `last_raised` is the opening time of the subject's latest
/// alert, open or resolved.
#[must_use]
pub fn step(verdict: Verdict, open: bool, last_raised: Option<Timestamp>, now: Timestamp) -> Step {
    match (verdict == Verdict::Degraded, open) {
        (false, true) => Step::Resolve,
        (true, false) => {
            let within = last_raised.is_some_and(|at| {
                let elapsed = now.as_jiff().as_second() - at.as_jiff().as_second();
                elapsed < i64::try_from(COOLDOWN.as_secs()).unwrap_or(i64::MAX)
            });
            if within { Step::Cooldown } else { Step::Open }
        }
        _ => Step::Keep,
    }
}

/// A window in epoch milliseconds: start, exclusive end.
pub type Window = (i64, i64);

/// The compared window ending at `end_ms` and the same hours 7, 14, 21 and 28 days earlier (UTC).
#[must_use]
pub fn windows(end_ms: i64) -> (Window, Vec<Window>) {
    let current = (end_ms - WINDOW_HOURS * HOUR_MS, end_ms);
    let earlier = (1..=BASELINE_WEEKS)
        .map(|w| (current.0 - 7 * w * DAY_MS, current.1 - 7 * w * DAY_MS))
        .collect();
    (current, earlier)
}

fn settled_end(now: Timestamp) -> i64 {
    let ms = now.as_jiff().as_millisecond() - SETTLE_SECS * 1000;
    ms - ms.rem_euclid(60_000)
}

// -- the ingestion health page -----------------------------------------------------------------

#[derive(Debug, clickhouse::Row, Deserialize)]
struct CounterSum {
    counter: String,
    reason: String,
    total: u64,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct EventFigures {
    stored: u64,
    late: u64,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct SdkRow {
    lib: String,
    version: String,
    events: u64,
}

fn ids_sql(ids: &[i16]) -> String {
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn by_reason(sums: &[CounterSum], counter: &str) -> Vec<ReasonCount> {
    let mut out: Vec<ReasonCount> = sums
        .iter()
        .filter(|s| s.counter == counter && s.total > 0)
        .map(|s| ReasonCount {
            reason: s.reason.clone(),
            count: s.total,
        })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.reason.cmp(&b.reason)));
    out
}

fn total(sums: &[CounterSum], counter: &str) -> u64 {
    sums.iter()
        .filter(|s| s.counter == counter)
        .map(|s| s.total)
        .sum()
}

#[allow(clippy::cast_precision_loss)]
fn ratio(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

impl Service {
    /// The ingestion health of `namespace` over the last `hours` (default 24, 1 to 168).
    ///
    /// # Errors
    /// `Disabled`, `Forbidden` for a non-administrator, `NotFound` for a namespace with no
    /// property, `Invalid` for `hours` out of range, `Unavailable` without ClickHouse.
    pub async fn ingest_health(
        &self,
        cx: &Ctx,
        namespace: &str,
        hours: Option<u32>,
    ) -> Result<IngestHealth, AnalyticsError> {
        self.admin(cx)?;
        let hours = hours.unwrap_or(HEALTH_HOURS_DEFAULT);
        if !(HEALTH_HOURS_MIN..=HEALTH_HOURS_MAX).contains(&hours) {
            return Err(AnalyticsError::Invalid(vec![FieldError::new(
                "/hours",
                "out_of_range",
                format!("hours is {HEALTH_HOURS_MIN} to {HEALTH_HOURS_MAX}"),
            )]));
        }
        let ch = self
            .deps
            .clickhouse
            .as_ref()
            .ok_or(AnalyticsError::Unavailable)?;
        let db = database(ch, "the ingestion health").ok_or(AnalyticsError::Unavailable)?;
        let now = cx.now();
        let to_ms = now.as_jiff().as_millisecond();
        let to_minute = to_ms - to_ms.rem_euclid(60_000) + 60_000;
        let from_minute = to_minute - i64::from(hours) * HOUR_MS;
        let mut tx = self.begin(cx).await?;
        let ids = property_ids(&mut tx, namespace).await?;
        if ids.is_empty() {
            return Err(AnalyticsError::NotFound);
        }
        let to_date = now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
        let back = i64::from(hours.div_ceil(24));
        let from_date = to_date
            .checked_sub(jiff::Span::new().days(back))
            .map_err(unavailable)?;
        let dup: (i64, i64, Option<String>) = sqlx::query_as(
            "SELECT COALESCE(SUM(duplicate_rows), 0)::bigint, COALESCE(SUM(total_rows), 0)::bigint,
                    MAX(day)::text
               FROM analytics.dedupe_rate
              WHERE property_id = ANY($1) AND day >= $2::text::date AND day < $3::text::date",
        )
        .bind(&ids)
        .bind(from_date.to_string())
        .bind(to_date.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        drop(tx);
        let list = ids_sql(&ids);
        let ch_err = |e: clickhouse::error::Error| unavailable(ch.map_error(&e));
        let sums = ch
            .client()
            .query_raw(&format!(
                "SELECT counter, reason, sum(value) AS total FROM `{db}`.ingest_counters
                  WHERE property_id IN ({list})
                    AND minute >= toDateTime({from}, 'UTC') AND minute < toDateTime({to}, 'UTC')
                  GROUP BY counter, reason",
                from = from_minute / 1000,
                to = to_minute / 1000,
            ))
            .fetch_all::<CounterSum>()
            .await
            .map_err(ch_err)?;
        let scope = format!(
            "property_id IN ({list})
             AND received_at >= fromUnixTimestamp64Milli({from_minute}, 'UTC')
             AND received_at < fromUnixTimestamp64Milli({to_minute}, 'UTC')
             AND timestamp >= fromUnixTimestamp64Milli({}, 'UTC')",
            from_minute - LATE_LOOKBACK_DAYS * DAY_MS
        );
        let figures = ch
            .client()
            .query_raw(&format!(
                "SELECT count() AS stored,
                        countIf(dateDiff('second', timestamp, received_at) > {LATE_AFTER_SECS}) AS late
                   FROM `{db}`.events WHERE {scope}"
            ))
            .fetch_one::<EventFigures>()
            .await
            .map_err(ch_err)?;
        let sdks = ch
            .client()
            .query_raw(&format!(
                "SELECT lib, lib_version AS version, count() AS events
                   FROM `{db}`.events WHERE {scope}
                  GROUP BY lib, lib_version ORDER BY events DESC, lib, version
                  LIMIT {SDK_VERSIONS_MAX}"
            ))
            .fetch_all::<SdkRow>()
            .await
            .map_err(ch_err)?;
        let checked = total(&sums, "schema_planned")
            + total(&sums, "schema_unplanned")
            + total(&sums, "schema_violation");
        let mut pii = by_reason(&sums, "pii_removed");
        pii.extend(by_reason(&sums, "registry_pii"));
        pii.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.reason.cmp(&b.reason)));
        #[allow(clippy::cast_precision_loss)]
        let seconds = f64::from(hours) * 3600.0;
        #[allow(clippy::cast_precision_loss)]
        let stored = figures.stored as f64;
        Ok(IngestHealth {
            namespace: namespace.to_owned(),
            from: Timestamp::from_jiff(
                jiff::Timestamp::from_millisecond(from_minute).map_err(unavailable)?,
            ),
            to: Timestamp::from_jiff(
                jiff::Timestamp::from_millisecond(to_minute).map_err(unavailable)?,
            ),
            hours,
            events_per_second: stored / seconds,
            received: total(&sums, "received"),
            accepted: total(&sums, "accepted"),
            rejected: by_reason(&sums, "rejected"),
            dropped: by_reason(&sums, "dropped"),
            violations: by_reason(&sums, "schema_violation"),
            violation_rate: ratio(total(&sums, "schema_violation"), checked),
            pii_removals: pii,
            rate_limited: total(&sums, "rate_limited"),
            late_events: figures.late,
            late_rate: ratio(figures.late, figures.stored),
            duplicate_rate: ratio(
                u64::try_from(dup.0).unwrap_or(0),
                u64::try_from(dup.1).unwrap_or(0),
            ),
            duplicate_day: dup.2,
            sdk_versions: sdks
                .into_iter()
                .map(|r| SdkVersionCount {
                    lib: r.lib,
                    version: r.version,
                    events: r.events,
                })
                .collect(),
        })
    }
}

async fn property_ids(tx: &mut Tx, namespace: &str) -> Result<Vec<i16>, AnalyticsError> {
    sqlx::query_scalar("SELECT id FROM analytics.property WHERE namespace = $1 ORDER BY id")
        .bind(namespace)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)
}

// -- the tracking-health job -------------------------------------------------------------------

/// What one run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HealthReport {
    /// Key events judged.
    pub checked: u32,
    /// Alerts raised.
    pub raised: u32,
    /// Alerts resolved.
    pub resolved: u32,
    /// Degraded subjects kept quiet by the cooldown.
    pub cooled_down: u32,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct EventWindows {
    event: String,
    current: u64,
    w1: u64,
    w2: u64,
    w3: u64,
    w4: u64,
    violations: u64,
}

struct KeyEvent {
    namespace: String,
    name: String,
    owner: Uuid,
}

/// Runs the check for every key event now (the job calls it every 15 minutes; tests call it with
/// a clock).
///
/// # Errors
/// A store or ClickHouse failure; a rerun is safe.
pub async fn run_tracking_health(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<HealthReport, AnalyticsError> {
    let mut report = HealthReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let Some(db) = database(ch, "the tracking health") else {
        return Ok(report);
    };
    let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
    let rows = sqlx::query(
        "SELECT namespace, name, owner_id FROM analytics.event_definition
          WHERE status = 'active' AND owner_id IS NOT NULL ORDER BY namespace, name",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut key_events = Vec::new();
    for r in &rows {
        key_events.push(KeyEvent {
            namespace: r.try_get("namespace").map_err(unavailable)?,
            name: r.try_get("name").map_err(unavailable)?,
            owner: r.try_get("owner_id").map_err(unavailable)?,
        });
    }
    let end = settled_end(cx.now());
    let (current, earlier) = windows(end);
    let mut by_namespace: std::collections::BTreeMap<&str, Vec<&KeyEvent>> = Default::default();
    for k in &key_events {
        by_namespace.entry(&k.namespace).or_default().push(k);
    }
    for (namespace, events) in by_namespace {
        let ids = property_ids(&mut tx, namespace).await?;
        if ids.is_empty() {
            continue;
        }
        let names = events
            .iter()
            .map(|k| format!("'{}'", k.name.replace('\'', "")))
            .collect::<Vec<_>>()
            .join(",");
        let ms = |t: i64| format!("fromUnixTimestamp64Milli({t}, 'UTC')");
        let within = |w: Window| format!("timestamp >= {} AND timestamp < {}", ms(w.0), ms(w.1));
        let sql = format!(
            "SELECT event, countIf({cur}) AS current, countIf({w1}) AS w1, countIf({w2}) AS w2,
                    countIf({w3}) AS w3, countIf({w4}) AS w4,
                    countIf({cur} AND schema_status = 'violation') AS violations
               FROM `{db}`.events
              WHERE property_id IN ({ids}) AND event IN ({names}) AND is_bot = 0 AND is_internal = 0
                AND timestamp >= {oldest} AND timestamp < {end}
              GROUP BY event",
            cur = within(current),
            w1 = within(earlier[0]),
            w2 = within(earlier[1]),
            w3 = within(earlier[2]),
            w4 = within(earlier[3]),
            ids = ids_sql(&ids),
            oldest = ms(earlier[3].0),
            end = ms(end),
        );
        let found = ch
            .client()
            .query_raw(&sql)
            .fetch_all::<EventWindows>()
            .await
            .map_err(|e| unavailable(ch.map_error(&e)))?;
        for k in events {
            let w = found.iter().find(|w| w.event == k.name);
            let (cur, weeks, violations) = w.map_or((0, [0; 4], 0), |w| {
                (w.current, [w.w1, w.w2, w.w3, w.w4], w.violations)
            });
            report.checked += 1;
            let base = baseline(&weeks);
            #[allow(clippy::cast_precision_loss)]
            let all = cur as f64;
            let subjects = [
                (HealthKind::Volume, volume_verdict(cur, base), cur, base),
                (
                    HealthKind::Violations,
                    violation_verdict(violations, cur),
                    violations,
                    all,
                ),
            ];
            for (kind, verdict, observed, expected) in subjects {
                let subject = Subject_ {
                    key: k,
                    kind,
                    verdict,
                    observed,
                    expected,
                    window: current,
                };
                judge(deps, cx, &mut tx, &mut report, subject).await?;
            }
        }
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(report)
}

struct Subject_<'a> {
    key: &'a KeyEvent,
    kind: HealthKind,
    verdict: Verdict,
    observed: u64,
    expected: f64,
    window: Window,
}

async fn judge(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    report: &mut HealthReport,
    s: Subject_<'_>,
) -> Result<(), AnalyticsError> {
    let (ns, event, kind) = (&s.key.namespace, &s.key.name, s.kind.as_str());
    let open: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM analytics.tracking_alert
          WHERE namespace = $1 AND event = $2 AND kind = $3 AND resolved_at IS NULL FOR UPDATE",
    )
    .bind(ns)
    .bind(event)
    .bind(kind)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let last: Option<Timestamp> = sqlx::query_scalar(
        "SELECT MAX(opened_at) FROM analytics.tracking_alert
          WHERE namespace = $1 AND event = $2 AND kind = $3",
    )
    .bind(ns)
    .bind(event)
    .bind(kind)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    match step(s.verdict, open.is_some(), last, cx.now()) {
        Step::Keep => {}
        Step::Cooldown => report.cooled_down += 1,
        Step::Resolve => {
            sqlx::query("UPDATE analytics.tracking_alert SET resolved_at = $2 WHERE id = $1")
                .bind(open)
                .bind(cx.now())
                .execute(&mut **tx)
                .await
                .map_err(unavailable)?;
            report.resolved += 1;
        }
        Step::Open => {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO analytics.tracking_alert
                     (id, namespace, event, kind, observed, expected, opened_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(ns)
            .bind(event)
            .bind(kind)
            .bind(i64::try_from(s.observed).unwrap_or(i64::MAX))
            .bind(s.expected)
            .bind(cx.now())
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
            let payload = TrackingHealthDegradedV1 {
                namespace: ns.clone(),
                event: event.clone(),
                kind: s.kind,
                observed: s.observed,
                expected: s.expected,
                window_start: rfc3339(s.window.0)?,
                window_end: rfc3339(s.window.1)?,
                recipients: vec![s.key.owner],
            };
            let reference = ExternalRef::new(
                EVENTS_MODULE,
                &sanitize(&format!("tracking:{ns}:{event}:{kind}")),
            )
            .map(Ref::External)
            .map_err(unavailable)?;
            let draft = EventDraft::new(
                TRACKING_HEALTH_DEGRADED,
                Subject {
                    reference,
                    id,
                    version: None,
                },
                &payload,
                AclSnapshot::org(),
            )
            .map_err(unavailable)?
            .in_project(crate::project::namespace_project(tx, ns).await?);
            deps.events.emit(tx, draft).await.map_err(unavailable)?;
            report.raised += 1;
        }
    }
    Ok(())
}

fn rfc3339(ms: i64) -> Result<String, AnalyticsError> {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.to_string())
        .map_err(unavailable)
}

struct Health(AnalyticsDeps);

impl JobHandler for Health {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics.tracking_health", self.0.clock.clone());
            if !self.0.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_tracking_health(&self.0, &cx) => match result {
                    Ok(report) => {
                        tracing::info!(?report, "tracking health checked");
                        Ok(())
                    }
                    Err(_) => Err(JobError::retryable("the tracking health run failed; see the log")),
                },
            }
        })
    }
}

/// `analytics.tracking_health`: the maintenance queue, one attempt (the next run is 15 minutes
/// away).
#[must_use]
pub fn tracking_health_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: TRACKING_HEALTH_KIND,
            queue: "maintenance",
            max_attempts: 1,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Health(deps)),
    )
}

/// Every 15 minutes.
#[must_use]
pub fn tracking_health_schedule() -> StaticSchedule {
    StaticSchedule {
        name: TRACKING_HEALTH_KIND,
        cron: "*/15 * * * *",
        timezone: "UTC",
        kind: TRACKING_HEALTH_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::from_jiff(text.parse().unwrap())
    }

    #[test]
    fn the_baseline_is_the_mean_of_the_four_weeks() {
        assert!((baseline(&[40, 20, 30, 10]) - 25.0).abs() < f64::EPSILON);
        assert!(baseline(&[]).abs() < f64::EPSILON);
    }

    #[test]
    fn thirty_percent_of_the_baseline_is_the_line() {
        // Baseline 100: 29 is degraded, 30 is healthy.
        assert_eq!(volume_verdict(29, 100.0), Verdict::Degraded);
        assert_eq!(volume_verdict(30, 100.0), Verdict::Healthy);
        assert_eq!(volume_verdict(0, 100.0), Verdict::Degraded);
        assert_eq!(volume_verdict(500, 100.0), Verdict::Healthy);
    }

    #[test]
    fn a_quiet_event_is_never_judged_by_volume() {
        assert_eq!(volume_verdict(0, MIN_BASELINE - 0.1), Verdict::Quiet);
        assert_eq!(volume_verdict(0, 0.0), Verdict::Quiet);
        assert_eq!(volume_verdict(0, MIN_BASELINE), Verdict::Degraded);
    }

    #[test]
    fn violations_above_five_percent_degrade_an_event_with_enough_messages() {
        // 5 % is the line: exactly 5 % is healthy, more is not.
        assert_eq!(violation_verdict(5, 100), Verdict::Healthy);
        assert_eq!(violation_verdict(6, 100), Verdict::Degraded);
        assert_eq!(violation_verdict(0, 100), Verdict::Healthy);
        // Too few messages to judge: 19 of 19 is quiet, 20 of 20 is not.
        assert_eq!(violation_verdict(19, 19), Verdict::Quiet);
        assert_eq!(violation_verdict(20, 20), Verdict::Degraded);
    }

    #[test]
    fn a_degraded_event_is_raised_once_and_resolved_on_recovery() {
        let now = at("2026-10-27T10:00:00Z");
        assert_eq!(step(Verdict::Degraded, false, None, now), Step::Open);
        assert_eq!(step(Verdict::Degraded, true, Some(now), now), Step::Keep);
        assert_eq!(step(Verdict::Healthy, true, Some(now), now), Step::Resolve);
        assert_eq!(step(Verdict::Quiet, true, Some(now), now), Step::Resolve);
        assert_eq!(step(Verdict::Healthy, false, None, now), Step::Keep);
        assert_eq!(step(Verdict::Quiet, false, None, now), Step::Keep);
    }

    #[test]
    fn the_cooldown_holds_a_returning_alert_back_for_a_day() {
        let raised = at("2026-10-27T10:00:00Z");
        let just_before = at("2026-10-28T09:59:59Z");
        let exactly = at("2026-10-28T10:00:00Z");
        assert_eq!(
            step(Verdict::Degraded, false, Some(raised), just_before),
            Step::Cooldown
        );
        assert_eq!(
            step(Verdict::Degraded, false, Some(raised), exactly),
            Step::Open
        );
        // The cooldown never keeps an open alert from being resolved.
        assert_eq!(
            step(Verdict::Healthy, true, Some(raised), just_before),
            Step::Resolve
        );
    }

    #[test]
    fn the_windows_are_two_hours_and_four_weekly_shifts() {
        let ms = |t: &str| at(t).as_jiff().as_millisecond();
        let (current, earlier) = windows(ms("2026-10-27T10:00:00Z"));
        assert_eq!(
            current,
            (ms("2026-10-27T08:00:00Z"), ms("2026-10-27T10:00:00Z"))
        );
        assert_eq!(earlier.len(), 4);
        assert_eq!(
            earlier[0],
            (ms("2026-10-20T08:00:00Z"), ms("2026-10-20T10:00:00Z"))
        );
        assert_eq!(
            earlier[3],
            (ms("2026-09-29T08:00:00Z"), ms("2026-09-29T10:00:00Z"))
        );
    }

    #[test]
    fn the_window_ends_at_the_last_settled_minute() {
        let end = settled_end(at("2026-10-27T10:30:45Z"));
        assert_eq!(end, at("2026-10-27T10:28:00Z").as_jiff().as_millisecond());
    }
}
