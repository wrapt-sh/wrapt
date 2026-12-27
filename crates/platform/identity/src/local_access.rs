//! The proven-local rule (OV1b plan D1): whether a request provably comes from the computer the
//! instance runs on. [`proven_local`] is the one function every caller uses.
//!
//! A request is proven local when every one of these holds:
//!
//! 1. `[identity.local_access] enabled` is true (the default);
//! 2. the public origin's host is `localhost`, `127.0.0.1` or `[::1]`;
//! 3. there is exactly one `Host` header and it equals the public origin's host and port (this
//!    stops DNS rebinding); a request URI with an authority must match too;
//! 4. an `Origin` header, when present and not `null`, equals the public origin;
//! 5. a `Sec-Fetch-Site` header, when present, is `same-origin` or `none`;
//! 6. none of `Forwarded`, `X-Forwarded-For`, `X-Forwarded-Host` or `X-Real-IP` is present;
//! 7. the connection is local: the TCP peer is a loopback address, or the process runs in a
//!    container and `published_bind` is a loopback address (Docker's port publisher connects from
//!    an address that differs by platform, so the peer is not checked then).
//!
//! A refusal is only `false`: nothing here logs request details.

use std::net::{IpAddr, SocketAddr};

use axum::extract::ConnectInfo;
use http::header::{self, HeaderName};
use http::request::Parts;
use http::uri::Authority;
use url::{Host, Url};

use crate::config::LocalAccessConfig;

/// Headers that say the request went through a proxy.
const FORWARDING: [HeaderName; 4] = [
    header::FORWARDED,
    HeaderName::from_static("x-forwarded-for"),
    HeaderName::from_static("x-forwarded-host"),
    HeaderName::from_static("x-real-ip"),
];

/// The settings of the rule, fixed when the identity service starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAccess {
    enabled: bool,
    /// The public origin serialized, when its host is a loopback name or address.
    origin: Option<String>,
    /// The public origin's host (lowercase, an IPv6 address in brackets) and port.
    authority: Option<(String, u16)>,
    in_container: bool,
    published_loopback: bool,
}

impl LocalAccess {
    /// Whether the public origin's host is `localhost`, `127.0.0.1` or `[::1]`: Wrapt runs on
    /// this computer (rule 2 above). Single-user mode needs it (plan 2026-12-17-admin-menu-groups
    /// D4); a move to a server changes the public origin, which ends it.
    #[must_use]
    pub const fn public_origin_loopback(&self) -> bool {
        self.origin.is_some()
    }

    /// Builds the rule for `public_origin` from `config`. `in_container` is whether the process
    /// runs in a container ([`crate::guard::running_in_container`], read once at start).
    #[must_use]
    pub fn new(public_origin: &Url, config: &LocalAccessConfig, in_container: bool) -> Self {
        let loopback = matches!(
            public_origin.host(),
            Some(
                Host::Domain("localhost")
                    | Host::Ipv4(std::net::Ipv4Addr::LOCALHOST)
                    | Host::Ipv6(std::net::Ipv6Addr::LOCALHOST)
            )
        );
        let authority = public_origin
            .host_str()
            .zip(public_origin.port_or_known_default())
            .map(|(host, port)| (host.to_ascii_lowercase(), port))
            .filter(|_| loopback);
        Self {
            enabled: config.enabled,
            origin: loopback.then(|| public_origin.origin().ascii_serialization()),
            authority,
            in_container,
            published_loopback: config
                .published_bind
                .as_deref()
                .is_some_and(is_loopback_bind),
        }
    }
}

/// Whether `bind` (an address, an IPv6 one with or without brackets) is a loopback address.
fn is_loopback_bind(bind: &str) -> bool {
    let bare = bind.trim().trim_start_matches('[').trim_end_matches(']');
    bare.parse::<IpAddr>().is_ok_and(is_loopback)
}

/// `127.0.0.0/8`, `::1` and an IPv4-mapped `::ffff:127.0.0.0/104`.
fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// Whether `authority` is the instance's own (host compared ignoring case, the default port
/// filled in).
fn matches_authority(authority: &Authority, expected: &(String, u16), default_port: u16) -> bool {
    authority.host().eq_ignore_ascii_case(&expected.0)
        && authority.port_u16().unwrap_or(default_port) == expected.1
}

/// Whether the request is proven to come from the computer this instance runs on (see the module
/// documentation). `false` for anything missing or unclear.
#[must_use]
pub fn proven_local(parts: &Parts, access: &LocalAccess) -> bool {
    if !access.enabled {
        return false;
    }
    let (Some(origin), Some(expected)) = (&access.origin, &access.authority) else {
        return false;
    };
    let headers = &parts.headers;
    // Exactly one Host header, equal to the public origin's authority.
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    let default_port = if origin.starts_with("https:") {
        443
    } else {
        80
    };
    let host_ok = host
        .to_str()
        .ok()
        .and_then(|h| h.parse::<Authority>().ok())
        .is_some_and(|a| matches_authority(&a, expected, default_port));
    if !host_ok {
        return false;
    }
    if let Some(uri_authority) = parts.uri.authority()
        && !matches_authority(uri_authority, expected, default_port)
    {
        return false;
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    match (origins.next(), origins.next()) {
        (None, _) => {}
        (Some(_), Some(_)) => return false,
        (Some(value), None) => match value.to_str() {
            Ok("null") => {}
            Ok(value) if value == origin => {}
            _ => return false,
        },
    }
    let mut fetch_sites = headers.get_all("sec-fetch-site").iter();
    match (fetch_sites.next(), fetch_sites.next()) {
        (None, _) => {}
        (Some(value), None) => {
            if !matches!(value.to_str(), Ok("same-origin" | "none")) {
                return false;
            }
        }
        (Some(_), Some(_)) => return false,
    }
    if FORWARDING.iter().any(|name| headers.contains_key(name)) {
        return false;
    }
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    if access.in_container && access.published_loopback {
        return true;
    }
    peer.is_some_and(is_loopback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::Request;

    const ORIGIN: &str = "http://localhost:8080";

    fn access(origin: &str, enabled: bool, bind: Option<&str>, container: bool) -> LocalAccess {
        let config = LocalAccessConfig {
            enabled,
            published_bind: bind.map(str::to_owned),
        };
        LocalAccess::new(&Url::parse(origin).unwrap(), &config, container)
    }

    fn native() -> LocalAccess {
        access(ORIGIN, true, None, false)
    }

    /// A request with `headers` and an optional peer address.
    fn parts(headers: &[(&str, &str)], peer: Option<&str>) -> Parts {
        let mut builder = Request::builder().uri("/auth/options");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let mut request = builder.body(()).unwrap();
        if let Some(peer) = peer {
            let addr = SocketAddr::new(peer.parse().unwrap(), 40_000);
            request.extensions_mut().insert(ConnectInfo(addr));
        }
        request.into_parts().0
    }

    fn good(extra: &[(&str, &str)]) -> Parts {
        let mut headers = vec![("host", "localhost:8080")];
        headers.extend_from_slice(extra);
        parts(&headers, Some("127.0.0.1"))
    }

    #[test]
    fn a_loopback_peer_with_a_matching_host_is_local() {
        assert!(proven_local(&good(&[]), &native()));
        assert!(proven_local(
            &good(&[("origin", ORIGIN), ("sec-fetch-site", "same-origin")]),
            &native()
        ));
        assert!(proven_local(
            &good(&[("sec-fetch-site", "none")]),
            &native()
        ));
        assert!(proven_local(&good(&[("origin", "null")]), &native()));
        // The host compares ignoring case.
        assert!(proven_local(
            &parts(&[("host", "LOCALHOST:8080")], Some("127.0.0.1")),
            &native()
        ));
    }

    #[test]
    fn the_default_port_is_filled_in() {
        let on_80 = access("http://localhost", true, None, false);
        assert!(proven_local(
            &parts(&[("host", "localhost")], Some("127.0.0.1")),
            &on_80
        ));
        assert!(proven_local(
            &parts(&[("host", "localhost:80")], Some("127.0.0.1")),
            &on_80
        ));
        assert!(!proven_local(
            &parts(&[("host", "localhost:8080")], Some("127.0.0.1")),
            &on_80
        ));
    }

    #[test]
    fn a_non_loopback_peer_is_not_local() {
        let p = parts(
            &[("host", "localhost:8080"), ("origin", ORIGIN)],
            Some("192.0.2.10"),
        );
        assert!(!proven_local(&p, &native()));
    }

    #[test]
    fn no_peer_address_is_not_local() {
        let p = parts(&[("host", "localhost:8080")], None);
        assert!(!proven_local(&p, &native()));
    }

    #[test]
    fn a_rebinding_or_different_host_is_not_local() {
        let evil = parts(&[("host", "evil.example:8080")], Some("127.0.0.1"));
        assert!(!proven_local(&evil, &native()));
        let other_spelling = parts(&[("host", "127.0.0.1:8080")], Some("127.0.0.1"));
        assert!(!proven_local(&other_spelling, &native()));
        let other_port = parts(&[("host", "localhost:9090")], Some("127.0.0.1"));
        assert!(!proven_local(&other_port, &native()));
        let none = parts(&[], Some("127.0.0.1"));
        assert!(!proven_local(&none, &native()));
    }

    #[test]
    fn two_host_headers_are_not_local() {
        let p = parts(
            &[("host", "localhost:8080"), ("host", "localhost:8080")],
            Some("127.0.0.1"),
        );
        assert!(!proven_local(&p, &native()));
    }

    #[test]
    fn a_request_uri_authority_must_match_too() {
        let mut request = Request::builder()
            .uri("http://evil.example:8080/auth/options")
            .header("host", "localhost:8080")
            .body(())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
        assert!(!proven_local(&request.into_parts().0, &native()));
    }

    #[test]
    fn a_foreign_origin_or_fetch_site_is_not_local() {
        assert!(!proven_local(
            &good(&[("origin", "https://evil.example")]),
            &native()
        ));
        assert!(!proven_local(
            &good(&[("origin", "http://127.0.0.1:8080")]),
            &native()
        ));
        for site in ["cross-site", "same-site"] {
            assert!(
                !proven_local(&good(&[("sec-fetch-site", site)]), &native()),
                "{site}"
            );
        }
    }

    #[test]
    fn a_forwarding_header_is_not_local() {
        for name in [
            "forwarded",
            "x-forwarded-for",
            "x-forwarded-host",
            "x-real-ip",
        ] {
            assert!(
                !proven_local(&good(&[(name, "192.0.2.10")]), &native()),
                "{name}"
            );
        }
    }

    #[test]
    fn a_public_origin_that_is_not_loopback_is_never_local() {
        let a = access("https://wrapt.example", true, None, false);
        let p = parts(&[("host", "wrapt.example")], Some("127.0.0.1"));
        assert!(!proven_local(&p, &a));
    }

    #[test]
    fn switching_it_off_is_never_local() {
        let off = access(ORIGIN, false, None, false);
        assert!(!proven_local(&good(&[]), &off));
    }

    #[test]
    fn ipv6_loopback_peers_count() {
        for peer in ["::1", "::ffff:127.0.0.1", "127.9.9.9"] {
            let p = parts(&[("host", "localhost:8080")], Some(peer));
            assert!(proven_local(&p, &native()), "{peer}");
        }
        let p = parts(&[("host", "localhost:8080")], Some("::ffff:192.0.2.10"));
        assert!(!proven_local(&p, &native()));
        let v6 = access("http://[::1]:8080", true, None, false);
        let p = parts(&[("host", "[::1]:8080")], Some("::1"));
        assert!(proven_local(&p, &v6));
        let p = parts(&[("host", "localhost:8080")], Some("::1"));
        assert!(!proven_local(&p, &v6));
    }

    #[test]
    fn in_a_container_a_loopback_published_bind_trusts_the_gateway_peer() {
        for bind in ["127.0.0.1", "::1", "[::1]"] {
            let a = access(ORIGIN, true, Some(bind), true);
            let p = parts(&[("host", "localhost:8080")], Some("172.18.0.1"));
            assert!(proven_local(&p, &a), "{bind}");
        }
        for bind in [Some("0.0.0.0"), Some("192.0.2.10"), Some("nonsense"), None] {
            let a = access(ORIGIN, true, bind, true);
            let p = parts(&[("host", "localhost:8080")], Some("172.18.0.1"));
            assert!(!proven_local(&p, &a), "{bind:?}");
        }
        // A process inside the container is loopback and needs no published bind.
        let a = access(ORIGIN, true, None, true);
        assert!(proven_local(&good(&[]), &a));
        // Outside a container the published bind says nothing about the peer.
        let a = access(ORIGIN, true, Some("127.0.0.1"), false);
        let p = parts(&[("host", "localhost:8080")], Some("172.18.0.1"));
        assert!(!proven_local(&p, &a));
        // The other rules still hold behind the published bind.
        let a = access(ORIGIN, true, Some("127.0.0.1"), true);
        let p = parts(&[("host", "evil.example:8080")], Some("172.18.0.1"));
        assert!(!proven_local(&p, &a));
    }
}
