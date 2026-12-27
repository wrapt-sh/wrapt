//! Test helpers for background jobs (ADR-0007, plan D7 and D16): [`drain_until_idle`] runs a
//! worker over every registered queue until no job is left to run, [`TrustedActors`] and
//! [`RevokedGrants`] are doubles of the actor hook, [`jobs_of_kind`] lists the jobs of a kind.
//!
//! Behind the `jobs` feature, so crates that only need the database kit do not build
//! `wrapt-jobs`. `wrapt-jobs`' own unit tests must not use this module (they would link a
//! second copy of the crate); its integration tests and every other crate's tests may.
//!
//! Reads go through the public `wrapt-jobs` API ([`Jobs::list`]), so no queries are recorded
//! in this crate.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::GrantId;
use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::time::ManualClock;
use wrapt_db::Db;
use wrapt_jobs::{
    ActorGuard, ActorRejection, JobActor, JobFilter, JobId, JobRow, JobState, Jobs, JobsError,
    MAX_LIST_LIMIT, RunReport, WorkerConfig,
};

use crate::TestKitError;

/// The principal a trusting guard gives an actor: the system principal for platform actors, an
/// agent principal for agents and a member session principal for everyone else.
#[must_use]
pub fn principal_for(actor: &Actor) -> Principal {
    match actor {
        Actor::System { .. } | Actor::Integration { .. } if actor.user_id() == SYSTEM_USER_ID => {
            Principal::system()
        }
        Actor::Agent { .. } => Principal::new(actor.user_id(), Role::Member, PrincipalKind::Agent),
        _ => Principal::new(actor.user_id(), Role::Member, PrincipalKind::Session),
    }
}

fn trusted_ctx(job: &JobActor<'_>) -> Result<Ctx, ActorRejection> {
    Ctx::builder(
        job.actor.clone(),
        principal_for(job.actor),
        Arc::clone(job.clock),
    )
    .correlation_id(job.correlation_id)
    .deadline(job.deadline)
    .build()
    .map_err(|e| ActorRejection::Unavailable(e.to_string()))
}

/// An [`ActorGuard`] that accepts every actor and builds the [`Ctx`] with a principal for it
/// ([`principal_for`]), keeping the job's correlation id and deadline.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrustedActors;

impl ActorGuard for TrustedActors {
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>> {
        Box::pin(std::future::ready(trusted_ctx(&job)))
    }
}

/// An [`ActorGuard`] that rejects agent actors whose grant is in the set with
/// [`ActorRejection::GrantRevoked`] and trusts everyone else like [`TrustedActors`].
#[derive(Debug, Clone, Default)]
pub struct RevokedGrants {
    revoked: BTreeSet<GrantId>,
}

impl RevokedGrants {
    /// A guard that revokes `grants`.
    pub fn new(grants: impl IntoIterator<Item = GrantId>) -> Self {
        Self {
            revoked: grants.into_iter().collect(),
        }
    }

    /// Adds `grant` to the revoked set.
    #[must_use]
    pub fn revoking(mut self, grant: GrantId) -> Self {
        self.revoked.insert(grant);
        self
    }
}

impl ActorGuard for RevokedGrants {
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>> {
        let result = match job.actor {
            Actor::Agent { agent, .. } if self.revoked.contains(&agent.grant_id) => {
                Err(ActorRejection::GrantRevoked)
            }
            _ => trusted_ctx(&job),
        };
        Box::pin(std::future::ready(result))
    }
}

/// How [`drain_until_idle`] runs.
#[derive(Clone)]
pub struct DrainOptions {
    /// The actor hook the worker uses ([`TrustedActors`] by default).
    pub guard: Arc<dyn ActorGuard>,
    /// The clock the [`Jobs`] handle was built with. When given, the drain advances it to the
    /// earliest `run_at` of the waiting jobs whenever nothing is due; without it the drain stops
    /// when nothing is due and reports the waiting jobs as [`DrainReport::pending`].
    pub clock: Option<Arc<ManualClock>>,
    /// The most worker rounds to run (100 by default); more is [`TestKitError::NotSettled`].
    pub max_rounds: u32,
}

impl Default for DrainOptions {
    fn default() -> Self {
        Self {
            guard: Arc::new(TrustedActors),
            clock: None,
            max_rounds: 100,
        }
    }
}

impl DrainOptions {
    /// The defaults: [`TrustedActors`], no clock, 100 rounds.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Advance `clock` (the one the [`Jobs`] handle uses) through backoffs and snoozes.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<ManualClock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Use `guard` as the actor hook.
    #[must_use]
    pub fn with_guard(mut self, guard: Arc<dyn ActorGuard>) -> Self {
        self.guard = guard;
        self
    }

    /// The round limit.
    #[must_use]
    pub const fn with_max_rounds(mut self, max_rounds: u32) -> Self {
        self.max_rounds = max_rounds;
        self
    }
}

impl std::fmt::Debug for DrainOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrainOptions")
            .field("clock", &self.clock.is_some())
            .field("max_rounds", &self.max_rounds)
            .finish_non_exhaustive()
    }
}

/// What [`drain_until_idle`] did, summed over its worker rounds.
#[derive(Debug, Clone, Default)]
pub struct DrainReport {
    /// Worker rounds run (`run_once` calls), including the last one in which nothing was due.
    pub rounds: u32,
    /// Attempts that completed their job.
    pub completed: u32,
    /// Attempts that left their job `retryable`.
    pub retried: u32,
    /// Attempts that snoozed their job.
    pub snoozed: u32,
    /// Jobs discarded (spent attempts, permanent errors, a rejected actor).
    pub discarded: u32,
    /// Jobs cancelled.
    pub cancelled: u32,
    /// Jobs still `available`, `retryable` or `running` when the drain stopped: empty when the
    /// queue is idle, the waiting jobs when it stopped without a clock (or because nothing could
    /// be claimed).
    pub pending: Vec<JobRow>,
    /// Completions per kind, derived from the number of `completed` jobs of each registered kind
    /// before and after the drain (kinds with no completion have no entry).
    pub by_kind: BTreeMap<String, u32>,
}

impl DrainReport {
    fn add(&mut self, run: &RunReport) {
        self.completed += run.completed;
        self.retried += run.retried;
        self.snoozed += run.snoozed;
        self.discarded += run.discarded;
        self.cancelled += run.cancelled;
    }
}

fn system_ctx(jobs: &Jobs) -> Ctx {
    Ctx::system("testkit.jobs", Arc::clone(jobs.clock()))
}

/// Every job matching `filter`, newest first.
async fn list_all(
    jobs: &Jobs,
    db: &Db,
    cx: &Ctx,
    filter: JobFilter,
) -> Result<Vec<JobRow>, JobsError> {
    let mut all = Vec::new();
    let mut after: Option<JobId> = None;
    loop {
        let page = jobs
            .list(db, cx, filter.clone(), after, MAX_LIST_LIMIT)
            .await?;
        let done = page.len() < MAX_LIST_LIMIT as usize;
        after = page.last().map(|r| r.id);
        all.extend(page);
        if done || after.is_none() {
            return Ok(all);
        }
    }
}

async fn pending_jobs(jobs: &Jobs, db: &Db, cx: &Ctx) -> Result<Vec<JobRow>, JobsError> {
    let mut pending = Vec::new();
    for state in [JobState::Available, JobState::Retryable, JobState::Running] {
        let filter = JobFilter {
            state: Some(state),
            ..JobFilter::default()
        };
        pending.extend(list_all(jobs, db, cx, filter).await?);
    }
    Ok(pending)
}

async fn completed_by_kind(
    jobs: &Jobs,
    db: &Db,
    cx: &Ctx,
) -> Result<BTreeMap<String, u32>, JobsError> {
    let mut counts: BTreeMap<String, u32> = jobs
        .kinds()
        .into_iter()
        .map(|spec| (spec.kind.to_owned(), 0))
        .collect();
    // One listing for all kinds: the application registers hundreds, and a drain counts twice.
    let filter = JobFilter {
        state: Some(JobState::Completed),
        ..JobFilter::default()
    };
    for row in list_all(jobs, db, cx, filter).await? {
        if let Some(n) = counts.get_mut(&row.kind) {
            *n = n.saturating_add(1);
        }
    }
    Ok(counts)
}

/// Runs a worker over every registered queue until nothing is left to run: repeatedly calls
/// `run_once`; when a round claims nothing and non-final jobs remain, it advances the manual
/// clock to the earliest later `run_at` (only when [`DrainOptions::clock`] is given) and goes on;
/// it ends when no `available`, `retryable` or `running` job remains.
///
/// Without a clock, or when the remaining jobs cannot be claimed (a paused queue, a job running
/// under another worker), it ends when nothing is due, and the jobs that remain are in
/// [`DrainReport::pending`]. Jobs enqueued by handlers during the drain are run in the same call.
///
/// # Errors
/// [`TestKitError::Jobs`] for an error of the worker or of reading the queue;
/// [`TestKitError::NotSettled`] when `max_rounds` rounds did not reach idle (a job that keeps
/// enqueueing itself).
pub async fn drain_until_idle(
    jobs: &Jobs,
    db: &Db,
    opts: DrainOptions,
) -> Result<DrainReport, TestKitError> {
    let cx = system_ctx(jobs);
    let worker = jobs.worker(
        db.clone(),
        cx.clone(),
        Arc::clone(&opts.guard),
        WorkerConfig::default(),
    );
    let before = completed_by_kind(jobs, db, &cx).await?;
    let mut report = DrainReport::default();
    for round in 1..=opts.max_rounds {
        let run = worker.run_once().await?;
        report.rounds = round;
        report.add(&run);
        if run.claimed > 0 {
            continue;
        }
        let pending = pending_jobs(jobs, db, &cx).await?;
        let now = jobs.clock().now();
        let next = pending
            .iter()
            .filter(|j| j.state != JobState::Running && j.run_at > now)
            .map(|j| j.run_at)
            .min();
        match (next, &opts.clock) {
            (Some(at), Some(clock)) => clock.set(at),
            _ => {
                report.pending = pending;
                fill_by_kind(jobs, db, &cx, &before, &mut report).await?;
                return Ok(report);
            }
        }
    }
    Err(TestKitError::NotSettled {
        rounds: opts.max_rounds,
    })
}

async fn fill_by_kind(
    jobs: &Jobs,
    db: &Db,
    cx: &Ctx,
    before: &BTreeMap<String, u32>,
    report: &mut DrainReport,
) -> Result<(), JobsError> {
    let after = completed_by_kind(jobs, db, cx).await?;
    for (kind, n) in after {
        let done = n.saturating_sub(before.get(&kind).copied().unwrap_or(0));
        if done > 0 {
            report.by_kind.insert(kind, done);
        }
    }
    Ok(())
}

/// Every job of `kind`, newest first.
///
/// # Errors
/// [`TestKitError::Jobs`] for a database error.
pub async fn jobs_of_kind(jobs: &Jobs, db: &Db, kind: &str) -> Result<Vec<JobRow>, TestKitError> {
    let filter = JobFilter {
        kind: Some(kind.to_owned()),
        ..JobFilter::default()
    };
    Ok(list_all(jobs, db, &system_ctx(jobs), filter).await?)
}
