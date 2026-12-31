//! Errors carry fields, rules and stable codes, never message content.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use wrapt_core::error::{ErrorCode, HasErrorCode};
use wrapt_core::wire::Code;

/// A validation, authorization, availability or delivery failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailError {
    /// An input violated a field's rule. Neither member contains the input value.
    #[error("invalid {field}: {rule}")]
    Invalid {
        /// The invalid field's name.
        #[serde(deserialize_with = "wrapt_core::wire::code")]
        field: Code,
        /// The rule it violated.
        #[serde(deserialize_with = "wrapt_core::wire::code")]
        rule: Code,
    },
    /// A key already belongs to different content or the other delivery mode.
    #[error("idempotency key reused")]
    IdempotencyKeyReused,
    /// Delivery failed temporarily; the caller can retry with backoff.
    #[error("transient delivery failure: {code}")]
    Transient {
        /// A stable delivery code from [`crate::codes`].
        #[serde(deserialize_with = "wrapt_core::wire::code")]
        code: Code,
    },
    /// Another attempt holds the message's live lease; snooze before retrying.
    #[error("delivery in flight")]
    InFlight {
        /// Time remaining on the live lease.
        retry_after: Duration,
    },
    /// Delivery failed permanently, in this call or an earlier one.
    #[error("delivery rejected: {code}")]
    Rejected {
        /// A stable delivery code from [`crate::codes`].
        #[serde(deserialize_with = "wrapt_core::wire::code")]
        code: Code,
    },
    /// The actor cannot call the mail service directly.
    #[error("email forbidden")]
    Forbidden,
    /// The message record does not exist.
    #[error("email not found")]
    NotFound,
    /// Mail is disabled by configuration.
    #[error("mail disabled")]
    Disabled,
    /// The named dependency is unavailable; the static name contains no error text.
    #[error("email dependency unavailable: {0}")]
    Unavailable(#[serde(deserialize_with = "wrapt_core::wire::code")] Code),
}

impl HasErrorCode for EmailError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Invalid { .. } | Self::Rejected { .. } => ErrorCode::ValidationFailed,
            Self::IdempotencyKeyReused => ErrorCode::IdempotencyKeyReused,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::NotFound => ErrorCode::NotFound,
            Self::Transient { .. }
            | Self::InFlight { .. }
            | Self::Disabled
            | Self::Unavailable(_) => ErrorCode::ServiceUnavailable,
        }
    }
}

/// A template input violated a rule; the rejected value is never included.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// An invalid field and its rule.
    #[error("invalid {field}: {rule}")]
    Invalid {
        /// The invalid field's name.
        field: &'static str,
        /// The rule it violated.
        rule: &'static str,
    },
}

impl HasErrorCode for TemplateError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::ValidationFailed
    }
}
