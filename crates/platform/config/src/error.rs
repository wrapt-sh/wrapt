//! Typed configuration errors.

use std::path::PathBuf;

/// Failure while loading or validating configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The required `default.toml` does not exist.
    #[error("required configuration file not found: {}", path.display())]
    MissingDefault {
        /// Path that was looked up.
        path: PathBuf,
    },
    /// The environment name (from `env_name` or `WRAPT_ENV`) is not `[A-Za-z0-9_-]+`.
    /// The name is not a secret, so it is included.
    #[error("invalid environment name {name:?}: expected only letters, digits, '-' and '_'")]
    InvalidEnvName {
        /// The rejected name.
        name: String,
    },
    /// A source could not be read or parsed, or the merged tree does not fit the target type.
    /// The message carries the origin, key path and expected type, and never a configuration
    /// value or source snippet (values may be secrets).
    #[error("invalid configuration: {0}")]
    Parse(String),
    /// The deserialised value violated a validation rule.
    #[error("configuration validation failed: {}", fields.join("; "))]
    Validation {
        /// One `field: message` entry per violation.
        fields: Vec<String>,
    },
}
