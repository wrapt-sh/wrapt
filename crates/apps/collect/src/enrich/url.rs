//! Host matching shared by the allow list (WEB-FR-02) and the referrer classes.

use wrapt_analytics_api::HostEntry;

/// Does the host pattern match `host`? An exact pattern matches itself; `*.shop.example` matches
/// any subdomain (`a.shop.example`, `a.b.shop.example`) but not `shop.example` itself.
#[must_use]
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let (pattern, host) = (pattern.to_ascii_lowercase(), host.to_ascii_lowercase());
    match pattern.strip_prefix("*.") {
        Some(suffix) => host
            .strip_suffix(suffix)
            .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
        None => pattern == host,
    }
}

/// The entry that admits `host`; an exact entry wins over a wildcard.
#[must_use]
pub fn find_host<'a>(hosts: &'a [HostEntry], host: &str) -> Option<&'a HostEntry> {
    hosts
        .iter()
        .find(|e| !e.host.starts_with("*.") && host_matches(&e.host, host))
        .or_else(|| hosts.iter().find(|e| host_matches(&e.host, host)))
}

/// The lower-case host of a URL without `www.` and port; empty when it has none.
#[must_use]
pub fn bare_host(url: &str) -> String {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(&host).to_owned()
}
