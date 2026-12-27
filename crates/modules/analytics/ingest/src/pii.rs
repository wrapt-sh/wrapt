//! Personal-data detectors and the URL query deny list (ADR-0068, plan DT3 D12).
//!
//! [`redact`] replaces every match by `[redacted:<kind>]` and reports the kinds it found, one
//! entry per match in text order, so the edge can count removals per property. Detectors run in
//! priority order (JWT, API key, email, IBAN, card, phone, IP); a later detector never matches
//! inside an earlier match. The detectors favour precision: an IBAN needs its mod-97 check, a
//! card number its Luhn check, a phone number a leading `+` or a US-style grouping.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

use regex::Regex;

/// What a detector found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// An email address.
    Email,
    /// A phone number.
    Phone,
    /// An IBAN (mod-97 checked).
    Iban,
    /// A payment card number (Luhn checked).
    Card,
    /// A JSON Web Token.
    Jwt,
    /// An API key or access token of a well-known shape.
    ApiKey,
    /// An IPv4 or IPv6 address.
    Ip,
}

impl Kind {
    /// The name used in `[redacted:<kind>]` and in counters.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Email => "email",
            Kind::Phone => "phone",
            Kind::Iban => "iban",
            Kind::Card => "card",
            Kind::Jwt => "jwt",
            Kind::ApiKey => "api_key",
            Kind::Ip => "ip",
        }
    }
}

struct Span {
    start: usize,
    end: usize,
    kind: Kind,
}

fn re(pattern: &str) -> Regex {
    // The patterns are literals of this file; a bad one fails every test at once.
    #[allow(clippy::expect_used)]
    Regex::new(pattern).expect("a valid detector pattern")
}

static JWT: LazyLock<Regex> =
    LazyLock::new(|| re(r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}"));
static API_KEY: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"\b(?:(?:sk|pk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
        r"|AKIA[0-9A-Z]{16}",
        r"|gh[pousr]_[A-Za-z0-9]{36,}",
        r"|xox[abprs]-[A-Za-z0-9-]{10,}",
        r"|hrn_[a-z]+_[A-Za-z0-9_-]{16,}",
        r"|AIza[0-9A-Za-z_-]{35})\b"
    ))
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"));
static IBAN: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b[A-Z]{2}[0-9]{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?\b"));
static CARD: LazyLock<Regex> = LazyLock::new(|| re(r"\b[0-9](?:[ -]?[0-9]){12,18}\b"));
static PHONE_INTL: LazyLock<Regex> = LazyLock::new(|| re(r"\+[0-9][0-9 ().-]{6,18}[0-9]"));
static PHONE_US: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:\([0-9]{3}\)|\b[0-9]{3})[ .-]?[0-9]{3}[ .-][0-9]{4}\b"));
static IPV4: LazyLock<Regex> = LazyLock::new(|| re(r"[0-9]{1,3}(?:\.[0-9]{1,3}){3}"));
static IPV6: LazyLock<Regex> = LazyLock::new(|| re(r"[0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}"));

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn prev_char(text: &str, at: usize) -> Option<char> {
    text[..at].chars().next_back()
}

fn next_char(text: &str, at: usize) -> Option<char> {
    text[at..].chars().next()
}

fn overlaps(spans: &[Span], start: usize, end: usize) -> bool {
    spans.iter().any(|s| start < s.end && s.start < end)
}

fn digits(s: &str) -> Vec<u32> {
    s.chars().filter_map(|c| c.to_digit(10)).collect()
}

fn luhn(ds: &[u32]) -> bool {
    let mut sum = 0;
    for (i, d) in ds.iter().rev().enumerate() {
        let mut d = *d;
        if i % 2 == 1 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
    }
    sum % 10 == 0
}

fn iban_valid(candidate: &str) -> bool {
    let compact: String = candidate.chars().filter(|c| *c != ' ').collect();
    if !(15..=34).contains(&compact.len()) {
        return false;
    }
    let rearranged = format!("{}{}", &compact[4..], &compact[..4]);
    let mut rem: u32 = 0;
    for c in rearranged.chars() {
        let Some(v) = c.to_digit(36) else {
            return false;
        };
        rem = if v >= 10 {
            (rem * 100 + v) % 97
        } else {
            (rem * 10 + v) % 97
        };
    }
    rem == 1
}

fn ipv4_ok(text: &str, start: usize, end: usize) -> bool {
    if text[start..end].parse::<Ipv4Addr>().is_err() {
        return false;
    }
    if prev_char(text, start).is_some_and(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    if next_char(text, end).is_some_and(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    // "1.2.3.4.5" and "1.1.2.3.4" are version-like, not addresses.
    if prev_char(text, start) == Some('.')
        && text[..start - 1]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_digit())
    {
        return false;
    }
    if next_char(text, end) == Some('.')
        && text[end + 1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    {
        return false;
    }
    true
}

fn ipv6_ok(text: &str, start: usize, end: usize) -> bool {
    let candidate = &text[start..end];
    candidate.len() >= 3
        && candidate.contains("::") | (candidate.matches(':').count() == 7)
        && candidate.parse::<Ipv6Addr>().is_ok()
        && prev_char(text, start).is_none_or(|c| !is_word(c) && c != ':')
        && next_char(text, end).is_none_or(|c| !is_word(c) && c != ':')
}

fn find_spans(text: &str) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for m in JWT.find_iter(text) {
        spans.push(Span {
            start: m.start(),
            end: m.end(),
            kind: Kind::Jwt,
        });
    }
    for m in API_KEY.find_iter(text) {
        if !overlaps(&spans, m.start(), m.end()) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::ApiKey,
            });
        }
    }
    for m in EMAIL.find_iter(text) {
        if !overlaps(&spans, m.start(), m.end()) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::Email,
            });
        }
    }
    for m in IBAN.find_iter(text) {
        if !overlaps(&spans, m.start(), m.end()) && iban_valid(m.as_str()) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::Iban,
            });
        }
    }
    for m in CARD.find_iter(text) {
        let ds = digits(m.as_str());
        if !overlaps(&spans, m.start(), m.end()) && (13..=19).contains(&ds.len()) && luhn(&ds) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::Card,
            });
        }
    }
    for m in PHONE_INTL.find_iter(text) {
        let n = digits(m.as_str()).len();
        if !overlaps(&spans, m.start(), m.end()) && (8..=15).contains(&n) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::Phone,
            });
        }
    }
    for m in PHONE_US.find_iter(text) {
        if !overlaps(&spans, m.start(), m.end()) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::Phone,
            });
        }
    }
    for m in IPV4.find_iter(text) {
        if !overlaps(&spans, m.start(), m.end()) && ipv4_ok(text, m.start(), m.end()) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::Ip,
            });
        }
    }
    for m in IPV6.find_iter(text) {
        if !overlaps(&spans, m.start(), m.end()) && ipv6_ok(text, m.start(), m.end()) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
                kind: Kind::Ip,
            });
        }
    }
    spans.sort_by_key(|s| s.start);
    spans
}

/// Replaces every personal-data match by `[redacted:<kind>]`; returns the new text and one
/// [`Kind`] per match in text order. Text without a match is returned unchanged.
#[must_use]
pub fn redact(text: &str) -> (String, Vec<Kind>) {
    let spans = find_spans(text);
    if spans.is_empty() {
        return (text.to_owned(), Vec::new());
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut kinds = Vec::with_capacity(spans.len());
    for s in &spans {
        out.push_str(&text[at..s.start]);
        out.push_str("[redacted:");
        out.push_str(s.kind.as_str());
        out.push(']');
        at = s.end;
        kinds.push(s.kind);
    }
    out.push_str(&text[at..]);
    (out, kinds)
}

// ---- URL query deny list (WEB-FR-07, ADR-0068) ----

/// Query parameters whose values never reach storage (compared case-insensitively).
pub const DENIED_QUERY_PARAMS: &[&str] = &[
    "email",
    "e-mail",
    "mail",
    "token",
    "access_token",
    "id_token",
    "refresh_token",
    "auth",
    "authorization",
    "password",
    "passwd",
    "pwd",
    "code",
    "key",
    "api_key",
    "apikey",
    "secret",
    "session",
    "sessionid",
    "session_id",
    "sid",
    "signature",
    "sig",
    "otp",
    "phone",
    "tel",
    "ssn",
    "card",
    "cc",
];

/// The UTM parameters that move to their own columns.
pub const UTM_PARAMS: [&str; 5] = [
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_term",
    "utm_content",
];

/// The click-ID parameters of WEB-FR-07, in precedence order.
pub const CLICK_ID_PARAMS: [&str; 9] = [
    "gclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "fbclid",
    "li_fat_id",
    "ttclid",
    "twclid",
    "rdt_cid",
];

/// Is `name` a parameter whose value must be removed? Exact deny-list names, and any name ending
/// in `_token`, `_secret`, `_password` or `_key`.
#[must_use]
pub fn is_denied_param(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    DENIED_QUERY_PARAMS.contains(&n.as_str())
        || ["_token", "_secret", "_password", "_key"]
            .iter()
            .any(|suffix| n.ends_with(suffix))
}

/// A query string split into what is kept and what moves elsewhere.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryParts {
    /// The remaining query (without `?`), parameters in their original encoding and order.
    pub kept: String,
    /// Names of removed deny-list parameters.
    pub removed: Vec<String>,
    /// UTM parameters, decoded, by name.
    pub utm: BTreeMap<String, String>,
    /// The first click ID present (by [`CLICK_ID_PARAMS`] precedence): name and decoded value.
    pub click_id: Option<(String, String)>,
    /// The decoded `ref` parameter, if any.
    pub ref_param: Option<String>,
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Splits `query` (with or without a leading `?`): deny-list parameters are removed, UTM
/// parameters, click IDs and `ref` move to their fields, everything else is kept in order.
#[must_use]
pub fn split_query(query: &str) -> QueryParts {
    let mut parts = QueryParts::default();
    let mut kept: Vec<&str> = Vec::new();
    let mut click_ids: BTreeMap<usize, (String, String)> = BTreeMap::new();
    for pair in query.trim_start_matches('?').split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_name, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = percent_decode(raw_name).to_ascii_lowercase();
        if UTM_PARAMS.contains(&name.as_str()) {
            parts.utm.insert(name, percent_decode(raw_value));
        } else if let Some(rank) = CLICK_ID_PARAMS.iter().position(|c| *c == name) {
            click_ids.insert(rank, (name, percent_decode(raw_value)));
        } else if name == "ref" {
            parts.ref_param = Some(percent_decode(raw_value));
        } else if is_denied_param(&name) {
            parts.removed.push(name);
        } else {
            kept.push(pair);
        }
    }
    parts.click_id = click_ids.into_values().next();
    parts.kept = kept.join("&");
    parts
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case(
        "write to maya.k+news@mail.wrapt.example today",
        "write to [redacted:email] today",
        Kind::Email
    )]
    #[case("call +44 20 7946 0958 now", "call [redacted:phone] now", Kind::Phone)]
    #[case("call (415) 555-0132 now", "call [redacted:phone] now", Kind::Phone)]
    #[case("call 415-555-0132 now", "call [redacted:phone] now", Kind::Phone)]
    #[case(
        "iban GB82 WEST 1234 5698 7654 32 ok",
        "iban [redacted:iban] ok",
        Kind::Iban
    )]
    #[case(
        "iban DE89370400440532013000 ok",
        "iban [redacted:iban] ok",
        Kind::Iban
    )]
    #[case("card 4111 1111 1111 1111 ok", "card [redacted:card] ok", Kind::Card)]
    #[case("card 4111-1111-1111-1111 ok", "card [redacted:card] ok", Kind::Card)]
    #[case("card 5555555555554444 ok", "card [redacted:card] ok", Kind::Card)]
    #[case(
        "auth eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyLTQyIn0.c2lnbmF0dXJlLXZhbHVl end", // gitleaks:allow
        "auth [redacted:jwt] end",
        Kind::Jwt
    )]
    #[case(
        "k=sk_live_abcdefghij0123456789 end", // gitleaks:allow
        "k=[redacted:api_key] end",
        Kind::ApiKey
    )]
    #[case("k=AKIAABCDEFGHIJKLMNOP end", "k=[redacted:api_key] end", Kind::ApiKey)] // gitleaks:allow
    #[case(
        "k=ghp_abcdefghijklmnopqrstuvwxyz0123456789 end",
        "k=[redacted:api_key] end",
        Kind::ApiKey
    )]
    #[case(
        "k=hrn_sat_abcdefghijklmnop0123 end",
        "k=[redacted:api_key] end",
        Kind::ApiKey
    )]
    #[case("from 192.0.2.17 ok", "from [redacted:ip] ok", Kind::Ip)]
    #[case("from 198.51.100.7:8080 ok", "from [redacted:ip]:8080 ok", Kind::Ip)]
    #[case("from 2001:db8::1 ok", "from [redacted:ip] ok", Kind::Ip)]
    #[case("from 2001:db8:0:0:0:0:0:2 ok", "from [redacted:ip] ok", Kind::Ip)]
    fn each_kind_is_detected_and_replaced(
        #[case] input: &str,
        #[case] expected: &str,
        #[case] kind: Kind,
    ) {
        let (out, kinds) = redact(input);
        assert_eq!(out, expected);
        assert_eq!(kinds, vec![kind]);
    }

    #[rstest]
    #[case("support@")]
    #[case("@handle and user@localhost")]
    #[case("order 123456 shipped on 2026-10-27")]
    #[case("version 1.2.3.4.5 and 1.1.2.3.4")]
    #[case("octets 999.1.1.1 and 1.2.3")]
    #[case("time 10:05:00 and 12:30")]
    #[case("Foo::bar and std::vec")]
    #[case("card 4111 1111 1111 1112 fails Luhn")]
    #[case("number 1234567890123 fails Luhn")]
    #[case("iban GB82 WEST 1234 5698 7654 33 fails mod 97")]
    #[case("phone-like 12345678")]
    #[case("ISO 2026-10-27T10:05:00.123Z and uuid 0190a5c0-0000-7000-8000-000000000001")]
    #[case("token eyJ.short.x is not a jwt")]
    #[case("sk_live_short and AKIA123")]
    #[case("plain text with nothing in it")]
    fn near_misses_are_left_alone(#[case] input: &str) {
        let (out, kinds) = redact(input);
        assert_eq!(out, input);
        assert!(kinds.is_empty(), "{kinds:?}");
    }

    #[test]
    fn several_matches_are_reported_in_text_order() {
        let (out, kinds) = redact("a@b.example from 192.0.2.1 then 4111111111111111");
        assert_eq!(
            out,
            "[redacted:email] from [redacted:ip] then [redacted:card]"
        );
        assert_eq!(kinds, vec![Kind::Email, Kind::Ip, Kind::Card]);
    }

    #[test]
    fn an_email_inside_a_url_does_not_double_count() {
        let (out, kinds) = redact("https://www.acme.example/p?u=maya@acme.example&x=1");
        assert_eq!(out, "https://www.acme.example/p?u=[redacted:email]&x=1");
        assert_eq!(kinds, vec![Kind::Email]);
    }

    #[test]
    fn the_luhn_check_accepts_known_test_numbers() {
        assert!(luhn(&digits("4111111111111111")));
        assert!(luhn(&digits("378282246310005")));
        assert!(!luhn(&digits("4111111111111112")));
    }

    #[test]
    fn kind_names_are_stable() {
        let names: Vec<&str> = [
            Kind::Email,
            Kind::Phone,
            Kind::Iban,
            Kind::Card,
            Kind::Jwt,
            Kind::ApiKey,
            Kind::Ip,
        ]
        .iter()
        .map(|k| k.as_str())
        .collect();
        assert_eq!(
            names,
            ["email", "phone", "iban", "card", "jwt", "api_key", "ip"]
        );
    }

    #[rstest]
    #[case("email", true)]
    #[case("Email", true)]
    #[case("access_token", true)]
    #[case("stripe_secret", true)]
    #[case("my_api_key", true)]
    #[case("code", true)]
    #[case("page", false)]
    #[case("q", false)]
    #[case("monkey", false)]
    #[case("utm_source", false)]
    fn the_deny_list(#[case] name: &str, #[case] denied: bool) {
        assert_eq!(is_denied_param(name), denied);
    }

    #[test]
    fn split_query_moves_utm_and_click_ids_and_drops_denied_parameters() {
        let parts = split_query(
            "?q=pricing&utm_source=news%20letter&email=maya%40acme.example&fbclid=F1&gclid=G1\
             &page=2&token=abc&ref=partner&utm_medium=email",
        );
        assert_eq!(parts.kept, "q=pricing&page=2");
        assert_eq!(parts.removed, vec!["email".to_owned(), "token".to_owned()]);
        assert_eq!(parts.utm.get("utm_source").unwrap(), "news letter");
        assert_eq!(parts.utm.get("utm_medium").unwrap(), "email");
        // `gclid` ranks before `fbclid`.
        assert_eq!(parts.click_id, Some(("gclid".to_owned(), "G1".to_owned())));
        assert_eq!(parts.ref_param.as_deref(), Some("partner"));
    }

    #[test]
    fn split_query_of_nothing_is_empty() {
        assert_eq!(split_query(""), QueryParts::default());
        assert_eq!(split_query("?").kept, "");
        assert_eq!(split_query("a&b=").kept, "a&b=");
    }

    #[test]
    fn percent_decoding_handles_truncated_escapes() {
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("a%zz"), "a%zz");
        assert_eq!(percent_decode("a%41+b"), "aA b");
        assert_eq!(percent_decode("%41"), "A");
    }
}
