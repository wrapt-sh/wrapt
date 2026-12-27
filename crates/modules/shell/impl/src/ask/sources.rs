//! What an answer depends on (ADR-0129 decision 5, "Sources").
//!
//! Tools return refs in structured JSON, and bare-text detection skips `C-`, `P-`, `D-` and
//! external refs, so sources come from the structure:
//!
//! * every string of the call's arguments and of the structured result that parses whole as a ref
//!   (keys of every prefix, children such as `L-3/run-42`, external refs);
//! * every explicit `[[REF]]` inside a text value.
//!
//! Candidates are kept when they **name an entity**, checked with the system principal: an access
//! change between the call and the recording must not drop a real dependency. The answer to that
//! check only decides what is stored; it is never shown.

use std::collections::BTreeSet;

use serde_json::Value;
use wrapt_core::principal::Principal;
use wrapt_core::refs::{KeyRef, Ref};
use wrapt_db::Tx;
use wrapt_graph::{Graph, ResolveState};

/// How many refs one resolver call checks.
pub(crate) const BATCH: usize = 100;
/// The longest string looked at as a ref candidate.
const MAX_REF_CHARS: usize = 200;
/// How deep the walk goes into a result.
const MAX_DEPTH: usize = 12;

/// The canonical form of a ref for storage: no anchor.
pub(crate) fn canonical(r: &Ref) -> String {
    match r {
        Ref::Key(KeyRef { key, child, .. }) => Ref::Key(KeyRef {
            key: *key,
            child: child.clone(),
            anchor: None,
        })
        .to_string(),
        Ref::External(_) => r.to_string(),
    }
}

/// Whether the graph registry knows the ref's prefix or namespace (anything else names no entity).
fn registered(graph: &Graph, r: &Ref) -> bool {
    match r {
        Ref::Key(k) => graph.registry().prefix(&k.key.prefix()).is_some(),
        Ref::External(e) => graph.registry().namespace(e.namespace()).is_some(),
    }
}

fn push_text(graph: &Graph, text: &str, out: &mut BTreeSet<String>) {
    let trimmed = text.trim();
    if !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_REF_CHARS
        && let Ok(r) = trimmed.parse::<Ref>()
        && registered(graph, &r)
    {
        out.insert(canonical(&r));
    }
    if text.contains("[[") {
        for found in wrapt_core::refs::extract(text, |_| false) {
            if found.explicit && registered(graph, &found.reference) {
                out.insert(canonical(&found.reference));
            }
        }
    }
}

fn walk(graph: &Graph, value: &Value, depth: usize, out: &mut BTreeSet<String>) {
    if depth > MAX_DEPTH {
        return;
    }
    match value {
        Value::String(s) => push_text(graph, s, out),
        Value::Array(items) => {
            for item in items {
                walk(graph, item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                // A map keyed by refs (`{"T-5": {...}}`) names them too.
                push_text(graph, key, out);
                walk(graph, item, depth + 1, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The ref candidates of a JSON value: whole-string refs and explicit `[[REF]]`s in text.
pub(crate) fn candidates(graph: &Graph, value: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    walk(graph, value, 0, &mut out);
    out
}

fn parse_all(refs: &[String]) -> Vec<Ref> {
    refs.iter().filter_map(|r| r.parse().ok()).collect()
}

/// The candidates that name an entity, asked with the system principal in `tx` (in batches).
pub(crate) async fn existing(
    graph: &Graph,
    tx: &mut Tx,
    candidates: &BTreeSet<String>,
) -> Result<BTreeSet<String>, wrapt_graph::GraphError> {
    let system = Principal::system();
    let list: Vec<String> = candidates.iter().cloned().collect();
    let mut out = BTreeSet::new();
    for chunk in list.chunks(BATCH) {
        let refs = parse_all(chunk);
        for resolution in graph.resolve(tx, &system, &refs).await? {
            if resolution.state != ResolveState::Unavailable {
                out.insert(canonical(&resolution.reference));
            }
        }
    }
    Ok(out)
}

/// Whether `viewer` may still see the content of every ref in `sources` (in batches of 100):
/// a full chip (active, archived or merged into a visible survivor). Restricted, deleted and
/// unavailable refs fail.
pub(crate) async fn all_visible(
    graph: &Graph,
    tx: &mut Tx,
    viewer: &Principal,
    sources: &[String],
) -> Result<bool, wrapt_graph::GraphError> {
    for chunk in sources.chunks(BATCH) {
        let refs = parse_all(chunk);
        if refs.len() != chunk.len() {
            return Ok(false);
        }
        for resolution in graph.resolve(tx, viewer, &refs).await? {
            if !matches!(
                resolution.state,
                ResolveState::Active | ResolveState::Archived | ResolveState::Merged
            ) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Rewrites `answer` so that only `[[REF]]`s in `sources` stay explicit; any other `[[X]]` (or
/// `[[X|label]]`) becomes its plain text (ADR-0129 decision 7). Returns the text and the refs it
/// cites, in order of first appearance.
pub(crate) fn cite(answer: &str, sources: &BTreeSet<String>) -> (String, Vec<String>) {
    let mut out = String::with_capacity(answer.len());
    let mut cited: Vec<String> = Vec::new();
    let mut at = 0;
    for found in wrapt_core::refs::extract(answer, |_| false) {
        if !found.explicit {
            continue;
        }
        let key = canonical(&found.reference);
        out.push_str(&answer[at..found.span.start]);
        if sources.contains(&key) {
            out.push_str(&answer[found.span.clone()]);
            if !cited.contains(&key) {
                cited.push(key);
            }
        } else {
            out.push_str(
                found
                    .label
                    .as_deref()
                    .unwrap_or(&found.reference.to_string()),
            );
        }
        at = found.span.end;
    }
    out.push_str(&answer[at..]);
    (out, cited)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_refs_in_the_sources_stay_cited() {
        let sources: BTreeSet<String> = ["D-31".to_owned(), "C-4".to_owned()].into();
        let (text, cited) = cite(
            "Deal [[D-31]] of [[C-4|Kestrel]] and [[T-9]], again [[D-31]].",
            &sources,
        );
        assert_eq!(
            text,
            "Deal [[D-31]] of [[C-4|Kestrel]] and T-9, again [[D-31]]."
        );
        assert_eq!(cited, ["D-31", "C-4"]);
        let (plain, none) = cite("No refs here.", &sources);
        assert_eq!((plain.as_str(), none.len()), ("No refs here.", 0));
    }
}
