//! `analytics.property_project` (ADR-0112, PJ7 T7): pushes `analytics.property.project_id` into
//! `dim.property_project`, the table behind `dim.property_project_dict`, so ClickHouse-side joins
//! and exports can read a property's project. Event and session tables keep their keys
//! (`property_id`); a project move changes one dimension row, never an event row.
//!
//! A run reads every property in Postgres (a property without a project is the first project),
//! compares it with the live rows of the dimension and writes what is new or changed with
//! `version` = the run's start in microseconds; a property that is gone is written as a
//! tombstone (`is_deleted = 1`). Runs are serialised by an advisory lock, so versions grow with
//! the runs, and a run that changes nothing writes nothing. The static schedule repeats it every
//! ten minutes, which is also how a project move reaches the dimension ("on the next push").
//!
//! Without ClickHouse, without a `dim` database or with `analytics.enabled` off the run does
//! nothing.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Serialize;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::Ctx;

use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::ENABLED;
use crate::crm_sync::{insert_rows, micros};
use crate::service::{AnalyticsDeps, unavailable};

/// The job kind and the schedule's name.
pub const PROPERTY_PROJECT_KIND: &str = "analytics.property_project";

/// What a run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PropertyProjectReport {
    /// Rows written, tombstones included.
    pub written: u64,
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct PropertyProjectRow {
    property_id: u16,
    #[serde(serialize_with = "clickhouse::serde::uuid::serialize")]
    project_id: Uuid,
    version: u64,
    is_deleted: u8,
}

/// One run.
///
/// # Errors
/// A store or ClickHouse failure; the next run computes the same difference.
pub async fn run_property_project_push(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<PropertyProjectReport, AnalyticsError> {
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Ok(PropertyProjectReport::default());
    }
    let Some(ch) = &deps.clickhouse else {
        return Ok(PropertyProjectReport::default());
    };
    let Some(dim) = ch.databases().get("dim").map(str::to_owned) else {
        return Ok(PropertyProjectReport::default());
    };
    let mut tx = crate::fence::begin_write(&deps.db, cx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(PROPERTY_PROJECT_KIND)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    let current: BTreeMap<u16, Uuid> = sqlx::query("SELECT id, project_id FROM analytics.property")
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?
        .into_iter()
        .filter_map(|row| {
            let id: i16 = row.try_get("id").ok()?;
            let project: Uuid = row.try_get("project_id").ok()?;
            Some((u16::try_from(id).ok()?, project))
        })
        .collect();
    let live: Vec<String> = ch
        .client()
        .query_raw(&format!(
            "SELECT concat(toString(property_id), ' ', toString(project_id)) FROM `{dim}`.property_project FINAL WHERE is_deleted = 0"
        ))
        .fetch_all::<String>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    let live: BTreeMap<u16, Uuid> = live
        .iter()
        .filter_map(|line| {
            let (id, project) = line.split_once(' ')?;
            Some((id.parse().ok()?, project.parse().ok()?))
        })
        .collect();
    let version = micros(cx.now());
    let mut rows: Vec<PropertyProjectRow> = Vec::new();
    for (id, project) in &current {
        if live.get(id) != Some(project) {
            rows.push(PropertyProjectRow {
                property_id: *id,
                project_id: *project,
                version,
                is_deleted: 0,
            });
        }
    }
    for (id, project) in &live {
        if !current.contains_key(id) {
            rows.push(PropertyProjectRow {
                property_id: *id,
                project_id: *project,
                version,
                is_deleted: 1,
            });
        }
    }
    insert_rows(ch, &dim, "property_project", &rows).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(PropertyProjectReport {
        written: rows.len() as u64,
    })
}

struct PropertyProject {
    deps: AnalyticsDeps,
}

impl JobHandler for PropertyProject {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics.property_project", self.deps.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_property_project_push(&self.deps, &cx) => result
                    .map(|report| tracing::debug!(?report, "analytics property project push"))
                    .map_err(|e| {
                        tracing::error!(error = %e, "the property project push failed");
                        JobError::retryable("the property project push failed")
                    }),
            }
        })
    }
}

/// `analytics.property_project` on the default queue.
#[must_use]
pub fn property_project_job(deps: AnalyticsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROPERTY_PROJECT_KIND,
            queue: "default",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(PropertyProject { deps }),
    )
}

/// The push every ten minutes.
#[must_use]
pub fn property_project_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROPERTY_PROJECT_KIND,
        cron: "*/10 * * * *",
        timezone: "UTC",
        kind: PROPERTY_PROJECT_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schedule_runs_every_ten_minutes_and_skips_overlap() {
        let s = property_project_schedule();
        assert_eq!(s.kind, PROPERTY_PROJECT_KIND);
        assert_eq!(s.cron, "*/10 * * * *");
        assert!(matches!(s.overlap, Overlap::Skip));
    }
}
