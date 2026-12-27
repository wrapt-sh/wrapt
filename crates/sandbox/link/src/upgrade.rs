//! The HTTP upgrade a runner uses to dial Wrapt (D6, D8): `GET /api/internal/runner-link/v1`
//! with `Connection: upgrade` and `Upgrade: wrapt-link`, answered `101`. The pinned TLS then
//! runs inside the upgraded connection.

use std::time::Duration;

use crate::error::LinkError;

/// The route Wrapt serves the upgrade on.
pub const UPGRADE_PATH: &str = "/api/internal/runner-link/v1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// How the outer TLS of an `https` upgrade is verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpgradeTls {
    /// The certificate must chain to a public root (the default).
    #[default]
    PublicChain,
    /// Any certificate: only for an origin a `moved` notice named with `local_certificate`
    /// (a home network's own authority). The inner pinned mutual TLS is what authenticates
    /// Wrapt, whatever the outer certificate is.
    AnyCertificate,
}

/// Dials `core_url` and upgrades the connection. Plain `http` is refused unless the host is
/// loopback (tests, one-computer development).
///
/// # Errors
/// [`LinkError::InsecureUrl`], [`LinkError::UpgradeRefused`] or a transport error.
pub async fn upgrade_dial(core_url: &str) -> Result<reqwest::Upgraded, LinkError> {
    upgrade_dial_with(core_url, UpgradeTls::PublicChain).await
}

/// [`upgrade_dial`] with a choice for the outer TLS.
///
/// # Errors
/// As [`upgrade_dial`].
pub async fn upgrade_dial_with(
    core_url: &str,
    outer: UpgradeTls,
) -> Result<reqwest::Upgraded, LinkError> {
    upgrade_dial_via(core_url, outer, None).await
}

/// [`upgrade_dial_with`] with an optional connect address: when `connect` is set, TCP goes to
/// that address while the TLS server name and the `Host` header still come from `core_url`
/// (a machine dialing the Wrapt it hosts itself, on loopback; plan D7). The port of `connect`
/// must be the URL's port (the URL's scheme default when it has none).
///
/// # Errors
/// As [`upgrade_dial`]; [`LinkError::Protocol`] when the ports differ.
pub async fn upgrade_dial_via(
    core_url: &str,
    outer: UpgradeTls,
    connect: Option<std::net::SocketAddr>,
) -> Result<reqwest::Upgraded, LinkError> {
    let mut url = reqwest::Url::parse(core_url).map_err(|_| LinkError::InsecureUrl)?;
    let host = url.host_str().ok_or(LinkError::InsecureUrl)?.to_owned();
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(&host) => {}
        _ => return Err(LinkError::InsecureUrl),
    }
    let base = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{base}{UPGRADE_PATH}"));
    // reqwest's rustls needs a process-wide provider; the workspace uses ring everywhere. An
    // error only says one is already installed.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::Client::builder()
        .http1_only()
        .connect_timeout(CONNECT_TIMEOUT)
        .danger_accept_invalid_certs(outer == UpgradeTls::AnyCertificate);
    if let Some(addr) = connect {
        if url.port_or_known_default() != Some(addr.port()) {
            return Err(LinkError::Protocol(
                "the connect address names another port than the URL".into(),
            ));
        }
        builder = builder.resolve(&host, addr);
    }
    let client = builder
        .build()
        .map_err(|e| LinkError::Protocol(e.to_string()))?;
    let response = client
        .get(url)
        .header(reqwest::header::CONNECTION, "upgrade")
        .header(reqwest::header::UPGRADE, "wrapt-link")
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                LinkError::Timeout
            } else {
                LinkError::Io(std::io::Error::other(e.to_string()))
            }
        })?;
    if response.status().as_u16() != 101 {
        return Err(LinkError::UpgradeRefused(response.status().as_u16()));
    }
    response
        .upgrade()
        .await
        .map_err(|e| LinkError::Protocol(e.to_string()))
}
