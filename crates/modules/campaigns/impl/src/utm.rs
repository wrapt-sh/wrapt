//! The UTM builder and tracked-link helpers (plan amendment A2): pure, so they are table-tested.
//! A destination is parsed by hand (scheme, host, query) because only these parts matter and no
//! URL library is a dependency of the module.

use std::collections::BTreeMap;

use crate::settings::LinkHosts;

/// Why a destination or parameter was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UtmError {
    /// Not an http or https address, or malformed.
    Url,
    /// Plain http while no host allow-list is configured.
    NotHttps,
    /// The host is not in the allow-list.
    Host,
    /// A parameter is empty or too long.
    Param(&'static str),
}

/// The warning code returned while no allow-list is configured.
pub(crate) const HOSTS_UNSET: &str = "campaigns.link_hosts_unset";

/// A built address and the parameters it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Built {
    pub(crate) url: String,
    pub(crate) params: BTreeMap<String, String>,
    pub(crate) warnings: Vec<String>,
}

/// The five parameters Campaigns owns; any of these in a destination is replaced.
const OWNED: [&str; 5] = [
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_content",
    "utm_term",
];

/// A parameter value: trimmed, lowercase, whitespace runs become one hyphen.
pub(crate) fn clean(value: &str, name: &'static str) -> Result<String, UtmError> {
    let cleaned = value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    if cleaned.is_empty() || cleaned.chars().count() > 200 || cleaned.chars().any(char::is_control)
    {
        return Err(UtmError::Param(name));
    }
    Ok(cleaned)
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The parts of a destination.
struct Parts<'a> {
    scheme: &'a str,
    host: String,
    /// Everything between the authority and the query: the path (with its leading slash).
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
    authority: &'a str,
}

fn parse(url: &str) -> Result<Parts<'_>, UtmError> {
    if url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(UtmError::Url);
    }
    let (scheme, rest) = url.split_once("://").ok_or(UtmError::Url)?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(UtmError::Url);
    }
    let (rest, fragment) = match rest.split_once('#') {
        Some((r, f)) => (r, Some(f)),
        None => (rest, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (rest, None),
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    if authority.contains('@') || authority.starts_with('[') {
        return Err(UtmError::Url);
    }
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(h, port)| {
            if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                h
            } else {
                authority
            }
        })
        .to_ascii_lowercase();
    let valid_host = !host.is_empty()
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    if !valid_host {
        return Err(UtmError::Url);
    }
    Ok(Parts {
        scheme,
        host,
        path,
        query,
        fragment,
        authority,
    })
}

/// Checks a destination against the allow-list and returns the warnings that apply.
pub(crate) fn check_destination(url: &str, hosts: &LinkHosts) -> Result<Vec<String>, UtmError> {
    let parts = parse(url)?;
    if hosts.0.is_empty() {
        if !parts.scheme.eq_ignore_ascii_case("https") {
            return Err(UtmError::NotHttps);
        }
        return Ok(vec![HOSTS_UNSET.to_owned()]);
    }
    if !hosts.allows(&parts.host) {
        return Err(UtmError::Host);
    }
    Ok(Vec::new())
}

/// Builds the destination with the UTM parameters after checking it against the allow-list.
pub(crate) fn build(
    destination: &str,
    hosts: &LinkHosts,
    campaign: &str,
    source: &str,
    medium: &str,
    content: Option<&str>,
    term: Option<&str>,
) -> Result<Built, UtmError> {
    let warnings = check_destination(destination, hosts)?;
    let mut built = compose(destination, campaign, source, medium, content, term)?;
    built.warnings = warnings;
    Ok(built)
}

/// Builds the address without the allow-list check, for links already stored: existing `utm_*`
/// parameters that Campaigns owns are replaced, every other query parameter and the fragment are
/// kept.
pub(crate) fn compose(
    destination: &str,
    campaign: &str,
    source: &str,
    medium: &str,
    content: Option<&str>,
    term: Option<&str>,
) -> Result<Built, UtmError> {
    let parts = parse(destination)?;
    let mut params = BTreeMap::new();
    params.insert("utm_source".to_owned(), clean(source, "utm_source")?);
    params.insert("utm_medium".to_owned(), clean(medium, "utm_medium")?);
    params.insert("utm_campaign".to_owned(), clean(campaign, "utm_campaign")?);
    if let Some(c) = content.filter(|c| !c.trim().is_empty()) {
        params.insert("utm_content".to_owned(), clean(c, "utm_content")?);
    }
    if let Some(t) = term.filter(|t| !t.trim().is_empty()) {
        params.insert("utm_term".to_owned(), clean(t, "utm_term")?);
    }
    let mut query: Vec<String> = parts
        .query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let name = p.split('=').next().unwrap_or_default().to_ascii_lowercase();
            !OWNED.contains(&name.as_str())
        })
        .map(str::to_owned)
        .collect();
    for name in OWNED {
        if let Some(v) = params.get(name) {
            query.push(format!("{name}={}", encode(v)));
        }
    }
    let mut url = format!(
        "{}://{}{}?{}",
        parts.scheme.to_ascii_lowercase(),
        parts.authority,
        parts.path,
        query.join("&")
    );
    if let Some(f) = parts.fragment {
        url.push('#');
        url.push_str(f);
    }
    Ok(Built {
        url,
        params,
        warnings: Vec::new(),
    })
}

/// An alphabet without lookalikes, for generated codes.
const ALPHABET: &[u8; 32] = b"abcdefghjkmnpqrstuvwxyz234567890";

/// A random eight-character code.
pub(crate) fn random_code() -> String {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    bytes[..8]
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
        .collect()
}

/// Whether a caller-supplied code is acceptable: `[a-z0-9_-]`, 3 to 64 characters.
pub(crate) fn valid_code(code: &str) -> bool {
    (3..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(list: &[&str]) -> LinkHosts {
        LinkHosts(list.iter().map(|s| (*s).to_owned()).collect())
    }

    fn built(dest: &str, list: &[&str]) -> Result<Built, UtmError> {
        build(
            dest,
            &hosts(list),
            "Spring Webinar",
            " LinkedIn ",
            "social ads",
            Some("ab12cd34"),
            None,
        )
    }

    #[test]
    fn values_are_lowercased_encoded_and_the_slug_is_the_campaign() {
        let b = built("https://example.com/landing", &["example.com"]).unwrap();
        assert_eq!(
            b.url,
            "https://example.com/landing?utm_source=linkedin&utm_medium=social-ads&utm_campaign=spring-webinar&utm_content=ab12cd34"
        );
        assert_eq!(b.params["utm_campaign"], "spring-webinar");
        assert!(!b.params.contains_key("utm_term"));
        assert!(b.warnings.is_empty());
        let t = build(
            "https://example.com",
            &hosts(&["example.com"]),
            "c-1",
            "a&b",
            "ü x",
            None,
            Some("Dev Tools"),
        )
        .unwrap();
        assert!(t.url.contains("utm_source=a%26b"), "{}", t.url);
        assert!(t.url.contains("utm_medium=%C3%BC-x"), "{}", t.url);
        assert!(t.url.ends_with("utm_term=dev-tools"), "{}", t.url);
    }

    #[test]
    fn owned_utm_parameters_are_replaced_and_other_query_and_fragment_kept() {
        let b = built(
            "https://example.com/p?ref=news&UTM_Source=old&utm_content=old&x=1&utm_id=9#pricing",
            &["example.com"],
        )
        .unwrap();
        assert_eq!(
            b.url,
            "https://example.com/p?ref=news&x=1&utm_id=9&utm_source=linkedin&utm_medium=social-ads&utm_campaign=spring-webinar&utm_content=ab12cd34#pricing"
        );
    }

    #[test]
    fn only_http_and_https_destinations_are_accepted() {
        for bad in [
            "ftp://example.com/",
            "javascript:alert(1)",
            "//example.com/",
            "example.com",
            "https://user@example.com/",
            "https:///path",
            "https://exa mple.com/",
            "https://exam_ple.com/",
        ] {
            assert_eq!(built(bad, &[]).unwrap_err(), UtmError::Url, "{bad}");
        }
    }

    #[test]
    fn the_host_allow_list_decides_and_an_empty_one_needs_https_and_warns() {
        let ok = built("https://docs.example.org/a", &[".example.org"]).unwrap();
        assert!(ok.warnings.is_empty());
        assert_eq!(
            built("https://evil.example/", &["example.com"]).unwrap_err(),
            UtmError::Host
        );
        let open = built("https://anywhere.example/", &[]).unwrap();
        assert_eq!(open.warnings, [HOSTS_UNSET]);
        assert_eq!(
            built("http://anywhere.example/", &[]).unwrap_err(),
            UtmError::NotHttps
        );
        assert!(built("http://example.com/", &["example.com"]).is_ok());
        assert!(built("https://example.com:8443/x", &["example.com"]).is_ok());
    }

    #[test]
    fn empty_parameters_are_refused() {
        let e = build(
            "https://example.com/",
            &hosts(&[]),
            "c-1",
            "  ",
            "m",
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(e, UtmError::Param("utm_source"));
    }

    #[test]
    fn codes_are_valid_and_distinct() {
        for _ in 0..50 {
            let c = random_code();
            assert!(valid_code(&c) && c.len() == 8, "{c}");
        }
        let mut seen = std::collections::BTreeSet::new();
        assert!((0..200).all(|_| seen.insert(random_code())));
        assert!(!valid_code("ab") && !valid_code("Abc") && valid_code("a_b-1"));
    }
}
