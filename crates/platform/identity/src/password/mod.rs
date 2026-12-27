//! Password sign-in (OS6a, ADR-0120 section 3): the policy a new password must meet, argon2id
//! hashing with a bounded number of concurrent hashes, the sign-in throttle, and the
//! [`Passwords`] service that composes them into sign-in, step-up, set and change.

pub mod hash;
pub mod policy;
mod reset;
mod service;
pub mod throttle;

use wrapt_core::{ErrorCode, HasErrorCode};

pub(crate) use reset::ADMIN_TTL_SECS;
pub use reset::{IssuedReset, PasswordResetNotifier, RESET_PREFIX, ResetFailure, ResetNotice};
pub(crate) use service::lock_user;
pub use service::{
    ChangePassword, PasswordAttempt, PasswordStatus, Passwords, SessionRequest, SignInFailure,
    VerifiedPassword,
};

use policy::PolicyViolation;

/// A password operation refused for a reason the caller may be told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    /// Password sign-in is off (`[identity.password] enabled = false`): the routes do not exist.
    #[error("password sign-in is not enabled")]
    Disabled,
    /// The new password does not meet the policy.
    #[error("the new password does not meet the policy")]
    Policy(PolicyViolation),
    /// A password is set, so changing it needs the current one.
    #[error("the current password is required")]
    CurrentRequired,
    /// The current password is not the one that is set.
    #[error("the current password is not correct")]
    CurrentIncorrect,
    /// Too many failed attempts: try again later.
    #[error("too many attempts; try again later")]
    Throttled {
        /// Seconds until the lock ends (at least 1).
        retry_after_secs: i64,
    },
}

impl PasswordError {
    /// The field this refusal is about and its stable code, for a validation problem.
    #[must_use]
    pub const fn field(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Policy(v) => Some(("/new_password", v.code())),
            Self::CurrentRequired => Some(("/current_password", "required")),
            Self::CurrentIncorrect => Some(("/current_password", "incorrect")),
            Self::Disabled | Self::Throttled { .. } => None,
        }
    }
}

impl HasErrorCode for PasswordError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Disabled => ErrorCode::NotFound,
            Self::Policy(_) | Self::CurrentRequired | Self::CurrentIncorrect => {
                ErrorCode::ValidationFailed
            }
            Self::Throttled { .. } => ErrorCode::RateLimited,
        }
    }
}
