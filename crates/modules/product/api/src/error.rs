//! Stable service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

/// Failures of the product service. Messages name rules and keys, never query content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductError {
    /// The module's `product.enabled` switch is off.
    #[error("the product analytics module is turned off")]
    Disabled,
    /// The Analytics plugin is not enabled (PL7, ADR-0115): reads and writes that need it answer
    /// `503` with the reason `analytics_unavailable`.
    #[error("the analytics module is not enabled")]
    AnalyticsUnavailable,
    /// Missing or not visible to the caller (guests see `404`).
    #[error("not found")]
    NotFound,
    /// The caller can see the resource but may not do this (not the owner or an administrator).
    #[error("not allowed")]
    Forbidden,
    /// Agent principals cannot write dashboards or insights in the MVP.
    #[error("agents cannot write dashboards or insights yet")]
    AgentWriteUnavailable,
    /// Request-level validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Validation(Vec<FieldError>),
    /// A conflict with an existing value; the code names it (`slug_in_use`, `archived`).
    #[error("conflict: {0}")]
    Conflict(String),
    /// The `If-Match` version is not the current one.
    #[error("version conflict")]
    PreconditionFailed {
        /// The version the row has now.
        current: wrapt_core::Version,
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
    /// A store the answer needs is not available (no analytics store, a query timeout or `busy`).
    #[error("the data is not available now")]
    Unavailable,
    /// The storage behind the service failed.
    #[error("storage failure")]
    Internal,
}

impl HasErrorCode for ProductError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Disabled | Self::AnalyticsUnavailable => ErrorCode::ServiceUnavailable,
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::AgentWriteUnavailable => ErrorCode::Forbidden,
            Self::Validation(_) => ErrorCode::ValidationFailed,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::PreconditionFailed { .. } => ErrorCode::VersionConflict,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::Unavailable => ErrorCode::ServiceUnavailable,
            Self::Internal => ErrorCode::Internal,
        }
    }
}
