//! [`ToolError`]: what a handler answers when the call failed.

use std::fmt;

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, HasErrorCode};

/// The `module_code` of an answer about a plugin that is not there: not enabled or not installed.
pub const PLUGIN_UNAVAILABLE: &str = "plugin_unavailable";

/// A failed call: a problem code, a message the model can read, and an optional hint.
///
/// `retryable` is derived from the code. Errors that map to a 5xx status never carry the text of
/// the error they come from (ADR-0004: no internal detail).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolError {
    /// The stable code (ADR-0004).
    pub code: ErrorCode,
    /// What went wrong.
    pub message: String,
    /// What to do about it, when there is something to do.
    pub hint: Option<String>,
}

impl ToolError {
    /// An error with no hint.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
        }
    }

    /// Adds a hint.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Whether trying again can succeed: `rate_limited`, `service_unavailable` and
    /// `idempotency_in_progress`.
    #[must_use]
    pub const fn retryable(&self) -> bool {
        matches!(
            self.code,
            ErrorCode::RateLimited
                | ErrorCode::ServiceUnavailable
                | ErrorCode::IdempotencyInProgress
        )
    }

    /// The error with a fixed message when its code is server-side (status 500 or above), so
    /// that no internal detail reaches a caller (ADR-0004). Other errors are unchanged.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        if self.code.status() >= 500 {
            self.message = Self::fixed_message(self.code).to_owned();
        }
        self
    }

    /// The fixed message of a server-side code.
    const fn fixed_message(code: ErrorCode) -> &'static str {
        match code {
            ErrorCode::ServiceUnavailable => "a dependency is unavailable; try again shortly",
            _ => "internal error",
        }
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ToolError {}

impl<E: HasErrorCode + fmt::Display> From<E> for ToolError {
    fn from(error: E) -> Self {
        Self {
            code: error.error_code(),
            message: error.to_string(),
            hint: None,
        }
        .sanitized()
    }
}
