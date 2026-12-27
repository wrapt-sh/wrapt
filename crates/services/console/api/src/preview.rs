//! Private preview host grammar and post-authentication redirect paths.

/// A private dev-server endpoint, with a canonical uppercase thread key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewHost {
    /// Destination port (1025 through 65535).
    pub port: u16,
    /// Canonical thread key (`TH-` and a positive integer without leading zeros).
    pub thread_key: String,
}

impl PreviewHost {
    /// Parses `<port>--th-<n>.<preview_domain>` case-insensitively. The configured domain includes
    /// its listener port when present; no extra labels, port normalization or leading zeros.
    #[must_use]
    pub fn parse(host_header: &str, preview_domain: &str) -> Option<Self> {
        let host = host_header.to_ascii_lowercase();
        let domain = preview_domain.to_ascii_lowercase();
        let prefix = host.strip_suffix(&format!(".{domain}"))?;
        let (port, thread) = prefix.split_once("--")?;
        if port.is_empty() || port.starts_with('0') || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let port: u16 = port.parse().ok()?;
        if port <= 1024 {
            return None;
        }
        let number = thread.strip_prefix("th-")?;
        if number.is_empty()
            || number.starts_with('0')
            || !number.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        Some(Self {
            port,
            thread_key: format!("TH-{number}"),
        })
    }

    /// Formats a validated endpoint for the configured preview domain (including its port).
    #[must_use]
    pub fn format(&self, preview_domain: &str) -> String {
        format!(
            "{}--{}.{}",
            self.port,
            self.thread_key.to_ascii_lowercase(),
            preview_domain.to_ascii_lowercase()
        )
    }
}

/// Keeps an absolute path with a single leading slash; unsafe redirect targets become `/`.
#[must_use]
pub fn sanitize_next(next: &str) -> String {
    if !next.starts_with('/')
        || next.contains("//")
        || next.contains('\\')
        || next.chars().any(char::is_control)
    {
        return "/".into();
    }
    next.to_owned()
}
