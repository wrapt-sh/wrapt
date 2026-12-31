//! Stable service errors and their ADR-0004 codes.
//!
//! [`LoopsError::code`] is the stable string a client matches on (`invalid_definition`,
//! `class_unavailable`, ...). [`HasErrorCode`] maps each variant to the platform's closed set of
//! problem codes; the domain codes that the set lacks travel as the field-level `code` of the
//! problem's `errors` (and in the problem `detail`) until the REST layer registers them.

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

/// Failures of the Loops service. Messages name rules and keys, never loop content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopsError {
    /// Missing or unreadable loop, version or run.
    #[error("loop not found")]
    NotFound,
    /// The caller can read the loop but may not do this.
    #[error("not allowed to do this to the loop")]
    Forbidden,
    /// The action needs a recent authentication.
    #[error("a recent authentication is required")]
    StepUpRequired,
    /// Only the loop's owner or an admin may do this.
    #[error("only the owner of the loop or an admin may do this")]
    NotOwner,
    /// The expected version is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version.
        current: Version,
    },
    /// An agent omitted its expected version.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// Request-level validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The definition of a version is invalid (`422 invalid_definition`); each error has a JSON
    /// pointer into the definition.
    #[error("invalid loop definition ({} problem(s))", .0.len())]
    InvalidDefinition(Vec<FieldError>),
    /// The class or template cannot run in this deployment (`422 class_unavailable`).
    #[error("class or template unavailable: {0}")]
    ClassUnavailable(String),
    /// The access the person confirmed is not the draft's current access.
    #[error("the effective access changed since it was confirmed")]
    AccessChanged,
    /// The loop is not in a state that allows this.
    #[error("loop is not active ({0})")]
    LoopNotActive(String),
    /// A per-run limit was reached.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// A state conflict.
    #[error("{0}")]
    Conflict(String),
    /// The request needs a project and names none. 422 `project.required`.
    #[error("a project is required")]
    ProjectRequired,
    /// Loops is switched off in the project. 404 `project.module_disabled`.
    #[error("the loops module is disabled in this project")]
    ProjectModuleDisabled,
    /// The loop was asked to start work in an archived project. 409 `project.archived`.
    #[error("the project was archived")]
    ProjectArchived,
    /// The module kill switch is off.
    #[error("The loops module is turned off.")]
    Disabled,
    /// The operation belongs to a later part of the module and is not built yet.
    #[error("not implemented yet")]
    NotImplemented,
    /// A store or platform dependency failed.
    #[error("the loops store is unavailable")]
    Unavailable,
}

impl LoopsError {
    /// The stable domain code a client matches on.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::StepUpRequired => "step_up_required",
            Self::NotOwner => "not_owner",
            Self::VersionConflict { .. } => "version_conflict",
            Self::PreconditionRequired => "precondition_required",
            Self::Invalid(_) => "validation_failed",
            Self::InvalidDefinition(_) => "invalid_definition",
            Self::ClassUnavailable(_) => "class_unavailable",
            Self::AccessChanged => "access_changed",
            Self::LoopNotActive(_) => "loop_not_active",
            Self::LimitExceeded(_) => "limit_exceeded",
            Self::Conflict(_) => "conflict",
            Self::ProjectRequired => "project.required",
            Self::ProjectModuleDisabled => "project.module_disabled",
            Self::ProjectArchived => "project.archived",
            Self::Disabled => "module_disabled",
            Self::NotImplemented => "not_implemented",
            Self::Unavailable => "service_unavailable",
        }
    }

    /// The field errors of a validation failure, if this is one.
    #[must_use]
    pub fn field_errors(&self) -> &[FieldError] {
        match self {
            Self::Invalid(e) | Self::InvalidDefinition(e) => e,
            _ => &[],
        }
    }
}

impl HasErrorCode for LoopsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::NotOwner => ErrorCode::Forbidden,
            Self::StepUpRequired => ErrorCode::StepUpRequired,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Invalid(_)
            | Self::InvalidDefinition(_)
            | Self::ClassUnavailable(_)
            | Self::LimitExceeded(_) => ErrorCode::ValidationFailed,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::AccessChanged | Self::LoopNotActive(_) | Self::Conflict(_) => ErrorCode::Conflict,
            Self::Disabled | Self::NotImplemented | Self::Unavailable => {
                ErrorCode::ServiceUnavailable
            }
        }
    }
}
