//! The connection's config and the base URL rule.
//!
//! The descriptor's JSON Schema ([`config_schema`]) says the same as [`GoogleAdsConfig::parse`];
//! the core validates against the schema before `connect`, and the connector validates again so a
//! stored connection with a bad config gets a clear error.

use serde_json::{Value, json};
use url::{Host, Url};

/// The pattern of a customer id as people write it (`123-456-7890` or `1234567890`).
pub const CUSTOMER_ID_PATTERN: &str = "^[0-9]{3}-?[0-9]{3}-?[0-9]{4}$";

/// What a Google Ads connection's `config` says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GoogleAdsConfig {
    /// The manager account (digits only) sent as `login-customer-id` on every read, when the
    /// accounts are reached through it.
    pub login_customer_id: Option<String>,
    /// Also read ad-group level rows (one more report per run). Off by default.
    pub adset_level: bool,
}

/// A customer id without dashes, when `text` is one (ten digits, dashes allowed after the third
/// and the sixth).
#[must_use]
pub fn normalize_customer_id(text: &str) -> Option<String> {
    let text = text.trim();
    let digits: String = text.chars().filter(|c| *c != '-').collect();
    let shaped = digits.len() == 10
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (text.len() == 10
            || (text.len() == 12 && text.as_bytes()[3] == b'-' && text.as_bytes()[7] == b'-'));
    shaped.then_some(digits)
}

impl GoogleAdsConfig {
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
            .find(|k| !matches!(k.as_str(), "login_customer_id" | "adset_level"))
        {
            return Err(format!("unknown config key `{extra}`"));
        }
        let login_customer_id = match map.get("login_customer_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => Some(
                normalize_customer_id(s)
                    .ok_or("login_customer_id must be a customer id such as 123-456-7890")?,
            ),
            Some(_) => return Err("login_customer_id must be text".to_owned()),
        };
        let adset_level = match map.get("adset_level") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("adset_level must be true or false".to_owned()),
        };
        Ok(Self {
            login_customer_id,
            adset_level,
        })
    }
}

/// The JSON Schema of the connect `config`.
#[must_use]
pub fn config_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "login_customer_id": {
                "type": "string",
                "pattern": CUSTOMER_ID_PATTERN,
                "description": "The manager (MCC) account that gives access to the ad accounts, when they are reached through one"
            },
            "adset_level": {
                "type": "boolean",
                "default": false,
                "description": "Also read ad-group rows, to map single ad groups"
            }
        },
        "additionalProperties": false
    })
}

/// Checks an endpoint URL: absolute, `https`, or `http` on a loopback host (the fake in tests),
/// without credentials.
///
/// # Errors
/// A short reason, safe to show.
pub fn validate_base_url(url: &Url) -> Result<(), &'static str> {
    if url.cannot_be_a_base() || url.host().is_none() {
        return Err("the URL is not an absolute URL");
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
        "http" => return Err("the URL must be https (http is allowed on loopback only)"),
        _ => return Err("the URL must be https"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the URL must not hold credentials");
    }
    Ok(())
}
