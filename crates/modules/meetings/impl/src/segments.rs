//! Transcript segments: offsets relative to the first line, the content hash that decides
//! whether a note holds a new transcript version, and the search windows of ADR-0044 (plan D16).

use sha2::{Digest, Sha256};
use wrapt_core::time::Timestamp;

/// One transcript line as the source gives it, with absolute times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLine {
    /// When the line started.
    pub start: Timestamp,
    /// When the line ended.
    pub end: Timestamp,
    /// The speaker key the caller resolved (a name or label).
    pub speaker: String,
    /// The text.
    pub text: String,
}

/// A stored segment: offsets in milliseconds from the transcript start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Position in the transcript, from 0.
    pub seq: i64,
    /// Start offset.
    pub start_ms: i64,
    /// End offset, never before the start.
    pub end_ms: i64,
    /// The speaker key.
    pub speaker: String,
    /// The text, trimmed.
    pub text: String,
}

fn millis(ts: Timestamp) -> i64 {
    i64::try_from(ts.as_nanosecond().div_euclid(1_000_000)).unwrap_or(i64::MAX)
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sorts the lines by start, drops blank ones and numbers the rest, with offsets relative to the
/// earliest start. An end before its start is clamped to the start.
#[must_use]
pub fn relative_segments(lines: &[RawLine]) -> Vec<Segment> {
    let mut kept: Vec<&RawLine> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    kept.sort_by_key(|l| l.start);
    let Some(origin) = kept.first().map(|l| millis(l.start)) else {
        return Vec::new();
    };
    kept.iter()
        .zip(0_i64..)
        .map(|(l, seq)| {
            let start_ms = millis(l.start) - origin;
            Segment {
                seq,
                start_ms,
                end_ms: (millis(l.end) - origin).max(start_ms),
                speaker: l.speaker.clone(),
                text: l.text.trim().to_owned(),
            }
        })
        .collect()
}

/// A SHA-256 (hex) over the offsets, speaker keys and whitespace-collapsed text. It does not
/// depend on the absolute start, so a re-delivered note with the same content hashes the same.
#[must_use]
pub fn content_hash(segments: &[Segment]) -> String {
    let mut hasher = Sha256::new();
    for s in segments {
        for part in [
            s.start_ms.to_string(),
            s.end_ms.to_string(),
            s.speaker.clone(),
            collapse(&s.text),
        ] {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part.as_bytes());
        }
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The least a window is meant to span before it closes.
const TARGET_MS: i64 = 60_000;
/// The most a window may span.
const MAX_MS: i64 = 90_000;
/// The most words in a window.
const MAX_WORDS: usize = 250;
/// A pause longer than this starts a new window.
const PAUSE_MS: i64 = 20_000;

/// A search window over consecutive segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// First segment included.
    pub first_seq: i64,
    /// Last segment included.
    pub last_seq: i64,
    /// Start offset.
    pub start_ms: i64,
    /// End offset.
    pub end_ms: i64,
    /// `Speaker: text` lines.
    pub text: String,
    /// Words in the text.
    pub word_count: usize,
    /// The speaker with the most words.
    pub speaker: Option<String>,
}

fn words(s: &Segment) -> usize {
    s.text.split_whitespace().count()
}

/// Splits a segment of more than 250 words into pieces of at most 250, spreading its time
/// evenly by word count.
fn split_oversized(s: &Segment) -> Vec<Segment> {
    let all: Vec<&str> = s.text.split_whitespace().collect();
    if all.len() <= MAX_WORDS {
        return vec![s.clone()];
    }
    let total = i64::try_from(all.len()).unwrap_or(i64::MAX);
    let span = s.end_ms - s.start_ms;
    let mut at = 0_i64;
    all.chunks(MAX_WORDS)
        .map(|chunk| {
            let n = i64::try_from(chunk.len()).unwrap_or(i64::MAX);
            let start_ms = s.start_ms + span * at / total;
            at += n;
            let end_ms = s.start_ms + span * at / total;
            Segment {
                seq: s.seq,
                start_ms,
                end_ms,
                speaker: s.speaker.clone(),
                text: chunk.join(" "),
            }
        })
        .collect()
}

fn window_of(parts: &[Segment]) -> Window {
    let text = parts
        .iter()
        .map(|s| format!("{}: {}", s.speaker, collapse(&s.text)))
        .collect::<Vec<_>>()
        .join("\n");
    let mut per: Vec<(&str, usize)> = Vec::new();
    for s in parts {
        match per.iter_mut().find(|(who, _)| *who == s.speaker) {
            Some((_, n)) => *n += words(s),
            None => per.push((&s.speaker, words(s))),
        }
    }
    let speaker = per
        .iter()
        .fold(None::<&(&str, usize)>, |best, cur| match best {
            Some(b) if b.1 >= cur.1 => Some(b),
            _ => Some(cur),
        })
        .map(|(who, _)| (*who).to_owned());
    Window {
        first_seq: parts.first().map_or(0, |s| s.seq),
        last_seq: parts.last().map_or(0, |s| s.seq),
        start_ms: parts.first().map_or(0, |s| s.start_ms),
        end_ms: parts.last().map_or(0, |s| s.end_ms),
        text,
        word_count: parts.iter().map(words).sum(),
        speaker,
    }
}

/// Builds the `segment` search windows: consecutive segments merged until the window spans 60 s
/// (never more than 90 s or 250 words), never across a chapter start, a new window after a pause
/// over 20 s, and one segment of overlap when a window ends because it is full.
#[must_use]
pub fn search_windows(segments: &[Segment], chapter_starts_ms: &[i64]) -> Vec<Window> {
    let mut out = Vec::new();
    let mut current: Vec<Segment> = Vec::new();
    for original in segments {
        for s in split_oversized(original) {
            if let Some(last) = current.last() {
                let first = &current[0];
                let chapter_break = chapter_starts_ms
                    .iter()
                    .any(|c| *c > last.start_ms && *c <= s.start_ms);
                let pause = s.start_ms - last.end_ms > PAUSE_MS;
                let words_now: usize = current.iter().map(words).sum();
                let full = s.end_ms - first.start_ms > MAX_MS
                    || words_now + words(&s) > MAX_WORDS
                    || last.end_ms - first.start_ms >= TARGET_MS;
                if chapter_break || pause || full {
                    let carry = (!chapter_break && !pause && current.len() > 1)
                        .then(|| last.clone())
                        .filter(|c| {
                            s.end_ms - c.start_ms <= MAX_MS && words(c) + words(&s) <= MAX_WORDS
                        });
                    out.push(window_of(&current));
                    current = carry.into_iter().collect();
                }
            }
            current.push(s);
        }
    }
    if !current.is_empty() {
        out.push(window_of(&current));
    }
    out
}
