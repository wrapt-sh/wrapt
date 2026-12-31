//! Stable service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

/// Failures of the analytics service. Messages name rules and keys, never event content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalyticsError {
    /// Missing or unreadable property or key.
    #[error("not found")]
    NotFound,
    /// The caller may not do this.
    #[error("not allowed")]
    Forbidden,
    /// Request-level validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The value conflicts with an existing one (a host used by another property).
    #[error("conflict: {0}")]
    Conflict(String),
    /// The module's `analytics.enabled` switch is off.
    #[error("the analytics module is turned off")]
    Disabled,
    /// The version the caller read is not the current one.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version.
        current: wrapt_core::Version,
    },
    /// The storage behind the service failed.
    #[error("storage failure")]
    Internal,
    /// `quantile` and `time_to_event` metrics wait for V1.
    #[error("metric type {0} is not supported yet")]
    UnsupportedMetricType(String),
    /// The metric cannot be a campaign conversion: only a `unique` metric with a person unit
    /// counts distinct persons the way the attribution path does. Carries the reason.
    #[error("unsupported metric shape: {0}")]
    UnsupportedMetricShape(String),
    /// A new version needs a changed computation field.
    #[error("the computation is unchanged; change a computation field or edit display fields")]
    NoComputationChange,
    /// The query ran past its time limit.
    #[error("the query took too long")]
    QueryTimeout,
    /// The query hit the memory or row limit.
    #[error("the query is too large")]
    QueryTooLarge,
    /// Every query slot of the caller's pool is taken.
    #[error("the query service is busy")]
    Busy {
        /// Seconds the caller should wait.
        retry_after_secs: u32,
    },
    /// ClickHouse is not configured or cannot be reached.
    #[error("the analytics store is not available")]
    Unavailable,
    /// The Revenue facts or their watermark are not available.
    #[error("revenue data is not available")]
    RevenueUnavailable,
    /// Agents do not change the catalog yet (PA-FR-22).
    #[error("agents cannot change the metric catalog yet")]
    AgentWriteUnavailable,
    /// The agent's write policy is `review` or `direct_above` and the write has no proposal kind
    /// (an annotation): a person must make the change (ADR-0090 "Comments under policy").
    #[error("this write needs a person: the grant's policy is review or direct_above")]
    ReviewRequired,
    /// The agent's write policy is `record_only`: nothing was written.
    #[error("recorded only; nothing was written")]
    Recorded,
    /// No certifier group is configured for the namespace.
    #[error("no certifiers are configured for this namespace")]
    CertifiersNotConfigured,
    /// The request needs a project and names none (422 `project.required`).
    #[error("a project is required")]
    ProjectRequired,
    /// The module is off in the project (404 `project.module_disabled`).
    #[error("the module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project is archived and read-only (409 `project.archived`).
    #[error("the project is archived")]
    ProjectArchived,
    /// The namespace belongs to another project (409 `analytics.namespace_other_project`): a
    /// namespace has exactly one owning project (ADR-0112 "Scoping").
    #[error("the namespace belongs to another project")]
    NamespaceOtherProject,
    /// Readouts exist only for certified metrics (plan DT6 D5).
    #[error("the metric is not certified; readouts need a certified version")]
    MetricNotCertified,
    /// The `analytics.attribution_readouts` gate is off (plan DT6 D7).
    #[error("impact readouts are turned off")]
    ReadoutsDisabled,
}

impl AnalyticsError {
    /// The specific reason, for the `code` of a field error or the problem's detail. The platform
    /// code ([`HasErrorCode`]) is the coarse class; this is the plan's name for the case.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::Invalid(_) => "validation_failed",
            Self::Conflict(_) => "conflict",
            Self::Disabled => "service_unavailable",
            Self::VersionConflict { .. } => "version_conflict",
            Self::Internal => "internal",
            Self::UnsupportedMetricType(_) => "unsupported_metric_type",
            Self::UnsupportedMetricShape(_) => "unsupported_metric_shape",
            Self::NoComputationChange => "no_computation_change",
            Self::QueryTimeout => "query_timeout",
            Self::QueryTooLarge => "query_too_large",
            Self::Busy { .. } => "busy",
            Self::Unavailable => "service_unavailable",
            Self::RevenueUnavailable => "revenue_unavailable",
            Self::AgentWriteUnavailable => "agent_write_unavailable",
            Self::ReviewRequired => "review_required",
            Self::Recorded => "recorded",
            Self::CertifiersNotConfigured => "certifiers_not_configured",
            Self::MetricNotCertified => "metric_not_certified",
            Self::ReadoutsDisabled => "readouts_disabled",
            Self::ProjectRequired => "project_required",
            Self::ProjectModuleDisabled => "project_module_disabled",
            Self::ProjectArchived => "project_archived",
            Self::NamespaceOtherProject => "analytics.namespace_other_project",
        }
    }

    /// The HTTP status of the case: the status of its platform class (`ErrorCode`, plan D16
    /// "As built"). `QueryTimeout` is a 503 like the other unavailable cases.
    #[must_use]
    pub fn http_status(&self) -> u16 {
        wrapt_core::HasErrorCode::error_code(self).status()
    }
}

impl HasErrorCode for AnalyticsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::Disabled => ErrorCode::ServiceUnavailable,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::Internal => ErrorCode::Internal,
            Self::UnsupportedMetricType(_)
            | Self::UnsupportedMetricShape(_)
            | Self::NoComputationChange
            | Self::QueryTooLarge => ErrorCode::ValidationFailed,
            Self::QueryTimeout
            | Self::Busy { .. }
            | Self::Unavailable
            | Self::RevenueUnavailable => ErrorCode::ServiceUnavailable,
            Self::AgentWriteUnavailable | Self::ReviewRequired | Self::Recorded => {
                ErrorCode::Forbidden
            }
            Self::CertifiersNotConfigured
            | Self::MetricNotCertified
            | Self::ReadoutsDisabled
            | Self::NamespaceOtherProject => ErrorCode::Conflict,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
        }
    }
}
