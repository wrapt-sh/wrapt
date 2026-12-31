//! Stable service errors and their ADR-0004 codes.

use serde::{Deserialize, Serialize};
use wrapt_core::wire::Code;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

/// Failures of the CRM service. Messages name rules and keys, never personal data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrmError {
    /// Missing or unreadable entity.
    #[error("not found")]
    NotFound,
    /// The caller can read the entity but may not perform the operation, or lacks `dc:crm.pii`.
    #[error("not allowed")]
    Forbidden,
    /// Field validation errors with JSON pointers.
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The expected version is stale.
    #[error("version conflict (current version is {current})")]
    VersionConflict {
        /// The current version, disclosed only for a readable entity.
        current: Version,
    },
    /// An agent omitted its expected version.
    #[error("an If-Match version is required")]
    PreconditionRequired,
    /// A state conflict, such as a second open deal or a domain held by another company.
    #[error("the operation conflicts with current state")]
    Conflict {
        /// The key of the entity that holds the slot, an extension member of the problem; the
        /// detail names only the key.
        existing: Option<String>,
    },
    /// A follow-up needs an open deal and the company has none (`no_open_deal`, 409).
    #[error("the company has no open deal")]
    NoOpenDeal,
    /// The addressed company, person or deal was merged into another: the write is refused and
    /// the problem names the survivor (`already_merged`, 409; CC6 D2, D9).
    #[error("already merged into {survivor}")]
    AlreadyMerged {
        /// The survivor's key, such as `C-7`.
        survivor: String,
    },
    /// A merge precondition failed (CC6 D2): `deleted`, `acl_mismatch` or `erased` (409 with
    /// the code as the reason). `already_merged` has its own variant.
    #[error("the merge is refused: {code}")]
    MergeRefused {
        /// The stable reason code.
        #[serde(deserialize_with = "wrapt_core::wire::code")]
        code: Code,
    },
    /// A project rule refused the request: `project.required`, `project.module_disabled` or
    /// `project.archived` (ADR-0112 "Creating and listing"); carries the platform code.
    #[error("the project does not allow this: {0:?}")]
    Project(ErrorCode),
    /// The module kill switch is off; applies to C4 and C6 calls as well as REST.
    #[error("The CRM module is turned off.")]
    Disabled,
    /// A store or platform dependency failed.
    #[error("the CRM store is unavailable")]
    Unavailable,
}

impl HasErrorCode for CrmError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::PreconditionRequired => ErrorCode::PreconditionRequired,
            Self::Conflict { .. }
            | Self::NoOpenDeal
            | Self::AlreadyMerged { .. }
            | Self::MergeRefused { .. } => ErrorCode::Conflict,
            Self::Project(code) => *code,
            Self::Disabled | Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}
