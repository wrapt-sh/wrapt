//! Registered CRM jobs (CC4 D8, D15, D19): `crm.complete_task` (durable completion after a CRM
//! decision) and the scheduled `crm.hygiene`, `crm.reconcile` and `crm.housekeeping`.

use std::{sync::Arc, time::Duration};

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{CrmError, NextActionKind};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_tasks_api::{TaskPatch, TaskStatus, TasksError};

use crate::{
    CrmDeps,
    service::{Failure, Service},
};

/// The kind that completes a task after a CRM decision.
pub const COMPLETE_TASK: &str = "crm.complete_task";
/// The kind that reports deals without a next action.
pub const HYGIENE: &str = "crm.hygiene";
/// The kind that repairs the mirror and the summaries.
pub const RECONCILE: &str = "crm.reconcile";
/// The kind that purges old tool requests, merge records and signals (the trash goes through
/// the privacy sweeper's `crm.trash` rule).
pub const HOUSEKEEPING: &str = "crm.housekeeping";
/// The kind that evaluates the daily signal rules (`pilot_activity_drop`).
pub const SIGNALS_DAILY: &str = "crm.signals_daily";
/// The kind that re-reads the last three days from the providers.
pub const SIGNALS_RECONCILE: &str = "crm.signals_reconcile";
/// The kind that reads 90 days of one company from the providers.
pub const BACKFILL_COMPANY: &str = "crm.backfill_company";
/// The kind that raises the Inbox notice of a signal.
pub const SIGNAL_DELIVER: &str = "crm.signal_deliver";
/// The kind that resolves the Inbox notice of an acknowledged signal.
pub const SIGNAL_RESOLVE: &str = "crm.signal_resolve";

#[derive(Clone, Copy)]
enum Work {
    Hygiene,
    Reconcile,
    Housekeeping,
    SignalsDaily,
    SignalsReconcile,
}

impl Work {
    const fn kind(self) -> &'static str {
        match self {
            Self::Hygiene => HYGIENE,
            Self::Reconcile => RECONCILE,
            Self::Housekeeping => HOUSEKEEPING,
            Self::SignalsDaily => SIGNALS_DAILY,
            Self::SignalsReconcile => SIGNALS_RECONCILE,
        }
    }
}

struct Maintenance {
    service: Service,
    work: Work,
}

fn retry(e: Failure) -> JobError {
    match CrmError::from(e) {
        CrmError::Disabled => JobError::retryable("the crm is turned off"),
        _ => JobError::retryable("the crm maintenance store is unavailable"),
    }
}

impl JobHandler for Maintenance {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(self.work.kind(), self.service.deps.clock.clone());
            // A disabled run does nothing; the schedule's next fire catches up.
            if self.service.enabled(&cx).is_err() {
                return Ok(());
            }
            let work = async {
                match self.work {
                    Work::Hygiene => self.service.run_hygiene(&cx).await.map(|_| ()),
                    Work::Reconcile => self.service.run_reconcile(&cx).await,
                    Work::Housekeeping => self.service.run_housekeeping(&cx).await,
                    Work::SignalsDaily => self.service.run_signals_daily(&cx).await,
                    Work::SignalsReconcile => self.service.run_signals_reconcile(&cx).await,
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => match result {
                    Err(Failure::Error(CrmError::Disabled)) => Ok(()),
                    other => other.map_err(retry),
                },
            }
        })
    }
}

fn maintenance(deps: CrmDeps, work: Work) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: work.kind(),
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Maintenance {
            // The retention job keeps running while the plugin is `disabled` or in
            // `maintenance` (ADR-0115 A2): personal data does not outlive its retention.
            service: match work {
                Work::Housekeeping => Service::new(deps).for_retention(),
                _ => Service::new(deps),
            },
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

/// Weekdays at 07:00 UTC: reports deals without an accepted next action (D15).
#[must_use]
pub fn hygiene_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    maintenance(deps, Work::Hygiene)
}
/// The hygiene schedule: `0 7 * * 1-5` UTC.
#[must_use]
pub fn hygiene_schedule() -> StaticSchedule {
    schedule(HYGIENE, "0 7 * * 1-5")
}
/// Nightly: repairs the mirror and the company summaries (D8).
#[must_use]
pub fn reconcile_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    maintenance(deps, Work::Reconcile)
}
/// The reconcile schedule: `30 2 * * *` UTC.
#[must_use]
pub fn reconcile_schedule() -> StaticSchedule {
    schedule(RECONCILE, "30 2 * * *")
}
/// Nightly: purges old tool requests, merge records and signals (D19). The deal and company
/// trash is the privacy sweeper's `crm.trash` rule, so legal holds apply.
#[must_use]
pub fn housekeeping_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    maintenance(deps, Work::Housekeeping)
}
/// The housekeeping schedule: `30 3 * * *` UTC.
#[must_use]
pub fn housekeeping_schedule() -> StaticSchedule {
    schedule(HOUSEKEEPING, "30 3 * * *")
}

/// Daily at 06:00 UTC, after the providers' 02:00 summaries: evaluates `pilot_activity_drop` on
/// the complete day before (CC5 D6).
#[must_use]
pub fn signals_daily_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    maintenance(deps, Work::SignalsDaily)
}
/// The daily signals schedule: `0 6 * * *` UTC.
#[must_use]
pub fn signals_daily_schedule() -> StaticSchedule {
    schedule(SIGNALS_DAILY, "0 6 * * *")
}

/// Nightly at 02:30 UTC: re-applies the last three days from every registered provider (CC5 D12).
#[must_use]
pub fn signals_reconcile_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    maintenance(deps, Work::SignalsReconcile)
}
/// The signals restatement schedule: `30 2 * * *` UTC.
#[must_use]
pub fn signals_reconcile_schedule() -> StaticSchedule {
    schedule(SIGNALS_RECONCILE, "30 2 * * *")
}

#[derive(Deserialize)]
struct BackfillArgs {
    company: Uuid,
}

struct Backfill {
    service: Service,
}

impl JobHandler for Backfill {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: BackfillArgs = job.args()?;
            // Bookkeeping like the feed: it runs while the module is off.
            let cx = Ctx::system(BACKFILL_COMPANY, self.service.deps.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.backfill_company(&cx, args.company) => result.map_err(retry),
            }
        })
    }
}

/// Reads 90 days of one company from the registered providers, enqueued by the `crm.timeline`
/// consumer when a domain is added or an account is linked (CC5 D12). Retried while a provider
/// is unavailable; re-applied facts never fire rules.
#[must_use]
pub fn backfill_company_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: BACKFILL_COMPANY,
            queue: "bulk",
            max_attempts: 5,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Backfill {
            service: Service::new(deps),
        }),
    )
}

#[derive(Deserialize)]
struct CompleteArgs {
    #[allow(dead_code)]
    task_id: Uuid,
    task_key: String,
    /// The next-action kind the decision applies to; a task changed to another kind since is
    /// left open. Absent for a decision that covers every next action (a closed deal).
    #[serde(default)]
    kind: Option<String>,
}

/// How long a completion waits before it asks again while Tasks is not enabled.
const TASKS_OFF_DELAY: Duration = Duration::from_secs(60);

struct CompleteTask {
    deps: CrmDeps,
}

impl JobHandler for CompleteTask {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: CompleteArgs = job.args()?;
            // The deciding actor completes the task; bookkeeping, so it ignores `crm.enabled`.
            let cx = job.cx();
            // Durable work: with Tasks off the job waits and keeps its attempts (ADR-0115).
            let Some(tasks) = self.deps.tasks.get() else {
                return Err(JobError::snooze(TASKS_OFF_DELAY));
            };
            let task = match tasks.get(cx, &args.task_key).await {
                Ok(task) => task,
                // Gone or no longer readable by the actor: nothing left to complete.
                Err(TasksError::NotFound) => return Ok(()),
                Err(
                    TasksError::Disabled | TasksError::Unavailable | TasksError::RateLimited { .. },
                ) => {
                    return Err(JobError::retryable("tasks are unavailable"));
                }
                Err(_) => return Err(JobError::permanent("task_read", "the task cannot be read")),
            };
            if matches!(task.status, TaskStatus::Done | TaskStatus::Canceled) {
                return Ok(());
            }
            if let Some(kind) = args.kind.as_deref()
                && crate::service::mirror::kind_of(&task).map(NextActionKind::as_str) != Some(kind)
            {
                return Ok(());
            }
            let patch: TaskPatch = serde_json::from_value(json!({"status": "done"}))
                .map_err(|_| JobError::permanent("patch", "the completion patch is invalid"))?;
            match tasks
                .update(cx, &args.task_key, patch, Some(task.version))
                .await
            {
                Ok(_) | Err(TasksError::NotFound) => Ok(()),
                Err(
                    TasksError::Disabled | TasksError::Unavailable | TasksError::RateLimited { .. },
                ) => Err(JobError::retryable("tasks are unavailable")),
                Err(TasksError::VersionConflict { .. }) => {
                    Err(JobError::retryable("the task changed meanwhile"))
                }
                Err(_) => Err(JobError::permanent(
                    "task_update",
                    "the task cannot be completed",
                )),
            }
        })
    }
}

/// Completes a task after a CRM decision (`:close … next_actions: complete`, a held meeting).
/// Idempotent: a task that is done, canceled or gone is a success. Retried while Tasks is
/// unavailable.
#[must_use]
pub fn complete_task_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: COMPLETE_TASK,
            queue: "default",
            max_attempts: 8,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(CompleteTask { deps }),
    )
}

#[derive(Deserialize)]
struct SignalArgs {
    signal_id: Uuid,
    /// The recipient and the delivery the firing transaction decided (`item` or `folded`).
    #[serde(default)]
    recipient: Option<Uuid>,
    #[serde(default)]
    delivery: Option<String>,
    /// The UTC day the cap counted (the folded item's day).
    #[serde(default)]
    day: Option<wrapt_core::Date>,
}

struct SignalJob {
    service: Service,
    resolve: bool,
}

impl JobHandler for SignalJob {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: SignalArgs = job.args()?;
            // Bookkeeping of a committed signal: it runs even while the module is off.
            let cx = Ctx::system(
                if self.resolve {
                    SIGNAL_RESOLVE
                } else {
                    SIGNAL_DELIVER
                },
                self.service.deps.clock.clone(),
            );
            let work = async {
                if self.resolve {
                    self.service
                        .resolve_signal_notice(&cx, args.signal_id)
                        .await
                } else {
                    self.service
                        .deliver_signal(
                            &cx,
                            args.signal_id,
                            args.recipient,
                            args.delivery.as_deref(),
                            args.day,
                        )
                        .await
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => result.map_err(retry),
            }
        })
    }
}

fn signal_job(deps: CrmDeps, kind: &'static str, resolve: bool) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind,
            queue: "default",
            max_attempts: 8,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(SignalJob {
            service: Service::new(deps),
            resolve,
        }),
    )
}

/// Raises the Inbox notice of a signal (D7), enqueued in the firing transaction. Re-checks the
/// acknowledgement after raising and resolves the notice if it came meanwhile. Retried.
#[must_use]
pub fn signal_deliver_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    signal_job(deps, SIGNAL_DELIVER, false)
}

/// Resolves the Inbox notice of an acknowledged signal (D7, D9), enqueued in the acknowledging
/// transaction. Retried until the Inbox answers.
#[must_use]
pub fn signal_resolve_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    signal_job(deps, SIGNAL_RESOLVE, true)
}
