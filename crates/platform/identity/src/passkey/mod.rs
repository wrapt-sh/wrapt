//! Passkeys (OS6h, ADR-0120 section 3): WebAuthn registration and authentication on `webauthn-rs`.
//!
//! * [`rp`]: the relying party, taken from `identity.public_origin`, and the check that a browser can
//!   use that origin for WebAuthn at all.
//! * [`challenge`]: the single-use, five-minute ceremony state in the database.
//! * [`Passkeys`]: the service (registration, sign-in, step-up and management).
//!
//! Nothing here logs or records a challenge, a response, a public key or a credential id, and no
//! error carries one.

mod auth;
pub mod challenge;
mod manage;
pub mod rp;
mod service;

use wrapt_core::{ErrorCode, HasErrorCode};

pub use auth::AuthenticationStart;
pub use manage::PasskeyList;
pub use service::{MAX_PASSKEYS, NAME_MAX, PasskeyView, Passkeys, RegistrationStart};

/// A passkey operation refused for a reason the caller may be told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PasskeyError {
    /// The passkey method is off (the release flag, or no admin has enabled it): the routes do not
    /// exist.
    #[error("passkeys are not enabled")]
    Disabled,
    /// `identity.public_origin` is not an origin a browser can use for WebAuthn (not HTTPS and not
    /// `localhost`, or an IP address).
    #[error("passkeys need an https origin or localhost")]
    Unsupported,
    /// The ceremony failed. Every cause that says something about another person or the
    /// credential's history is this one: an expired, replayed, foreign or unknown challenge, a bad
    /// signature or attestation, a credential held by anyone else.
    #[error("the passkey could not be verified")]
    Failed,
    /// The response was made for another origin than the configured one. Stable and distinct from
    /// [`Failed`](Self::Failed): the person can fix it (use the right address).
    #[error("the response was made for another origin")]
    OriginMismatch,
    /// The name is empty after trimming, longer than 60 characters, or has control characters.
    #[error("the name is not valid")]
    InvalidName,
    /// The person already has the most passkeys they may have.
    #[error("the most passkeys are already registered")]
    LimitReached,
    /// The person has no passkey to confirm themselves with.
    #[error("no passkey is registered")]
    NoPasskey,
    /// Removing this passkey would leave the person with no usable way to sign in.
    #[error("this is the last way to sign in")]
    LastSignInMethod,
    /// Too many failed attempts: try again later.
    #[error("too many attempts; try again later")]
    Throttled {
        /// Seconds until the lock ends (at least 1).
        retry_after_secs: i64,
    },
}

impl PasskeyError {
    /// The stable code of the refusal, for a problem body and an audit row.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Disabled => "passkeys_disabled",
            Self::Unsupported => "passkey_origin_unsupported",
            Self::Failed => "passkey_failed",
            Self::OriginMismatch => "origin_mismatch",
            Self::InvalidName => "invalid_name",
            Self::LimitReached => "passkey_limit",
            Self::NoPasskey => "no_passkey",
            Self::LastSignInMethod => "last_sign_in_method",
            Self::Throttled { .. } => "throttled",
        }
    }
}

impl HasErrorCode for PasskeyError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Disabled => ErrorCode::NotFound,
            Self::Unsupported | Self::LimitReached | Self::NoPasskey | Self::LastSignInMethod => {
                ErrorCode::Conflict
            }
            Self::Failed | Self::OriginMismatch | Self::InvalidName => ErrorCode::ValidationFailed,
            Self::Throttled { .. } => ErrorCode::RateLimited,
        }
    }
}
