//! Content-free service failures, including the gateway's domain problem codes.
use wrapt_core::{ErrorCode, HasErrorCode};

/// A console service problem. Details contain rules and states, never credentials.
#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
pub struct ConsoleError {
    code: &'static str,
    status: u16,
    detail: String,
}

impl ConsoleError {
    /// Stable domain problem code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
    /// HTTP status corresponding to this problem.
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }
    pub(crate) fn new(status: u16, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            status,
            detail: detail.into(),
        }
    }
    pub(crate) fn forbidden() -> Self {
        Self::new(403, "forbidden", "Console access is forbidden.")
    }
    pub(crate) fn not_found() -> Self {
        Self::new(404, "not_found", "The thread or sandbox was not found.")
    }
    pub(crate) fn config(detail: &'static str) -> Self {
        Self::new(503, "console_unavailable", detail)
    }
    pub(crate) fn invalid(detail: &'static str) -> Self {
        Self::new(400, "malformed_request", detail)
    }
    pub(crate) fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "console operation failed");
        Self::new(500, "internal", "The console operation failed.")
    }
    pub(crate) fn conflict() -> Self {
        Self::new(
            409,
            "recording_conflict",
            "Recording metadata or stored evidence conflicts with this request.",
        )
    }
    pub(crate) fn storage() -> Self {
        Self::new(
            503,
            "storage_unavailable",
            "Recording storage is unavailable.",
        )
    }
}
impl From<wrapt_db::DbError> for ConsoleError {
    fn from(e: wrapt_db::DbError) -> Self {
        match e.error_code() {
            ErrorCode::ServiceUnavailable => {
                Self::new(503, "service_unavailable", "The database is unavailable.")
            }
            ErrorCode::NotFound => Self::not_found(),
            ErrorCode::Conflict => {
                Self::new(409, "conflict", "The request conflicts with stored state.")
            }
            _ => Self::internal(e),
        }
    }
}
impl From<sqlx::Error> for ConsoleError {
    fn from(e: sqlx::Error) -> Self {
        // DbError's Display is redacted; sqlx's original message can contain row values.
        Self::from(wrapt_db::DbError::from(e))
    }
}
impl From<wrapt_identity::IdentityError> for ConsoleError {
    fn from(e: wrapt_identity::IdentityError) -> Self {
        match e.error_code() {
            ErrorCode::NotFound => Self::not_found(),
            ErrorCode::Forbidden => Self::forbidden(),
            ErrorCode::ServiceUnavailable => {
                Self::new(503, "service_unavailable", "Identity is unavailable.")
            }
            _ => Self::internal(e),
        }
    }
}
impl From<wrapt_identity::TicketError> for ConsoleError {
    fn from(e: wrapt_identity::TicketError) -> Self {
        match e {
            wrapt_identity::TicketError::Unavailable => Self::new(
                503,
                "tickets_unavailable",
                "Gateway tickets are unavailable.",
            ),
            _ => Self::internal(e),
        }
    }
}
impl From<wrapt_console_api::ConsoleAccessError> for ConsoleError {
    fn from(_: wrapt_console_api::ConsoleAccessError) -> Self {
        Self::new(503, "service_unavailable", "Thread access is unavailable.")
    }
}
impl From<crate::StoreError> for ConsoleError {
    fn from(_: crate::StoreError) -> Self {
        Self::storage()
    }
}
