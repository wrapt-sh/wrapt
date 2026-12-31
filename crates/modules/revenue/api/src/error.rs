//! Stable service errors and their ADR-0004 codes.
//!
//! Like Analytics, every case uses the nearest platform class (`ErrorCode`) and names the
//! specific case in the `reason` member of the problem ([`RevenueError::reason`]).

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

/// Failures of the Revenue services. Messages name rules and keys, never customer data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevenueError {
    /// Missing source, build, customer or row.
    #[error("not found")]
    NotFound,
    /// The caller may not do this (scope or role).
    #[error("not allowed")]
    Forbidden,
    /// Every revenue number needs `dc:revenue` (PRD-09 section 11).
    #[error("the revenue data class is required")]
    DataClassRequired,
    /// `source=all` over sources that report in different currencies (O2 b).
    #[error("the sources report in different currencies")]
    CurrenciesDiffer,
    /// An MRR override whose range overlaps a live one, or a second live price override of a price.
    #[error("an override for this price already exists")]
    OverlappingOverride,
    /// A configuration row with the same natural key is already live.
    #[error("this row already exists")]
    AlreadyExists,
    /// The `If-Match` version no longer matches (somebody changed the row).
    #[error("the row changed since it was read")]
    VersionConflict,
    /// The change needs `If-Match`.
    #[error("send If-Match with the version you read")]
    PreconditionRequired,
    /// A build is already queued or running (single flight, plan D11).
    #[error("a build is already in flight")]
    BuildInFlight,
    /// The source is paused, so the operation cannot call Stripe.
    #[error("the source is paused")]
    SourcePaused,
    /// No dbt runner is configured (`[revenue.dbt] runner = "none"`), or it cannot start.
    #[error("no dbt runner is available")]
    RunnerUnavailable,
    /// The catalog read named no source and the module has several.
    #[error("several sources exist; name one")]
    SourceAmbiguous,
    /// The key names sources in several projects the caller reaches and the request named no
    /// project (409 `source_key_ambiguous`); send `project`.
    #[error("several sources have this key; name the project")]
    SourceKeyAmbiguous,
    /// The catalog read needs a source and none is connected.
    #[error("no source is connected")]
    NoSource,
    /// Field validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// No build has been published yet: there is nothing to read. The screens show the empty
    /// state (backfill progress, "connect Stripe").
    #[error("no build has been published yet")]
    NotPublished,
    /// The module kill switch (`revenue.enabled`) is off.
    #[error("The Revenue module is turned off.")]
    Disabled,
    /// The request needs a project and names none (422 `project.required`).
    #[error("a project is required")]
    ProjectRequired,
    /// The module is off in the project (404 `project.module_disabled`).
    #[error("the module is disabled in this project")]
    ProjectModuleDisabled,
    /// The project is archived and read-only (409 `project.archived`).
    #[error("the project is archived")]
    ProjectArchived,
    /// A company key was given while the CRM is switched off, so it cannot be checked (503
    /// `crm_unavailable`); link with an account alone or try again when the CRM is on.
    #[error("the CRM is not available")]
    CrmUnavailable,
    /// A store or platform dependency failed.
    #[error("the revenue store is unavailable")]
    Unavailable,
}

impl RevenueError {
    /// The specific reason, the problem's `reason` member.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::DataClassRequired => "data_class_required",
            Self::CurrenciesDiffer => "currencies_differ",
            Self::OverlappingOverride => "overlapping_override",
            Self::AlreadyExists => "already_exists",
            Self::VersionConflict => "version_conflict",
            Self::PreconditionRequired => "precondition_required",
            Self::BuildInFlight => "build_in_flight",
            Self::SourcePaused => "source_paused",
            Self::RunnerUnavailable => "runner_unavailable",
            Self::SourceAmbiguous => "source_ambiguous",
            Self::SourceKeyAmbiguous => "source_key_ambiguous",
            Self::NoSource => "no_source",
            Self::Invalid(_) => "validation_failed",
            Self::NotPublished => "revenue_unavailable",
            Self::Disabled => "disabled",
            Self::ProjectRequired => "project.required",
            Self::ProjectModuleDisabled => "project.module_disabled",
            Self::ProjectArchived => "project.archived",
            Self::CrmUnavailable => "crm_unavailable",
            Self::Unavailable => "service_unavailable",
        }
    }
}

impl HasErrorCode for RevenueError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::DataClassRequired => ErrorCode::Forbidden,
            Self::VersionConflict => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::CurrenciesDiffer
            | Self::OverlappingOverride
            | Self::AlreadyExists
            | Self::BuildInFlight
            | Self::SourcePaused
            | Self::SourceAmbiguous
            | Self::SourceKeyAmbiguous
            | Self::NoSource => ErrorCode::Conflict,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::ProjectRequired => ErrorCode::ProjectRequired,
            Self::ProjectModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::ProjectArchived => ErrorCode::ProjectArchived,
            Self::RunnerUnavailable
            | Self::NotPublished
            | Self::Disabled
            | Self::CrmUnavailable
            | Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}
