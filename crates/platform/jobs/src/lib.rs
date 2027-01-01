//! Wrapt jobs (ADR-0007, plan KR6): a Postgres-backed job queue, a cron scheduler and
//! singleton leases and durable workflows, in the `jobs` schema.
//!
//! This part of the crate holds the schema, the registry (`Jobs`, built once at composition),
//! transactional enqueue, the derived grants and startup check, and the cron arithmetic with the
//! DST rule. The worker, the reaper, the scheduler and the singletons build on it.

use sqlx::migrate::Migrator;
use wrapt_core::id;
use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

pub mod actor;
mod admin;
pub mod backoff;
pub mod cron;
mod enqueue;
mod error;
pub mod grants;
mod handler;
mod late;
pub mod metrics;
mod module_schedules;
mod outcome;
mod plugins;
pub mod privacy;
pub mod purge;
mod rate_limit;
mod reaper;
mod registry;
pub mod retention;
mod scheduler;
mod singleton;
pub mod startup;
mod wake;
mod worker;
mod workflow;

pub use actor::{ActorGuard, ActorRejection, JobActor};
#[doc(hidden)]
pub use admin::QUEUE_COUNTS_SQL;
pub use admin::{CancelReport, JobFilter, JobRow, MAX_LIST_LIMIT};
pub use enqueue::{Enqueued, JobDraft, MAX_ARGS_BYTES};
pub use error::{JobsError, RegistryError};
pub use handler::{CancelReason, JobCtx, JobError, JobHandler};
pub use late::LateJobs;
pub use metrics::{Metrics, MetricsSnapshot};
pub use module_schedules::{
    MAX_NEXT_FIRES, ModuleSchedule, ModuleScheduleRow, ModuleSchedules, UpsertOutcome, next_fires,
};
pub use plugins::{PluginKind, PluginWork};
pub use rate_limit::RateLimit;
pub use reaper::{ReapReport, Reaper, ReaperConfig};
pub use registry::{
    CheckReport, Generation, JobSpec, Jobs, JobsBuilder, KindGate, Misfire, Overlap, QueueSpec,
    StaticSchedule, SyncReport, WeakJobs,
};
pub use scheduler::{Scheduler, SchedulerConfig, TickReport};
pub use singleton::{LeaderToken, SingletonConfig, SingletonRow, Singletons};
pub use startup::{StartupCheckError, StartupProblem, check_database};
pub use wake::{JobNotifier, JobWakes, WAKE_CHANNEL};
pub use worker::{RunReport, Worker, WorkerConfig};
pub use workflow::{
    Next, RunFilter, RunId, RunRow, RunState, RunView, Signal, SignalId, SignalRow, StartOptions,
    StepCx, StepError, StepRow, Workflow, WorkflowCancel, WorkflowRegistration, WorkflowVersion,
    Workflows,
};

id!(
    /// Id of a job (`jobs.job`).
    pub JobId
);
id!(
    /// Id of a schedule (`jobs.schedule`).
    pub ScheduleId
);

/// The schema of the queue, schedules and singleton leases.
pub const SCHEMA: Schema = Schema::new("jobs");

/// The embedded `jobs` migrations.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobState {
    /// Waiting to be claimed.
    Available,
    /// Claimed by a worker.
    Running,
    /// Failed and waiting for its backoff.
    Retryable,
    /// Done.
    Completed,
    /// Cancelled before or while running.
    Cancelled,
    /// Given up on: attempts spent or a permanent failure.
    Discarded,
}

impl JobState {
    /// The value stored in `jobs.job.state`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Running => "running",
            Self::Retryable => "retryable",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Discarded => "discarded",
        }
    }

    /// Parses a stored state.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "available" => Self::Available,
            "running" => Self::Running,
            "retryable" => Self::Retryable,
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            "discarded" => Self::Discarded,
            _ => return None,
        })
    }

    /// Whether the job can no longer change by itself.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Discarded)
    }
}

impl Jobs {
    /// Checks that the database matches this crate and the registered modules (see
    /// [`startup::check_database`]).
    ///
    /// # Errors
    /// Every problem found, all at once.
    pub async fn check_database(
        &self,
        db: &wrapt_db::Db,
        module_schemas: &[Schema],
    ) -> Result<(), StartupCheckError> {
        check_database(db, module_schemas).await
    }
}

/// The first key of the advisory lock that serialises the claims of one queue (the second key is
/// `hashtext(queue)`). The bytes spell `JB`.
pub const JOBS_LOCK_NAMESPACE: i32 = 0x4a42_0001;

/// The first key of the advisory lock that serialises the enqueuers of one ordering key (the
/// second key is `hashtext(key)`).
pub const JOBS_ORDERING_NAMESPACE: i32 = 0x4a42_0002;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip_and_finality() {
        for s in [
            JobState::Available,
            JobState::Running,
            JobState::Retryable,
            JobState::Completed,
            JobState::Cancelled,
            JobState::Discarded,
        ] {
            assert_eq!(JobState::parse(s.as_str()), Some(s));
        }
        assert_eq!(JobState::parse("nope"), None);
        assert!(JobState::Completed.is_final());
        assert!(JobState::Cancelled.is_final());
        assert!(JobState::Discarded.is_final());
        assert!(!JobState::Available.is_final());
        assert!(!JobState::Running.is_final());
        assert!(!JobState::Retryable.is_final());
    }

    #[test]
    fn the_migrator_uses_the_jobs_history_table() {
        assert_eq!(MIGRATOR.table_name.to_string(), "jobs._sqlx_migrations");
        assert_eq!(SCHEMA.name(), "jobs");
    }
}
