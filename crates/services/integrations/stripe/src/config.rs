//! The client's configuration (DT7a D3): the base URL, the key, the pinned API version and the
//! rate and retry settings.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use url::{Host, Url};

/// Stripe's API.
pub const DEFAULT_BASE_URL: &str = "https://api.stripe.com";

/// The API version the whole stack is built and tested against (ADR-0074 section 2).
pub const DEFAULT_API_VERSION: &str = "2024-11-20.acacia";

/// How hard one source is allowed to push (ADR-0074 section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RateProfile {
    /// A backfill: 15 calls a second.
    Backfill,
    /// Steady state (fetch on notify, sweeps): 5 calls a second.
    Steady,
}

impl RateProfile {
    /// The budget in calls per second.
    #[must_use]
    pub const fn per_second(self) -> u32 {
        match self {
            Self::Backfill => 15,
            Self::Steady => 5,
        }
    }
}

/// Retries with exponential backoff and full jitter (D7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Retries after the first attempt.
    pub max_retries: u32,
    /// The backoff of the first retry; it doubles each time.
    pub base_delay: Duration,
    /// The longest single backoff.
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
        }
    }
}

/// Why a configuration is refused. Messages never include the key or the URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// The base URL is not `https`, nor `http` on a loopback host.
    #[error("the base URL must be https (http only on a loopback host)")]
    InsecureBaseUrl,
    /// The base URL has no host, or carries credentials, a query or a fragment.
    #[error("the base URL must be a plain scheme://host[:port][/path]")]
    BadBaseUrl,
    /// The API key is empty.
    #[error("the API key is empty")]
    EmptyApiKey,
    /// The API version is empty.
    #[error("the API version is empty")]
    EmptyApiVersion,
    /// The gate key is empty.
    #[error("the gate key is empty")]
    EmptyGateKey,
    /// The retry delays are inconsistent (`base_delay` above `max_delay`).
    #[error("base_delay is longer than max_delay")]
    BadRetryPolicy,
}

/// Everything the client needs for one source.
#[derive(Clone)]
pub struct StripeClientConfig {
    /// Stripe's API, or the fake's address.
    pub base_url: Url,
    /// The secret or restricted key. Never shown by `Debug`.
    pub api_key: SecretString,
    /// Sent as `Stripe-Version` on every request.
    pub api_version: String,
    /// The limiter key, `stripe:<source key>` (one bucket per Stripe account).
    pub gate_key: String,
    /// The rate budget.
    pub profile: RateProfile,
    /// Retries.
    pub retry: RetryPolicy,
    /// The longest the client sleeps for a limit or a retry before it returns the error.
    pub max_wait: Duration,
}

impl StripeClientConfig {
    /// A configuration with the defaults: Stripe's API at the pinned version, the backfill
    /// profile, three retries, a 5 s `max_wait`.
    #[must_use]
    pub fn new(api_key: SecretString, gate_key: impl Into<String>) -> Self {
        Self {
            base_url: default_base_url(),
            api_key,
            api_version: DEFAULT_API_VERSION.to_owned(),
            gate_key: gate_key.into(),
            profile: RateProfile::Backfill,
            retry: RetryPolicy::default(),
            max_wait: Duration::from_secs(5),
        }
    }

    /// Checks the configuration: an `https` base URL (or `http` on a loopback host, the fake) so
    /// the key never travels in clear text, and non-empty key, version and gate key.
    ///
    /// # Errors
    /// The first [`ConfigError`] found.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let url = &self.base_url;
        match url.scheme() {
            "https" => {}
            "http" if is_loopback(url) => {}
            "http" => return Err(ConfigError::InsecureBaseUrl),
            _ => return Err(ConfigError::BadBaseUrl),
        }
        if url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(ConfigError::BadBaseUrl);
        }
        if self.api_key.expose_secret().is_empty() {
            return Err(ConfigError::EmptyApiKey);
        }
        if self.api_version.trim().is_empty() {
            return Err(ConfigError::EmptyApiVersion);
        }
        if self.gate_key.trim().is_empty() {
            return Err(ConfigError::EmptyGateKey);
        }
        if self.retry.base_delay > self.retry.max_delay {
            return Err(ConfigError::BadRetryPolicy);
        }
        Ok(())
    }
}

impl fmt::Debug for StripeClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StripeClientConfig")
            .field("base_url", &self.base_url.as_str())
            .field("api_key", &"<redacted>")
            .field("api_version", &self.api_version)
            .field("gate_key", &self.gate_key)
            .field("profile", &self.profile)
            .field("retry", &self.retry)
            .field("max_wait", &self.max_wait)
            .finish()
    }
}

fn default_base_url() -> Url {
    // The constant is a valid URL; a test proves it.
    #[allow(clippy::expect_used)]
    Url::parse(DEFAULT_BASE_URL).expect("DEFAULT_BASE_URL is a valid URL")
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk_test_dt7a_fake_key_0001";

    fn config() -> StripeClientConfig {
        StripeClientConfig::new(SecretString::from(KEY.to_owned()), "stripe:acme")
    }

    fn with_url(url: &str) -> StripeClientConfig {
        StripeClientConfig {
            base_url: Url::parse(url).unwrap(),
            ..config()
        }
    }

    #[test]
    fn defaults_are_the_documented_ones() {
        let c = config();
        assert_eq!(c.base_url.as_str(), "https://api.stripe.com/");
        assert_eq!(c.api_version, "2024-11-20.acacia");
        assert_eq!(c.gate_key, "stripe:acme");
        assert_eq!(c.profile, RateProfile::Backfill);
        assert_eq!(c.profile.per_second(), 15);
        assert_eq!(RateProfile::Steady.per_second(), 5);
        assert_eq!(c.retry.max_retries, 3);
        assert_eq!(c.retry.base_delay, Duration::from_millis(500));
        assert_eq!(c.retry.max_delay, Duration::from_secs(8));
        assert_eq!(c.max_wait, Duration::from_secs(5));
        assert_eq!(c.validate(), Ok(()));
    }

    #[test]
    fn base_url_must_be_https_or_http_on_loopback() {
        for ok in [
            "https://api.stripe.com",
            "https://stripe.example/proxy",
            "http://127.0.0.1:4010",
            "http://localhost:4010",
            "http://[::1]:4010",
        ] {
            assert_eq!(with_url(ok).validate(), Ok(()), "{ok}");
        }
        for insecure in [
            "http://api.stripe.com",
            "http://10.0.0.5:4010",
            "http://stripe.example",
        ] {
            assert_eq!(
                with_url(insecure).validate(),
                Err(ConfigError::InsecureBaseUrl),
                "{insecure}"
            );
        }
        for bad in [
            "ftp://stripe.example",
            "https://user:pw@stripe.example",
            "https://stripe.example/?x=1",
            "https://stripe.example/#f",
        ] {
            assert_eq!(
                with_url(bad).validate(),
                Err(ConfigError::BadBaseUrl),
                "{bad}"
            );
        }
    }

    #[test]
    fn empty_values_are_refused() {
        let c = StripeClientConfig {
            api_key: SecretString::from(String::new()),
            ..config()
        };
        assert_eq!(c.validate(), Err(ConfigError::EmptyApiKey));
        let c = StripeClientConfig {
            api_version: "  ".to_owned(),
            ..config()
        };
        assert_eq!(c.validate(), Err(ConfigError::EmptyApiVersion));
        let c = StripeClientConfig {
            gate_key: String::new(),
            ..config()
        };
        assert_eq!(c.validate(), Err(ConfigError::EmptyGateKey));
        let mut c = config();
        c.retry.base_delay = Duration::from_secs(9);
        assert_eq!(c.validate(), Err(ConfigError::BadRetryPolicy));
    }

    #[test]
    fn debug_never_shows_the_key() {
        let shown = format!("{:?}", config());
        assert!(!shown.contains(KEY), "{shown}");
        assert!(!shown.contains("sk_test"), "{shown}");
        assert!(shown.contains("redacted"));
        assert!(shown.contains("stripe:acme"));
    }

    #[test]
    fn config_errors_carry_no_input() {
        let e = with_url("http://secret-host.example")
            .validate()
            .unwrap_err();
        assert!(!e.to_string().contains("secret-host"));
    }
}
