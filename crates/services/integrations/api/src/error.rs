//! Errors of the integrations service, mapped to ADR-0004 codes (D13). [`IntegrationsError::code`]
//! is the stable, module-specific code the HTTP layer puts in the problem's `code` extension.

use std::fmt;

use serde::{Deserialize, Serialize};
use wrapt_core::remote::Lost;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode};

/// What an [`IntegrationsService`](crate::IntegrationsService) call can fail with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IntegrationsError {
    /// No provider with that id is installed (422 `unknown_provider`).
    UnknownProvider,
    /// The `config` does not match the provider's schema (422 `invalid_config`).
    InvalidConfig(Vec<FieldError>),
    /// A required secret is missing (422 `missing_secret`); the text names it.
    MissingSecret(String),
    /// The provider has no connector for that scope kind (422 `unsupported_scope`).
    UnsupportedScope,
    /// No encryption key is configured, so secrets cannot be stored (409
    /// `integrations_key_missing`).
    KeyMissing,
    /// The provider refused the credentials or the account (422 `provider_rejected`); the text is
    /// safe to show.
    ProviderRejected(String),
    /// The provider could not be reached or is in a cool-down (503 `provider_unavailable`).
    ProviderUnavailable,
    /// No such connection, or the caller may not see it (404 `not_found`).
    NotFound,
    /// The caller can see the resource but may not do this (403 `forbidden`).
    Forbidden,
    /// The provider has no client configured on this server (409 `provider_not_configured`).
    ProviderNotConfigured,
    /// The provider connects through its OAuth consent screen, not with secrets (422
    /// `oauth_required`).
    OauthRequired,
    /// The `return_to` of a connect is not on the allow-list (422 `return_to_invalid`).
    InvalidReturnTo,
    /// A connect asked for a feature the provider does not have (422 `unsupported_feature`).
    UnsupportedFeature,
    /// The service or a dependency is unavailable (503 `unavailable`).
    Unavailable,
    /// An unexpected failure; the cause is logged, never returned (500 `internal`).
    Internal,
}

/// The call went to another program and has no answer. Its carrier logs why.
impl From<Lost> for IntegrationsError {
    fn from(lost: Lost) -> Self {
        match lost.code() {
            ErrorCode::Forbidden => Self::Forbidden,
            _ => Self::Unavailable,
        }
    }
}

impl IntegrationsError {
    /// The stable code of this error, as documented in the status API.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnknownProvider => "unknown_provider",
            Self::InvalidConfig(_) => "invalid_config",
            Self::MissingSecret(_) => "missing_secret",
            Self::UnsupportedScope => "unsupported_scope",
            Self::KeyMissing => "integrations_key_missing",
            Self::ProviderRejected(_) => "provider_rejected",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::ProviderNotConfigured => "provider_not_configured",
            Self::OauthRequired => "oauth_required",
            Self::InvalidReturnTo => "return_to_invalid",
            Self::UnsupportedFeature => "unsupported_feature",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for IntegrationsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProvider => f.write_str("unknown provider"),
            Self::InvalidConfig(errors) => {
                write!(f, "invalid configuration ({} problem(s))", errors.len())
            }
            Self::MissingSecret(name) => write!(f, "missing secret `{name}`"),
            Self::UnsupportedScope => f.write_str("the provider does not support that scope"),
            Self::KeyMissing => f.write_str("no encryption key is configured"),
            Self::ProviderRejected(why) => write!(f, "the provider refused the connection: {why}"),
            Self::ProviderUnavailable => f.write_str("the provider is unavailable"),
            Self::NotFound => f.write_str("connection not found"),
            Self::Forbidden => f.write_str("not allowed to do this with the connection"),
            Self::ProviderNotConfigured => {
                f.write_str("the provider is not configured on this server")
            }
            Self::OauthRequired => {
                f.write_str("this provider connects through its OAuth consent screen")
            }
            Self::InvalidReturnTo => f.write_str("return_to is not an allowed screen"),
            Self::UnsupportedFeature => f.write_str("the provider has no such feature"),
            Self::Unavailable => f.write_str("the integrations service is unavailable"),
            Self::Internal => f.write_str("internal error"),
        }
    }
}

impl std::error::Error for IntegrationsError {}

impl HasErrorCode for IntegrationsError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::UnknownProvider
            | Self::InvalidConfig(_)
            | Self::MissingSecret(_)
            | Self::UnsupportedScope
            | Self::OauthRequired
            | Self::InvalidReturnTo
            | Self::UnsupportedFeature
            | Self::ProviderRejected(_) => ErrorCode::ValidationFailed,
            Self::KeyMissing | Self::ProviderNotConfigured => ErrorCode::Conflict,
            Self::ProviderUnavailable | Self::Unavailable => ErrorCode::ServiceUnavailable,
            Self::NotFound => ErrorCode::NotFound,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Internal => ErrorCode::Internal,
        }
    }
}
