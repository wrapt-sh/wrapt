//! How a run body fails: ADR-0056's seven error classes, a transient variant that the engine
//! retries (LOOP-FR-24) and a store failure that the job engine retries without ending the run.

use std::time::Duration;

use wrapt_loops_api::ErrorClass;

/// The longest error message stored on a run, in characters.
pub(crate) const MAX_MESSAGE: usize = 500;

/// Why a run body (or a shared step) could not continue. Messages name rules and keys, never
/// run content: they are stored on the run and shown to the readers of its content only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    /// The owner or the run's grant lost a permission (`permission_revoked`).
    #[error("permission revoked: {0}")]
    PermissionRevoked(String),
    /// The version cannot run (`invalid_definition`).
    #[error("invalid definition: {0}")]
    InvalidDefinition(String),
    /// A per-run limit was reached (`limit_exceeded`).
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// A step or the wall clock ran out (`timeout`, run status `timed_out`).
    #[error("timeout: {0}")]
    Timeout(String),
    /// The model refused (`refusal`).
    #[error("refusal: {0}")]
    Refusal(String),
    /// The precondition could not be checked (`precondition_error`).
    #[error("precondition error: {0}")]
    PreconditionError(String),
    /// The executor failed for a reason that a retry does not fix (`executor_error`).
    #[error("executor error: {0}")]
    ExecutorError(String),
    /// A failure that may pass: the engine sleeps 1, 4 and 15 minutes (or `retry_after`) and runs
    /// the step again, failing the run with `class` when retries run out or would pass the next
    /// scheduled fire.
    #[error("transient {class}: {message}")]
    Transient {
        /// The class the run fails with when the retries are used up.
        class: ErrorClass,
        /// What happened, without content.
        message: String,
        /// How long the failing dependency asked to wait, when it said.
        retry_after: Option<Duration>,
    },
    /// The Loops store or a platform dependency failed; the job engine retries the step and the
    /// run is not ended.
    #[error("store: {0}")]
    Store(String),
}

impl RunError {
    /// A transient failure with the schedule's own delays.
    #[must_use]
    pub fn transient(class: ErrorClass, message: impl Into<String>) -> Self {
        Self::Transient {
            class,
            message: message.into(),
            retry_after: None,
        }
    }

    /// A neighbour module that is not enabled (ADR-0115): permanent, so no retry. The message
    /// starts with the code (`tasks_unavailable`, `notes_unavailable`).
    #[must_use]
    pub fn module_unavailable(module: &str, name: &str, state: &str) -> Self {
        Self::ExecutorError(format!("{module}_unavailable: {name} is {state}."))
    }

    /// A store failure: logs `error` and keeps it out of the run.
    pub(crate) fn store(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "loops run store error");
        Self::Store("the loops store is unavailable".to_owned())
    }

    /// The class the run ends with. A store failure has none: it does not end the run.
    #[must_use]
    pub fn class(&self) -> Option<ErrorClass> {
        Some(match self {
            Self::PermissionRevoked(_) => ErrorClass::PermissionRevoked,
            Self::InvalidDefinition(_) => ErrorClass::InvalidDefinition,
            Self::LimitExceeded(_) => ErrorClass::LimitExceeded,
            Self::Timeout(_) => ErrorClass::Timeout,
            Self::Refusal(_) => ErrorClass::Refusal,
            Self::PreconditionError(_) => ErrorClass::PreconditionError,
            Self::ExecutorError(_) => ErrorClass::ExecutorError,
            Self::Transient { class, .. } => *class,
            Self::Store(_) => return None,
        })
    }

    /// The message stored on the run, at most 500 characters.
    pub(crate) fn message(&self) -> String {
        let text = match self {
            Self::PermissionRevoked(m)
            | Self::InvalidDefinition(m)
            | Self::LimitExceeded(m)
            | Self::Timeout(m)
            | Self::Refusal(m)
            | Self::PreconditionError(m)
            | Self::ExecutorError(m)
            | Self::Store(m) => m,
            Self::Transient { message, .. } => message,
        };
        text.chars().take(MAX_MESSAGE).collect()
    }
}

impl From<sqlx::Error> for RunError {
    fn from(error: sqlx::Error) -> Self {
        Self::store(error)
    }
}
