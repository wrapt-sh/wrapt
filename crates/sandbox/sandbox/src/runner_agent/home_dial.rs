//! D7: after the cutover the machine's own runner dials the Wrapt it hosts on loopback, with
//! the Wrapt's domain as the TLS server name and `Host`: the machine may not resolve or reach
//! its own public address, and the inner pinned mutual TLS decides who answers.

use std::net::SocketAddr;

use super::home::HomeAgent;

impl HomeAgent {
    /// The loopback address to dial for `core_url` and the grant id of the install it dials,
    /// when the URL's host is the domain of a `ready` install this machine ran that Wrapt has
    /// not left (and its port is the loopback port); `None` dials as before. The grant binds a
    /// `moved` answer on this connection to that one install (OV4g4 D1a).
    #[must_use]
    pub(super) fn loopback_install(&self, core_url: &str) -> Option<(SocketAddr, String)> {
        let url = reqwest::Url::parse(core_url).ok()?;
        if url.scheme() != "https" {
            return None;
        }
        let host = url.host_str()?;
        let port = self.tuning.loopback_port;
        if url.port_or_known_default() != Some(port) {
            return None;
        }
        self.ready_installs()
            .into_iter()
            .find(|e| {
                e.domain
                    .as_deref()
                    .is_some_and(|domain| domain.eq_ignore_ascii_case(host))
            })
            .map(|e| (SocketAddr::from(([127, 0, 0, 1], port)), e.grant))
    }
}
