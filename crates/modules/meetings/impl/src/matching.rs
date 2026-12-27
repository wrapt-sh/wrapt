//! Reprocessing matching (plan D13, ADR-0043 rule 1 with token Jaccard in place of embeddings):
//! items of a new run are matched one-to-one to the stored items by evidence time first, then by
//! text on the same owner side.

use std::collections::BTreeSet;

use unicode_normalization::UnicodeNormalization;

/// A time span in milliseconds from the transcript start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Start offset.
    pub start_ms: i64,
    /// End offset.
    pub end_ms: i64,
}

/// Which side owns an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerSide {
    /// A workspace person.
    Internal,
    /// Someone outside the company.
    External,
    /// Not known.
    Unknown,
}

/// What matching compares: the evidence spans, the text and the owner side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The evidence spans.
    pub spans: Vec<Span>,
    /// The item text.
    pub text: String,
    /// The owner side.
    pub side: OwnerSide,
}

/// How a pair was matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// Evidence spans overlap.
    Time,
    /// Token Jaccard on the same owner side.
    Text,
}

/// One matched pair, by index into the stored items and the new candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    /// Index of the stored item.
    pub existing: usize,
    /// Index of the new candidate.
    pub candidate: usize,
    /// How they matched.
    pub basis: Basis,
}

/// A span shorter than this is widened by the same amount on each side.
const WIDEN_UNDER_MS: i64 = 10_000;
/// The overlap needed, as a share of the shorter span.
const MIN_OVERLAP: f64 = 0.5;
/// The text similarity needed.
const MIN_JACCARD: f64 = 0.6;

fn widened(s: Span) -> Span {
    let s = Span {
        start_ms: s.start_ms,
        end_ms: s.end_ms.max(s.start_ms),
    };
    if s.end_ms - s.start_ms < WIDEN_UNDER_MS {
        Span {
            start_ms: s.start_ms - WIDEN_UNDER_MS,
            end_ms: s.end_ms + WIDEN_UNDER_MS,
        }
    } else {
        s
    }
}

/// The overlap of two spans as a share of the shorter one, after widening spans under ten
/// seconds by ten seconds each side.
#[must_use]
#[allow(clippy::cast_precision_loss)] // millisecond spans are far below 2^52
pub fn span_overlap_ratio(a: Span, b: Span) -> f64 {
    let (a, b) = (widened(a), widened(b));
    let overlap = (a.end_ms.min(b.end_ms) - a.start_ms.max(b.start_ms)).max(0);
    let shorter = (a.end_ms - a.start_ms).min(b.end_ms - b.start_ms);
    if shorter <= 0 {
        0.0
    } else {
        overlap as f64 / shorter as f64
    }
}

fn best_overlap(a: &Item, b: &Item) -> f64 {
    a.spans
        .iter()
        .flat_map(|x| b.spans.iter().map(|y| span_overlap_ratio(*x, *y)))
        .fold(0.0, f64::max)
}

fn tokens(text: &str) -> BTreeSet<String> {
    let folded: String = text
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    folded.split_whitespace().map(str::to_owned).collect()
}

/// Jaccard similarity of the normalised token sets; two texts without tokens do not match.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn jaccard(a: &str, b: &str) -> f64 {
    let (a, b) = (tokens(a), tokens(b));
    let union = a.union(&b).count();
    if union == 0 {
        0.0
    } else {
        a.intersection(&b).count() as f64 / union as f64
    }
}

/// Assigns pairs greedily, best score first, each index used once; ties go to the lower stored
/// then lower candidate index.
fn assign(
    mut scored: Vec<(f64, usize, usize)>,
    used_e: &mut BTreeSet<usize>,
    used_c: &mut BTreeSet<usize>,
    basis: Basis,
    out: &mut Vec<Match>,
) {
    scored.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
    for (_, e, c) in scored {
        if used_e.insert(e) {
            if used_c.insert(c) {
                out.push(Match {
                    existing: e,
                    candidate: c,
                    basis,
                });
            } else {
                used_e.remove(&e);
            }
        }
    }
}

/// Matches new `candidates` to `existing` items: first by evidence time (overlap of at least half
/// the shorter span, any owner side), then, among what is left, by token Jaccard of at least 0.6
/// on the same owner side. The result is one-to-one and sorted by stored index.
#[must_use]
pub fn match_items(existing: &[Item], candidates: &[Item]) -> Vec<Match> {
    let mut out = Vec::new();
    let (mut used_e, mut used_c) = (BTreeSet::new(), BTreeSet::new());

    let mut by_time = Vec::new();
    for (e, x) in existing.iter().enumerate() {
        for (c, y) in candidates.iter().enumerate() {
            let ratio = best_overlap(x, y);
            if ratio >= MIN_OVERLAP {
                by_time.push((ratio, e, c));
            }
        }
    }
    assign(by_time, &mut used_e, &mut used_c, Basis::Time, &mut out);

    let mut by_text = Vec::new();
    for (e, x) in existing
        .iter()
        .enumerate()
        .filter(|(e, _)| !used_e.contains(e))
    {
        for (c, y) in candidates
            .iter()
            .enumerate()
            .filter(|(c, _)| !used_c.contains(c))
        {
            if x.side == y.side {
                let score = jaccard(&x.text, &y.text);
                if score >= MIN_JACCARD {
                    by_text.push((score, e, c));
                }
            }
        }
    }
    assign(by_text, &mut used_e, &mut used_c, Basis::Text, &mut out);

    out.sort_by_key(|m| (m.existing, m.candidate));
    out
}
