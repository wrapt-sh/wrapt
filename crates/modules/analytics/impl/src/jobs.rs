//! The analytics maintenance jobs (plan DT3 D11): `analytics.salts` keeps a 128-bit salt for each
//! property's local day and the next one and deletes salts 48 hours after their day ended;
//! `analytics.peak_rates` records each property's trailing seven-day peak event rate from
//! ClickHouse. Both are hourly, skip a missed or overlapping run, and do nothing while the module
//! is off.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::Row;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Ctx, Timestamp};

use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::service::{AnalyticsDeps, unavailable};
use crate::{ENABLED, keys};

/// The kind of the salt job.
pub const SALTS_KIND: &str = "analytics.salts";
/// The kind of the peak-rate job.
pub const PEAK_RATES_KIND: &str = "analytics.peak_rates";

/// How long after its day ended a salt is kept.
const SALT_RETENTION_HOURS: i64 = 48;

/// What one salts pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SaltsDone {
    /// Salts created.
    pub created: u64,
    /// Salts deleted.
    pub deleted: u64,
}

fn local_date(at: Timestamp, tz: &jiff::tz::TimeZone) -> jiff::civil::Date {
    at.as_jiff().to_zoned(tz.clone()).date()
}

/// Inserts the salts of a property's local today and tomorrow that do not exist yet; returns how
/// many were created. Shared by the salts job and property creation.
pub(crate) async fn insert_salts(
    conn: &mut sqlx::postgres::PgConnection,
    property_id: i16,
    tz: &jiff::tz::TimeZone,
    now: Timestamp,
) -> Result<u64, AnalyticsError> {
    let today = local_date(now, tz);
    let tomorrow = today.tomorrow().map_err(unavailable)?;
    let mut created = 0;
    for day in [today, tomorrow] {
        let salt = keys::random::<16>()?;
        let inserted = sqlx::query(
            "INSERT INTO analytics.daily_salt (property_id, day, salt, created_at)
             VALUES ($1, $2::text::date, $3, $4) ON CONFLICT (property_id, day) DO NOTHING",
        )
        .bind(property_id)
        .bind(day.to_string())
        .bind(salt.as_slice())
        .bind(now)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
        created += inserted.rows_affected();
    }
    Ok(created)
}

/// Makes sure every property has a salt for its local today and tomorrow, and deletes the salts
/// whose day ended more than 48 hours ago. Idempotent; a property with an unreadable time zone is
/// skipped with a warning.
///
/// # Errors
/// A store failure.
pub async fn ensure_salts(deps: &AnalyticsDeps, cx: &Ctx) -> Result<SaltsDone, AnalyticsError> {
    let now = cx.now();
    let cutoff = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(SALT_RETENTION_HOURS))
            .map_err(unavailable)?,
    );
    let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
    let properties = sqlx::query("SELECT id, timezone FROM analytics.property ORDER BY id")
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
    let mut done = SaltsDone::default();
    for row in properties {
        let id: i16 = row.try_get("id").map_err(unavailable)?;
        let zone: String = row.try_get("timezone").map_err(unavailable)?;
        let Ok(tz) = jiff::tz::TimeZone::get(&zone) else {
            tracing::warn!(
                property_id = id,
                "a property has an unknown time zone; no salt"
            );
            continue;
        };
        done.created += insert_salts(&mut tx, id, &tz, now).await?;
        // A day has ended at least 48 hours ago when it is before the local date of `cutoff`.
        let expired = sqlx::query(
            "DELETE FROM analytics.daily_salt WHERE property_id = $1 AND day < $2::text::date",
        )
        .bind(id)
        .bind(local_date(cutoff, &tz).to_string())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        done.deleted += expired.rows_affected();
    }
    // Replay rows of `product.create_annotation` live for a day (ADR-0012 request ledgers).
    sqlx::query("DELETE FROM analytics.tool_request WHERE created_at < $1 - INTERVAL '24 hours'")
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(done)
}

/// Computes each property's peak events per second over the last seven days (the highest
/// per-minute count divided by 60) and upserts it. Returns the number of properties written;
/// without ClickHouse nothing happens.
///
/// # Errors
/// A store or ClickHouse failure.
pub async fn compute_peak_rates(deps: &AnalyticsDeps, cx: &Ctx) -> Result<u64, AnalyticsError> {
    let Some(ch) = &deps.clickhouse else {
        return Ok(0);
    };
    let Some(database) = ch.databases().get("analytics") else {
        tracing::warn!("no analytics database is registered; no peak rates");
        return Ok(0);
    };
    let now = cx.now();
    let from = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(7 * 24))
            .map_err(unavailable)?,
    );
    // Numbers only: the bounds are formatted from integers.
    let sql = format!(
        "SELECT property_id, max(c) / 60 FROM (
             SELECT property_id, toStartOfMinute(received_at) AS m, count() AS c
             FROM `{database}`.events
             WHERE received_at >= fromUnixTimestamp64Milli({from_ms}, 'UTC')
               AND received_at <= fromUnixTimestamp64Milli({to_ms}, 'UTC')
             GROUP BY property_id, m)
         GROUP BY property_id ORDER BY property_id",
        from_ms = from.as_jiff().as_millisecond(),
        to_ms = now.as_jiff().as_millisecond(),
    );
    let peaks: Vec<(u16, f64)> = ch
        .client()
        .query_raw(&sql)
        .fetch_all::<(u16, f64)>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
    let mut written = 0;
    for (property_id, rate) in peaks {
        let id = i16::try_from(property_id).map_err(unavailable)?;
        let done = sqlx::query(
            "INSERT INTO analytics.peak_rate (property_id, events_per_second, computed_at)
             SELECT id, $2, $3 FROM analytics.property WHERE id = $1
             ON CONFLICT (property_id) DO UPDATE
                 SET events_per_second = EXCLUDED.events_per_second,
                     computed_at = EXCLUDED.computed_at",
        )
        .bind(id)
        .bind(rate)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        written += done.rows_affected();
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(written)
}

struct Salts {
    deps: AnalyticsDeps,
}

impl JobHandler for Salts {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = ensure_salts(&self.deps, &cx) => result.map(|done| {
                    tracing::debug!(?done, "analytics salts pass");
                }).map_err(|e| {
                    tracing::error!(error = %e, "analytics salts failed");
                    JobError::retryable("the salts pass failed")
                }),
            }
        })
    }
}

struct PeakRates {
    deps: AnalyticsDeps,
}

impl JobHandler for PeakRates {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.clock.clone());
            if !self.deps.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = compute_peak_rates(&self.deps, &cx) => result.map(|n| {
                    tracing::debug!(properties = n, "analytics peak rates pass");
                }).map_err(|e| {
                    tracing::error!(error = %e, "analytics peak rates failed");
                    JobError::retryable("the peak rates pass failed")
                }),
            }
        })
    }
}

fn spec(kind: &'static str) -> JobSpec {
    JobSpec {
        kind,
        queue: "maintenance",
        max_attempts: 3,
        timeout: Duration::from_secs(5 * 60),
        critical: false,
    }
}

/// `analytics.salts`.
#[must_use]
pub fn salts_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (spec(SALTS_KIND), Arc::new(Salts { deps }))
}

/// `analytics.peak_rates`.
#[must_use]
pub fn peak_rates_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (spec(PEAK_RATES_KIND), Arc::new(PeakRates { deps }))
}

fn hourly(kind: &'static str, minute: &'static str) -> StaticSchedule {
    StaticSchedule {
        name: kind,
        cron: minute,
        timezone: "UTC",
        kind,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// Hourly at minute 5.
#[must_use]
pub fn salts_schedule() -> StaticSchedule {
    hourly(SALTS_KIND, "5 * * * *")
}

/// Hourly at minute 20.
#[must_use]
pub fn peak_rates_schedule() -> StaticSchedule {
    hourly(PEAK_RATES_KIND, "20 * * * *")
}
