//! Email normalisation: the CRM's `normalize_email` and `match_key` (moved verbatim from
//! `matching/normalize.rs`, DR2a) and Analytics' `canonical_email` (moved verbatim from
//! `identity.rs`). The two differ on purpose and keep their own names: the canonical form keeps
//! `+tag` and dots (it is an identity), the match key drops them (it is a matching key).
//!
//! Rules: an email is trimmed and lowercased with its domain in ASCII (IDNA); its `match_key`
//! drops a `+tag` and, for Gmail, the dots of the local part and `googlemail.com` becomes
//! `gmail.com`.

use url::{Host, Url};

use crate::domain::{NormalizeError, ascii_host, registrable};

/// A normalised email address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedEmail {
    /// The lowercase address with an ASCII domain.
    pub email: String,
    /// The key persons are matched on (`+tag` and Gmail dots removed).
    pub match_key: String,
    /// The address's domain after normalisation (not reduced to the registrable part).
    pub domain: String,
}

/// Normalises an email address.
///
/// # Errors
/// [`NormalizeError::Email`] unless the input is `local@domain` with a plain local part and a
/// domain that has a registrable part.
pub fn normalize_email(input: &str) -> Result<NormalizedEmail, NormalizeError> {
    let input = input.trim();
    let (local, domain) = input.rsplit_once('@').ok_or(NormalizeError::Email)?;
    if local.is_empty()
        || local.contains('@')
        || local.contains(char::is_whitespace)
        || local.len() > 64
    {
        return Err(NormalizeError::Email);
    }
    let host = ascii_host(domain).ok_or(NormalizeError::Email)?;
    registrable(&host).ok_or(NormalizeError::Email)?;
    let local = local.to_lowercase();
    let base = local
        .split_once('+')
        .map_or(local.as_str(), |(base, _)| base);
    if base.is_empty() {
        return Err(NormalizeError::Email);
    }
    let gmail = host == "gmail.com" || host == "googlemail.com";
    let match_key = if gmail {
        format!("{}@gmail.com", base.replace('.', ""))
    } else {
        format!("{base}@{host}")
    };
    Ok(NormalizedEmail {
        email: format!("{local}@{host}"),
        match_key,
        domain: host,
    })
}

/// The key persons are matched on, or `None` when [`normalize_email`] refuses the input.
#[must_use]
pub fn match_key(input: &str) -> Option<String> {
    normalize_email(input).ok().map(|email| email.match_key)
}

/// The canonical form of an email address, the one every hash of an email is computed over
/// (CC6 D16): trimmed, lower-cased, and the domain converted to ASCII with IDNA (UTS #46), as the
/// CRM stores emails. The local part is kept as is: `+tag` and dot rules are matching keys, not
/// identities. `None` for input without an `@`, with an empty local part or with an invalid
/// domain.
#[must_use]
pub fn canonical_email(raw: &str) -> Option<String> {
    let lower = raw.trim().to_lowercase();
    let (local, domain) = lower.rsplit_once('@')?;
    if local.is_empty() || domain.is_empty() || lower.contains(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(&format!("https://{domain}")).ok()?;
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    let Host::Domain(host) = url.host().filter(|_| plain)? else {
        return None;
    };
    let host = host.trim_end_matches('.');
    (!host.is_empty() && !host.contains("..")).then(|| format!("{local}@{host}"))
}
