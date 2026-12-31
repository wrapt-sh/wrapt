//! The scheduler (plan D12): turns due `jobs.schedule` rows into jobs.
//!
//! One [`Scheduler::tick`] is one `jobs` transaction. It locks up to `batch` due schedules of
//! kinds this binary registers (`FOR UPDATE SKIP LOCKED`), and for each fires the latest due
//! occurrence once (never walking the missed ones), applies the misfire and overlap policies,
//! enqueues in the same transaction and moves the schedule to its next occurrence. All times
//! come from the handle's clock.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::time::sleep;
use wrapt_core::Ctx;
use wrapt_core::id::CorrelationId;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, RetryPolicy, Tx, retry_tx};

use crate::SCHEMA;
use crate::cron::{CronSchedule, format_local};
use crate::enqueue::{Enqueued, JobDraft};
use crate::error::JobsError;
use crate::module_schedules::FIRE_AT;
use crate::registry::Jobs;
use crate::singleton::Singletons;

/// The singleton name the scheduler runs under.
pub const SINGLETON_NAME: &str = "jobs.scheduler";

/// Schedules of unknown kinds are logged at most this often.
const UNKNOWN_KIND_WARN_EVERY: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);

/// Settings of the [`Scheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerConfig {
    /// How often the scheduler ticks (1 s).
    pub tick: Duration,
    /// The most schedules one tick handles (100).
    pub batch: u32,
    /// A schedule that is due longer ago than this is late, and its `misfire` policy applies
    /// (60 s).
    pub misfire_grace: Duration,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(1),
            batch: 100,
            misfire_grace: Duration::from_secs(60),
        }
    }
}

/// What one tick did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Due schedules this tick locked and moved on (not counting those it could not evaluate).
    pub processed: u32,
    /// Of those, how many enqueued a new job.
    pub fired: u32,
    /// Of those, how many fired nothing because they were late and `misfire` is `skip`.
    pub skipped_misfire: u32,
    /// Of those, how many fired nothing because `overlap` is `skip` and a job was still pending.
    pub skipped_overlap: u32,
    /// Unfinished jobs cancelled (or asked to cancel) by `cancel_previous`.
    pub cancelled_previous: u32,
    /// Schedules that could not be handled: a stored cron or zone that no longer parses (left
    /// as it is and logged at every tick), or a queue or args the enqueue refuses (the
    /// occurrence is consumed and an error is logged).
    pub failed: u32,
}

/// Fires due schedules.
#[derive(Debug, Clone)]
pub struct Scheduler {
    jobs: Jobs,
    db: Db,
    cx: Ctx,
    config: SchedulerConfig,
    last_unknown_warn: Arc<Mutex<Option<Timestamp>>>,
}

impl Jobs {
    /// A scheduler over `db`; `cx` is a system context.
    #[must_use]
    pub fn scheduler(&self, db: Db, cx: Ctx, config: SchedulerConfig) -> Scheduler {
        Scheduler {
            jobs: self.clone(),
            db,
            cx,
            config,
            last_unknown_warn: Arc::new(Mutex::new(None)),
        }
    }
}

struct DueSchedule {
    id: uuid::Uuid,
    name: String,
    source: String,
    cron: String,
    timezone: String,
    kind: String,
    args: Value,
    queue: Option<String>,
    misfire: String,
    overlap: String,
    next_run_at: Timestamp,
    actor: Value,
}

impl Scheduler {
    /// Runs one tick at the handle's clock now.
    ///
    /// # Errors
    /// A database error; the tick's transaction is rolled back and nothing moved.
    pub async fn tick(&self) -> Result<TickReport, JobsError> {
        let mut kinds: Vec<String> = self
            .jobs
            .kinds()
            .iter()
            .map(|k| k.kind.to_owned())
            .collect();
        kinds.extend(self.plugin_kinds().await?);
        let running: Vec<String> = kinds
            .iter()
            // The kinds of a plugin that is off do not fire, except those that also run then.
            .filter(|kind| match self.jobs.plugin_kind(kind) {
                Some(of_plugin) => of_plugin.fires,
                None => self.jobs.kind_runs(kind),
            })
            .cloned()
            .collect();
        let batch = i64::from(self.config.batch);
        let grace = jiff::SignedDuration::try_from(self.config.misfire_grace)
            .unwrap_or(jiff::SignedDuration::MAX);
        let jobs = self.jobs.clone();
        let report = retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
            let (jobs, running) = (jobs.clone(), running.clone());
            Box::pin(async move { jobs.tick_in(tx, &running, batch, grace).await })
        })
        .await?;
        self.warn_unknown_kinds(&kinds).await;
        Ok(report)
    }

    /// The job kinds of the installed plugins, whose own programs run the jobs.
    async fn plugin_kinds(&self) -> Result<Vec<String>, JobsError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let kinds = sqlx::query_scalar("SELECT wrapt_api_v1.plugin_job_kinds()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(kinds)
    }

    /// Logs, at most once a minute, how many due schedules are of kinds this binary does not
    /// know. A failure here is not a failure of the tick.
    async fn warn_unknown_kinds(&self, kinds: &[String]) {
        let now = self.jobs.clock.now();
        {
            let last = self
                .last_unknown_warn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(last) = *last {
                let since = now.as_jiff().duration_since(last.as_jiff());
                if since < UNKNOWN_KIND_WARN_EVERY {
                    return;
                }
            }
        }
        let counted = retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
            let kinds = kinds.to_vec();
            Box::pin(async move {
                let unknown = sqlx::query_scalar!(
                    "SELECT count(*) AS \"unknown!\" FROM jobs.schedule \
                     WHERE enabled AND next_run_at <= $1 AND NOT (kind = ANY($2))",
                    now,
                    &kinds,
                )
                .fetch_one(&mut **tx)
                .await?;
                Ok::<_, JobsError>(unknown)
            })
        })
        .await;
        match counted {
            Ok(0) => {}
            Ok(unknown) => {
                *self
                    .last_unknown_warn
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
                tracing::warn!(
                    unknown,
                    "due schedules of job kinds this binary does not register are left for a binary that does"
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not count the due schedules of unknown kinds");
            }
        }
    }

    /// Ticks every `config.tick` until `shutdown` resolves, and again at once while a tick
    /// processed a full batch. A failed tick is logged and the next one runs on time; a tick
    /// that has started is finished first.
    ///
    /// # Errors
    /// None today.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), JobsError> {
        self.run_loop(shutdown).await;
        Ok(())
    }

    /// Like [`run`](Self::run), but only the leader of the singleton `jobs.scheduler` ticks.
    /// When the lease is lost the tick is dropped at once (its transaction rolls back); on
    /// shutdown the current tick finishes and the lease is released.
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
                let scheduler = self.clone();
                async move {
                    scheduler
                        .run_loop(leader.stopping().clone().cancelled_owned())
                        .await;
                }
            })
            .await
    }

    async fn run_loop(&self, stop: impl Future<Output = ()> + Send) {
        tokio::pin!(stop);
        loop {
            let full = match self.tick().await {
                Ok(report) => report.processed >= self.config.batch,
                Err(e) => {
                    tracing::error!(error = %e, "a scheduler tick failed; trying again at the next tick");
                    false
                }
            };
            if full {
                tokio::select! {
                    biased;
                    () = &mut stop => return,
                    () = std::future::ready(()) => continue,
                }
            }
            tokio::select! {
                () = sleep(self.config.tick) => {}
                () = &mut stop => return,
            }
        }
    }
}

impl Jobs {
    async fn tick_in(
        &self,
        tx: &mut Tx,
        kinds: &[String],
        batch: i64,
        grace: jiff::SignedDuration,
    ) -> Result<TickReport, JobsError> {
        let now = self.clock.now();
        let due = sqlx::query_as!(
            DueSchedule,
            "SELECT id, name, source, cron, timezone, kind, args, queue, misfire, overlap, next_run_at, \
               actor \
             FROM jobs.schedule \
             WHERE enabled AND next_run_at <= $1 AND kind = ANY($2) \
             ORDER BY next_run_at, id LIMIT $3 FOR UPDATE SKIP LOCKED",
            now,
            kinds,
            batch,
        )
        .fetch_all(&mut **tx)
        .await?;
        let mut report = TickReport::default();
        for schedule in due {
            if self
                .fire_one(tx, &schedule, now, grace, &mut report)
                .await?
            {
                report.processed += 1;
            }
        }
        Ok(report)
    }

    async fn fire_one(
        &self,
        tx: &mut Tx,
        s: &DueSchedule,
        now: Timestamp,
        grace: jiff::SignedDuration,
        report: &mut TickReport,
    ) -> Result<bool, JobsError> {
        let cron = CronSchedule::parse(&s.cron, &s.timezone);
        // The occurrence to consume: the latest one at or before now (constant work).
        let latest = cron
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|c| c.latest_at_or_before(now));
        let (cron, c) = match (cron, latest) {
            (Ok(cron), Ok(Some(c))) => (cron, c),
            (_, other) => {
                // A stored row that cannot be evaluated: nothing moves, so it is retried (and
                // logged) at every tick until someone fixes or disables it.
                tracing::error!(
                    schedule = %s.name,
                    error = ?other.err(),
                    "a due schedule cannot be evaluated and was left as it is"
                );
                report.failed += 1;
                return Ok(false);
            }
        };
        let late = now.as_jiff().duration_since(s.next_run_at.as_jiff()) > grace;
        let mut fired = false;
        if late && s.misfire == "skip" {
            report.skipped_misfire += 1;
        } else {
            let at = cron.instant(c)?;
            fired = self.fire(tx, s, &c, at, now, report).await?;
        }
        let next_local = cron.first_after(c)?;
        let next_run_at = cron.instant(next_local)?;
        sqlx::query!(
            "UPDATE jobs.schedule SET last_fire_local = $2, \
               last_run_at = CASE WHEN $3 THEN $4 ELSE last_run_at END, \
               next_fire_local = $5, next_run_at = $6, updated_at = $4 \
             WHERE id = $1",
            s.id,
            format_local(c),
            fired,
            now,
            format_local(next_local),
            next_run_at,
        )
        .execute(&mut **tx)
        .await?;
        Ok(true)
    }

    /// Applies the overlap policy and enqueues the job of occurrence `c`. Whether a new job was
    /// enqueued.
    async fn fire(
        &self,
        tx: &mut Tx,
        s: &DueSchedule,
        c: &jiff::civil::DateTime,
        at: Timestamp,
        now: Timestamp,
        report: &mut TickReport,
    ) -> Result<bool, JobsError> {
        match s.overlap.as_str() {
            "skip" => {
                let pending = sqlx::query_scalar!(
                    "SELECT EXISTS (SELECT 1 FROM jobs.job WHERE schedule_name = $1 \
                       AND state IN ('available', 'retryable', 'running')) AS \"pending!\"",
                    s.name,
                )
                .fetch_one(&mut **tx)
                .await?;
                if pending {
                    report.skipped_overlap += 1;
                    return Ok(false);
                }
            }
            "cancel_previous" => {
                // As `Jobs::cancel` does: pending jobs are cancelled at once, a running one is
                // asked to stop. One statement, so that no job escapes: under READ COMMITTED a
                // row a worker changes concurrently is re-checked against `WHERE` and `CASE` in
                // its newest version (a running job requeued as `retryable` is cancelled, one
                // that finished is left alone).
                let cancelled = sqlx::query!(
                    "UPDATE jobs.job SET \
                       state = CASE WHEN state = 'running' THEN state ELSE 'cancelled' END, \
                       finished_at = CASE WHEN state = 'running' THEN finished_at ELSE $2 END, \
                       cancel_requested = cancel_requested OR state = 'running', \
                       updated_at = $2 \
                     WHERE schedule_name = $1 AND state IN ('available', 'retryable', 'running') \
                       AND NOT (state = 'running' AND cancel_requested)",
                    s.name,
                    now,
                )
                .execute(&mut **tx)
                .await?
                .rows_affected();
                report.cancelled_previous += u32::try_from(cancelled).unwrap_or(u32::MAX);
            }
            _ => {}
        }
        // A dynamic schedule's job learns which occurrence it is for (AG7 D2); `upsert` refuses
        // args that already hold the key.
        let args = match (&s.args, s.source.as_str()) {
            (Value::Object(o), "dynamic") => {
                let mut o = o.clone();
                o.insert(FIRE_AT.to_owned(), Value::String(at.as_jiff().to_string()));
                Value::Object(o)
            }
            _ => s.args.clone(),
        };
        let mut draft = JobDraft::new(&s.kind, &args).unique_key(&format!(
            "sched:{}:{}",
            s.id,
            format_local(*c)
        ));
        draft.schedule_name = Some(s.name.clone());
        draft.of_plugin = self.kind(&s.kind).is_none();
        if let Some(queue) = &s.queue {
            draft = draft.queue(queue);
        }
        match self
            .enqueue_as(tx, draft, s.actor.clone(), CorrelationId::new())
            .await
        {
            Ok(Enqueued::New(_)) => {
                report.fired += 1;
                Ok(true)
            }
            Ok(Enqueued::Existing(_)) => Ok(false),
            Err(
                e
                @ (JobsError::UnknownKind(_) | JobsError::UnknownQueue(_) | JobsError::Invalid(_)),
            ) => {
                // Rejected before any statement ran, so the transaction is intact.
                tracing::error!(schedule = %s.name, error = %e, "a due schedule cannot enqueue its job; the occurrence is skipped");
                report.failed += 1;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}
