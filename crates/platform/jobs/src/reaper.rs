//! The reaper (plan D9): returns `running` jobs whose lease expired to the queue.
//!
//! After each reap it samples the queue gauges (D13) and raises the staleness alert; [`Reaper::run`]
//! repeats that every interval, and [`Reaper::run_as_singleton`] does so under the singleton
//! `jobs.reaper` (D11) so one process in the cluster reaps at a time.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use tokio::time::sleep;
use wrapt_core::Ctx;
use wrapt_db::{Db, RetryPolicy, retry_tx};

use crate::backoff::{self, Transition};
use crate::error::JobsError;
use crate::metrics::WorkflowSample;
use crate::outcome::{Lease, apply};
use crate::registry::Jobs;
use crate::singleton::Singletons;
use crate::{JobState, SCHEMA};

/// The singleton name the reaper runs under.
pub const SINGLETON_NAME: &str = "jobs.reaper";

/// An available job older than this on one of [`ALERT_QUEUES`] is an alert (ADR-0007).
const ALERT_AGE_SECONDS: f64 = 300.0;
/// How far past a workflow's wake time it must be before its wait counts as overdue (SV9 D16).
const WORKFLOW_OVERDUE: Duration = Duration::from_secs(5 * 60);
/// The queues whose backlog raises the alert.
const ALERT_QUEUES: [&str; 2] = ["default", "llm"];

/// The most jobs one reap handles; the rest wait for the next one.
const REAP_BATCH: i64 = 1000;

/// Settings of the [`Reaper`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaperConfig {
    /// How often the reaper runs (5 s).
    pub interval: Duration,
}

impl Default for ReaperConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(5),
        }
    }
}

/// What one reap did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReapReport {
    /// Jobs whose lease had expired.
    pub reaped: u32,
    /// Of those, returned to `retryable`.
    pub retried: u32,
    /// Of those, `discarded` because their attempts were spent.
    pub discarded: u32,
    /// Of those, `cancelled` because cancellation had been requested.
    pub cancelled: u32,
    /// Queues whose gauges were sampled after the reap.
    pub sampled_queues: u32,
}

/// Returns jobs with expired leases to the queue.
#[derive(Debug, Clone)]
pub struct Reaper {
    jobs: Jobs,
    db: Db,
    cx: Ctx,
    config: ReaperConfig,
}

impl Jobs {
    /// A reaper over `db`; `cx` is a system context.
    #[must_use]
    pub fn reaper(&self, db: Db, cx: Ctx, config: ReaperConfig) -> Reaper {
        Reaper {
            jobs: self.clone(),
            db,
            cx,
            config,
        }
    }
}

impl Reaper {
    /// Reaps once: in one transaction, every `running` job whose lease ended before now becomes
    /// `cancelled` if cancellation was requested, else `discarded` (code `lease_expired`, an
    /// alert for critical kinds) when its attempts are spent, else `retryable` at once with the
    /// error `lease_expired`. The worker id and the lease are cleared.
    ///
    /// # Errors
    /// A database error.
    pub async fn run_once(&self) -> Result<ReapReport, JobsError> {
        let jobs = self.jobs.clone();
        let (mut report, discarded) =
            retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
                let jobs = jobs.clone();
                Box::pin(async move {
                    let now = jobs.clock.now();
                    let rows = sqlx::query!(
                        "SELECT id, kind, attempt, max_attempts, cancel_requested, worker_id \
                     FROM jobs.job WHERE state = 'running' AND lease_until < $1 \
                     ORDER BY lease_until, id LIMIT $2 FOR UPDATE SKIP LOCKED",
                        now,
                        REAP_BATCH,
                    )
                    .fetch_all(&mut **tx)
                    .await?;
                    let mut report = ReapReport::default();
                    let mut discarded = Vec::new();
                    for row in rows {
                        let attempt = u32::try_from(row.attempt).unwrap_or(u32::MAX);
                        let max_attempts = u32::try_from(row.max_attempts).unwrap_or(u32::MAX);
                        let t: Transition =
                            backoff::reap(attempt, max_attempts, row.cancel_requested, now);
                        let lease = Lease {
                            id: crate::JobId::from_uuid(row.id),
                            worker_id: row.worker_id,
                            attempt,
                        };
                        let Some(state) = apply(tx, &jobs.notifier, &lease, &t, now).await? else {
                            continue;
                        };
                        report.reaped += 1;
                        match state {
                            JobState::Cancelled => report.cancelled += 1,
                            JobState::Discarded => {
                                report.discarded += 1;
                                discarded.push((row.kind, lease.id));
                            }
                            _ => report.retried += 1,
                        }
                    }
                    Ok::<_, JobsError>((report, discarded))
                })
            })
            .await?;
        for (kind, id) in discarded {
            if self.jobs.kind(&kind).is_some_and(|s| s.critical) {
                self.jobs.metrics.inc_discarded_critical(&kind);
                tracing::error!(%kind, job_id = %id, "a critical job was discarded: its lease expired with no attempts left");
            } else {
                tracing::warn!(%kind, job_id = %id, "a job was discarded: its lease expired with no attempts left");
            }
        }
        if report.reaped > 0 {
            tracing::warn!(reaped = report.reaped, "reaped jobs whose lease expired");
        }
        report.sampled_queues = self.sample().await?;
        Ok(report)
    }

    /// Samples queue and live workflow gauges and raises the alert for a stale backlog on
    /// `default` or `llm`. Returns how many queues were sampled. Only jobs this server would run
    /// count as waiting: those of a plugin wait for the plugin's own workers.
    async fn sample(&self) -> Result<u32, JobsError> {
        let jobs = self.jobs.clone();
        let (now, due, running, workflows) =
            retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
                let jobs = jobs.clone();
                Box::pin(async move {
                    let now = jobs.clock.now();
                    let kinds: Vec<String> = jobs
                        .kinds()
                        .iter()
                        .filter(|k| jobs.kind_runs(k.kind))
                        .map(|k| k.kind.to_owned())
                        .collect();
                    let due = sqlx::query!(
                        "SELECT queue, count(*) AS \"depth!\", min(run_at) AS oldest \
                         FROM jobs.job WHERE state IN ('available', 'retryable') AND run_at <= $1 \
                           AND kind = ANY($2) \
                         GROUP BY queue",
                        now,
                        &kinds,
                    )
                    .fetch_all(&mut **tx)
                    .await?;
                    let running = sqlx::query!(
                        "SELECT queue, count(*) AS \"running!\" FROM jobs.job \
                         WHERE state = 'running' GROUP BY queue"
                    )
                    .fetch_all(&mut **tx)
                    .await?;
                    let workflows = sqlx::query!(
                        "SELECT kind, \
                           count(*) FILTER (WHERE state = 'running') AS \"running!\", \
                           count(*) FILTER (WHERE state = 'waiting') AS \"waiting!\", \
                           count(*) FILTER (WHERE state = 'waiting' AND wake_at < $1) AS \"overdue!\" \
                         FROM jobs.workflow_run WHERE state IN ('running', 'waiting') GROUP BY kind",
                        backoff::before(now, WORKFLOW_OVERDUE),
                    )
                    .fetch_all(&mut **tx)
                    .await?;
                    Ok::<_, JobsError>((now, due, running, workflows))
                })
            })
            .await?;
        let due: BTreeMap<_, _> = due
            .into_iter()
            .map(|r| (r.queue, (r.depth, r.oldest)))
            .collect();
        let running: BTreeMap<_, _> = running.into_iter().map(|r| (r.queue, r.running)).collect();
        let mut workflows: BTreeMap<_, _> = workflows
            .into_iter()
            .map(|row| {
                (
                    row.kind,
                    WorkflowSample {
                        running: row.running,
                        waiting: row.waiting,
                        overdue: row.overdue,
                    },
                )
            })
            .collect();
        for kind in self.jobs.registry.workflows.keys() {
            workflows.entry((*kind).to_owned()).or_default();
        }
        self.jobs.metrics.set_workflow_samples(workflows);
        let queues = self.jobs.queues();
        for queue in &queues {
            let name = queue.name;
            let (depth, oldest) = due.get(name).copied().unwrap_or((0, None));
            let age = oldest.map_or(0.0, |o| {
                now.as_jiff()
                    .duration_since(o.as_jiff())
                    .as_secs_f64()
                    .max(0.0)
            });
            let running = running.get(name).copied().unwrap_or(0);
            self.jobs
                .metrics
                .set_queue_sample(name, depth, age, running);
            if ALERT_QUEUES.contains(&name) && age > ALERT_AGE_SECONDS {
                tracing::error!(
                    queue = name,
                    oldest_age_seconds = age,
                    depth,
                    "the oldest available job has waited more than 5 minutes: the workers are not keeping up"
                );
            }
        }
        Ok(u32::try_from(queues.len()).unwrap_or(u32::MAX))
    }

    /// Reaps every `config.interval` until `shutdown` resolves. A failed pass is logged and the
    /// next one runs on time; a pass that has started is finished first.
    ///
    /// # Errors
    /// None today.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), JobsError> {
        self.run_loop(shutdown).await;
        Ok(())
    }

    /// Like [`run`](Self::run), but only the leader of the singleton `jobs.reaper` reaps. When
    /// the lease is lost the pass is dropped at once; on shutdown the current pass finishes and
    /// the lease is released.
    ///
    /// # Errors
    /// As for [`Singletons::run`].
    pub async fn run_as_singleton(
        self,
        singletons: &Singletons,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), JobsError> {
        singletons
            .run(SINGLETON_NAME, shutdown, |leader| {
                let reaper = self.clone();
                async move {
                    reaper
                        .run_loop(leader.stopping().clone().cancelled_owned())
                        .await;
                }
            })
            .await
    }

    async fn run_loop(&self, stop: impl Future<Output = ()> + Send) {
        tokio::pin!(stop);
        loop {
            if let Err(e) = self.run_once().await {
                tracing::error!(error = %e, "a reaper pass failed; trying again at the next interval");
            }
            tokio::select! {
                () = sleep(self.config.interval) => {}
                () = &mut stop => return,
            }
        }
    }
}
