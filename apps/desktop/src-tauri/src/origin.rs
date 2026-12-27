//! Instance origins and the path rules around them. No Tauri types.
//!
//! An origin is `https://host[:port]`, or `http://` only for `localhost`, `127.0.0.1` and `[::1]`:
//! no path, query, userinfo or fragment, host lower-cased, default port dropped.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use url::{Host, Url};

/// The longest path (with query and fragment) the shell accepts from outside.
pub const MAX_PATH_LEN: usize = 2048;

/// Why an origin was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OriginError {
    #[error("not a valid address")]
    Invalid,
    #[error("only https is allowed (http only for localhost)")]
    Scheme,
    #[error("the address must be just a host and an optional port")]
    NotAnOrigin,
}

/// A normalised, allow-listable instance origin.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin(String);

impl Origin {
    /// Parses and normalises `raw`.
    ///
    /// # Errors
    /// [`OriginError`] for anything but an `https` origin or a loopback `http` origin.
    pub fn parse(raw: &str) -> Result<Self, OriginError> {
        let url = Url::parse(raw).map_err(|_| OriginError::Invalid)?;
        let loopback = matches!(
            url.host(),
            Some(Host::Domain("localhost" | "LOCALHOST"))
                | Some(Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
                | Some(Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
        );
        match url.scheme() {
            "https" => {}
            "http" if loopback => {}
            _ => return Err(OriginError::Scheme),
        }
        if url.host().is_none() {
            return Err(OriginError::Invalid);
        }
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || url.port() == Some(0)
        {
            return Err(OriginError::NotAnOrigin);
        }
        Ok(Self(url.origin().ascii_serialization()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `host` or `host:port`, as it appears in a `workplace://` link.
    #[must_use]
    pub fn host_port(&self) -> &str {
        self.0.split_once("://").map_or("", |(_, rest)| rest)
    }

    #[must_use]
    pub fn is_loopback(&self) -> bool {
        let host = self.host_port();
        let host = if host.starts_with('[') {
            host.split_once(']')
                .map_or(host, |(h, _)| &host[..=h.len()])
        } else {
            host.split(':').next().unwrap_or(host)
        };
        matches!(host, "localhost" | "127.0.0.1" | "[::1]")
    }

    /// Whether `url` has exactly this origin.
    #[must_use]
    pub fn contains(&self, url: &Url) -> bool {
        url.origin().ascii_serialization() == self.0
    }

    /// This origin plus `path_and_rest` (a safe path with optional query and fragment).
    #[must_use]
    pub fn join(&self, path_and_rest: &str) -> Option<Url> {
        if !is_safe_path(path_and_rest) {
            return None;
        }
        let url = Url::parse(&format!("{}{path_and_rest}", self.0)).ok()?;
        self.contains(&url).then_some(url)
    }
}

impl Serialize for Origin {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Origin {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| char::from(b).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(u8::try_from(h * 16 + l).unwrap_or(0));
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Whether `text` (a path, optionally followed by a query and a fragment) is safe to join to an
/// origin: it starts with a single `/`, is at most [`MAX_PATH_LEN`] bytes, has no backslash or
/// control character (also percent-encoded) and no `.` or `..` segment (also percent-encoded).
#[must_use]
pub fn is_safe_path(text: &str) -> bool {
    if text.len() > MAX_PATH_LEN || !text.starts_with('/') {
        return false;
    }
    if text.starts_with("//") || text.chars().any(|c| c == '\\' || c.is_control()) {
        return false;
    }
    let path = text.split(['?', '#']).next().unwrap_or(text);
    let decoded = percent_decode(path);
    if decoded
        .iter()
        .any(|b| *b == b'\\' || *b < 0x20 || *b == 0x7f)
    {
        return false;
    }
    !decoded
        .split(|b| *b == b'/')
        .any(|segment| segment == b".." || segment == b".")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn ok(s: &str) -> String {
        Origin::parse(s).unwrap().as_str().to_owned()
    }

    #[test]
    fn accepts_https_hosts_and_ports() {
        assert_eq!(ok("https://acme.example"), "https://acme.example");
        assert_eq!(ok("https://acme.example/"), "https://acme.example");
        assert_eq!(ok("https://acme.example:8443"), "https://acme.example:8443");
        assert_eq!(ok("https://acme.example:443"), "https://acme.example");
    }

    #[test]
    fn lowercases_the_host() {
        assert_eq!(ok("https://ACME.Example"), "https://acme.example");
        assert_eq!(ok("HTTPS://Acme.EXAMPLE:9000"), "https://acme.example:9000");
    }

    #[test]
    fn http_only_for_loopback() {
        assert_eq!(ok("http://localhost:3000"), "http://localhost:3000");
        assert_eq!(ok("http://127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(ok("http://[::1]:8080"), "http://[::1]:8080");
        assert_eq!(ok("http://LOCALHOST"), "http://localhost");
        for bad in [
            "http://acme.example",
            "http://10.0.0.1",
            "http://127.0.0.2",
            "http://localhost.example",
        ] {
            assert!(Origin::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn loopback_flag() {
        assert!(Origin::parse("http://[::1]:1").unwrap().is_loopback());
        assert!(Origin::parse("https://localhost").unwrap().is_loopback());
        assert!(!Origin::parse("https://acme.example").unwrap().is_loopback());
    }

    #[test]
    fn refuses_everything_else() {
        for bad in [
            "",
            "acme.example",
            "ftp://acme.example",
            "workplace://acme.example",
            "javascript:alert(1)",
            "https://user@acme.example",
            "https://user:pw@acme.example",
            "https://acme.example/path",
            "https://acme.example/?q=1",
            "https://acme.example/?",
            "https://acme.example/#f",
            "https://acme.example#",
            "https://",
            "https://acme.example:0",
            "https://acme.example:99999",
            "https://acme .example",
        ] {
            assert!(Origin::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn join_keeps_the_origin() {
        let o = Origin::parse("https://acme.example").unwrap();
        assert_eq!(
            o.join("/r/T-1?x=1#f").unwrap().as_str(),
            "https://acme.example/r/T-1?x=1#f"
        );
        assert!(o.join("r/T-1").is_none());
        assert!(o.join("//evil.example/x").is_none());
        assert!(o.join("/a/../b").is_none());
    }

    #[test]
    fn contains_is_an_exact_origin_match() {
        let o = Origin::parse("https://acme.example").unwrap();
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(o.contains(&u("https://acme.example/x")));
        assert!(o.contains(&u("https://ACME.example:443/x")));
        assert!(!o.contains(&u("http://acme.example/x")));
        assert!(!o.contains(&u("https://acme.example:8443/x")));
        assert!(!o.contains(&u("https://evil.example/x")));
        assert!(!o.contains(&u("https://acme.example.evil.example/x")));
    }

    #[test]
    fn safe_paths() {
        for good in ["/", "/r/T-1", "/threads/TH-7?tab=a#x", "/a%20b"] {
            assert!(is_safe_path(good), "{good}");
        }
        for bad in [
            "",
            "r/x",
            "//evil.example",
            "/\\evil.example",
            "/a\\b",
            "/a/../b",
            "/a/%2e%2e/b",
            "/a/%2E%2e",
            "/..",
            "/a/%5cb",
            "/a\nb",
            "/a\u{7f}b",
            "/a%00b",
            "/a%0ab",
            "https://evil.example",
        ] {
            assert!(!is_safe_path(bad), "{bad:?}");
        }
        assert!(!is_safe_path(&format!("/{}", "a".repeat(2048))));
        assert!(is_safe_path(&format!("/{}", "a".repeat(2047))));
    }

    #[test]
    fn dotdot_in_a_query_is_not_a_path_segment() {
        assert!(is_safe_path("/x?next=../a"));
    }
}
