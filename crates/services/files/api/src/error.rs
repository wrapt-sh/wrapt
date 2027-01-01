//! Errors of the files service, mapped to existing ADR-0004 codes (plan D6).

use std::fmt;

use serde::{Deserialize, Serialize};
use wrapt_core::remote::Lost;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

use crate::media::TOOLCHAIN_UNAVAILABLE;

/// What a [`FilesService`](crate::FilesService) call can fail with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesError {
    /// No such file, upload or owner, or the caller may not see it (404).
    NotFound,
    /// The caller can see the resource but may not do this (403).
    Forbidden,
    /// The state forbids it: archived owner, legal hold, nothing uploaded yet, the staging
    /// object changed during completion (409). The text is for the problem's detail.
    Conflict(String),
    /// The input is invalid (422), with JSON pointers such as `/size`.
    Invalid(Vec<FieldError>),
    /// An ingest went over its byte limit or the size its source declared (413).
    TooLarge,
    /// An ingest ended with a different byte count than its source declared (422).
    SizeMismatch,
    /// An ingest body is not video or audio (415).
    UnsupportedMedia,
    /// No store is configured, or it is unreachable (503).
    Unavailable,
    /// An unexpected failure of the service itself (500); the cause is logged, never returned.
    Internal,
}

/// The call went to another program and has no answer. Its carrier logs why.
impl From<Lost> for FilesError {
    fn from(lost: Lost) -> Self {
        match lost.code() {
            ErrorCode::Forbidden => Self::Forbidden,
            _ => Self::Unavailable,
        }
    }
}

impl FilesError {
    /// The error of a packaging call when no ffmpeg toolchain is configured or reachable.
    ///
    /// It is a `Conflict` carrying [`TOOLCHAIN_UNAVAILABLE`], so that callers matching the
    /// other variants exhaustively keep compiling; test it with
    /// [`is_toolchain_unavailable`](Self::is_toolchain_unavailable) before the generic
    /// `Conflict` arm.
    #[must_use]
    pub fn toolchain_unavailable() -> Self {
        Self::Conflict(TOOLCHAIN_UNAVAILABLE.to_owned())
    }

    /// Whether this is the [`toolchain_unavailable`](Self::toolchain_unavailable) error.
    #[must_use]
    pub fn is_toolchain_unavailable(&self) -> bool {
        matches!(self, Self::Conflict(why) if why == TOOLCHAIN_UNAVAILABLE)
    }
}

impl fmt::Display for FilesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("file not found"),
            Self::Forbidden => f.write_str("not allowed to do this with the file"),
            Self::Conflict(why) => write!(f, "conflict: {why}"),
            Self::Invalid(errors) => write!(f, "invalid input ({} problem(s))", errors.len()),
            Self::TooLarge => f.write_str("the content is larger than allowed"),
            Self::SizeMismatch => f.write_str("the content size differs from the declared size"),
            Self::UnsupportedMedia => f.write_str("the content is not video or audio"),
            Self::Unavailable => f.write_str("the file store is unavailable"),
            Self::Internal => f.write_str("internal error"),
        }
    }
}

impl std::error::Error for FilesError {}

impl HasErrorCode for FilesError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::TooLarge => ErrorCode::PayloadTooLarge,
            Self::SizeMismatch => ErrorCode::ValidationFailed,
            Self::UnsupportedMedia => ErrorCode::UnsupportedMediaType,
            Self::Unavailable => ErrorCode::ServiceUnavailable,
            Self::Internal => ErrorCode::Internal,
        }
    }
}

/// Why an owner module's policy refused an attachment action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDenial {
    /// Hide the owner from the caller (404).
    NotFound,
    /// The caller may see the owner but not do this (403).
    Forbidden,
    /// The input breaks a module limit (422 `validation_failed`).
    Invalid {
        /// JSON pointer of the offending field, e.g. `/size`.
        pointer: String,
        /// A human-readable message.
        message: String,
    },
    /// Nobody can say now: the module's own program is starting or being updated (503).
    Unavailable,
}

/// The module is another program, which gave no answer. One that has no policy refuses every file.
impl From<Lost> for PolicyDenial {
    fn from(lost: Lost) -> Self {
        match lost {
            Lost::NotReached(_) | Lost::NoAnswer(_) => Self::Unavailable,
            Lost::Refused { .. } => Self::Forbidden,
        }
    }
}

impl fmt::Display for PolicyDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::Forbidden => f.write_str("forbidden"),
            Self::Invalid { pointer, message } => write!(f, "{pointer}: {message}"),
            Self::Unavailable => f.write_str("unavailable"),
        }
    }
}

impl std::error::Error for PolicyDenial {}

impl HasErrorCode for PolicyDenial {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Invalid { .. } => ErrorCode::ValidationFailed,
            Self::Unavailable => ErrorCode::ServiceUnavailable,
        }
    }
}

impl From<PolicyDenial> for FilesError {
    fn from(denial: PolicyDenial) -> Self {
        match denial {
            PolicyDenial::NotFound => Self::NotFound,
            PolicyDenial::Forbidden => Self::Forbidden,
            PolicyDenial::Unavailable => Self::Unavailable,
            PolicyDenial::Invalid { pointer, message } => {
                Self::Invalid(vec![FieldError::new(pointer, "policy", message)])
            }
        }
    }
}
