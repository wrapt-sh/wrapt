//! Wrapt configuration: layered static config loader.
//!
//! Layers, lowest to highest precedence: `<dir>/default.toml` (required),
//! `<dir>/<env>.toml` (optional), `WRAPT__SECTION__KEY` environment variables.
//! `WRAPT_ENV` selects the environment (default `development`) and
//! `WRAPT_CONFIG_DIR` the directory (default `./config`).

mod error;
mod loader;
mod retention;
mod runners;
mod sanitize;
mod secret;
mod threads;

pub use error::ConfigError;
pub use loader::{DEFAULT_CONFIG_DIR, DEFAULT_ENV_NAME, Loader, effective_config};
pub use retention::RetentionConfig;
pub use runners::{HostRunnerSection, LimaRunnerSection, ManagedRunnerSection, RunnersConfig};
pub use secret::{Secret, empty_is_unset};
pub use threads::{
    DEFAULT_ANTHROPIC_PROBE, DEFAULT_CHATGPT_PROBE, DEFAULT_LINK_CONSOLE_ADDR,
    DEFAULT_OPENAI_PROBE, LinkConfig, LinkDirectionSetting, SeatKeyError, SeatProbeConfig,
    ThreadsConfig,
};

#[cfg(test)]
mod tests;
