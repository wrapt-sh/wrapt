//! Mapping of the failures of the layers below onto [`FilesError`]. Causes are logged here (ids
//! and error kinds only: never a filename, a key or a URL) and never returned to the caller.

use std::fmt::Display;

use wrapt_authz::AuthzError;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_files_api::FilesError;

use crate::store::StoreError;

/// A database, graph or events failure: an outage is `Unavailable` (503), anything else
/// `Internal` (500).
pub(crate) fn internal<E: HasErrorCode + Display>(error: &E) -> FilesError {
    if error.error_code() == ErrorCode::ServiceUnavailable {
        tracing::warn!(error = %error, "files: a dependency is unavailable");
        FilesError::Unavailable
    } else {
        tracing::error!(error = %error, "files: unexpected failure");
        FilesError::Internal
    }
}

/// A store failure the caller cannot fix: `Unavailable` (503).
pub(crate) fn store(error: &StoreError) -> FilesError {
    tracing::warn!(error = %error, "files: the store failed");
    FilesError::Unavailable
}

/// An authorization failure.
pub(crate) fn authz(error: AuthzError) -> FilesError {
    match error {
        AuthzError::NotFound => FilesError::NotFound,
        AuthzError::Forbidden(_) | AuthzError::StepUpRequired => FilesError::Forbidden,
        AuthzError::InvalidIdentifier => {
            tracing::error!("files: invalid identifier in an authorization check");
            FilesError::Internal
        }
    }
}

/// An sqlx failure inside a statement.
pub(crate) fn sql(error: sqlx::Error) -> FilesError {
    internal(&wrapt_db::DbError::from_sqlx(error))
}
