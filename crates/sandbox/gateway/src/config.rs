//! Layered `[gateway]` configuration. Credentials use `Secret` throughout.

use garde::Validate;
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::PathBuf};
use wrapt_config::{ConfigError, Loader, Secret};
use wrapt_telemetry::TelemetryConfig;

/// Gateway and telemetry configuration, loaded with `WRAPT__GATEWAY__*` overrides.
#[derive(Debug, Deserialize, Serialize, Validate)]
pub struct GatewayConfig {
    /// Listener, core and tunnel settings.
    #[garde(custom(valid_settings))]
    pub gateway: Settings,
    /// Structured logging settings.
    #[serde(default)]
    #[garde(skip)]
    pub telemetry: TelemetryConfig,
}

impl GatewayConfig {
    /// Loads and validates files and environment through the shared loader.
    /// # Errors
    /// Missing, malformed or invalid configuration (without secret values).
    pub fn load(loader: &Loader) -> Result<Self, ConfigError> {
        loader.load()
    }
}

/// The flat `[gateway]` section; defaults are documented in `config/default.toml`.
#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Browser HTTP and WebSocket listener.
    #[garde(skip)]
    pub public_listen: SocketAddr,
    /// mTLS gRPC listener.
    #[garde(skip)]
    pub tunnel_listen: SocketAddr,
    /// Exact app origin used by browser authorization.
    #[garde(custom(http_url))]
    pub app_origin: String,
    /// Deployment environment (`development`, `test`, `staging`, `production` or `selfhost`);
    /// development listeners must be loopback.
    #[garde(custom(valid_environment))]
    pub environment: String,
    /// Base URL of the core's sandbox listener.
    #[garde(custom(http_url))]
    pub core_url: String,
    /// Gateway service-account credential, redacted from serialization and Debug.
    #[garde(skip)]
    pub core_token: Secret,
    /// Directory containing the tunnel CA certificate and private key.
    #[garde(skip)]
    pub tunnel_ca_dir: PathBuf,
    /// The gateway presents a certificate for `tunnel.<tunnel_domain>`.
    #[garde(custom(domain))]
    pub tunnel_domain: String,
    /// Preview domain, optionally with the development listener port.
    #[garde(length(min = 1))]
    pub preview_domain: String,
    /// Browser-facing preview scheme; HTTPS is mandatory outside development/tests.
    #[serde(default = "default_preview_scheme")]
    #[garde(skip)]
    pub preview_scheme: String,
}

impl Settings {
    /// Validates settings supplied by either configuration or a library caller.
    /// # Errors
    /// Invalid fields, an empty credential or non-loopback development listener.
    pub fn check(&self) -> Result<(), String> {
        self.validate().map_err(|report| report.to_string())?;
        if self.environment == "development"
            && (!self.public_listen.ip().is_loopback() || !self.tunnel_listen.ip().is_loopback())
        {
            return Err("development requires loopback public_listen and tunnel_listen".into());
        }
        if self.core_token.expose().is_empty() {
            return Err("core_token is required".into());
        }
        if self.tunnel_ca_dir.as_os_str().is_empty() {
            return Err("tunnel_ca_dir is required".into());
        }
        if !matches!(self.preview_scheme.as_str(), "http" | "https")
            || (self.preview_scheme == "http"
                && !matches!(self.environment.as_str(), "development" | "test"))
        {
            return Err("preview_scheme must be https (http only in development/tests)".into());
        }
        Ok(())
    }
}

fn default_preview_scheme() -> String {
    "https".into()
}

fn valid_settings(settings: &Settings, _: &()) -> garde::Result {
    settings.check().map_err(garde::Error::new)
}
fn http_url(value: &str, _: &()) -> garde::Result {
    let valid = reqwest::Url::parse(value).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    });
    if valid {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be an HTTP(S) URL without credentials, query or fragment",
        ))
    }
}
/// `selfhost` is the server's own environment on a native installation, where the server
/// supervises a gateway beside the managed local runner (LC1); it has production's rules.
fn valid_environment(value: &str, _: &()) -> garde::Result {
    if matches!(
        value,
        "development" | "test" | "staging" | "production" | "selfhost"
    ) {
        Ok(())
    } else {
        Err(garde::Error::new("unknown environment"))
    }
}
fn domain(value: &str, _: &()) -> garde::Result {
    if value.len() <= 253
        && value.contains('.')
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    {
        Ok(())
    } else {
        Err(garde::Error::new("must be a lower-case DNS domain"))
    }
}
