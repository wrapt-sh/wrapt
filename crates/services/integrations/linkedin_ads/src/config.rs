//! The connection's config, the server settings and the base URL rule.
//!
//! The descriptor's JSON Schema ([`config_schema`]) says the same as [`LinkedinConfig::parse`];
//! the core validates against the schema before `connect`, and the connector validates again so a
//! stored connection with a bad config gets a clear error.

use secrecy::SecretString;
use serde_json::{Value, json};
use url::{Host, Url};
use wrapt_core::time::Timestamp;

/// The default LinkedIn API base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.linkedin.com";
/// The default OAuth token endpoint (the refresh grant).
pub const DEFAULT_TOKEN_URL: &str = "https://www.linkedin.com/oauth/v2/accessToken";
/// The pattern of an ad account id in `enabled_accounts`.
pub const ACCOUNT_ID_PATTERN: &str = "^[0-9]{1,20}$";

/// What a LinkedIn Ads connection's `config` says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkedinConfig {
    /// When not empty, only these ad accounts are ever read or listed by the stream; Campaigns'
    /// own `active` switch applies on top.
    pub enabled_accounts: Vec<String>,
    /// When the pasted access token expires, as LinkedIn's token tool says. Required at connect
    /// when the server holds no LinkedIn app credentials to introspect the token with.
    pub access_token_expires_at: Option<Timestamp>,
    /// When the pasted refresh token expires. Required at connect with a refresh token when the
    /// server holds no app credentials.
    pub refresh_token_expires_at: Option<Timestamp>,
}

fn is_account_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

fn timestamp(map: &serde_json::Map<String, Value>, key: &str) -> Result<Option<Timestamp>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => s
            .trim()
            .parse::<Timestamp>()
            .map(Some)
            .map_err(|_| format!("{key} must be a date and time such as 2027-01-15T10:00:00Z")),
        Some(_) => Err(format!("{key} must be a date and time string")),
    }
}

impl LinkedinConfig {
    /// Reads a connection's config object.
    ///
    /// # Errors
    /// A short reason, safe to show.
    pub fn parse(config: &Value) -> Result<Self, String> {
        let Some(map) = config.as_object() else {
            return Err("the config must be an object".to_owned());
        };
        if let Some(extra) = map.keys().find(|k| {
            !matches!(
                k.as_str(),
                "enabled_accounts" | "access_token_expires_at" | "refresh_token_expires_at"
            )
        }) {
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
                        .ok_or("enabled_accounts must hold ad account ids such as 512388122")?;
                    out.push(id.to_owned());
                }
                out
            }
            Some(_) => return Err("enabled_accounts must be a list".to_owned()),
        };
        Ok(Self {
            enabled_accounts,
            access_token_expires_at: timestamp(map, "access_token_expires_at")?,
            refresh_token_expires_at: timestamp(map, "refresh_token_expires_at")?,
        })
    }

    /// Whether the connection allows reading `account`.
    #[must_use]
    pub fn allows(&self, account: &str) -> bool {
        self.enabled_accounts.is_empty() || self.enabled_accounts.iter().any(|a| a == account)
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
            "access_token_expires_at": {
                "type": "string",
                "format": "date-time",
                "description": "When the access token expires (LinkedIn's token tool shows it). Required unless the server holds the LinkedIn app credentials"
            },
            "refresh_token_expires_at": {
                "type": "string",
                "format": "date-time",
                "description": "When the refresh token expires. Required with a refresh token unless the server holds the LinkedIn app credentials"
            }
        },
        "additionalProperties": false
    })
}

/// The server's LinkedIn settings (`[integrations.linkedin_ads]`), passed in by the composition
/// root. Without `client_id` and `client_secret` the connector cannot refresh or introspect
/// tokens.
#[derive(Clone)]
pub struct LinkedinSettings {
    /// The API base URL (`https`, or `http` on loopback).
    pub base_url: Url,
    /// The OAuth token endpoint (`.../oauth/v2/accessToken`).
    pub token_url: Url,
    /// The LinkedIn app's client id.
    pub client_id: Option<String>,
    /// The LinkedIn app's client secret.
    pub client_secret: Option<SecretString>,
}

impl std::fmt::Debug for LinkedinSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkedinSettings")
            .field("base_url", &self.base_url.as_str())
            .field("token_url", &self.token_url.as_str())
            .field("client_id", &self.client_id.is_some())
            .field("client_secret", &self.client_secret.is_some())
            .finish()
    }
}

impl LinkedinSettings {
    /// The app credentials, when both are set.
    #[must_use]
    pub fn client(&self) -> Option<(&str, &SecretString)> {
        Some((self.client_id.as_deref()?, self.client_secret.as_ref()?))
    }

    /// The token introspection endpoint: the token URL with `introspectToken` as its last
    /// segment.
    #[must_use]
    pub fn introspect_url(&self) -> Url {
        let mut url = self.token_url.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().pop().push("introspectToken");
        }
        url
    }
}

/// Checks a URL: absolute, `https`, or `http` on a loopback host (the fake in tests), without
/// credentials.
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
