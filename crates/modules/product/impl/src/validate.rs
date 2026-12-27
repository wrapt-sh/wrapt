//! Input rules: names, slugs, namespaces and the insight query (plan DT6 D9). Every failure is a
//! JSON-pointer `FieldError` (ADR-0004).

use wrapt_analytics_api::AdHocQuery;
use wrapt_core::FieldError;
use wrapt_product_api::InsightKind;

/// Collects the field errors of one request.
#[derive(Default)]
pub(crate) struct Errors(Vec<FieldError>);

impl Errors {
    pub(crate) fn add(&mut self, pointer: &str, code: &str, message: &str) {
        self.0.push(FieldError::new(pointer, code, message));
    }

    pub(crate) fn finish(self) -> Result<(), Vec<FieldError>> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(self.0)
        }
    }
}

pub(crate) fn name(e: &mut Errors, value: &str) {
    let n = value.chars().count();
    if value.trim().is_empty() || n > 120 {
        e.add("/name", "invalid_name", "the name is 1 to 120 characters");
    }
}

pub(crate) fn description(e: &mut Errors, value: &str) {
    if value.chars().count() > 500 {
        e.add(
            "/description",
            "too_long",
            "the description is at most 500 characters",
        );
    }
}

pub(crate) fn notes(e: &mut Errors, value: &str) {
    if value.chars().count() > 20_000 {
        e.add(
            "/notes_md",
            "too_long",
            "the notes are at most 20000 characters",
        );
    }
}

pub(crate) fn namespace(e: &mut Errors, value: &str) {
    let b = value.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'));
    if !ok {
        e.add(
            "/namespace",
            "invalid_namespace",
            "a namespace is lower case letters, digits, `_` and `-`, starting with a letter",
        );
    }
}

/// `^[a-z][a-z0-9-]{0,63}$`.
pub(crate) fn is_slug(value: &str) -> bool {
    let b = value.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub(crate) fn slug(e: &mut Errors, value: &str) {
    if !is_slug(value) {
        e.add(
            "/slug",
            "invalid_slug",
            "a slug is lower case letters, digits and `-`, starting with a letter, at most 64",
        );
    }
}

/// A slug derived from a name: lower case, runs of other characters become one `-`.
pub(crate) fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    let mut out: String = out.chars().take(64).collect();
    if !out.starts_with(|c: char| c.is_ascii_lowercase()) {
        out.insert_str(0, "dashboard-");
        out.truncate(64);
    }
    out.trim_end_matches('-').to_owned()
}

/// `MET-n`.
pub(crate) fn is_metric_key(value: &str) -> bool {
    value
        .strip_prefix("MET-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 18 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The JSON pointer of a serde path, under `base`.
fn pointer(base: &str, path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment;
    let mut out = base.to_owned();
    for seg in path.iter() {
        match seg {
            Segment::Map { key } => {
                out.push('/');
                out.push_str(&key.replace('~', "~0").replace('/', "~1"));
            }
            Segment::Seq { index } => {
                out.push('/');
                out.push_str(&index.to_string());
            }
            Segment::Enum { .. } | Segment::Unknown => {}
        }
    }
    out
}

/// Checks that `query` is a C3 `AdHocQuery` of `kind`.
pub(crate) fn query(e: &mut Errors, kind: InsightKind, query: &serde_json::Value) {
    let parsed: Result<AdHocQuery, _> = serde_path_to_error::deserialize(query);
    match parsed {
        Err(err) => {
            let at = pointer("/query", err.path());
            e.add(
                &at,
                "invalid_query",
                &format!("not an ad hoc query: {}", err.inner()),
            );
        }
        Ok(q) => {
            let actual = match q {
                AdHocQuery::Trend(_) => InsightKind::Trend,
                AdHocQuery::Breakdown(_) => InsightKind::Breakdown,
                AdHocQuery::Funnel(_) => InsightKind::Funnel,
                AdHocQuery::Retention(_) => InsightKind::Retention,
                // C3's web kinds (DT4b) belong to Web Analytics; no insight holds them.
                AdHocQuery::WebStats(_)
                | AdHocQuery::Sessions(_)
                | AdHocQuery::Live(_)
                | AdHocQuery::Attribution(_) => {
                    e.add(
                        "/query/kind",
                        "kind_mismatch",
                        &format!(
                            "a web query cannot be a {} insight: insights hold trend, breakdown, \
                             funnel or retention queries",
                            kind.as_str()
                        ),
                    );
                    return;
                }
            };
            if actual != kind {
                e.add(
                    "/query/kind",
                    "kind_mismatch",
                    &format!(
                        "the query is a {} query, the insight is a {}",
                        actual.as_str(),
                        kind.as_str()
                    ),
                );
            }
        }
    }
}
