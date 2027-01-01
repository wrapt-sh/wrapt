//! The failures of the Directory contract.

use serde::{Deserialize, Serialize};
use wrapt_core::ErrorCode;
use wrapt_core::remote::Lost;

/// Failures of the Directory's reads and writes. Messages name rules and kinds, never values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryError {
    /// The purge fence is set: the Directory refuses writes while its data is being purged.
    #[error("the directory is being purged")]
    Fenced,
    /// The entity or value does not exist.
    #[error("not found")]
    NotFound,
    /// The input breaks a rule (an unknown kind, an empty value, a project mismatch).
    #[error("invalid input: {0}")]
    Invalid(String),
    /// The caller may not do this (a merge needs an administrator who can read and write both
    /// rows).
    #[error("forbidden")]
    Forbidden,
    /// The state of the rows refuses the operation (a merge of a merged, erased or trashed
    /// entity, of two rows visible to different people, or of two projects). The text names the
    /// rule, never a value.
    #[error("refused: {0}")]
    Refused(String),
    /// The caller passed something that is not the platform's transaction.
    #[error("the transaction is not a platform transaction")]
    NotATransaction,
    /// The Directory is not enabled, or no handle was issued for the caller.
    #[error("the directory is not available")]
    Unavailable,
    /// The caller's transaction lost a serialization race or a deadlock (SQLSTATE `40001` or
    /// `40P01`), or met a change of the plugins that is under way (`55P03`). The caller rolls it back and may run the whole transaction again;
    /// nothing in it may be retried on its own. The text is the SQLSTATE.
    #[error("transient database conflict: {0}")]
    Transient(String),
    /// A database or platform failure; the text carries no personal data.
    #[error("internal error: {0}")]
    Internal(String),
}

/// The call went to another program and has no answer. Its carrier logs why.
impl From<Lost> for DirectoryError {
    fn from(lost: Lost) -> Self {
        match lost.code() {
            ErrorCode::Forbidden => Self::Forbidden,
            _ => Self::Unavailable,
        }
    }
}

impl DirectoryError {
    /// Whether running the caller's whole transaction again can succeed (a deadlock, a
    /// serialization failure or a lock that was not free).
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }

    /// Whether the error leaves the caller's transaction aborted or unusable: every error raised
    /// by a failed statement or by a scope that could not open. `Fenced`, `NotFound`, `Invalid`,
    /// `Forbidden` and `Refused` come from checks that leave the transaction usable.
    #[must_use]
    pub const fn aborts_transaction(&self) -> bool {
        matches!(
            self,
            Self::Transient(_) | Self::Internal(_) | Self::Unavailable | Self::NotATransaction
        )
    }
}

#[cfg(test)]
mod tests {
    use super::DirectoryError;

    #[test]
    fn every_variant_says_whether_it_is_transient_and_whether_it_aborts() {
        let cases = [
            (DirectoryError::Transient("40P01".into()), true, true),
            (DirectoryError::Internal("x".into()), false, true),
            (DirectoryError::Unavailable, false, true),
            (DirectoryError::NotATransaction, false, true),
            (DirectoryError::Fenced, false, false),
            (DirectoryError::NotFound, false, false),
            (DirectoryError::Invalid("x".into()), false, false),
            (DirectoryError::Forbidden, false, false),
            (DirectoryError::Refused("x".into()), false, false),
        ];
        for (error, transient, aborts) in cases {
            assert_eq!(error.is_transient(), transient, "{error}");
            assert_eq!(error.aborts_transaction(), aborts, "{error}");
        }
    }
}
