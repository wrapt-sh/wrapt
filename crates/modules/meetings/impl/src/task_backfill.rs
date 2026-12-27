//! `meetings.task_status_backfill`: the status of tasks linked before the
//! `task_status` mirror existed.
//!
//! The mirror column was added without a value, and the status events that passed before the
//! upgrade are gone, so a task closed earlier would show as open for good. The job reads each
//! linked task's current status and version through the Tasks API (`TasksService::get`) and
//! writes them where `task_status` is still null; the version lets a later, older event be
//! ignored. It is idempotent and paged, scheduled hourly, and finds nothing to do once every
//! linked row has a status (a task Tasks does not show to the system stays null and is looked
//! at again).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_tasks_api::TasksError;

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::settings::ensure_enabled;
use crate::subscriptions::task_status_of;

/// The job kind.
pub const TASK_STATUS_BACKFILL_KIND: &str = "meetings.task_status_backfill";
/// Rows read per page.
const PAGE: i64 = 200;

struct Backfill(MeetingsDeps);

impl JobHandler for Backfill {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(TASK_STATUS_BACKFILL_KIND, self.0.clock.clone());
            if ensure_enabled(&self.0.settings, cx.principal()).is_err() {
                return Ok(());
            }
            if self.0.tasks_service().is_none() {
                // Tasks is not enabled (PL5): the rows keep a null status and the next hourly
                // run reads them once Tasks is back.
                tracing::info!("Tasks is unavailable; the status back-fill waits");
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.0, &cx) => result.map_err(|e| e.job_error()),
            }
        })
    }
}

/// `meetings.task_status_backfill`: see the module documentation.
#[must_use]
pub fn task_status_backfill_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: TASK_STATUS_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Backfill(deps)),
    )
}

/// Every hour, catching up once after a missed fire.
#[must_use]
pub fn task_status_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: TASK_STATUS_BACKFILL_KIND,
        cron: "43 * * * *",
        timezone: "UTC",
        kind: TASK_STATUS_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

async fn run(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let mut after: Option<Uuid> = None;
    loop {
        let mut read = Tx::begin(&deps.db, SCHEMA, cx).await?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, task_ref FROM meetings.action_item \
             WHERE task_id IS NOT NULL AND task_ref IS NOT NULL AND task_status IS NULL \
               AND ($1::uuid IS NULL OR id > $1) \
             ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(PAGE)
        .fetch_all(&mut *read)
        .await?;
        read.commit().await?;
        let Some((last, _)) = rows.last() else {
            return Ok(());
        };
        let last = *last;
        for (id, key) in &rows {
            let Some(tasks) = deps.tasks_service() else {
                return Ok(());
            };
            let task = match tasks.get(cx, key).await {
                Ok(task) => task,
                Err(TasksError::NotFound | TasksError::Forbidden) => continue,
                Err(e) => {
                    tracing::warn!(error = %e, "Tasks did not answer the status back-fill");
                    return Err(Failure::Invalid("Tasks is unavailable"));
                }
            };
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
            crate::fence::ensure_open(&mut tx).await?;
            // Only where no event has set a status meanwhile.
            sqlx::query(
                "UPDATE meetings.action_item SET task_status = $2, \
                   task_version = COALESCE(task_version, $3) \
                 WHERE id = $1 AND task_status IS NULL",
            )
            .bind(id)
            .bind(task_status_of(task.status.as_str()))
            .bind(i64::from(task.version))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        if i64::try_from(rows.len()).unwrap_or(0) < PAGE {
            return Ok(());
        }
        after = Some(last);
    }
}
