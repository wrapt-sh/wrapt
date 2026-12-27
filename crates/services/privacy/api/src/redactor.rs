//! Redaction of free text (plan D3): every literal occurrence of a subject's email, name, handle
//! or person reference becomes [`REPLACEMENT`].
//!
//! Matching is case-insensitive (Unicode simple case folding) and literal: the identifier is never
//! a pattern. Where an identifier starts or ends with a word character (a letter, digit or `_`),
//! the neighbouring character in the text must not be one, so "Rowan Vale" does not match inside
//! "Rowan Valentine" and `P-12` does not match inside `P-123`. Handlers select candidate rows in
//! SQL with [`Redactor::like_patterns`] and rewrite them with [`Redactor::redact`].

use regex::{Regex, RegexBuilder};

use crate::handler::PrivacyError;
use crate::subject::SubjectIdentifiers;

/// What replaces every match.
pub const REPLACEMENT: &str = "[erased]";

/// The shortest name the redactor accepts, in characters (plan D3: no noise matches).
pub const MIN_NAME_CHARS: usize = 3;

#[derive(Debug, Clone)]
struct Needle {
    text: String,
    regex: Regex,
    check_start: bool,
    check_end: bool,
}

/// Case-insensitive literal redaction of a subject's identifiers.
#[derive(Debug, Clone)]
pub struct Redactor {
    needles: Vec<Needle>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Redactor {
    /// Builds a redactor from the emails, names, handles and person references of `s`. The
    /// identifiers are trimmed but otherwise used as given (call
    /// [`SubjectIdentifiers::normalized`] first to add the `@` to a bare handle); empty values
    /// are skipped.
    ///
    /// # Errors
    /// [`PrivacyError::Invalid`] when a name has fewer than three characters or a handle does
    /// not start with `@` and continue with at least one character.
    pub fn new(s: &SubjectIdentifiers) -> Result<Self, PrivacyError> {
        let mut texts: Vec<String> = Vec::new();
        for name in s.names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
            if name.chars().count() < MIN_NAME_CHARS {
                return Err(PrivacyError::Invalid(format!(
                    "a name must have at least {MIN_NAME_CHARS} characters"
                )));
            }
            texts.push(name.to_owned());
        }
        for handle in s.handles.iter().map(|h| h.trim()).filter(|h| !h.is_empty()) {
            if !handle.starts_with('@') || handle.chars().count() < 2 {
                return Err(PrivacyError::Invalid(
                    "a handle must start with `@` and name someone".to_owned(),
                ));
            }
            texts.push(handle.to_owned());
        }
        texts.extend(
            s.emails
                .iter()
                .chain(&s.person_refs)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
        );
        texts.sort();
        texts.dedup();
        let needles = texts
            .into_iter()
            .map(|text| {
                let regex = RegexBuilder::new(&regex::escape(&text))
                    .case_insensitive(true)
                    .unicode(true)
                    .build()
                    .map_err(|e| PrivacyError::Invalid(e.to_string()))?;
                let check_start = text.chars().next().is_some_and(is_word);
                let check_end = text.chars().next_back().is_some_and(is_word);
                Ok(Needle {
                    text,
                    regex,
                    check_start,
                    check_end,
                })
            })
            .collect::<Result<Vec<_>, PrivacyError>>()?;
        Ok(Self { needles })
    }

    /// True when the redactor has nothing to look for.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// The byte ranges of every valid match, merged and sorted.
    fn ranges(&self, text: &str) -> Vec<(usize, usize)> {
        let mut found: Vec<(usize, usize)> = Vec::new();
        for needle in &self.needles {
            let mut pos = 0;
            while pos <= text.len() {
                let Some(m) = needle.regex.find_at(text, pos) else {
                    break;
                };
                let (start, end) = (m.start(), m.end());
                let before_ok =
                    !needle.check_start || !text[..start].chars().next_back().is_some_and(is_word);
                let after_ok =
                    !needle.check_end || !text[end..].chars().next().is_some_and(is_word);
                if before_ok && after_ok {
                    found.push((start, end));
                    pos = end.max(start + 1);
                } else {
                    // Retry one character further so an overlapping valid match is not skipped.
                    let step = text[start..].chars().next().map_or(1, char::len_utf8);
                    pos = start + step;
                }
            }
        }
        found.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(found.len());
        for (s, e) in found {
            match merged.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        merged
    }

    /// True when `text` contains an identifier.
    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        !self.ranges(text).is_empty()
    }

    /// `text` with every match replaced by [`REPLACEMENT`], or `None` when nothing matched.
    #[must_use]
    pub fn redact(&self, text: &str) -> Option<String> {
        let ranges = self.ranges(text);
        if ranges.is_empty() {
            return None;
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (s, e) in ranges {
            out.push_str(&text[last..s]);
            out.push_str(REPLACEMENT);
            last = e;
        }
        out.push_str(&text[last..]);
        Some(out)
    }

    /// Redacts every string value in `value`, keeping the structure (object keys are left as
    /// they are). Returns true when anything changed.
    pub fn redact_json(&self, value: &mut serde_json::Value) -> bool {
        use serde_json::Value;
        match value {
            Value::String(s) => match self.redact(s) {
                Some(r) => {
                    *s = r;
                    true
                }
                None => false,
            },
            Value::Array(items) => items
                .iter_mut()
                .fold(false, |changed, v| self.redact_json(v) | changed),
            Value::Object(map) => map
                .values_mut()
                .fold(false, |changed, v| self.redact_json(v) | changed),
            _ => false,
        }
    }

    /// `%…%` patterns for `column ILIKE ANY($1) ESCAPE '\'`, one per identifier, with `\`, `%`
    /// and `_` escaped. Postgres' default escape character for `LIKE` is the backslash, so the
    /// patterns also work without an `ESCAPE` clause. The patterns select a superset of the
    /// rows (no word-boundary check): rewrite them with [`redact`](Self::redact).
    #[must_use]
    pub fn like_patterns(&self) -> Vec<String> {
        self.needles
            .iter()
            .map(|n| {
                let mut p = String::with_capacity(n.text.len() + 2);
                p.push('%');
                for c in n.text.chars() {
                    if matches!(c, '\\' | '%' | '_') {
                        p.push('\\');
                    }
                    p.push(c);
                }
                p.push('%');
                p
            })
            .collect()
    }
}
