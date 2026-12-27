//! The reporting-day range helper of the session job.
//!
//! Until D6 (2026-12-01) this module rebuilt `pageviews_daily` and `sessions_hourly` after each
//! session run. The web overview reads raw events (ADR-0065), so the rollups are no longer
//! written; the tables stay until a later contract step drops them.

use jiff::civil::Date;
use jiff::tz::TimeZone;

/// The UTC millisecond range of a reporting day: `[start, end)`.
pub(crate) fn day_range(tz: &TimeZone, day: Date) -> Option<(i64, i64)> {
    let start = day.at(0, 0, 0, 0).to_zoned(tz.clone()).ok()?;
    let next = day
        .tomorrow()
        .ok()?
        .at(0, 0, 0, 0)
        .to_zoned(tz.clone())
        .ok()?;
    Some((
        start.timestamp().as_millisecond(),
        next.timestamp().as_millisecond(),
    ))
}
