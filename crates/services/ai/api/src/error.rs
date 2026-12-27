//! Content-free errors and the retry decisions jobs and workflow steps consume (plan D8).

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use wrapt_core::principal::DataClass;

use crate::AiCallId;

/// How a caller should schedule another attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Snooze for this duration without consuming an attempt.
    After(Duration),
    /// Retry using the caller's normal backoff and attempt budget.
    Backoff,
    /// The failure is permanent for this input or configuration.
    Never,
}

/// A model call failure. Display and Debug contain no dynamic diagnostic text.
/// Schema diagnostics must contain paths and keywords only, never rejected values.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum AiError {
    /// The provider refused the request; partial output is discarded.
    #[error("AI request refused")]
    Refused {
        /// Optional provider refusal category, excluded from Display and Debug.
        category: Option<String>,
    },
    /// Output was incomplete and cannot be returned as success.
    #[error("AI response truncated")]
    Truncated {
        /// True for context-window exhaustion, which is never retried with a larger limit.
        context_window: bool,
    },
    /// Structured output failed schema validation or typed deserialization.
    #[error("AI response does not match the schema")]
    SchemaInvalid {
        /// Validator paths and keywords only; never input values or deserializer messages.
        errors: Vec<String>,
    },
    /// Provider or shared rate capacity is temporarily unavailable.
    #[error("AI rate limited")]
    RateLimited {
        /// The provider's delay, or the shared gate's remaining delay.
        retry_after: Duration,
    },
    /// Provider overload persisted after in-call retries.
    #[error("AI provider overloaded")]
    Overloaded {
        /// Delay before the caller should try again.
        retry_after: Duration,
    },
    /// The provider-console spend limit was reached; no local budget is kept.
    #[error("AI provider spend limit reached")]
    SpendLimit,
    /// The provider or a required dependency is unavailable.
    #[error("AI provider unavailable")]
    Unavailable,
    /// The call exceeded its deadline.
    #[error("AI request timed out")]
    Timeout,
    /// Input or request configuration was invalid; provider messages are discarded.
    #[error("invalid AI request")]
    InvalidRequest,
    /// Provider authentication or authorization failed.
    #[error("AI provider authentication failed")]
    Auth,
    /// An admin disabled the route.
    #[error("AI route disabled")]
    RouteDisabled,
    /// AI is disabled because no API key is configured.
    #[error("AI is not configured")]
    NotConfigured,
    /// The caller supplied a route not registered at startup.
    #[error("unknown AI route")]
    UnknownRoute,
    /// Input or tool output contains a class the route cannot send to the provider.
    #[error("AI data class not allowed")]
    ClassNotAllowed {
        /// The first disallowed restricted class.
        class: DataClass,
    },
    /// No selected provider satisfies the route's processing residency.
    #[error("AI residency requirement unavailable")]
    Residency,
    /// A batch item was already rerun; only its first collector received the output.
    #[error("AI batch item already collected")]
    AlreadyCollected {
        /// The original rerun's call record, without creating a new call.
        ai_call_id: AiCallId,
    },
    /// A rerunnable batch item has no caller-supplied durable original input.
    #[error("AI batch original input missing")]
    MissingOriginal,
    /// The caller or provider cancelled the request.
    #[error("AI request cancelled")]
    Cancelled,
    /// An internal failure; no internal details are exposed.
    #[error("internal AI error")]
    Internal,
}

impl AiError {
    /// The stable machine-readable code, independent of display text.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Refused { .. } => "refused",
            Self::Truncated { .. } => "truncated",
            Self::SchemaInvalid { .. } => "schema_invalid",
            Self::RateLimited { .. } => "rate_limited",
            Self::Overloaded { .. } => "overloaded",
            Self::SpendLimit => "spend_limit",
            Self::Unavailable => "unavailable",
            Self::Timeout => "timeout",
            Self::InvalidRequest => "invalid_request",
            Self::Auth => "auth",
            Self::RouteDisabled => "route_disabled",
            Self::NotConfigured => "not_configured",
            Self::UnknownRoute => "unknown_route",
            Self::ClassNotAllowed { .. } => "class_not_allowed",
            Self::Residency => "residency",
            Self::AlreadyCollected { .. } => "already_collected",
            Self::MissingOriginal => "missing_original",
            Self::Cancelled => "cancelled",
            Self::Internal => "internal",
        }
    }

    /// The exact scheduling policy of plan D8. Snoozes do not use caller attempts.
    #[must_use]
    pub const fn retry(&self) -> Retry {
        match self {
            Self::RateLimited { retry_after } | Self::Overloaded { retry_after } => {
                Retry::After(*retry_after)
            }
            Self::SpendLimit => Retry::After(Duration::from_secs(3_600)),
            Self::RouteDisabled => Retry::After(Duration::from_secs(300)),
            Self::Unavailable | Self::Timeout => Retry::Backoff,
            _ => Retry::Never,
        }
    }
}

impl fmt::Debug for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiError")
            .field("code", &self.code())
            .finish_non_exhaustive()
    }
}
