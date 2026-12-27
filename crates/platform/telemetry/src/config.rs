//! Telemetry settings and errors.

use serde::{Deserialize, Serialize};

/// Output format for logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Human-readable compact single-line text (development).
    #[default]
    Pretty,
    /// One JSON object per line (production).
    Json,
}

/// The `[telemetry]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetryConfig {
    /// Static `service` field on every JSON line.
    pub service_name: String,
    /// Static `env` field on every JSON line.
    pub environment: String,
    /// Static `version` field on every JSON line.
    pub version: String,
    /// `pretty` (default) or `json`.
    pub log_format: LogFormat,
    /// `tracing` filter directives, for example `info,wrapt_core=debug`.
    pub log_filter: String,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            service_name: "harness".to_owned(),
            environment: "development".to_owned(),
            version: "unknown".to_owned(),
            log_format: LogFormat::default(),
            log_filter: "info".to_owned(),
        }
    }
}

/// Telemetry setup failure.
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// `log_filter` is not a valid filter.
    #[error("invalid log filter {filter:?}: {reason}")]
    InvalidFilter {
        /// The offending filter string.
        filter: String,
        /// Parser message.
        reason: String,
    },
    /// A global subscriber is already installed.
    #[error("a global tracing subscriber is already installed")]
    AlreadyInitialized,
}
