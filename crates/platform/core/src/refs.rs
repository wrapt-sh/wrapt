//! Entity reference grammar (ADR-0008, details in plan decision D3).
//!
//! ```text
//! ref      := key [ "/" child ] [ anchor ] | external
//! key      := PREFIX "-" NUMBER        PREFIX = [A-Z]{1,4}, NUMBER = [1-9][0-9]{0,11}
//! child    := KIND "-" NUMBER          KIND = [a-z][a-z0-9]*
//! anchor   := "@" TIME | "#" FRAGMENT  FRAGMENT = [A-Za-z0-9_-]{1,64}
//! external := NAMESPACE ":" ID         NAMESPACE = [a-z][a-z0-9_]*, ID = [A-Za-z0-9_.:-]{1,200}
//! text     := "[[" ref [ "|" label ] "]]"
//! ```
//!
//! `TIME` is `<seconds>s`, `m:ss` / `mm:ss`, or `h…:mm:ss` with any number of hour digits; the total
//! must fit in `u32` seconds. The canonical form is `MM:SS` below one hour and `HH:MM:SS` (at least
//! two hour digits) otherwise, so every anchor round-trips. Input is case-insensitive: the prefix is
//! upper-cased, child kind and namespace lower-cased; fragments and external ids keep their case.
//! This module parses syntax only; whether a prefix or namespace is registered is the graph's concern.

use std::fmt;
use std::str::FromStr;

pub mod grammar;
pub mod keyseq;
mod scan;
#[cfg(test)]
mod testgen;

pub use scan::{Extracted, extract, render};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Largest number accepted in a key (`[1-9][0-9]{0,11}`).
const MAX_NUMBER: u64 = 999_999_999_999;
/// Longest child kind accepted. The grammar leaves the length open; registered kinds are short.
const MAX_KIND_LEN: usize = 32;
const MAX_FRAGMENT_LEN: usize = 64;
const MAX_EXTERNAL_ID_LEN: usize = 200;
const MAX_LABEL_CHARS: usize = 200;

/// Why a string is not a valid reference.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RefParseError {
    /// The input was empty.
    #[error("empty reference")]
    Empty,
    /// Not a key (`PREFIX-NUMBER`) or an external reference (`namespace:id`).
    #[error("expected PREFIX-NUMBER or NAMESPACE:ID")]
    Syntax,
    /// The prefix is not 1 to 4 ASCII capitals.
    #[error("invalid prefix: expected 1 to 4 ASCII capital letters")]
    Prefix,
    /// The number is not `[1-9][0-9]{0,11}`.
    #[error("invalid number: expected 1 to 999999999999 without leading zeros")]
    Number,
    /// The child part is not `kind-number`.
    #[error("invalid child: expected /kind-number, e.g. /run-42")]
    Child,
    /// The time anchor is malformed or out of range.
    #[error("invalid time anchor: expected @<seconds>s, @m:ss or @h:mm:ss within u32 seconds")]
    Time,
    /// The fragment anchor is malformed.
    #[error("invalid fragment: expected 1 to 64 characters of [A-Za-z0-9_-]")]
    Fragment,
    /// The namespace is malformed.
    #[error("invalid namespace: expected [a-z][a-z0-9_]*")]
    Namespace,
    /// The external id is malformed.
    #[error("invalid external id: expected 1 to 200 characters of [A-Za-z0-9_.:-]")]
    ExternalId,
    /// Unexpected text after a complete reference.
    #[error("unexpected trailing input at byte {0}")]
    Trailing(usize),
    /// The `[[ref|label]]` wrapper or its label is malformed.
    #[error("invalid text reference: {0}")]
    Text(&'static str),
}

impl crate::error::HasErrorCode for RefParseError {
    fn error_code(&self) -> crate::error::ErrorCode {
        crate::error::ErrorCode::MalformedRequest
    }
}

/// A key prefix: 1 to 4 ASCII capitals (`T`, `TH`, `AB`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Prefix {
    bytes: [u8; 4],
    len: u8,
}

impl Prefix {
    /// Builds a prefix in a `const` context.
    ///
    /// # Panics
    /// Panics (at compile time in a `const`) when `s` is not 1 to 4 ASCII capitals.
    #[must_use]
    pub const fn new(s: &str) -> Self {
        match Self::const_parse(s) {
            Some(p) => p,
            None => panic!("a prefix is 1 to 4 ASCII capital letters"),
        }
    }

    /// Builds a prefix, checking the grammar.
    ///
    /// # Errors
    /// Fails unless `s` is 1 to 4 ASCII capitals.
    pub fn try_new(s: &str) -> Result<Self, RefParseError> {
        Self::const_parse(s).ok_or(RefParseError::Prefix)
    }

    const fn const_parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.is_empty() || b.len() > 4 {
            return None;
        }
        let mut bytes = [0u8; 4];
        let mut i = 0;
        while i < b.len() {
            if !b[i].is_ascii_uppercase() {
                return None;
            }
            bytes[i] = b[i];
            i += 1;
        }
        #[allow(clippy::cast_possible_truncation)] // len <= 4
        Some(Self {
            bytes,
            len: b.len() as u8,
        })
    }

    /// The prefix text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl fmt::Display for Prefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Prefix {
    type Err = RefParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_new(s)
    }
}

fn check_number(n: u64) -> Result<u64, RefParseError> {
    if (1..=MAX_NUMBER).contains(&n) {
        Ok(n)
    } else {
        Err(RefParseError::Number)
    }
}

/// Parses `[1-9][0-9]{0,11}`.
fn parse_number(digits: &str) -> Result<u64, RefParseError> {
    if digits.is_empty() || digits.len() > 12 || digits.starts_with('0') {
        return Err(RefParseError::Number);
    }
    parse_digits(digits)
        .ok_or(RefParseError::Number)
        .and_then(check_number)
}

/// Parses ASCII digits with checked arithmetic; `None` on a non-digit or overflow.
fn parse_digits(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    s.bytes().try_fold(0u64, |acc, b| {
        if b.is_ascii_digit() {
            acc.checked_mul(10)?.checked_add(u64::from(b - b'0'))
        } else {
            None
        }
    })
}

/// A human key such as `T-205`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HumanKey {
    prefix: Prefix,
    number: u64,
}

impl HumanKey {
    /// Builds a key.
    ///
    /// # Errors
    /// Fails when `number` is not in `1..=999_999_999_999`.
    pub fn new(prefix: Prefix, number: u64) -> Result<Self, RefParseError> {
        check_number(number).map(|number| Self { prefix, number })
    }

    /// The prefix.
    #[must_use]
    pub const fn prefix(&self) -> Prefix {
        self.prefix
    }

    /// The number.
    #[must_use]
    pub const fn number(&self) -> u64 {
        self.number
    }
}

impl fmt::Display for HumanKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.prefix, self.number)
    }
}

impl FromStr for HumanKey {
    type Err = RefParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.parse::<Ref>()? {
            Ref::Key(KeyRef {
                key,
                child: None,
                anchor: None,
            }) => Ok(key),
            _ => Err(RefParseError::Syntax),
        }
    }
}

/// A child key such as `run-42` in `L-3/run-42`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChildKey {
    kind: String,
    number: u64,
}

impl ChildKey {
    /// Builds a child key; `kind` is lower-cased.
    ///
    /// # Errors
    /// Fails when `kind` is not `[a-z][a-z0-9]*` (at most 32 characters) or `number` is out of range.
    pub fn new(kind: &str, number: u64) -> Result<Self, RefParseError> {
        let kind = kind.to_ascii_lowercase();
        let ok = kind.len() <= MAX_KIND_LEN
            && kind.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if !ok {
            return Err(RefParseError::Child);
        }
        let number = check_number(number).map_err(|_| RefParseError::Child)?;
        Ok(Self { kind, number })
    }

    /// The kind, lower case.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The number.
    #[must_use]
    pub const fn number(&self) -> u64 {
        self.number
    }
}

impl fmt::Display for ChildKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.kind, self.number)
    }
}

/// A fragment anchor such as `b7f3`; case is preserved.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fragment(String);

impl Fragment {
    /// Builds a fragment.
    ///
    /// # Errors
    /// Fails unless `s` is 1 to 64 characters of `[A-Za-z0-9_-]`.
    pub fn new(s: &str) -> Result<Self, RefParseError> {
        let ok = !s.is_empty()
            && s.len() <= MAX_FRAGMENT_LEN
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(RefParseError::Fragment)
        }
    }

    /// The fragment text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An anchor inside the referenced entity: a moment in a recording or a block. Not part of identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Anchor {
    /// A moment, in whole seconds from the start (`@01:40` and `@100s` are equal).
    Time(u32),
    /// A block or utterance id (`#b7f3`).
    Fragment(Fragment),
}

impl Anchor {
    /// Parses `@TIME` or `#FRAGMENT` (the leading marker included).
    ///
    /// # Errors
    /// Fails when the text is not an anchor.
    pub fn parse(s: &str) -> Result<Self, RefParseError> {
        match s.as_bytes().first() {
            Some(b'@') => parse_time(&s[1..]).map(Self::Time),
            Some(b'#') => Fragment::new(&s[1..]).map(Self::Fragment),
            _ => Err(RefParseError::Syntax),
        }
    }
}

impl fmt::Display for Anchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Time(secs) if *secs < 3600 => write!(f, "@{:02}:{:02}", secs / 60, secs % 60),
            Self::Time(secs) => {
                write!(
                    f,
                    "@{:02}:{:02}:{:02}",
                    secs / 3600,
                    secs / 60 % 60,
                    secs % 60
                )
            }
            Self::Fragment(frag) => write!(f, "#{}", frag.as_str()),
        }
    }
}

impl FromStr for Anchor {
    type Err = RefParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

fn parse_time(t: &str) -> Result<u32, RefParseError> {
    let err = RefParseError::Time;
    let total: u64 = if let Some(digits) = t.strip_suffix(['s', 'S']) {
        parse_digits(digits).ok_or(err.clone())?
    } else {
        let parts: Vec<&str> = t.split(':').collect();
        // minutes and seconds are fixed-width below 60; the hour field is unbounded
        let two = |s: &str| -> Option<u64> {
            (s.len() == 2)
                .then(|| parse_digits(s))
                .flatten()
                .filter(|v| *v < 60)
        };
        match parts.as_slice() {
            [m, s] if (1..=2).contains(&m.len()) => {
                let m = parse_digits(m).ok_or(err.clone())?;
                let s = two(s).ok_or(err.clone())?;
                m * 60 + s
            }
            [h, m, s] => {
                let h = parse_digits(h).ok_or(err.clone())?;
                let m = two(m).ok_or(err.clone())?;
                let s = two(s).ok_or(err.clone())?;
                h.checked_mul(3600)
                    .and_then(|v| v.checked_add(m * 60 + s))
                    .ok_or(err.clone())?
            }
            _ => return Err(err),
        }
    };
    u32::try_from(total).map_err(|_| err)
}

/// A reference to an entity that has a human key: `T-205`, `L-3/run-42`, `M-41@01:40`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyRef {
    /// The entity key.
    pub key: HumanKey,
    /// An optional child, as in `L-3/run-42`.
    pub child: Option<ChildKey>,
    /// An optional anchor; not part of identity.
    pub anchor: Option<Anchor>,
}

/// A reference to something without a human key: `stripe:acme:cus_123`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalRef {
    namespace: String,
    id: String,
}

impl ExternalRef {
    /// Builds an external reference; the namespace is lower-cased, the id keeps its case.
    ///
    /// # Errors
    /// Fails when the namespace or id violate the grammar.
    pub fn new(namespace: &str, id: &str) -> Result<Self, RefParseError> {
        let namespace = namespace.to_ascii_lowercase();
        let ns_ok = namespace
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase())
            && namespace
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !ns_ok {
            return Err(RefParseError::Namespace);
        }
        let id_ok = !id.is_empty()
            && id.len() <= MAX_EXTERNAL_ID_LEN
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'));
        if !id_ok {
            return Err(RefParseError::ExternalId);
        }
        Ok(Self {
            namespace,
            id: id.to_owned(),
        })
    }

    /// The namespace, lower case.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// The id within the namespace; may itself contain colons.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// Any entity reference.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ref {
    /// A reference by human key.
    Key(KeyRef),
    /// A reference by external key.
    External(ExternalRef),
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(k) => {
                write!(f, "{}", k.key)?;
                if let Some(c) = &k.child {
                    write!(f, "/{c}")?;
                }
                if let Some(a) = &k.anchor {
                    write!(f, "{a}")?;
                }
                Ok(())
            }
            Self::External(e) => write!(f, "{}:{}", e.namespace, e.id),
        }
    }
}

impl FromStr for Ref {
    type Err = RefParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(RefParseError::Empty);
        }
        let lead = s
            .bytes()
            .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
            .unwrap_or(s.len());
        match s.as_bytes().get(lead) {
            Some(b'-') => parse_key(s, lead),
            Some(b':') => ExternalRef::new(&s[..lead], &s[lead + 1..]).map(Self::External),
            _ => Err(RefParseError::Syntax),
        }
    }
}

fn parse_key(s: &str, dash: usize) -> Result<Ref, RefParseError> {
    let prefix = Prefix::try_new(&s[..dash].to_ascii_uppercase())?;
    let rest = &s[dash + 1..];
    let digits_end = rest
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(rest.len());
    let number = parse_number(&rest[..digits_end])?;
    let key = HumanKey { prefix, number };
    let mut rest = &rest[digits_end..];
    let mut offset = s.len() - rest.len();

    let mut child = None;
    if let Some(after) = rest.strip_prefix('/') {
        let kind_end = after
            .bytes()
            .position(|b| !b.is_ascii_alphanumeric())
            .unwrap_or(after.len());
        let after_kind = &after[kind_end..];
        let Some(after_dash) = after_kind.strip_prefix('-') else {
            return Err(RefParseError::Child);
        };
        let num_end = after_dash
            .bytes()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(after_dash.len());
        let num = parse_number(&after_dash[..num_end]).map_err(|_| RefParseError::Child)?;
        child = Some(ChildKey::new(&after[..kind_end], num)?);
        rest = &after_dash[num_end..];
        offset = s.len() - rest.len();
    }

    let anchor = if rest.is_empty() {
        None
    } else if rest.starts_with(['@', '#']) {
        Some(Anchor::parse(rest)?)
    } else {
        return Err(RefParseError::Trailing(offset));
    };
    Ok(Ref::Key(KeyRef { key, child, anchor }))
}

/// A mention as written in text: `[[T-205]]` or `[[T-205|the PR comment task]]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TextRef {
    /// The referenced entity.
    pub reference: Ref,
    /// Optional display text (1 to 200 characters, trimmed).
    pub label: Option<String>,
}

impl TextRef {
    /// Builds a text reference, checking the label.
    ///
    /// # Errors
    /// Fails when the trimmed label is empty, longer than 200 characters, contains `]]` or a line break.
    pub fn new(reference: Ref, label: Option<&str>) -> Result<Self, RefParseError> {
        let label = label.map(check_label).transpose()?;
        Ok(Self { reference, label })
    }
}

fn check_label(raw: &str) -> Result<String, RefParseError> {
    let label = raw.trim();
    if label.is_empty() {
        return Err(RefParseError::Text("empty label"));
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(RefParseError::Text("label longer than 200 characters"));
    }
    if label.contains("]]") {
        return Err(RefParseError::Text("label contains ]]"));
    }
    if label.contains(['\n', '\r']) {
        return Err(RefParseError::Text("label contains a line break"));
    }
    Ok(label.to_owned())
}

impl fmt::Display for TextRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.label {
            Some(l) => write!(f, "[[{}|{l}]]", self.reference),
            None => write!(f, "[[{}]]", self.reference),
        }
    }
}

impl FromStr for TextRef {
    type Err = RefParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let inner = s
            .strip_prefix("[[")
            .and_then(|r| r.strip_suffix("]]"))
            .ok_or(RefParseError::Text("expected [[ref]] or [[ref|label]]"))?;
        match inner.split_once('|') {
            Some((r, label)) => Self::new(r.parse()?, Some(label)),
            None => Self::new(inner.parse()?, None),
        }
    }
}

macro_rules! serde_via_string {
    ($($t:ty),* $(,)?) => {$(
        impl Serialize for $t {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $t {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let text = <std::borrow::Cow<'de, str>>::deserialize(d)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }
    )*};
}

serde_via_string!(Prefix, HumanKey, Anchor, Ref, TextRef);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_parse_error_is_a_malformed_request() {
        use crate::error::{ErrorCode, HasErrorCode};
        assert_eq!(
            RefParseError::Empty.error_code(),
            ErrorCode::MalformedRequest
        );
        assert_eq!(
            RefParseError::Time.error_code(),
            ErrorCode::MalformedRequest
        );
    }
    use proptest::prelude::*;
    use rstest::rstest;

    fn p(s: &str) -> Ref {
        s.parse()
            .unwrap_or_else(|e| panic!("{s:?} should parse: {e}"))
    }

    #[rstest]
    #[case("T-205", "T-205")]
    #[case("t-205", "T-205")]
    #[case("TH-1", "TH-1")]
    #[case("L-3/run-42", "L-3/run-42")]
    #[case("l-3/RUN-42", "L-3/run-42")]
    #[case("M-41@01:40", "M-41@01:40")]
    #[case("M-41@100s", "M-41@01:40")]
    #[case("M-41@1:40", "M-41@01:40")]
    #[case("M-41@0s", "M-41@00:00")]
    #[case("M-41@59:59", "M-41@59:59")]
    #[case("M-41@3600s", "M-41@01:00:00")]
    #[case("M-41@1:00:00", "M-41@01:00:00")]
    #[case("M-41@75:00", "M-41@01:15:00")]
    #[case("M-41@99:59:59", "M-41@99:59:59")]
    #[case("M-41@100:00:00", "M-41@100:00:00")]
    #[case("M-41@360000s", "M-41@100:00:00")]
    #[case("M-41@4294967295s", "M-41@1193046:28:15")]
    #[case("N-4#b7f3", "N-4#b7f3")]
    #[case("M-41#u-311", "M-41#u-311")]
    #[case("L-3/run-42@00:05", "L-3/run-42@00:05")]
    #[case("T-999999999999", "T-999999999999")]
    #[case("stripe:acme:cus_123", "stripe:acme:cus_123")]
    #[case("STRIPE:Quince:CUS_123", "stripe:Quince:CUS_123")]
    fn parses_and_formats(#[case] input: &str, #[case] canonical: &str) {
        let r = p(input);
        assert_eq!(r.to_string(), canonical);
        assert_eq!(
            p(canonical),
            r,
            "canonical form must parse back to the same ref"
        );
    }

    #[rstest]
    #[case("")]
    #[case("T")]
    #[case("T-")]
    #[case("-1")]
    #[case("T-0")]
    #[case("T-0123")]
    #[case("T-1234567890123")]
    #[case("TOOLONG-1")]
    #[case("T1-1")]
    #[case("T-1 ")]
    #[case(" T-1")]
    #[case("T-1/")]
    #[case("T-1/run")]
    #[case("T-1/run-")]
    #[case("T-1/run-0")]
    #[case("T-1/1-2")]
    #[case("T-1@")]
    #[case("T-1@1:61:00")]
    #[case("T-1@1:00:61")]
    #[case("T-1@61")]
    #[case("T-1@1:5")]
    #[case("T-1@1:005")]
    #[case("T-1@00:60")]
    #[case("T-1@s")]
    #[case("T-1@-5s")]
    #[case("T-1@4294967296s")]
    #[case("T-1@99999999999999999999999999s")]
    #[case("T-1@1193046:28:16")]
    #[case("T-1@99999999999999999999:00:00")]
    #[case("T-1#")]
    #[case("T-1#a b")]
    #[case("T-1@01:40#abc")]
    #[case("T-1#abc@01:40")]
    #[case("stripe:")]
    #[case("stripe:a/b")]
    #[case("stripe:a@01:40")]
    #[case("stripe:a#frag")]
    #[case("stripe:a b")]
    #[case(":abc")]
    #[case("1abc:def")]
    #[case("T-é")]
    fn rejects(#[case] input: &str) {
        assert!(
            input.parse::<Ref>().is_err(),
            "{input:?} should be rejected"
        );
    }

    #[test]
    fn fragment_length_limits() {
        assert!(format!("N-1#{}", "a".repeat(64)).parse::<Ref>().is_ok());
        assert!(format!("N-1#{}", "a".repeat(65)).parse::<Ref>().is_err());
    }

    #[test]
    fn external_id_length_limits() {
        assert!(format!("x:{}", "a".repeat(200)).parse::<Ref>().is_ok());
        assert!(format!("x:{}", "a".repeat(201)).parse::<Ref>().is_err());
    }

    #[test]
    fn number_limits() {
        assert!("T-1".parse::<Ref>().is_ok());
        assert!("T-999999999999".parse::<Ref>().is_ok());
        assert!("T-1000000000000".parse::<Ref>().is_err());
    }

    #[test]
    fn seconds_and_clock_anchors_are_equal() {
        assert_eq!(p("M-41@100s"), p("M-41@01:40"));
        assert_eq!(p("M-41@360000s"), p("M-41@100:00:00"));
        assert_eq!(p("M-41@100s").to_string(), "M-41@01:40");
    }

    #[test]
    fn case_normalisation_keeps_fragments_and_external_ids() {
        assert_eq!(p("n-4#B7f3").to_string(), "N-4#B7f3");
        assert_eq!(p("Stripe:Quince:Cus_1").to_string(), "stripe:Quince:Cus_1");
    }

    #[test]
    fn external_with_colons_in_id() {
        match p("stripe:acme:cus_123") {
            Ref::External(e) => {
                assert_eq!(e.namespace(), "stripe");
                assert_eq!(e.id(), "acme:cus_123");
            }
            Ref::Key(_) => panic!("expected external"),
        }
    }

    #[test]
    fn key_accessors() {
        match p("L-3/run-42@00:05") {
            Ref::Key(k) => {
                assert_eq!(k.key.prefix().as_str(), "L");
                assert_eq!(k.key.number(), 3);
                let c = k.child.unwrap();
                assert_eq!(c.kind(), "run");
                assert_eq!(c.number(), 42);
                assert_eq!(k.anchor, Some(Anchor::Time(5)));
            }
            Ref::External(_) => panic!("expected key"),
        }
    }

    const TASKS: Prefix = Prefix::new("T");

    #[test]
    fn prefix_is_const_constructible() {
        assert_eq!(TASKS.as_str(), "T");
        assert_eq!(Prefix::new("AB").to_string(), "AB");
        assert!(Prefix::try_new("").is_err());
        assert!(Prefix::try_new("ABCDE").is_err());
        assert!(Prefix::try_new("t").is_err());
        assert!(Prefix::try_new("A1").is_err());
    }

    #[test]
    fn human_key_parse_and_display() {
        let k: HumanKey = "T-205".parse().unwrap();
        assert_eq!(k.to_string(), "T-205");
        assert_eq!(k, HumanKey::new(TASKS, 205).unwrap());
        assert!(HumanKey::new(TASKS, 0).is_err());
        assert!("T-205/run-1".parse::<HumanKey>().is_err());
    }

    #[rstest]
    #[case("[[T-205|the PR comment task]]", "T-205", Some("the PR comment task"))]
    #[case("[[T-205]]", "T-205", None)]
    #[case("[[t-205|  padded  ]]", "T-205", Some("padded"))]
    #[case("[[M-41@100s|moment]]", "M-41@01:40", Some("moment"))]
    #[case("[[T-1|a|b]]", "T-1", Some("a|b"))]
    fn text_refs(#[case] input: &str, #[case] r: &str, #[case] label: Option<&str>) {
        let t: TextRef = input.parse().unwrap();
        assert_eq!(t.reference.to_string(), r);
        assert_eq!(t.label.as_deref(), label);
        assert_eq!(t.to_string().parse::<TextRef>().unwrap(), t);
    }

    #[rstest]
    #[case("[[T-205|]]")]
    #[case("[[T-205|   ]]")]
    #[case("[[T-205|a]]b]]")]
    #[case("[[T-205|line\nbreak]]")]
    #[case("[[T-205|line\rbreak]]")]
    #[case("[[nope|x]]")]
    #[case("T-205")]
    #[case("[[T-205")]
    #[case("[[]]")]
    fn bad_text_refs(#[case] input: &str) {
        assert!(input.parse::<TextRef>().is_err(), "{input:?}");
    }

    #[test]
    fn label_length_limits() {
        assert!(
            format!("[[T-1|{}]]", "x".repeat(200))
                .parse::<TextRef>()
                .is_ok()
        );
        assert!(
            format!("[[T-1|{}]]", "x".repeat(201))
                .parse::<TextRef>()
                .is_err()
        );
        assert!(
            format!("[[T-1|{}]]", "é".repeat(200))
                .parse::<TextRef>()
                .is_ok()
        );
    }

    #[test]
    fn serde_is_canonical_string() {
        let r = p("M-41@100s");
        assert_eq!(serde_json::to_string(&r).unwrap(), "\"M-41@01:40\"");
        assert_eq!(serde_json::from_str::<Ref>("\"m-41@100s\"").unwrap(), r);
        assert!(serde_json::from_str::<Ref>("\"nope\"").is_err());
        let t: TextRef = "[[T-1|x]]".parse().unwrap();
        assert_eq!(serde_json::to_string(&t).unwrap(), "\"[[T-1|x]]\"");
    }

    fn arb_ref() -> impl Strategy<Value = Ref> {
        let key = ("[A-Z]{1,4}", 1u64..=999_999_999_999u64)
            .prop_map(|(p, n)| HumanKey::new(Prefix::try_new(&p).unwrap(), n).unwrap());
        let child = proptest::option::of(
            ("[a-z][a-z0-9]{0,10}", 1u64..=999_999_999_999u64)
                .prop_map(|(k, n)| ChildKey::new(&k, n).unwrap()),
        );
        let anchor = proptest::option::of(prop_oneof![
            any::<u32>().prop_map(Anchor::Time),
            "[A-Za-z0-9_-]{1,64}".prop_map(|f| Anchor::Fragment(Fragment::new(&f).unwrap())),
        ]);
        let keyed = (key, child, anchor)
            .prop_map(|(key, child, anchor)| Ref::Key(KeyRef { key, child, anchor }));
        let external = ("[a-z][a-z0-9_]{0,20}", "[A-Za-z0-9_.:-]{1,200}")
            .prop_map(|(ns, id)| Ref::External(ExternalRef::new(&ns, &id).unwrap()));
        prop_oneof![3 => keyed, 1 => external]
    }

    proptest! {
        #[test]
        fn parse_of_format_is_identity(r in arb_ref()) {
            let s = r.to_string();
            prop_assert_eq!(s.parse::<Ref>().unwrap(), r);
        }

        #[test]
        fn format_of_parse_is_idempotent(s in "[A-Za-z0-9_:/@#.|-]{0,40}") {
            if let Ok(r) = s.parse::<Ref>() {
                let once = r.to_string();
                let twice = once.parse::<Ref>().unwrap().to_string();
                prop_assert_eq!(once, twice);
            }
        }

        #[test]
        fn never_panics_on_arbitrary_input(s in "\\PC{0,60}") {
            let _ = s.parse::<Ref>();
            let _ = s.parse::<TextRef>();
        }

        #[test]
        fn time_anchor_round_trips_over_full_range(secs in any::<u32>()) {
            let r = Ref::Key(KeyRef {
                key: HumanKey::new(Prefix::new("M"), 1).unwrap(),
                child: None,
                anchor: Some(Anchor::Time(secs)),
            });
            prop_assert_eq!(r.to_string().parse::<Ref>().unwrap(), r.clone());
            let as_seconds = format!("M-1@{secs}s");
            prop_assert_eq!(as_seconds.parse::<Ref>().unwrap(), r);
        }
    }
}
