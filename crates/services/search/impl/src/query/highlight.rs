//! Highlight markers to UTF-16 ranges, and the bounded snippet (plan D11).
//!
//! `ts_headline` is told to wrap matches in U+E000 and U+E001 (private-use characters the
//! indexer strips from stored text). Here they are removed and turned into `[start, end)`
//! offsets in UTF-16 code units, which is what the SPA indexes.

/// Opens a highlighted range in `ts_headline`'s output.
pub(crate) const START: char = '\u{e000}';
/// Closes a highlighted range.
pub(crate) const STOP: char = '\u{e001}';
/// Longest snippet, in characters.
pub(crate) const SNIPPET_MAX_CHARS: usize = 400;

/// `text` without the markers, and the marked ranges as `[start, end)` in UTF-16 code units of
/// the clean text. Empty ranges are dropped; an unclosed range ends at the end of the text; a
/// stray closing marker is ignored.
pub(crate) fn split_markers(text: &str) -> (String, Vec<[u32; 2]>) {
    let mut clean = String::with_capacity(text.len());
    let mut ranges = Vec::new();
    let mut offset: u32 = 0;
    let mut open: Option<u32> = None;
    for c in text.chars() {
        match c {
            START => {
                open.get_or_insert(offset);
            }
            STOP => {
                if let Some(start) = open.take()
                    && offset > start
                {
                    ranges.push([start, offset]);
                }
            }
            _ => {
                clean.push(c);
                offset = offset.saturating_add(u32::try_from(c.len_utf16()).unwrap_or(2));
            }
        }
    }
    if let Some(start) = open
        && offset > start
    {
        ranges.push([start, offset]);
    }
    (clean, ranges)
}

/// The UTF-16 length of `text`.
pub(crate) fn utf16_len(text: &str) -> u32 {
    text.chars()
        .map(|c| u32::try_from(c.len_utf16()).unwrap_or(2))
        .fold(0, u32::saturating_add)
}

/// Cuts `text` to at most `max_chars` characters at a character boundary and clips `ranges` to
/// what is kept; ranges that become empty are dropped.
pub(crate) fn cut(
    text: String,
    ranges: Vec<[u32; 2]>,
    max_chars: usize,
) -> (String, Vec<[u32; 2]>) {
    let Some((index, _)) = text.char_indices().nth(max_chars) else {
        return (text, ranges);
    };
    let kept = text[..index].to_owned();
    let limit = utf16_len(&kept);
    let ranges = ranges
        .into_iter()
        .filter_map(|[start, end]| {
            let end = end.min(limit);
            (start < end).then_some([start, end])
        })
        .collect();
    (kept, ranges)
}

/// A marked snippet turned into the final text and ranges, at most [`SNIPPET_MAX_CHARS`].
pub(crate) fn snippet(marked: &str) -> (String, Vec<[u32; 2]>) {
    let (clean, ranges) = split_markers(marked);
    cut(clean, ranges, SNIPPET_MAX_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(parts: &[&str]) -> String {
        // alternating plain and highlighted text
        let mut out = String::new();
        for (i, p) in parts.iter().enumerate() {
            if i % 2 == 1 {
                out.push(START);
                out.push_str(p);
                out.push(STOP);
            } else {
                out.push_str(p);
            }
        }
        out
    }

    #[test]
    fn ascii_ranges_are_character_offsets() {
        let (clean, ranges) = split_markers(&mark(&["the ", "Northwind", " pilot"]));
        assert_eq!(clean, "the Northwind pilot");
        assert_eq!(ranges, vec![[4, 13]]);
    }

    #[test]
    fn accents_are_one_unit_each() {
        let (clean, ranges) = split_markers(&mark(&["Un ", "café", " à Münich ", "Zoë", ""]));
        assert_eq!(clean, "Un café à Münich Zoë");
        assert_eq!(ranges, vec![[3, 7], [17, 20]]);
    }

    #[test]
    fn emoji_are_two_units() {
        // "🎉 " is 3 units; the highlighted "🚀x" is 3 units
        let (clean, ranges) = split_markers(&mark(&["🎉 ", "🚀x", " end"]));
        assert_eq!(clean, "🎉 🚀x end");
        assert_eq!(ranges, vec![[3, 6]]);
    }

    #[test]
    fn cjk_is_one_unit_per_character() {
        let (clean, ranges) = split_markers(&mark(&["日本語の", "テスト", "です"]));
        assert_eq!(clean, "日本語のテストです");
        assert_eq!(ranges, vec![[4, 7]]);
    }

    #[test]
    fn empty_unclosed_and_stray_markers() {
        let text = format!("a{START}{STOP}b{STOP}c{START}d");
        let (clean, ranges) = split_markers(&text);
        assert_eq!(clean, "abcd");
        assert_eq!(ranges, vec![[3, 4]]);
        assert_eq!(split_markers(""), (String::new(), vec![]));
    }

    #[test]
    fn a_short_snippet_is_unchanged() {
        let (text, ranges) = snippet(&mark(&["a ", "b"]));
        assert_eq!((text.as_str(), ranges), ("a b", vec![[2, 3]]));
    }

    #[test]
    fn a_long_snippet_is_cut_at_a_character_boundary_and_ranges_are_clipped() {
        let body = format!("{}{}", "é".repeat(395), "🚀".repeat(10));
        let marked = format!(
            "{}{START}{}{STOP}",
            "é".repeat(390),
            "é".repeat(5) + &"🚀".repeat(10)
        );
        let (text, ranges) = snippet(&marked);
        assert_eq!(text.chars().count(), 400);
        assert!(body.starts_with(&"é".repeat(395)));
        // 400 characters: 395 é (395 units) + 5 emoji (10 units) = 405 units kept
        assert_eq!(ranges, vec![[390, 405]]);
    }

    #[test]
    fn ranges_beyond_the_cut_disappear() {
        let marked = format!("{}{START}tail{STOP}", "x".repeat(450));
        let (text, ranges) = snippet(&marked);
        assert_eq!(text.chars().count(), 400);
        assert!(ranges.is_empty());
    }

    #[test]
    fn a_range_ending_exactly_at_the_cut_is_kept_whole() {
        let marked = format!("{START}{}{STOP}{}", "y".repeat(400), "z".repeat(50));
        let (_, ranges) = snippet(&marked);
        assert_eq!(ranges, vec![[0, 400]]);
    }
}
