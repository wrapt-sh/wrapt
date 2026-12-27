//! The layered loader.

use crate::ConfigError;
use config::{Config, Environment, File, FileFormat};
use garde::Validate;
use serde::{Serialize, de::DeserializeOwned};
use std::collections::HashMap;
use std::path::PathBuf;

/// Directory used when neither [`Loader::dir`] nor `WRAPT_CONFIG_DIR` is set.
pub const DEFAULT_CONFIG_DIR: &str = "./config";
/// Environment name used when neither [`Loader::env_name`] nor `WRAPT_ENV` is set.
pub const DEFAULT_ENV_NAME: &str = "development";

const DIR_VAR: &str = "WRAPT_CONFIG_DIR";
const ENV_VAR: &str = "WRAPT_ENV";

/// Builder for loading configuration.
#[derive(Debug, Default, Clone)]
pub struct Loader {
    dir: Option<PathBuf>,
    env_name: Option<String>,
    environment: Option<HashMap<String, String>>,
}

impl Loader {
    /// Loader that reads the process environment.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Explicit configuration directory (wins over `WRAPT_CONFIG_DIR`).
    #[must_use]
    pub fn dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.dir = Some(dir.into());
        self
    }

    /// Explicit environment name (wins over `WRAPT_ENV`).
    #[must_use]
    pub fn env_name(mut self, name: impl Into<String>) -> Self {
        self.env_name = Some(name.into());
        self
    }

    /// Use this map instead of the process environment (for tests).
    #[must_use]
    pub fn environment<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.environment = Some(
            vars.into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        );
        self
    }

    fn raw_var(&self, name: &str) -> Option<String> {
        match &self.environment {
            Some(map) => map.get(name).cloned(),
            None => std::env::var(name).ok(),
        }
    }

    /// A variable, falling back to its older spellings (ADR-0113, ADR-0124, removed in RN2).
    fn var(&self, name: &str) -> Option<String> {
        wrapt_core::legacy_env::lookup(name, |n| self.raw_var(n))
    }

    /// A variable as this loader reads it: from the map when one was given, else from the
    /// process environment (with the older spellings as a fallback).
    #[must_use]
    pub fn env_var(&self, name: &str) -> Option<String> {
        self.var(name)
    }

    /// Warns once for each older-generation `PREFIX__X` variable that is used because every
    /// newer spelling is unset.
    fn warn_legacy_keys(&self) {
        let names: Vec<String> = match &self.environment {
            Some(map) => map.keys().cloned().collect(),
            None => std::env::vars_os()
                .filter_map(|(k, _)| k.into_string().ok())
                .collect(),
        };
        for name in &names {
            let spellings = wrapt_core::legacy_env::spellings(name);
            let Some(position) = spellings.iter().position(|s| s == name) else {
                continue;
            };
            let double = spellings.first().is_some_and(|s| s.contains("__"));
            let newer_set = spellings[..position].iter().any(|s| names.contains(s));
            if double && position > 0 && !newer_set {
                wrapt_core::legacy_env::warn_deprecated(name);
            }
        }
    }

    /// The directory that will be read.
    #[must_use]
    pub fn resolved_dir(&self) -> PathBuf {
        self.dir
            .clone()
            .or_else(|| self.var(DIR_VAR).map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_DIR))
    }

    /// The environment name that will be used.
    #[must_use]
    pub fn resolved_env_name(&self) -> String {
        self.env_name
            .clone()
            .or_else(|| self.var(ENV_VAR))
            .unwrap_or_else(|| DEFAULT_ENV_NAME.to_owned())
    }

    /// Load, deserialise and validate `T`.
    ///
    /// # Errors
    /// [`ConfigError::InvalidEnvName`], [`ConfigError::MissingDefault`], [`ConfigError::Parse`] or [`ConfigError::Validation`].
    pub fn load<T>(&self) -> Result<T, ConfigError>
    where
        T: DeserializeOwned + Validate<Context = ()>,
    {
        let env_name = self.resolved_env_name();
        if env_name.is_empty()
            || !env_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ConfigError::InvalidEnvName { name: env_name });
        }
        let dir = self.resolved_dir();
        let default_path = dir.join("default.toml");
        if !default_path.is_file() {
            return Err(ConfigError::MissingDefault { path: default_path });
        }
        let env_path = dir.join(format!("{env_name}.toml"));

        self.warn_legacy_keys();
        // The older prefixes are lower-priority sources (ADR-0113, ADR-0124, removed in RN2).
        let sources: Vec<_> = wrapt_core::legacy_env::PREFIXES
            .iter()
            .rev()
            .map(|prefix| {
                let source = Environment::with_prefix(prefix)
                    .prefix_separator("__")
                    .separator("__");
                match &self.environment {
                    Some(map) => source.source(Some(map.clone())),
                    None => source,
                }
            })
            .collect();

        let mut builder = Config::builder()
            .add_source(File::from(default_path).format(FileFormat::Toml))
            .add_source(
                File::from(env_path)
                    .format(FileFormat::Toml)
                    .required(false),
            );
        for source in sources {
            builder = builder.add_source(source);
        }
        let built = builder
            .build()
            .map_err(|e| ConfigError::Parse(crate::sanitize::describe(&e)))?;
        let value: T = built
            .try_deserialize()
            .map_err(|e| ConfigError::Parse(crate::sanitize::describe(&e)))?;
        value.validate().map_err(|report| ConfigError::Validation {
            fields: report
                .iter()
                .map(|(path, err)| format!("{path}: {err}"))
                .collect(),
        })?;
        Ok(value)
    }
}

/// The effective configuration as JSON for the startup log. Secrets serialise as `"[redacted]"`.
///
/// A serialisation failure yields `null`.
#[must_use]
pub fn effective_config<T: Serialize>(config: &T) -> serde_json::Value {
    serde_json::to_value(config).unwrap_or(serde_json::Value::Null)
}
