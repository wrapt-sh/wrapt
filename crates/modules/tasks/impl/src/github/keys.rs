//! Key detection in branch names, pull-request titles and bodies (ADR-0035 Decision 3 and 4,
//! plan D3). [`extract`] is pure; [`resolve_tasks`] keeps only the candidates that resolve to
//! a live task, following aliases and merge redirects through the graph.

use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;
use uuid::Uuid;
use wrapt_core::{Principal, refs::Ref};
use wrapt_db::Tx;
use wrapt_graph::{Graph, GraphError, ResolveState};

/// The most distinct candidates taken from one item.
pub const MAX_CANDIDATES: usize = 50;

/// Where a key was found. Declaration order is the precedence: the first is the strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeySource {
    /// The head branch name.
    BranchName,
    /// The pull-request title.
    Title,
    /// The pull-request body.
    Body,
}

impl KeySource {
    /// The `tasks.code_link.source` column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BranchName => "branch_name",
            Self::Title => "title",
            Self::Body => "body",
        }
    }
}

/// A key found in an item, merged over all its occurrences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Normalized `PREFIX-n` (upper case, no leading zeros).
    pub key: String,
    /// True when any occurrence closes: a branch, a title without a non-closing word, a body
    /// key after a closing word.
    pub closing: bool,
    /// The strongest place the key was found in.
    pub source: KeySource,
}

#[allow(clippy::expect_used)] // the pattern is a literal
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([a-z][a-z0-9]{0,9})-(\d{1,7})\b").expect("the key pattern is valid")
});
#[allow(clippy::expect_used)] // the pattern is a literal
static KEY_AT_END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[a-z][a-z0-9]{0,9}-\d{1,7}$").expect("the key-at-end pattern is valid")
});

const CLOSING: &[&str] = &[
    "close",
    "closes",
    "closed",
    "closing",
    "fix",
    "fixes",
    "fixed",
    "fixing",
    "resolve",
    "resolves",
    "resolved",
    "resolving",
    "complete",
    "completes",
    "completed",
    "completing",
];
const NON_CLOSING: &[&str] = &["ref", "refs", "references", "towards"];
const NON_CLOSING_PHRASES: &[(&str, &str)] =
    &[("part", "of"), ("related", "to"), ("contributes", "to")];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Magic {
    Closing,
    NonClosing,
    None,
}

/// Normalizes one match to `PREFIX-n`, or `None` for a number of zero.
fn normalize(prefix: &str, digits: &str) -> Option<String> {
    let number: u32 = digits.parse().ok().filter(|n| *n > 0)?;
    Some(format!("{}-{number}", prefix.to_ascii_uppercase()))
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | ':' | ';' | '(' | '[' | '#' | '&')
}

/// The word that ends `text`, with its start offset.
fn last_word(text: &str) -> Option<(&str, usize)> {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_' || *c == '\'')
        .last()
        .map(|(i, _)| i)?;
    Some((&text[start..], start))
}

/// Walks back from a key over separators, `and` and other keys to the word that governs it.
fn magic_before(before: &str) -> Magic {
    // The same line only: a magic word on an earlier line does not govern this key.
    let mut rest = before.rsplit(['\n', '\r']).next().unwrap_or("");
    loop {
        rest = rest.trim_end_matches(is_separator);
        if let Some(m) = KEY_AT_END.find(rest) {
            rest = &rest[..m.start()];
            continue;
        }
        let Some((word, start)) = last_word(rest) else {
            return Magic::None;
        };
        let lower = word.to_lowercase();
        if lower == "and" {
            rest = &rest[..start];
            continue;
        }
        if CLOSING.contains(&lower.as_str()) {
            return Magic::Closing;
        }
        if NON_CLOSING.contains(&lower.as_str()) {
            return Magic::NonClosing;
        }
        let head = rest[..start].trim_end_matches(char::is_whitespace);
        if head.len() < rest[..start].len()
            && let Some((first, _)) = last_word(head)
            && NON_CLOSING_PHRASES.contains(&(first.to_lowercase().as_str(), lower.as_str()))
        {
            return Magic::NonClosing;
        }
        return Magic::None;
    }
}

struct Seen {
    closing: bool,
    source: KeySource,
}

fn scan(text: &str, source: KeySource, order: &mut Vec<String>, seen: &mut HashMap<String, Seen>) {
    for caps in KEY.captures_iter(text) {
        let (Some(whole), Some(prefix), Some(digits)) = (caps.get(0), caps.get(1), caps.get(2))
        else {
            continue;
        };
        let Some(key) = normalize(prefix.as_str(), digits.as_str()) else {
            continue;
        };
        let closing = match source {
            KeySource::BranchName => true,
            KeySource::Title => magic_before(&text[..whole.start()]) != Magic::NonClosing,
            KeySource::Body => magic_before(&text[..whole.start()]) == Magic::Closing,
        };
        if let Some(entry) = seen.get_mut(&key) {
            entry.closing |= closing;
            entry.source = entry.source.min(source);
        } else if order.len() < MAX_CANDIDATES {
            order.push(key.clone());
            seen.insert(key, Seen { closing, source });
        }
    }
}

/// Finds the keys in a head branch name, a title and a body, at most [`MAX_CANDIDATES`]
/// distinct ones in order of first appearance (branch, then title, then body).
#[must_use]
pub fn extract(branch: Option<&str>, title: Option<&str>, body: Option<&str>) -> Vec<Candidate> {
    let mut order = Vec::new();
    let mut seen = HashMap::new();
    for (text, source) in [
        (branch, KeySource::BranchName),
        (title, KeySource::Title),
        (body, KeySource::Body),
    ] {
        if let Some(text) = text {
            scan(text, source, &mut order, &mut seen);
        }
    }
    order
        .into_iter()
        .filter_map(|key| {
            seen.remove(&key).map(|s| Candidate {
                key,
                closing: s.closing,
                source: s.source,
            })
        })
        .collect()
}

/// A candidate that resolved to a live task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskKey {
    /// The task's id.
    pub task_id: Uuid,
    /// The canonical key (`T-205`), after alias and merge redirects.
    pub key: String,
    /// Merged over every candidate that ended at this task.
    pub closing: bool,
    /// The strongest source over those candidates.
    pub source: KeySource,
}

/// Resolves candidates through the graph as the system principal and keeps the live entities of
/// module `tasks`. Aliases (`ENG-123`) and merged keys end at the canonical task; deleted,
/// unknown and other modules' keys (`TH-1`, `SHA-256`) are dropped, and so are candidates that
/// are not valid reference syntax. Results are in order of first appearance, one per task.
///
/// The task's status is not read here: callers load it with the row lock they need anyway
/// (suggested tasks are linked but never moved).
///
/// # Errors
/// [`GraphError`] on a database failure.
pub async fn resolve_tasks(
    graph: &Graph,
    tx: &mut Tx,
    candidates: &[Candidate],
) -> Result<Vec<TaskKey>, GraphError> {
    let mut refs = Vec::new();
    let mut kept = Vec::new();
    for candidate in candidates {
        if let Ok(reference) = candidate.key.parse::<Ref>() {
            refs.push(reference);
            kept.push(candidate);
        }
    }
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let resolutions = graph.resolve(tx, &Principal::system(), &refs).await?;
    let mut out: Vec<TaskKey> = Vec::new();
    for (candidate, resolution) in kept.into_iter().zip(resolutions) {
        let live = matches!(
            resolution.state,
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
        );
        let (true, Some(id), Some(canonical), Some("tasks")) = (
            live,
            resolution.id,
            resolution.canonical_ref.as_ref(),
            resolution.module.as_deref(),
        ) else {
            continue;
        };
        if let Some(existing) = out.iter_mut().find(|t| t.task_id == id) {
            existing.closing |= candidate.closing;
            existing.source = existing.source.min(candidate.source);
        } else {
            out.push(TaskKey {
                task_id: id,
                key: canonical.to_string(),
                closing: candidate.closing,
                source: candidate.source,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(text: &str) -> Vec<(String, bool)> {
        extract(None, Some(text), None)
            .into_iter()
            .map(|c| (c.key, c.closing))
            .collect()
    }
    fn body(text: &str) -> Vec<(String, bool)> {
        extract(None, None, Some(text))
            .into_iter()
            .map(|c| (c.key, c.closing))
            .collect()
    }

    #[test]
    fn lists_after_one_magic_word_share_it() {
        assert_eq!(
            body("Fixes T-1, T-2 and T-3"),
            [
                ("T-1".into(), true),
                ("T-2".into(), true),
                ("T-3".into(), true)
            ]
        );
        assert_eq!(body("Part of T-9"), [("T-9".into(), false)]);
        assert_eq!(
            body("related to T-9, T-10"),
            [("T-9".into(), false), ("T-10".into(), false)]
        );
    }

    #[test]
    fn the_magic_word_must_be_on_the_same_line() {
        assert_eq!(body("Closes\nT-4"), [("T-4".into(), false)]);
        assert_eq!(
            body("Closes: [T-4](https://github.example/x)"),
            [("T-4".into(), true)]
        );
    }

    #[test]
    fn words_that_only_end_like_magic_words_do_not_count() {
        assert_eq!(body("prefix T-5"), [("T-5".into(), false)]);
        assert_eq!(title("Reference T-5 docs"), [("T-5".into(), true)]);
    }

    #[test]
    fn leading_zeros_and_zero_are_normalized_or_dropped() {
        assert_eq!(title("t-007"), [("T-7".into(), true)]);
        assert!(title("T-0").is_empty());
        assert!(title("T-12345678").is_empty());
    }

    #[test]
    fn at_most_fifty_distinct_candidates_in_order() {
        let text: String = (1..=60).map(|n| format!("T-{n} ")).collect();
        let found = extract(None, None, Some(&text));
        assert_eq!(found.len(), MAX_CANDIDATES);
        assert_eq!(found[0].key, "T-1");
        assert_eq!(found[49].key, "T-50");
    }
}
