//! Stable service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

/// Failures of the web service. Messages name rules and keys, never event content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebError {
    /// The module's `web.enabled` switch is off.
    #[error("the web analytics module is turned off")]
    Disabled,
    /// The Analytics plugin is not enabled (PL7, ADR-0115): reads and writes that need it answer
    /// `503` with the reason `analytics_unavailable`.
    #[error("the analytics module is not enabled")]
    AnalyticsUnavailable,
    /// Missing, archived-away or not visible to the caller (guests see `404`).
    #[error("not found")]
    NotFound,
    /// The caller can see the resource but may not do this.
    #[error("not allowed")]
    Forbidden,
    /// The read shows contact details and needs `dc:analytics.pii` (`403`, reason `pii_required`).
    #[error("this needs the analytics.pii data class")]
    PiiRequired,
    /// Agent principals cannot write in DT5a (PRD-06 §9: the `web-write` toolset arrives later).
    #[error("agents cannot write web analytics configuration yet")]
    AgentWriteUnavailable,
    /// Request-level validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Validation(Vec<FieldError>),
    /// A conflict with an existing value; the code names it (`in_use`, `rebuild_in_progress`).
    #[error("conflict: {0}")]
    Conflict(String),
    /// The `If-Match` version is not the current one.
    #[error("version conflict")]
    PreconditionFailed {
        /// The version the row has now.
        current: wrapt_core::Version,
    },
    /// A request item the report cannot honour exactly (`422`, reason `unsupported_filter`):
    /// never dropped or approximated.
    #[error("unsupported filter ({} problem(s))", .0.len())]
    UnsupportedFilter(Vec<FieldError>),
    /// The query layer (C3) refused or failed the report's query.
    #[error("query failed: {0}")]
    Query(AnalyticsError),
    /// The property's project is archived and read-only (409 `project.archived`, ADR-0112).
    #[error("the project is archived")]
    ProjectArchived,
    /// The storage behind the service failed.
    #[error("storage failure")]
    Internal,
}

impl HasErrorCode for WebError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Disabled | Self::AnalyticsUnavailable => ErrorCode::ServiceUnavailable,
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::PiiRequired | Self::AgentWriteUnavailable => {
                ErrorCode::Forbidden
            }
            Self::Validation(_) | Self::UnsupportedFilter(_) => ErrorCode::ValidationFailed,
            Self::Query(e) => e.error_code(),
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::PreconditionFailed { .. } => ErrorCode::VersionConflict,
            Self::Internal => ErrorCode::Internal,
        }
    }
}
