//! Service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

use crate::ExpectConflict;

/// What a [`BoardsService`](crate::BoardsService) call can fail with; messages name rules and
/// keys, never board content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardsError {
    /// No such board, or the caller may not see it.
    #[error("not found")]
    NotFound,
    /// The caller can see the board but may not do this.
    #[error("not allowed to do this")]
    Forbidden,
    /// The caller may not do this, and the text says which rule refuses it (an agent policy).
    #[error("{0}")]
    Denied(String),
    /// The version the caller sent is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version.
        current: Version,
    },
    /// An agent changed something without saying which version it read.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// The input is invalid.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The list cursor belongs to a different query (filter, sort, search or caller), or is not
    /// a cursor this service issued.
    #[error("the cursor does not belong to this query")]
    CursorMismatch,
    /// A state conflict (an archived board, a version limit, the last owner).
    #[error("{0}")]
    Conflict(String),
    /// An agent batch was refused whole because some `expect` hashes no longer hold or some ids
    /// no longer exist (ADR-0103: nothing is applied). Maps to `409`; the list carries each
    /// conflicting item with its current state and hash so the agent can re-read and retry.
    #[error("{} item(s) changed since they were read; nothing was applied", .0.len())]
    EditConflict(Vec<ExpectConflict>),
    /// The agent session sent more write batches than allowed in the last minute (30). Maps to
    /// `429`.
    #[error("too many write batches; retry in {retry_after_secs} seconds")]
    RateLimited {
        /// Seconds until a slot frees.
        retry_after_secs: u64,
    },
    /// An `idempotency_key` was reused for a different request.
    #[error("the idempotency key was used for a different request")]
    IdempotencyKeyReused,
    /// The request needs a project and names none. 422 `project.required`.
    #[error("a project is required")]
    ProjectRequired,
    /// Boards is switched off in the project. 404 `project.module_disabled`.
    #[error("the boards module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project was archived and takes no new boards. 409 `project.archived`.
    #[error("the project was archived")]
    ProjectArchived,
    /// The module kill switch is off.
    #[error("The boards module is turned off.")]
    Disabled,
    /// The database or the document store is unavailable, or the operation is not built yet.
    #[error("the boards store is unavailable")]
    Unavailable,
}

impl HasErrorCode for BoardsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::Denied(_) => ErrorCode::Forbidden,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::CursorMismatch => ErrorCode::CursorMismatch,
            Self::Conflict(_) | Self::EditConflict(_) => ErrorCode::Conflict,
            Self::RateLimited { .. } => ErrorCode::RateLimited,
            Self::IdempotencyKeyReused => ErrorCode::IdempotencyKeyReused,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::Disabled | Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}
