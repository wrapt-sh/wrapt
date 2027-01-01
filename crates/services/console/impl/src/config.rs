//! Console runtime configuration. Secret material is redacted by `Secret`.
use crate::ConsoleError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_config::Secret;

/// `[console.ssh]`.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SshConfig {
    /// OpenSSH Ed25519 private CA key; configured through the secret environment layer.
    pub ca_key: Option<Secret>,
}
impl Clone for SshConfig {
    fn clone(&self) -> Self {
        Self {
            ca_key: self
                .ca_key
                .as_ref()
                .map(|s| Secret::new(s.expose().to_owned())),
        }
    }
}

/// `[console]`. No gateway or preview endpoint is implicitly enabled.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConsoleConfig {
    /// Gateway WebSocket origin, without `/console` or `/ssh`.
    pub gateway_url: Option<String>,
    /// Without a `gateway_url`, the server runs the gateway itself, for the terminal only: no SSH
    /// and no previews.
    pub managed: bool,
    /// Separate private preview domain, including the listener port in development.
    pub preview_domain: Option<String>,
    /// HTTPS, or HTTP in development only.
    pub preview_scheme: String,
    /// Service account ids allowed through the sandbox listener's gateway gate. A TOML list, or
    /// comma-separated ids, because an environment variable cannot express a list.
    #[serde(deserialize_with = "uuid_list")]
    pub gateway_accounts: Vec<Uuid>,
    /// SSH certificate signing configuration.
    pub ssh: SshConfig,
    /// Retention of recording chunks after their end time.
    pub recordings_retention_days: u32,
    /// The gateway the server supervises beside the managed local runner, `ws://<console_listen>`
    /// (ADR-0117, LC1). Derived from `[runners.managed]` by the server, never read from
    /// `[console]`; a thread on that runner gets it instead of `gateway_url`.
    #[serde(skip)]
    pub local_gateway_url: Option<String>,
}

impl Default for ConsoleConfig {
    fn default() -> Self {
        Self {
            gateway_url: None,
            managed: false,
            preview_domain: None,
            preview_scheme: "https".into(),
            gateway_accounts: vec![],
            ssh: SshConfig::default(),
            recordings_retention_days: 365,
            local_gateway_url: None,
        }
    }
}

/// Accepts a list of ids or one comma-separated string of ids (blank entries are skipped).
fn uuid_list<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Uuid>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Ids {
        List(Vec<Uuid>),
        Text(String),
    }
    match Ids::deserialize(deserializer)? {
        Ids::List(ids) => Ok(ids),
        Ids::Text(text) => text
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| {
                Uuid::parse_str(id).map_err(|_| {
                    serde::de::Error::custom("console.gateway_accounts must list UUIDs")
                })
            })
            .collect(),
    }
}

impl ConsoleConfig {
    /// Checks environment-sensitive configuration without echoing values.
    /// # Errors
    /// Invalid preview scheme, domain, gateway URL or retention.
    pub fn check(&self, development: bool) -> Result<(), ConsoleError> {
        if self.preview_scheme != "https" && !(development && self.preview_scheme == "http") {
            return Err(ConsoleError::config(
                "console.preview_scheme must be https outside development",
            ));
        }
        if self.preview_domain.as_ref().is_some_and(|d| {
            d.is_empty()
                || d.chars()
                    .any(|c| c.is_control() || c.is_whitespace() || "/\\?#@".contains(c))
        }) {
            return Err(ConsoleError::config(
                "console.preview_domain must be a domain with an optional port",
            ));
        }
        if self.gateway_url.as_ref().is_some_and(|u| {
            !(u.starts_with("ws://") || u.starts_with("wss://")) || u.chars().any(char::is_control)
        }) {
            return Err(ConsoleError::config(
                "console.gateway_url must be a WebSocket URL",
            ));
        }
        if self.recordings_retention_days == 0 {
            return Err(ConsoleError::config(
                "console.recordings_retention_days must be positive",
            ));
        }
        Ok(())
    }
}
