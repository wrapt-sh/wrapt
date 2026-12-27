//! Registered jobs (plan D3, D15, D16): `ab.start_scheduled` starts an approved experiment at its
//! `start_at`, `ab.archive_due` archives decided experiments 30 days after their flag was
//! archived, and `ab.refresh` is the health and results refresh (six-hourly sweep, and the final
//! run that stopping enqueues).

use std::{sync::Arc, time::Duration};

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::flags::publish::Publication;
use crate::{
    AbDeps,
    service::{FollowUpArgs, Service},
};

/// Starts an approved experiment at its `start_at`.
pub const START_SCHEDULED: &str = "ab.start_scheduled";
/// Archives decided experiments whose flag has been archived for 30 days.
pub const ARCHIVE_DUE: &str = "ab.archive_due";
/// The daily stale-flag check: raises `ab.flag_stale` for flags that look finished.
pub const FLAG_STALE_CHECK: &str = "ab.flag_stale_check";
/// Refreshes results; `final` marks the frozen run at stop.
pub const REFRESH: &str = "ab.refresh";
/// Publishes the newest compiled payload of an SDK client (plan D11).
pub const PUBLISH_PAYLOAD: &str = "ab.publish_payload";
/// Creates the follow-up tasks of a recorded decision.
pub const DECISION_FOLLOW_UPS: &str = "ab.decision_follow_ups";

/// Arguments of `ab.publish_payload`: the version is the one that was current when the job was
/// enqueued; the job publishes the newest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PublishArgs {
    pub(crate) client_key: String,
    #[allow(dead_code)]
    pub(crate) version: i64,
    /// Set by a holder that lost its claim: write the newest body at both keys again, even
    /// when it is already marked published (a stale put of the old holder may have landed
    /// after the successor's).
    #[serde(default)]
    pub(crate) republish: bool,
}

struct PublishPayload(Service);

impl JobHandler for PublishPayload {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: PublishArgs = job.args()?;
            // Publication continues while the module is switched off: SDKs keep reading.
            let cx = Ctx::system(PUBLISH_PAYLOAD, self.0.deps.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.0.run_publish_payload(&cx, &args.client_key, args.republish) => match result {
                    Ok(Publication::Done) => Ok(()),
                    Ok(Publication::Busy) => Err(JobError::snooze(PUBLISH_BUSY_DELAY)),
                    Err(e) => Err(failed(&e, "the payload could not be published")),
                },
            }
        })
    }
}

/// How long a publication waits while another publisher of the client is live.
const PUBLISH_BUSY_DELAY: Duration = Duration::from_secs(15);

/// The payload publication job.
#[must_use]
pub fn publish_payload_job(deps: AbDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        // The object store may be down for a while: more attempts than the other jobs.
        JobSpec {
            max_attempts: 10,
            ..spec(PUBLISH_PAYLOAD, "default", 2)
        },
        Arc::new(PublishPayload(Service::new(deps))),
    )
}

/// How long a job waits while a plugin purge holds the purge fence.
const FENCE_DELAY: Duration = Duration::from_secs(60);

/// A failed run: while the purge fence is set the job snoozes, writing nothing and burning no
/// attempt (it resumes after an enable, or is cancelled by the purge); anything else retries.
fn failed(e: &wrapt_ab_api::AbError, message: &'static str) -> JobError {
    if matches!(e, wrapt_ab_api::AbError::Disabled) {
        JobError::snooze(FENCE_DELAY)
    } else {
        JobError::retryable(message)
    }
}

/// How long the follow-up job waits while Tasks is not enabled.
const TASKS_OFF_DELAY: Duration = Duration::from_secs(60);

struct DecisionFollowUps(Service);

impl JobHandler for DecisionFollowUps {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: FollowUpArgs = job.args()?;
            // The decision is recorded, so its tasks are owed even while the module is switched
            // off; they are also owed while Tasks is not enabled: the job waits without using
            // an attempt (ADR-0115, PL7) and each task is created once after enable. The job
            // acts as the platform; a repeat finds the tasks by their idempotency keys.
            if !self.0.deps.tasks.is_available() {
                return Err(JobError::snooze(TASKS_OFF_DELAY));
            }
            let cx = Ctx::system(DECISION_FOLLOW_UPS, self.0.deps.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.0.run_follow_ups(&cx, &args) => result
                    .map(|_| ())
                    .map_err(|e| failed(&e, "the follow-up tasks could not be created")),
            }
        })
    }
}

/// The decision follow-up job: more attempts than the others, Tasks may be down for a while.
#[must_use]
pub fn decision_follow_ups_job(deps: AbDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            max_attempts: 10,
            ..spec(DECISION_FOLLOW_UPS, "default", 2)
        },
        Arc::new(DecisionFollowUps(Service::new(deps))),
    )
}

/// Arguments of `ab.start_scheduled`; the job is a no-op when `start_at` no longer matches the
/// experiment's, so a changed date never starts it early.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StartArgs {
    pub(crate) experiment_id: Uuid,
    pub(crate) start_at: Timestamp,
}

/// Arguments of `ab.refresh`. Without an `experiment_id` the run is the six-hourly sweep over
/// every running experiment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct RefreshArgs {
    #[serde(default)]
    pub(crate) experiment_id: Option<Uuid>,
    #[serde(default, rename = "final")]
    pub(crate) is_final: bool,
}

struct StartScheduled(Service);

impl JobHandler for StartScheduled {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: StartArgs = job.args()?;
            // The job acts as the platform, never as the person who approved: whether a person
            // approved is re-checked from the stored `approved_by`.
            let cx = Ctx::system(START_SCHEDULED, self.0.deps.clock.clone());
            if self.0.enabled(&cx).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.0.run_scheduled_start(&cx, args) => result
                    .map_err(|e| failed(&e, "the A/B tests store is unavailable")),
            }
        })
    }
}

struct ArchiveDue(Service);

impl JobHandler for ArchiveDue {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(ARCHIVE_DUE, self.0.deps.clock.clone());
            if self.0.enabled(&cx).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.0.run_archive_due(&cx) => result
                    .map(|_| ())
                    .map_err(|e| failed(&e, "the A/B tests store is unavailable")),
            }
        })
    }
}

struct FlagStaleCheck(Service);

impl JobHandler for FlagStaleCheck {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(FLAG_STALE_CHECK, self.0.deps.clock.clone());
            if self.0.enabled(&cx).is_err() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.0.run_flag_stale(&cx) => result
                    .map(|_| ())
                    .map_err(|e| failed(&e, "the A/B tests store is unavailable")),
            }
        })
    }
}

/// The results refresh (plan D15): the health and alerts of one running experiment, the sweep
/// over all of them, or the final run at stop with the cutoff at `stopped_at`.
struct Refresh(Service);

impl JobHandler for Refresh {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: RefreshArgs = job.args()?;
            let cx = Ctx::system(REFRESH, self.0.deps.clock.clone());
            if self.0.enabled(&cx).is_err() {
                return Ok(());
            }
            let work = async {
                match args.experiment_id {
                    Some(id) => self.0.run_health(&cx, id, args.is_final).await.map(|_| 0),
                    None => self.0.run_refresh_all(&cx).await,
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => match result {
                    Ok(0) => Ok(()),
                    Err(e) => Err(failed(&e, "the health check failed")),
                    Ok(_) => Err(JobError::retryable("the health check failed")),
                },
            }
        })
    }
}

fn spec(kind: &'static str, queue: &'static str, minutes: u64) -> JobSpec {
    JobSpec {
        kind,
        queue,
        max_attempts: 3,
        timeout: Duration::from_secs(minutes * 60),
        critical: false,
    }
}

/// The scheduled-start job.
#[must_use]
pub fn start_scheduled_job(deps: AbDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        spec(START_SCHEDULED, "default", 2),
        Arc::new(StartScheduled(Service::new(deps))),
    )
}

/// The daily archive job.
#[must_use]
pub fn archive_due_job(deps: AbDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        spec(ARCHIVE_DUE, "maintenance", 10),
        Arc::new(ArchiveDue(Service::new(deps))),
    )
}

/// The archive schedule: `15 3 * * *` UTC.
#[must_use]
pub fn archive_due_schedule() -> StaticSchedule {
    StaticSchedule {
        name: ARCHIVE_DUE,
        cron: "15 3 * * *",
        timezone: "UTC",
        kind: ARCHIVE_DUE,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// The results refresh job.
#[must_use]
pub fn refresh_job(deps: AbDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        spec(REFRESH, "default", 10),
        Arc::new(Refresh(Service::new(deps))),
    )
}

/// The refresh schedule: every six hours, `0 */6 * * *` UTC, one sweep over the running
/// experiments.
#[must_use]
pub fn refresh_schedule() -> StaticSchedule {
    StaticSchedule {
        name: REFRESH,
        cron: "0 */6 * * *",
        timezone: "UTC",
        kind: REFRESH,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// The daily stale-flag job.
#[must_use]
pub fn flag_stale_job(deps: AbDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        spec(FLAG_STALE_CHECK, "maintenance", 10),
        Arc::new(FlagStaleCheck(Service::new(deps))),
    )
}

/// The stale-flag schedule: `30 3 * * *` UTC.
#[must_use]
pub fn flag_stale_schedule() -> StaticSchedule {
    StaticSchedule {
        name: FLAG_STALE_CHECK,
        cron: "30 3 * * *",
        timezone: "UTC",
        kind: FLAG_STALE_CHECK,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
