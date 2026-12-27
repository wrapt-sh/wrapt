// The previous release's (OV4b) metadata parser, frozen. It is a verbatim copy of
// `src/metadata.rs` as merged in OV4b and must not change: it stands in for a runner-side or
// core-side OV4b build that only knows `pair.v1`.
#![allow(dead_code, clippy::expect_used, clippy::unwrap_used)]

//! Everything the core records or acts on about a machine, and its one canonical encoding (D2).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a machine announces. The MAC, the signature and the claim signature all cover
/// [`canonical_json`] of this, so no field can change on the way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    /// The machine's host name.
    pub hostname: String,
    /// The runner kind (`docker` for a paired machine).
    pub kind: String,
    /// The backend identity (`docker:<daemon id>`).
    pub backend_identity: String,
    /// The announced capabilities (`docker_in_thread`, `cross_thread`, …).
    pub capabilities: Value,
    /// The machine-local Docker endpoint.
    pub docker_host: String,
}

/// JSON with recursively sorted object keys and no insignificant whitespace.
#[must_use]
pub fn canonical_json(metadata: &Metadata) -> String {
    let value = serde_json::to_value(metadata).unwrap_or(Value::Null);
    let mut out = String::new();
    write_value(&value, &mut out);
    out
}

fn write_value(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (key, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_value(val, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(item, out);
            }
            out.push(']');
        }
        Value::String(s) => write_string(s, out),
        other => out.push_str(&other.to_string()),
    }
}

fn write_string(s: &str, out: &mut String) {
    out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()));
}

/// The text is not valid canonical metadata.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MetadataError {
    /// Not JSON of the expected shape.
    #[error("metadata is not valid: {0}")]
    Invalid(String),
    /// Valid, but not in the canonical encoding.
    #[error("metadata is not in the canonical encoding")]
    NotCanonical,
}

/// Parses `text` and requires it to be exactly its own canonical encoding.
///
/// # Errors
/// [`MetadataError`] for invalid or non-canonical input.
pub fn parse_canonical(text: &str) -> Result<Metadata, MetadataError> {
    let metadata: Metadata =
        serde_json::from_str(text).map_err(|e| MetadataError::Invalid(e.to_string()))?;
    if canonical_json(&metadata) == text {
        Ok(metadata)
    } else {
        Err(MetadataError::NotCanonical)
    }
}
