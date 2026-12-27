//! The worker (plan D5 to D8): claims jobs under per-queue concurrency limits, runs them with the
//! enqueuing actor's context, keeps their leases alive, and records every outcome exactly once.
//!
//! One attempt is supervised by one task: the handler runs in a spawned task (so a panic is
//! caught and the future can be dropped at once), and the supervisor races it against the
//! timeout, the lease heartbeat, self-fencing, a cancellation request and shutdown. The reason
//! the handler's token fired decides the outcome ([`crate::backoff::decide`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{Notify, Semaphore};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{MissedTickBehavior, interval, interval_at, sleep};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::CorrelationId;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, DbError, RetryPolicy, Tx, retry_tx};

use crate::actor::{ActorGuard, ActorRejection, JobActor};
use crate::backoff::{self, AttemptResult, Transition};
use crate::error::JobsError;
use crate::handler::{CancelReason, CancelSignal, JobCtx, JobError, JobHandler};
use crate::metrics::Outcome;
use crate::outcome::{Lease, apply};
use crate::registry::{JobSpec, Jobs};
use crate::wake::{JobNotifier, JobWakes};
use crate::{JOBS_LOCK_NAMESPACE, JobId, JobState, SCHEMA};

/// How often a claim is retried when two queues claimed jobs of one ordering key at once.
const CLAIM_ATTEMPTS: usize = 3;
/// The name of the index that makes two running jobs of one ordering key impossible.
const ORDERING_RUNNING_INDEX: &str = "job_ordering_running_idx";
/// The longest the self-fencing check waits between two looks at the clock.
const FENCE_TICK: Duration = Duration::from_millis(50);

/// How long after a failed heartbeat the next one is tried (at most a quarter of the heartbeat
/// period, so the retry lands before the fence).
const HEARTBEAT_RETRY: Duration = Duration::from_secs(1);

/// The earliest `run_at` of a queue's pending jobs (`NULL` when none, or the queue is paused):
/// one ordered seek per priority on `job_fetch_idx` (queue, priority, run_at, id), no scan.
const NEXT_DUE_SQL: &str = "SELECT CASE WHEN EXISTS (SELECT 1 FROM jobs.queue q WHERE q.name = $1 AND NOT q.paused) \
     THEN (SELECT min(r) FROM (SELECT (SELECT j.run_at FROM jobs.job j WHERE j.queue = $1 \
       AND j.state IN ('available', 'retryable') AND j.priority = p \
       AND NOT j.cancel_requested ORDER BY j.run_at LIMIT 1) AS r \
       FROM generate_series(0, 4) p) t) END";

/// What a queue probe saw.
#[derive(Debug, Clone, Copy)]
enum Due {
    /// Nothing is pending (or the queue is paused).
    Idle,
    /// Work is pending but not due before this instant.
    Later(Timestamp),
    /// Work is due, or the claim could not run: try again after `poll_interval`.
    Blocked,
}

/// Settings of a [`Worker`].
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// The queues to serve; empty serves every registered queue.
    pub queues: Vec<String>,
    /// How long a lease lasts (2 min). Heartbeats come every third of it.
    pub lease: Duration,
    /// How long a queue loop waits before it claims again when it has no wakes (200 ms); with
    /// wakes ([`Worker::with_wakes`]), how long it waits to retry work that is due but could not
    /// be claimed (an ordering key held elsewhere, the cluster limit full).
    pub poll_interval: Duration,
    /// With wakes: the longest an idle queue loop sleeps without a wake or a known `run_at` (10 s).
    /// It covers enqueuers that send no wake (an older binary) and jobs the reaper released.
    pub fallback_poll: Duration,
    /// How long a handler gets to stop after a cancellation was requested (10 s).
    pub cancel_grace: Duration,
    /// How long shutdown waits for running handlers (30 s).
    pub shutdown_grace: Duration,
    /// The most jobs this worker runs at once per queue (16); the queue's cluster-wide limit
    /// applies on top.
    pub local_concurrency: usize,
    /// The worker's id in `jobs.job.worker_id`; a fresh one when `None`.
    pub worker_id: Option<String>,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            queues: Vec::new(),
            lease: Duration::from_secs(120),
            poll_interval: Duration::from_millis(200),
            fallback_poll: Duration::from_secs(10),
            cancel_grace: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(30),
            local_concurrency: 16,
            worker_id: None,
        }
    }
}

/// What [`Worker::run_once`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunReport {
    /// Jobs claimed.
    pub claimed: u32,
    /// Attempts that completed the job.
    pub completed: u32,
    /// Attempts that left the job `retryable`.
    pub retried: u32,
    /// Jobs discarded.
    pub discarded: u32,
    /// Jobs snoozed.
    pub snoozed: u32,
    /// Jobs cancelled.
    pub cancelled: u32,
    /// Jobs released without using the attempt (shutdown, unknown kind).
    pub released: u32,
    /// Attempts whose lease was lost.
    pub lease_lost: u32,
    /// Attempts whose outcome could not be recorded (a database error): the row stays `running`
    /// and the reaper recovers it. Not counted under any outcome above.
    pub unrecorded: u32,
}

impl RunReport {
    fn count(&mut self, outcome: Option<Outcome>) {
        self.claimed += 1;
        let Some(outcome) = outcome else {
            self.unrecorded += 1;
            return;
        };
        let slot = match outcome {
            Outcome::Completed => &mut self.completed,
            Outcome::Retried => &mut self.retried,
            Outcome::Discarded => &mut self.discarded,
            Outcome::Snoozed => &mut self.snoozed,
            Outcome::Cancelled => &mut self.cancelled,
            Outcome::Released => &mut self.released,
            Outcome::LeaseLost => &mut self.lease_lost,
        };
        *slot += 1;
    }
}

/// A job this worker just claimed.
#[derive(Debug)]
struct Claimed {
    id: JobId,
    queue: String,
    kind: String,
    args: Value,
    attempt: u32,
    max_attempts: u32,
    actor: Value,
    correlation_id: CorrelationId,
    lease_until: Timestamp,
}

struct Inner {
    jobs: Jobs,
    db: Db,
    cx: Ctx,
    guard: Arc<dyn ActorGuard>,
    config: WorkerConfig,
    worker_id: String,
    wakes: Option<JobWakes>,
}

/// Claims and runs jobs. Build one with [`Jobs::worker`].
pub struct Worker {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("worker_id", &self.inner.worker_id)
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

impl Jobs {
    /// A worker over `db`. `cx` is a system context (it begins the worker's own transactions);
    /// `guard` builds the context each job runs with (plan D7).
    #[must_use]
    pub fn worker(
        &self,
        db: Db,
        cx: Ctx,
        guard: Arc<dyn ActorGuard>,
        config: WorkerConfig,
    ) -> Worker {
        let worker_id = config
            .worker_id
            .clone()
            .unwrap_or_else(|| format!("worker-{}", uuid::Uuid::now_v7()));
        Worker {
            inner: Arc::new(Inner {
                jobs: self.clone(),
                db,
                cx,
                guard,
                config,
                worker_id,
                wakes: None,
            }),
        }
    }
}

impl Worker {
    /// Makes the queue loops wait for wakes (`wakes`, fed by the `jobs_wake` listener) and for the
    /// earliest known `run_at` instead of probing every `poll_interval`; `fallback_poll` bounds
    /// the wait. Without it the loops poll as before.
    #[must_use]
    pub fn with_wakes(mut self, wakes: JobWakes) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.wakes = Some(wakes);
        }
        self
    }

    /// The worker's id as stored in `jobs.job.worker_id`.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.inner.worker_id
    }

    /// One round: claims what is due in every served queue (up to the queue limits and this
    /// worker's local concurrency), runs the claimed jobs to the end and records their
    /// outcomes. Jobs that become due during the round wait for the next call.
    ///
    /// # Errors
    /// [`JobsError::UnknownQueue`] for a configured queue that is not registered, or the first
    /// database error of a claim (jobs claimed before it still run).
    pub async fn run_once(&self) -> Result<RunReport, JobsError> {
        let inner = &self.inner;
        let queues = inner.served_queues()?;
        let stop = CancellationToken::new();
        let mut running = JoinSet::new();
        let mut first_error = None;
        for queue in &queues {
            match inner.claim(queue, inner.config.local_concurrency).await {
                Ok((claimed, _)) => {
                    for job in claimed {
                        running.spawn(Arc::clone(inner).run_claimed(job, stop.clone()));
                    }
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        let mut report = RunReport::default();
        while let Some(joined) = running.join_next().await {
            match joined {
                Ok(outcome) => report.count(outcome),
                Err(e) => tracing::error!(error = %e, "a job supervisor task failed"),
            }
        }
        first_error.map_or(Ok(report), Err)
    }

    /// Serves the queues until `shutdown` resolves: polls each queue, runs jobs, then stops
    /// claiming, fires every running job's token with [`CancelReason::Shutdown`] and waits up to
    /// `shutdown_grace` for the handlers. Handlers that finish are recorded; the others are
    /// dropped and their jobs released without using the attempt (plan D8).
    ///
    /// # Errors
    /// [`JobsError::UnknownQueue`] for a configured queue that is not registered.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), JobsError> {
        let queues = self.inner.served_queues()?;
        let stop = CancellationToken::new();
        let mut loops = JoinSet::new();
        for queue in queues {
            loops.spawn(Arc::clone(&self.inner).queue_loop(queue, stop.clone()));
        }
        shutdown.await;
        stop.cancel();
        while let Some(joined) = loops.join_next().await {
            if let Err(e) = joined {
                tracing::error!(error = %e, "a queue loop failed");
            }
        }
        Ok(())
    }
}

impl Inner {
    fn served_queues(&self) -> Result<Vec<String>, JobsError> {
        let registered = &self.jobs.registry.queues;
        if self.config.queues.is_empty() {
            return Ok(registered.keys().map(|q| (*q).to_owned()).collect());
        }
        for q in &self.config.queues {
            if !registered.contains_key(q.as_str()) {
                return Err(JobsError::UnknownQueue(q.clone()));
            }
        }
        Ok(self.config.queues.clone())
    }

    async fn queue_loop(self: Arc<Self>, queue: String, stop: CancellationToken) {
        let local = self.config.local_concurrency.max(1);
        let slots = Arc::new(Semaphore::new(local));
        let freed = Arc::new(Notify::new());
        let wake = self.wakes.as_ref().map(|w| w.notify_for(&queue));
        let mut running = JoinSet::new();
        while !stop.is_cancelled() {
            while running.try_join_next().is_some() {}
            let free = slots.available_permits();
            let mut due = Due::Idle;
            let mut claimed_any = false;
            if free > 0 {
                match self.claim(&queue, free).await {
                    Ok((claimed, probe)) => {
                        due = probe;
                        claimed_any = !claimed.is_empty();
                        for job in claimed {
                            let Ok(permit) = Arc::clone(&slots).acquire_owned().await else {
                                break;
                            };
                            let inner = Arc::clone(&self);
                            let (stop, freed) = (stop.clone(), Arc::clone(&freed));
                            running.spawn(async move {
                                inner.run_claimed(job, stop).await;
                                drop(permit);
                                freed.notify_one();
                            });
                        }
                    }
                    Err(e) => {
                        tracing::warn!(%queue, error = %e, "claiming jobs failed");
                        due = Due::Blocked;
                    }
                }
            }
            let Some(wake) = &wake else {
                tokio::select! {
                    () = sleep(self.config.poll_interval) => {}
                    () = freed.notified() => {}
                    () = stop.cancelled() => {}
                }
                continue;
            };
            // A claim may have left more behind: look again at once while there is room.
            if claimed_any && slots.available_permits() > 0 {
                continue;
            }
            let wait = if free == 0 {
                self.config.fallback_poll
            } else {
                self.wait_for(due)
            };
            tokio::select! {
                () = sleep(wait) => {}
                () = wake.notified() => {}
                () = freed.notified() => {}
                () = stop.cancelled() => {}
            }
        }
        while running.join_next().await.is_some() {}
    }

    /// How long an idle loop with wakes sleeps after a round that saw `due`.
    fn wait_for(&self, due: Due) -> Duration {
        let fallback = self.config.fallback_poll;
        match due {
            Due::Idle => fallback,
            Due::Blocked => self.config.poll_interval.min(fallback),
            Due::Later(at) => {
                let now = self.jobs.clock.now().as_jiff();
                let until = at.as_jiff().duration_since(now);
                Duration::try_from(until).map_or(self.config.poll_interval, |d| d.min(fallback))
            }
        }
    }

    /// Claims up to `want` due jobs of `queue` under the queue's advisory lock and the
    /// cluster-wide limit (plan D6).
    async fn claim(&self, queue: &str, want: usize) -> Result<(Vec<Claimed>, Due), JobsError> {
        if want == 0 {
            return Ok((Vec::new(), Due::Blocked));
        }
        let mut tries = 0;
        loop {
            tries += 1;
            match self.claim_once(queue, want).await {
                Err(JobsError::Db(DbError::Conflict {
                    constraint: Some(c),
                    ..
                })) if c == ORDERING_RUNNING_INDEX && tries < CLAIM_ATTEMPTS => {
                    tracing::debug!(%queue, "two queues claimed one ordering key; claiming again");
                }
                other => return other,
            }
        }
    }

    /// Whether `queue` has a job that looks due (and is not paused): one statement, no lock. An
    /// idle poll stops here; the claim below still decides (ordering keys, limits).
    async fn looks_due(&self, queue: &str) -> Result<bool, JobsError> {
        let now = self.jobs.clock.now();
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let due: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM jobs.queue q WHERE q.name = $1 AND NOT q.paused) \
             AND EXISTS (SELECT 1 FROM jobs.job j WHERE j.queue = $1 \
                         AND j.state IN ('available', 'retryable') AND j.run_at <= $2 \
                         AND NOT j.cancel_requested)",
        )
        .bind(queue)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(due)
    }

    /// The earliest `run_at` among the queue's pending jobs, `None` when nothing is pending or the
    /// queue is paused: one statement, no lock, one ordered seek per priority on the pending-job
    /// index.
    async fn next_due(&self, queue: &str) -> Result<Option<Timestamp>, JobsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let at: Option<Timestamp> = sqlx::query_scalar(NEXT_DUE_SQL)
            .bind(queue)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(at)
    }

    async fn claim_once(&self, queue: &str, want: usize) -> Result<(Vec<Claimed>, Due), JobsError> {
        let due = if self.wakes.is_some() {
            match self.next_due(queue).await? {
                None => Due::Idle,
                Some(at) if at > self.jobs.clock.now() => Due::Later(at),
                Some(_) => Due::Blocked,
            }
        } else if self.looks_due(queue).await? {
            Due::Blocked
        } else {
            Due::Idle
        };
        if matches!(due, Due::Idle | Due::Later(_)) {
            return Ok((Vec::new(), due));
        }
        let want = i64::try_from(want).unwrap_or(i64::MAX);
        let worker_id = self.worker_id.clone();
        let queue = queue.to_owned();
        let lease = self.config.lease;
        let jobs = self.jobs.clone();
        let claimed = retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
            let (worker_id, queue, jobs) = (worker_id.clone(), queue.clone(), jobs.clone());
            Box::pin(async move {
                // Its own statement, so the claim below takes its snapshot after any claimer
                // that held the lock has committed. Not a checked query: the SQL lint bans
                // advisory locks there.
                sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
                    .bind(JOBS_LOCK_NAMESPACE)
                    .bind(&queue)
                    .execute(&mut **tx)
                    .await?;
                let now = jobs.clock.now();
                let lease_until = backoff::after(now, lease);
                let rows = sqlx::query!(
                    "WITH free AS ( \
                       SELECT greatest(q.max_concurrency - (SELECT count(*) FROM jobs.job r \
                         WHERE r.queue = q.name AND r.state = 'running'), 0) AS n \
                       FROM jobs.queue q WHERE q.name = $1 AND NOT q.paused), \
                     next AS ( \
                       SELECT j.id FROM jobs.job j \
                       WHERE j.queue = $1 AND j.state IN ('available', 'retryable') AND j.run_at <= $2 \
                         AND NOT j.cancel_requested \
                         AND (j.ordering_key IS NULL OR NOT EXISTS ( \
                           SELECT 1 FROM jobs.job o WHERE o.ordering_key = j.ordering_key \
                             AND o.id <> j.id AND (o.state = 'running' OR (o.state IN \
                             ('available', 'retryable') AND o.ordering_seq < j.ordering_seq)))) \
                       ORDER BY j.priority, j.run_at, j.id \
                       LIMIT least($3::bigint, COALESCE((SELECT n FROM free), 0)) \
                       FOR UPDATE SKIP LOCKED) \
                     UPDATE jobs.job j SET state = 'running', attempt = j.attempt + 1, \
                       lease_until = $4, worker_id = $5, updated_at = $2 \
                     FROM next WHERE j.id = next.id \
                     RETURNING j.id, j.queue, j.kind, j.args, j.attempt, j.max_attempts, j.actor, \
                       j.correlation_id",
                    queue,
                    now,
                    want,
                    lease_until,
                    worker_id,
                )
                .fetch_all(&mut **tx)
                .await?;
                Ok::<_, JobsError>(
                    rows.into_iter()
                        .map(|r| Claimed {
                            id: JobId::from_uuid(r.id),
                            queue: r.queue,
                            kind: r.kind,
                            args: r.args,
                            attempt: u32::try_from(r.attempt).unwrap_or(u32::MAX),
                            max_attempts: u32::try_from(r.max_attempts).unwrap_or(u32::MAX),
                            actor: r.actor,
                            correlation_id: CorrelationId::from_uuid(r.correlation_id),
                            lease_until,
                        })
                        .collect(),
                )
            })
        })
        .await?;
        Ok((claimed, Due::Blocked))
    }

    /// Runs one claimed job to its recorded outcome.
    async fn run_claimed(
        self: Arc<Self>,
        job: Claimed,
        stop: CancellationToken,
    ) -> Option<Outcome> {
        let span = tracing::info_span!(
            "job.run",
            kind = %job.kind,
            queue = %job.queue,
            attempt = job.attempt,
            job_id = %job.id,
            correlation_id = %job.correlation_id,
        );
        self.run_attempt(job, stop).instrument(span).await
    }

    async fn run_attempt(&self, job: Claimed, stop: CancellationToken) -> Option<Outcome> {
        let started = Instant::now();
        let entry = self.jobs.registry.kinds.get(job.kind.as_str());
        let (result, fired) = match entry {
            // A plugin that is not enabled: the job waits, released like a kind this binary lacks.
            Some(_) if !self.jobs.kind_runs(&job.kind) => {
                tracing::debug!(kind = %job.kind, "the owning plugin is not enabled; releasing the job");
                (AttemptResult::UnknownKind, None)
            }
            None => {
                tracing::warn!(kind = %job.kind, "no handler for this job kind in this binary; releasing the job");
                (AttemptResult::UnknownKind, None)
            }
            Some(entry) => {
                self.supervise(&job, entry.spec, &entry.handler, &stop)
                    .await
            }
        };
        let transition = backoff::decide(
            job.attempt,
            job.max_attempts,
            &result,
            fired,
            self.jobs.clock.now(),
            fastrand::f64().mul_add(2.0, -1.0),
        );
        let lost = fired == Some(CancelReason::LeaseLost);
        let outcome = self
            .finish(&job, entry.map(|e| e.spec), &transition, lost)
            .await;
        self.jobs
            .metrics
            .observe_duration(&job.kind, started.elapsed().as_secs_f64());
        outcome
    }

    /// Records `t` and counts it; `None` when recording failed (nothing is counted). After a lost
    /// lease this is the single relinquish attempt.
    async fn finish(
        &self,
        job: &Claimed,
        spec: Option<JobSpec>,
        t: &Transition,
        lease_lost: bool,
    ) -> Option<Outcome> {
        let recording = self.record(job, t);
        let recorded: Result<Option<JobState>, JobsError> = if lease_lost {
            // One attempt, not a retry loop: if connectivity is still down, the reaper or the
            // new owner has the job.
            let wait = self.config.lease.max(Duration::from_secs(1));
            match tokio::time::timeout(wait, recording).await {
                Ok(r) => r,
                Err(_) => Ok(None),
            }
        } else {
            recording.await
        };
        let outcome = match recorded {
            // A cancellation committed while the job ran turns any requeue into `cancelled`.
            Ok(Some(JobState::Cancelled)) if t.state != JobState::Cancelled => Outcome::Cancelled,
            Ok(Some(_)) => t.metric,
            Ok(None) => {
                tracing::warn!(job_id = %job.id, "the lease was lost: nothing was recorded");
                Outcome::LeaseLost
            }
            Err(e) => {
                tracing::error!(job_id = %job.id, error = %e, "could not record the outcome; the reaper will recover the job");
                return None;
            }
        };
        self.jobs.metrics.inc_attempt(&job.kind, outcome);
        if matches!(recorded, Ok(Some(JobState::Discarded))) && t.discarded {
            if spec.is_some_and(|s| s.critical) {
                self.jobs.metrics.inc_discarded_critical(&job.kind);
                tracing::error!(kind = %job.kind, job_id = %job.id, "a critical job was discarded");
            } else {
                tracing::warn!(kind = %job.kind, job_id = %job.id, "a job was discarded");
            }
        }
        Some(outcome)
    }

    async fn record(&self, job: &Claimed, t: &Transition) -> Result<Option<JobState>, JobsError> {
        let lease = Lease {
            id: job.id,
            worker_id: Some(self.worker_id.clone()),
            attempt: job.attempt,
        };
        let jobs = self.jobs.clone();
        let t = t.clone();
        retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
            let (lease, t, jobs) = (lease.clone(), t.clone(), jobs.clone());
            Box::pin(async move { apply(tx, &jobs.notifier, &lease, &t, jobs.clock.now()).await })
        })
        .await
    }

    /// Runs the actor hook and the handler under supervision and returns what happened and why
    /// the token fired, if it did.
    async fn supervise(
        &self,
        job: &Claimed,
        spec: JobSpec,
        handler: &Arc<dyn JobHandler>,
        stop: &CancellationToken,
    ) -> (AttemptResult, Option<CancelReason>) {
        let signal = CancelSignal::new();
        let clock = Arc::clone(&self.jobs.clock);
        let deadline = backoff::after(clock.now(), spec.timeout);
        let mut task = AttemptTask(tokio::spawn(
            attempt_body(
                Arc::clone(&self.guard),
                Arc::clone(handler),
                self.db.clone(),
                AttemptInput {
                    id: job.id,
                    kind: job.kind.clone(),
                    queue: job.queue.clone(),
                    attempt: job.attempt,
                    max_attempts: job.max_attempts,
                    args: job.args.clone(),
                    actor: job.actor.clone(),
                    correlation_id: job.correlation_id,
                    worker_id: self.worker_id.clone(),
                    notifier: self.jobs.notifier.clone(),
                },
                deadline,
                Arc::clone(&signal),
                Arc::clone(&clock),
            )
            .instrument(tracing::Span::current()),
        ));

        let lease = self.config.lease;
        let third = (lease / 3).max(Duration::from_millis(1));
        let mut heartbeat_tick = interval_at(tokio::time::Instant::now() + third, third);
        heartbeat_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut fence_tick = interval(third.min(FENCE_TICK));
        fence_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let timeout = sleep(spec.timeout);
        tokio::pin!(timeout);
        let mut grace: Option<Pin<Box<tokio::time::Sleep>>> = None;
        let mut heartbeat: Option<HeartbeatFuture> = None;
        let mut covered_until = job.lease_until;
        let mut lease_lost = false;
        let mut stop_seen = false;

        let result = loop {
            let event = tokio::select! {
                joined = &mut task.0 => Event::Finished(joined),
                () = &mut timeout => Event::TimedOut,
                () = async {
                    match grace.as_mut() {
                        Some(g) => g.await,
                        None => std::future::pending().await,
                    }
                } => Event::GraceOver,
                beat = async {
                    match heartbeat.as_mut() {
                        Some(h) => h.await,
                        None => std::future::pending().await,
                    }
                } => Event::Beat(beat),
                _ = heartbeat_tick.tick(), if heartbeat.is_none() => Event::BeatDue,
                _ = fence_tick.tick() => Event::FenceCheck,
                () = stop.cancelled(), if !stop_seen => Event::Stop,
            };
            match event {
                Event::Finished(joined) => break from_join(joined),
                Event::TimedOut => {
                    signal.fire(CancelReason::Timeout);
                    task.drop_now().await;
                    break AttemptResult::Retryable {
                        code: "timeout",
                        message: format!("the attempt exceeded its timeout of {:?}", spec.timeout),
                    };
                }
                Event::GraceOver => {
                    task.drop_now().await;
                    break AttemptResult::Cancelled;
                }
                Event::BeatDue => {
                    heartbeat = Some(self.heartbeat(job));
                }
                Event::Beat(beat) => {
                    heartbeat = None;
                    match beat {
                        Ok(Some((cancel_requested, until))) => {
                            covered_until = until;
                            if cancel_requested && signal.reason().is_none() {
                                signal.fire(CancelReason::Requested);
                                grace = Some(Box::pin(sleep(self.config.cancel_grace)));
                            }
                        }
                        Ok(None) => lease_lost = true,
                        Err(e) => {
                            tracing::warn!(job_id = %job.id, error = %e, "heartbeat failed; trying again");
                            // Retry soon: waiting a full third of the lease would reach the
                            // fence, so one failure would stop the job.
                            heartbeat_tick.reset_after(
                                HEARTBEAT_RETRY.min(third / 4).max(Duration::from_millis(1)),
                            );
                        }
                    }
                }
                Event::FenceCheck => {
                    if self.jobs.clock.now() >= backoff::before(covered_until, third) {
                        tracing::warn!(job_id = %job.id, "no heartbeat succeeded in time; stopping the job (self-fencing)");
                        lease_lost = true;
                    }
                }
                Event::Stop => {
                    stop_seen = true;
                    if signal.reason().is_none() {
                        signal.fire(CancelReason::Shutdown);
                        grace = Some(Box::pin(sleep(self.config.shutdown_grace)));
                    }
                }
            }
            if lease_lost {
                signal.fire(CancelReason::LeaseLost);
                task.drop_now().await;
                break AttemptResult::Cancelled;
            }
        };
        let fired = if lease_lost {
            Some(CancelReason::LeaseLost)
        } else {
            signal.reason()
        };
        (result, fired)
    }

    /// One heartbeat: extends the lease and reports whether cancellation was requested. `None`
    /// means the job is no longer this worker's.
    fn heartbeat(&self, job: &Claimed) -> HeartbeatFuture {
        let (db, cx, jobs) = (self.db.clone(), self.cx.clone(), self.jobs.clone());
        let (id, attempt, worker_id) = (job.id, job.attempt, self.worker_id.clone());
        let lease = self.config.lease;
        Box::pin(async move {
            let now = jobs.clock.now();
            let until = backoff::after(now, lease);
            let mut tx = Tx::begin(&db, SCHEMA, &cx).await?;
            let row = sqlx::query_scalar!(
                "UPDATE jobs.job SET lease_until = $4, updated_at = $5 \
                 WHERE id = $1 AND worker_id = $2 AND attempt = $3 AND state = 'running' \
                 RETURNING cancel_requested",
                id.as_uuid(),
                worker_id,
                i64::from(attempt),
                until,
                now,
            )
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(row.map(|cancel_requested| (cancel_requested, until)))
        })
    }
}

type HeartbeatFuture =
    Pin<Box<dyn Future<Output = Result<Option<(bool, Timestamp)>, JobsError>> + Send>>;

enum Event {
    Finished(Result<AttemptResult, JoinError>),
    TimedOut,
    GraceOver,
    BeatDue,
    Beat(Result<Option<(bool, Timestamp)>, JobsError>),
    FenceCheck,
    Stop,
}

/// The spawned attempt; dropping it (or calling [`drop_now`](Self::drop_now)) drops the
/// handler's future.
struct AttemptTask(JoinHandle<AttemptResult>);

impl AttemptTask {
    /// Aborts the task and waits until its future is gone.
    async fn drop_now(&mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for AttemptTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn from_join(joined: Result<AttemptResult, JoinError>) -> AttemptResult {
    match joined {
        Ok(result) => result,
        Err(e) if e.is_panic() => AttemptResult::Retryable {
            code: "panic",
            message: "the handler panicked".to_owned(),
        },
        Err(_) => AttemptResult::Cancelled,
    }
}

struct AttemptInput {
    id: JobId,
    kind: String,
    queue: String,
    attempt: u32,
    max_attempts: u32,
    args: Value,
    actor: Value,
    correlation_id: CorrelationId,
    worker_id: String,
    notifier: JobNotifier,
}

/// The actor hook, then the handler.
async fn attempt_body(
    guard: Arc<dyn ActorGuard>,
    handler: Arc<dyn JobHandler>,
    db: Db,
    input: AttemptInput,
    deadline: Timestamp,
    signal: Arc<CancelSignal>,
    clock: Arc<dyn wrapt_core::time::Clock>,
) -> AttemptResult {
    let Ok(actor) = serde_json::from_value::<Actor>(input.actor) else {
        return AttemptResult::Permanent {
            code: "permanent",
            message: "the stored actor cannot be decoded".to_owned(),
        };
    };
    let cx = match guard
        .context(JobActor {
            actor: &actor,
            correlation_id: input.correlation_id,
            clock: &clock,
            deadline,
        })
        .await
    {
        Ok(cx) => cx,
        Err(ActorRejection::GrantRevoked) => {
            return AttemptResult::Permanent {
                code: "grant_revoked",
                message: "the agent grant behind this job was revoked".to_owned(),
            };
        }
        Err(ActorRejection::Inactive) => {
            return AttemptResult::Permanent {
                code: "actor_inactive",
                message: "the actor is no longer active".to_owned(),
            };
        }
        Err(ActorRejection::Unavailable(message)) => {
            return AttemptResult::Retryable {
                code: "actor_unavailable",
                message,
            };
        }
    };
    let jc = JobCtx::new(
        cx,
        db,
        input.id,
        input.kind,
        input.queue,
        input.attempt,
        input.max_attempts,
        input.args,
        input.worker_id,
        signal,
    )
    .with_notifier(input.notifier);
    match handler.run(&jc).await {
        Ok(()) => AttemptResult::Ok,
        Err(JobError::Retryable(message)) => AttemptResult::Retryable {
            code: "failed",
            message,
        },
        Err(JobError::Permanent { code, message }) => AttemptResult::Permanent { code, message },
        Err(JobError::Snooze(delay)) => AttemptResult::Snooze(delay),
        Err(JobError::Cancelled) => AttemptResult::Cancelled,
    }
}
