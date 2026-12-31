//! Service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

/// One problem with one operation of an `:edit` call (plan D13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OpProblem {
    /// The index of the operation in the request.
    pub index: u32,
    /// `not_found`, `ambiguous`, `read_only_block`, `too_large` or `unsupported_inline`.
    pub code: String,
    /// The line the problem is about, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// For `not_found`, the closest text in the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closest: Option<String>,
    /// For `ambiguous`, every occurrence with its line and context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub occurrences: Vec<OpOccurrence>,
    /// For a `not_found` heading or block id, the page's outline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outline: Vec<OpOutlineItem>,
}

/// One heading of the outline an `OpProblem` carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OpOutlineItem {
    /// The heading's block id.
    pub id: Option<String>,
    /// The heading level.
    pub level: u8,
    /// The heading text.
    pub text: String,
}

/// One place an ambiguous `old` text occurs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OpOccurrence {
    /// The line.
    pub line: u32,
    /// The line's text around the match.
    pub context: String,
}

/// What a [`NotesService`](crate::NotesService) call can fail with; messages name rules and
/// keys, never page content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotesError {
    /// No such space or page, or the caller may not see it.
    #[error("not found")]
    NotFound,
    /// The caller can see the resource but may not do this.
    #[error("not allowed to do this")]
    Forbidden,
    /// The caller may not do this, and the text says which rule refuses it (an agent policy).
    #[error("{0}")]
    Denied(String),
    /// The operation is not open to agents yet (plan D3).
    #[error("not available to agents yet")]
    NotForAgents,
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
    /// A state conflict (a last admin, a non-empty space, a visibility change to confirm).
    #[error("{0}")]
    Conflict(String),
    /// An `idempotency_key` was reused for a different request.
    #[error("the idempotency key was used for a different request")]
    IdempotencyKeyReused,
    /// The request needs a project and names none, and none can be inferred (422
    /// `project.required`).
    #[error("a project is required")]
    ProjectRequired,
    /// The module is off in the project (404 `project.module_disabled`).
    #[error("the notes module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project is archived and read-only (409 `project.archived`).
    #[error("the project is archived")]
    ProjectArchived,
    /// The named project does not exist or the caller cannot reach it (404).
    #[error("project not found")]
    ProjectNotFound,
    /// A 409 that names its reason with a field code, such as `notes.cross_project_move` or
    /// `notes.private_space_other_project` (ADR-0112, PJ3).
    #[error("{}", .0.first().map_or("conflict", |e| e.message.as_str()))]
    CodedConflict(Vec<FieldError>),
    /// The module kill switch is off.
    #[error("The notes module is turned off.")]
    Disabled,
    /// The database, the collaboration leader or another dependency is unavailable, or the
    /// operation is not built yet.
    #[error("the notes store is unavailable")]
    Unavailable,
    /// Too many edit operations by one agent source.
    #[error("too many edit operations; retry later")]
    RateLimited,
    /// Problems with individual operations of an `:edit` call.
    #[error("{} operation(s) cannot be applied", .0.len())]
    Ops(Vec<OpProblem>),
}

impl HasErrorCode for NotesError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::NotForAgents | Self::Denied(_) => ErrorCode::Forbidden,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Invalid(_) | Self::Ops(_) => ErrorCode::ValidationFailed,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::IdempotencyKeyReused => ErrorCode::IdempotencyKeyReused,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::ProjectNotFound => ErrorCode::NotFound,
            Self::CodedConflict(_) => ErrorCode::Conflict,
            Self::Disabled | Self::Unavailable => ErrorCode::ServiceUnavailable,
            Self::RateLimited => ErrorCode::RateLimited,
        }
    }
}
