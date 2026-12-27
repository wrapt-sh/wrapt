//! The forwarded client address on a sandbox listener behind a proxy (OV4g-P D4).

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Request};
use ipnet::IpNet;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// The header a proxy sends on the runner paths to prove it is the proxy.
pub const PROXY_KEY_HEADER: &str = "x-wrapt-proxy-key";

/// What a listener with `trusted_proxy_hops = 0` takes from a proven proxy: on exactly `paths`,
/// the client address is the `X-Forwarded-For` entry `hops` places from the right.
#[derive(Debug, Clone)]
pub struct ProxiedPaths {
    pub(crate) paths: Vec<String>,
    pub(crate) key_sha256: Option<[u8; 32]>,
    pub(crate) peers: Vec<IpNet>,
    pub(crate) hops: u8,
}

impl ProxiedPaths {
    /// The exact `paths`, the SHA-256 of the proxy key, the peer networks that are the proxy,
    /// and the entry from the right (at least 1).
    #[must_use]
    pub fn new<I, S>(paths: I, key_sha256: Option<[u8; 32]>, peers: Vec<IpNet>, hops: u8) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            paths: paths.into_iter().map(Into::into).collect(),
            key_sha256,
            peers,
            hops: hops.max(1),
        }
    }
}

/// Marks a request that must get the standard 404 problem before routing: a request from a
/// proven proxy whose path is not one of the exact paths, and a request over a runner link
/// whose method and path are not on the link's allow-list. A layer inside the request-context
/// and security-header layers answers it, so the body, headers and request id are those of any
/// unknown path. Insert it into a request's extensions; nothing else is needed.
#[derive(Debug, Clone, Copy)]
pub struct OffPath;

impl ProxiedPaths {
    /// Applies the rules of OV4g-P D4 to `req`, in the outermost layer.
    pub(crate) fn apply(&self, req: &mut Request) {
        // The key never reaches an inner layer, a handler or a log, whatever came of the proof.
        let key = req.headers_mut().remove(PROXY_KEY_HEADER);
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        let by_key = key.is_some_and(|value| self.key_matches(value.as_bytes()));
        let by_peer = peer.is_some_and(|p| self.peer_is_proxy(&p));
        if !(by_key || by_peer) {
            return;
        }
        if !self.paths.iter().any(|p| p == req.uri().path()) {
            req.extensions_mut().insert(OffPath);
            return;
        }
        if let Some(ip) = crate::layers::forwarded_ip(req.headers(), self.hops) {
            let port = peer.map_or(0, |p| p.port());
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(ip, port)));
        }
    }

    /// The SHA-256 of `presented` equals the configured one, compared in constant time.
    fn key_matches(&self, presented: &[u8]) -> bool {
        let Some(expected) = &self.key_sha256 else {
            return false;
        };
        let digest: [u8; 32] = Sha256::digest(presented).into();
        digest.ct_eq(expected).into()
    }

    /// The peer is in a configured network and is not loopback: the link hub forwards
    /// sandboxes' streams to this listener from loopback, so loopback is never the proxy.
    fn peer_is_proxy(&self, peer: &SocketAddr) -> bool {
        let ip = peer.ip().to_canonical();
        !ip.is_loopback() && self.peers.iter().any(|net| net.contains(&ip))
    }
}
