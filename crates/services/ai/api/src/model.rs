//! Supported model ids and explicit inference effort (plan D2).

use serde::{Deserialize, Serialize};

/// A reviewed model family and version; callers select it through a route.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
pub enum Model {
    /// The default model, Claude Opus 5.5.
    #[default]
    #[serde(rename = "claude-opus-5-5")]
    Opus5_5,
    /// Claude Sonnet 5.5.
    #[serde(rename = "claude-sonnet-5-5")]
    Sonnet5_5,
    /// Claude Haiku 5.5; server-side fallback is unavailable.
    #[serde(rename = "claude-haiku-5-5")]
    Haiku5_5,
}

impl Model {
    /// The exact provider model id.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Opus5_5 => "claude-opus-5-5",
            Self::Sonnet5_5 => "claude-sonnet-5-5",
            Self::Haiku5_5 => "claude-haiku-5-5",
        }
    }

    /// Whether the first-party API supports `fallbacks: "default"` for this model.
    /// Provider capability checks still apply at registration.
    #[must_use]
    pub const fn supports_server_fallback(self) -> bool {
        matches!(self, Self::Opus5_5 | Self::Sonnet5_5)
    }

    /// The maximum output-token limit accepted by a route for this model.
    #[must_use]
    pub const fn max_output_tokens(self) -> u32 {
        128_000
    }
}

/// Explicit effort sent in `output_config.effort`; provider defaults are never used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// Low effort.
    Low,
    /// Medium effort.
    Medium,
    /// High effort.
    High,
    /// Extra-high effort, encoded as `xhigh`.
    XHigh,
    /// Maximum effort.
    Max,
}

impl Effort {
    /// The provider wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}
