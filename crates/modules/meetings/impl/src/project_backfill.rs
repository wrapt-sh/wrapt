//! `meetings.project_backfill` (ADR-0112, PJ4 T6): meetings and series created before the
//! `project_id` columns existed take the Default project, and so do their graph entities.
//!
//! Resumable and idempotent: batches of [`BATCH`] rows, one short transaction per batch, and only
//! rows whose project is still null are written, so a stopped or repeated run continues where the
//! last committed batch ended and a finished one changes nothing. The graph's own batch
//! (`Graph::backfill_project`, restricted to the `meetings` module) sets `graph.entity.project_id`.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

/// Rows per batch (ADR-0112 "Migrate").
pub const BATCH: i64 = 5_000;
/// The job kind and the schedule's name.
pub const PROJECT_BACKFILL_KIND: &str = "meetings.project_backfill";

/// The tables the job fills, and the only identifiers its statements use.
const TABLES: [&str; 2] = ["meetings.meeting", "meetings.series"];

/// Sets the Default project on every meeting and series row that has none and on the graph
/// entities of the `meetings` module. Returns the rows written in Meetings' tables; `cancelled`
/// is checked between batches and stops the run early (call again to resume).
///
/// # Errors
/// [`Failure`] on a database or graph failure; the batches committed before it stay.
pub(crate) async fn backfill(
    deps: &MeetingsDeps,
    cx: &Ctx,
    cancelled: impl Fn() -> bool,
) -> Result<u64, Failure> {
    let mut written = 0_u64;
    for table in TABLES {
        let sql = format!(
            "UPDATE {table} SET project_id = $1 WHERE id IN (\
             SELECT id FROM {table} WHERE project_id IS NULL ORDER BY id LIMIT $2 \
             FOR UPDATE SKIP LOCKED)"
        );
        loop {
            if cancelled() {
                return Ok(written);
            }
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
            let done = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .bind(DEFAULT_PROJECT_ID)
                .bind(BATCH)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            tx.commit().await?;
            written += done;
            if done < BATCH.unsigned_abs() {
                break;
            }
        }
    }
    if cancelled() {
        return Ok(written);
    }
    deps.graph
        .backfill_project(
            &deps.db,
            SCHEMA,
            cx,
            DEFAULT_PROJECT_ID,
            &[wrapt_meetings_api::MODULE.to_owned()],
            usize::try_from(BATCH).unwrap_or(5_000),
        )
        .await?;
    Ok(written)
}

struct Handler(MeetingsDeps);

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(PROJECT_BACKFILL_KIND, self.0.clock.clone());
            match backfill(&self.0, &cx, || job.cancelled().is_cancelled()).await {
                Ok(written) => {
                    if job.cancelled().is_cancelled() {
                        return Err(JobError::Cancelled);
                    }
                    tracing::info!(written, "meetings project backfill done");
                    Ok(())
                }
                Err(e) => Err(e.job_error()),
            }
        })
    }
}

/// The `meetings.project_backfill` kind and its handler (idempotent, so a retry repeats cheap
/// batches).
#[must_use]
pub fn project_backfill_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler(deps)),
    )
}

/// Daily at 03:37 UTC; a missed fire runs once and a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROJECT_BACKFILL_KIND,
        cron: "37 3 * * *",
        timezone: "UTC",
        kind: PROJECT_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
