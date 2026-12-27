//! The cookies of the edge (plan DT3 D10, ADR-0062, ADR-0068): reading the request's, and
//! deciding `_hx_id` and `_hx_sid`.
//!
//! `_hx_id` is the first-party anonymous id: `Domain=<cookie_domain>; Path=/; Max-Age=34128000
//! (395 days); Secure; SameSite=Lax`, not `HttpOnly` (the tracker reads it). `_hx_sid` is the
//! session `<uuidv7>.<campaign-hash>` with a 30-minute sliding `Max-Age`.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use siphasher::sip::SipHasher24;
use std::hash::Hasher;
use uuid::{ContextV7, Uuid};

/// The anonymous-id cookie.
pub const ID_COOKIE: &str = "_hx_id";
/// The session cookie.
pub const SID_COOKIE: &str = "_hx_sid";
/// The consent mirror the tracker writes.
pub const CONSENT_COOKIE: &str = "_hx_consent";
/// Set for people signed into Wrapt (WEB-FR-03).
pub const INTERNAL_COOKIE: &str = "hx_internal";
/// 395 days.
pub const ID_MAX_AGE: u32 = 34_128_000;
/// 30 minutes.
pub const SID_MAX_AGE: u32 = 1_800;

/// The cookies of one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestCookies {
    /// `_hx_id`, raw.
    pub id: Option<String>,
    /// `_hx_sid`, raw.
    pub sid: Option<String>,
    /// `_hx_consent`, raw (percent-encoded as the tracker wrote it).
    pub consent: Option<String>,
    /// `hx_internal` is present.
    pub internal: bool,
}

impl RequestCookies {
    /// Reads a `Cookie` header value.
    #[must_use]
    pub fn parse(header: &str) -> Self {
        let mut out = Self::default();
        for pair in header.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"').to_owned();
            match name.trim() {
                ID_COOKIE => out.id = Some(value),
                SID_COOKIE => out.sid = Some(value),
                CONSENT_COOKIE => out.consent = Some(value),
                INTERNAL_COOKIE => out.internal = !value.is_empty() && value != "0",
                _ => {}
            }
        }
        out
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The analytics choice recorded in the `_hx_consent` mirror (`a=1;as=0;aud=0;ap=0;v=3`):
/// `Some(true)` for `a=1`, `Some(false)` for `a=0`, `None` for no decision, a malformed value or
/// no analytics field. Mirrors `decodeConsentCookie` of `@wrapt/analytics-core`.
#[must_use]
pub fn mirror_analytics(raw: Option<&str>) -> Option<bool> {
    let text = percent_decode(raw?)?;
    let mut analytics = None;
    let mut version = false;
    let mut decided = false;
    for part in text.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (key, value) = part.split_once('=')?;
        let (key, value) = (key.trim(), value.trim());
        match key {
            "v" => {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                version = true;
            }
            "a" | "as" | "aud" | "ap" => {
                if value != "0" && value != "1" {
                    return None;
                }
                decided = true;
                if key == "a" {
                    analytics = Some(value == "1");
                }
            }
            _ => {}
        }
    }
    (decided && version).then_some(analytics).flatten()
}

/// A `Set-Cookie` the edge asks the HTTP layer to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCookie {
    /// The cookie name.
    pub name: &'static str,
    /// The value.
    pub value: String,
    /// `Max-Age` in seconds.
    pub max_age: u32,
    /// `Domain`, when the property has a cookie domain.
    pub domain: Option<String>,
}

impl SetCookie {
    /// The header value: `name=value; Domain=...; Path=/; Max-Age=...; Secure; SameSite=Lax`.
    #[must_use]
    pub fn header_value(&self) -> String {
        let mut out = format!("{}={}", self.name, self.value);
        if let Some(domain) = &self.domain {
            out.push_str("; Domain=");
            out.push_str(domain);
        }
        out.push_str(&format!(
            "; Path=/; Max-Age={}; Secure; SameSite=Lax",
            self.max_age
        ));
        out
    }
}

/// A canonical (hyphenated, lower-case) UUIDv7, or `None`.
#[must_use]
pub fn valid_uuid_v7(text: &str) -> Option<String> {
    let id = Uuid::parse_str(text.trim()).ok()?;
    (id.get_version_num() == 7).then(|| id.to_string())
}

/// A UUIDv7 with the time prefix of `at`.
#[must_use]
pub fn new_uuid_v7(at: Timestamp) -> Uuid {
    let secs = u64::try_from(at.as_second()).unwrap_or(0);
    let ts = uuid::Timestamp::from_unix(
        ContextV7::new(),
        secs,
        at.subsec_nanosecond().unsigned_abs(),
    );
    Uuid::new_v7(ts)
}

/// A short stable hash of a landing campaign; empty for no campaign.
#[must_use]
pub fn campaign_hash(parts: &[&str]) -> String {
    if parts.iter().all(|p| p.is_empty()) {
        return String::new();
    }
    let mut h = SipHasher24::new_with_keys(0, 0);
    for p in parts {
        h.write(p.as_bytes());
        h.write_u8(0);
    }
    format!("{:016x}", h.finish())
}

/// The session of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDecision {
    /// The session id to stamp on events.
    pub session_id: String,
    /// The cookie to set (always: the `Max-Age` slides).
    pub cookie: SetCookie,
    /// A new session started.
    pub started: bool,
}

/// Decides the session: the existing one continues unless the request lands on a different
/// campaign (`campaign_hash` non-empty and unlike the stored one), or the session started on
/// another local day of the property's time zone (WEB-FR-22). The 30-minute idle rule is the
/// cookie's `Max-Age`.
#[must_use]
pub fn decide_session(
    existing: Option<&str>,
    campaign_hash: &str,
    now: Timestamp,
    tz: &TimeZone,
    cookie_domain: Option<&str>,
) -> SessionDecision {
    let parsed = existing.and_then(|raw| {
        let (id, hash) = raw.split_once('.').unwrap_or((raw, ""));
        let id = Uuid::parse_str(id)
            .ok()
            .filter(|u| u.get_version_num() == 7)?;
        Some((id, hash.to_owned()))
    });
    let keep = parsed.filter(|(id, stored_hash)| {
        let same_campaign = campaign_hash.is_empty() || campaign_hash == stored_hash;
        let same_day = id
            .get_timestamp()
            .and_then(|t| {
                let (secs, nanos) = t.to_unix();
                Timestamp::new(i64::try_from(secs).ok()?, i32::try_from(nanos).ok()?).ok()
            })
            .is_some_and(|started| {
                started.to_zoned(tz.clone()).date() == now.to_zoned(tz.clone()).date()
            });
        same_campaign && same_day
    });
    let (id, hash, started) = match keep {
        Some((id, hash)) => (id, hash, false),
        None => (new_uuid_v7(now), campaign_hash.to_owned(), true),
    };
    SessionDecision {
        session_id: id.to_string(),
        cookie: SetCookie {
            name: SID_COOKIE,
            value: format!("{id}.{hash}"),
            max_age: SID_MAX_AGE,
            domain: cookie_domain.map(str::to_owned),
        },
        started,
    }
}

/// The `_hx_id` cookie for a new identifier.
#[must_use]
pub fn id_cookie(id: &str, cookie_domain: Option<&str>) -> SetCookie {
    SetCookie {
        name: ID_COOKIE,
        value: id.to_owned(),
        max_age: ID_MAX_AGE,
        domain: cookie_domain.map(str::to_owned),
    }
}
