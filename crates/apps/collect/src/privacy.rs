//! Privacy at the edge (plan DT3 D12, ADR-0068): personal-data redaction of string properties,
//! URLs and the referrer, URL query scrubbing, and the size limits. The IP address is never
//! written anywhere here.

use std::collections::BTreeMap;

use serde_json::Value;
use wrapt_analytics_ingest::pii::{self, Kind};

/// `path` is cut to this many characters.
pub const MAX_PATH_CHARS: usize = 1_024;
/// The serialised event properties may not exceed this many bytes.
pub const MAX_PROPERTIES_BYTES: usize = 32 * 1024;

/// Counts the removals of one request, by kind, for the per-property counters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Redactions {
    counts: BTreeMap<&'static str, u64>,
}

impl Redactions {
    /// Redacts personal data in `text`. Percent-encoded data is found too (`maya%40shop.example`):
    /// the decoded text is scanned and, when it holds personal data, its redacted form is
    /// stored (never the encoded value); text that does not decode cleanly is scanned raw.
    pub fn text(&mut self, text: &str) -> String {
        if let Some(decoded) = percent_decode_strict(text) {
            let (out, kinds) = pii::redact(&decoded);
            if !kinds.is_empty() {
                self.add(&kinds);
                return out;
            }
        }
        let (out, kinds) = pii::redact(text);
        self.add(&kinds);
        out
    }

    fn add(&mut self, kinds: &[Kind]) {
        for k in kinds {
            *self.counts.entry(k.as_str()).or_insert(0) += 1;
        }
    }

    /// Redacts every string inside a JSON value (keys are left alone).
    pub fn value(&mut self, value: &mut Value) {
        match value {
            Value::String(s) => {
                if looks_like_url(s) {
                    *s = self.url(s);
                } else {
                    *s = self.text(s);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.value(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.value(v)),
            _ => {}
        }
    }

    /// Scrubs a URL: drops the fragment, removes deny-listed, UTM and click-ID query
    /// parameters, then redacts what is left.
    pub fn url(&mut self, url: &str) -> String {
        let scrubbed = scrub_url(url);
        self.text(&scrubbed)
    }

    /// Adds the counts of another request part.
    pub fn merge_into(&self, total: &mut BTreeMap<&'static str, u64>) {
        for (k, n) in &self.counts {
            *total.entry(k).or_insert(0) += n;
        }
    }

    /// The counts by kind.
    #[must_use]
    pub fn counts(&self) -> &BTreeMap<&'static str, u64> {
        &self.counts
    }
}

fn looks_like_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// A URL without its fragment, and without deny-listed, UTM, click-ID and `ref` query
/// parameters. Text that is not a URL is returned unchanged.
#[must_use]
pub fn scrub_url(url: &str) -> String {
    let no_fragment = url.split('#').next().unwrap_or(url);
    let Some((base, query)) = no_fragment.split_once('?') else {
        return no_fragment.to_owned();
    };
    let kept = pii::split_query(query).kept;
    if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{kept}")
    }
}

/// Cuts `path` to [`MAX_PATH_CHARS`] characters.
#[must_use]
pub fn truncate_path(path: &str) -> String {
    path.chars().take(MAX_PATH_CHARS).collect()
}

/// Decodes `%XX` escapes; `None` when there is none to decode or the result is not UTF-8.
/// A `+` stays a plus (it is a legal part of an email address).
fn percent_decode_strict(s: &str) -> Option<String> {
    if !s.contains('%') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}
