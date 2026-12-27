//! Configuration supplied by the config layer; this crate never reads the environment.

use garde::Validate;
use serde::{Deserialize, Serialize};
use url::Url;
use wrapt_config::Secret;

/// The `[ai]` section. AI is disabled without a nonblank provider key.
#[derive(Debug, Default, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct AiConfig {
    /// First-party API settings, absent when AI is disabled.
    #[serde(default)]
    #[garde(dive)]
    pub anthropic: Option<AnthropicConfig>,
    /// Per-process concurrency permits, independent of the shared rate gate.
    #[serde(default)]
    #[garde(dive)]
    pub lanes: LaneConfig,
}

impl AiConfig {
    /// Whether a nonblank key is available. Empty development forwarding disables AI.
    #[must_use]
    pub fn anthropic_configured(&self) -> bool {
        self.anthropic
            .as_ref()
            .is_some_and(|a| !a.api_key.expose().trim().is_empty())
    }
}

fn default_base_url() -> String {
    "https://api.anthropic.com".into()
}
fn default_geo() -> String {
    "global".into()
}
fn empty_secret() -> Secret {
    Secret::new("")
}

/// First-party API configuration. The key redacts itself during debug and serialization.
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct AnthropicConfig {
    /// Injected by the config layer; never included in a body or diagnostic.
    #[serde(default = "empty_secret")]
    #[garde(dive)]
    pub api_key: Secret,
    /// HTTPS API root, with HTTP allowed only on explicit loopback hosts for tests.
    #[serde(default = "default_base_url")]
    #[garde(custom(valid_base_url))]
    pub base_url: String,
    /// Processing geography (`global` by default).
    #[serde(default = "default_geo")]
    #[garde(custom(valid_geo))]
    pub inference_geo: String,
}

fn valid_base_url(value: &str, _: &()) -> garde::Result {
    let valid = Url::parse(value).ok().is_some_and(|url| {
        let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https" || (url.scheme() == "http" && loopback))
    });
    if valid {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be HTTPS, or HTTP on loopback, without credentials, query or fragment",
        ))
    }
}

fn valid_geo(value: &str, _: &()) -> garde::Result {
    if matches!(value, "global" | "us") {
        Ok(())
    } else {
        Err(garde::Error::new("must be global or us"))
    }
}

const fn interactive() -> u16 {
    16
}
const fn pipeline() -> u16 {
    8
}
const fn bulk() -> u16 {
    4
}

/// Per-process concurrency for each traffic lane (1–256).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LaneConfig {
    /// Calls serving a waiting user (default 16).
    #[serde(default = "interactive")]
    #[garde(range(min = 1, max = 256))]
    pub interactive: u16,
    /// Background pipeline calls (default 8).
    #[serde(default = "pipeline")]
    #[garde(range(min = 1, max = 256))]
    pub pipeline: u16,
    /// Bulk calls (default 4).
    #[serde(default = "bulk")]
    #[garde(range(min = 1, max = 256))]
    pub bulk: u16,
}

impl Default for LaneConfig {
    fn default() -> Self {
        Self {
            interactive: interactive(),
            pipeline: pipeline(),
            bulk: bulk(),
        }
    }
}
