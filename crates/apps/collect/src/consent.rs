//! Consent: the signals a message carries, the region policy lookup and the per-message
//! decision of plan DT3 D9 (ADR-0068). The edge enforces the policy again on every event
//! (defence in depth) and never stores what the visitor's region and choice do not allow.

use serde_json::Value;
use wrapt_analytics_api::ConsentMode;
use wrapt_analytics_api::SnapshotConsentPolicy;
use wrapt_analytics_ingest::rows::enums;

/// The consent signals of one message, as the `Enum8` codes of `analytics.events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signals {
    /// `consent_analytics`: see [`enums`].
    pub analytics: i8,
    /// `consent_ad_storage`.
    pub ad_storage: i8,
    /// `consent_ad_user_data`.
    pub ad_user_data: i8,
    /// `consent_ad_personalization`.
    pub ad_personalization: i8,
    /// `basis: form`: the grant covers one form submission's identification only.
    pub form_basis: bool,
}

impl Signals {
    /// Absent consent: every signal unknown.
    pub const UNKNOWN: Signals = Signals {
        analytics: enums::CONSENT_UNKNOWN,
        ad_storage: enums::CONSENT_UNKNOWN,
        ad_user_data: enums::CONSENT_UNKNOWN,
        ad_personalization: enums::CONSENT_UNKNOWN,
        form_basis: false,
    };

    /// Reads `context.consent` (wire values); anything unrecognised is `unknown`, and
    /// `basis: form` counts only together with `analytics: granted`.
    #[must_use]
    pub fn from_value(value: Option<&Value>) -> Signals {
        let Some(Value::Object(map)) = value else {
            return Signals::UNKNOWN;
        };
        let text = |key: &str| map.get(key).and_then(Value::as_str).unwrap_or("");
        let ad = |key: &str| match text(key) {
            "granted" => enums::CONSENT_GRANTED,
            "denied" => enums::CONSENT_DENIED,
            _ => enums::CONSENT_UNKNOWN,
        };
        let analytics = match text("analytics") {
            "granted" => enums::CONSENT_GRANTED,
            "denied" => enums::CONSENT_DENIED,
            "not_required" => enums::CONSENT_NOT_REQUIRED,
            "exempt" => enums::CONSENT_EXEMPT,
            _ => enums::CONSENT_UNKNOWN,
        };
        Signals {
            analytics,
            ad_storage: ad("ad_storage"),
            ad_user_data: ad("ad_user_data"),
            ad_personalization: ad("ad_personalization"),
            form_basis: analytics == enums::CONSENT_GRANTED && text("basis") == "form",
        }
    }
}

/// The mode in force for a visitor and the key of the policy entry that decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    /// The mode.
    pub mode: ConsentMode,
    /// `US-CA`, `DE` or `default`: the entry that matched.
    pub key: String,
}

/// The [`Region::key`] of a visitor whose country cannot be told.
pub const UNKNOWN: &str = "unknown";

/// The stricter of two modes: `consent_required`, then `exempt_measurement`, then `full`.
#[must_use]
pub fn stricter(a: ConsentMode, b: ConsentMode) -> ConsentMode {
    let rank = |mode| match mode {
        ConsentMode::Full => 0,
        ConsentMode::ExemptMeasurement => 1,
        ConsentMode::ConsentRequired => 2,
    };
    if rank(b) > rank(a) { b } else { a }
}

/// The modes of the policy's entries for subdivisions of `country`.
fn subdivision_modes<'a>(
    policy: &'a SnapshotConsentPolicy,
    country: &'a str,
) -> impl Iterator<Item = ConsentMode> + 'a {
    policy
        .modes
        .iter()
        .filter(move |(key, _)| key.split_once('-').is_some_and(|(c, _)| c == country))
        .map(|(_, mode)| *mode)
}

/// The mode of a country whose subdivision is not known: the stricter of the country's own mode
/// and those of its subdivisions.
#[must_use]
pub fn country_mode(policy: &SnapshotConsentPolicy, country: &str) -> ConsentMode {
    let own = policy
        .modes
        .get(country)
        .copied()
        .unwrap_or(policy.default_mode);
    subdivision_modes(policy, country).fold(own, stricter)
}

/// Policy lookup: subdivision (`US-CA`), then country (`DE`), then the default, which is for a
/// country without an entry. What cannot be told gets the strictest mode it could have (ADR-0133
/// section 4): an unknown country the strictest of the whole policy, an unknown subdivision the
/// strictest of its country.
#[must_use]
pub fn resolve_mode(
    policy: &SnapshotConsentPolicy,
    country: Option<&str>,
    subdivision: Option<&str>,
) -> Region {
    let Some(country) = country.map(str::to_ascii_uppercase) else {
        return Region {
            mode: policy
                .modes
                .values()
                .copied()
                .fold(policy.default_mode, stricter),
            key: UNKNOWN.to_owned(),
        };
    };
    let subdivision = subdivision.map(str::to_ascii_uppercase);
    let entry = |key: &str| policy.modes.get(key).copied();
    if let Some(key) = &subdivision
        && let Some(mode) = entry(key)
    {
        return Region {
            mode,
            key: key.clone(),
        };
    }
    let mode = if subdivision.is_some() {
        entry(&country).unwrap_or(policy.default_mode)
    } else {
        country_mode(policy, &country)
    };
    let key = if entry(&country).is_some() {
        country
    } else {
        "default".to_owned()
    };
    Region { mode, key }
}

/// Why a message is dropped without being stored. Drops are counted, never reported to the
/// sender as errors (a beacon cannot act on them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DropReason {
    /// The region requires consent and the message does not carry a grant.
    ConsentNotGranted,
    /// The visitor denied analytics.
    ConsentDenied,
    /// An exempt (cookieless) visitor's `identify`, `group` or `alias`.
    IdentityNotAllowed,
    /// The page host is not on the property's allow list (WEB-FR-02).
    HostNotAllowed,
    /// No salt for the event's local day: a cookieless message cannot be attributed.
    NoSalt,
    /// A cookieless message without a client address.
    NoClientIp,
    /// The event is `blocked` in the registry, or deprecated past its block date (PA-FR-09,
    /// PA-FR-13).
    EventBlocked,
    /// An event the registry does not plan, in a strict namespace (PA-FR-09).
    SchemaUnplanned,
    /// An event that breaks its registry entry, in a strict namespace (PA-FR-09).
    SchemaViolation,
}

impl DropReason {
    /// The stable name used in counters.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConsentNotGranted => "consent_not_granted",
            Self::ConsentDenied => "consent_denied",
            Self::IdentityNotAllowed => "identity_not_allowed",
            Self::HostNotAllowed => "host_not_allowed",
            Self::NoSalt => "no_salt",
            Self::NoClientIp => "no_client_ip",
            Self::EventBlocked => "event_blocked",
            Self::SchemaUnplanned => "schema_unplanned",
            Self::SchemaViolation => "schema_violation",
        }
    }
}

/// How a stored message is identified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdMode {
    /// A first-party cookie identifier (or a user id).
    Cookie,
    /// The daily visitor hash; no identifier at all.
    Cookieless,
}

/// What to do with a browser message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Do not store it.
    Drop(DropReason),
    /// Store it with this identification and this `consent_analytics` code.
    Store {
        /// The identification.
        id_mode: IdMode,
        /// The `consent_analytics` code ([`enums`]).
        analytics: i8,
    },
}

/// Region mode × `context.consent.analytics` (plan DT3 D9) for a browser message that is not
/// consent evidence.
///
/// * `consent_required`: stored only when granted.
/// * `exempt_measurement`: granted is full; denied is dropped; undecided is cookieless with
///   `consent_analytics = exempt` (and an `identify`, `group` or `alias` is dropped).
/// * `full`: denied is dropped; otherwise cookie mode, `granted` or `not_required`.
#[must_use]
pub fn decide(mode: ConsentMode, analytics: i8, kind: crate::wire::MessageType) -> Decision {
    use crate::wire::MessageType;
    let granted = analytics == enums::CONSENT_GRANTED;
    let denied = analytics == enums::CONSENT_DENIED;
    let store_cookie = |analytics| Decision::Store {
        id_mode: IdMode::Cookie,
        analytics,
    };
    match mode {
        ConsentMode::ConsentRequired if granted => store_cookie(enums::CONSENT_GRANTED),
        ConsentMode::ConsentRequired if denied => Decision::Drop(DropReason::ConsentDenied),
        ConsentMode::ConsentRequired => Decision::Drop(DropReason::ConsentNotGranted),
        ConsentMode::ExemptMeasurement if granted => store_cookie(enums::CONSENT_GRANTED),
        ConsentMode::ExemptMeasurement if denied => Decision::Drop(DropReason::ConsentDenied),
        ConsentMode::ExemptMeasurement => {
            if matches!(
                kind,
                MessageType::Identify | MessageType::Group | MessageType::Alias
            ) {
                Decision::Drop(DropReason::IdentityNotAllowed)
            } else {
                Decision::Store {
                    id_mode: IdMode::Cookieless,
                    analytics: enums::CONSENT_EXEMPT,
                }
            }
        }
        ConsentMode::Full if denied => Decision::Drop(DropReason::ConsentDenied),
        ConsentMode::Full if granted => store_cookie(enums::CONSENT_GRANTED),
        ConsentMode::Full => store_cookie(enums::CONSENT_NOT_REQUIRED),
    }
}

/// A server or CLI message passes its own consent through (absent is `unknown`); an explicit
/// denial, or a claim of the cookieless `exempt` class (which only the edge assigns), is dropped.
#[must_use]
pub fn decide_server(analytics: i8) -> Decision {
    match analytics {
        enums::CONSENT_DENIED => Decision::Drop(DropReason::ConsentDenied),
        enums::CONSENT_EXEMPT => Decision::Drop(DropReason::ConsentNotGranted),
        other => Decision::Store {
            id_mode: IdMode::Cookie,
            analytics: other,
        },
    }
}
