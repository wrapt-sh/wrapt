//! The server's settings for the DigitalOcean connector (plan D2, D8).

use std::fmt;

use secrecy::SecretString;
use url::{Host, Url};

/// The authorization endpoint.
pub const DEFAULT_AUTH_URL: &str = "https://cloud.digitalocean.com/v1/oauth/authorize";
/// The token endpoint.
pub const DEFAULT_TOKEN_URL: &str = "https://cloud.digitalocean.com/v1/oauth/token";
/// The revocation endpoint.
pub const DEFAULT_REVOKE_URL: &str = "https://cloud.digitalocean.com/v1/oauth/revoke";
/// The API base.
pub const DEFAULT_API_BASE_URL: &str = "https://api.digitalocean.com/v2";

/// What the server holds about DigitalOcean: the OAuth app and the endpoints. The endpoints
/// default to DigitalOcean's and are overridden only for tests (a fake on loopback).
#[derive(Clone)]
pub struct DigitalOceanSettings {
    /// The OAuth app's client id.
    pub client_id: String,
    /// The OAuth app's client secret.
    pub client_secret: SecretString,
    /// The scopes to ask for (`read write` by default). Custom scopes must also allow the cloud
    /// firewall calls: `firewall:create firewall:read firewall:delete`.
    pub scopes: Vec<String>,
    /// The authorization endpoint.
    pub auth_url: Url,
    /// The token endpoint.
    pub token_url: Url,
    /// The revocation endpoint.
    pub revoke_url: Url,
    /// The API base (`https://api.digitalocean.com/v2`).
    pub api_base_url: Url,
}

impl fmt::Debug for DigitalOceanSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DigitalOceanSettings")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[redacted]")
            .field("scopes", &self.scopes)
            .field("auth_url", &self.auth_url.as_str())
            .field("token_url", &self.token_url.as_str())
            .field("revoke_url", &self.revoke_url.as_str())
            .field("api_base_url", &self.api_base_url.as_str())
            .finish()
    }
}

/// Why the connector could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DigitalOceanBuildError {
    /// A setting is unusable; the text is safe to show.
    #[error("invalid DigitalOcean setting: {0}")]
    Invalid(String),
    /// The HTTP client could not start (the TLS stack).
    #[error("the HTTP client cannot start")]
    Client,
}

impl DigitalOceanSettings {
    /// Settings for `client_id` and `client_secret` with DigitalOcean's endpoints and the scopes
    /// `read write`.
    ///
    /// # Panics
    /// Never: the endpoints are constants.
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn new(client_id: impl Into<String>, client_secret: SecretString) -> Self {
        let url = |s: &str| Url::parse(s).expect("a constant URL");
        Self {
            client_id: client_id.into(),
            client_secret,
            scopes: vec!["read".to_owned(), "write".to_owned()],
            auth_url: url(DEFAULT_AUTH_URL),
            token_url: url(DEFAULT_TOKEN_URL),
            revoke_url: url(DEFAULT_REVOKE_URL),
            api_base_url: url(DEFAULT_API_BASE_URL),
        }
    }

    /// Checks the settings: a client id, at least one scope, endpoints that are `https` (or
    /// `http` on loopback).
    ///
    /// # Errors
    /// [`DigitalOceanBuildError::Invalid`] naming the setting.
    pub fn validate(&self) -> Result<(), DigitalOceanBuildError> {
        if self.client_id.trim().is_empty() {
            return Err(invalid("client_id is empty"));
        }
        if self.scopes.is_empty() || self.scopes.iter().any(|s| s.trim().is_empty()) {
            return Err(invalid("scopes must name at least one scope"));
        }
        for (name, url) in [
            ("auth_url", &self.auth_url),
            ("token_url", &self.token_url),
            ("revoke_url", &self.revoke_url),
            ("api_base_url", &self.api_base_url),
        ] {
            check_url(name, url)?;
        }
        Ok(())
    }
}

fn invalid(message: &str) -> DigitalOceanBuildError {
    DigitalOceanBuildError::Invalid(message.to_owned())
}

fn check_url(name: &str, url: &Url) -> Result<(), DigitalOceanBuildError> {
    if url.cannot_be_a_base() || url.host().is_none() {
        return Err(invalid(&format!("{name} is not an absolute URL")));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(&format!("{name} must not hold credentials")));
    }
    let loopback = match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(invalid(&format!(
            "{name} must be https (http is allowed on loopback only)"
        ))),
    }
}
