//! Second layer of F2-1 (ADR-0054 "As built (redaction)"): the credential values the core minted
//! for a sandbox are replaced by `[redacted]` in the events and session archives that sandbox
//! posts. threadd redacts first; this covers a guest that does not (an old image, an agent that
//! reached a value by another path).
//!
//! The registry is in memory and per process: a value is remembered when
//! `GET /sandbox/{id}/credentials` delivers it, and forgotten with the process. It holds the agent
//! token, the GitHub installation token and the owner's harness credentials, a bounded number per sandbox.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Mutex, OnceLock};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::Value;
use sha2::{Digest, Sha256};

const REPLACEMENT: &str = "[redacted]";
/// Shorter values are ignored: replacing them would mangle ordinary text.
const MIN_LEN: usize = 8;
const PER_SANDBOX: usize = 16;
const SANDBOXES: usize = 8192;
/// Largest uncompressed session file inspected; a bigger one is refused rather than stored
/// unchecked.
pub(super) const MAX_INFLATED: u64 = 512 * 1024 * 1024;

fn registry() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

/// Remember a value delivered to `sandbox`.
pub(super) fn learn(sandbox: &str, value: &str) {
    if value.len() < MIN_LEN {
        return;
    }
    let mut map = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= SANDBOXES && !map.contains_key(sandbox) {
        map.clear();
    }
    let values = map.entry(sandbox.to_owned()).or_default();
    if values.iter().any(|v| v == value) {
        return;
    }
    if values.len() >= PER_SANDBOX {
        values.remove(0);
    }
    values.push(value.to_owned());
}

/// The needles (every form of every value) for `sandbox`, longest first.
fn needles(sandbox: &str) -> Vec<Vec<u8>> {
    let map = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut out: Vec<Vec<u8>> = Vec::new();
    for value in map.get(sandbox).into_iter().flatten() {
        for form in [
            value.clone(),
            STANDARD.encode(value),
            STANDARD_NO_PAD.encode(value),
            url_encode(value),
        ] {
            if !out.iter().any(|n| n == form.as_bytes()) {
                out.push(form.into_bytes());
            }
        }
    }
    out.sort_by_key(|n| std::cmp::Reverse(n.len()));
    out
}

fn url_encode(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn replace(haystack: &[u8], needle: &[u8]) -> Option<Vec<u8>> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let mut out: Option<Vec<u8>> = None;
    let (mut copied, mut i) = (0, 0);
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            let buf = out.get_or_insert_with(|| Vec::with_capacity(haystack.len()));
            buf.extend_from_slice(&haystack[copied..i]);
            buf.extend_from_slice(REPLACEMENT.as_bytes());
            i += needle.len();
            copied = i;
        } else {
            i += 1;
        }
    }
    out.map(|mut buf| {
        buf.extend_from_slice(&haystack[copied..]);
        buf
    })
}

fn redact_bytes(needles: &[Vec<u8>], bytes: &[u8]) -> Option<Vec<u8>> {
    let mut current: Option<Vec<u8>> = None;
    for needle in needles {
        if let Some(next) = replace(current.as_deref().unwrap_or(bytes), needle) {
            current = Some(next);
        }
    }
    current
}

fn redact_value(needles: &[Vec<u8>], value: &mut Value) {
    match value {
        Value::String(s) => {
            if let Some(bytes) = redact_bytes(needles, s.as_bytes()) {
                *s = String::from_utf8_lossy(&bytes).into_owned();
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| redact_value(needles, v)),
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (k, mut v) in old {
                redact_value(needles, &mut v);
                let key = redact_bytes(needles, k.as_bytes())
                    .map_or(k, |b| String::from_utf8_lossy(&b).into_owned());
                map.insert(key, v);
            }
        }
        _ => {}
    }
}

/// Redacts the payload of an event posted by `sandbox`.
pub(super) fn event_data(sandbox: &str, data: &mut Value) {
    let needles = needles(sandbox);
    if !needles.is_empty() {
        redact_value(&needles, data);
    }
}

/// A session archive after redaction: the standard base64 of the gzip, and the sha256 of the
/// uncompressed content (what a restore verifies).
pub(super) struct Archive {
    pub content_b64: String,
    pub sha256: String,
}

/// Replaces the sandbox's credential values inside an assembled archive. `None` when nothing
/// was found, so the guest's bytes and sha256 stay as they are.
///
/// # Errors
/// `Err(())` for content that is not a gzip stream or inflates past [`MAX_INFLATED`]: it is
/// refused, never stored unchecked.
pub(super) fn archive(sandbox: &str, content_b64: &str) -> Result<Option<Archive>, ()> {
    let needles = needles(sandbox);
    if needles.is_empty() {
        return Ok(None);
    }
    let gzip = STANDARD.decode(content_b64).map_err(|_| ())?;
    let mut plain = Vec::new();
    GzDecoder::new(gzip.as_slice())
        .take(MAX_INFLATED + 1)
        .read_to_end(&mut plain)
        .map_err(|_| ())?;
    if plain.len() as u64 > MAX_INFLATED {
        return Err(());
    }
    let Some(redacted) = redact_bytes(&needles, &plain) else {
        return Ok(None);
    };
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&redacted).map_err(|_| ())?;
    let gzip = encoder.finish().map_err(|_| ())?;
    Ok(Some(Archive {
        content_b64: STANDARD.encode(gzip),
        sha256: format!("{:x}", Sha256::digest(&redacted)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_lose_every_form_and_stay_json() {
        learn("th-9001", "fictional-agent-token-core");
        let b64 = STANDARD.encode("fictional-agent-token-core");
        let mut data = json!({"a": ["x fictional-agent-token-core", {"b": b64}], "n": 1});
        event_data("th-9001", &mut data);
        assert_eq!(data["a"][0], "x [redacted]");
        assert_eq!(data["a"][1]["b"], "[redacted]");
        let mut other = json!({"a": "fictional-agent-token-core"});
        event_data("th-9002", &mut other);
        assert_eq!(other["a"], "fictional-agent-token-core");
    }

    #[test]
    fn short_values_are_not_learned() {
        learn("th-9003", "short");
        let mut data = json!("a short word");
        event_data("th-9003", &mut data);
        assert_eq!(data, "a short word");
    }

    #[test]
    fn archive_is_regzipped_with_a_matching_sha256() {
        learn("th-9004", "fictional-github-token-core");
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(b"line fictional-github-token-core\nclean\n")
            .unwrap();
        let encoded = STANDARD.encode(gz.finish().unwrap());
        let out = archive("th-9004", &encoded).unwrap().unwrap();
        let mut plain = String::new();
        GzDecoder::new(STANDARD.decode(&out.content_b64).unwrap().as_slice())
            .read_to_string(&mut plain)
            .unwrap();
        assert_eq!(plain, "line [redacted]\nclean\n");
        assert_eq!(
            out.sha256,
            format!("{:x}", Sha256::digest(plain.as_bytes()))
        );
        assert!(archive("th-9005", &encoded).unwrap().is_none());
    }
}
