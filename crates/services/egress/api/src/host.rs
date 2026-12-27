//! Host names and host patterns (AG3 plan D3).
//!
//! A host is normalised before any decision: ASCII lower case, one trailing dot removed, LDH labels
//! of 1 to 63 characters, at most 253 characters in total, at least two labels. Non-ASCII names are
//! refused (clients send punycode). IP literals in any form are never names.

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Why a host or a pattern was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    /// Empty after removing the trailing dot.
    #[error("empty host")]
    Empty,
    /// More than 253 characters.
    #[error("host longer than 253 characters")]
    TooLong,
    /// A label is empty, longer than 63 characters, or not letters, digits and hyphens.
    #[error("invalid label")]
    InvalidLabel,
    /// Contains non-ASCII characters; use punycode.
    #[error("non-ASCII host")]
    NonAscii,
    /// Fewer than two labels.
    #[error("host needs at least two labels")]
    TooFewLabels,
    /// An IP address in any notation.
    #[error("IP literal")]
    IpLiteral,
    /// `*` alone, or a wildcard anywhere but the leading `*.`.
    #[error("wildcard must be a leading `*.`")]
    BadWildcard,
    /// `*.com`, `*.co.uk` and the like.
    #[error("wildcard over a public suffix")]
    PublicSuffixWildcard,
}

/// A normalised host name. Cannot be an IP literal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Host(String);

impl Host {
    /// Normalises `input`.
    ///
    /// # Errors
    ///
    /// [`HostError`] when the input is not an acceptable host name.
    pub fn parse(input: &str) -> Result<Self, HostError> {
        normalize(input, 2).map(Self)
    }

    /// The normalised name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Host {
    type Err = HostError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Whether `s` (already ASCII, any case) is an IP address in a form a client or a URL parser could
/// turn into one: dotted, v6 (bracketed or not), or the numeric forms such as `2130706433`,
/// `0x7f.1` and `0177.0.0.1`. The rule is the WHATWG one: a name whose last label is all digits or
/// `0x` plus hex digits is an IPv4 address.
fn looks_like_ip(s: &str) -> bool {
    if s.starts_with('[') || s.contains(':') || s.parse::<IpAddr>().is_ok() {
        return true;
    }
    let last = s.rsplit('.').next().unwrap_or(s);
    if last.is_empty() {
        return false;
    }
    let numeric = last.bytes().all(|b| b.is_ascii_digit());
    let hex = last
        .strip_prefix("0x")
        .or_else(|| last.strip_prefix("0X"))
        .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
    numeric || hex
}

fn normalize(input: &str, min_labels: usize) -> Result<String, HostError> {
    if !input.is_ascii() {
        return Err(HostError::NonAscii);
    }
    let lower = input.to_ascii_lowercase();
    let name = lower.strip_suffix('.').unwrap_or(&lower);
    if name.is_empty() {
        return Err(HostError::Empty);
    }
    if looks_like_ip(name) {
        return Err(HostError::IpLiteral);
    }
    if name.len() > 253 {
        return Err(HostError::TooLong);
    }
    let mut labels = 0;
    for label in name.split('.') {
        labels += 1;
        let ok = (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !ok {
            return Err(HostError::InvalidLabel);
        }
    }
    if labels < min_labels {
        return Err(HostError::TooFewLabels);
    }
    Ok(name.to_owned())
}

/// An exact host or `*.suffix`, which matches any deeper subdomain but not the apex.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HostPattern {
    /// Exactly this host.
    Exact(Host),
    /// Any host strictly below this suffix.
    Wildcard(String),
}

impl HostPattern {
    /// Parses `host` or `*.suffix`.
    ///
    /// # Errors
    ///
    /// [`HostError`] for a bad host, `*` alone, a wildcard in any other position, or a wildcard
    /// over a public suffix.
    pub fn parse(input: &str) -> Result<Self, HostError> {
        if let Some(rest) = input.strip_prefix("*.") {
            if rest.contains('*') {
                return Err(HostError::BadWildcard);
            }
            let suffix = normalize(rest, 1)?;
            // A public suffix has no registrable domain of its own.
            if psl::domain(suffix.as_bytes()).is_none() {
                return Err(HostError::PublicSuffixWildcard);
            }
            return Ok(Self::Wildcard(suffix));
        }
        if input.contains('*') {
            return Err(HostError::BadWildcard);
        }
        Host::parse(input).map(Self::Exact)
    }

    /// Whether `host` matches.
    #[must_use]
    pub fn matches(&self, host: &Host) -> bool {
        match self {
            Self::Exact(h) => h == host,
            Self::Wildcard(suffix) => host
                .as_str()
                .strip_suffix(suffix.as_str())
                .is_some_and(|head| head.len() > 1 && head.ends_with('.')),
        }
    }
}

impl fmt::Display for HostPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact(h) => h.fmt(f),
            Self::Wildcard(s) => write!(f, "*.{s}"),
        }
    }
}

impl FromStr for HostPattern {
    type Err = HostError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for HostPattern {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for HostPattern {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// Whether any pattern in `patterns` matches `host`.
#[must_use]
pub fn any_matches(patterns: &[HostPattern], host: &Host) -> bool {
    patterns.iter().any(|p| p.matches(host))
}
