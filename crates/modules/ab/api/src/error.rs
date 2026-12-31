//! Stable service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

/// Failures of the A/B tests service. Messages name rules and keys, never personal data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbError {
    /// Missing or unreadable entity.
    #[error("not found")]
    NotFound,
    /// The caller can read the entity but may not perform the operation.
    #[error("not allowed")]
    Forbidden,
    /// Field validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The expected version is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version, disclosed only for a readable entity.
        current: Version,
    },
    /// An agent omitted its expected version.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// A state conflict, such as a transition the lifecycle does not allow or a taken flag key.
    #[error("the operation conflicts with current state")]
    Conflict {
        /// The key of the entity that holds the slot, when there is one.
        existing: Option<String>,
    },
    /// A list query that does not validate (unknown field, bad operator or value).
    #[error("invalid query: {0}")]
    InvalidQuery(String),
    /// A cursor that belongs to a different query.
    #[error("the cursor belongs to a different query")]
    CursorMismatch,
    /// The module kill switch is off.
    #[error("The A/B tests module is turned off.")]
    Disabled,
    /// Automatic metrics are not available (the metric catalog is not wired).
    #[error("metrics are unavailable")]
    MetricsUnavailable,
    /// The operation is allowed at most once per interval.
    #[error("rate limited; retry in {retry_after_secs} seconds")]
    RateLimited {
        /// Seconds until the next attempt is allowed.
        retry_after_secs: u64,
    },
    /// The request needs a project and names none (422 `project.required`).
    #[error("a project is required")]
    ProjectRequired,
    /// The module is off in the project (404 `project.module_disabled`).
    #[error("the module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project is archived and read-only (409 `project.archived`).
    #[error("the project is archived")]
    ProjectArchived,
    /// The Tasks module is not enabled (ADR-0115, PL7): a test starts from a task, so creating
    /// one (or importing rows) is refused with a typed reason and nothing is written.
    #[error("tasks are unavailable")]
    TasksUnavailable,
    /// A store or platform dependency failed.
    #[error("the A/B tests store is unavailable")]
    Unavailable,
}

impl HasErrorCode for AbError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Conflict { .. } => ErrorCode::Conflict,
            Self::InvalidQuery(_) => ErrorCode::InvalidQuery,
            Self::CursorMismatch => ErrorCode::CursorMismatch,
            Self::RateLimited { .. } => ErrorCode::RateLimited,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::Disabled
            | Self::MetricsUnavailable
            | Self::TasksUnavailable
            | Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}
