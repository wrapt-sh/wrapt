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
    /// The machine-local Docker endpoint (empty for a Kubernetes runner).
    pub docker_host: String,
    /// What a cluster agent reports about its cluster (kind `k8s`, OV4d). Left out of the signed
    /// text when absent, so a Docker machine's claim is the same bytes as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub k8s: Option<K8sSettings>,
    /// The link versions the machine speaks (OV4c D5); absent for an OV4b machine, so the
    /// canonical encoding of an OV4b machine's metadata does not change. The caller fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Vec<u16>>,
}

/// The settings a Kubernetes runner's profile is created with (OV4d D6): the namespace the agent
/// runs in and serves, the thread image, the address the thread pods dial, and the optional
/// classes. No credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct K8sSettings {
    pub namespace: String,
    pub image_stable: String,
    pub guest_core_url: String,
    /// `sysbox` or `kata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_class: Option<String>,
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
