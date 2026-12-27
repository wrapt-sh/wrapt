//! Const route declarations and pure validation (plan D3).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use wrapt_core::principal::DataClass;

use crate::{Effort, Model};

/// A prompt id and immutable version embedded by its owning crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct PromptRef {
    /// The frontmatter id, such as `tasks.summarize`.
    pub id: &'static str,
    /// The version in `v<N>.md.j2` and frontmatter.
    pub version: u32,
}

/// The expected output; JSON schemas are constructed during registration.
#[derive(Debug, Clone, Copy)]
pub enum Output {
    /// Plain text returned as a JSON string.
    Text,
    /// A JSON value validated against the full schema produced by this function.
    Json(fn() -> schemars::Schema),
}

/// The provider's supported ephemeral prefix-cache lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Ttl {
    /// Five minutes.
    #[serde(rename = "5m")]
    M5,
    /// One hour.
    #[serde(rename = "1h")]
    H1,
}

/// Where a request places its cache breakpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CachePolicy {
    /// No cache breakpoint.
    None,
    /// Cache the static system prefix and deterministic tool list, before volatile messages.
    StaticPrefix {
        /// How long the provider retains the prefix.
        ttl: Ttl,
    },
}

/// Provider-side fallback policy; batches omit fallback settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    /// Do not request a server-side fallback.
    None,
    /// Use the provider's default server-side fallback.
    ServerDefault,
}

/// Handling of `max_tokens`; context-window exhaustion always fails without a retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OnTruncated {
    /// Discard partial output and return an error.
    Fail,
    /// Make one fresh request with a larger output-token limit.
    RetryOnce {
        /// The larger limit, at most 128,000.
        max_tokens: u32,
    },
}

/// Required processing residency, checked against provider capabilities at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Residency {
    /// Use the configured default provider residency.
    Default,
    /// Only a provider offering EU processing may serve the route.
    EuOnly,
}

/// Traffic lane used for request concurrency and rate-limit reserves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    /// A waiting user; may wait for rate capacity within the route timeout.
    Interactive,
    /// Background workflow work; snoozes when rate capacity is unavailable.
    Pipeline,
    /// Bulk work; preserves the largest rate-capacity reserve for other lanes.
    Bulk,
}

/// One code-reviewed AI use case. Declare this as a const in the consumer's impl crate.
/// Runtime overrides may change model, effort or provider, or disable the route.
#[derive(Debug, Clone, Copy)]
pub struct RouteSpec {
    /// `<owner>.<name>`, with the settings-key grammar and at most 100 ASCII characters.
    pub id: &'static str,
    /// The immutable prompt to render.
    pub prompt: PromptRef,
    /// The requested model before runtime overrides.
    pub model: Model,
    /// Explicit inference effort.
    pub effort: Effort,
    /// Output-token limit, from 1 through 128,000.
    pub max_tokens: u32,
    /// Text or schema-validated JSON.
    pub output: Output,
    /// Static-prefix caching policy.
    pub cache: CachePolicy,
    /// Server-side fallback policy.
    pub fallback: Fallback,
    /// What to do when output reaches `max_tokens`.
    pub on_truncated: OnTruncated,
    /// Required processing residency.
    pub residency: Residency,
    /// Restricted classes permitted to reach the provider; secrets are never permitted.
    pub allowed_classes: &'static [DataClass],
    /// Concurrency and rate-limit lane.
    pub lane: Lane,
    /// Whether the route accepts Message Batches; forbidden on the interactive lane.
    pub batchable: bool,
    /// Total call timeout, from one second through one hour.
    pub timeout: Duration,
}

impl RouteSpec {
    /// Checks every provider-independent route rule without invoking the schema callback.
    /// The registry separately checks prompts and provider capabilities.
    ///
    /// # Errors
    /// All violated rules, in declaration order; messages contain field names and rules.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if !valid_route_id(self.id) {
            errors.push(
                "id must match [a-z][a-z0-9_]*(\\.[a-z][a-z0-9_]*)+ and be at most 100 characters"
                    .into(),
            );
        }
        let max = self.model.max_output_tokens();
        if !(1..=max).contains(&self.max_tokens) {
            errors.push("max_tokens must be between 1 and 128000".into());
        }
        if let OnTruncated::RetryOnce { max_tokens } = self.on_truncated
            && (max_tokens <= self.max_tokens || max_tokens > max)
        {
            errors.push("RetryOnce max_tokens must exceed max_tokens and be at most 128000".into());
        }
        if self.allowed_classes.contains(&DataClass::Secrets) {
            errors.push("allowed_classes must never include secrets".into());
        }
        if self.fallback == Fallback::ServerDefault && !self.model.supports_server_fallback() {
            errors.push("server fallback is unavailable on Haiku 5.5".into());
        }
        if !(Duration::from_secs(1)..=Duration::from_secs(3_600)).contains(&self.timeout) {
            errors.push("timeout must be between 1 second and 1 hour".into());
        }
        if self.batchable && self.lane == Lane::Interactive {
            errors.push("batchable is forbidden on the Interactive lane".into());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn valid_route_id(id: &str) -> bool {
    id.len() <= 100
        && id.contains('.')
        && id.split('.').all(|part| {
            let mut bytes = part.bytes();
            bytes.next().is_some_and(|b| b.is_ascii_lowercase())
                && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}
