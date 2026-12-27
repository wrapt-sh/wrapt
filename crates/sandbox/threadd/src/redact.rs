//! Credential redaction at the guest boundary (F2-1, ADR-0054 "As built (redaction)").
//!
//! The daemon holds every secret value delivered to this thread: the Wrapt agent token, the
//! harness credentials, the GitHub installation token and the subscription seat. The agent can
//! print any of them (`env`, a prompt injection), so before events, pane output or session
//! archives leave the guest each exact value, and its base64, URL-encoded and JSON-escaped
//! forms, is replaced by [`REPLACEMENT`]. Values are only added, never dropped, until restart:
//! a scrubbed value may still sit in the agent's transcript.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

/// What a secret value becomes.
pub const REPLACEMENT: &str = "[redacted]";
/// Values shorter than this are ignored: replacing them would mangle ordinary text.
pub const MIN_LEN: usize = 8;

/// How a watched credential file is parsed.
#[derive(Clone, Copy)]
enum Format {
    /// `KEY=value` lines; every `*TOKEN` value is a secret.
    Env,
    /// The GitHub file: a JSON object with a `token` string.
    Github,
    /// A Codex `auth.json`: every string leaf is a secret.
    Document,
}

struct Source {
    path: PathBuf,
    format: Format,
    stamp: Option<(SystemTime, u64)>,
}

#[derive(Default)]
struct Inner {
    /// Needles (all forms of every learned value), longest first.
    needles: RwLock<Vec<String>>,
    values: Mutex<BTreeSet<String>>,
    sources: Mutex<Vec<Source>>,
}

/// Shared set of secret values; clones refer to one registry.
#[derive(Clone, Default)]
pub struct Redactor {
    inner: Arc<Inner>,
}

impl Redactor {
    /// Learn a secret value (ignored when shorter than [`MIN_LEN`]).
    pub fn learn(&self, value: &str) {
        if value.len() < MIN_LEN {
            return;
        }
        let mut values = lock(&self.inner.values);
        if !values.insert(value.to_owned()) {
            return;
        }
        let mut forms = vec![
            value.to_owned(),
            STANDARD.encode(value),
            STANDARD_NO_PAD.encode(value),
            url_encode(value),
        ];
        if let Ok(json) = serde_json::to_string(value) {
            forms.push(json[1..json.len() - 1].to_owned());
        }
        let mut needles = self
            .inner
            .needles
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for form in forms {
            if !needles.contains(&form) {
                needles.push(form);
            }
        }
        needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
    }

    /// Learn every string leaf of a JSON document (a Codex `auth.json`); text that is not JSON
    /// is learned whole.
    pub fn learn_document(&self, text: &str) {
        match serde_json::from_str::<Value>(text) {
            Ok(value) => self.learn_leaves(&value),
            Err(_) => self.learn(text.trim()),
        }
    }

    fn learn_leaves(&self, value: &Value) {
        match value {
            Value::String(s) => self.learn(s),
            Value::Array(items) => items.iter().for_each(|v| self.learn_leaves(v)),
            Value::Object(map) => map.values().for_each(|v| self.learn_leaves(v)),
            _ => {}
        }
    }

    /// Watch the agent credentials file (`WRAPT_TOKEN=` and the harness credentials) and its sibling
    /// GitHub file: whatever is written to them is learned before the next redaction.
    #[must_use]
    pub fn watching(self, credentials_file: &std::path::Path) -> Self {
        {
            let mut sources = lock(&self.inner.sources);
            sources.push(Source {
                path: credentials_file.to_owned(),
                format: Format::Env,
                stamp: None,
            });
            sources.push(Source {
                path: crate::secret_file::github_path(credentials_file),
                format: Format::Github,
                stamp: None,
            });
        }
        self
    }

    /// Watch a Codex `auth.json`: the agent refreshes its tokens there, and whatever it writes
    /// is learned before the next redaction (events, recordings, archives).
    #[must_use]
    pub fn watching_document(self, path: &std::path::Path) -> Self {
        lock(&self.inner.sources).push(Source {
            path: path.to_owned(),
            format: Format::Document,
            stamp: None,
        });
        self
    }

    /// Byte length of the longest suffix of `text` that is a proper prefix of a known secret
    /// form: a stream must hold it back until the next chunk shows whether the secret continues.
    #[must_use]
    pub fn held_tail(&self, text: &str) -> usize {
        self.refresh();
        let needles = self
            .inner
            .needles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(max) = needles.iter().map(|n| n.len() - 1).max() else {
            return 0;
        };
        let bytes = text.as_bytes();
        (1..=max.min(bytes.len()))
            .rev()
            .find(|&k| {
                text.is_char_boundary(text.len() - k)
                    && needles
                        .iter()
                        .any(|n| k < n.len() && n.as_bytes().starts_with(&bytes[bytes.len() - k..]))
            })
            .unwrap_or(0)
    }

    fn refresh(&self) {
        let mut sources = lock(&self.inner.sources);
        for source in sources.iter_mut() {
            let Ok(meta) = std::fs::metadata(&source.path) else {
                continue;
            };
            let stamp = (
                meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                meta.len(),
            );
            if source.stamp == Some(stamp) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&source.path) else {
                continue;
            };
            source.stamp = Some(stamp);
            match source.format {
                Format::Env => {
                    for line in text.lines() {
                        if let Some((key, value)) = line.split_once('=')
                            && key.ends_with("TOKEN")
                        {
                            self.learn(value.trim());
                        }
                    }
                }
                Format::Document => self.learn_document(&text),
                Format::Github => {
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text)
                        && let Some(Value::String(token)) = map.get("token")
                    {
                        self.learn(token);
                    }
                }
            }
        }
    }

    /// Replace every known secret form in `bytes`.
    #[must_use]
    pub fn redact_bytes<'a>(&self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        self.refresh();
        let needles = self
            .inner
            .needles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Cow::Borrowed(bytes);
        for needle in needles.iter() {
            if let Some(replaced) = replace(&out, needle.as_bytes()) {
                out = Cow::Owned(replaced);
            }
        }
        out
    }

    /// Replace every known secret form in `text`.
    #[must_use]
    pub fn redact_str<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self.redact_bytes(text.as_bytes()) {
            Cow::Borrowed(_) => Cow::Borrowed(text),
            // A valid UTF-8 needle matches only on character boundaries of valid UTF-8 text.
            Cow::Owned(bytes) => Cow::Owned(String::from_utf8_lossy(&bytes).into_owned()),
        }
    }

    /// Redact every string (and object key) of a JSON value in place.
    pub fn redact_value(&self, value: &mut Value) {
        match value {
            Value::String(s) => {
                if let Cow::Owned(new) = self.redact_str(s) {
                    *s = new;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.redact_value(v)),
            Value::Object(map) => {
                let hit = map
                    .keys()
                    .any(|k| matches!(self.redact_str(k), Cow::Owned(_)));
                if hit {
                    let old = std::mem::take(map);
                    for (k, mut v) in old {
                        self.redact_value(&mut v);
                        map.insert(self.redact_str(&k).into_owned(), v);
                    }
                } else {
                    map.values_mut().for_each(|v| self.redact_value(v));
                }
            }
            _ => {}
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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

/// `haystack` with every occurrence of `needle` replaced, or `None` when there is none.
fn replace(haystack: &[u8], needle: &[u8]) -> Option<Vec<u8>> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let mut out: Option<Vec<u8>> = None;
    let mut copied = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        match haystack[i..].iter().position(|b| *b == needle[0]) {
            Some(p) => i += p,
            None => break,
        }
        if i + needle.len() > haystack.len() {
            break;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TOKEN: &str = "sk-ant-oat01-FICTIONAL-example-token";

    #[test]
    fn replaces_plain_base64_and_url_forms() {
        let r = Redactor::default();
        r.learn("fictional/token+value=x y");
        let b64 = STANDARD.encode("fictional/token+value=x y");
        let text =
            format!("a fictional/token+value=x y b {b64} c fictional%2Ftoken%2Bvalue%3Dx%20y d");
        assert_eq!(
            r.redact_str(&text),
            "a [redacted] b [redacted] c [redacted] d"
        );
    }

    #[test]
    fn short_values_are_ignored() {
        let r = Redactor::default();
        r.learn("short");
        assert!(matches!(r.redact_str("a short word"), Cow::Borrowed(_)));
    }

    #[test]
    fn nested_json_strings_and_keys_are_redacted_and_stay_valid() {
        let r = Redactor::default();
        r.learn(TOKEN);
        let mut v = json!({"output": format!("TOKEN={TOKEN}"), "list": [{"x": TOKEN}, 3, null],
            TOKEN: "k"});
        r.redact_value(&mut v);
        let text = v.to_string();
        assert!(!text.contains(TOKEN));
        assert_eq!(v["output"], "TOKEN=[redacted]");
        assert_eq!(v["list"][0]["x"], "[redacted]");
        assert_eq!(v["[redacted]"], "k");
        serde_json::from_str::<Value>(&text).unwrap();
    }

    #[test]
    fn learn_document_takes_every_string_leaf() {
        let r = Redactor::default();
        r.learn_document(r#"{"tokens":{"access":"fictional-access-token","refresh":["fictional-refresh-token"]},"n":1}"#);
        assert_eq!(
            r.redact_str("fictional-access-token fictional-refresh-token"),
            "[redacted] [redacted]"
        );
    }

    #[test]
    fn watched_credential_files_are_learned() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agent-credentials.env");
        let r = Redactor::default().watching(&file);
        assert!(matches!(
            r.redact_str("WRAPT_TOKEN=fictional-agent-token"),
            Cow::Borrowed(_)
        ));
        std::fs::write(
            &file,
            "WRAPT_TOKEN=fictional-agent-token\nACME_API_URL=https://t.example\n",
        )
        .unwrap();
        std::fs::write(
            crate::secret_file::github_path(&file),
            r#"{"token":"ghs_fictional-installation","repositories":[]}"#,
        )
        .unwrap();
        assert_eq!(
            r.redact_str("fictional-agent-token ghs_fictional-installation https://t.example"),
            "[redacted] [redacted] https://t.example"
        );
    }

    #[test]
    fn binary_bytes_and_repeats() {
        let r = Redactor::default();
        r.learn(TOKEN);
        let mut data = vec![0xff, 0xfe];
        data.extend_from_slice(TOKEN.as_bytes());
        data.extend_from_slice(TOKEN.as_bytes());
        assert_eq!(
            r.redact_bytes(&data).as_ref(),
            [&[0xff, 0xfe][..], b"[redacted][redacted]"].concat()
        );
    }

    #[test]
    fn refreshed_codex_auth_json_is_learned_before_the_next_redaction() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let r = Redactor::default().watching_document(&file);
        std::fs::write(&file, r#"{"tokens":{"access_token":"fictional-access-one","refresh_token":"fictional-refresh-one"}}"#).unwrap();
        assert_eq!(r.redact_str("a fictional-access-one b"), "a [redacted] b");
        // The agent refreshes: a longer file with new tokens, picked up without any other call.
        std::fs::write(&file, r#"{"tokens":{"access_token":"fictional-access-two-longer","refresh_token":"fictional-refresh-two"}}"#).unwrap();
        assert_eq!(
            r.redact_str("fictional-access-two-longer fictional-refresh-two fictional-refresh-one"),
            "[redacted] [redacted] [redacted]"
        );
        let mut event = json!({"output": "fictional-access-two-longer"});
        r.redact_value(&mut event);
        assert_eq!(event["output"], "[redacted]");
    }
}
