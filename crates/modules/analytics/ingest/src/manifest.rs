//! The per-minute manifest and the `closed` marker (plan DT3 D4).
//!
//! Every pod writes a manifest each minute, also when no batch was archived in it. The
//! reconciler compares the listed batches with ClickHouse's receipts.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// One archived batch in a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestBatch {
    /// The batch id (also the file name).
    pub batch_id: Uuid,
    /// The key of the event object (events and consent records).
    pub key: String,
    /// The key of the identify-trait object, when the batch has traits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pii_key: Option<String>,
    /// Event rows in the batch.
    pub rows: u64,
    /// Event rows per property id.
    pub rows_by_property: BTreeMap<u16, u64>,
    /// Consent-record rows in the batch.
    pub consent_rows: u64,
    /// Identify-trait rows in the batch.
    pub pii_rows: u64,
    /// Earliest `received_at` of the batch's rows.
    pub min_received_at: Timestamp,
    /// Latest `received_at` of the batch's rows.
    pub max_received_at: Timestamp,
}

/// A pod's manifest for one minute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The pod incarnation ([`crate::archive::new_pod_id`]).
    pub pod: String,
    /// Increases by one per manifest within a pod; `0` is the empty registration manifest.
    pub seq: u64,
    /// The minute the manifest covers (seconds are zero).
    pub minute: Timestamp,
    /// Batches whose archive write completed in this minute.
    pub batches: Vec<ManifestBatch>,
    /// Per property, the oldest `received_at` among open, sealed-unwritten and retrying batches.
    pub pending_since: BTreeMap<u16, Timestamp>,
}

/// The `closed` marker a pod writes after its final manifest on graceful shutdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedMarker {
    /// The pod incarnation.
    pub pod: String,
    /// The `seq` of the pod's final manifest.
    pub last_seq: u64,
    /// When the pod closed.
    pub closed_at: Timestamp,
}

/// Why a manifest could not be read.
#[derive(Debug, thiserror::Error)]
#[error("invalid manifest: {0}")]
pub struct ManifestError(#[from] serde_json::Error);

impl Manifest {
    /// The manifest as JSON bytes.
    ///
    /// # Errors
    /// Serialisation failed (not reachable for these types).
    pub fn to_bytes(&self) -> Result<Vec<u8>, ManifestError> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Parses a manifest.
    ///
    /// # Errors
    /// The bytes are not a manifest.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ManifestError> {
        Ok(serde_json::from_slice(bytes)?)
    }

    /// Total event rows of the manifest.
    #[must_use]
    pub fn total_rows(&self) -> u64 {
        self.batches.iter().map(|b| b.rows).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn sample() -> Manifest {
        Manifest {
            pod: "collect-0-0123456789abcdef0123456789abcdef".into(),
            seq: 3,
            minute: ts("2026-10-27T10:05:00Z"),
            batches: vec![
                ManifestBatch {
                    batch_id: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0001),
                    key: "events/v1/dt=2026-10-27/hh=10/pod=p/0190a5c0-0000-7000-8000-000000000001.ndjson.zst".into(),
                    pii_key: Some("pii/v1/dt=2026-10-27/hh=10/pod=p/0190a5c0-0000-7000-8000-000000000001.ndjson.zst".into()),
                    rows: 120,
                    rows_by_property: BTreeMap::from([(7, 100), (9, 20)]),
                    consent_rows: 2,
                    pii_rows: 1,
                    min_received_at: ts("2026-10-27T10:04:58.250Z"),
                    max_received_at: ts("2026-10-27T10:04:59.100Z"),
                },
                ManifestBatch {
                    batch_id: Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0002),
                    key: "events/v1/dt=2026-10-27/hh=10/pod=p/0190a5c0-0000-7000-8000-000000000002.ndjson.zst".into(),
                    pii_key: None,
                    rows: 5,
                    rows_by_property: BTreeMap::from([(7, 5)]),
                    consent_rows: 0,
                    pii_rows: 0,
                    min_received_at: ts("2026-10-27T10:05:01Z"),
                    max_received_at: ts("2026-10-27T10:05:02Z"),
                },
            ],
            pending_since: BTreeMap::from([(7, ts("2026-10-27T10:04:59.500Z"))]),
        }
    }

    #[test]
    fn the_manifest_has_this_exact_json_shape() {
        let json = serde_json::to_string(&sample()).unwrap();
        let golden = concat!(
            r#"{"pod":"collect-0-0123456789abcdef0123456789abcdef","seq":3,"minute":"2026-10-27T10:05:00Z","batches":["#,
            r#"{"batch_id":"0190a5c0-0000-7000-8000-000000000001","key":"events/v1/dt=2026-10-27/hh=10/pod=p/0190a5c0-0000-7000-8000-000000000001.ndjson.zst","pii_key":"pii/v1/dt=2026-10-27/hh=10/pod=p/0190a5c0-0000-7000-8000-000000000001.ndjson.zst","rows":120,"rows_by_property":{"7":100,"9":20},"consent_rows":2,"pii_rows":1,"min_received_at":"2026-10-27T10:04:58.25Z","max_received_at":"2026-10-27T10:04:59.1Z"},"#,
            r#"{"batch_id":"0190a5c0-0000-7000-8000-000000000002","key":"events/v1/dt=2026-10-27/hh=10/pod=p/0190a5c0-0000-7000-8000-000000000002.ndjson.zst","rows":5,"rows_by_property":{"7":5},"consent_rows":0,"pii_rows":0,"min_received_at":"2026-10-27T10:05:01Z","max_received_at":"2026-10-27T10:05:02Z"}],"#,
            r#""pending_since":{"7":"2026-10-27T10:04:59.5Z"}}"#
        );
        assert_eq!(json, golden);
    }

    #[test]
    fn a_manifest_round_trips_and_totals_its_rows() {
        let m = sample();
        let back = Manifest::from_bytes(&m.to_bytes().unwrap()).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.total_rows(), 125);
    }

    #[test]
    fn an_empty_registration_manifest_round_trips() {
        let m = Manifest {
            pod: "p-1".into(),
            seq: 0,
            minute: ts("2026-10-27T10:00:00Z"),
            batches: vec![],
            pending_since: BTreeMap::new(),
        };
        assert_eq!(Manifest::from_bytes(&m.to_bytes().unwrap()).unwrap(), m);
    }

    #[test]
    fn garbage_is_not_a_manifest() {
        assert!(Manifest::from_bytes(b"{}").is_err());
    }

    #[test]
    fn the_closed_marker_round_trips() {
        let c = ClosedMarker {
            pod: "p-1".into(),
            last_seq: 9,
            closed_at: ts("2026-10-27T10:59:30Z"),
        };
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(
            json,
            r#"{"pod":"p-1","last_seq":9,"closed_at":"2026-10-27T10:59:30Z"}"#
        );
        assert_eq!(serde_json::from_str::<ClosedMarker>(&json).unwrap(), c);
    }
}
