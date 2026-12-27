//! Domain, host and website normalisation (moved verbatim from the CRM's
//! `matching/normalize.rs`, DR2a, ADR-0082).
//!
//! A domain is lowercase ASCII, without scheme, credentials, port, path, trailing dot and `www.`,
//! reduced to its registrable domain by the public suffix list; its private section keeps
//! `foo.github.io` as it is.

use url::{Host, Url};

/// A refused input; the message never echoes the supplied text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalizeError {
    /// Not a domain with a registrable part.
    Domain,
    /// Not an email address.
    Email,
    /// Not an `http(s)://` URL or a bare domain.
    Website,
}

impl std::fmt::Display for NormalizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Domain => "not a registrable domain",
            Self::Email => "not an email address",
            Self::Website => "not a website",
        })
    }
}

impl std::error::Error for NormalizeError {}

/// A normalised website.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedWebsite {
    /// The URL to store: the input when it had a scheme, else `https://<input>`; host in ASCII.
    pub website: String,
    /// The registrable domain of the host.
    pub domain: String,
}

/// The ASCII, lowercase host of `rest` (no scheme), without a trailing dot.
pub(crate) fn ascii_host(rest: &str) -> Option<String> {
    if rest.is_empty() || rest.contains(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(&format!("https://{rest}")).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.host()? {
        Host::Domain(host) => {
            let host = host.trim_end_matches('.');
            (!host.is_empty() && !host.contains("..")).then(|| host.to_owned())
        }
        Host::Ipv4(_) | Host::Ipv6(_) => None,
    }
}

fn strip_scheme(input: &str) -> &str {
    input.split_once("://").map_or(input, |(_, rest)| rest)
}

/// The registrable domain of a host that is already ASCII and lowercase.
pub(crate) fn registrable(host: &str) -> Option<String> {
    let host = host.strip_prefix("www.").unwrap_or(host);
    psl::domain_str(host)
        .filter(|domain| domain.contains('.'))
        .map(str::to_owned)
}

/// Reduces a domain, host or URL to its registrable ASCII domain.
///
/// # Errors
/// [`NormalizeError::Domain`] for an empty input, an IP address, a public suffix, a single label
/// or text that is not a host name.
pub fn normalize_domain(input: &str) -> Result<String, NormalizeError> {
    let host = ascii_host(strip_scheme(input.trim())).ok_or(NormalizeError::Domain)?;
    registrable(&host).ok_or(NormalizeError::Domain)
}

/// The lowercase ASCII host of a domain, host or URL, without `www.`, a port or a path. Unlike
/// [`normalize_domain`] it keeps subdomains, so domain rules such as `resource.calendar.google.com`
/// can match.
///
/// # Errors
/// [`NormalizeError::Domain`] unless the input is a host name with a registrable part.
pub fn normalize_host(input: &str) -> Result<String, NormalizeError> {
    let host = ascii_host(strip_scheme(input.trim())).ok_or(NormalizeError::Domain)?;
    registrable(&host).ok_or(NormalizeError::Domain)?;
    Ok(host.strip_prefix("www.").unwrap_or(&host).to_owned())
}

/// Checks the website rule (CRM-FR-07): `http(s)://...` or a bare domain.
///
/// # Errors
/// [`NormalizeError::Website`] otherwise.
pub fn normalize_website(input: &str) -> Result<NormalizedWebsite, NormalizeError> {
    let input = input.trim();
    let lower = input.to_ascii_lowercase();
    let has_scheme = lower.starts_with("http://") || lower.starts_with("https://");
    if input.contains("://") && !has_scheme {
        return Err(NormalizeError::Website);
    }
    let candidate = if has_scheme {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    if candidate.contains(char::is_whitespace) {
        return Err(NormalizeError::Website);
    }
    let url = Url::parse(&candidate).map_err(|_| NormalizeError::Website)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(NormalizeError::Website);
    }
    let Some(Host::Domain(host)) = url.host() else {
        return Err(NormalizeError::Website);
    };
    let domain = registrable(host.trim_end_matches('.')).ok_or(NormalizeError::Website)?;
    let website = url.to_string();
    let website = if url.path() == "/" && url.query().is_none() && url.fragment().is_none() {
        website.trim_end_matches('/').to_owned()
    } else {
        website
    };
    Ok(NormalizedWebsite { website, domain })
}

/// A display name for a suggestion: the first label of the registrable domain, in title case,
/// with `-` and `_` as word breaks.
#[must_use]
pub fn derive_name(domain: &str) -> String {
    let label = domain.split('.').next().unwrap_or(domain);
    label
        .split(['-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect::<String>()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The registrable ASCII domain of a domain, host or URL, or `None` when [`normalize_domain`]
/// refuses it.
#[must_use]
pub fn registrable_domain(input: &str) -> Option<String> {
    normalize_domain(input).ok()
}
