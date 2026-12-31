//! Stable service errors and their ADR-0004 codes. The closed `ErrorCode` set is not extended:
//! a domain failure travels as `ErrorCode` plus a `reason` (plan 3.2), a field failure as a
//! `FieldError` whose code is one of [`codes::ALL`].

use serde::{Deserialize, Serialize};
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

/// The closed field-level codes of `422 validation_failed` (plan 3.2).
pub mod codes {
    /// An address is not syntactically valid.
    pub const INVALID_RECIPIENT: &str = "invalid_recipient";
    /// More than 20 recipients, or none.
    pub const TOO_MANY_RECIPIENTS: &str = "too_many_recipients";
    /// CR or LF in a header value.
    pub const HEADER_INJECTION: &str = "header_injection";
    /// A subject over 200 characters, or empty.
    pub const SUBJECT_TOO_LONG: &str = "subject_too_long";
    /// A body over 100 KiB, or empty.
    pub const BODY_TOO_LARGE: &str = "body_too_large";
    /// The source kind or reference is not allowed for this caller.
    pub const SOURCE_FORBIDDEN: &str = "source_forbidden";
    /// Every code, in the order of the plan.
    pub const ALL: [&str; 6] = [
        INVALID_RECIPIENT,
        TOO_MANY_RECIPIENTS,
        HEADER_INJECTION,
        SUBJECT_TOO_LONG,
        BODY_TOO_LARGE,
        SOURCE_FORBIDDEN,
    ];
}

/// Failures of the Outreach service. Messages name rules, never content or addresses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutreachError {
    /// Missing, or not readable by the caller (a draft, a message, a source or a subject).
    #[error("not found")]
    NotFound,
    /// The caller may not do this.
    #[error("not allowed")]
    Forbidden,
    /// Only a signed-in person's session may send: a token, agent or service principal may not
    /// (`reason: principal_not_allowed`).
    #[error("only a signed-in person may send mail")]
    PrincipalNotAllowed,
    /// Field validation errors with JSON pointers and the codes of [`codes`].
    #[error("invalid input ({} problem(s))", .0.len())]
    Invalid(Vec<FieldError>),
    /// The connection lacks `gmail.send` (`409`, `reason: mail_not_enabled`).
    #[error("email is not enabled on the Google connection")]
    MailNotEnabled,
    /// The connection needs to be reconnected (`409`, `reason: reconnect_needed`).
    #[error("the Google connection needs to be reconnected")]
    ReconnectNeeded,
    /// The same key is still sending (`409`, `reason: in_flight`).
    #[error("the same send is still in flight")]
    InFlight,
    /// A key was reused with another payload (`422`, `reason: idempotency_key_reused`).
    #[error("the idempotency key was used for a different request")]
    IdempotencyKeyReused,
    /// A project rule refused the request: `project.required`, `project.module_disabled` or
    /// `project.archived` (ADR-0112 "Creating and listing"); carries the platform code.
    #[error("the project does not allow this: {0:?}")]
    Project(ErrorCode),
    /// The module kill switch is off (`503`, `reason: mail_disabled`).
    #[error("Mail is turned off.")]
    Disabled,
    /// The mail is written from a CRM person or company and the CRM plugin is not enabled
    /// (`503`, `reason: crm_unavailable`); nothing was written.
    #[error("the CRM is not enabled")]
    CrmUnavailable,
    /// A store or platform dependency failed.
    #[error("the Outreach store is unavailable")]
    Unavailable,
    /// The operation is not built yet (internal error; filled by later tasks of the lane).
    #[error("not implemented")]
    NotImplemented,
}

impl OutreachError {
    /// A single field problem.
    #[must_use]
    pub fn invalid(pointer: &str, code: &str, message: &str) -> Self {
        Self::Invalid(vec![FieldError::new(pointer, code, message)])
    }

    /// The domain `reason` extension of the problem body, `None` for the plain platform codes.
    #[must_use]
    pub const fn reason(&self) -> Option<&'static str> {
        match self {
            Self::PrincipalNotAllowed => Some("principal_not_allowed"),
            Self::MailNotEnabled => Some("mail_not_enabled"),
            Self::ReconnectNeeded => Some("reconnect_needed"),
            Self::InFlight => Some("in_flight"),
            Self::IdempotencyKeyReused => Some("idempotency_key_reused"),
            Self::Disabled => Some("mail_disabled"),
            Self::CrmUnavailable => Some("crm_unavailable"),
            _ => None,
        }
    }
}

impl HasErrorCode for OutreachError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden | Self::PrincipalNotAllowed => ErrorCode::Forbidden,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::MailNotEnabled | Self::ReconnectNeeded | Self::InFlight => ErrorCode::Conflict,
            Self::IdempotencyKeyReused => ErrorCode::IdempotencyKeyReused,
            Self::Project(code) => *code,
            Self::Disabled | Self::Unavailable | Self::CrmUnavailable => {
                ErrorCode::ServiceUnavailable
            }
            Self::NotImplemented => ErrorCode::Internal,
        }
    }
}
