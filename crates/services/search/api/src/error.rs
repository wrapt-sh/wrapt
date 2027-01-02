//! The errors of the contract.

use serde::{Deserialize, Serialize};
use wrapt_core::remote::Lost;
use wrapt_core::{ErrorCode, HasErrorCode};

/// Why a [`SearchProvider`](crate::SearchProvider) could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderError {
    /// A transient failure (database timeout, restart): the caller may try again.
    #[error("retryable: {0}")]
    Retryable(String),
    /// A failure a retry cannot fix.
    #[error("permanent: {0}")]
    Permanent(String),
    /// The program that has the documents is not running now (a plugin that is off or starting):
    /// the records wait until it is back, and no attempt is counted.
    #[error("away: {0}")]
    Away(String),
}

/// The documents are in another program, which gave no answer.
impl From<Lost> for ProviderError {
    fn from(lost: Lost) -> Self {
        match &lost {
            Lost::NotReached(_) => Self::Away(lost.to_string()),
            Lost::NoAnswer(_) => Self::Retryable(lost.to_string()),
            Lost::Refused { .. } => Self::Permanent(lost.to_string()),
        }
    }
}

/// Why a query failed. Messages name parameters and rules, never content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchError {
    /// The request is invalid; `pointer` is the JSON pointer of the offending parameter.
    #[error("invalid query at {pointer}: {reason}")]
    InvalidQuery {
        /// The parameter, e.g. `/q`.
        pointer: String,
        /// The rule it broke.
        reason: String,
    },
    /// A cursor was reused with a different query.
    #[error("the cursor belongs to a different query")]
    CursorMismatch,
    /// The caller may not search (a scoped token without `search:read`).
    #[error("forbidden: {0}")]
    Forbidden(String),
    /// The `project` is unknown or not reachable by the caller (never told apart, ADR-0112).
    #[error("project not found")]
    ProjectNotFound,
    /// The query ran over its time budget.
    #[error("search is unavailable")]
    Unavailable,
    /// A database or internal failure.
    #[error("internal error: {0}")]
    Internal(String),
}

impl SearchError {
    /// An `invalid_query` error for `pointer`.
    #[must_use]
    pub fn invalid(pointer: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::InvalidQuery {
            pointer: pointer.into(),
            reason: reason.into(),
        }
    }
}

impl From<Lost> for SearchError {
    fn from(lost: Lost) -> Self {
        match lost {
            Lost::NotReached(_) | Lost::NoAnswer(_) => Self::Unavailable,
            Lost::Refused { message, .. } => Self::Forbidden(message),
        }
    }
}

impl HasErrorCode for SearchError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::InvalidQuery { .. } => ErrorCode::InvalidQuery,
            Self::CursorMismatch => ErrorCode::CursorMismatch,
            Self::Forbidden(_) => ErrorCode::Forbidden,
            Self::ProjectNotFound => ErrorCode::NotFound,
            Self::Unavailable => ErrorCode::ServiceUnavailable,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_follow_the_plan() {
        assert_eq!(
            SearchError::invalid("/q", "x").error_code(),
            ErrorCode::InvalidQuery
        );
        assert_eq!(
            SearchError::CursorMismatch.error_code(),
            ErrorCode::CursorMismatch
        );
        assert_eq!(
            SearchError::Forbidden("x".into()).error_code(),
            ErrorCode::Forbidden
        );
        assert_eq!(
            SearchError::ProjectNotFound.error_code(),
            ErrorCode::NotFound
        );
        assert_eq!(
            SearchError::Unavailable.error_code(),
            ErrorCode::ServiceUnavailable
        );
        assert_eq!(
            SearchError::Internal("x".into()).error_code(),
            ErrorCode::Internal
        );
    }
}
