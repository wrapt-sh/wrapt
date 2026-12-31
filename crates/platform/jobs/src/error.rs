//! [`JobsError`] and [`RegistryError`] (plan D3, D4).
//!
//! Messages carry kind, queue and schedule names, never job arguments: arguments may reference
//! personal data (ADR-0019).

use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::{DbError, Transient};

use crate::JobState;
use crate::cron::CronError;

/// What the `Jobs` operations fail with. Every variant maps to an [`ErrorCode`] through
/// [`HasErrorCode`]:
///
/// | Variant | Code |
/// |---|---|
/// | [`Db`](JobsError::Db) | the database error's own code |
/// | [`UnknownKind`](JobsError::UnknownKind), [`UnknownQueue`](JobsError::UnknownQueue), [`Invalid`](JobsError::Invalid) | `validation_failed` |
/// | [`InvalidState`](JobsError::InvalidState), [`Contended`](JobsError::Contended), [`StaleGeneration`](JobsError::StaleGeneration), [`RunFinished`](JobsError::RunFinished) | `conflict` |
/// | [`NotFound`](JobsError::NotFound) | `not_found` |
/// | [`NotReconciled`](JobsError::NotReconciled) | `service_unavailable` |
/// | [`NoActor`](JobsError::NoActor), [`Cron`](JobsError::Cron) | `internal` |
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum JobsError {
    /// A database failure.
    #[error(transparent)]
    Db(#[from] DbError),
    /// No job kind of this name is registered.
    #[error("job kind `{0}` is not registered")]
    UnknownKind(String),
    /// The queue is not registered.
    #[error("queue `{0}` is not registered")]
    UnknownQueue(String),
    /// The job draft or the request is not acceptable. Names the field, never a value.
    #[error("{0}")]
    Invalid(String),
    /// The transaction has no actor, so the job cannot name one.
    #[error("the transaction has no actor")]
    NoActor,
    /// A newer deploy already reconciled the definitions; this older one changed nothing.
    #[error("reconcile generation {given} is older than the stored generation {stored}")]
    StaleGeneration {
        /// The generation of the call.
        given: u64,
        /// The generation of the last reconcile.
        stored: u64,
    },
    /// The deploy-time reconcile has not run for the queues this process serves.
    #[error(
        "queues {missing:?} have no row in jobs.queue: the deploy's reconcile step did not run"
    )]
    NotReconciled {
        /// The registered queues without a row.
        missing: Vec<String>,
    },
    /// The operation does not apply to a job in this state.
    #[error("the job is {state:?} and cannot be changed this way")]
    InvalidState {
        /// The state the job is in.
        state: JobState,
    },
    /// The workflow run has already finished and cannot be changed this way.
    #[error("the workflow run is finished")]
    RunFinished,
    /// No such job, queue or schedule.
    #[error("not found")]
    NotFound,
    /// A dedupe race did not settle after several attempts.
    #[error("the unique key stayed contended after several attempts")]
    Contended,
    /// A cron calculation failed.
    #[error(transparent)]
    Cron(#[from] CronError),
}

impl From<sqlx::Error> for JobsError {
    /// The database functions (`wrapt-plugin-db`) tell what is wrong with a call by a code of
    /// their own.
    fn from(error: sqlx::Error) -> Self {
        let told = error.as_database_error();
        match told.and_then(sqlx::error::DatabaseError::code).as_deref() {
            Some("WP404") => Self::NotFound,
            Some("WP422") => Self::Invalid(told.map_or_else(String::new, |e| e.message().into())),
            _ => Self::Db(DbError::from_sqlx(error)),
        }
    }
}

impl HasErrorCode for JobsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Db(e) => e.error_code(),
            Self::UnknownKind(_) | Self::UnknownQueue(_) | Self::Invalid(_) => {
                ErrorCode::ValidationFailed
            }
            Self::InvalidState { .. }
            | Self::Contended
            | Self::StaleGeneration { .. }
            | Self::RunFinished => ErrorCode::Conflict,
            Self::NotFound => ErrorCode::NotFound,
            Self::NotReconciled { .. } => ErrorCode::ServiceUnavailable,
            Self::NoActor | Self::Cron(_) => ErrorCode::Internal,
        }
    }
}

impl Transient for JobsError {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(error) => error.transient_sqlstate(),
            _ => None,
        }
    }
}

/// Why a [`JobsBuilder`](crate::JobsBuilder) cannot be built. Each variant names the item.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RegistryError {
    /// A kind, queue or schedule name is malformed or too long.
    #[error("{what} name `{name}` is not valid: {reason}")]
    BadName {
        /// `job kind`, `workflow kind`, `queue` or `schedule`.
        what: &'static str,
        /// The name.
        name: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// Two registrations share a name.
    #[error("duplicate {what} `{name}`")]
    Duplicate {
        /// `job kind`, `queue` or `schedule`.
        what: &'static str,
        /// The name.
        name: String,
    },
    /// A job kind or schedule names a queue that is not registered.
    #[error("{item} uses queue `{queue}`, which is not registered")]
    UnknownQueue {
        /// `job kind `x`` or `schedule `x``.
        item: String,
        /// The queue.
        queue: String,
    },
    /// A schedule names a kind that is not registered.
    #[error("schedule `{schedule}` uses job kind `{kind}`, which is not registered")]
    UnknownKind {
        /// The schedule.
        schedule: String,
        /// The kind.
        kind: String,
    },
    /// `max_attempts` is zero.
    #[error("job kind `{0}` has max_attempts 0; it must be at least 1")]
    BadMaxAttempts(String),
    /// The timeout is outside one second to 24 hours.
    #[error("job kind `{0}` has a timeout outside 1 second to 24 hours")]
    BadTimeout(String),
    /// A schedule's cron pattern or zone does not parse.
    #[error("schedule `{schedule}`: {source}")]
    BadCron {
        /// The schedule.
        schedule: String,
        /// The cron problem.
        source: CronError,
    },
    /// A schedule's args are not a JSON object.
    #[error("schedule `{0}` args must be a JSON object")]
    BadArgs(String),
    /// A workflow kind collides with a regular job, another workflow or an engine kind.
    #[error("workflow job kind `{0}` collides with another workflow or job kind")]
    WorkflowKindCollision(String),
    /// The declared supported version range is empty or includes version zero.
    #[error("workflow `{kind}` has MIN_VERSION {min_version} outside 1..=VERSION {version}")]
    BadWorkflowVersions {
        /// The workflow kind.
        kind: String,
        /// Its oldest supported version.
        min_version: u32,
        /// Its current version.
        version: u32,
    },
    /// The workflow's default attempt limit is zero.
    #[error("workflow `{0}` has MAX_ATTEMPTS 0; it must be at least 1")]
    BadWorkflowMaxAttempts(String),
    /// The per-attempt timeout lies outside the job worker's supported range.
    #[error("workflow `{0}` has a timeout outside 1 second to 24 hours")]
    BadWorkflowTimeout(String),
    /// A step name is malformed, too long or duplicated.
    #[error("workflow `{kind}` step `{step}` is not valid: {reason}")]
    BadWorkflowStep {
        /// The workflow kind.
        kind: String,
        /// The step name.
        step: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// `START` or `COMPENSATE` names a step outside the declared set.
    #[error("workflow `{kind}` {what} step `{step}` is not in STEPS")]
    UnknownWorkflowStep {
        /// The workflow kind.
        kind: String,
        /// The missing step.
        step: String,
        /// `START` or `COMPENSATE`.
        what: &'static str,
    },
    /// A step resolver names a queue absent from this registry.
    #[error("workflow `{kind}` step `{step}` uses queue `{queue}`, which is not registered")]
    UnknownWorkflowQueue {
        /// The workflow kind.
        kind: String,
        /// The step.
        step: String,
        /// The unregistered queue.
        queue: String,
    },
    /// A step's resolved attempt limit is zero.
    #[error("workflow `{kind}` step `{step}` has max_attempts 0; it must be at least 1")]
    BadWorkflowStepAttempts {
        /// The workflow kind.
        kind: String,
        /// The step.
        step: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(code: &str) -> JobsError {
        JobsError::Db(DbError::Internal {
            sqlstate: Some(code.to_owned()),
            error: sqlx::Error::RowNotFound,
        })
    }

    #[test]
    fn a_wrapped_serialization_failure_or_deadlock_is_transient() {
        assert_eq!(wrapped("40001").transient_sqlstate(), Some("40001"));
        assert_eq!(wrapped("40P01").transient_sqlstate(), Some("40P01"));
        assert!(wrapped("40P01").is_transient_conflict());
    }

    #[test]
    fn a_wrapped_unique_violation_and_other_errors_are_not() {
        assert!(!wrapped("23505").is_transient_conflict());
        assert!(!JobsError::NotFound.is_transient_conflict());
        assert!(!JobsError::NoActor.is_transient_conflict());
    }

    #[test]
    fn codes() {
        let cases = [
            (
                JobsError::UnknownKind("a.b".into()),
                ErrorCode::ValidationFailed,
            ),
            (
                JobsError::UnknownQueue("q".into()),
                ErrorCode::ValidationFailed,
            ),
            (JobsError::Invalid("x".into()), ErrorCode::ValidationFailed),
            (JobsError::NoActor, ErrorCode::Internal),
            (
                JobsError::StaleGeneration {
                    given: 1,
                    stored: 2,
                },
                ErrorCode::Conflict,
            ),
            (
                JobsError::InvalidState {
                    state: JobState::Completed,
                },
                ErrorCode::Conflict,
            ),
            (JobsError::NotFound, ErrorCode::NotFound),
            (JobsError::Contended, ErrorCode::Conflict),
            (JobsError::RunFinished, ErrorCode::Conflict),
            (
                JobsError::NotReconciled { missing: vec![] },
                ErrorCode::ServiceUnavailable,
            ),
        ];
        for (err, code) in cases {
            assert_eq!(err.error_code(), code, "{err}");
        }
        assert_eq!(
            JobsError::Db(DbError::NotFound).error_code(),
            ErrorCode::NotFound
        );
    }
}
