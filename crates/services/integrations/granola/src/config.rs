//! The connection's configuration (D9) and the base URL rule.
//!
//! The descriptor's JSON Schema ([`config_schema`]) says the same as [`GranolaConfig::parse`]; the
//! core validates against the schema before `connect`, and the connector validates again so a
//! caller that skips the core (the sync of a stored connection) gets a clear error.

use serde_json::{Value, json};
use url::{Host, Url};

/// The pattern of a Granola folder id, as the schema states it.
pub const FOLDER_ID_PATTERN: &str = "^[Ff][Oo][Ll]_[A-Za-z0-9]{14}$";
/// The default `backfill_days`.
pub const DEFAULT_BACKFILL_DAYS: i64 = 90;
/// The default `reconcile_lookback_days`.
pub const DEFAULT_RECONCILE_LOOKBACK_DAYS: i64 = 30;
const MAX_BACKFILL_DAYS: i64 = 3650;
const MAX_LOOKBACK_DAYS: i64 = 90;

/// What a Granola connection's `config` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GranolaConfig {
    /// The Wrapt folder (`fol_...`): Wrapt imports this folder and its subfolders only.
    pub folder_id: String,
    /// How far back a backfill reads (1 to 3650 days; default 90).
    pub backfill_days: i64,
    /// How far back reconcile pass two looks for notes shared late (1 to 90 days; default 30).
    pub reconcile_lookback_days: i64,
}

/// Whether `id` matches [`FOLDER_ID_PATTERN`].
#[must_use]
pub fn is_folder_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 18
        && bytes[..4].eq_ignore_ascii_case(b"fol_")
        && bytes[4..].iter().all(u8::is_ascii_alphanumeric)
}

impl GranolaConfig {
    /// Reads a connection's config object.
    ///
    /// # Errors
    /// A short reason, safe to show.
    pub fn parse(config: &Value) -> Result<Self, String> {
        let folder_id = config
            .get("folder_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or("folder_id is required")?;
        if !is_folder_id(folder_id) {
            return Err(
                "folder_id must look like fol_ followed by 14 letters or digits".to_owned(),
            );
        }
        Ok(Self {
            folder_id: folder_id.to_owned(),
            backfill_days: days(
                config,
                "backfill_days",
                DEFAULT_BACKFILL_DAYS,
                MAX_BACKFILL_DAYS,
            )?,
            reconcile_lookback_days: days(
                config,
                "reconcile_lookback_days",
                DEFAULT_RECONCILE_LOOKBACK_DAYS,
                MAX_LOOKBACK_DAYS,
            )?,
        })
    }
}

fn days(config: &Value, key: &str, default: i64, max: i64) -> Result<i64, String> {
    match config.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_i64()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| format!("{key} must be a whole number from 1 to {max}")),
    }
}

/// The JSON Schema of the connect `config`.
#[must_use]
pub fn config_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "folder_id": {"type": "string", "pattern": FOLDER_ID_PATTERN},
            "backfill_days": {
                "type": "integer", "minimum": 1, "maximum": MAX_BACKFILL_DAYS,
                "default": DEFAULT_BACKFILL_DAYS
            },
            "reconcile_lookback_days": {
                "type": "integer", "minimum": 1, "maximum": MAX_LOOKBACK_DAYS,
                "default": DEFAULT_RECONCILE_LOOKBACK_DAYS
            }
        },
        "required": ["folder_id"],
        "additionalProperties": false
    })
}

/// Checks the API's base URL: absolute, `https`, or `http` on a loopback host (the fake in
/// tests), without credentials. The same rule as `[integrations.granola].base_url` in the core.
///
/// # Errors
/// A short reason, safe to show.
pub fn validate_base_url(url: &Url) -> Result<(), &'static str> {
    if url.cannot_be_a_base() || url.host().is_none() {
        return Err("the base URL is not an absolute URL");
    }
    let loopback = match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        "http" => return Err("the base URL must be https (http is allowed on loopback only)"),
        _ => return Err("the base URL must be https"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the base URL must not hold credentials");
    }
    Ok(())
}
