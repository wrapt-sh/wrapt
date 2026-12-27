//! The origin guard (plan D6): refuses to start when an `http` origin would be reachable beyond
//! this Mac.
//!
//! Errors name the rule that failed, never a configuration value.

use std::net::SocketAddr;
use std::path::Path;

use url::{Host, Url};

use crate::config::IdentityConfig;
use crate::error::IdentityError;

/// The environment name in which `http://localhost` is allowed.
pub const DEVELOPMENT: &str = "development";

/// The environment name of a self-hosted server (ADR-0116): production-strict, with one guarded
/// exception: an `http` loopback origin (see [`check`]).
pub const SELFHOST: &str = "selfhost";

/// What the process knows about where it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeEnv {
    /// The environment name (`WRAPT_ENV`): `development`, `staging`, `production`, ...
    pub env_name: String,
    /// Every address the HTTP listeners are bound to.
    pub listen_addrs: Vec<SocketAddr>,
    /// Whether the process runs in a container (see [`running_in_container`]).
    pub in_container: bool,
}

/// Checks `config` against `env`.
///
/// * An `http` public origin is allowed only for `localhost`, `127.0.0.1` or `[::1]`, and only in
///   `development`, or in `selfhost` when every listen address is loopback (loopback or
///   unspecified inside a container); `https` is allowed anywhere; other schemes are refused.
///
/// # Errors
/// [`IdentityError::InsecureOrigin`].
pub fn check(config: &IdentityConfig, env: &RuntimeEnv) -> Result<(), IdentityError> {
    let development = env.env_name == DEVELOPMENT;
    let local_http = development || (env.env_name == SELFHOST && selfhost_reachable_here(env));
    check_origin(&config.public_origin, local_http)
}

/// The selfhost exception: at least one listen address, all loopback, or loopback or unspecified
/// inside a container.
fn selfhost_reachable_here(env: &RuntimeEnv) -> bool {
    !env.listen_addrs.is_empty()
        && env
            .listen_addrs
            .iter()
            .all(|a| a.ip().is_loopback() || (env.in_container && a.ip().is_unspecified()))
}

fn check_origin(origin: &Url, local_http: bool) -> Result<(), IdentityError> {
    match origin.scheme() {
        "https" => Ok(()),
        "http" if local_http && is_loopback_host(origin) => Ok(()),
        _ => Err(IdentityError::InsecureOrigin),
    }
}

fn is_loopback_host(origin: &Url) -> bool {
    match origin.host() {
        Some(Host::Domain(d)) => d == "localhost",
        Some(Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    }
}

/// Whether this process runs in a container: `/.dockerenv` or `/run/.containerenv` exists.
#[must_use]
pub fn running_in_container() -> bool {
    running_in_container_at(Path::new("/"))
}

/// [`running_in_container`] with the filesystem root injected, for tests.
#[must_use]
pub fn running_in_container_at(root: &Path) -> bool {
    root.join(".dockerenv").exists() || root.join("run/.containerenv").exists()
}
