//! `[runners.host]` of the server configuration file (OS4d, prohibition 1).
//!
//! The section lives in the server file only; no API, UI or profile path writes it. Loading
//! fails closed: an unreadable or absent file, or a missing section, means disabled.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The `[runners.host]` table. Every switch defaults to off; unknown keys are rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    /// The enable gate. Without it the runner refuses everything.
    #[serde(default)]
    pub enabled: bool,
    /// Handles of people whose threads may run on this host when the instance has more than
    /// one member.
    #[serde(default)]
    pub allowed_users: Vec<String>,
    /// Unattended Loop runs may use the host runner.
    #[serde(default)]
    pub allow_loops: bool,
    /// The OS user the agent runs as (through `sudo -n -u`). Without it the agent runs as the
    /// server's own user, which needs `acknowledge_server_user`.
    #[serde(default)]
    pub agent_user: Option<String>,
    /// Allow the host's container daemon in a thread (single-member instances only).
    #[serde(default)]
    pub allow_host_daemon: bool,
    /// Accept that the agent runs as the server's user with its files.
    #[serde(default)]
    pub acknowledge_server_user: bool,
    /// Run root; default `~/.workplace/runner-host`.
    #[serde(default)]
    pub root: Option<PathBuf>,
    /// Directory of the toolchain bundle (`<dir>/<version>/`).
    #[serde(default)]
    pub toolchain_dir: Option<PathBuf>,
}

/// The suffix every host runner override carries after the prefix of a product-name generation
/// (`WRAPT`, `WORKPLACE`, `HARNESS`; ADR-0124, removed in RN2).
const ENV_SUFFIX: &str = "__RUNNERS__HOST__";

/// The environment prefixes of the application's configuration, newest first.
fn env_prefixes() -> impl Iterator<Item = String> {
    wrapt_core::legacy_env::PREFIXES
        .iter()
        .map(|p| format!("{p}{ENV_SUFFIX}"))
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    runners: Runners,
}

#[derive(Default, Deserialize)]
struct Runners {
    #[serde(default)]
    host: Option<HostConfig>,
}

/// Why a configuration file could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not parse [runners.host]: {0}")]
    Parse(String),
}

impl HostConfig {
    /// The agent user, with an empty string read as absent.
    #[must_use]
    pub fn agent_user(&self) -> Option<&str> {
        self.agent_user
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
    }

    /// Whether `handle` is listed in `allowed_users` (case-insensitive).
    #[must_use]
    pub fn allows_user(&self, handle: &str) -> bool {
        self.allowed_users
            .iter()
            .any(|u| u.trim().eq_ignore_ascii_case(handle.trim()))
    }

    /// Parse the section from TOML text. A missing section is the disabled default.
    ///
    /// # Errors
    /// [`ConfigError::Parse`] when the text is not valid TOML or the section has an unknown
    /// key or a wrongly typed value.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let file: File = toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        Ok(file.runners.host.unwrap_or_default())
    }

    /// [`HostConfig::load`] layered with environment variables, the way the application reads
    /// its configuration: the file first, then the `WRAPT__RUNNERS__HOST__<KEY>` override, else the
    /// `WORKPLACE__` one, else the pre-rename `HARNESS__` one (the newest spelling of a key wins). `env` is the environment to read
    /// (the process's own in production, see [`HostConfig::load_with_process_env`]). Fails
    /// closed: an unreadable or unparsable file, a bad value or an unknown key means disabled.
    #[must_use]
    pub fn load_layered<I>(path: &Path, env: I) -> Self
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let base = match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Parse(e.to_string())),
        };
        let env: Vec<(String, String)> = env.into_iter().collect();
        base.and_then(|c| c.with_env_overrides(&env))
            .unwrap_or_default()
    }

    /// Apply the `<PREFIX>__RUNNERS__HOST__<KEY>` variables of `env` over this configuration,
    /// the newest prefix winning per key. Other variables are ignored.
    ///
    /// # Errors
    /// [`ConfigError::Parse`] for an unknown key or a value of the wrong type.
    pub fn with_env_overrides(mut self, env: &[(String, String)]) -> Result<Self, ConfigError> {
        // The winning value per key is chosen first (the newest prefix; an empty value counts as
        // set) and only that value is parsed, so an invalid older value that a newer one
        // overrides does not fail the load.
        let prefixes: Vec<String> = env_prefixes().collect();
        let mut winners: std::collections::BTreeMap<String, (usize, &str)> =
            std::collections::BTreeMap::new();
        for (k, v) in env {
            for (rank, prefix) in prefixes.iter().enumerate() {
                if let Some(key) = k.strip_prefix(prefix.as_str()) {
                    let entry = winners
                        .entry(key.to_ascii_lowercase())
                        .or_insert((rank, v.as_str()));
                    if rank < entry.0 {
                        *entry = (rank, v.as_str());
                    }
                }
            }
        }
        for (key, (_, value)) in winners {
            self.set_from_env(&key, value)?;
        }
        Ok(self)
    }

    /// How many variables of `env` are host runner overrides.
    #[must_use]
    pub fn count_env_overrides(env: &[(String, String)]) -> usize {
        env.iter()
            .filter(|(k, _)| env_prefixes().any(|p| k.starts_with(&p)))
            .count()
    }

    /// [`HostConfig::load_layered`] over this process's environment.
    #[must_use]
    pub fn load_with_process_env(path: &Path) -> Self {
        Self::load_layered(path, std::env::vars())
    }

    fn set_from_env(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        let flag = |v: &str| match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            other => Err(ConfigError::Parse(format!(
                "{key}: {other:?} is not a boolean"
            ))),
        };
        let text = |v: &str| Some(v.trim().to_owned()).filter(|t| !t.is_empty());
        match key {
            "enabled" => self.enabled = flag(value)?,
            "allow_loops" => self.allow_loops = flag(value)?,
            "allow_host_daemon" => self.allow_host_daemon = flag(value)?,
            "acknowledge_server_user" => self.acknowledge_server_user = flag(value)?,
            "agent_user" => self.agent_user = text(value),
            "root" => self.root = text(value).map(PathBuf::from),
            "toolchain_dir" => self.toolchain_dir = text(value).map(PathBuf::from),
            "allowed_users" => {
                self.allowed_users = value
                    .split(',')
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            other => {
                return Err(ConfigError::Parse(format!("unknown key {other:?}")));
            }
        }
        Ok(())
    }

    /// Load the section from `path`, failing closed: unreadable, absent, unparsable or
    /// without the section means the disabled default.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| Self::parse(&text).ok())
            .unwrap_or_default()
    }
}
