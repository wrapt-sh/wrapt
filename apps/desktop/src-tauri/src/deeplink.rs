//! The strict `wrapt://` parser, which also accepts the legacy `workplace://` scheme with the same
//! strictness (ADR-0124 shim). No Tauri types.
//!
//! Accepted: `wrapt://auth?code=..&state=..` and `wrapt://<host[:port]>/<path>[?query][#fragment]`,
//! and the same two forms under `workplace://`.
//! The host `auth` is always the sign-in link, never an instance.

use std::net::{Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

use crate::instances::Instance;
use crate::origin::{Origin, is_safe_path};
use crate::pkce::Secret;

/// The schemes the shell accepts, the current one first.
pub const SCHEMES: [&str; 2] = [
    "wrapt://",
    "workplace://", // legacy (ADR-0124): removed in WR3
];
const CODE_MAX: usize = 256;
const STATE_MIN: usize = 16;
const STATE_MAX: usize = 128;

/// A parsed link.
#[derive(Debug, PartialEq, Eq)]
pub enum DeepLink {
    /// `wrapt://auth?code&state` (or the legacy `workplace://`): the end of a system-browser sign-in.
    Auth { code: Secret, state: String },
    /// Open `rest` (a safe path with optional query and fragment, unchanged) on `origin`.
    Open { origin: Origin, rest: String },
}

/// What to do with an [`DeepLink::Open`] link.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    /// A registered instance: show `url` in its window.
    Navigate { instance_id: String, url: Url },
    /// An unknown instance: ask "add this instance?" and load nothing.
    AddInstance { origin: Origin },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a valid wrapt:// link")]
pub struct DeepLinkError;

fn url_safe(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_dns_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Validates `host[:port]` and returns the lower-cased text.
fn check_authority(authority: &str) -> Result<String, DeepLinkError> {
    let lower = authority.to_ascii_lowercase();
    let (host, port): (String, Option<String>) = if let Some(inner) = lower.strip_prefix('[') {
        let (addr, after) = inner.split_once(']').ok_or(DeepLinkError)?;
        addr.parse::<Ipv6Addr>().map_err(|_| DeepLinkError)?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or(DeepLinkError)?.to_owned()),
        };
        (format!("[{addr}]"), port)
    } else {
        match lower.split_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p.to_owned())),
            None => (lower.clone(), None),
        }
    };
    if !host.starts_with('[') && !valid_dns_host(&host) {
        return Err(DeepLinkError);
    }
    match port {
        None => Ok(host),
        Some(p) => {
            let n: u16 = p.parse().map_err(|_| DeepLinkError)?;
            if n == 0 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(DeepLinkError);
            }
            Ok(format!("{host}:{p}"))
        }
    }
}

fn parse_auth(tail: &str) -> Result<DeepLink, DeepLinkError> {
    let (path_part, query) = tail.split_once('?').ok_or(DeepLinkError)?;
    if !(path_part.is_empty() || path_part == "/") || query.contains('#') {
        return Err(DeepLinkError);
    }
    let mut code = None;
    let mut state = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let slot = match key.as_ref() {
            "code" => &mut code,
            "state" => &mut state,
            _ => return Err(DeepLinkError),
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(DeepLinkError);
        }
    }
    let (Some(code), Some(state)) = (code, state) else {
        return Err(DeepLinkError);
    };
    if code.is_empty() || code.len() > CODE_MAX || !url_safe(&code) {
        return Err(DeepLinkError);
    }
    if !(STATE_MIN..=STATE_MAX).contains(&state.len()) || !url_safe(&state) {
        return Err(DeepLinkError);
    }
    Ok(DeepLink::Auth {
        code: Secret::new(code),
        state,
    })
}

/// The length of the accepted scheme prefix `raw` starts with (case-insensitive), if any.
#[must_use]
pub fn link_prefix_len(raw: &str) -> Option<usize> {
    SCHEMES.iter().find_map(|prefix| {
        raw.get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| prefix.len())
    })
}

/// Whether `raw` starts with one of the accepted schemes.
#[must_use]
pub fn is_link(raw: &str) -> bool {
    link_prefix_len(raw).is_some()
}

/// Parses a link.
///
/// # Errors
/// [`DeepLinkError`] for anything outside the two accepted forms.
pub fn parse(raw: &str) -> Result<DeepLink, DeepLinkError> {
    // The `url` crate silently drops tabs and line breaks, so look at the raw text.
    if raw.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(DeepLinkError);
    }
    let prefix_len = link_prefix_len(raw).ok_or(DeepLinkError)?;
    let rest = &raw[prefix_len..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        return Err(DeepLinkError);
    }
    if authority.eq_ignore_ascii_case("auth") {
        return parse_auth(tail);
    }
    let host_port = check_authority(authority)?;
    let rest = if tail.is_empty() {
        "/".to_owned()
    } else if tail.starts_with('/') {
        tail.to_owned()
    } else {
        format!("/{tail}")
    };
    if !is_safe_path(&rest) {
        return Err(DeepLinkError);
    }
    // Structural: the `url` crate normalises IPv6 and IPv4 literals, so `[0:0:0:0:0:0:0:1]` and
    // `[::1]` agree. Loopback links default to http; `resolve` lets a registered origin win.
    let probe = Url::parse(&format!("https://{host_port}")).map_err(|_| DeepLinkError)?;
    let loopback = matches!(
        probe.host(),
        Some(Host::Domain("localhost"))
            | Some(Host::Ipv4(Ipv4Addr::LOCALHOST))
            | Some(Host::Ipv6(Ipv6Addr::LOCALHOST))
    );
    let scheme = if loopback { "http" } else { "https" };
    let origin = Origin::parse(&format!("{scheme}://{host_port}")).map_err(|_| DeepLinkError)?;
    Ok(DeepLink::Open { origin, rest })
}

/// Parses a link the deep-link plugin already parsed into a [`Url`] (a cold start or an `open
/// url` event). The URL standard has by then removed dot segments (`/a/%2e%2e/inbox` is
/// `/inbox`) and dropped tabs and line breaks, and the plugin keeps no raw text, so the strict
/// raw-input checks of [`parse`] cannot be repeated for these links. What the plugin delivers is
/// the canonical form of the link, which is exactly what a browser would load, and it goes
/// through every other check of [`parse`] (host, port, safe path, no userinfo). A second
/// launch's command-line arguments are raw text and use [`parse`] directly.
///
/// # Errors
/// As [`parse`].
pub fn parse_delivered(url: &Url) -> Result<DeepLink, DeepLinkError> {
    parse(url.as_str())
}

/// Maps an [`DeepLink::Open`] link to what the shell does; sign-in links never navigate, so
/// they give `None`.
#[must_use]
pub fn resolve(link: &DeepLink, instances: &[Instance]) -> Option<Resolution> {
    let DeepLink::Open { origin, rest } = link else {
        return None;
    };
    // The link carries no scheme: a loopback link defaults to http, but a registered https
    // localhost instance (or any registered scheme on the same host and port) is the one meant.
    let registered = instances.iter().find(|i| &i.origin == origin).or_else(|| {
        instances
            .iter()
            .find(|i| i.origin.is_loopback() && i.origin.host_port() == origin.host_port())
    });
    match registered {
        Some(instance) => Some(Resolution::Navigate {
            instance_id: instance.id.clone(),
            url: instance.origin.join(rest)?,
        }),
        None => Some(Resolution::AddInstance {
            origin: origin.clone(),
        }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::instances::InstanceStore;

    const STATE: &str = "abcdefghijklmnopqrstuvwx";

    fn open(s: &str) -> (String, String) {
        match parse(s).unwrap() {
            DeepLink::Open { origin, rest } => (origin.as_str().to_owned(), rest),
            DeepLink::Auth { .. } => panic!("auth"),
        }
    }

    /// Every case below is parsed under both schemes and must give the same answer.
    #[test]
    fn both_schemes_parse_the_same_way() {
        let long_ok = format!("acme.example/{}", "a".repeat(2047));
        let long_bad = format!("acme.example/{}", "a".repeat(2048));
        let accepted = [
            format!("auth?code=abc_DEF-123&state={STATE}"),
            format!("auth?state={STATE}&code=abc"),
            format!("auth/?state={STATE}&code=abc"),
            "acme.example/r/T-1".to_owned(),
            "ACME.example".to_owned(),
            "acme.example:8443/threads/TH-7?tab=a&x=%20#frag".to_owned(),
            "localhost:3000/inbox".to_owned(),
            "127.0.0.1:8080/x".to_owned(),
            "[::1]:8080/x".to_owned(),
            long_ok,
        ];
        for tail in &accepted {
            let new = parse(&format!("wrapt://{tail}"));
            let old = parse(&format!("workplace://{tail}"));
            assert!(new.is_ok(), "wrapt://{tail}");
            assert_eq!(new, old, "{tail}");
            assert_eq!(parse(&format!("WRAPT://{tail}")), new, "{tail}");
            assert_eq!(parse(&format!("Workplace://{tail}")), old, "{tail}");
        }
        let rejected = [
            "auth".to_owned(),
            "auth?code=abc".to_owned(),
            format!("auth?state={STATE}"),
            format!("auth?code=&state={STATE}"),
            format!("auth?code=a b&state={STATE}"),
            "auth?code=abc&state=short".to_owned(),
            format!("auth?code=abc&state={STATE}&extra=1"),
            format!("auth?code=abc&code=def&state={STATE}"),
            format!("auth/x?code=abc&state={STATE}"),
            format!("auth?code=abc&state={STATE}#f"),
            String::new(),
            "/x".to_owned(),
            "user@acme.example/x".to_owned(),
            "acme.example/a/../b".to_owned(),
            "acme.example/a/%2e%2e/b".to_owned(),
            "acme.example/a\\b".to_owned(),
            "acme.example/a\nb".to_owned(),
            "acme.example//evil.example".to_owned(),
            "acme..example/x".to_owned(),
            "acme.example:0/x".to_owned(),
            "acme.example:99999/x".to_owned(),
            long_bad,
        ];
        for tail in &rejected {
            assert!(parse(&format!("wrapt://{tail}")).is_err(), "wrapt://{tail}");
            assert!(
                parse(&format!("workplace://{tail}")).is_err(),
                "workplace://{tail}"
            );
        }
        for other in [
            "https://acme.example/x",
            "wrapt:foo",
            "wrapt:",
            "wraptx://a.example/x",
        ] {
            assert!(parse(other).is_err(), "{other}");
        }
    }

    #[test]
    fn is_link_knows_both_schemes() {
        assert!(is_link("wrapt://auth?code=a"));
        assert!(is_link("WRAPT://x"));
        assert!(is_link("workplace://x"));
        assert!(is_link("Workplace://x"));
        assert!(!is_link("https://x"));
        assert!(!is_link("wrapt:/x"));
        assert!(!is_link(""));
    }

    #[test]
    fn delivered_links_of_both_schemes() {
        for scheme in ["wrapt", "workplace"] {
            let url = Url::parse(&format!("{scheme}://acme.example/r/T-1")).unwrap();
            assert!(matches!(parse_delivered(&url), Ok(DeepLink::Open { .. })));
        }
    }

    #[test]
    fn auth_link() {
        match parse(&format!("workplace://auth?code=abc_DEF-123&state={STATE}")).unwrap() {
            DeepLink::Auth { code, state } => {
                assert_eq!(code.expose(), "abc_DEF-123");
                assert_eq!(state, STATE);
            }
            DeepLink::Open { .. } => panic!("open"),
        }
    }

    #[test]
    fn auth_link_order_does_not_matter() {
        assert!(matches!(
            parse(&format!("workplace://auth?state={STATE}&code=abc")),
            Ok(DeepLink::Auth { .. })
        ));
        assert!(matches!(
            parse(&format!("workplace://auth/?state={STATE}&code=abc")),
            Ok(DeepLink::Auth { .. })
        ));
    }

    #[test]
    fn auth_link_refusals() {
        for bad in [
            "workplace://auth".to_owned(),
            "workplace://auth?code=abc".to_owned(),
            format!("workplace://auth?state={STATE}"),
            format!("workplace://auth?code=&state={STATE}"),
            format!("workplace://auth?code={}&state={STATE}", "a".repeat(257)),
            format!("workplace://auth?code=a b&state={STATE}"),
            format!("workplace://auth?code=a%2Fb&state={STATE}"),
            "workplace://auth?code=abc&state=short".to_owned(),
            format!("workplace://auth?code=abc&state={}", "a".repeat(129)),
            format!("workplace://auth?code=abc&state={STATE}&extra=1"),
            format!("workplace://auth?code=abc&code=def&state={STATE}"),
            format!("workplace://auth/x?code=abc&state={STATE}"),
            format!("workplace://auth?code=abc&state={STATE}#f"),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn open_forms() {
        assert_eq!(
            open("workplace://acme.example/r/T-1"),
            ("https://acme.example".into(), "/r/T-1".into())
        );
        assert_eq!(
            open("workplace://ACME.example"),
            ("https://acme.example".into(), "/".into())
        );
        assert_eq!(
            open("workplace://acme.example:8443/threads/TH-7?tab=a&x=%20#frag"),
            (
                "https://acme.example:8443".into(),
                "/threads/TH-7?tab=a&x=%20#frag".into()
            )
        );
        assert_eq!(
            open("workplace://localhost:3000/inbox"),
            ("http://localhost:3000".into(), "/inbox".into())
        );
        assert_eq!(
            open("workplace://127.0.0.1:8080/x"),
            ("http://127.0.0.1:8080".into(), "/x".into())
        );
        assert_eq!(
            open("workplace://[::1]:8080/x"),
            ("http://[::1]:8080".into(), "/x".into())
        );
        assert_eq!(
            open("workplace://10.1.2.3/x"),
            ("https://10.1.2.3".into(), "/x".into())
        );
    }

    #[test]
    fn open_refusals() {
        for bad in [
            "https://acme.example/x",
            "http://acme.example/x",
            "WRAPTX://acme.example/x",
            "wrapt:",
            "wrapt:foo",
            "workplace:///x",
            "workplace://",
            "workplace://user@acme.example/x",
            "workplace://user:pw@acme.example/x",
            "workplace://acme.example/a/../b",
            "workplace://acme.example/a/%2e%2e/b",
            "workplace://acme.example/a/%2E%2e/b",
            "workplace://acme.example/a\\b",
            "workplace://acme.example/a%5Cb",
            "workplace://acme.example/a\nb",
            "workplace://acme.example/a\tb",
            "workplace://acme.example/a\u{0}b",
            "workplace://acme.example//evil.example",
            "workplace://acme.exa mple/x",
            "workplace://acme..example/x",
            "workplace://-acme.example/x",
            "workplace://acme_example/x",
            "workplace://acme.example:0/x",
            "workplace://acme.example:99999/x",
            "workplace://acme%2eexample/x",
            "",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let long = format!("workplace://acme.example/{}", "a".repeat(2048));
        assert!(parse(&long).is_err());
        let fits = format!("workplace://acme.example/{}", "a".repeat(2047));
        assert!(parse(&fits).is_ok());
    }

    fn instances() -> (tempfile::TempDir, InstanceStore, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut s = InstanceStore::open(dir.path().join("i.json")).unwrap();
        let a = s.add("A", "https://acme.example", 1).unwrap().id;
        let l = s.add("L", "http://localhost:3000", 1).unwrap().id;
        (dir, s, a, l)
    }

    #[test]
    fn registered_hosts_map_to_urls() {
        let (_d, s, a, l) = instances();
        match resolve(
            &parse("workplace://acme.example/r/T-1?x=1").unwrap(),
            s.list(),
        ) {
            Some(Resolution::Navigate { instance_id, url }) => {
                assert_eq!(instance_id, a);
                assert_eq!(url.as_str(), "https://acme.example/r/T-1?x=1");
            }
            other => panic!("{other:?}"),
        }
        match resolve(
            &parse("workplace://localhost:3000/inbox").unwrap(),
            s.list(),
        ) {
            Some(Resolution::Navigate { instance_id, url }) => {
                assert_eq!(instance_id, l);
                assert_eq!(url.as_str(), "http://localhost:3000/inbox");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unknown_hosts_offer_add_and_load_nothing() {
        let (_d, s, _a, _l) = instances();
        match resolve(&parse("workplace://other.example/x").unwrap(), s.list()) {
            Some(Resolution::AddInstance { origin }) => {
                assert_eq!(origin.as_str(), "https://other.example")
            }
            other => panic!("{other:?}"),
        }
        // Same host, different port is a different instance.
        assert!(matches!(
            resolve(&parse("workplace://acme.example:444/x").unwrap(), s.list()),
            Some(Resolution::AddInstance { .. })
        ));
    }

    #[test]
    fn loopback_literals_are_normalised_and_choose_http() {
        for (link, origin) in [
            ("workplace://[::1]/x", "http://[::1]"),
            ("workplace://[::1]:8080/x", "http://[::1]:8080"),
            ("workplace://[0:0:0:0:0:0:0:1]:8080/x", "http://[::1]:8080"),
            (
                "workplace://[0000:0000:0000:0000:0000:0000:0000:0001]/x",
                "http://[::1]",
            ),
            ("workplace://[::1]", "http://[::1]"),
            ("workplace://LOCALHOST:3000/x", "http://localhost:3000"),
            ("workplace://127.0.0.1/x", "http://127.0.0.1"),
        ] {
            assert_eq!(open(link).0, origin, "{link}");
        }
        // Not loopback: https.
        assert_eq!(
            open("workplace://[2001:db8::1]:8443/x").0,
            "https://[2001:db8::1]:8443"
        );
    }

    #[test]
    fn a_registered_origin_decides_the_scheme_of_a_loopback_link() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = InstanceStore::open(dir.path().join("i.json")).unwrap();
        let secure = s.add("S", "https://localhost:8443", 1).unwrap().id;
        let plain = s.add("P", "http://localhost:3000", 1).unwrap().id;
        let v6 = s.add("V", "https://[::1]:9443", 1).unwrap().id;
        for (link, id, url) in [
            (
                "workplace://localhost:8443/inbox",
                &secure,
                "https://localhost:8443/inbox",
            ),
            (
                "workplace://localhost:3000/inbox",
                &plain,
                "http://localhost:3000/inbox",
            ),
            (
                "workplace://[0:0:0:0:0:0:0:1]:9443/x",
                &v6,
                "https://[::1]:9443/x",
            ),
        ] {
            match resolve(&parse(link).unwrap(), s.list()) {
                Some(Resolution::Navigate {
                    instance_id,
                    url: u,
                }) => {
                    assert_eq!(&instance_id, id, "{link}");
                    assert_eq!(u.as_str(), url, "{link}");
                }
                other => panic!("{link}: {other:?}"),
            }
        }
        // Unregistered loopback: add page with the default http origin.
        assert!(matches!(
            resolve(&parse("workplace://localhost:7000/x").unwrap(), s.list()),
            Some(Resolution::AddInstance { origin }) if origin.as_str() == "http://localhost:7000"
        ));
    }

    // The plugin hands over an already parsed `Url`, so its dot segments are gone before the
    // strict parser sees the text; argv is raw. These pin the actual entry-point behaviour.
    #[test]
    fn raw_input_with_dot_segments_is_refused() {
        assert!(parse("workplace://acme.example/a/%2e%2e/inbox").is_err());
        assert!(parse("workplace://acme.example/a\tb").is_err());
    }

    #[test]
    fn a_plugin_delivered_url_is_the_canonical_form_and_is_still_validated() {
        let delivered = Url::parse("workplace://acme.example/a/%2e%2e/inbox").unwrap();
        assert_eq!(delivered.path(), "/inbox");
        match parse_delivered(&delivered).unwrap() {
            DeepLink::Open { origin, rest } => {
                assert_eq!(origin.as_str(), "https://acme.example");
                assert_eq!(rest, "/inbox");
            }
            DeepLink::Auth { .. } => panic!("auth"),
        }
        // Whatever the plugin hands over still passes the same checks.
        let evil = Url::parse("workplace://acme.example//evil.example").unwrap();
        assert!(parse_delivered(&evil).is_err());
    }

    #[test]
    fn auth_links_never_navigate() {
        let (_d, s, _a, _l) = instances();
        let link = parse(&format!("workplace://auth?code=abc&state={STATE}")).unwrap();
        assert!(resolve(&link, s.list()).is_none());
    }

    #[test]
    fn debug_of_an_auth_link_hides_the_code() {
        let link = parse(&format!(
            "workplace://auth?code=topsecretcode&state={STATE}"
        ))
        .unwrap();
        assert!(!format!("{link:?}").contains("topsecretcode"));
    }
}
