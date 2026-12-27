//! `analytics.dedupe_rate` (plan DT3 D16, D22, ADR-0061 rule 1): once a day the share of duplicate
//! rows of D-1 (the previous UTC day) per property, `count() - uniqExact(uuid)`, upserted into
//! `analytics.dedupe_rate`. A rate above 0.1 % logs a warning and a counter event (the telemetry
//! meters are not there yet, ADR-0060 "As built (DT3a)", so counters are `tracing` events).
//!
//! The module also holds the small job wrapper the other maintenance jobs reuse.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::json;
use wrapt_analytics_api::AnalyticsError;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Ctx;

use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::ENABLED;
use crate::service::{AnalyticsDeps, unavailable};

/// The kind of the daily job.
pub const DEDUPE_KIND: &str = "analytics.dedupe_rate";
/// A day with a higher duplicate share than this (0.1 %) is reported.
pub const WARN_RATE: f64 = 0.001;

/// One property's day.
#[derive(Debug, Clone, PartialEq)]
pub struct DedupeRow {
    /// The property.
    pub property_id: u16,
    /// Rows including duplicates.
    pub total: u64,
    /// Distinct `uuid`s.
    pub unique: u64,
    /// `total - unique`.
    pub duplicates: u64,
    /// `duplicates / total`.
    pub rate: f64,
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DedupeReport {
    /// The day measured, `YYYY-MM-DD` (UTC); empty without ClickHouse.
    pub day: String,
    /// One row per property that had events.
    pub rows: Vec<DedupeRow>,
    /// The properties above [`WARN_RATE`], with their rate.
    pub flagged: Vec<(u16, f64)>,
}

/// Whether `duplicates` of `total` rows is above the 0.1 % threshold.
#[must_use]
pub fn exceeds(total: u64, duplicates: u64) -> bool {
    total > 0 && (duplicates as f64) / (total as f64) > WARN_RATE
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct Counted {
    property_id: u16,
    total: u64,
    uniq: u64,
}

pub(crate) fn database(ch: &ClickHouse, what: &str) -> Option<String> {
    let name = ch.databases().get("analytics").map(str::to_owned);
    if name.is_none() {
        tracing::warn!("no analytics database is registered; {what} does nothing");
    }
    name
}

/// One run: measures D-1 of every property and upserts the rows.
///
/// # Errors
/// A store or ClickHouse failure.
pub async fn run_dedupe(deps: &AnalyticsDeps, cx: &Ctx) -> Result<DedupeReport, AnalyticsError> {
    let mut report = DedupeReport::default();
    let Some(ch) = &deps.clickhouse else {
        return Ok(report);
    };
    let Some(db) = database(ch, "the dedupe rate") else {
        return Ok(report);
    };
    let today = cx.now().as_jiff().to_zoned(TimeZone::UTC).date();
    let Ok(day) = today.yesterday() else {
        return Ok(report);
    };
    let start = day
        .to_zoned(TimeZone::UTC)
        .map_err(unavailable)?
        .timestamp()
        .as_millisecond();
    let end = start + 24 * 60 * 60 * 1000;
    report.day = day.to_string();
    let sql = format!(
        "SELECT property_id, count() AS total, uniqExact(uuid) AS uniq FROM `{db}`.events
          WHERE timestamp >= fromUnixTimestamp64Milli({start}, 'UTC')
            AND timestamp < fromUnixTimestamp64Milli({end}, 'UTC')
          GROUP BY property_id ORDER BY property_id"
    );
    let counted = ch
        .client()
        .query_raw(&sql)
        .fetch_all::<Counted>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
    for c in counted {
        let duplicates = c.total.saturating_sub(c.uniq);
        let rate = if c.total == 0 {
            0.0
        } else {
            duplicates as f64 / c.total as f64
        };
        // Properties deleted since the events were written have no row to hang the rate on.
        sqlx::query(
            "INSERT INTO analytics.dedupe_rate
                 (property_id, day, total_rows, unique_rows, duplicate_rows, rate, computed_at)
             SELECT id, $2::text::date, $3, $4, $5, $6, $7 FROM analytics.property WHERE id = $1
             ON CONFLICT (property_id, day) DO UPDATE SET
                 total_rows = EXCLUDED.total_rows, unique_rows = EXCLUDED.unique_rows,
                 duplicate_rows = EXCLUDED.duplicate_rows, rate = EXCLUDED.rate,
                 computed_at = EXCLUDED.computed_at",
        )
        .bind(i16::try_from(c.property_id).map_err(unavailable)?)
        .bind(&report.day)
        .bind(i64::try_from(c.total).map_err(unavailable)?)
        .bind(i64::try_from(c.uniq).map_err(unavailable)?)
        .bind(i64::try_from(duplicates).map_err(unavailable)?)
        .bind(rate)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let row = DedupeRow {
            property_id: c.property_id,
            total: c.total,
            unique: c.uniq,
            duplicates,
            rate,
        };
        tracing::info!(
            counter = "analytics.dedupe.duplicates",
            property_id = row.property_id,
            day = %report.day,
            rows = row.total,
            duplicates = row.duplicates,
            rate = row.rate,
            "analytics dedupe rate"
        );
        if exceeds(row.total, row.duplicates) {
            tracing::warn!(
                counter = "analytics.dedupe.above_threshold",
                property_id = row.property_id,
                day = %report.day,
                rate = row.rate,
                "the duplicate rate of a property is above 0.1 %"
            );
            report.flagged.push((row.property_id, row.rate));
        }
        report.rows.push(row);
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(report)
}

// -- the job wrapper shared by the maintenance jobs -----------------------------------------------

/// A maintenance run: the deps and the clock context in, a log line out.
pub(crate) type RunFn =
    for<'a> fn(&'a AnalyticsDeps, &'a Ctx) -> BoxFuture<'a, Result<(), AnalyticsError>>;

/// A job on the `maintenance` queue gated by `analytics.enabled`.
pub(crate) struct Maintenance {
    pub deps: AnalyticsDeps,
    pub kind: &'static str,
    pub run: RunFn,
}

impl JobHandler for Maintenance {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = (self.run)(&self.deps, &cx) => result.map_err(|e| {
                    tracing::error!(kind = self.kind, error = %e, "an analytics maintenance run failed");
                    JobError::retryable("the maintenance run failed")
                }),
            }
        })
    }
}

pub(crate) fn job(
    deps: AnalyticsDeps,
    kind: &'static str,
    timeout: Duration,
    run: RunFn,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind,
            queue: "maintenance",
            max_attempts: 1,
            timeout,
            critical: false,
        },
        Arc::new(Maintenance { deps, kind, run }),
    )
}

pub(crate) fn schedule(kind: &'static str, cron: &'static str) -> StaticSchedule {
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

/// `analytics.dedupe_rate`.
#[must_use]
pub fn dedupe_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, DEDUPE_KIND, Duration::from_secs(10 * 60), |d, cx| {
        Box::pin(async move {
            let report = run_dedupe(d, cx).await?;
            tracing::debug!(?report, "analytics dedupe run");
            Ok(())
        })
    })
}

/// Daily at 02:30 UTC, after D-1 has closed.
#[must_use]
pub fn dedupe_schedule() -> StaticSchedule {
    schedule(DEDUPE_KIND, "30 2 * * *")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_threshold_is_a_tenth_of_a_percent() {
        assert!(!exceeds(0, 0));
        assert!(!exceeds(10_000, 10));
        assert!(exceeds(10_000, 11));
        assert!(exceeds(2, 1));
    }

    #[test]
    fn the_schedule_is_daily_on_the_maintenance_queue_without_overlap() {
        let s = dedupe_schedule();
        assert_eq!((s.cron, s.timezone, s.queue), ("30 2 * * *", "UTC", None));
        assert!(matches!(s.misfire, Misfire::Skip));
        assert!(matches!(s.overlap, Overlap::Skip));
    }
}
