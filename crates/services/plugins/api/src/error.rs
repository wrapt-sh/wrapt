//! Errors of the plugins service, mapped to ADR-0004 codes. Messages name rules and plugin ids,
//! never content.

use serde::{Deserialize, Serialize};
use wrapt_core::wire::Code;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

use crate::purge::PurgeBlocker;

/// What a [`PluginsService`](crate::PluginsService) call can fail with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginsError {
    /// No such plugin (404).
    #[error("not found")]
    NotFound,
    /// The caller may not do this (403).
    #[error("not allowed")]
    Forbidden,
    /// Field validation errors with JSON pointers (422).
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The manifest does not allow removal (409 `plugin_not_removable`).
    #[error("the plugin is not removable")]
    NotRemovable,
    /// A core plugin never changes state (409 `plugin_core`).
    #[error("a core plugin cannot change state")]
    CoreImmutable,
    /// Enabled plugins require this one (409 `plugin_required_by`).
    #[error("required by: {}", .0.join(", "))]
    RequiredBy(Vec<String>),
    /// A plugin this one requires is not enabled (409 `plugin_requires_disabled`).
    #[error("requires plugins that are not enabled: {}", .0.join(", "))]
    RequiresDisabled(Vec<String>),
    /// The transition does not exist from the current state (409 `plugin_invalid_state`).
    #[error("not possible while the plugin is {0}")]
    InvalidState(#[serde(deserialize_with = "wrapt_core::wire::code")] Code),
    /// Purge starts from `maintenance` only (409 `plugin_not_in_maintenance`).
    #[error("the plugin is not in maintenance")]
    NotInMaintenance,
    /// Privacy or retention still needs the data (409, the first blocker's code).
    #[error("purge is blocked")]
    PurgeBlocked(Vec<PurgeBlocker>),
    /// The plugin registered no purge handler, so its data cannot be proven deleted (409
    /// `plugin_purge_unsupported`).
    #[error("the plugin has no purge handler")]
    PurgeUnsupported,
    /// The purge handler failed; the plugin stays in `maintenance` (500).
    #[error("the purge handler failed")]
    PurgeFailed,
    /// The enabled dependents of a foundation are not the ones the cascade named (409
    /// `plugin_dependents_changed`); carries the current list.
    #[error("the dependents changed: {}", .0.join(", "))]
    DependentsChanged(Vec<String>),
    /// The requirements that are off are not the ones the enable named (409
    /// `plugin_requirements_changed`); carries the current list.
    #[error("the requirements changed: {}", .0.join(", "))]
    RequirementsChanged(Vec<String>),
    /// Plugins that require this foundation still hold data (409 `plugin_dependents_not_purged`).
    #[error("plugins that use it are not purged: {}", .0.join(", "))]
    DependentsNotPurged(Vec<String>),
    /// Only a foundation takes a cascade or a restore (422 `plugin_cascade_unsupported`).
    #[error("only a foundation plugin can switch its dependents with it")]
    CascadeUnsupported,
    /// A marketplace or install step was refused with a typed reason (plan section 5). `code` is
    /// the stable reason (`hash_mismatch`, `marketplace_keys_changed`, ...); `details` carries
    /// structured facts (the new fingerprints, a plan) for the problem body.
    #[error("{message}")]
    Refused {
        /// The stable reason code, returned as `module_code`.
        #[serde(deserialize_with = "wrapt_core::wire::code")]
        code: Code,
        /// A message that names rules and ids, never content.
        message: String,
        /// Structured facts of the refusal, if any.
        details: Option<serde_json::Value>,
    },
    /// A store or platform dependency failed (500); the cause is logged, never returned.
    #[error("internal error")]
    Internal,
    /// A write expected another version of a document than the stored one (412); `current` is the
    /// stored version.
    #[error("version conflict: the stored version is {current}")]
    VersionConflict {
        /// The version stored now.
        current: i64,
    },
    /// The store is unavailable (503).
    #[error("the plugins store is unavailable")]
    Unavailable,
}

impl PluginsError {
    /// The stable module code of a service-specific failure.
    #[must_use]
    pub fn module_code(&self) -> Option<&'static str> {
        match self {
            Self::NotRemovable => Some("plugin_not_removable"),
            Self::CoreImmutable => Some("plugin_core"),
            Self::RequiredBy(_) => Some("plugin_required_by"),
            Self::RequiresDisabled(_) => Some("plugin_requires_disabled"),
            Self::InvalidState(_) => Some("plugin_invalid_state"),
            Self::NotInMaintenance => Some("plugin_not_in_maintenance"),
            Self::PurgeBlocked(blockers) => Some(
                blockers
                    .first()
                    .map_or("plugin_purge_blocked", PurgeBlocker::code),
            ),
            Self::PurgeUnsupported => Some("plugin_purge_unsupported"),
            Self::DependentsChanged(_) => Some("plugin_dependents_changed"),
            Self::RequirementsChanged(_) => Some("plugin_requirements_changed"),
            Self::DependentsNotPurged(_) => Some("plugin_dependents_not_purged"),
            Self::CascadeUnsupported => Some("plugin_cascade_unsupported"),
            Self::Refused { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl HasErrorCode for PluginsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Invalid(_) | Self::CascadeUnsupported => ErrorCode::ValidationFailed,
            Self::DependentsChanged(_)
            | Self::RequirementsChanged(_)
            | Self::DependentsNotPurged(_)
            | Self::NotRemovable
            | Self::CoreImmutable
            | Self::RequiredBy(_)
            | Self::RequiresDisabled(_)
            | Self::InvalidState(_)
            | Self::NotInMaintenance
            | Self::PurgeBlocked(_)
            | Self::PurgeUnsupported => ErrorCode::Conflict,
            Self::Refused { code, .. } => refusal_code(code),
            Self::PurgeFailed | Self::Internal => ErrorCode::Internal,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}

/// The error code (HTTP status) of a refusal reason: 409 by default, 422 for invalid content,
/// 413 for an archive over the cap. `fetch_failed` is a bad gateway (502) in the plan;
/// `ErrorCode` has no 502, so it is answered as `service_unavailable` (503) until the platform
/// table gains one.
#[must_use]
pub fn refusal_code(code: &str) -> ErrorCode {
    match code {
        "index_invalid"
        | "manifest_invalid"
        | "content_invalid"
        | "content_too_large"
        | "content_unsafe_path"
        | "harness_kind_tier"
        | "harness_secret_literal"
        | "harness_duplicate_id"
        | "harness_command_not_allowed" => ErrorCode::ValidationFailed,
        "archive_too_large" | "data_too_large" => ErrorCode::PayloadTooLarge,
        "fetch_failed" | "tool_missing" | "validator_unavailable" => ErrorCode::ServiceUnavailable,
        _ => ErrorCode::Conflict,
    }
}
