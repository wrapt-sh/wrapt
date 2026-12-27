//! The connection's config and the base URL rule.
//!
//! The descriptor's JSON Schema ([`config_schema`]) says the same as [`MetaConfig::parse`]; the
//! core validates against the schema before `connect`, and the connector validates again so a
//! stored connection with a bad config gets a clear error.

use serde_json::{Value, json};
use url::{Host, Url};

/// The pattern of an ad account id in `enabled_accounts` (with or without the `act_` prefix).
pub const ACCOUNT_ID_PATTERN: &str = "^(act_)?[0-9]{1,20}$";

/// What a Meta Ads connection's `config` says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetaConfig {
    /// When not empty, only these ad accounts (ids without `act_`) are ever read or listed by the
    /// stream; Campaigns' own `active` switch applies on top.
    pub enabled_accounts: Vec<String>,
    /// Also read ad-set level rows (one more insights read per run). Off by default: ad-set
    /// rows are only needed to map single ad sets.
    pub adset_level: bool,
}

/// Strips an `act_` prefix.
#[must_use]
pub fn bare_account_id(id: &str) -> &str {
    id.strip_prefix("act_").unwrap_or(id)
}

fn is_account_id(id: &str) -> bool {
    let bare = bare_account_id(id);
    !bare.is_empty() && bare.len() <= 20 && bare.bytes().all(|b| b.is_ascii_digit())
}

impl MetaConfig {
    /// Reads a connection's config object.
    ///
    /// # Errors
    /// A short reason, safe to show.
    pub fn parse(config: &Value) -> Result<Self, String> {
        let Some(map) = config.as_object() else {
            return Err("the config must be an object".to_owned());
        };
        if let Some(extra) = map
            .keys()
            .find(|k| !matches!(k.as_str(), "enabled_accounts" | "adset_level"))
        {
            return Err(format!("unknown config key `{extra}`"));
        }
        let enabled_accounts = match map.get("enabled_accounts") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for item in items {
                    let id = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| is_account_id(s))
                        .ok_or("enabled_accounts must hold ad account ids such as 1234567890")?;
                    out.push(bare_account_id(id).to_owned());
                }
                out
            }
            Some(_) => return Err("enabled_accounts must be a list".to_owned()),
        };
        let adset_level = match map.get("adset_level") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("adset_level must be true or false".to_owned()),
        };
        Ok(Self {
            enabled_accounts,
            adset_level,
        })
    }

    /// Whether the connection allows reading `account` (an id without `act_`).
    #[must_use]
    pub fn allows(&self, account: &str) -> bool {
        self.enabled_accounts.is_empty()
            || self
                .enabled_accounts
                .iter()
                .any(|a| a == bare_account_id(account))
    }
}

/// The JSON Schema of the connect `config`.
#[must_use]
pub fn config_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "enabled_accounts": {
                "type": "array",
                "items": {"type": "string", "pattern": ACCOUNT_ID_PATTERN},
                "description": "Read only these ad accounts (empty: every account Campaigns switches on)"
            },
            "adset_level": {
                "type": "boolean",
                "default": false,
                "description": "Also read ad-set rows, to map single ad sets"
            }
        },
        "additionalProperties": false
    })
}

/// Checks the Graph base URL: absolute, `https`, or `http` on a loopback host (the fake in
/// tests), without credentials.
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
