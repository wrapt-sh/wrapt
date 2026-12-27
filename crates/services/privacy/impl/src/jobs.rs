//! Job kinds, the queue and the schedules of the service (plan D7, D8). The composition root
//! registers each `*_job` constructor's `(JobSpec, handler)` and each schedule. Arguments are
//! ids; no job argument or error message holds an identifier.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_jobs::{
    JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, QueueSpec, StaticSchedule,
};

use crate::error::PrivacyAdminError;
use crate::fanout::{TaskOutcome, WAIT_SNOOZE};
use crate::service::Privacy;
use crate::sweep::ExpireOutcome;

/// The queue every privacy job runs on.
pub const QUEUE: &str = "privacy";
/// Writes the tombstone ledger and the replay record, then starts an erasure's handlers.
pub const LEDGER_KIND: &str = "privacy.ledger";
/// One handler's work on one request.
pub const HANDLE_KIND: &str = "privacy.handle_request";
/// Assembles an access export.
pub const ASSEMBLE_KIND: &str = "privacy.assemble_export";
/// Plans the daily retention sweep.
pub const SWEEP_KIND: &str = "privacy.sweep";
/// One handler's part of a sweep.
pub const EXPIRE_KIND: &str = "privacy.expire";
/// The hourly deadline check.
pub const DEADLINES_KIND: &str = "privacy.deadlines";

/// The queue: four jobs at a time across the cluster (plan D7).
#[must_use]
pub const fn queue_spec() -> QueueSpec {
    QueueSpec::new(QUEUE, 4)
}

fn job_error(error: &PrivacyAdminError) -> JobError {
    // The text names the kind of failure only.
    JobError::retryable(format!("privacy dependency failed: {error}"))
}

#[derive(Deserialize)]
struct RequestArgs {
    request_id: Uuid,
}

#[derive(Deserialize)]
struct TaskArgs {
    request_id: Uuid,
    module: String,
}

#[derive(Deserialize)]
struct ExpireArgs {
    run_id: Uuid,
    module: String,
}

struct Ledger(Privacy);

impl JobHandler for Ledger {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: RequestArgs = cx.args()?;
            self.0
                .write_ledger(args.request_id)
                .await
                .map_err(|e| job_error(&e))
        })
    }
}

/// `privacy.ledger {request_id}`: ten attempts; a failed object write retries and starts no
/// handler.
#[must_use]
pub fn ledger_job(service: Privacy) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: LEDGER_KIND,
            queue: QUEUE,
            max_attempts: 10,
            timeout: Duration::from_secs(120),
            critical: true,
        },
        Arc::new(Ledger(service)),
    )
}

struct HandleRequest(Privacy);

impl JobHandler for HandleRequest {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: TaskArgs = cx.args()?;
            match self
                .0
                .execute_task(
                    args.request_id,
                    &args.module,
                    cx.attempt(),
                    cx.max_attempts(),
                )
                .await
            {
                Ok(TaskOutcome::Done | TaskOutcome::Skipped) => Ok(()),
                Ok(TaskOutcome::Waiting) => Err(JobError::snooze(WAIT_SNOOZE)),
                Ok(TaskOutcome::Retry) => Err(JobError::retryable("the handler is unavailable")),
                Ok(TaskOutcome::Failed) => Err(JobError::permanent(
                    "task_failed",
                    "the handler failed; see the request's task",
                )),
                Err(e) => Err(job_error(&e)),
            }
        })
    }
}

/// `privacy.handle_request {request_id, module}`: eight attempts, 30 minutes each. Enqueue it with
/// `unique_key = privacy.task:<request>:<module>:<retry generation>`.
#[must_use]
pub fn handle_request_job(service: Privacy) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: HANDLE_KIND,
            queue: QUEUE,
            max_attempts: 8,
            timeout: Duration::from_secs(30 * 60),
            critical: true,
        },
        Arc::new(HandleRequest(service)),
    )
}

struct Assemble(Privacy);

impl JobHandler for Assemble {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: RequestArgs = cx.args()?;
            match self.0.assemble_export(args.request_id).await {
                Ok(()) => Ok(()),
                Err(e) => {
                    // The last attempt: the job is discarded after this, so the request itself
                    // records the failure (and `:retry` can restart the assembly).
                    if cx.attempt() >= cx.max_attempts()
                        && let Err(record) = self.0.fail_assembly(args.request_id, &e).await
                    {
                        tracing::warn!(error = %record, "privacy: the assembly failure could not be recorded");
                    }
                    Err(job_error(&e))
                }
            }
        })
    }
}

/// `privacy.assemble_export {request_id}`.
#[must_use]
pub fn assemble_export_job(service: Privacy) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ASSEMBLE_KIND,
            queue: QUEUE,
            max_attempts: 8,
            timeout: Duration::from_secs(10 * 60),
            critical: true,
        },
        Arc::new(Assemble(service)),
    )
}

struct Sweep(Privacy);

impl JobHandler for Sweep {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0
                .plan_sweep()
                .await
                .map(|run| tracing::debug!(%run, "privacy: sweep planned"))
                .map_err(|e| job_error(&e))
        })
    }
}

/// `privacy.sweep`: plans one `privacy.expire` job per handler.
#[must_use]
pub fn sweep_job(service: Privacy) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SWEEP_KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Sweep(service)),
    )
}

/// The sweep runs daily at 04:15 UTC; a missed run happens once, an overlapping run is skipped.
#[must_use]
pub fn sweep_schedule() -> StaticSchedule {
    StaticSchedule {
        name: SWEEP_KIND,
        kind: SWEEP_KIND,
        cron: "15 4 * * *",
        timezone: "UTC",
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

struct Expire(Privacy);

impl JobHandler for Expire {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ExpireArgs = cx.args()?;
            match self
                .0
                .run_expire(args.run_id, &args.module, cx.attempt(), cx.max_attempts())
                .await
            {
                Ok(ExpireOutcome::Done | ExpireOutcome::Skipped) => Ok(()),
                Ok(ExpireOutcome::Retry) => Err(JobError::retryable("the handler is unavailable")),
                Ok(ExpireOutcome::Failed) => Err(JobError::permanent(
                    "expire_failed",
                    "the handler failed; see the sweep row",
                )),
                Err(e) => Err(job_error(&e)),
            }
        })
    }
}

/// `privacy.expire {run_id, module}`: one handler's part of a sweep.
#[must_use]
pub fn expire_job(service: Privacy) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: EXPIRE_KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Expire(service)),
    )
}

struct Deadlines(Privacy);

impl JobHandler for Deadlines {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0
                .check_deadlines()
                .await
                .map(|_| ())
                .map_err(|e| job_error(&e))
        })
    }
}

/// `privacy.deadlines`: day-20 alerts and day-25 escalations.
#[must_use]
pub fn deadlines_job(service: Privacy) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DEADLINES_KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Deadlines(service)),
    )
}

/// The deadline check runs hourly at minute 5 and skips a run that overlaps the previous one.
#[must_use]
pub fn deadlines_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DEADLINES_KIND,
        kind: DEADLINES_KIND,
        cron: "5 * * * *",
        timezone: "UTC",
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}
