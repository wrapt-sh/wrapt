//! The top-level `[clickhouse]` section (plan D3).

use garde::Validate;
use serde::{Deserialize, Serialize};
use wrapt_config::Secret;

fn default_user() -> String {
    "harness".to_owned()
}

const fn default_request_timeout_secs() -> u64 {
    30
}

/// The `[clickhouse]` section, shared by every ClickHouse owner (like `[db]`).
///
/// An absent section, or `url = ""`, means "not configured" ([`ClickHouseConfig::is_configured`]):
/// Compose passes an empty URL when ClickHouse is not set up. `Debug` and `Serialize` redact the
/// password ([`Secret`]).
#[derive(Debug, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ClickHouseConfig {
    /// The HTTP(S) endpoint, e.g. `http://127.0.0.1:8123`. Empty = not configured.
    #[serde(default)]
    #[garde(custom(valid_url))]
    pub url: String,
    /// The user the migrations and the services connect as.
    #[serde(default = "default_user")]
    #[garde(length(min = 1, max = 128))]
    pub user: String,
    /// The user's password.
    #[serde(default = "empty_secret")]
    #[garde(dive)]
    pub password: Secret,
    /// Timeout of every call the handle makes, in seconds.
    #[serde(default = "default_request_timeout_secs")]
    #[garde(range(min = 1, max = 3600))]
    pub request_timeout_secs: u64,
}

fn empty_secret() -> Secret {
    Secret::new("")
}

impl ClickHouseConfig {
    /// A configuration for `url` with the defaults.
    #[must_use]
    pub fn new(url: impl Into<String>, password: Secret) -> Self {
        Self {
            url: url.into(),
            user: default_user(),
            password,
            request_timeout_secs: default_request_timeout_secs(),
        }
    }

    /// False when the URL is empty: ClickHouse is not set up and the app runs without it.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        !self.url.trim().is_empty()
    }

    /// `Some(self)` when configured, so an app can resolve `Option<ClickHouseConfig>` with
    /// `config.and_then(ClickHouseConfig::into_configured)`.
    #[must_use]
    pub fn into_configured(self) -> Option<Self> {
        self.is_configured().then_some(self)
    }
}

/// An empty URL (not configured) or `http(s)://host[:port][/path]` without credentials.
fn valid_url(value: &str, _ctx: &()) -> garde::Result {
    if value.is_empty() {
        return Ok(());
    }
    let rest = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .ok_or_else(|| garde::Error::new("must be an http or https URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.starts_with(':') {
        return Err(garde::Error::new("must name a host"));
    }
    if authority.contains('@') {
        return Err(garde::Error::new(
            "must not contain credentials; use `user` and `password`",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(url: &str) -> bool {
        ClickHouseConfig::new(url, Secret::new("s3cret"))
            .validate()
            .is_ok()
    }

    #[test]
    fn url_validation() {
        assert!(check(""));
        assert!(check("http://127.0.0.1:8123"));
        assert!(check("https://ch.example:8443"));
        assert!(check("http://analytics:8123/"));
        assert!(!check("ftp://ch.example"));
        assert!(!check("ch.example:8123"));
        assert!(!check("http://"));
        assert!(!check("http:///path"));
        assert!(!check("http://:8123"));
        assert!(!check("http://user:pw@ch.example"));
    }

    #[test]
    fn empty_url_is_not_configured() {
        assert!(!ClickHouseConfig::new("", Secret::new("x")).is_configured());
        assert!(!ClickHouseConfig::new("  ", Secret::new("x")).is_configured());
        assert!(ClickHouseConfig::new("http://h.example:1", Secret::new("x")).is_configured());
        assert!(
            ClickHouseConfig::new("", Secret::new("x"))
                .into_configured()
                .is_none()
        );
    }

    #[test]
    fn defaults_and_unknown_fields() {
        let c: ClickHouseConfig = serde_json::from_str(r#"{"url":"http://h.example:1"}"#).unwrap();
        assert_eq!(c.user, "harness");
        assert_eq!(c.request_timeout_secs, 30);
        assert!(serde_json::from_str::<ClickHouseConfig>(r#"{"url":"","nope":1}"#).is_err());
        let zero = ClickHouseConfig {
            request_timeout_secs: 0,
            ..c
        };
        assert!(zero.validate().is_err());
    }

    #[test]
    fn debug_and_serialize_redact_the_password() {
        let c = ClickHouseConfig::new("http://h.example:1", Secret::new("s3cret-value"));
        assert!(!format!("{c:?}").contains("s3cret-value"));
        assert!(!serde_json::to_string(&c).unwrap().contains("s3cret-value"));
    }
}
