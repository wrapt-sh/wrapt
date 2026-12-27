//! The service's error (what `Privacy` methods return) and its conversions. Details are logged
//! where the conversion happens and never returned; the REST layer maps each variant to an
//! ADR-0004 problem.

use wrapt_authz::AuthzError;
use wrapt_privacy_api::PrivacyError;

/// What an admin-facing `Privacy` method fails with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrivacyAdminError {
    /// No such request, rule, hold or entity (404).
    #[error("not found")]
    NotFound,
    /// The caller is not an admin, or is an agent (403).
    #[error("forbidden")]
    Forbidden,
    /// The action needs a recent sign-in (403 `step_up_required`).
    #[error("recent authentication required")]
    StepUpRequired,
    /// A field is not acceptable (422); `pointer` is a JSON pointer such as `/identifiers/names`.
    #[error("invalid {pointer}: {message}")]
    Invalid {
        /// The offending field.
        pointer: String,
        /// What is wrong; never a value.
        message: String,
    },
    /// The state does not allow this (409).
    #[error("conflict: {0}")]
    Conflict(String),
    /// The retention rule is not enforced by the sweeper, so it takes no override (409
    /// `not_overridable`).
    #[error("the retention rule cannot be overridden")]
    NotOverridable,
    /// The access export is not assembled yet (409).
    #[error("the export is not ready")]
    ExportNotReady,
    /// The access export expired (410).
    #[error("the export has expired")]
    ExportExpired,
    /// A dependency (database, object store, jobs registry) is unavailable (503).
    #[error("the privacy service is unavailable")]
    Unavailable,
    /// A bug or an inconsistent stored row (500).
    #[error("internal error")]
    Internal,
}

impl PrivacyAdminError {
    /// An invalid-field error.
    #[must_use]
    pub fn invalid(pointer: &str, message: impl Into<String>) -> Self {
        Self::Invalid {
            pointer: pointer.to_owned(),
            message: message.into(),
        }
    }
}

impl From<AuthzError> for PrivacyAdminError {
    fn from(error: AuthzError) -> Self {
        match error {
            AuthzError::StepUpRequired => Self::StepUpRequired,
            AuthzError::NotFound => Self::NotFound,
            AuthzError::Forbidden(_) => Self::Forbidden,
            AuthzError::InvalidIdentifier => Self::Internal,
        }
    }
}

impl From<sqlx::Error> for PrivacyAdminError {
    fn from(error: sqlx::Error) -> Self {
        match error {
            sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) | sqlx::Error::PoolClosed => {
                tracing::warn!(%error, "privacy: database unavailable");
                Self::Unavailable
            }
            other => {
                tracing::error!(error = %other, "privacy: database error");
                Self::Internal
            }
        }
    }
}

impl From<wrapt_db::DbError> for PrivacyAdminError {
    fn from(error: wrapt_db::DbError) -> Self {
        match error {
            wrapt_db::DbError::NotFound => Self::NotFound,
            other => {
                tracing::warn!(error = %other, "privacy: database error");
                Self::Unavailable
            }
        }
    }
}

impl From<wrapt_events::EventsError> for PrivacyAdminError {
    fn from(error: wrapt_events::EventsError) -> Self {
        tracing::error!(%error, "privacy: events error");
        Self::Internal
    }
}

impl From<wrapt_jobs::JobsError> for PrivacyAdminError {
    fn from(error: wrapt_jobs::JobsError) -> Self {
        tracing::error!(%error, "privacy: jobs error");
        Self::Unavailable
    }
}

impl From<wrapt_graph::GraphError> for PrivacyAdminError {
    fn from(error: wrapt_graph::GraphError) -> Self {
        tracing::warn!(%error, "privacy: graph error");
        Self::Unavailable
    }
}

impl From<serde_json::Error> for PrivacyAdminError {
    fn from(error: serde_json::Error) -> Self {
        tracing::error!(%error, "privacy: stored json does not decode");
        Self::Internal
    }
}

impl From<crate::store::StoreError> for PrivacyAdminError {
    fn from(error: crate::store::StoreError) -> Self {
        tracing::warn!(%error, "privacy: object store error");
        Self::Unavailable
    }
}

impl From<PrivacyAdminError> for PrivacyError {
    fn from(error: PrivacyAdminError) -> Self {
        match error {
            PrivacyAdminError::Forbidden | PrivacyAdminError::StepUpRequired => Self::Forbidden,
            PrivacyAdminError::Invalid { message, .. } => Self::Invalid(message),
            PrivacyAdminError::Internal => Self::Invalid("internal error".to_owned()),
            _ => Self::Unavailable("privacy service unavailable".to_owned()),
        }
    }
}

/// Shorthand for results inside the crate.
pub type AdminResult<T> = Result<T, PrivacyAdminError>;
