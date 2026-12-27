//! The environment map the configuration loader reads (plan D3).
//!
//! Edition 2024 makes `std::env::set_var` unsafe and the workspace forbids `unsafe_code`, so the
//! binaries never write the process environment. [`environment`] builds a map instead and
//! `wrapt_config::Loader::environment` consumes it:
//!
//! 1. the process environment;
//! 2. when `WRAPT_ENV` is unset or `development`, the pairs of the first `.env` found in the
//!    current directory or an ancestor (values never override the process environment, and are
//!    never logged);
//! 3. `WRAPT__DB__URL`, derived from the Compose variables (`WRAPT_PG_USER`,
//!    `WRAPT_PG_PASSWORD`, `WRAPT_PG_HOST`, `WRAPT_PG_PORT`, `WRAPT_PG_DB`) when it is
//!    still absent;
//! 4. in development, `WRAPT__MAIL__SMTP__PORT`, derived from `WRAPT_SMTP_PORT` when it
//!    is still absent and the value is a nonzero `u16` port;
//! 5. in development, `WRAPT__FILES__S3__*` (the store's endpoint, public endpoint, region,
//!    path style and credentials), derived from the Garage variables `WRAPT_S3_ACCESS_KEY`,
//!    `WRAPT_S3_SECRET_KEY` and `WRAPT_S3_PORT` when both keys are present; a value already
//!    in the map is kept, and nothing is derived without both keys, so files stay off;
//! 6. in development, `WRAPT__CLICKHOUSE__URL`, `_USER` and `_PASSWORD`, derived from
//!    `WRAPT_CH_PASSWORD`, `WRAPT_CH_PORT` (8123) and `WRAPT_CH_USER` (`wrapt`) when the
//!    password is nonempty and no `WRAPT__CLICKHOUSE__URL` (even an empty one) is present;
//! 7. in development, `WRAPT__AI__ANTHROPIC__API_KEY` from `ANTHROPIC_API_KEY`, unless
//!    an explicit value (including an empty one) is already present.
//!
//! Every name has three spellings, read newest first: `WRAPT_`/`WRAPT__`, then `WORKPLACE_`/`WORKPLACE__`,
//! then `HARNESS_`/`HARNESS__` (ADR-0113, ADR-0124). An older name warns once when an operator supplied it
//! and no newer one is set; the keys this module derives are always the `WRAPT` spellings, so a
//! `.env` that uses only current names causes no deprecation warning. Removed in WR3.
//!
//! In production nothing reads `.env`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The configuration key of the database URL.
pub const DB_URL_KEY: &str = "WRAPT__DB__URL";

const SMTP_PORT_KEY: &str = "WRAPT__MAIL__SMTP__PORT";
const CLICKHOUSE_URL_KEY: &str = "WRAPT__CLICKHOUSE__URL";
const AI_KEY: &str = "WRAPT__AI__ANTHROPIC__API_KEY";
const ENV_NAME_KEY: &str = "WRAPT_ENV";
const DEVELOPMENT: &str = "development";

/// What can go wrong building the map. Never carries a value.
#[derive(Debug, thiserror::Error)]
pub enum EnvError {
    /// The `.env` file could not be read.
    #[error("cannot read {}: {kind}", path.display())]
    DotEnvIo {
        /// The file.
        path: PathBuf,
        /// What kind of failure (not the message, which could quote content).
        kind: std::io::ErrorKind,
    },
    /// A line of the `.env` file is not `KEY=value`.
    #[error("{} line {line} is not a KEY=value pair", path.display())]
    DotEnv {
        /// The file.
        path: PathBuf,
        /// The 1-based line number.
        line: usize,
    },
    /// The current directory is unknown.
    #[error("the current directory cannot be read")]
    NoCurrentDir,
}

/// The environment map for this process: [`environment_from`] over the real process environment
/// and the current directory.
///
/// # Errors
/// [`EnvError`] for an unreadable or malformed `.env`.
pub fn environment() -> Result<HashMap<String, String>, EnvError> {
    let cwd = std::env::current_dir().map_err(|_| EnvError::NoCurrentDir)?;
    // Variables that are not valid UTF-8 cannot be configuration; skip them.
    let process = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    environment_from(process, &cwd)
}

/// Builds the map from `process` (the process environment) and the `.env` found from `start`.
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
    if development && let Some(path) = find_dotenv(start) {
        for (key, value) in read_dotenv(&path)? {
            map.entry(key).or_insert(value);
        }
        wrapt_core::legacy_env::upgrade_map(&mut map);
    }
    if !map.contains_key(DB_URL_KEY)
        && let Some(url) = derived_database_url(&map)
    {
        map.insert(DB_URL_KEY.to_owned(), url);
    }
    if development {
        for (key, value) in derived_store_settings(&map) {
            map.entry(key.to_owned()).or_insert(value);
        }
        if !map.contains_key(CLICKHOUSE_URL_KEY) {
            for (key, value) in derived_clickhouse_settings(&map) {
                map.entry(key.to_owned()).or_insert(value);
            }
        }
        if !map.contains_key(AI_KEY)
            && let Some(key) = map.get("ANTHROPIC_API_KEY").cloned()
        {
            map.insert(AI_KEY.to_owned(), key);
        }
    }
    if development
        && !map.contains_key(SMTP_PORT_KEY)
        && let Some(port) = map
            .get("WRAPT_SMTP_PORT")
            .and_then(|value| value.parse::<u16>().ok())
            .filter(|port| *port != 0)
    {
        map.insert(SMTP_PORT_KEY.to_owned(), port.to_string());
    }
    Ok(map)
}

/// The `WRAPT__FILES__S3__*` settings for the local Garage, from `WRAPT_S3_ACCESS_KEY`,
/// `WRAPT_S3_SECRET_KEY` and `WRAPT_S3_PORT` (3900); empty unless both keys are present.
fn derived_store_settings(map: &HashMap<String, String>) -> Vec<(&'static str, String)> {
    let (Some(access), Some(secret)) = (
        map.get("WRAPT_S3_ACCESS_KEY"),
        map.get("WRAPT_S3_SECRET_KEY"),
    ) else {
        return Vec::new();
    };
    let port = map.get("WRAPT_S3_PORT").map_or("3900", String::as_str);
    let endpoint = format!("http://127.0.0.1:{port}");
    vec![
        ("WRAPT__FILES__S3__ENDPOINT", endpoint.clone()),
        ("WRAPT__FILES__S3__PUBLIC_ENDPOINT", endpoint),
        ("WRAPT__FILES__S3__REGION", "garage".to_owned()),
        ("WRAPT__FILES__S3__FORCE_PATH_STYLE", "true".to_owned()),
        ("WRAPT__FILES__S3__ACCESS_KEY_ID", access.clone()),
        ("WRAPT__FILES__S3__SECRET_ACCESS_KEY", secret.clone()),
    ]
}

/// The `WRAPT__CLICKHOUSE__*` settings for the local analytics container, from
/// `WRAPT_CH_PASSWORD`, `WRAPT_CH_PORT` (8123) and `WRAPT_CH_USER` (`wrapt`); empty
/// unless the password is nonempty.
fn derived_clickhouse_settings(map: &HashMap<String, String>) -> Vec<(&'static str, String)> {
    let Some(password) = map.get("WRAPT_CH_PASSWORD").filter(|p| !p.is_empty()) else {
        return Vec::new();
    };
    let port = map
        .get("WRAPT_CH_PORT")
        .filter(|p| !p.is_empty())
        .map_or("8123", String::as_str);
    let user = map
        .get("WRAPT_CH_USER")
        .filter(|u| !u.is_empty())
        .map_or("harness", String::as_str);
    vec![
        (CLICKHOUSE_URL_KEY, format!("http://127.0.0.1:{port}")),
        ("WRAPT__CLICKHOUSE__USER", user.to_owned()),
        ("WRAPT__CLICKHOUSE__PASSWORD", password.clone()),
    ]
}

/// The first `.env` file in `start` or one of its ancestors.
#[must_use]
pub fn find_dotenv(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join(".env"))
        .find(|candidate| candidate.is_file())
}

fn read_dotenv(path: &Path) -> Result<Vec<(String, String)>, EnvError> {
    let iter = dotenvy::from_path_iter(path).map_err(|e| EnvError::DotEnvIo {
        path: path.to_owned(),
        kind: match e {
            dotenvy::Error::Io(io) => io.kind(),
            _ => std::io::ErrorKind::InvalidData,
        },
    })?;
    let mut pairs = Vec::new();
    for item in iter {
        match item {
            Ok(pair) => pairs.push(pair),
            Err(dotenvy::Error::LineParse(text, _)) => {
                return Err(EnvError::DotEnv {
                    path: path.to_owned(),
                    line: line_of(path, &text),
                });
            }
            Err(dotenvy::Error::Io(io)) => {
                return Err(EnvError::DotEnvIo {
                    path: path.to_owned(),
                    kind: io.kind(),
                });
            }
            Err(_) => {
                return Err(EnvError::DotEnv {
                    path: path.to_owned(),
                    line: 0,
                });
            }
        }
    }
    Ok(pairs)
}

/// The 1-based number of the first line of the file that is `bad` (0 when it cannot be found).
/// dotenvy reports the text of the line but not its number.
fn line_of(path: &Path, bad: &str) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| {
        text.lines()
            .position(|line| line.trim() == bad.trim())
            .map_or(0, |i| i + 1)
    })
}

fn derived_database_url(map: &HashMap<String, String>) -> Option<String> {
    let user = map.get("WRAPT_PG_USER")?;
    let password = map.get("WRAPT_PG_PASSWORD")?;
    let host = map.get("WRAPT_PG_HOST").map_or("127.0.0.1", String::as_str);
    let port = map.get("WRAPT_PG_PORT").map_or("5432", String::as_str);
    let database = map.get("WRAPT_PG_DB").map_or("harness", String::as_str);
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    Some(format!(
        "postgres://{}:{}@{host}:{port}/{}",
        percent_encode(user),
        percent_encode(password),
        percent_encode(database),
    ))
}

/// Percent-encodes everything but the RFC 3986 unreserved characters.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
