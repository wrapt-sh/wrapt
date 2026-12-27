//! Configuration (AG3 plan D6, D9, D12): listen addresses, the core, the service-account token,
//! the injecting routes' domain and the poll intervals. Loaded through `wrapt-config`
//! (`[egress]` and `[telemetry]`, `WRAPT__EGRESS__*` variables); the token is a [`Secret`], so
//! neither `Debug` nor the effective configuration shows it.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use garde::Validate;
use serde::{Deserialize, Serialize};
use wrapt_config::{ConfigError, Loader, Secret};
use wrapt_egress_api::Host;
use wrapt_telemetry::TelemetryConfig;

/// The longest the directory may go unrefreshed (ADR-0055 section 1, the TTL ceiling).
pub const DIRECTORY_POLL_CEILING_MS: u64 = 5_000;

/// The whole file: `[egress]` and `[telemetry]`. Other sections are ignored, so the root
/// `config/` directory can be shared.
#[derive(Debug, Deserialize, Serialize, Validate)]
pub struct EgressConfig {
    /// The egress tier.
    #[garde(dive)]
    pub egress: Settings,
    /// Logging.
    #[serde(default)]
    #[garde(skip)]
    pub telemetry: TelemetryConfig,
}

impl EgressConfig {
    /// Loads and validates the configuration from the process environment and the config directory.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] when a file is missing or malformed or a value is out of range.
    pub fn load(loader: &Loader) -> Result<Self, ConfigError> {
        loader.load()
    }
}

/// The `[egress]` section.
#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Where the CONNECT and plain-HTTP forward proxy listens (3128).
    #[garde(skip)]
    pub proxy_listen: SocketAddr,
    /// Where the injecting `mcp.` and named routes listen (plain HTTP, ADR-0092).
    #[garde(skip)]
    pub inject_listen: SocketAddr,
    /// The core's sandbox listener, for the internal routes and `/mcp`.
    #[garde(custom(http_url))]
    pub core_url: String,
    /// The egress service account's token (`hrn_sat_...`).
    #[garde(skip)]
    pub service_token: Secret,
    /// The domain of the injecting routes: `mcp.<domain>` and `<name>.<domain>`.
    #[garde(custom(domain_name))]
    pub domain: String,
    /// The named injecting routes (OS7d-1): `<name>.<domain>` puts the credential on the request
    /// and forwards it to `base_url`.
    #[serde(default)]
    #[garde(custom(routes_valid))]
    pub routes: BTreeMap<String, RouteSettings>,
    /// How often the directory is polled; at most 5000 (ADR-0055 TTL).
    #[garde(range(min = 20, max = 5000))]
    pub directory_poll_ms: u64,
    /// How often a bound sandbox's session is refreshed; at most 30000 (ADR-0009: broker pull in
    /// 30 s or less). Missing sessions are retried sooner.
    #[garde(range(min = 20, max = 30_000))]
    pub session_poll_ms: u64,
    /// The dial timeout for upstream connections.
    #[garde(range(min = 50, max = 60_000))]
    pub connect_timeout_ms: u64,
    /// How often queued records are posted to the core.
    #[garde(range(min = 10, max = 60_000))]
    pub records_flush_ms: u64,
    /// The most records held while the core is slow or down; the oldest are dropped, counted.
    #[garde(range(min = 1, max = 1_000_000))]
    pub records_queue_capacity: usize,
}

/// One entry of `[egress.routes]`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RouteSettings {
    /// The upstream the route forwards to.
    pub base_url: String,
    /// The credential id the route injects and is granted by; the route's name when absent.
    #[serde(default)]
    pub credential: Option<String>,
}

/// One injecting route: the host, the credential it injects and where it forwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedRoute {
    /// The route's name (the first label of its host).
    pub name: String,
    /// The host it answers, `<name>.<domain>`.
    pub host: String,
    /// The credential id it injects and is granted by.
    pub credential: String,
    /// The upstream.
    pub base_url: String,
}

fn routes_valid(routes: &BTreeMap<String, RouteSettings>, _: &()) -> garde::Result {
    for (name, route) in routes {
        let label_ok = !name.is_empty()
            && name.len() <= 63
            && name != "mcp"
            && !name.starts_with('-')
            && !name.ends_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !label_ok {
            return Err(garde::Error::new(
                "a route name is a lower-case DNS label other than `mcp`",
            ));
        }
        http_url(&route.base_url, &())?;
        if let Some(id) = &route.credential
            && !(!id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
        {
            return Err(garde::Error::new(
                "a credential id is letters, digits, `.`, `_` and `-`",
            ));
        }
    }
    Ok(())
}

fn http_url(value: &str, _: &()) -> garde::Result {
    let ok = (value.starts_with("http://") || value.starts_with("https://"))
        && value.len() > "https://".len();
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new("must be an http:// or https:// URL"))
    }
}

fn domain_name(value: &str, _: &()) -> garde::Result {
    match Host::parse(value) {
        Ok(h) if h.as_str() == value => Ok(()),
        _ => Err(garde::Error::new(
            "must be a lower-case DNS name with at least two labels",
        )),
    }
}

impl Settings {
    /// Settings with the shipped defaults for everything but the three required values.
    #[must_use]
    pub fn new(core_url: &str, service_token: &str, domain: &str) -> Self {
        Self {
            proxy_listen: SocketAddr::from(([0, 0, 0, 0], 3128)),
            inject_listen: SocketAddr::from(([0, 0, 0, 0], 80)),
            core_url: core_url.trim_end_matches('/').to_owned(),
            service_token: Secret::new(service_token),
            domain: domain.to_owned(),
            routes: BTreeMap::new(),
            directory_poll_ms: 2_000,
            session_poll_ms: 30_000,
            connect_timeout_ms: 10_000,
            records_flush_ms: 2_000,
            records_queue_capacity: 10_000,
        }
    }

    /// Checks every range and format, the 5 s directory ceiling included. [`crate::start`] calls
    /// this too, so programmatic settings cannot exceed the ceiling either.
    ///
    /// # Errors
    ///
    /// The garde report as text.
    pub fn check(&self) -> Result<(), String> {
        self.validate().map_err(|r| {
            r.iter()
                .map(|(p, e)| format!("{p}: {e}"))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    pub(crate) fn directory_poll(&self) -> Duration {
        Duration::from_millis(self.directory_poll_ms)
    }

    pub(crate) fn session_poll(&self) -> Duration {
        Duration::from_millis(self.session_poll_ms)
    }

    pub(crate) fn connect_timeout(&self) -> Duration {
        Duration::from_millis(self.connect_timeout_ms)
    }

    pub(crate) fn records_flush(&self) -> Duration {
        Duration::from_millis(self.records_flush_ms)
    }

    pub(crate) fn mcp_host(&self) -> String {
        format!("mcp.{}", self.domain)
    }

    /// The injecting routes besides `mcp.`, by name.
    #[must_use]
    pub fn route_table(&self) -> Vec<NamedRoute> {
        self.routes
            .iter()
            .map(|(name, route)| NamedRoute {
                name: name.clone(),
                host: format!("{name}.{}", self.domain),
                credential: route.credential.clone().unwrap_or_else(|| name.clone()),
                base_url: route.base_url.clone(),
            })
            .collect()
    }
}
