//! The archive: tagged NDJSON records compressed with zstd, and the object key layout (plan DT3
//! D4).
//!
//! Event objects hold `{"t":"e",…}` events and `{"t":"c",…}` consent records; identify traits
//! (personal data) live in a separate object of the 7-day PII bucket, as `{"t":"p",…}` records.
//! Keys use the **seal** hour of the batch, in UTC:
//!
//! ```text
//! events/v1/dt=YYYY-MM-DD/hh=HH/pod=<pod>/<batch_id>.ndjson.zst
//! pii/v1/dt=YYYY-MM-DD/hh=HH/pod=<pod>/<batch_id>.ndjson.zst
//! manifests/dt=YYYY-MM-DD/hh=HH/pod=<pod>/<YYYYMMDDHHMM>-<seq>.json
//! manifests/dt=YYYY-MM-DD/hh=HH/pod=<pod>/closed
//! ```

use std::io::{Read, Write};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::rows::{ConsentRecordRow, EventRow, IdentifyPiiRow};

/// The most decompressed bytes [`decode`] accepts (a sealed batch is at most 4 MB of rows).
pub const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;

/// The zstd level of archive objects.
pub const ZSTD_LEVEL: i32 = 3;

/// One tagged archive record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Record {
    /// An event row.
    #[serde(rename = "e")]
    Event(Box<EventRow>),
    /// A consent record.
    #[serde(rename = "c")]
    Consent(ConsentRecordRow),
    /// An identify-trait row (PII object only).
    #[serde(rename = "p")]
    Pii(IdentifyPiiRow),
}

/// The archive's failures.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// A record is not valid JSON of its tag.
    #[error("invalid archive record on line {line}: {source}")]
    Record {
        /// 1-based line.
        line: usize,
        /// The parse error.
        source: serde_json::Error,
    },
    /// zstd or IO failed.
    #[error("archive compression failed: {0}")]
    Io(#[from] std::io::Error),
    /// The decompressed object is larger than [`MAX_DECODED_BYTES`].
    #[error("archive object is larger than {MAX_DECODED_BYTES} bytes decompressed")]
    TooLarge,
    /// A record cannot be serialised.
    #[error("cannot serialise a record: {0}")]
    Serialize(serde_json::Error),
}

/// Encodes records as NDJSON and compresses them.
///
/// # Errors
/// A record cannot be serialised or compression fails.
pub fn encode(records: &[Record]) -> Result<Vec<u8>, ArchiveError> {
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    for record in records {
        serde_json::to_writer(&mut encoder, record).map_err(ArchiveError::Serialize)?;
        encoder.write_all(b"\n")?;
    }
    Ok(encoder.finish()?)
}

/// Decompresses and parses an archive object.
///
/// # Errors
/// The bytes are not zstd, are too large, or a line is not a record.
pub fn decode(bytes: &[u8]) -> Result<Vec<Record>, ArchiveError> {
    let decoder = zstd::stream::read::Decoder::new(bytes)?;
    let mut text = Vec::new();
    // One byte more than the limit tells "exactly at the limit" from "over it".
    decoder.take(MAX_DECODED_BYTES + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MAX_DECODED_BYTES {
        return Err(ArchiveError::TooLarge);
    }
    text.split(|b| *b == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
        .map(|(i, line)| {
            serde_json::from_slice(line).map_err(|source| ArchiveError::Record {
                line: i + 1,
                source,
            })
        })
        .collect()
}

/// Which archive an object belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// Events and consent records (30-day bucket).
    Events,
    /// Identify traits (7-day PII bucket).
    Pii,
}

impl Stream {
    /// The first key segment.
    #[must_use]
    pub fn prefix(self) -> &'static str {
        match self {
            Stream::Events => "events/v1",
            Stream::Pii => "pii/v1",
        }
    }
}

fn dt_hh(at: Timestamp) -> String {
    let z = at.to_zoned(TimeZone::UTC);
    format!(
        "dt={:04}-{:02}-{:02}/hh={:02}",
        z.year(),
        z.month(),
        z.day(),
        z.hour()
    )
}

/// The key of a batch object, by the batch's seal time.
#[must_use]
pub fn object_key(stream: Stream, sealed_at: Timestamp, pod: &str, batch_id: Uuid) -> String {
    format!(
        "{}/{}/pod={pod}/{}.ndjson.zst",
        stream.prefix(),
        dt_hh(sealed_at),
        batch_id.hyphenated()
    )
}

/// The listing prefix of a stream's objects for the UTC hour containing `hour`.
#[must_use]
pub fn hour_prefix(stream: Stream, hour: Timestamp) -> String {
    format!("{}/{}/", stream.prefix(), dt_hh(hour))
}

/// The listing prefix of one pod's objects for the UTC hour containing `hour`.
#[must_use]
pub fn pod_prefix(stream: Stream, hour: Timestamp, pod: &str) -> String {
    format!("{}/{}/pod={pod}/", stream.prefix(), dt_hh(hour))
}

/// The listing prefix of every manifest of the UTC hour containing `hour`.
#[must_use]
pub fn manifest_hour_prefix(hour: Timestamp) -> String {
    format!("manifests/{}/", dt_hh(hour))
}

/// The key of a manifest: the hour and minute of `minute`, the pod and the sequence number.
#[must_use]
pub fn manifest_key(minute: Timestamp, pod: &str, seq: u64) -> String {
    let z = minute.to_zoned(TimeZone::UTC);
    format!(
        "manifests/{}/pod={pod}/{:04}{:02}{:02}{:02}{:02}-{seq}.json",
        dt_hh(minute),
        z.year(),
        z.month(),
        z.day(),
        z.hour(),
        z.minute()
    )
}

/// The key of a pod's `closed` marker, in the hour of its final manifest.
#[must_use]
pub fn closed_key(at: Timestamp, pod: &str) -> String {
    format!("manifests/{}/pod={pod}/closed", dt_hh(at))
}

/// A pod identifier unique for every process start: the configured `name`, a dash and a random
/// UUIDv4 in 32 lowercase hex digits (review M4: a time-based prefix repeats across quick
/// restarts).
#[must_use]
pub fn new_pod_id(name: &str) -> String {
    format!("{name}-{}", Uuid::new_v4().simple())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::rows::enums::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    pub(crate) fn event(n: u128) -> EventRow {
        EventRow {
            uuid: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0000 + n),
            property_id: 7,
            namespace: "acme.example".into(),
            event: "$pageview".into(),
            timestamp: 1_792_000_000_123,
            received_at: 1_792_000_000_456,
            batch_id: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0099),
            source: SOURCE_WEB,
            environment: "production".into(),
            anonymous_id: "anon-1".into(),
            user_id: String::new(),
            person_id: Uuid::from_u128(5),
            account_id: String::new(),
            session_id: "s-1".into(),
            visitor_hash: u64::MAX,
            id_mode: ID_MODE_COOKIE,
            consent_analytics: CONSENT_GRANTED,
            consent_ad_storage: 0,
            consent_ad_user_data: 0,
            consent_ad_personalization: 0,
            host: "www.acme.example".into(),
            path: "/pricing".into(),
            url_query: "a=1".into(),
            referrer: String::new(),
            referrer_domain: String::new(),
            referrer_class: String::new(),
            utm_source: String::new(),
            utm_medium: String::new(),
            utm_campaign: String::new(),
            utm_term: String::new(),
            utm_content: String::new(),
            click_id_type: String::new(),
            click_id: String::new(),
            country: *b"ZZ",
            region: String::new(),
            city: String::new(),
            asn: 64496,
            browser: "Firefox".into(),
            browser_version: "140".into(),
            os: "Linux".into(),
            device_type: "desktop".into(),
            screen_width: 1440,
            locale: "en".into(),
            app_version: String::new(),
            lib: "web-sdk".into(),
            lib_version: "1.4.0".into(),
            is_bot: 0,
            bot_reason: String::new(),
            is_internal: 0,
            schema_status: SCHEMA_UNPLANNED,
            schema_reason: String::new(),
            properties: r#"{"value":1.5,"note":"line\nbreak \"quoted\""}"#.into(),
        }
    }

    pub(crate) fn consent() -> ConsentRecordRow {
        ConsentRecordRow {
            property_id: 7,
            anonymous_id: "anon-1".into(),
            visitor_hash: 0,
            region: "DE".into(),
            mode: "consent_required".into(),
            policy_version: 3,
            signals_before: r#"{"analytics":"unknown"}"#.into(),
            signals_after: r#"{"analytics":"granted"}"#.into(),
            source: "banner".into(),
            banner_version: "2".into(),
            timestamp: 1_792_000_000_000,
            uuid: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0101),
            batch_id: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0099),
        }
    }

    pub(crate) fn pii() -> IdentifyPiiRow {
        IdentifyPiiRow {
            namespace: "acme.example".into(),
            person_id: Uuid::from_u128(5),
            user_id: "user-42".into(),
            anonymous_id: "anon-1".into(),
            traits: r#"{"plan":"team"}"#.into(),
            received_at: 1_792_000_000_456,
            uuid: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0102),
            batch_id: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0099),
        }
    }

    #[test]
    fn records_round_trip_through_zstd_ndjson() {
        let records = vec![
            Record::Event(Box::new(event(1))),
            Record::Consent(consent()),
            Record::Event(Box::new(event(2))),
            Record::Pii(pii()),
        ];
        let bytes = encode(&records).unwrap();
        assert_eq!(decode(&bytes).unwrap(), records);
    }

    #[test]
    fn lines_are_tagged_and_uuids_and_countries_are_text() {
        let bytes = encode(&[Record::Event(Box::new(event(1)))]).unwrap();
        let text = zstd::decode_all(&bytes[..]).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert!(text.ends_with('\n'));
        assert_eq!(text.lines().count(), 1);
        let v: serde_json::Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(v["t"], "e");
        assert_eq!(v["uuid"], "0190a5c0-0000-7000-8000-000000000001");
        assert_eq!(v["country"], "ZZ");
        assert_eq!(v["visitor_hash"], u64::MAX);
        let c = serde_json::to_value(Record::Consent(consent())).unwrap();
        assert_eq!(c["t"], "c");
        let p = serde_json::to_value(Record::Pii(pii())).unwrap();
        assert_eq!(p["t"], "p");
    }

    #[test]
    fn an_empty_object_decodes_to_no_records() {
        assert!(decode(&encode(&[]).unwrap()).unwrap().is_empty());
    }

    #[test]
    fn corrupt_input_is_an_error_naming_the_line() {
        let mut enc = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
        enc.write_all(b"{\"t\":\"x\"}\n").unwrap();
        let bytes = enc.finish().unwrap();
        assert!(matches!(
            decode(&bytes),
            Err(ArchiveError::Record { line: 1, .. })
        ));
        assert!(decode(b"not zstd").is_err());
    }

    #[test]
    fn keys_use_the_utc_seal_hour() {
        let id = Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0001);
        let at = ts("2026-10-27T23:59:59.999Z");
        assert_eq!(
            object_key(Stream::Events, at, "collect-1-abc", id),
            "events/v1/dt=2026-10-27/hh=23/pod=collect-1-abc/0190a5c0-0000-7000-8000-000000000001.ndjson.zst"
        );
        assert_eq!(
            object_key(Stream::Pii, ts("2026-10-28T00:00:00Z"), "collect-1-abc", id),
            "pii/v1/dt=2026-10-28/hh=00/pod=collect-1-abc/0190a5c0-0000-7000-8000-000000000001.ndjson.zst"
        );
    }

    #[test]
    fn manifest_and_marker_keys() {
        let minute = ts("2026-10-27T10:05:00Z");
        assert_eq!(
            manifest_key(minute, "p-1", 3),
            "manifests/dt=2026-10-27/hh=10/pod=p-1/202610271005-3.json"
        );
        assert_eq!(
            closed_key(ts("2026-10-27T10:59:30Z"), "p-1"),
            "manifests/dt=2026-10-27/hh=10/pod=p-1/closed"
        );
        assert_eq!(
            manifest_hour_prefix(minute),
            "manifests/dt=2026-10-27/hh=10/"
        );
        assert_eq!(
            hour_prefix(Stream::Events, minute),
            "events/v1/dt=2026-10-27/hh=10/"
        );
        assert_eq!(
            pod_prefix(Stream::Pii, minute, "p-1"),
            "pii/v1/dt=2026-10-27/hh=10/pod=p-1/"
        );
    }

    #[test]
    fn pod_ids_differ_for_pods_started_in_the_same_millisecond() {
        let ids: HashSet<String> = (0..1000).map(|_| new_pod_id("collect-0")).collect();
        assert_eq!(ids.len(), 1000);
        for id in &ids {
            let suffix = id.strip_prefix("collect-0-").unwrap();
            assert_eq!(suffix.len(), 32);
            assert!(
                suffix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
    }
}
