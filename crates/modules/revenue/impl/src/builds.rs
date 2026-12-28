//! Build state, cadence and single flight (plan DT7c D11, task F1).
//!
//! `revenue.build_tick` runs every minute. It starts a build when the environment is dirty, no
//! build is in flight and the last start is older than the cadence (30 minutes inside business
//! hours of the reporting time zone, 60 outside; settings), or when the nightly cron has fired
//! (`nightly_pending`, which wins over an incremental build when the slot frees). A start inserts
//! a `queued` build in the same transaction that clears the dirty flag and calls the
//! [`BuildStarter`], which F3 implements as the enqueue of the `revenue.build` workflow. Single
//! flight rests on two things: the `build_state` row is locked for the decision, and the partial
//! unique index `build_one_in_flight` refuses a second queued or running build.
//!
//! The first numbers wait for the first import: until a build is published, the tick starts none
//! while an account's history is still being read, and none whose cutoff would miss its end. The
//! first build after that starts at once, whatever the cadence says. A manual build is not held.
//!
//! Frozen inputs: the build's `data_through` is `now - 120 s`, the cutoff dbt receives as
//! `raw_cutoff`. Dirty is cleared at the start; a raw write after the start sets it again. A write
//! with `_fetched_at` between the cutoff and the start is therefore waited for until the next
//! write, the next dictionary push or the nightly build.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::cron::CronSchedule;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_revenue_api::{
    BuildKind, BuildList, BuildStatus, BuildSummary, QueueBuild, RevenueError,
};

use crate::RevenueDeps;
use crate::access::Need;
use crate::service::{Service, unavailable};
use crate::settings::{
    BUILD_INTERVAL_BUSINESS_MIN, BUILD_INTERVAL_OTHER_MIN, BUSINESS_HOURS, NIGHTLY_CRON,
    REPORTING_TIMEZONE,
};

/// The job kind of the tick.
pub const BUILD_TICK: &str = "revenue.build_tick";
/// The cutoff lags the start by this long (plan D11), covering the writer's 60 s bound.
pub const CUTOFF_LAG_SECONDS: i64 = 120;
/// A cron time older than this is a missed nightly, not a due one (the tick runs every minute).
const NIGHTLY_LOOKBACK_SECONDS: i64 = 3 * 3600;
/// The default page of `GET /revenue/builds`, and its limit.
const DEFAULT_LIST: u32 = 20;
const MAX_LIST: u32 = 100;

/// A build the tick or an admin just queued, as the starter receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedBuild {
    /// Row id.
    pub id: Uuid,
    /// Monotonic number.
    pub number: i64,
    /// The build database dbt writes to (`revenue_b12`; `<test prefix>_revenue_b12` in tests).
    pub database: String,
    /// Incremental, nightly or manual.
    pub kind: BuildKind,
    /// What started it: `dirty`, `nightly` or `manual`.
    pub trigger: String,
    /// The cutoff: raw rows with `_fetched_at` up to here are in the build (dbt `raw_cutoff`).
    pub data_through: Timestamp,
    /// The reporting time zone of the build's session.
    pub reporting_timezone: String,
    /// SHA-256 of the dbt variables other than the cutoff.
    pub dbt_vars_hash: String,
}

/// Starts the build workflow for a queued build. Called inside the transaction that inserted the
/// row, so the enqueue and the row commit together. F3 implements it as the enqueue of
/// `revenue.build`.
#[async_trait]
pub trait BuildStarter: Send + Sync {
    /// Starts `build`.
    ///
    /// # Errors
    /// A failure rolls the whole start back (no build row, the dirty flag stays).
    async fn start(&self, tx: &mut Tx, build: &QueuedBuild) -> Result<(), RevenueError>;
}

/// The default starter until the workflow exists: it records the start in the log and enqueues
/// nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoggingStarter;

#[async_trait]
impl BuildStarter for LoggingStarter {
    async fn start(&self, _tx: &mut Tx, build: &QueuedBuild) -> Result<(), RevenueError> {
        tracing::info!(
            build = build.number,
            database = %build.database,
            kind = build.kind.as_str(),
            "revenue build queued; no workflow is registered to run it"
        );
        Ok(())
    }
}

/// Every minute (the tick decides whether anything is due).
#[must_use]
pub fn build_tick_schedule() -> StaticSchedule {
    StaticSchedule {
        name: BUILD_TICK,
        cron: "* * * * *",
        timezone: "UTC",
        kind: BUILD_TICK,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The job spec and handler of `revenue.build_tick`.
#[must_use]
pub fn build_tick_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: BUILD_TICK,
            queue: "sync",
            max_attempts: 1,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Tick {
            service: crate::service(deps),
        }),
    )
}

struct Tick {
    service: Service,
}

impl JobHandler for Tick {
    fn run<'a>(&'a self, _job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match self.service.run_build_tick().await {
                Ok(_) => Ok(()),
                Err(e) => Err(JobError::retryable(format!(
                    "the build tick failed ({})",
                    e.reason()
                ))),
            }
        })
    }
}

fn vars_hash(timezone: &str) -> String {
    Sha256::digest(format!("reporting_timezone={timezone}").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the tick may do before any build was published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstNumbers {
    /// A build is published, or no import decides anything: the usual rules.
    Usual,
    /// A first import still runs, or its end is newer than a build's cutoff would be.
    Hold,
    /// An import ended after the last start: build without waiting for the cadence.
    Due,
}

struct State {
    dirty_since: Option<Timestamp>,
    last_started_at: Option<Timestamp>,
    nightly_pending: bool,
}

impl Service {
    fn tick_cx(&self) -> Ctx {
        Ctx::system("revenue.build_tick", self.deps.clock.clone())
    }

    /// Minutes between builds at `now`: the business-hours cadence inside `HH:MM-HH:MM` of the
    /// reporting zone, the other cadence outside.
    fn cadence_minutes(&self, now: Timestamp, timezone: &str) -> i64 {
        let tz = jiff::tz::TimeZone::get(timezone).unwrap_or(jiff::tz::TimeZone::UTC);
        let local = now.as_jiff().to_zoned(tz);
        let minute = u32::try_from(i32::from(local.hour()) * 60 + i32::from(local.minute()))
            .unwrap_or_default();
        let (start, end) = self
            .deps
            .settings
            .get(&BUSINESS_HOURS)
            .minutes()
            .unwrap_or((8 * 60, 20 * 60));
        let minutes = if (start..end).contains(&minute) {
            self.deps.settings.get(&BUILD_INTERVAL_BUSINESS_MIN)
        } else {
            self.deps.settings.get(&BUILD_INTERVAL_OTHER_MIN)
        };
        i64::from(minutes)
    }

    /// The most recent nightly cron time within the lookback, if it has no nightly build yet.
    async fn nightly_due(&self, tx: &mut Tx, now: Timestamp) -> Result<bool, RevenueError> {
        let cron = self.deps.settings.get(&NIGHTLY_CRON);
        let Ok(schedule) = CronSchedule::parse(&cron, "UTC") else {
            return Ok(false);
        };
        let fire = schedule
            .latest_at_or_before(now)
            .ok()
            .flatten()
            .and_then(|c| schedule.instant(c).ok());
        let Some(fire) = fire else {
            return Ok(false);
        };
        if now.as_jiff().as_second() - fire.as_jiff().as_second() > NIGHTLY_LOOKBACK_SECONDS {
            return Ok(false);
        }
        let done: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.build WHERE kind = 'nightly' AND created_at >= $1)",
        )
        .bind(fire)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(!done)
    }

    /// Whether the first numbers have to wait for an import, or are due because one ended. An
    /// account that stopped half-way, or whose import waits for the night, does not hold one that
    /// is complete.
    async fn first_numbers(
        tx: &mut Tx,
        now: Timestamp,
        last_started_at: Option<Timestamp>,
    ) -> Result<FirstNumbers, RevenueError> {
        let (published, hold, imported_at): (bool, bool, Option<Timestamp>) = sqlx::query_as(
            "WITH done AS (SELECT max(last_backfill_at) AS at FROM revenue.source)
             SELECT EXISTS (SELECT 1 FROM revenue.build WHERE is_current),
                    EXISTS (SELECT 1 FROM revenue.source
                            WHERE backfill_started_at IS NOT NULL AND last_backfill_at IS NULL
                              AND (done.at IS NULL
                                   OR (status = 'active' AND COALESCE(backfill_not_before, $1) <= $1)))
                    OR COALESCE(done.at > $1 - make_interval(secs => $2), false),
                    done.at
             FROM done",
        )
        .bind(now)
        .bind(f64::from(i32::try_from(CUTOFF_LAG_SECONDS).unwrap_or(120)))
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(match (published, hold, imported_at) {
            (true, _, _) => FirstNumbers::Usual,
            (false, true, _) => FirstNumbers::Hold,
            (false, false, Some(at)) if last_started_at.is_none_or(|last| last < at) => {
                FirstNumbers::Due
            }
            (false, false, _) => FirstNumbers::Usual,
        })
    }

    async fn lock_state(tx: &mut Tx) -> Result<State, RevenueError> {
        // The plugin purge deletes the row; a build after a re-enable starts from a fresh one.
        sqlx::query("INSERT INTO revenue.build_state (id) VALUES (1) ON CONFLICT (id) DO NOTHING")
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let row = sqlx::query(
            "SELECT dirty_since, last_started_at, nightly_pending FROM revenue.build_state WHERE id = 1 FOR UPDATE",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(State {
            dirty_since: row.get(0),
            last_started_at: row.get(1),
            nightly_pending: row.get(2),
        })
    }

    async fn in_flight(tx: &mut Tx) -> Result<bool, RevenueError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.build WHERE status IN ('queued', 'running', 'testing', 'publishing'))",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
    }

    /// The build database: the registered `revenue_raw` name without `_raw`, then `_b<number>`.
    fn build_database(&self, number: i64) -> String {
        let raw = self
            .deps
            .clickhouse
            .as_ref()
            .and_then(|ch| ch.databases().get("revenue_raw").map(str::to_owned))
            .unwrap_or_else(|| "revenue_raw".to_owned());
        let base = raw.strip_suffix("_raw").unwrap_or(&raw);
        format!("{base}_b{number}")
    }

    /// Inserts the queued build, records the start in `build_state` and calls the starter. The
    /// caller holds the `build_state` lock and has seen that nothing is in flight.
    async fn start_build(
        &self,
        tx: &mut Tx,
        kind: BuildKind,
        trigger: &str,
    ) -> Result<QueuedBuild, RevenueError> {
        let now = self.deps.clock.now();
        let cutoff = Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(CUTOFF_LAG_SECONDS))
                .map_err(unavailable)?,
        );
        let timezone = self.deps.settings.get(&REPORTING_TIMEZONE).clone();
        let number: i64 =
            sqlx::query_scalar("SELECT COALESCE(max(number), 0) + 1 FROM revenue.build")
                .fetch_one(&mut **tx)
                .await
                .map_err(unavailable)?;
        let build = QueuedBuild {
            id: Uuid::now_v7(),
            number,
            database: self.build_database(number),
            kind,
            trigger: trigger.to_owned(),
            data_through: cutoff,
            dbt_vars_hash: vars_hash(&timezone),
            reporting_timezone: timezone,
        };
        sqlx::query(
            "INSERT INTO revenue.build (id, number, database, kind, status, trigger, dbt_vars_hash, reporting_timezone, data_through, created_at)
             VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7, $8, $9)",
        )
        .bind(build.id)
        .bind(build.number)
        .bind(&build.database)
        .bind(kind.as_str())
        .bind(&build.trigger)
        .bind(&build.dbt_vars_hash)
        .bind(&build.reporting_timezone)
        .bind(build.data_through)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(|e| {
            if e.as_database_error().and_then(|d| d.constraint()) == Some("build_one_in_flight") {
                RevenueError::BuildInFlight
            } else {
                unavailable(e)
            }
        })?;
        sqlx::query(
            "UPDATE revenue.build_state
             SET dirty_since = CASE WHEN dirty_since > $3 THEN dirty_since ELSE NULL END,
                 last_started_at = $1,
                 nightly_pending = CASE WHEN $2 THEN false ELSE nightly_pending END
             WHERE id = 1",
        )
        .bind(now)
        .bind(kind == BuildKind::Nightly)
        .bind(cutoff)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        self.deps.starter.start(tx, &build).await?;
        Ok(build)
    }

    fn summary_of(build: &QueuedBuild) -> BuildSummary {
        BuildSummary {
            id: build.id,
            number: build.number,
            kind: build.kind,
            status: BuildStatus::Queued,
            is_current: false,
            data_through: Some(build.data_through),
            tests_passed: None,
            tests_failed: None,
            error_code: None,
            started_at: None,
            finished_at: None,
        }
    }

    /// One tick: starts the build that is due, if any. `Ok(None)` when nothing is due, the module
    /// is off or no runner is configured. Public for the scheduler's job and for tests.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the store fails.
    pub async fn run_build_tick(&self) -> Result<Option<BuildSummary>, RevenueError> {
        let cx = self.tick_cx();
        if !self.enabled(&cx) {
            return Ok(None);
        }
        // A crash between the publish steps leaves the pointer and Postgres apart (D13).
        match crate::Publisher::new(self.deps.clone()).reconcile().await {
            Ok(crate::Reconciled::Consistent) => {}
            Ok(outcome) => tracing::warn!(?outcome, "reconciled an interrupted revenue publish"),
            Err(error) => tracing::warn!(?error, "revenue publish reconciliation failed"),
        }
        // Failing fetches raise the webhook alert whether or not a runner is configured.
        if let Err(error) = self.check_webhook_failures(&cx).await {
            tracing::warn!(?error, "the revenue webhook-failure check failed");
        }
        if !self.deps.runner.configured() {
            return Ok(None);
        }
        let mut tx = self.begin_w(&cx).await?;
        let state = Self::lock_state(&mut tx).await?;
        let now = self.deps.clock.now();
        let mut pending = state.nightly_pending;
        if !pending && self.nightly_due(&mut tx, now).await? {
            pending = true;
            sqlx::query("UPDATE revenue.build_state SET nightly_pending = true WHERE id = 1")
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
        }
        let first = Self::first_numbers(&mut tx, now, state.last_started_at).await?;
        let kind = if first == FirstNumbers::Hold || Self::in_flight(&mut tx).await? {
            None
        } else if pending {
            Some((BuildKind::Nightly, "nightly"))
        } else if state.dirty_since.is_some() {
            let timezone = self.deps.settings.get(&REPORTING_TIMEZONE).clone();
            let cadence = self.cadence_minutes(now, &timezone);
            let elapsed = state.last_started_at.is_none_or(|last| {
                now.as_jiff().duration_since(last.as_jiff())
                    >= jiff::SignedDuration::from_mins(cadence)
            });
            (elapsed || first == FirstNumbers::Due).then_some((BuildKind::Incremental, "dirty"))
        } else {
            None
        };
        let started = match kind {
            Some((kind, trigger)) => match self.start_build(&mut tx, kind, trigger).await {
                Ok(build) => Some(build),
                Err(RevenueError::BuildInFlight) => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(started.as_ref().map(Self::summary_of))
    }

    /// `POST /revenue/builds`: queues and starts a build through the same path as the tick.
    pub(crate) async fn queue_build_impl(
        &self,
        cx: &Ctx,
        input: QueueBuild,
    ) -> Result<BuildSummary, RevenueError> {
        self.check(cx, Need::Admin)?;
        if !self.deps.runner.configured() {
            return Err(RevenueError::RunnerUnavailable);
        }
        let kind = input.kind.unwrap_or(BuildKind::Manual);
        let mut tx = self.begin_w(cx).await?;
        Self::lock_state(&mut tx).await?;
        if Self::in_flight(&mut tx).await? {
            return Err(RevenueError::BuildInFlight);
        }
        let build = self.start_build(&mut tx, kind, "manual").await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(Self::summary_of(&build))
    }

    /// `GET /revenue/builds`.
    pub(crate) async fn list_builds_impl(
        &self,
        cx: &Ctx,
        limit: Option<u32>,
    ) -> Result<BuildList, RevenueError> {
        self.check(cx, Need::Read)?;
        let limit = i64::from(limit.unwrap_or(DEFAULT_LIST).clamp(1, MAX_LIST));
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(crate::service::build_query!(
            "true ORDER BY number DESC LIMIT $1"
        ))
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let items = rows
            .into_iter()
            .map(|r| crate::service::build_of(&r))
            .collect::<Result<_, _>>()?;
        Ok(BuildList { items })
    }
}
