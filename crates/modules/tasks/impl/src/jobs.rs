//! Scheduled Tasks maintenance registrations (plan F3).
use crate::{
    TasksDeps,
    service::{Failure, Service},
};
use futures_core::future::BoxFuture;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use wrapt_core::Ctx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_tasks_api::TasksError;

#[derive(Clone, Copy)]
enum Work {
    Suggestions,
    Due,
    Housekeeping,
}
impl Work {
    fn kind(self) -> &'static str {
        match self {
            Self::Suggestions => "tasks.suggestions",
            Self::Due => "tasks.due",
            Self::Housekeeping => "tasks.housekeeping",
        }
    }
}
struct Maintenance {
    service: Service,
    work: Work,
}
impl JobHandler for Maintenance {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(self.work.kind(), self.service.deps.clock.clone());
            if self.service.enabled(&cx) == Err(TasksError::Disabled) {
                return Ok(());
            }
            let work = async {
                match self.work {
                    Work::Suggestions => self.service.run_suggestions(&cx).await,
                    Work::Due => self.service.run_due(&cx).await,
                    Work::Housekeeping => self.service.run_housekeeping(&cx).await,
                }
            };
            // Dropping a running transaction rolls it back; completed per-task commits stay
            // idempotent when a lease loss or timeout starts the job again.
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => match result {
                    Err(Failure::Error(TasksError::Disabled)) => Ok(()),
                    // A purge is running: the work ends without a write and without a retry.
                    Err(Failure::Fenced) => Err(JobError::Cancelled),
                    other => other.map_err(|_| JobError::retryable("the tasks maintenance store is unavailable")),
                },
            }
        })
    }
}
fn job(deps: TasksDeps, work: Work) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: work.kind(),
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Maintenance {
            service: Service::new(deps),
            work,
        }),
    )
}
fn schedule(kind: &'static str, cron: &'static str) -> StaticSchedule {
    StaticSchedule {
        name: kind,
        cron,
        timezone: "UTC",
        kind,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
/// Daily suggestion reminders, escalation and stale dismissal.
#[must_use]
pub fn suggestions_job(deps: TasksDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Suggestions)
}
/// Daily at 06:17 UTC, catching up once after a missed fire.
#[must_use]
pub fn suggestions_schedule() -> StaticSchedule {
    schedule("tasks.suggestions", "17 6 * * *")
}
/// Hourly assignee-local due notices.
#[must_use]
pub fn due_job(deps: TasksDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Due)
}
/// Hourly at minute 7, catching up once after a missed fire.
#[must_use]
pub fn due_schedule() -> StaticSchedule {
    schedule("tasks.due", "7 * * * *")
}
/// Daily archiving, trash purge, history pruning and rank maintenance.
#[must_use]
pub fn housekeeping_job(deps: TasksDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Housekeeping)
}
/// Daily at 03:27 UTC, catching up once after a missed fire.
#[must_use]
pub fn housekeeping_schedule() -> StaticSchedule {
    schedule("tasks.housekeeping", "27 3 * * *")
}
