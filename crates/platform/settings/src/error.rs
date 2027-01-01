//! Service errors and their stable API error codes (KR11 D8).

use wrapt_core::{ErrorCode, FieldError, HasErrorCode};
use wrapt_db::DbError;

use crate::SettingView;

/// A settings authorization, validation, concurrency or infrastructure failure.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// The key is not registered in this process.
    #[error("not found")]
    NotFound,
    /// The caller expected an older or newer version of the locked row.
    #[error("version conflict: current version {}", .current.version)]
    VersionConflict {
        /// Exact current database view, for an authorized caller to merge against.
        current: Box<SettingView>,
    },
    /// The key is guarded: only its owning service writes it (ADR-0112).
    #[error("the setting `{0}` is guarded and cannot be changed through the settings API")]
    Guarded(String),
    /// A per-project override row cannot be written yet (ADR-0112 expand step).
    #[error("per-project setting overrides are not available yet")]
    ProjectOverridesUnavailable,
    /// The merged value failed decoding or validation; pointers start at `/value`.
    #[error("the setting value is invalid")]
    Validation(Vec<FieldError>),
    /// The caller is not an administrator or needs a recent sign-in.
    #[error(transparent)]
    Authz(#[from] wrapt_authz::AuthzError),
    /// The program of a plugin got no answer from Wrapt, which changes its settings.
    #[error("the setting cannot be changed now: {0}")]
    Away(String),
    /// A database read, write or transaction failure.
    #[error(transparent)]
    Db(#[from] DbError),
    /// Recording the mandatory audit entry failed.
    #[error(transparent)]
    Events(#[from] wrapt_events::EventsError),
}

impl HasErrorCode for SettingsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::VersionConflict { .. } => ErrorCode::VersionConflict,
            // The projects-flavoured code names an endpoint of the projects module; any other
            // guarded key (the mail delivery settings) answers a plain conflict.
            Self::Guarded(key) if key == "projects.isolation" => {
                ErrorCode::ProjectsIsolationGuarded
            }
            Self::Guarded(_) => ErrorCode::Conflict,
            Self::ProjectOverridesUnavailable => ErrorCode::Conflict,
            Self::Validation(_) => ErrorCode::ValidationFailed,
            Self::Away(_) => ErrorCode::ServiceUnavailable,
            Self::Authz(error) => error.error_code(),
            Self::Db(error) => error.error_code(),
            Self::Events(error) => error.error_code(),
        }
    }
}

impl From<sqlx::Error> for SettingsError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(DbError::from_sqlx(error))
    }
}
