//! Stable service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_core::remote::Lost;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

/// Failures of the Tasks service. Messages name rules and keys, never task content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasksError {
    /// Missing or unreadable task, including C2 origin lookup.
    #[error("task not found")]
    NotFound,
    /// The caller can read the task but may not perform the operation.
    #[error("not allowed to do this to the task")]
    Forbidden,
    /// The expected version is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version, disclosed only for a readable task.
        current: Version,
    },
    /// An agent omitted its expected version.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// Field validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// A state conflict, such as unsafe source widening or an unreadable idempotent replay.
    #[error("{0}")]
    Conflict(String),
    /// A person edited the suggestion, ending the producer's normal write rights (C1).
    #[error("a person has edited the suggestion")]
    SuggestionEdited,
    /// The module kill switch is off; applies to C1 and C2 as well as REST.
    #[error("The tasks module is turned off.")]
    Disabled,
    /// A store or platform dependency failed.
    #[error("the tasks store is unavailable")]
    Unavailable,
    /// The GitHub App cannot see the pull request (422, field code `pull_request_not_found`).
    #[error("The Wrapt GitHub App cannot see that pull request.")]
    PullRequestNotFound,
    /// The text is not a GitHub pull-request URL (422, field code `invalid_url`).
    #[error("The URL is not a GitHub pull request address.")]
    InvalidUrl,
    /// GitHub could not be reached (503).
    #[error("GitHub is unavailable; try again shortly.")]
    ProviderUnavailable,
    /// The request needs a project and names none, and none can be inferred (422
    /// `project.required`).
    #[error("a project is required")]
    ProjectRequired,
    /// The module is off in the project (404 `project.module_disabled`).
    #[error("the tasks module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project is archived and read-only (409 `project.archived`).
    #[error("the project is archived")]
    ProjectArchived,
    /// The named project does not exist or the caller cannot reach it (404).
    #[error("project not found")]
    ProjectNotFound,
    /// A 409 that names its reason with a field code, such as `tasks.label_name_other_project` or
    /// `tasks.move_catalog_mismatch` (ADR-0112, PJ3).
    #[error("{}", .0.first().map_or("conflict", |e| e.message.as_str()))]
    CodedConflict(Vec<FieldError>),
    /// An agent source passed the create limit (PRD-01 §9: 20 creates per minute).
    #[error(
        "at most 20 task creates per minute per agent source; retry in {retry_after_secs} seconds"
    )]
    RateLimited {
        /// Seconds until the oldest counted create leaves the window.
        retry_after_secs: u64,
    },
}

/// The call went to another program and has no answer.
impl From<Lost> for TasksError {
    fn from(lost: Lost) -> Self {
        match lost {
            Lost::Refused {
                code: ErrorCode::Forbidden,
                ..
            } => Self::Forbidden,
            _ => Self::Unavailable,
        }
    }
}

impl HasErrorCode for TasksError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Conflict(_) | Self::CodedConflict(_) => ErrorCode::Conflict,
            Self::SuggestionEdited => ErrorCode::SuggestionEdited,
            Self::Invalid(_) | Self::PullRequestNotFound | Self::InvalidUrl => {
                ErrorCode::ValidationFailed
            }
            Self::Disabled | Self::Unavailable | Self::ProviderUnavailable => {
                ErrorCode::ServiceUnavailable
            }
            Self::RateLimited { .. } => ErrorCode::RateLimited,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::ProjectNotFound => ErrorCode::NotFound,
        }
    }
}
