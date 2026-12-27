//! Identity at ingest (plan DT3 D10, ADR-0062): the daily visitor hash for cookieless
//! messages and the property's local day. Person IDs themselves are derived by
//! `wrapt_analytics_ingest::ids`.

use std::hash::Hasher;
use std::net::IpAddr;

use base64::Engine as _;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use siphasher::sip::SipHasher24;
use wrapt_analytics_api::{CollectSnapshot, SnapshotProperty};

/// The property's time zone; an unknown name falls back to UTC (the snapshot validates names).
#[must_use]
pub fn property_tz(property: &SnapshotProperty) -> TimeZone {
    TimeZone::get(&property.timezone).unwrap_or(TimeZone::UTC)
}

/// The local day of `at` in `tz`.
#[must_use]
pub fn local_day(at: Timestamp, tz: &TimeZone) -> Date {
    at.to_zoned(tz.clone()).date()
}

/// The salt of `(property, day)` from the snapshot, decoded; `None` when the snapshot has none
/// or it is not 16 base64 bytes.
#[must_use]
pub fn find_salt(snapshot: &CollectSnapshot, property_id: u16, day: Date) -> Option<[u8; 16]> {
    let day = day.to_string();
    let salt = snapshot
        .salts
        .iter()
        .find(|s| s.property_id == property_id && s.day == day)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(salt.salt.as_bytes())
        .ok()?;
    bytes.try_into().ok()
}

/// `SipHash-2-4(key = salt, property_id ‖ ip ‖ 0x00 ‖ user_agent)`: the key is the 16 salt bytes
/// as two little-endian `u64`; `property_id` is a big-endian `u16`; `ip` its 4 or 16 octets (an
/// IPv4-mapped IPv6 address counts as IPv4). Stable within a local day, different across days
/// (new salt) and properties.
#[must_use]
pub fn visitor_hash(salt: &[u8; 16], property_id: u16, ip: IpAddr, user_agent: &str) -> u64 {
    let (k0, k1) = (
        u64::from_le_bytes(salt[..8].try_into().unwrap_or([0; 8])),
        u64::from_le_bytes(salt[8..].try_into().unwrap_or([0; 8])),
    );
    let mut hasher = SipHasher24::new_with_keys(k0, k1);
    hasher.write(&property_id.to_be_bytes());
    match ip.to_canonical() {
        IpAddr::V4(v4) => hasher.write(&v4.octets()),
        IpAddr::V6(v6) => hasher.write(&v6.octets()),
    }
    hasher.write_u8(0);
    hasher.write(user_agent.as_bytes());
    hasher.finish()
}
