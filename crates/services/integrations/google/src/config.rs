//! The server's settings for the Google connector (SV3b D7).

use std::fmt;

use secrecy::SecretString;
use url::{Host, Url};

/// What the server holds about Google: the OAuth client and the endpoints. The endpoints default
/// to Google's and are overridden only for tests (a fake Google on loopback).
#[derive(Clone)]
pub struct GoogleSettings {
    /// The OAuth client id.
    pub client_id: String,
    /// The OAuth client secret.
    pub client_secret: SecretString,
    /// The Calendar API base (`https://www.googleapis.com`).
    pub api_base_url: Url,
    /// The Meet REST API base (`https://meet.googleapis.com`).
    pub meet_base_url: Url,
    /// The Drive API base (`https://www.googleapis.com`).
    pub drive_base_url: Url,
    /// The authorization endpoint.
    pub auth_url: Url,
    /// The token endpoint.
    pub token_url: Url,
    /// The revocation endpoint.
    pub revoke_url: Url,
    /// The OpenID Connect `userinfo` endpoint.
    pub userinfo_url: Url,
    /// The public base URL push channels point at; without it only polling runs.
    pub push_base_url: Option<Url>,
    /// How many days of past events a full listing reads.
    pub backfill_days: u32,
    /// `maxResults` of a listing request (250 by default; tests shrink it to force paging).
    pub page_size: u32,
}

impl fmt::Debug for GoogleSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleSettings")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[redacted]")
            .field("api_base_url", &self.api_base_url.as_str())
            .field("meet_base_url", &self.meet_base_url.as_str())
            .field("drive_base_url", &self.drive_base_url.as_str())
            .field("auth_url", &self.auth_url.as_str())
            .field("token_url", &self.token_url.as_str())
            .field("revoke_url", &self.revoke_url.as_str())
            .field("userinfo_url", &self.userinfo_url.as_str())
            .field(
                "push_base_url",
                &self.push_base_url.as_ref().map(Url::as_str),
            )
            .field("backfill_days", &self.backfill_days)
            .field("page_size", &self.page_size)
            .finish()
    }
}

/// Why the connector could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GoogleBuildError {
    /// A setting is unusable; the text is safe to show.
    #[error("invalid Google setting: {0}")]
    Invalid(String),
    /// The HTTP client could not start (the TLS stack).
    #[error("the HTTP client cannot start")]
    Client,
}

impl GoogleSettings {
    /// Settings for `client_id` and `client_secret` with Google's endpoints and the default
    /// backfill of 90 days.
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
            api_base_url: url("https://www.googleapis.com"),
            meet_base_url: url("https://meet.googleapis.com"),
            drive_base_url: url("https://www.googleapis.com"),
            auth_url: url("https://accounts.google.com/o/oauth2/v2/auth"),
            token_url: url("https://oauth2.googleapis.com/token"),
            revoke_url: url("https://oauth2.googleapis.com/revoke"),
            userinfo_url: url("https://openidconnect.googleapis.com/v1/userinfo"),
            push_base_url: None,
            backfill_days: 90,
            page_size: 250,
        }
    }

    /// Checks the settings: a client id, endpoints that are `https` (or `http` on loopback), a
    /// push base that is `https`, a backfill of 1 to 365 days.
    ///
    /// # Errors
    /// [`GoogleBuildError::Invalid`] naming the setting.
    pub fn validate(&self) -> Result<(), GoogleBuildError> {
        if self.client_id.trim().is_empty() {
            return Err(invalid("client_id is empty"));
        }
        for (name, url) in [
            ("api_base_url", &self.api_base_url),
            ("meet_base_url", &self.meet_base_url),
            ("drive_base_url", &self.drive_base_url),
            ("auth_url", &self.auth_url),
            ("token_url", &self.token_url),
            ("revoke_url", &self.revoke_url),
            ("userinfo_url", &self.userinfo_url),
        ] {
            check_url(name, url, true)?;
        }
        if let Some(push) = &self.push_base_url {
            check_url("push_base_url", push, false)?;
        }
        if !(1..=365).contains(&self.backfill_days) {
            return Err(invalid("backfill_days must be 1 to 365"));
        }
        if !(1..=2500).contains(&self.page_size) {
            return Err(invalid("page_size must be 1 to 2500"));
        }
        Ok(())
    }
}

fn invalid(message: &str) -> GoogleBuildError {
    GoogleBuildError::Invalid(message.to_owned())
}

fn check_url(name: &str, url: &Url, loopback_http: bool) -> Result<(), GoogleBuildError> {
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
        "http" if loopback && loopback_http => Ok(()),
        "http" if loopback_http => Err(invalid(&format!(
            "{name} must be https (http is allowed on loopback only)"
        ))),
        _ => Err(invalid(&format!("{name} must be https"))),
    }
}
