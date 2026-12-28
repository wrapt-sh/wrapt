//! How a request reached the collector, and what that says about the site and the visitor.
//!
//! The separate edge (ADR-0060) is reached through a CDN that names the country and appends to
//! `X-Forwarded-For`. An installation (ADR-0133 section 3) is reached through the site's own host,
//! which forwards `/_hx/`: the server sees the host's address, so the rule there names the site
//! and the visitor. The connection's own address is then never the visitor's, nor is an entry that
//! the server's own proxies added, and no header names the country.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::HeaderMap;

/// The site a request came through, set by its forwarding rule.
pub const SITE_HOST_HEADER: &str = "x-wrapt-site-host";
/// The visitor's address, set by the site's forwarding rule.
pub const VISITOR_ADDRESS_HEADER: &str = "x-wrapt-visitor-address";

/// What a Cloudflare Worker shows as the visitor's address to another zone: always this one.
const CLOUDFLARE_WORKER: IpAddr =
    IpAddr::V6(Ipv6Addr::new(0x2a06, 0x98c0, 0x3600, 0, 0, 0, 0, 0x103));

/// Where the collector stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Way {
    /// The separate edge behind a CDN.
    #[default]
    Edge,
    /// Inside the server of an installation, behind the hosts of the sites.
    Installation {
        /// How many of the server's own proxies append to `X-Forwarded-For`; at least one.
        own_proxies: u8,
    },
}

/// The addresses a request names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Visitor {
    /// The visitor's address.
    pub ip: Option<IpAddr>,
    /// Another public address that the request names for the visitor. Two that disagree mean a
    /// likely mistake in the rule, and the stricter of their modes counts.
    pub hint: Option<IpAddr>,
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    (!value.is_empty()).then_some(value)
}

fn address(headers: &HeaderMap, name: &str) -> Option<IpAddr> {
    Some(text(headers, name)?.parse::<IpAddr>().ok()?.to_canonical())
}

/// An address that can be a visitor's on the internet.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let shared = v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64;
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4 == Ipv4Addr::UNSPECIFIED
                || shared)
        }
        IpAddr::V6(v6) => {
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local())
        }
    }
}

/// The host of the site that forwarded the request to an installation.
#[must_use]
pub fn site_host(headers: &HeaderMap) -> Option<&str> {
    text(headers, SITE_HOST_HEADER).or_else(|| {
        text(headers, "x-forwarded-host")
            .and_then(|all| all.split(',').next())
            .map(str::trim)
    })
}

/// The visitor of a request to an installation behind `own_proxies` proxies of its own.
#[must_use]
pub fn visitor(headers: &HeaderMap, own_proxies: u8) -> Visitor {
    let entries: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    let left = entries
        .len()
        .saturating_sub(usize::from(own_proxies.max(1)));
    let first: Option<IpAddr> = entries[..left]
        .first()
        .and_then(|entry| entry.parse::<IpAddr>().ok())
        .map(|ip| ip.to_canonical());
    let ip = if headers.contains_key(VISITOR_ADDRESS_HEADER) {
        address(headers, VISITOR_ADDRESS_HEADER)
    } else {
        address(headers, "x-real-ip").filter(|ip| Some(*ip) == first)
    };
    let hint = [address(headers, "cf-connecting-ip"), first]
        .into_iter()
        .flatten()
        .find(|other| Some(*other) != ip && *other != CLOUDFLARE_WORKER && is_public(*other));
    Visitor { ip, hint }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    fn of(pairs: &[(&'static str, &'static str)]) -> Visitor {
        visitor(&headers(pairs), 1)
    }

    fn ip(text: &str) -> Option<IpAddr> {
        Some(text.parse().expect("an address"))
    }

    #[test]
    fn the_rule_of_the_site_names_the_visitor() {
        let v = of(&[
            ("x-wrapt-visitor-address", "192.0.2.10"),
            ("x-forwarded-for", "198.51.100.7"),
        ]);
        assert_eq!((v.ip, v.hint), (ip("192.0.2.10"), None));
        let v = of(&[("x-wrapt-visitor-address", "::ffff:192.0.2.10")]);
        assert_eq!(v.ip, ip("192.0.2.10"));
    }

    #[test]
    fn without_the_rule_both_forwarding_headers_have_to_agree() {
        // What Vercel sends, and the address our own Caddy appended.
        let v = of(&[
            ("x-real-ip", "192.0.2.10"),
            ("x-forwarded-for", "192.0.2.10, 198.51.100.7"),
        ]);
        assert_eq!((v.ip, v.hint), (ip("192.0.2.10"), None));
        // A proxy that names itself in `X-Real-IP`.
        let v = of(&[
            ("x-real-ip", "198.51.100.7"),
            ("x-forwarded-for", "192.0.2.10, 198.51.100.7"),
        ]);
        assert_eq!((v.ip, v.hint), (None, ip("192.0.2.10")));
        // Only the entry that our own proxy added.
        let v = of(&[
            ("x-real-ip", "198.51.100.7"),
            ("x-forwarded-for", "198.51.100.7"),
        ]);
        assert_eq!(v, Visitor::default());
        assert_eq!(of(&[("x-real-ip", "192.0.2.10")]), Visitor::default());
        assert_eq!(of(&[]), Visitor::default());
    }

    #[test]
    fn several_header_lines_are_one_list_and_all_own_proxies_come_off() {
        let map = headers(&[
            ("x-real-ip", "192.0.2.10"),
            ("x-forwarded-for", "192.0.2.10"),
            ("x-forwarded-for", "198.51.100.7, 198.51.100.8"),
        ]);
        assert_eq!(visitor(&map, 2).ip, ip("192.0.2.10"));
        assert_eq!(visitor(&map, 3), Visitor::default());
        // Nobody can switch the rule off by setting no proxies.
        let map = headers(&[
            ("x-real-ip", "198.51.100.7"),
            ("x-forwarded-for", "198.51.100.7"),
        ]);
        assert_eq!(visitor(&map, 0), Visitor::default());
    }

    #[test]
    fn a_public_address_that_contradicts_the_rule_is_a_hint() {
        let v = of(&[
            ("x-wrapt-visitor-address", "198.51.100.7"),
            ("cf-connecting-ip", "192.0.2.10"),
        ]);
        assert_eq!((v.ip, v.hint), (ip("198.51.100.7"), ip("192.0.2.10")));
        let v = of(&[
            ("x-wrapt-visitor-address", "198.51.100.7"),
            ("x-forwarded-for", "192.0.2.10, 203.0.113.9"),
        ]);
        assert_eq!(v.hint, ip("192.0.2.10"));
        for harmless in [
            "198.51.100.7",
            "2a06:98c0:3600::103",
            "10.0.0.4",
            "nonsense",
        ] {
            let mut map = headers(&[("x-wrapt-visitor-address", "198.51.100.7")]);
            map.insert("cf-connecting-ip", HeaderValue::from_static(harmless));
            assert_eq!(visitor(&map, 1).hint, None, "{harmless}");
        }
    }

    #[test]
    fn a_broken_address_in_the_rule_is_no_address() {
        let v = of(&[
            ("x-wrapt-visitor-address", "$remote_addr"),
            ("x-real-ip", "192.0.2.10"),
            ("x-forwarded-for", "192.0.2.10, 198.51.100.7"),
        ]);
        assert_eq!((v.ip, v.hint), (None, ip("192.0.2.10")));
    }

    #[test]
    fn the_site_is_the_host_the_rule_names_else_the_first_forwarded_one() {
        let both = headers(&[
            ("x-wrapt-site-host", "www.shop.example"),
            ("x-forwarded-host", "proxy.example"),
        ]);
        assert_eq!(site_host(&both), Some("www.shop.example"));
        let forwarded = headers(&[("x-forwarded-host", "www.shop.example, proxy.example")]);
        assert_eq!(site_host(&forwarded), Some("www.shop.example"));
        assert_eq!(site_host(&headers(&[("host", "wrapt.example")])), None);
    }
}
