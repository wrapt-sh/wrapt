//! `analytics.optimize` (plan DT3 D16, D22, ADR-0061): every night `OPTIMIZE TABLE analytics.events
//! PARTITION '<Monday>' FINAL` for this week's and last week's partition, one statement each, so
//! duplicates of the recent weeks collapse (ReplacingMergeTree) without rewriting the table.
//! `events` is `PARTITION BY toMonday(timestamp)`; older weeks are never touched.

use std::time::Duration;

use jiff::ToSpan;
use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;
use std::sync::Arc;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Ctx, Timestamp};
use wrapt_jobs::{JobHandler, JobSpec, StaticSchedule};

use crate::dedupe::{database, job, schedule};
use crate::service::{AnalyticsDeps, unavailable};

/// The kind of the nightly job.
pub const OPTIMIZE_KIND: &str = "analytics.optimize";

/// The Monday of the week of `date`.
fn monday(date: Date) -> Option<Date> {
    let back = i32::from(date.weekday().since(Weekday::Monday));
    date.checked_sub(back.days()).ok()
}

/// The partitions to optimise at `now`: this week's Monday and the previous one (UTC).
#[must_use]
pub fn partitions(now: Timestamp) -> Vec<Date> {
    let today = now.as_jiff().to_zoned(TimeZone::UTC).date();
    let Some(this) = monday(today) else {
        return Vec::new();
    };
    let mut out = vec![this];
    if let Ok(last) = this.checked_sub(7.days()) {
        out.insert(0, last);
    }
    out
}

/// The statements of one run, last week first. Exactly these two partitions, never the table.
#[must_use]
pub fn statements(database: &str, now: Timestamp) -> Vec<String> {
    partitions(now)
        .into_iter()
        .map(|p| format!("OPTIMIZE TABLE `{database}`.events PARTITION '{p}' FINAL"))
        .collect()
}

/// One run.
///
/// # Errors
/// A ClickHouse failure.
pub async fn run_optimize(deps: &AnalyticsDeps, cx: &Ctx) -> Result<Vec<String>, AnalyticsError> {
    let Some(ch) = &deps.clickhouse else {
        return Ok(Vec::new());
    };
    let Some(db) = database(ch, "optimise") else {
        return Ok(Vec::new());
    };
    let sql = statements(&db, cx.now());
    for statement in &sql {
        ch.execute(statement).await.map_err(unavailable)?;
    }
    Ok(sql)
}

/// `analytics.optimize`.
#[must_use]
pub fn optimize_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(
        deps,
        OPTIMIZE_KIND,
        Duration::from_secs(60 * 60),
        |d, cx| {
            Box::pin(async move {
                let done = run_optimize(d, cx).await?;
                tracing::debug!(partitions = done.len(), "analytics optimise run");
                Ok(())
            })
        },
    )
}

/// Nightly at 04:30 UTC, after the session rebuild (03:40).
#[must_use]
pub fn optimize_schedule() -> StaticSchedule {
    schedule(OPTIMIZE_KIND, "30 4 * * *")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ts(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn a_wednesday_targets_its_monday_and_the_one_before() {
        assert_eq!(
            statements("analytics", ts("2026-10-28T03:00:00Z")),
            [
                "OPTIMIZE TABLE `analytics`.events PARTITION '2026-10-19' FINAL",
                "OPTIMIZE TABLE `analytics`.events PARTITION '2026-10-26' FINAL",
            ]
        );
    }

    #[test]
    fn a_monday_and_a_sunday_stay_in_their_week() {
        let monday = partitions(ts("2026-10-26T00:00:00Z"));
        assert_eq!(monday.last().unwrap().to_string(), "2026-10-26");
        let sunday = partitions(ts("2026-11-01T23:59:59Z"));
        assert_eq!(sunday.last().unwrap().to_string(), "2026-10-26");
        assert_eq!(sunday.len(), 2);
    }

    #[test]
    fn the_schedule_is_nightly_after_the_session_rebuild() {
        assert_eq!(optimize_schedule().cron, "30 4 * * *");
    }
}
