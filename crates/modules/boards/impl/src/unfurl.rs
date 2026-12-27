//! The link preview of an embed card (plan BD7a, design decision 3; ADR-0018 and ADR-0057): the
//! server fetches one page on a person's deliberate request and returns its title, description
//! and site name. Nothing here runs on render and nothing runs for agents.
//!
//! SSRF controls. Only `http` and `https` URLs without user information on ports 80 and 443
//! are fetched. The name is resolved by us, **every** address is checked ([`address_allowed`]),
//! and the connection is pinned to a checked address, so a second lookup cannot rebind the name.
//! Redirects are followed by hand, at most [`MAX_REDIRECTS`], and every hop is validated and
//! resolved again. The whole exchange has one 5 second deadline, the body is cut at 512 KiB,
//! only `text/html` is read, the User-Agent is generic, and no cookie, credential or referrer is
//! sent. The Open Graph and `<title>` parsing is a small scanner over the capped body.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _};
use std::sync::Once;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Serialize;
use url::{Host, Url};
use utoipa::ToSchema;

/// Most redirects followed.
pub(crate) const MAX_REDIRECTS: usize = 3;
/// Longest URL accepted, in characters.
pub(crate) const MAX_URL: usize = 2_000;
/// Body bytes read before the page is cut.
pub(crate) const MAX_BODY: usize = 512 * 1024;
/// The whole fetch, redirects included.
const TIMEOUT: Duration = Duration::from_secs(5);
/// The User-Agent: generic on purpose, it names the function and no person or company.
pub(crate) const USER_AGENT: &str = "wrapt-link-preview";

const TITLE_MAX: usize = 200;
const DESCRIPTION_MAX: usize = 500;
const SITE_MAX: usize = 100;

/// Whether the preview was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PreviewStatus {
    /// The page was fetched; fields may still be missing when the page has none.
    Loaded,
    /// The page could not be fetched or is not an HTML page; the card shows the host name.
    Unavailable,
}

/// The answer of `POST /api/v1/boards/{key}/link-preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct LinkPreview {
    /// The URL that was asked for.
    pub(crate) url: String,
    /// The page title (200 characters at most).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    /// The description (500 characters at most).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// The site name (100 characters at most): `og:site_name`, else the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) site: Option<String>,
    /// `loaded` or `unavailable`.
    pub(crate) status: PreviewStatus,
}

impl LinkPreview {
    fn unavailable(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            title: None,
            description: None,
            site: None,
            status: PreviewStatus::Unavailable,
        }
    }
}

/// Why a URL is refused before anything is fetched (`422`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BadUrl(pub(crate) &'static str);

/// What can go wrong after the URL was accepted (all answer `unavailable`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FetchError {
    /// A hop was refused: scheme, user information, port, or an address that is not public.
    Refused(&'static str),
    /// Too many redirects, a redirect without a location, or a bad one.
    Redirect,
    /// The deadline passed.
    Timeout,
    /// A network error, a non-success status, or a body that is not HTML.
    Unavailable,
}

/// The knobs of one fetch. [`Policy::strict`] is production; tests may open loopback and shorten
/// the deadline.
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    allow_loopback: bool,
    timeout: Duration,
}

impl Policy {
    /// The production policy.
    pub(crate) const fn strict() -> Self {
        Self {
            allow_loopback: false,
            timeout: TIMEOUT,
        }
    }

    /// Tests only: loopback addresses and any port are allowed, so a local server can answer.
    #[cfg(test)]
    pub(crate) const fn loopback(timeout: Duration) -> Self {
        Self {
            allow_loopback: true,
            timeout,
        }
    }
}

// ---------------------------------------------------------------- addresses

fn v4_allowed(ip: Ipv4Addr, policy: &Policy) -> bool {
    if ip.is_loopback() {
        return policy.allow_loopback;
    }
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || a == 0                                  // 0.0.0.0/8, "this network"
        || (a == 100 && (64..=127).contains(&b))   // 100.64.0.0/10, carrier-grade NAT
        || (a == 192 && b == 0 && c == 0)          // 192.0.0.0/24, IETF protocol assignments
        || (a == 198 && (18..=19).contains(&b))    // 198.18.0.0/15, benchmarking
        || a >= 240) // 240.0.0.0/4, reserved
}

fn v6_allowed(ip: Ipv6Addr, policy: &Policy) -> bool {
    if ip.is_loopback() {
        return policy.allow_loopback;
    }
    let s = ip.segments();
    !(ip.is_unspecified()
        || ip.is_multicast()
        || ip.to_ipv4_mapped().is_some()           // ::ffff:0:0/96, IPv4-mapped
        || (s[..6] == [0, 0, 0, 0, 0, 0])          // ::/96, IPv4-compatible
        || (s[0] & 0xfe00) == 0xfc00               // fc00::/7, unique local
        || (s[0] & 0xffc0) == 0xfe80               // fe80::/10, link local
        || (s[0] & 0xffc0) == 0xfec0               // fec0::/10, site local
        || (s[0] == 0x2001 && s[1] == 0x0db8)      // 2001:db8::/32, documentation
        || (s[0] == 0x2001 && s[1] == 0)           // 2001::/32, Teredo
        || s[0] == 0x2002                          // 2002::/16, 6to4 (embeds an IPv4 address)
        || (s[0] == 0x0064 && s[1] == 0xff9b)) // 64:ff9b::/96, NAT64 (embeds an IPv4 address)
}

/// Whether the connection to `ip` is allowed: only public unicast addresses. The check is pure;
/// loopback is allowed only by the test policy.
pub(crate) fn address_allowed(ip: IpAddr, policy: &Policy) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_allowed(v4, policy),
        IpAddr::V6(v6) => v6_allowed(v6, policy),
    }
}

/// Resolves a host name to its addresses; injected so the checks can be tested without DNS.
#[async_trait]
pub(crate) trait Resolver: Send + Sync {
    /// Every address of `host`.
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>>;
}

/// The system resolver, run off the async threads.
pub(crate) struct SystemResolver;

#[async_trait]
impl Resolver for SystemResolver {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<IpAddr>> {
        let host = host.to_owned();
        tokio::task::spawn_blocking(move || {
            (host.as_str(), port)
                .to_socket_addrs()
                .map(|addrs| addrs.map(|a| a.ip()).collect())
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

// ---------------------------------------------------------------- URLs

/// Parses and checks one URL: absolute `http` or `https`, no user information, a host, port 80
/// or 443 (any port under the test policy), at most [`MAX_URL`] characters.
pub(crate) fn validate_url(raw: &str, policy: &Policy) -> Result<Url, BadUrl> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > MAX_URL {
        return Err(BadUrl("a URL of at most 2,000 characters"));
    }
    let mut url = Url::parse(raw).map_err(|_| BadUrl("not an absolute URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(BadUrl("only http and https URLs"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BadUrl("no user information in the URL"));
    }
    if url.host().is_none() {
        return Err(BadUrl("the URL has no host"));
    }
    if !policy.allow_loopback && !matches!(url.port_or_known_default(), Some(80 | 443)) {
        return Err(BadUrl("only ports 80 and 443"));
    }
    url.set_fragment(None);
    Ok(url)
}

fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Another component may have installed one already; either is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// The address a hop connects to: every address of the host must be allowed, the first is used.
async fn checked_address(
    url: &Url,
    resolver: &dyn Resolver,
    policy: &Policy,
) -> Result<SocketAddr, FetchError> {
    let port = url.port_or_known_default().unwrap_or(80);
    let ips = match url.host() {
        Some(Host::Ipv4(ip)) => vec![IpAddr::V4(ip)],
        Some(Host::Ipv6(ip)) => vec![IpAddr::V6(ip)],
        Some(Host::Domain(name)) => resolver
            .resolve(name, port)
            .await
            .map_err(|_| FetchError::Unavailable)?,
        None => return Err(FetchError::Refused("no host")),
    };
    if ips.is_empty() {
        return Err(FetchError::Unavailable);
    }
    if !ips.iter().all(|ip| address_allowed(*ip, policy)) {
        return Err(FetchError::Refused("not a public address"));
    }
    Ok(SocketAddr::new(ips[0], port))
}

// ---------------------------------------------------------------- fetching

/// A page as fetched: the final URL and the (capped) body.
#[derive(Debug)]
pub(crate) struct Page {
    pub(crate) url: Url,
    pub(crate) body: Vec<u8>,
}

fn remaining(deadline: Instant) -> Result<Duration, FetchError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(FetchError::Timeout)
}

/// Fetches `raw` under the SSRF controls.
pub(crate) async fn fetch(
    raw: &str,
    resolver: &dyn Resolver,
    policy: &Policy,
) -> Result<Page, FetchError> {
    install_crypto_provider();
    let deadline = Instant::now() + policy.timeout;
    let mut url = validate_url(raw, policy).map_err(|e| FetchError::Refused(e.0))?;
    for hop in 0..=MAX_REDIRECTS {
        let addr = tokio::time::timeout(
            remaining(deadline)?,
            checked_address(&url, resolver, policy),
        )
        .await
        .map_err(|_| FetchError::Timeout)??;
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .user_agent(USER_AGENT)
            .timeout(remaining(deadline)?);
        if let Some(Host::Domain(name)) = url.host() {
            builder = builder.resolve(name, addr);
        }
        let client = builder.build().map_err(|_| FetchError::Unavailable)?;
        let mut response = tokio::time::timeout(
            remaining(deadline)?,
            client
                .get(url.clone())
                .header("accept", "text/html")
                .header("accept-encoding", "identity")
                .send(),
        )
        .await
        .map_err(|_| FetchError::Timeout)?
        .map_err(|e| {
            if e.is_timeout() {
                FetchError::Timeout
            } else {
                FetchError::Unavailable
            }
        })?;
        let status = response.status();
        if status.is_redirection() {
            if hop == MAX_REDIRECTS {
                return Err(FetchError::Redirect);
            }
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or(FetchError::Redirect)?;
            let next = url.join(location).map_err(|_| FetchError::Redirect)?;
            url = validate_url(next.as_str(), policy).map_err(|e| FetchError::Refused(e.0))?;
            continue;
        }
        if !status.is_success() {
            return Err(FetchError::Unavailable);
        }
        let html = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.trim().to_ascii_lowercase().starts_with("text/html"));
        if !html {
            return Err(FetchError::Unavailable);
        }
        let mut body: Vec<u8> = Vec::new();
        loop {
            let chunk = tokio::time::timeout(remaining(deadline)?, response.chunk())
                .await
                .map_err(|_| FetchError::Timeout)?
                .map_err(|_| FetchError::Unavailable)?;
            let Some(chunk) = chunk else { break };
            let room = MAX_BODY - body.len();
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if body.len() >= MAX_BODY {
                break;
            }
        }
        return Ok(Page { url, body });
    }
    Err(FetchError::Redirect)
}

// ---------------------------------------------------------------- parsing

/// What a page says about itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Meta {
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) site: Option<String>,
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let window = &rest.as_bytes()[..rest.len().min(12)];
        let Some(end) = window.iter().position(|b| *b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => name
                .strip_prefix('#')
                .and_then(|n| {
                    n.strip_prefix(['x', 'X']).map_or_else(
                        || n.parse::<u32>().ok(),
                        |h| u32::from_str_radix(h, 16).ok(),
                    )
                })
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn clean(text: &str, max: usize) -> Option<String> {
    let decoded = decode_entities(text);
    let one: String = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    let one: String = one.chars().filter(|c| !c.is_control()).collect();
    let cut: String = one.chars().take(max).collect();
    (!cut.is_empty()).then_some(cut)
}

/// The attributes of a tag body (`meta property="og:title" content=...`), names lowercased.
fn attributes(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = body.as_bytes();
    let mut i = 0;
    // Skip the tag name.
    while i < b.len() && !b[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        let name = body[start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let quote = b[i];
                i += 1;
                let from = i;
                while i < b.len() && b[i] != quote {
                    i += 1;
                }
                value = body[from..i].to_owned();
                i += 1;
            } else {
                let from = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = body[from..i].to_owned();
            }
        }
        if !name.is_empty() {
            out.push((name, value));
        }
    }
    out
}

/// Reads the title, description and site name from the start of an HTML document: Open Graph
/// first, then Twitter cards, then `<title>` and `<meta name="description">`. Comments, scripts
/// and styles are skipped; the scan stops at `</head>`; a document without a head is scanned
/// whole.
pub(crate) fn parse_meta(body: &[u8]) -> Meta {
    let text = String::from_utf8_lossy(body);
    let lower = text.to_ascii_lowercase();
    let (mut og_title, mut tw_title, mut og_desc, mut tw_desc, mut desc, mut site) =
        (None, None, None, None, None, None);
    let mut title_tag: Option<String> = None;
    let mut i = 0;
    while let Some(off) = lower[i..].find('<') {
        let at = i + off;
        let rest = &lower[at..];
        if rest.starts_with("<!--") {
            i = lower[at + 4..]
                .find("-->")
                .map_or(lower.len(), |e| at + 4 + e + 3);
            continue;
        }
        let Some(end) = rest.find('>') else { break };
        let tag = &text[at + 1..at + end];
        let name_end = tag
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(tag.len());
        let name = tag[..name_end].to_ascii_lowercase();
        i = at + end + 1;
        match name.as_str() {
            "/head" | "body" => break,
            "script" | "style" => {
                let close = format!("</{name}");
                i = lower[i..].find(&close).map_or(lower.len(), |e| i + e);
            }
            "title" if title_tag.is_none() => {
                let to = lower[i..].find("</title").map_or(lower.len(), |e| i + e);
                title_tag = clean(&text[i..to], TITLE_MAX);
                i = to;
            }
            "meta" => {
                let attrs = attributes(tag);
                let get = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
                let key = get("property")
                    .or_else(|| get("name"))
                    .map(str::to_ascii_lowercase);
                let (Some(key), Some(content)) = (key, get("content")) else {
                    continue;
                };
                match key.as_str() {
                    "og:title" => og_title = og_title.or_else(|| clean(content, TITLE_MAX)),
                    "twitter:title" => tw_title = tw_title.or_else(|| clean(content, TITLE_MAX)),
                    "og:description" => {
                        og_desc = og_desc.or_else(|| clean(content, DESCRIPTION_MAX));
                    }
                    "twitter:description" => {
                        tw_desc = tw_desc.or_else(|| clean(content, DESCRIPTION_MAX));
                    }
                    "description" => desc = desc.or_else(|| clean(content, DESCRIPTION_MAX)),
                    "og:site_name" => site = site.or_else(|| clean(content, SITE_MAX)),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Meta {
        title: og_title.or(tw_title).or(title_tag),
        description: og_desc.or(tw_desc).or(desc),
        site,
    }
}

fn host_name(url: &Url) -> Option<String> {
    url.host_str()
        .map(|h| h.strip_prefix("www.").unwrap_or(h).to_owned())
        .and_then(|h| clean(&h, SITE_MAX))
}

/// The preview of `raw`, or why the URL itself is refused.
///
/// # Errors
/// [`BadUrl`] when the URL is not an acceptable `http` or `https` URL (`422`). Every failure
/// after that answers an `unavailable` preview.
pub(crate) async fn preview(
    raw: &str,
    resolver: &dyn Resolver,
    policy: &Policy,
) -> Result<LinkPreview, BadUrl> {
    validate_url(raw, policy)?;
    let raw = raw.trim();
    Ok(match fetch(raw, resolver, policy).await {
        Err(error) => {
            tracing::info!(?error, "link preview unavailable");
            LinkPreview::unavailable(raw)
        }
        Ok(page) => {
            let meta = parse_meta(&page.body);
            LinkPreview {
                url: raw.to_owned(),
                title: meta.title,
                description: meta.description,
                site: meta.site.or_else(|| host_name(&page.url)),
                status: PreviewStatus::Loaded,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::collections::HashMap;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    use super::*;

    fn strict() -> Policy {
        Policy::strict()
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    // ------------------------------------------------------------ addresses

    #[test]
    fn only_public_unicast_addresses_pass() {
        for ok in [
            "93.184.216.34",
            "8.8.8.8",
            "1.1.1.1",
            "2606:4700:4700::1111",
        ] {
            assert!(address_allowed(ip(ok), &strict()), "{ok}");
        }
        for refused in [
            "127.0.0.1",
            "127.255.0.3",
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "198.51.100.7",
            "203.0.113.9",
            "198.18.0.1",
            "192.0.0.8",
            "240.0.0.1",
            "::",
            "::1",
            "ff02::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "2001:db8::1",
            "2001:0:4136:e378::1",
            "2002:c000:204::1",
            "64:ff9b::808:808",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "::ffff:10.0.0.1",
            "::10.0.0.1",
        ] {
            assert!(!address_allowed(ip(refused), &strict()), "{refused}");
        }
    }

    #[test]
    fn the_test_policy_opens_loopback_only() {
        let open = Policy::loopback(Duration::from_secs(1));
        assert!(address_allowed(ip("127.0.0.1"), &open));
        assert!(address_allowed(ip("::1"), &open));
        assert!(!address_allowed(ip("10.0.0.1"), &open));
        assert!(!address_allowed(ip("169.254.169.254"), &open));
    }

    // ------------------------------------------------------------ URLs

    #[test]
    fn urls_are_checked_before_anything_is_fetched() {
        for ok in [
            "https://docs.example/a?b=1",
            "http://docs.example",
            "https://docs.example:443/x",
            "http://docs.example:80/x",
            "  https://docs.example/#frag  ",
        ] {
            assert!(validate_url(ok, &strict()).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "docs.example",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "ftp://docs.example/",
            "data:text/html,hi",
            "https://user@docs.example/",
            "https://user:pw@docs.example/",
            "https://docs.example:8080/",
            "http://docs.example:22/",
            "https://",
            "//docs.example",
        ] {
            assert!(validate_url(bad, &strict()).is_err(), "{bad}");
        }
        let long = format!("https://docs.example/{}", "a".repeat(MAX_URL));
        assert!(validate_url(&long, &strict()).is_err());
        let url = validate_url("https://docs.example/a#frag", &strict()).unwrap();
        assert_eq!(url.fragment(), None);
    }

    // ------------------------------------------------------------ parsing

    #[test]
    fn open_graph_beats_title_and_entities_are_decoded() {
        let html = br#"<!doctype html><html><head>
            <title>Plain &amp; title</title>
            <meta name="description" content="Plain description">
            <meta property="og:title" content="Rollout &lt;checklist&gt; &#38; more &#x41;">
            <meta property='og:description' content='A short guide
               to   staging.'>
            <meta property="og:site_name" content="Example Docs">
            </head><body><meta property="og:title" content="late"></body></html>"#;
        let m = parse_meta(html);
        assert_eq!(m.title.as_deref(), Some("Rollout <checklist> & more A"));
        assert_eq!(m.description.as_deref(), Some("A short guide to staging."));
        assert_eq!(m.site.as_deref(), Some("Example Docs"));
    }

    #[test]
    fn title_and_description_fall_back() {
        let m = parse_meta(
            b"<html><head><TITLE>\n  My   page \n</TITLE><META NAME=Description CONTENT=\"Hello\"></head>",
        );
        assert_eq!(m.title.as_deref(), Some("My page"));
        assert_eq!(m.description.as_deref(), Some("Hello"));
        assert_eq!(m.site, None);
        let m = parse_meta(
            br#"<meta name="twitter:title" content="Tw"><meta name="twitter:description" content="Td">"#,
        );
        assert_eq!(m.title.as_deref(), Some("Tw"));
        assert_eq!(m.description.as_deref(), Some("Td"));
    }

    #[test]
    fn a_missing_head_comments_scripts_and_garbage_are_survived() {
        let m = parse_meta(
            b"<!-- <title>no</title> --><script>var t = '<title>script</title>';</script><title>Yes</title>",
        );
        assert_eq!(m.title.as_deref(), Some("Yes"));
        assert_eq!(parse_meta(b""), Meta::default());
        assert_eq!(parse_meta(b"just text"), Meta::default());
        assert_eq!(
            parse_meta(b"<title>open"),
            Meta {
                title: Some("open".into()),
                ..Meta::default()
            }
        );
        assert_eq!(parse_meta(&[0xff, 0xfe, b'<', b'm']), Meta::default());
        // A multi-byte character near an ampersand must not panic.
        let m = parse_meta(
            "<title>caf\u{e9} &\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}</title>".as_bytes(),
        );
        assert!(m.title.is_some());
    }

    #[test]
    fn fields_are_capped() {
        let title = "t".repeat(500);
        let html = format!(
            "<title>{title}</title><meta property=\"og:description\" content=\"{}\">",
            "d".repeat(900)
        );
        let m = parse_meta(html.as_bytes());
        assert_eq!(m.title.unwrap().chars().count(), TITLE_MAX);
        assert_eq!(m.description.unwrap().chars().count(), DESCRIPTION_MAX);
    }

    // ------------------------------------------------------------ fetching

    struct Fixed(HashMap<String, Vec<IpAddr>>);

    #[async_trait]
    impl Resolver for Fixed {
        async fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
            self.0
                .get(host)
                .cloned()
                .ok_or_else(|| std::io::Error::other("no such host"))
        }
    }

    fn resolver(entries: &[(&str, &[&str])]) -> Fixed {
        Fixed(
            entries
                .iter()
                .map(|(h, ips)| ((*h).to_owned(), ips.iter().map(|i| ip(i)).collect()))
                .collect(),
        )
    }

    fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n").into_bytes();
        for (k, v) in headers {
            out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
        }
        out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
        out.extend_from_slice(body);
        out
    }

    fn html(body: &str) -> Vec<u8> {
        response(
            "200 OK",
            &[("Content-Type", "text/html; charset=utf-8")],
            body.as_bytes(),
        )
    }

    /// A one-thread HTTP server on loopback: `handler(path, user_agent, port)` makes the reply.
    fn serve(handler: impl Fn(&str, &str, u16) -> Vec<u8> + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let agent = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .starts_with("user-agent:")
                            .then(|| l[11..].trim().to_owned())
                    })
                    .unwrap_or_default();
                let reply = handler(&path, &agent, port);
                let _ = stream.write_all(&reply);
                let _ = stream.flush();
            }
        });
        port
    }

    fn open() -> Policy {
        Policy::loopback(Duration::from_secs(5))
    }

    #[tokio::test]
    async fn a_page_is_fetched_with_the_generic_agent() {
        let port = serve(|_, agent, _| {
            html(&format!(
                "<title>Agent {agent}</title><meta property=\"og:site_name\" content=\"Docs\">"
            ))
        });
        let r = resolver(&[]);
        let p = preview(&format!("http://127.0.0.1:{port}/page#x"), &r, &open())
            .await
            .unwrap();
        assert_eq!(p.status, PreviewStatus::Loaded);
        assert_eq!(p.title.as_deref(), Some("Agent wrapt-link-preview"));
        assert_eq!(p.site.as_deref(), Some("Docs"));
        assert_eq!(p.url, format!("http://127.0.0.1:{port}/page#x"));
    }

    #[tokio::test]
    async fn the_site_defaults_to_the_host_and_names_are_pinned_to_the_checked_address() {
        let port = serve(|_, _, _| html("<title>Hi</title>"));
        let r = resolver(&[("www.docs.example", &["127.0.0.1"])]);
        let p = preview(&format!("http://www.docs.example:{port}/"), &r, &open())
            .await
            .unwrap();
        assert_eq!(p.status, PreviewStatus::Loaded);
        assert_eq!(p.site.as_deref(), Some("docs.example"));
    }

    #[tokio::test]
    async fn every_resolved_address_must_be_public() {
        let r = resolver(&[
            ("mixed.example", &["93.184.216.34", "10.0.0.5"]),
            ("private.example", &["192.168.0.10"]),
            ("mapped.example", &["::ffff:127.0.0.1"]),
            ("metadata.example", &["169.254.169.254"]),
        ]);
        for host in [
            "mixed.example",
            "private.example",
            "mapped.example",
            "metadata.example",
        ] {
            let err = fetch(&format!("http://{host}/"), &r, &strict())
                .await
                .unwrap_err();
            assert!(matches!(err, FetchError::Refused(_)), "{host}: {err:?}");
            let p = preview(&format!("http://{host}/"), &r, &strict())
                .await
                .unwrap();
            assert_eq!(p.status, PreviewStatus::Unavailable);
            assert_eq!((p.title, p.description, p.site), (None, None, None));
        }
        // Literal addresses are checked the same way, and the default policy refuses loopback.
        for url in [
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://10.1.2.3/",
            "http://[::ffff:10.0.0.1]/",
            "http://2130706433/",
        ] {
            let err = fetch(url, &r, &strict()).await.unwrap_err();
            assert!(matches!(err, FetchError::Refused(_)), "{url}: {err:?}");
        }
        // An unknown name is unavailable, not a panic.
        assert_eq!(
            fetch("http://nowhere.example/", &r, &strict())
                .await
                .unwrap_err(),
            FetchError::Unavailable
        );
    }

    #[tokio::test]
    async fn bad_urls_are_errors_not_unavailable_previews() {
        let r = resolver(&[]);
        for url in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://user:pw@docs.example/",
            "http://docs.example:8080/",
            "nope",
        ] {
            assert!(preview(url, &r, &strict()).await.is_err(), "{url}");
        }
    }

    #[tokio::test]
    async fn a_redirect_to_a_private_address_or_scheme_is_refused() {
        let port = serve(|path, _, _| match path {
            "/to-private" => response("302 Found", &[("Location", "http://10.0.0.1/admin")], b""),
            "/to-metadata" => response(
                "301 Moved",
                &[("Location", "http://169.254.169.254/latest/")],
                b"",
            ),
            "/to-file" => response("302 Found", &[("Location", "file:///etc/passwd")], b""),
            "/to-userinfo" => response(
                "302 Found",
                &[("Location", "http://u:p@docs.example/")],
                b"",
            ),
            "/none" => response("302 Found", &[], b""),
            _ => html("<title>ok</title>"),
        });
        let r = resolver(&[]);
        for path in ["to-private", "to-metadata", "to-file", "to-userinfo"] {
            let err = fetch(&format!("http://127.0.0.1:{port}/{path}"), &r, &open())
                .await
                .unwrap_err();
            assert!(matches!(err, FetchError::Refused(_)), "{path}: {err:?}");
        }
        // A redirect without a location is not followed.
        let err = fetch(&format!("http://127.0.0.1:{port}/none"), &r, &open())
            .await
            .unwrap_err();
        assert_eq!(err, FetchError::Redirect);
    }

    #[tokio::test]
    async fn a_relative_redirect_is_followed_and_four_hops_are_too_many() {
        let port = serve(|path, _, _| match path {
            "/a" => response("302 Found", &[("Location", "/b")], b""),
            "/b" => html("<title>Landed</title>"),
            _ => response("302 Found", &[("Location", "/loop")], b""),
        });
        let r = resolver(&[]);
        let p = preview(&format!("http://127.0.0.1:{port}/a"), &r, &open())
            .await
            .unwrap();
        assert_eq!(p.title.as_deref(), Some("Landed"));
        let err = fetch(&format!("http://127.0.0.1:{port}/loop"), &r, &open())
            .await
            .unwrap_err();
        assert_eq!(err, FetchError::Redirect);
    }

    #[tokio::test]
    async fn only_html_is_read_and_errors_are_unavailable() {
        let port = serve(|path, _, _| match path {
            "/json" => response(
                "200 OK",
                &[("Content-Type", "application/json")],
                b"{\"title\":\"x\"}",
            ),
            "/none" => response("200 OK", &[], b"<title>no type</title>"),
            "/missing" => response(
                "404 Not Found",
                &[("Content-Type", "text/html")],
                b"<title>gone</title>",
            ),
            "/png" => response("200 OK", &[("Content-Type", "image/png")], b"\x89PNG"),
            _ => html("<title>ok</title>"),
        });
        let r = resolver(&[]);
        for path in ["json", "none", "missing", "png"] {
            let p = preview(&format!("http://127.0.0.1:{port}/{path}"), &r, &open())
                .await
                .unwrap();
            assert_eq!(p.status, PreviewStatus::Unavailable, "{path}");
            assert_eq!(p.title, None, "{path}");
        }
    }

    #[tokio::test]
    async fn a_large_body_is_cut_at_the_cap() {
        let port = serve(|_, _, _| {
            let mut body = b"<title>Early</title>".to_vec();
            body.resize(MAX_BODY + 100_000, b' ');
            body.extend_from_slice(b"<meta property=\"og:site_name\" content=\"Too late\">");
            html(std::str::from_utf8(&body).unwrap())
        });
        let r = resolver(&[]);
        let page = fetch(&format!("http://127.0.0.1:{port}/"), &r, &open())
            .await
            .unwrap();
        assert_eq!(page.body.len(), MAX_BODY);
        let p = preview(&format!("http://127.0.0.1:{port}/"), &r, &open())
            .await
            .unwrap();
        assert_eq!(p.title.as_deref(), Some("Early"));
        assert_eq!(p.site.as_deref(), Some("127.0.0.1"));
    }

    struct Stalled;

    #[async_trait]
    impl Resolver for Stalled {
        async fn resolve(&self, _host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn a_stalled_lookup_hits_the_overall_deadline() {
        let policy = Policy::loopback(Duration::from_millis(200));
        let started = Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(3),
            fetch("http://stalled.example/", &Stalled, &policy),
        )
        .await;
        let err = outcome.expect("the fetch itself must give up").unwrap_err();
        assert_eq!(err, FetchError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(2));
        let p = tokio::time::timeout(
            Duration::from_secs(3),
            preview("http://stalled.example/", &Stalled, &policy),
        )
        .await
        .expect("the preview must give up")
        .unwrap();
        assert_eq!(p.status, PreviewStatus::Unavailable);
    }

    #[tokio::test]
    async fn a_slow_server_times_out_as_unavailable() {
        let port = serve(|_, _, _| {
            std::thread::sleep(Duration::from_millis(1500));
            html("<title>late</title>")
        });
        let r = resolver(&[]);
        let policy = Policy::loopback(Duration::from_millis(300));
        let started = Instant::now();
        let err = fetch(&format!("http://127.0.0.1:{port}/"), &r, &policy)
            .await
            .unwrap_err();
        assert_eq!(err, FetchError::Timeout);
        assert!(started.elapsed() < Duration::from_millis(1200));
        let p = preview(&format!("http://127.0.0.1:{port}/"), &r, &policy)
            .await
            .unwrap();
        assert_eq!(p.status, PreviewStatus::Unavailable);
    }
}
