//! The environment map the edge's configuration loader reads (plan DT3 D19), built the way
//! `wrapt-app`'s `env` module builds its own: the process environment, then in development the
//! first `.env` found from the working directory upwards (values never override the process
//! environment, and are never logged), then settings derived from the Compose variables.
//!
//! The derived keys, each only when the explicit one is absent:
//!
//! - `WRAPT__COLLECT__CLICKHOUSE__URL`, `_USER`, `_PASSWORD` from `WRAPT_CH_PASSWORD`,
//!   `WRAPT_CH_PORT` (8123) and `WRAPT_CH_USER` (`wrapt`), when the password is nonempty;
//! - `WRAPT__COLLECT__ARCHIVE__ENDPOINT`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY` from
//!   `WRAPT_S3_ACCESS_KEY`, `WRAPT_S3_SECRET_KEY` and `WRAPT_S3_PORT` (3900), when both
//!   keys are present;
//! - `WRAPT__COLLECT__SNAPSHOT__TOKEN` from `WRAPT_COLLECT_TOKEN`;
//! - `WRAPT__COLLECT__POLICY__SIGNING_KEY` from `WRAPT_COLLECT_POLICY_KEY`;
//! - `WRAPT__COLLECT__PII_PEPPER` from `WRAPT__ANALYTICS__EMAIL_PEPPER` (the app's pepper).
//!
//! In production nothing reads `.env` and nothing is derived from the Compose variables.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

const ENV_NAME_KEY: &str = "WRAPT_ENV";
const DEVELOPMENT: &str = "development";

/// What can go wrong building the map. Never carries a value.
#[derive(Debug, thiserror::Error)]
pub enum EnvError {
    /// The `.env` file could not be read or parsed.
    #[error("cannot read {}", path.display())]
    DotEnv {
        /// The file.
        path: PathBuf,
    },
    /// The current directory is unknown.
    #[error("the current directory cannot be read")]
    NoCurrentDir,
}

/// The map for this process: [`environment_from`] over the real environment and directory.
///
/// # Errors
/// [`EnvError`] for an unreadable or malformed `.env`.
pub fn environment() -> Result<HashMap<String, String>, EnvError> {
    let cwd = std::env::current_dir().map_err(|_| EnvError::NoCurrentDir)?;
    let process = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    environment_from(process, &cwd)
}

/// Builds the map from `process` and the `.env` found from `start`.
///
/// # Errors
/// [`EnvError`] for an unreadable or malformed `.env`.
pub fn environment_from(
    process: impl IntoIterator<Item = (String, String)>,
    start: &Path,
) -> Result<HashMap<String, String>, EnvError> {
    let mut map: HashMap<String, String> = process.into_iter().collect();
    // Older spellings (`WORKPLACE_`, `HARNESS_`) count when the new name is absent (ADR-0124, removed in WR3).
    wrapt_core::legacy_env::upgrade_map(&mut map);
    let development = map.get(ENV_NAME_KEY).is_none_or(|name| name == DEVELOPMENT);
    if development {
        if let Some(path) = find_dotenv(start) {
            let iter = dotenvy::from_path_iter(&path)
                .map_err(|_| EnvError::DotEnv { path: path.clone() })?;
            for item in iter {
                let (key, value) = item.map_err(|_| EnvError::DotEnv { path: path.clone() })?;
                map.entry(key).or_insert(value);
            }
            wrapt_core::legacy_env::upgrade_map(&mut map);
        }
        for (key, value) in derived(&map) {
            map.entry(key.to_owned()).or_insert(value);
        }
    }
    Ok(map)
}

fn derived(map: &HashMap<String, String>) -> Vec<(&'static str, String)> {
    let nonempty = |name: &str| map.get(name).filter(|v| !v.is_empty());
    let mut out = Vec::new();
    if let Some(password) = nonempty("WRAPT_CH_PASSWORD") {
        let port = nonempty("WRAPT_CH_PORT").map_or("8123", String::as_str);
        let user = nonempty("WRAPT_CH_USER").map_or("harness", String::as_str);
        out.push((
            "WRAPT__COLLECT__CLICKHOUSE__URL",
            format!("http://127.0.0.1:{port}"),
        ));
        out.push(("WRAPT__COLLECT__CLICKHOUSE__USER", user.to_owned()));
        out.push(("WRAPT__COLLECT__CLICKHOUSE__PASSWORD", password.clone()));
    }
    if let (Some(access), Some(secret)) = (
        nonempty("WRAPT_S3_ACCESS_KEY"),
        nonempty("WRAPT_S3_SECRET_KEY"),
    ) {
        let port = nonempty("WRAPT_S3_PORT").map_or("3900", String::as_str);
        out.push((
            "WRAPT__COLLECT__ARCHIVE__ENDPOINT",
            format!("http://127.0.0.1:{port}"),
        ));
        out.push(("WRAPT__COLLECT__ARCHIVE__ACCESS_KEY_ID", access.clone()));
        out.push(("WRAPT__COLLECT__ARCHIVE__SECRET_ACCESS_KEY", secret.clone()));
    }
    if let Some(token) = nonempty("WRAPT_COLLECT_TOKEN") {
        out.push(("WRAPT__COLLECT__SNAPSHOT__TOKEN", token.clone()));
    }
    if let Some(key) = nonempty("WRAPT_COLLECT_POLICY_KEY") {
        out.push(("WRAPT__COLLECT__POLICY__SIGNING_KEY", key.clone()));
    }
    if let Some(pepper) = nonempty("WRAPT__ANALYTICS__EMAIL_PEPPER") {
        out.push(("WRAPT__COLLECT__PII_PEPPER", pepper.clone()));
    }
    out
}

/// The first `.env` file in `start` or one of its ancestors.
#[must_use]
pub fn find_dotenv(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join(".env"))
        .find(|candidate| candidate.is_file())
}
