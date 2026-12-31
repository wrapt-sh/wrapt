//! Stable service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

/// Failures of the Meetings service. Messages name rules and keys, never meeting content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingsError {
    /// Missing or unreadable meeting.
    #[error("meeting not found")]
    NotFound,
    /// The caller can read the meeting but may not do this.
    #[error("not allowed to do this to the meeting")]
    Forbidden,
    /// The expected version is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version.
        current: Version,
    },
    /// An agent or client omitted its expected version.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// Field validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// A state conflict.
    #[error("{0}")]
    Conflict(String),
    /// A legal hold on the meeting, or on a company it is linked to, keeps it as it is (C15,
    /// ADR-0045): deleting and "don't import" wait until an admin releases the hold.
    #[error("the meeting is under a legal hold")]
    LegalHold,
    /// The request needs a project and names none (422 `project.required`, ADR-0112).
    #[error("a project is required")]
    ProjectRequired,
    /// Meetings is switched off in the project (404 `project.module_disabled`, ADR-0112).
    #[error("the meetings module is disabled in this project")]
    ProjectModuleDisabled,
    /// The meeting's project is archived and read-only (409 `project.archived`, ADR-0112).
    #[error("the project is archived")]
    ProjectArchived,
    /// The target project has Meetings switched off (409 `meetings.share_module_off`, PJ4S).
    #[error("meetings is switched off in the target project")]
    ShareModuleOff,
    /// A restricted meeting cannot be shared (409 `meetings.share_restricted`, PJ4S).
    #[error("a restricted meeting cannot be shared")]
    ShareRestricted,
    /// The target project is the meeting's own (409 `meetings.share_home`, PJ4S).
    #[error("the meeting already belongs to that project")]
    ShareHome,
    /// The module kill switch is off.
    #[error("The meetings module is turned off.")]
    Disabled,
    /// A store or platform dependency failed.
    #[error("the meetings store is unavailable")]
    Unavailable,
}

impl HasErrorCode for MeetingsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::Conflict(_) | Self::LegalHold => ErrorCode::Conflict,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::ShareModuleOff => ErrorCode::MeetingsShareModuleOff,
            Self::ShareRestricted => ErrorCode::MeetingsShareRestricted,
            Self::ShareHome => ErrorCode::MeetingsShareHome,
            Self::Disabled | Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}
