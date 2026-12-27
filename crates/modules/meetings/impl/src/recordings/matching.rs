//! Matching a recording to a meeting (plan D3, ADR-0046 K2): the same conference key and an
//! interval that overlaps. The meeting's interval is widened by five minutes on each side (people
//! join early and leave late) and the overlap must be positive; the largest overlap wins, and an
//! equal runner-up is ambiguous.

use uuid::Uuid;
use wrapt_core::Timestamp;

/// How far a meeting's interval is widened on each side, in seconds.
const PAD_SECONDS: i64 = 5 * 60;
/// The length assumed for a meeting that has a start and no end, in seconds.
const DEFAULT_SECONDS: i64 = 60 * 60;

/// A live meeting of the recording's conference key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub id: Uuid,
    pub start: i64,
    pub end: i64,
}

/// The meeting's interval in seconds: the actual times when both are known, else the scheduled
/// ones; `None` when it has no start at all.
pub(crate) fn interval(
    actual: (Option<Timestamp>, Option<Timestamp>),
    scheduled: (Option<Timestamp>, Option<Timestamp>),
) -> Option<(i64, i64)> {
    let secs = |t: Timestamp| t.as_jiff().as_second();
    if let (Some(s), Some(e)) = actual {
        return Some((secs(s), secs(e)));
    }
    let start = scheduled.0.or(actual.0)?;
    let end = scheduled.1.map_or(secs(start) + DEFAULT_SECONDS, secs);
    Some((secs(start), end))
}

/// The outcome of a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Matched {
    /// Exactly one best meeting.
    One(Uuid),
    /// Two meetings overlap equally.
    Ambiguous,
    /// No meeting overlaps.
    None,
}

/// Chooses among `candidates` for a recording from `start` to `end` (seconds).
pub(crate) fn choose(start: i64, end: i64, candidates: &[Candidate]) -> Matched {
    let mut best: Option<(i64, Uuid)> = None;
    let mut tied = false;
    for c in candidates {
        let overlap = end.min(c.end + PAD_SECONDS) - start.max(c.start - PAD_SECONDS);
        if overlap <= 0 {
            continue;
        }
        match best {
            Some((b, _)) if overlap < b => {}
            Some((b, _)) if overlap == b => tied = true,
            _ => {
                best = Some((overlap, c.id));
                tied = false;
            }
        }
    }
    match best {
        None => Matched::None,
        Some(_) if tied => Matched::Ambiguous,
        Some((_, id)) => Matched::One(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(n: u128, start: i64, end: i64) -> Candidate {
        Candidate {
            id: Uuid::from_u128(n),
            start,
            end,
        }
    }

    #[test]
    fn zero_overlap_is_no_match_and_padding_counts() {
        let a = c(1, 1000, 2000);
        assert_eq!(choose(2400, 3000, &[a]), Matched::None, "beyond the pad");
        assert_eq!(choose(2000 + 299, 3000, &[a]), Matched::One(a.id));
        assert_eq!(choose(2300, 3000, &[a]), Matched::None, "touching only");
    }

    #[test]
    fn largest_wins_and_equal_is_ambiguous() {
        let a = c(1, 0, 1800);
        let b = c(2, 1800, 3600);
        assert_eq!(choose(1500, 3300, &[a, b]), Matched::One(b.id));
        assert_eq!(choose(1500, 2100, &[a, b]), Matched::Ambiguous);
    }
}
