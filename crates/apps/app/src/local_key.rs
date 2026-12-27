//! The local install's integrations key at startup (plan `2026-12-08-integrations-local-key`, D1
//! to D4): a development server on the host creates `integrations-master.key` in its
//! configuration directory when no key is configured, and uses it on every later start.

use std::path::PathBuf;

use wrapt_integrations::KeyProviderKind;
use wrapt_integrations::local_key::{LocalKeyError, load_or_create};

use crate::config::AppConfig;

/// The key file's name inside the configuration directory.
pub const FILE_NAME: &str = "integrations-master.key";

/// [`apply_with`] on this process's own host facts.
///
/// # Errors
/// A sentence when an existing key file is malformed.
pub fn apply(config: &mut AppConfig) -> Result<Option<PathBuf>, String> {
    apply_with(
        config,
        crate::host_facts::HostFacts::system().in_container(),
    )
}

/// Sets `config.integrations.local_master_key` from the key file when the gate holds; returns
/// the file's path then.
///
/// # Errors
/// A sentence when an existing key file is malformed.
pub fn apply_with(
    config: &mut AppConfig,
    in_container: Option<bool>,
) -> Result<Option<PathBuf>, String> {
    if !config.is_development()
        || in_container != Some(false)
        || config.integrations.key_provider != KeyProviderKind::Local
        || config.integrations.local_master_key.is_some()
    {
        return Ok(None);
    }
    let Some(dir) = config.loaded_from().config_dir.clone() else {
        return Ok(None);
    };
    let dir = if dir.is_absolute() {
        dir
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(dir),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "integrations: the working directory is unknown, so no local encryption key is used"
                );
                return Ok(None);
            }
        }
    };
    let path = dir.join(FILE_NAME);
    match load_or_create(&path) {
        Ok(key) => {
            config.integrations.local_master_key = Some(key.value);
            tracing::info!(
                path = %path.display(),
                created = key.created,
                "integrations: using the local encryption key"
            );
            Ok(Some(path))
        }
        Err(e @ LocalKeyError::Malformed { .. }) => Err(e.to_string()),
        Err(LocalKeyError::Io { path, source }) => {
            tracing::warn!(
                path = %path.display(),
                error = %source,
                "integrations: the local encryption key cannot be created or read; integrations stay not configured"
            );
            Ok(None)
        }
    }
}
