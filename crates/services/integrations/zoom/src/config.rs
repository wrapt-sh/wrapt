//! The connector's settings: the Server-to-Server OAuth app's credentials and endpoints. They are
//! static app secrets from server configuration (`[integrations.zoom]`); the client secret is
//! never stored as a connection credential.

use std::fmt;

use secrecy::SecretString;
use url::{Host, Url};

/// The default `backfill_days`.
pub const DEFAULT_BACKFILL_DAYS: i64 = 30;

/// What the connector needs from `[integrations.zoom]`.
#[derive(Clone)]
pub struct ZoomSettings {
    /// The Zoom account id of the app.
    pub account_id: String,
    /// The app's client id.
    pub client_id: String,
    /// The app's client secret.
    pub client_secret: SecretString,
    /// The REST API's base URL (`https://api.zoom.us`).
    pub base_url: Url,
    /// The OAuth host that mints tokens (`https://zoom.us`).
    pub oauth_url: Url,
    /// How far back a backfill, a reconcile and a catch-up read (days).
    pub backfill_days: i64,
}

impl ZoomSettings {
    /// Settings with Zoom's public endpoints and the default window.
    ///
    /// # Panics
    /// Never: the constant URLs parse.
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn new(account_id: String, client_id: String, client_secret: SecretString) -> Self {
        Self {
            account_id,
            client_id,
            client_secret,
            base_url: Url::parse("https://api.zoom.us").expect("a constant URL"),
            oauth_url: Url::parse("https://zoom.us").expect("a constant URL"),
            backfill_days: DEFAULT_BACKFILL_DAYS,
        }
    }

    /// Checks both URLs and the window.
    ///
    /// # Errors
    /// A short reason, safe to show.
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_base_url(&self.base_url)?;
        validate_base_url(&self.oauth_url)?;
        if !(1..=365).contains(&self.backfill_days) {
            return Err("backfill_days must be from 1 to 365");
        }
        Ok(())
    }
}

impl fmt::Debug for ZoomSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ZoomSettings")
            .field("base_url", &self.base_url.as_str())
            .field("oauth_url", &self.oauth_url.as_str())
            .field("backfill_days", &self.backfill_days)
            .finish_non_exhaustive()
    }
}

/// Whether `url` is loopback (`localhost` or a loopback address).
#[must_use]
pub fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Checks a URL the connector will call: absolute, `https`, or `http` on a loopback host (the
/// fake in tests), without credentials. The same rule as `[integrations.zoom]` in the core.
///
/// # Errors
/// A short reason, safe to show.
pub fn validate_base_url(url: &Url) -> Result<(), &'static str> {
    if url.cannot_be_a_base() || url.host().is_none() {
        return Err("the URL is not an absolute URL");
    }
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(url) => {}
        "http" => return Err("the URL must be https (http is allowed on loopback only)"),
        _ => return Err("the URL must be https"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the URL must not hold credentials");
    }
    Ok(())
}
