//! The shell's error type.

use serde::{Deserialize, Serialize};
use wrapt_core::remote::Lost;
use wrapt_core::{ErrorCode, HasErrorCode};

/// An error of the shell's services.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellError {
    /// The request is well formed but not acceptable (a bad draft, a limit, a rule).
    #[error("invalid: {0}")]
    Invalid(String),
    /// An Inbox type id that no module registered.
    #[error("unknown inbox type `{0}`")]
    UnknownType(String),
    /// Missing, or not visible to the caller.
    #[error("not found")]
    NotFound,
    /// Visible, but the action is not allowed.
    #[error("forbidden")]
    Forbidden,
    /// An agent's write policy for the scope does not let the write apply directly (the proposal
    /// gate arrives with SV8b). The text names the scope and the policy.
    #[error("forbidden: {0}")]
    PolicyRefused(String),
    /// The state does not allow the action.
    #[error("conflict: {0}")]
    Conflict(String),
    /// The target moved beyond the proposal's base version.
    #[error("proposal is stale")]
    Stale {
        /// Current values redacted for the caller.
        current: serde_json::Value,
    },
    /// The target changed since this proposal applied.
    #[error("revert conflict")]
    RevertConflict {
        /// Current values redacted for the caller.
        current: serde_json::Value,
    },
    /// Proposal content exceeds the size cap.
    #[error("proposal is too large")]
    TooLarge,
    /// An idempotency key was used with a different submitted draft.
    #[error("idempotency key reused")]
    IdempotencyKeyReused,
    /// The `expected_version` or `If-Match` does not match.
    #[error("version conflict")]
    VersionConflict,
    /// The request needs a project and names none (422 `project.required`).
    #[error("a project is required")]
    ProjectRequired,
    /// The module is off in the project (404 `project.module_disabled`).
    #[error("the module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project is archived and read-only (409 `project.archived`).
    #[error("the project is archived")]
    ProjectArchived,
    /// A dependency is unavailable; the caller may retry.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// An unexpected failure.
    #[error("internal error: {0}")]
    Internal(String),
}

/// The call went to another program and has no answer.
impl From<Lost> for ShellError {
    fn from(lost: Lost) -> Self {
        match lost {
            Lost::Refused {
                code: ErrorCode::Forbidden,
                message,
            } => Self::PolicyRefused(message),
            other => Self::Unavailable(other.to_string()),
        }
    }
}

impl HasErrorCode for ShellError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Invalid(_) | Self::UnknownType(_) => ErrorCode::ValidationFailed,
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::PolicyRefused(_) => ErrorCode::Forbidden,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::Stale { .. } => ErrorCode::ProposalStale,
            Self::RevertConflict { .. } => ErrorCode::RevertConflict,
            Self::TooLarge => ErrorCode::PayloadTooLarge,
            Self::IdempotencyKeyReused => ErrorCode::IdempotencyKeyReused,
            Self::VersionConflict => ErrorCode::VersionConflict,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::Unavailable(_) => ErrorCode::ServiceUnavailable,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }
}
