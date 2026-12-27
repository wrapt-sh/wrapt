//! The address guard (ADR-0055 section 4, AG3 plan D5): resolve, drop forbidden addresses, dial
//! only what is left and never re-resolve, so DNS rebinding cannot reach a private address.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::policy::DenyReason;

/// Whether `ip` is not global unicast: private, loopback, link-local (metadata included),
/// shared, documentation, benchmarking, multicast, reserved, unique-local, or an IPv6 form that
/// embeds a forbidden IPv4 address (`::ffff:0:0/96`, `64:ff9b::/96`, `2002::/16`, and the
/// deprecated IPv4-compatible `::/96`).
#[must_use]
pub fn is_forbidden(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => is_forbidden_v6(v6),
    }
}

fn is_forbidden_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0                                   // 0.0.0.0/8
        || a == 10                           // 10/8
        || (a == 100 && (64..=127).contains(&b)) // 100.64/10
        || a == 127                          // loopback
        || (a == 169 && b == 254)            // link-local, metadata 169.254.169.254
        || (a == 172 && (16..=31).contains(&b)) // 172.16/12
        || (a == 192 && b == 0 && c == 0)    // 192.0.0/24
        || (a == 192 && b == 0 && c == 2)    // 192.0.2/24
        || (a == 192 && b == 88 && c == 99)  // 192.88.99/24
        || (a == 192 && b == 168)            // 192.168/16
        || (a == 198 && (b == 18 || b == 19)) // 198.18/15
        || (a == 198 && b == 51 && c == 100) // 198.51.100/24
        || (a == 203 && b == 0 && c == 113)  // 203.0.113/24
        || a >= 224 // 224/4 multicast and 240/4 reserved (includes broadcast)
}

fn is_forbidden_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let o = ip.octets();
    let embedded = |a: u8, b: u8, c: u8, d: u8| is_forbidden_v4(Ipv4Addr::new(a, b, c, d));
    // ::ffff:0:0/96 mapped, ::/96 compatible (includes ::, ::1), 64:ff9b::/96 NAT64.
    if s[..5] == [0; 5] && (s[5] == 0xffff || s[5] == 0) {
        return embedded(o[12], o[13], o[14], o[15]);
    }
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return embedded(o[12], o[13], o[14], o[15]);
    }
    if s[..3] == [0x64, 0xff9b, 1] {
        // 64:ff9b:1::/48 local-use NAT64 (RFC 8215): it embeds an IPv4 address (o[12..16]), but the
        // whole /48 is local-use and never globally reachable, so it is forbidden outright.
        return true;
    }
    if s[0] == 0x2002 {
        // 6to4: the IPv4 address sits in bits 16..48.
        return embedded(o[2], o[3], o[4], o[5]);
    }
    (s[0] == 0x0100 && s[1..4] == [0; 3])     // 100::/64
        || (s[0] == 0x2001 && s[1] < 0x0200)      // 2001::/23 IETF protocol assignments (Teredo, ORCHID, ...)
        || (s[0] == 0x2001 && s[1] == 0x0db8)     // 2001:db8::/32
        || (s[0] & 0xffc0) == 0xfec0              // fec0::/10 site-local
        || (s[0] & 0xfe00) == 0xfc00              // fc00::/7 (fd00:ec2::254 included)
        || (s[0] & 0xffc0) == 0xfe80              // fe80::/10
        || (s[0] & 0xff00) == 0xff00 // ff00::/8
}

/// Filters resolved addresses down to the ones that may be dialled.
#[derive(Debug, Clone, Default)]
pub struct AddressGuard {
    #[cfg(any(test, feature = "testing"))]
    exempt: Vec<SocketAddr>,
    /// Endpoints an admin approved (PL8 D3): the exact address and port of a service plugin's
    /// endpoint. Compiled in production, unlike the test exemption.
    approved: Vec<SocketAddr>,
}

impl AddressGuard {
    /// The production guard: no exemptions.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Test only: lets `addr` (IP and port) through, so tests can reach local fake upstreams.
    /// Compiled only with the `testing` feature, which no binary enables.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_exempt(mut self, addr: SocketAddr) -> Self {
        self.exempt.push(addr);
        self
    }

    /// Lets `addr` (IP and port) through because an admin approved it as the endpoint of a
    /// service plugin (PL8 D3, ADR-0115). The caller builds the guard for one call from the
    /// plugin's current approved endpoint, so the exemption is exactly that host and port and
    /// lasts one call. Compiled in production.
    #[must_use]
    pub fn with_approved_endpoint(mut self, addr: SocketAddr) -> Self {
        self.approved.push(addr);
        self
    }

    fn is_exempt(&self, addr: SocketAddr) -> bool {
        if self.approved.contains(&addr) {
            return true;
        }
        #[cfg(any(test, feature = "testing"))]
        {
            self.exempt.contains(&addr)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// The addresses that may be dialled, in input order.
    ///
    /// # Errors
    ///
    /// [`DenyReason::Unresolved`] when `addrs` is empty, [`DenyReason::ForbiddenAddress`] when
    /// every address is forbidden.
    pub fn filter(
        &self,
        addrs: impl IntoIterator<Item = SocketAddr>,
    ) -> Result<Vec<SocketAddr>, DenyReason> {
        let mut any = false;
        let allowed: Vec<_> = addrs
            .into_iter()
            .inspect(|_| any = true)
            .filter(|a| self.is_exempt(*a) || !is_forbidden(a.ip()))
            .collect();
        if !allowed.is_empty() {
            Ok(allowed)
        } else if any {
            Err(DenyReason::ForbiddenAddress)
        } else {
            Err(DenyReason::Unresolved)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn sock(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// (first forbidden, last forbidden) of each forbidden IPv4 range; the addresses either side
    /// must be allowed.
    const V4_RANGES: &[(&str, &str)] = &[
        ("0.0.0.0", "0.255.255.255"),
        ("10.0.0.0", "10.255.255.255"),
        ("100.64.0.0", "100.127.255.255"),
        ("127.0.0.0", "127.255.255.255"),
        ("169.254.0.0", "169.254.255.255"),
        ("172.16.0.0", "172.31.255.255"),
        ("192.0.0.0", "192.0.0.255"),
        ("192.0.2.0", "192.0.2.255"),
        ("192.88.99.0", "192.88.99.255"),
        ("192.168.0.0", "192.168.255.255"),
        ("198.18.0.0", "198.19.255.255"),
        ("198.51.100.0", "198.51.100.255"),
        ("203.0.113.0", "203.0.113.255"),
        ("224.0.0.0", "255.255.255.255"),
    ];

    #[test]
    fn v4_ranges_include_their_edges_and_exclude_the_neighbours() {
        for (first, last) in V4_RANGES {
            let (f, l) = (
                first.parse::<Ipv4Addr>().unwrap(),
                last.parse::<Ipv4Addr>().unwrap(),
            );
            assert!(is_forbidden(IpAddr::V4(f)), "{first}");
            assert!(is_forbidden(IpAddr::V4(l)), "{last}");
            let before = u32::from(f).checked_sub(1).map(Ipv4Addr::from);
            let after = u32::from(l).checked_add(1).map(Ipv4Addr::from);
            // A neighbour that is itself in another forbidden range is not a valid boundary probe.
            for n in before.into_iter().chain(after) {
                let in_other = V4_RANGES.iter().any(|(a, b)| {
                    (u32::from(a.parse::<Ipv4Addr>().unwrap())
                        ..=u32::from(b.parse::<Ipv4Addr>().unwrap()))
                        .contains(&u32::from(n))
                });
                assert_eq!(
                    is_forbidden(IpAddr::V4(n)),
                    in_other,
                    "neighbour {n} of {first}-{last}"
                );
            }
        }
    }

    #[test]
    fn named_v4_cases() {
        for bad in [
            "169.254.169.254",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.1",
            "172.16.0.1",
            "255.255.255.255",
        ] {
            assert!(is_forbidden(ip(bad)), "{bad}");
        }
        for good in [
            "8.8.8.8",
            "1.1.1.1",
            "140.82.112.3",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "192.0.1.1",
            "192.169.0.0",
        ] {
            assert!(!is_forbidden(ip(good)), "{good}");
        }
    }

    #[test]
    fn v6_ranges_and_metadata() {
        for bad in [
            "::",
            "::1",
            "100::",
            "100::ffff:ffff:ffff:ffff",
            "2001:db8::",
            "2001:db8:ffff::1",
            "fc00::",
            "fd00:ec2::254",
            "fdff:ffff::1",
            "fe80::1",
            "febf::1",
            "ff00::1",
            "ff02::1",
            "fec0::1",
            "64:ff9b:1::7f00:1",
            "64:ff9b:1::a9fe:a9fe",
            "2001::1",
            "2001:2::1",
            "2001:10::1",
        ] {
            assert!(is_forbidden(ip(bad)), "{bad}");
        }
        for good in [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2001:db7::1",
            "2001:db9::1",
            "100:0:0:1::1",
            "101::1",
            "fbff::1",
            "2a00:1450::1",
        ] {
            assert!(!is_forbidden(ip(good)), "{good}");
        }
    }

    #[test]
    fn embedded_v4_is_checked_as_v4() {
        for bad in [
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::",
            "2002:a00:1::1",
            "2002:a9fe:a9fe::1",
            "::127.0.0.1",
        ] {
            assert!(is_forbidden(ip(bad)), "{bad}");
        }
        for good in ["::ffff:8.8.8.8", "64:ff9b::808:808", "2002:808:808::1"] {
            assert!(!is_forbidden(ip(good)), "{good}");
        }
    }

    #[test]
    fn filter_drops_forbidden_and_keeps_order() {
        let g = AddressGuard::new();
        let got = g
            .filter([
                sock("10.0.0.1:443"),
                sock("8.8.8.8:443"),
                sock("[::1]:443"),
                sock("1.1.1.1:443"),
            ])
            .unwrap();
        assert_eq!(got, [sock("8.8.8.8:443"), sock("1.1.1.1:443")]);
    }

    #[test]
    fn filter_denies_when_everything_is_forbidden_or_nothing_resolved() {
        let g = AddressGuard::new();
        assert_eq!(
            g.filter([sock("127.0.0.1:443"), sock("169.254.169.254:80")]),
            Err(DenyReason::ForbiddenAddress)
        );
        assert_eq!(g.filter([]), Err(DenyReason::Unresolved));
    }

    #[test]
    fn exemption_matches_the_exact_socket_address_only() {
        let g = AddressGuard::new().with_exempt(sock("127.0.0.1:40123"));
        assert_eq!(
            g.filter([sock("127.0.0.1:40123")]).unwrap(),
            [sock("127.0.0.1:40123")]
        );
        assert_eq!(
            g.filter([sock("127.0.0.1:40124")]),
            Err(DenyReason::ForbiddenAddress)
        );
        assert_eq!(
            g.filter([sock("10.0.0.1:40123")]),
            Err(DenyReason::ForbiddenAddress)
        );
        // Without the exemption, the same address is refused.
        assert_eq!(
            AddressGuard::new().filter([sock("127.0.0.1:40123")]),
            Err(DenyReason::ForbiddenAddress)
        );
    }

    #[test]
    fn an_approved_endpoint_is_exactly_that_address_and_port() {
        let guard = AddressGuard::new().with_approved_endpoint(sock("127.0.0.1:9100"));
        assert_eq!(
            guard.filter([sock("127.0.0.1:9100")]),
            Ok(vec![sock("127.0.0.1:9100")])
        );
        // Another port of the same address, another private address and a plain guard stay refused.
        assert_eq!(
            guard.filter([sock("127.0.0.1:9101")]),
            Err(DenyReason::ForbiddenAddress)
        );
        assert_eq!(
            guard.filter([sock("10.0.0.1:9100")]),
            Err(DenyReason::ForbiddenAddress)
        );
        assert_eq!(
            AddressGuard::new().filter([sock("127.0.0.1:9100")]),
            Err(DenyReason::ForbiddenAddress)
        );
    }
}
