//! The one rule for opening a URL in the system browser. No Tauri types.

use url::{Host, Url};

use crate::origin::MAX_PATH_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this link cannot be opened outside the app")]
pub struct ExternalError;

/// Accepts an `https` URL, or an `http` URL to `localhost`, `127.0.0.1` or `[::1]`; nothing else
/// (no other scheme, no userinfo, no control characters, at most 2048 bytes).
///
/// # Errors
/// [`ExternalError`] for everything else.
pub fn validate(raw: &str) -> Result<Url, ExternalError> {
    if raw.len() > MAX_PATH_LEN || raw.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(ExternalError);
    }
    let lower = raw.to_ascii_lowercase();
    let after_scheme = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or(ExternalError)?;
    // `Url` ignores extra slashes after a special scheme; the text must not rely on that.
    if after_scheme.starts_with('/') {
        return Err(ExternalError);
    }
    let url = Url::parse(raw).map_err(|_| ExternalError)?;
    if !url.username().is_empty() || url.password().is_some() || url.host().is_none() {
        return Err(ExternalError);
    }
    match url.scheme() {
        "https" => Ok(url),
        "http"
            if matches!(
                url.host(),
                Some(Host::Domain("localhost"))
                    | Some(Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
                    | Some(Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
            ) =>
        {
            Ok(url)
        }
        _ => Err(ExternalError),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn accepts_https_and_loopback_http() {
        for good in [
            "https://docs.example/page?x=1#y",
            "https://acme.example:8443/",
            "http://localhost:3000/x",
            "http://127.0.0.1:8080",
            "http://[::1]:8080/x",
            "HTTPS://Docs.Example/",
        ] {
            assert!(validate(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn refuses_everything_else() {
        for bad in [
            "",
            "http://docs.example/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "workplace://acme.example/x", // legacy (ADR-0124): removed in WR3
            "wrapt://acme.example/x",
            "mailto:a@b.example",
            "tel:123",
            "data:text/html,x",
            "ftp://docs.example/",
            "https://user:pw@docs.example/",
            "https://user@docs.example/",
            "https:///x",
            "https://docs.example/a\nb",
            "https://docs.example/a\u{0}b",
            "/relative",
            "//docs.example/x",
            "vscode://x",
            "http://localhost.example/",
        ] {
            assert!(validate(bad).is_err(), "{bad:?}");
        }
        assert!(validate(&format!("https://docs.example/{}", "a".repeat(2100))).is_err());
    }

    #[test]
    fn returns_the_parsed_url() {
        assert_eq!(
            validate("https://Docs.example/a").unwrap().as_str(),
            "https://docs.example/a"
        );
    }
}
