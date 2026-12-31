//! Errors of the registry, mapped to ADR-0004 codes. A failure that has its own stable code
//! (`projects.*`, `project.*`) maps to the matching `ErrorCode` where one exists and carries a
//! module code otherwise.

use serde::{Deserialize, Serialize};
use wrapt_core::remote::Lost;
use wrapt_core::wire::Code;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

use crate::adoption::NotReady;

/// What a [`ProjectsService`](crate::ProjectsService) call can fail with. Messages name rules and
/// ids, never content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectsError {
    /// No such project, member, resource or module, or the caller may not see it (404).
    #[error("not found")]
    NotFound,
    /// The request needs a project and names none (422 `project.required`).
    #[error("a project is required")]
    Required,
    /// The module is off in the project (404 `project.module_disabled`).
    #[error("the module is disabled in this project")]
    ModuleDisabled,
    /// The caller can see it but may not do this (403).
    #[error("not allowed")]
    Forbidden,
    /// Agents never manage projects (403, `projects.agent_unsupported`).
    #[error("agents cannot manage projects")]
    AgentUnsupported,
    /// The caller needs a recent sign-in (403 `step_up_required`).
    #[error("a recent sign-in is required")]
    StepUpRequired,
    /// Field validation errors with JSON pointers (422).
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The `If-Match` version is stale (412).
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version.
        current: Version,
    },
    /// The slug or name belongs to another project (409, `projects.taken`).
    #[error("the {0} is taken")]
    Taken(#[serde(deserialize_with = "wrapt_core::wire::code")] Code),
    /// The project is archived and read-only (409 `project.archived`).
    #[error("the project is archived")]
    Archived,
    /// Isolation is off: a second project, member changes beyond Default and module switches wait
    /// for activation (409 `projects.isolation_off`).
    #[error("project isolation is off")]
    IsolationOff,
    /// The last project admin cannot be removed or demoted (409, `projects.last_admin`).
    #[error("a project needs at least one admin")]
    LastAdmin,
    /// The module is part of the platform and cannot be switched (422).
    #[error("the module cannot be switched")]
    ModuleNotSwitchable,
    /// A module that stores amounts has not registered its currency guard (409).
    #[error("currency guards are missing for: {}", .0.join(", "))]
    CurrencyGuardsMissing(Vec<String>),
    /// A module holds amounts in the project's currency (409 `project.currency_has_amounts`).
    #[error("the {module} module holds amounts in the current currency")]
    CurrencyHasAmounts {
        /// The module that blocked, named in the problem.
        module: String,
        /// Why, for the problem's detail.
        reason: String,
    },
    /// The resource is bound by another project and its kind allows one (409,
    /// `project.resource_in_use`).
    #[error("the resource is already bound by another project")]
    ResourceInUse,
    /// A resource with this kind and id is already bound to the project (409).
    #[error("the resource is already bound")]
    ResourceExists,
    /// The person is already a member (409).
    #[error("already a member")]
    AlreadyMember,
    /// Activation found modules or platform tables that are not ready (409,
    /// `projects.isolation_not_ready`).
    #[error("not ready: {} item(s)", .0.len())]
    IsolationNotReady(Vec<NotReady>),
    /// First-project currency initialization found stored CRM amounts while the project's
    /// currency was never initialized: start-up stops (409), because the amounts cannot be proven
    /// to be in the currency the project would get.
    #[error(
        "the CRM holds deal amounts but the first project's currency was never initialized; confirm the currency of the amounts, then run: UPDATE projects.project SET currency = '<code>', currency_initialized = true WHERE slug = 'default'"
    )]
    CrmAmountsBeforeCurrency,
    /// An error code of a platform dependency (settings), passed through.
    #[error("{0:?}")]
    Platform(ErrorCode),
    /// A store or platform dependency failed (500); the cause is logged, never returned.
    #[error("internal error")]
    Internal,
    /// The registry's store is unavailable (503).
    #[error("the projects store is unavailable")]
    Unavailable,
}

/// The call went to another program and has no answer. Its carrier logs why.
impl From<Lost> for ProjectsError {
    fn from(lost: Lost) -> Self {
        match lost.code() {
            ErrorCode::Forbidden => Self::Forbidden,
            _ => Self::Unavailable,
        }
    }
}

impl ProjectsError {
    /// The stable module code of a registry-specific failure, `None` for the platform's own.
    #[must_use]
    pub const fn module_code(&self) -> Option<&'static str> {
        match self {
            Self::AgentUnsupported => Some("projects.agent_unsupported"),
            Self::Taken(_) => Some("projects.taken"),
            Self::LastAdmin => Some("projects.last_admin"),
            Self::ResourceInUse => Some("project.resource_in_use"),
            Self::ResourceExists => Some("projects.resource_exists"),
            Self::AlreadyMember => Some("projects.already_member"),
            Self::IsolationNotReady(_) => Some("projects.isolation_not_ready"),
            Self::CrmAmountsBeforeCurrency => Some("projects.crm_amounts_before_currency"),
            _ => None,
        }
    }
}

impl HasErrorCode for ProjectsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Required => ErrorCode::ProjectRequired,
            Self::ModuleDisabled => ErrorCode::ProjectModuleDisabled,
            Self::Forbidden | Self::AgentUnsupported => ErrorCode::Forbidden,
            Self::StepUpRequired => ErrorCode::StepUpRequired,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::ModuleNotSwitchable => ErrorCode::ProjectModuleNotSwitchable,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::Archived => ErrorCode::ProjectArchived,
            Self::IsolationOff => ErrorCode::ProjectsIsolationOff,
            Self::CurrencyGuardsMissing(_) => ErrorCode::ProjectsCurrencyGuardsMissing,
            Self::CurrencyHasAmounts { .. } => ErrorCode::ProjectCurrencyHasAmounts,
            Self::Taken(_)
            | Self::LastAdmin
            | Self::ResourceInUse
            | Self::ResourceExists
            | Self::AlreadyMember
            | Self::IsolationNotReady(_)
            | Self::CrmAmountsBeforeCurrency => ErrorCode::Conflict,
            Self::Platform(code) => *code,
            Self::Internal => ErrorCode::Internal,
            Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}
