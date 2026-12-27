//! [`IdentityError`] and the reasons a sign-in is refused (plan D7, section 5).
//!
//! Messages never contain emails, names, tokens, hashes, configuration values or the client
//! secret; they name the kind of failure.

use wrapt_authz::AuthzError;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::DbError;

/// Why a sign-in is refused (a `forbidden` error). The text is safe to show on the sign-in page.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// Google did not verify the email address.
    #[error("the email address is not verified")]
    EmailNotVerified,
    /// The account is not in an accepted Workspace domain (guests need an invite).
    #[error("the account is not in an accepted Workspace domain")]
    WrongDomain,
    /// The user is suspended.
    #[error("the account is suspended")]
    Suspended,
    /// The user is deactivated.
    #[error("the account is deactivated")]
    Deactivated,
    /// The email belongs to the platform's own user.
    #[error("this account cannot sign in")]
    SystemUser,
    /// The email already belongs to another Google account.
    #[error("the email address belongs to another Google account")]
    SubjectMismatch,
    /// The provider is not trusted to vouch for an email address and the account it names is not
    /// linked to this provider's subject (OS6b). The page is generic: nothing about the account is
    /// revealed.
    #[error("this sign-in is not linked to an account")]
    NotLinked,
    /// No user and no invite: sign-in is by invitation only (ADR-0109).
    #[error("this account has not been invited")]
    NotInvited,
    /// The instance does not let this person sign themselves up (mode `closed`, or the approval
    /// queue is full). Not an invite refusal: the server renders its own page (OS6d).
    #[error("sign-up is closed")]
    SignupClosed,
    /// The person's request to join waits for an admin's approval (OS6d).
    #[error("your request is waiting for approval")]
    SignupPending,
    /// The invite link names no invite.
    #[error("the invite is not valid")]
    InviteInvalid,
    /// The invite expired.
    #[error("the invite expired")]
    InviteExpired,
    /// The invite was already used.
    #[error("the invite was already used")]
    InviteUsed,
    /// The invite was revoked or replaced.
    #[error("the invite was revoked")]
    InviteRevoked,
    /// The Google account is not the one the invite is for (or lacks the Workspace domain the
    /// role needs). Carries the invited address so the page can name the account to use; the
    /// text never does.
    #[error("this is not the account the invite is for")]
    WrongAccount {
        /// The address the invite is bound to.
        invited_email: String,
    },
}

impl Refusal {
    /// The stable code of this refusal (the `reason` of the sign-in refusal pages).
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::EmailNotVerified => "email_not_verified",
            Self::WrongDomain => "wrong_domain",
            Self::Suspended => "suspended",
            Self::Deactivated => "deactivated",
            Self::SystemUser => "system_user",
            Self::SubjectMismatch => "subject_mismatch",
            Self::NotLinked => "not_linked",
            Self::NotInvited => "not_invited",
            Self::SignupClosed => "signup_closed",
            Self::SignupPending => "signup_pending",
            Self::InviteInvalid => "invite_invalid",
            Self::InviteExpired => "invite_expired",
            Self::InviteUsed => "invite_used",
            Self::InviteRevoked => "invite_revoked",
            Self::WrongAccount { .. } => "wrong_account",
        }
    }

    /// Whether this is one of the six invite-family refusals, which the callback turns into a
    /// redirect to the SPA's `/login/refused` page.
    #[must_use]
    pub const fn is_invite_family(&self) -> bool {
        matches!(
            self,
            Self::NotInvited
                | Self::InviteInvalid
                | Self::InviteExpired
                | Self::InviteUsed
                | Self::InviteRevoked
                | Self::WrongAccount { .. }
        )
    }
}

impl Refusal {
    /// Whether this is one of the two sign-up refusals (OS6d), which the callback renders as a
    /// server page instead of redirecting to the SPA.
    #[must_use]
    pub const fn is_signup(&self) -> bool {
        matches!(self, Self::SignupClosed | Self::SignupPending)
    }
}

/// What an identity call fails with. Every variant maps to an [`ErrorCode`] through
/// [`HasErrorCode`]:
///
/// | Variant | Code |
/// |---|---|
/// | [`Db`](IdentityError::Db) | the database error's own code |
/// | [`Authz`](IdentityError::Authz) | the authorization error's own code |
/// | [`Unauthenticated`](IdentityError::Unauthenticated) | `unauthenticated` |
/// | [`SignInRefused`](IdentityError::SignInRefused) | `forbidden` |
/// | [`OnboardingRequired`](IdentityError::OnboardingRequired) | `onboarding_required` |
/// | [`Forbidden`](IdentityError::Forbidden) | `forbidden` |
/// | [`NotFound`](IdentityError::NotFound) | `not_found` |
/// | [`Invalid`](IdentityError::Invalid) | `validation_failed` |
/// | [`Password`](IdentityError::Password) | `not_found`, `validation_failed` or `rate_limited` |
/// | [`Passkey`](IdentityError::Passkey) | `not_found`, `conflict`, `validation_failed` or `rate_limited` |
/// | [`Conflict`](IdentityError::Conflict) | `conflict` |
/// | [`AccountRequired`](IdentityError::AccountRequired) | `account_required` |
/// | [`GrantRevoked`](IdentityError::GrantRevoked) | `conflict` (the internal sandbox route answers `410 grant_revoked`) |
/// | [`ServiceUnavailable`](IdentityError::ServiceUnavailable) | `service_unavailable` |
/// | [`FixturesRefused`](IdentityError::FixturesRefused), [`InsecureOrigin`](IdentityError::InsecureOrigin), [`Config`](IdentityError::Config), [`Internal`](IdentityError::Internal) | `internal` |
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// A database failure.
    #[error(transparent)]
    Db(#[from] DbError),
    /// An authorization check failed.
    #[error(transparent)]
    Authz(#[from] AuthzError),
    /// The credential is missing, expired or revoked.
    #[error("unauthenticated")]
    Unauthenticated,
    /// The sign-in was refused.
    #[error("sign-in refused: {0}")]
    SignInRefused(Refusal),
    /// The user has not finished the first-run checklist, so no credential is issued to them
    /// (ADR-0109 §4).
    #[error("onboarding is not finished")]
    OnboardingRequired,
    /// The request is refused, for example by the CSRF check. The reason is logged, not returned.
    #[error("forbidden: {0}")]
    Forbidden(&'static str),
    /// No such user, group or grant.
    #[error("not found")]
    NotFound,
    /// The input is not acceptable.
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    /// A password operation was refused for a reason the caller may be told (OS6a).
    #[error(transparent)]
    Password(#[from] crate::password::PasswordError),
    /// A passkey operation was refused for a reason the caller may be told (OS6h).
    #[error(transparent)]
    Passkey(#[from] crate::passkey::PasskeyError),
    /// The instance is in local mode (the owner has no account yet), so nobody may be added: the
    /// owner creates the account first (OV1b D8).
    #[error("create the owner's account first")]
    AccountRequired,
    /// The change conflicts with the current state.
    #[error("conflict: {0}")]
    Conflict(&'static str),
    /// The agent grant is revoked, expired or from an earlier agent epoch.
    #[error("the agent grant is revoked, expired or stale")]
    GrantRevoked,
    /// A dependency (such as Google) is unavailable.
    #[error("service unavailable: {0}")]
    ServiceUnavailable(&'static str),
    /// Fixture people were asked for outside the `development` and `test` environments.
    #[error("fixtures can only be loaded in the development or test environment")]
    FixturesRefused,
    /// The public origin is `http` outside local development (D6).
    #[error(
        "the public origin must be https, except http://localhost in the development environment"
    )]
    InsecureOrigin,
    /// The configuration is not valid. Names fields, never values.
    #[error("the identity configuration is not valid: {0}")]
    Config(String),
    /// An unexpected failure.
    #[error("internal error: {0}")]
    Internal(&'static str),
}

impl HasErrorCode for IdentityError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Db(e) => e.error_code(),
            Self::Authz(e) => e.error_code(),
            Self::Unauthenticated => ErrorCode::Unauthenticated,
            Self::SignInRefused(_) | Self::Forbidden(_) => ErrorCode::Forbidden,
            Self::OnboardingRequired => ErrorCode::OnboardingRequired,
            Self::NotFound => ErrorCode::NotFound,
            Self::Invalid(_) => ErrorCode::ValidationFailed,
            Self::Password(e) => e.error_code(),
            Self::Passkey(e) => e.error_code(),
            Self::Conflict(_) | Self::GrantRevoked => ErrorCode::Conflict,
            Self::AccountRequired => ErrorCode::AccountRequired,
            Self::ServiceUnavailable(_) => ErrorCode::ServiceUnavailable,
            Self::FixturesRefused | Self::InsecureOrigin | Self::Config(_) | Self::Internal(_) => {
                ErrorCode::Internal
            }
        }
    }
}

impl From<sqlx::Error> for IdentityError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(DbError::from_sqlx(error))
    }
}

impl IdentityError {
    /// Whether this is a unique-constraint violation (another transaction won a race).
    pub(crate) fn is_unique_violation(&self) -> bool {
        matches!(self, Self::Db(DbError::Conflict { .. }))
    }
}
