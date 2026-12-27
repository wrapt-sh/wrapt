//! Scheduled Threads work registered with the job runner (plan D3, D6, D11). This group (G5) adds
//! the pool and queue jobs; the lifecycle jobs (idle suspend, TTL, tiering, grants, partitions)
//! arrive with G9.
//!
//! | Kind | Schedule (UTC) | What |
//! |---|---|---|
//! | `threads.dispatch` | every minute | admits queued threads, interactive before loop runs, oldest first |
//! | `threads.pool.uncool` | every minute | ends cooling, resumes threads waiting for capacity |
//! | `threads.pool.release_watchdog` | every minute | suspends sandboxes whose seat release is unconfirmed for 10 minutes |
//! | `threads.pool.health` | every five minutes | probes every bucket's credential |
//! | `threads.grants.reconcile` | every minute | revokes stale agent grants, adopts unrecorded ones, finishes open intents |
//! | `threads.grants.renew` | every ten minutes | extends live agent grants, rotates the ones at seven days |
//! | `threads.acl.sweep` | every minute | recomputes the stored principals of every retained thread with two or more classes (group changes emit no event) |
//! | `threads.approval_timeout` | every minute | leaves a thread `idle` (waiting for the approval) after 30 unanswered minutes |
//! | `threads.idle_suspend` | every minute | suspends idle threads with nobody present (THR-FR-101) |
//! | `threads.waiting` | every minute | tells owners of threads awaiting a reply for five minutes |
//! | `threads.ttl` | hourly | warns at 12 suspended days, finishes at 14 (THR-FR-104) |
//! | `threads.tiering` | hourly, at :30 | hot to cold after three days, purge 30 days after finishing |
//! | `threads.loop_run.expire` | every minute | ends loop-run threads still queued or active ten minutes after their run's deadline (AG6d D15) |
//! | `threads.github_tokens` | every minute | revokes the GitHub tokens of threads that gained a class or ended, and tells a guest to refresh its credentials (runs with the kill switch off) |
//! | `threads.first_input.release` | every minute | sends a held first message without its files after 15 minutes (threads-composer TC6) |
//! | `threads.event_partitions` | daily, 03:10 | creates the monthly partitions of `threads.event` |
//! | `threads.cloud_servers` | every minute | settles the cloud servers Wrapt created: finds one whose create answer was lost by its tag, moves `creating` to `running`, notices one deleted outside Wrapt (OV4d) |
//! | `threads.agent_catalog.refresh` | every six hours, and when the start dialog finds a listing missing, old or failed; OpenCode alone when a person opens the model menu | lists the agents' models with their own CLIs on this computer, for threads on the host runner (OS5b-1) |

use std::{sync::Arc, time::Duration};

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_threads_api::ThreadsError;

use crate::grants;
use crate::pool::{health, jobs};
use crate::sweeps;
use crate::{ENABLED, ThreadsDeps};

/// The kind of the backstop job that ends loop-run threads left past their run's deadline.
pub const LOOP_RUN_EXPIRE_KIND: &str = "threads.loop_run.expire";

/// The kind of the job that releases a held first message nobody released.
pub const FIRST_INPUT_RELEASE_KIND: &str = "threads.first_input.release";

/// The kind of the job that revokes the GitHub tokens of threads that gained a class or ended.
pub const GITHUB_TOKENS_KIND: &str = "threads.github_tokens";

#[derive(Clone, Copy)]
enum Work {
    Dispatch,
    Uncool,
    ReleaseWatchdog,
    Health,
    GrantsReconcile,
    GrantsRenew,
    AclSweep,
    ApprovalTimeout,
    IdleSuspend,
    Waiting,
    Ttl,
    Tiering,
    EventPartitions,
    LoopRunExpire,
    GithubTokens,
    CloudServers,
    FirstInputRelease,
    AgentCatalogRefresh,
}

impl Work {
    const fn kind(self) -> &'static str {
        match self {
            Self::Dispatch => "threads.dispatch",
            Self::Uncool => "threads.pool.uncool",
            Self::ReleaseWatchdog => "threads.pool.release_watchdog",
            Self::Health => "threads.pool.health",
            Self::GrantsReconcile => "threads.grants.reconcile",
            Self::GrantsRenew => "threads.grants.renew",
            Self::AclSweep => "threads.acl.sweep",
            Self::ApprovalTimeout => "threads.approval_timeout",
            Self::IdleSuspend => "threads.idle_suspend",
            Self::Waiting => "threads.waiting",
            Self::Ttl => "threads.ttl",
            Self::Tiering => "threads.tiering",
            Self::EventPartitions => "threads.event_partitions",
            Self::LoopRunExpire => LOOP_RUN_EXPIRE_KIND,
            Self::GithubTokens => GITHUB_TOKENS_KIND,
            Self::CloudServers => crate::runner::cloud::KIND,
            Self::FirstInputRelease => FIRST_INPUT_RELEASE_KIND,
            Self::AgentCatalogRefresh => crate::agent_catalog::REFRESH_KIND,
        }
    }
    const fn cron(self) -> &'static str {
        match self {
            Self::Health => "*/5 * * * *",
            Self::GrantsRenew => "*/10 * * * *",
            Self::Ttl => "0 * * * *",
            Self::Tiering => "30 * * * *",
            Self::EventPartitions => "10 3 * * *",
            Self::AgentCatalogRefresh => "0 */6 * * *",
            _ => "* * * * *",
        }
    }
}

struct Handler {
    deps: ThreadsDeps,
    work: Work,
    /// The migrator pool of `Platform.ddl`, for the partition job only.
    ddl: Option<sqlx::PgPool>,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(self.work.kind(), self.deps.clock.clone());
            // The kill switch silences the work; it catches up when the module is turned on. The
            // loop-run expiry is the exception: it only ends run machines and releases their
            // grants, so an orphan must not outlive its deadline because Threads is off (AG6d D15).
            // The GitHub token job is the other: it only removes access.
            if !matches!(self.work, Work::LoopRunExpire | Work::GithubTokens)
                && !self.deps.settings.is_on(&ENABLED, cx.principal())
            {
                return Ok(());
            }
            let args: crate::service::catalog::RefreshArgs = match self.work {
                Work::AgentCatalogRefresh => job.args()?,
                _ => crate::service::catalog::RefreshArgs::default(),
            };
            let work = async {
                match self.work {
                    Work::Dispatch => jobs::dispatch(&self.deps).await.map(|_| ()),
                    Work::Uncool => jobs::uncool(&self.deps).await.map(|_| ()),
                    Work::ReleaseWatchdog => jobs::release_watchdog(&self.deps).await.map(|_| ()),
                    Work::Health => health::check_all(&self.deps).await.map(|_| ()),
                    Work::GrantsReconcile => grants::reconcile(&self.deps).await.map(|_| ()),
                    Work::GrantsRenew => grants::renew(&self.deps).await.map(|_| ()),
                    Work::AclSweep => crate::acl_sweep::sweep(&self.deps).await.map(|_| ()),
                    Work::ApprovalTimeout => {
                        crate::approvals::timeout(&self.deps).await.map(|_| ())
                    }
                    Work::IdleSuspend => sweeps::idle_suspend(&self.deps).await.map(|_| ()),
                    Work::Waiting => sweeps::waiting(&self.deps).await.map(|_| ()),
                    Work::Ttl => sweeps::ttl(&self.deps).await.map(|_| ()),
                    Work::Tiering => sweeps::tiering(&self.deps).await.map(|_| ()),
                    Work::LoopRunExpire => crate::loop_expire::loop_run_expire(&self.deps)
                        .await
                        .map(|_| ()),
                    Work::GithubTokens => crate::github_tokens::reconcile(&self.deps)
                        .await
                        .map(|_| ()),
                    Work::CloudServers => crate::runner::cloud::reconcile(&self.deps)
                        .await
                        .map(|_| ()),
                    Work::FirstInputRelease => {
                        sweeps::first_input_release(&self.deps).await.map(|_| ())
                    }
                    Work::AgentCatalogRefresh => match args.agent {
                        Some(agent) => crate::agent_catalog::check(&self.deps, agent).await,
                        None => crate::agent_catalog::refresh(&self.deps).await.map(|_| ()),
                    },
                    Work::EventPartitions => match &self.ddl {
                        Some(ddl) => sweeps::event_partitions(ddl, cx.now()).await.map(|_| ()),
                        None => Err(ThreadsError::Unavailable),
                    },
                }
            };
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = work => match result {
                    Err(ThreadsError::Disabled) | Ok(()) => Ok(()),
                    Err(_) => Err(JobError::retryable("the threads store is unavailable")),
                },
            }
        })
    }
}

fn job(deps: ThreadsDeps, work: Work) -> (JobSpec, Arc<dyn JobHandler>) {
    job_with(deps, work, None)
}

fn job_with(
    deps: ThreadsDeps,
    work: Work,
    ddl: Option<sqlx::PgPool>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: work.kind(),
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Handler { deps, work, ddl }),
    )
}

fn schedule(work: Work) -> StaticSchedule {
    StaticSchedule {
        name: work.kind(),
        cron: work.cron(),
        timezone: "UTC",
        kind: work.kind(),
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// `threads.dispatch`: admits queued threads.
#[must_use]
pub fn dispatch_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Dispatch)
}
/// Every minute.
#[must_use]
pub fn dispatch_schedule() -> StaticSchedule {
    schedule(Work::Dispatch)
}
/// `threads.agent_catalog.refresh`: lists the agents' models with their own CLIs on this computer
/// (OS5b-1 D2); nothing where the computer has no catalog source.
#[must_use]
pub fn agent_catalog_refresh_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::AgentCatalogRefresh)
}
/// Every six hours.
#[must_use]
pub fn agent_catalog_refresh_schedule() -> StaticSchedule {
    schedule(Work::AgentCatalogRefresh)
}
/// `threads.pool.uncool`: ends cooling and resumes threads waiting for capacity.
#[must_use]
pub fn uncool_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Uncool)
}
/// Every minute.
#[must_use]
pub fn uncool_schedule() -> StaticSchedule {
    schedule(Work::Uncool)
}
/// `threads.pool.release_watchdog`: suspends sandboxes whose seat release is unconfirmed.
#[must_use]
pub fn release_watchdog_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::ReleaseWatchdog)
}
/// Every minute.
#[must_use]
pub fn release_watchdog_schedule() -> StaticSchedule {
    schedule(Work::ReleaseWatchdog)
}
/// `threads.pool.health`: probes the seats.
#[must_use]
pub fn health_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Health)
}
/// Every five minutes.
#[must_use]
pub fn health_schedule() -> StaticSchedule {
    schedule(Work::Health)
}
/// `threads.grants.reconcile`: keeps agent grants consistent with threads (plan D8).
#[must_use]
pub fn grants_reconcile_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::GrantsReconcile)
}
/// Every minute.
#[must_use]
pub fn grants_reconcile_schedule() -> StaticSchedule {
    schedule(Work::GrantsReconcile)
}
/// `threads.grants.renew`: extends live agent grants and rotates the ones at seven days.
#[must_use]
pub fn grants_renew_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::GrantsRenew)
}
/// Every ten minutes.
#[must_use]
pub fn grants_renew_schedule() -> StaticSchedule {
    schedule(Work::GrantsRenew)
}
/// `threads.acl.sweep`: keeps the stored principals of multi-class threads current (plan D5).
#[must_use]
pub fn acl_sweep_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::AclSweep)
}
/// Every minute.
#[must_use]
pub fn acl_sweep_schedule() -> StaticSchedule {
    schedule(Work::AclSweep)
}
/// `threads.approval_timeout`: an approval unanswered for 30 minutes leaves the thread idle.
#[must_use]
pub fn approval_timeout_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::ApprovalTimeout)
}
/// Every minute.
#[must_use]
pub fn approval_timeout_schedule() -> StaticSchedule {
    schedule(Work::ApprovalTimeout)
}
/// `threads.idle_suspend`: suspends idle threads with nobody present (THR-FR-101).
#[must_use]
pub fn idle_suspend_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::IdleSuspend)
}
/// Every minute.
#[must_use]
pub fn idle_suspend_schedule() -> StaticSchedule {
    schedule(Work::IdleSuspend)
}
/// `threads.waiting`: tells owners of threads awaiting a reply for five minutes.
#[must_use]
pub fn waiting_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Waiting)
}
/// Every minute.
#[must_use]
pub fn waiting_schedule() -> StaticSchedule {
    schedule(Work::Waiting)
}
/// `threads.ttl`: warns at 12 suspended days and finishes at 14 (THR-FR-104).
#[must_use]
pub fn ttl_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Ttl)
}
/// Hourly.
#[must_use]
pub fn ttl_schedule() -> StaticSchedule {
    schedule(Work::Ttl)
}
/// `threads.tiering`: moves hot workspaces to cold after three days and purges finished ones
/// after 30.
#[must_use]
pub fn tiering_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::Tiering)
}
/// Hourly, at half past.
#[must_use]
pub fn tiering_schedule() -> StaticSchedule {
    schedule(Work::Tiering)
}
/// `threads.event_partitions`: creates the monthly partitions of `threads.event`. `ddl` is the
/// composition root's migrator pool (`Platform.ddl`), whose login role can `SET ROLE
/// harness_migrator`; the partitions are created as `harness_migrator`. The module's own role
/// cannot create partitions.
#[must_use]
pub fn event_partitions_job(
    deps: ThreadsDeps,
    ddl: sqlx::PgPool,
) -> (JobSpec, Arc<dyn JobHandler>) {
    job_with(deps, Work::EventPartitions, Some(ddl))
}
/// Daily at 03:10 UTC.
#[must_use]
pub fn event_partitions_schedule() -> StaticSchedule {
    schedule(Work::EventPartitions)
}
/// `threads.loop_run.expire`: ends loop-run threads still queued or active ten minutes after
/// their run's deadline (AG6d D15).
#[must_use]
pub fn loop_run_expire_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::LoopRunExpire)
}
/// Every minute.
#[must_use]
pub fn loop_run_expire_schedule() -> StaticSchedule {
    schedule(Work::LoopRunExpire)
}

/// `threads.github_tokens`: revokes the GitHub tokens of threads that gained a class or ended,
/// and pushes `refresh_credentials` to a guest that can take it. Runs with the kill switch off.
#[must_use]
pub fn github_tokens_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::GithubTokens)
}
/// Every minute.
#[must_use]
pub fn github_tokens_schedule() -> StaticSchedule {
    schedule(Work::GithubTokens)
}

/// `threads.cloud_servers`: settles the cloud servers Wrapt created (OV4d, plan D4 step 4).
#[must_use]
pub fn cloud_servers_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::CloudServers)
}
/// Every minute.
#[must_use]
pub fn cloud_servers_schedule() -> StaticSchedule {
    schedule(Work::CloudServers)
}

/// `threads.first_input.release`: sends the first message of a thread created with
/// `hold_first_input` without its files when nobody released it within 15 minutes, and notes
/// it in the chat (threads-composer TC6).
#[must_use]
pub fn first_input_release_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    job(deps, Work::FirstInputRelease)
}
/// Every minute.
#[must_use]
pub fn first_input_release_schedule() -> StaticSchedule {
    schedule(Work::FirstInputRelease)
}
