//! Extraction of references from Markdown text (plan KR4 D10).

use std::collections::HashSet;
use std::ops::Range;

use super::{Prefix, Ref, TextRef};

/// A reference found in text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// The reference.
    pub reference: Ref,
    /// The label of an explicit `[[ref|label]]`.
    pub label: Option<String>,
    /// `true` for `[[...]]`, `false` for a bare token.
    pub explicit: bool,
    /// Byte range of the source text.
    pub span: Range<usize>,
}

/// Longest stretch searched for the end of an explicit `[[...]]` (a ref, a 200-character label and
/// padding). Keeps the scan linear on adversarial input.
const MAX_EXPLICIT_BYTES: usize = 4096;
/// Longest stretch searched for the `)` that closes a link destination.
const MAX_DESTINATION_BYTES: usize = 4096;

/// Finds the references in `text`, left to right, following the rules of plan KR4 D10:
///
/// 1. fenced code blocks and inline code spans are skipped;
/// 2. autolinks, bare URLs and link destinations are skipped;
/// 3. `[[...]]` whose inside parses as a [`TextRef`] is an explicit reference;
/// 4. a bare token is a canonical upper-case key reference of a prefix for which `autodetect`
///    is true, with a start and an end check, and no fallback to a shorter candidate.
///
/// Never panics. Spans are byte ranges of `text`; they are ordered and do not overlap.
#[must_use]
pub fn extract(text: &str, autodetect: impl Fn(Prefix) -> bool) -> Vec<Extracted> {
    Scanner {
        text,
        bytes: text.as_bytes(),
        autodetect,
        out: Vec::new(),
        unclosable_runs: HashSet::new(),
    }
    .run()
}

struct Scanner<'a, F> {
    text: &'a str,
    bytes: &'a [u8],
    autodetect: F,
    out: Vec<Extracted>,
    /// Backtick run lengths known to have no closing run later in the text.
    unclosable_runs: HashSet<usize>,
}

impl<F: Fn(Prefix) -> bool> Scanner<'_, F> {
    fn run(mut self) -> Vec<Extracted> {
        let mut i = 0;
        while i < self.bytes.len() {
            i = self.step(i);
        }
        self.out
    }

    /// Handles the text at `i` (a char boundary) and returns the next position to scan.
    fn step(&mut self, i: usize) -> usize {
        if (i == 0 || self.bytes[i - 1] == b'\n')
            && let Some(next) = self.fence(i)
        {
            return next;
        }
        let b = self.bytes[i];
        match b {
            // CommonMark: a backslash before any ASCII punctuation escapes that character
            b'\\' if self.bytes.get(i + 1).is_some_and(u8::is_ascii_punctuation) => i + 2,
            b'`' => self.code_span(i),
            b'<' => self.autolink(i).unwrap_or(i + 1),
            b'[' if self.bytes[i + 1..].starts_with(b"[") => self.explicit(i).unwrap_or(i + 1),
            b']' if self.bytes[i + 1..].starts_with(b"(") => {
                self.destination(i + 1).unwrap_or(i + 1)
            }
            _ => {
                if b.is_ascii_alphabetic() {
                    if self.word_start(i)
                        && let Some(next) = self.bare_url(i)
                    {
                        return next;
                    }
                    if b.is_ascii_uppercase()
                        && let Some(next) = self.bare_token(i)
                    {
                        return next;
                    }
                }
                i + self.char_len(i)
            }
        }
    }

    fn char_len(&self, i: usize) -> usize {
        self.text[i..].chars().next().map_or(1, char::len_utf8)
    }

    fn prev_char(&self, i: usize) -> Option<char> {
        self.text[..i].chars().next_back()
    }

    /// Rule 1: a fenced code block opening at the line start `i`. Returns the position of the
    /// line after the closing fence (or the end of the text).
    fn fence(&self, i: usize) -> Option<usize> {
        let (ch, len) = self.fence_line(i)?;
        // the opening line is skipped whole
        let mut line = self.next_line(i);
        while line < self.bytes.len() {
            if let Some((c, n)) = self.fence_line(line)
                && c == ch
                && n >= len
                && self.only_blanks_after_fence(line)
            {
                return Some(self.next_line(line));
            }
            line = self.next_line(line);
        }
        Some(self.bytes.len())
    }

    /// The fence character and run length of the line at `i`, if it starts with at most three
    /// spaces and a run of three or more backticks or tildes.
    fn fence_line(&self, i: usize) -> Option<(u8, usize)> {
        let rest = &self.bytes[i..];
        let indent = rest.iter().take_while(|b| **b == b' ').count();
        if indent > 3 {
            return None;
        }
        let ch = *rest.get(indent).filter(|b| matches!(**b, b'`' | b'~'))?;
        let run = rest[indent..].iter().take_while(|b| **b == ch).count();
        (run >= 3).then_some((ch, run))
    }

    /// A closing fence has only spaces or tabs after the fence characters.
    fn only_blanks_after_fence(&self, line: usize) -> bool {
        let rest = &self.bytes[line..];
        let indent = rest.iter().take_while(|b| **b == b' ').count();
        let ch = rest[indent];
        rest[indent..]
            .iter()
            .skip_while(|b| **b == ch)
            .take_while(|b| **b != b'\n')
            .all(|b| matches!(*b, b' ' | b'\t' | b'\r'))
    }

    /// The start of the line after the one containing `i`, or the end of the text.
    fn next_line(&self, i: usize) -> usize {
        self.bytes[i..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(self.bytes.len(), |p| i + p + 1)
    }

    /// Rule 1: an inline code span opening at the backtick run starting at `i`. An unclosed run is
    /// literal.
    fn code_span(&mut self, i: usize) -> usize {
        let n = self.bytes[i..].iter().take_while(|b| **b == b'`').count();
        let after = i + n;
        if self.unclosable_runs.contains(&n) {
            return after;
        }
        let mut j = after;
        while j < self.bytes.len() {
            if self.bytes[j] == b'`' {
                let m = self.bytes[j..].iter().take_while(|b| **b == b'`').count();
                if m == n {
                    return j + m;
                }
                j += m;
            } else {
                j += 1;
            }
        }
        self.unclosable_runs.insert(n);
        after
    }

    /// Rule 2: `<scheme:...>` with no whitespace inside.
    fn autolink(&self, i: usize) -> Option<usize> {
        let rest = &self.bytes[i + 1..];
        if !rest.first()?.is_ascii_alphabetic() {
            return None;
        }
        let scheme = rest
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(**b, b'+' | b'.' | b'-'))
            .count();
        if !(2..=32).contains(&scheme) || rest.get(scheme) != Some(&b':') {
            return None;
        }
        let body = &rest[scheme + 1..];
        let end = body
            .iter()
            .position(|b| matches!(*b, b'>' | b'<' | b' ' | b'\t' | b'\n' | b'\r'))?;
        (body[end] == b'>').then_some(i + 1 + scheme + 1 + end + 1)
    }

    /// The start of a word for URL detection: not preceded by a scheme character.
    fn word_start(&self, i: usize) -> bool {
        i == 0
            || !(self.bytes[i - 1].is_ascii_alphanumeric()
                || matches!(self.bytes[i - 1], b'+' | b'.' | b'-'))
    }

    /// Rule 2: `scheme://` or `www.` up to the next whitespace.
    fn bare_url(&self, i: usize) -> Option<usize> {
        let rest = &self.bytes[i..];
        let scheme = rest
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(**b, b'+' | b'.' | b'-'))
            .count();
        let is_scheme = rest[scheme..].starts_with(b"://");
        let is_www = rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(b"www.");
        if !(is_scheme || is_www) {
            return None;
        }
        let end = self.text[i..]
            .find(char::is_whitespace)
            .map_or(self.bytes.len(), |p| i + p);
        Some(end)
    }

    /// Rule 2: a link or image destination; `open` is the position of `(`. Returns the position
    /// after the matching `)`.
    fn destination(&self, open: usize) -> Option<usize> {
        let limit = (open + MAX_DESTINATION_BYTES).min(self.bytes.len());
        let mut depth = 0usize;
        for j in open..limit {
            match self.bytes[j] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Rule 3: `[[...]]` at `i`. On success records the reference and returns the position after
    /// it; otherwise the text is plain.
    fn explicit(&mut self, i: usize) -> Option<usize> {
        let limit = (i + MAX_EXPLICIT_BYTES).min(self.bytes.len());
        let window = &self.bytes[i + 2..limit];
        let line_end = window
            .iter()
            .position(|b| matches!(*b, b'\n' | b'\r'))
            .unwrap_or(window.len());
        let line = &window[..line_end];
        let first = line.windows(2).position(|w| w == b"]]")?;
        // a label may end with `]`: prefer closing at the last two brackets of the run
        let run_end = first + line[first..].iter().take_while(|b| **b == b']').count();
        let mut candidates = vec![run_end - 2];
        if first != run_end - 2 {
            candidates.push(first);
        }
        for close in candidates {
            let end = i + 2 + close + 2;
            if let Ok(t) = self.text[i..end].parse::<TextRef>() {
                self.out.push(Extracted {
                    reference: t.reference,
                    label: t.label,
                    explicit: true,
                    span: i..end,
                });
                return Some(end);
            }
        }
        None
    }

    /// Rule 4: a bare token starting at the upper-case letter at `i`.
    fn bare_token(&mut self, i: usize) -> Option<usize> {
        if let Some(c) = self.prev_char(i)
            && (c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '.' | '@' | '#' | ':' | '['))
        {
            return None;
        }
        let end = self.candidate_end(i)?;
        if !self.end_ok(end) {
            return None;
        }
        let Ok(Ref::Key(key)) = self.text[i..end].parse::<Ref>() else {
            return None;
        };
        if !(self.autodetect)(key.key.prefix()) {
            return None;
        }
        self.out.push(Extracted {
            reference: Ref::Key(key),
            label: None,
            explicit: false,
            span: i..end,
        });
        Some(end)
    }

    /// The end of the longest candidate `[A-Z]{1,4}-[0-9]+ [/kind-N] [anchor]` at `i`.
    fn candidate_end(&self, i: usize) -> Option<usize> {
        let b = self.bytes;
        let letters = b[i..].iter().take_while(|c| c.is_ascii_uppercase()).count();
        if !(1..=4).contains(&letters) || b.get(i + letters) != Some(&b'-') {
            return None;
        }
        let mut end = digits_end(b, i + letters + 1)?;
        if let Some(e) = self.child_end(end) {
            end = e;
        }
        if let Some(e) = self.anchor_end(end) {
            end = e;
        }
        Some(end)
    }

    /// `/[A-Za-z][A-Za-z0-9]*-[0-9]+` at `at`.
    fn child_end(&self, at: usize) -> Option<usize> {
        let b = self.bytes;
        if b.get(at) != Some(&b'/') || !b.get(at + 1)?.is_ascii_alphabetic() {
            return None;
        }
        let kind = b[at + 1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric())
            .count();
        let dash = at + 1 + kind;
        if b.get(dash) != Some(&b'-') {
            return None;
        }
        digits_end(b, dash + 1)
    }

    /// `@[0-9]+[sS]`, `@[0-9]+(:[0-9]+){1,2}` or `#[A-Za-z0-9_-]+` at `at`.
    fn anchor_end(&self, at: usize) -> Option<usize> {
        let b = self.bytes;
        match b.get(at)? {
            b'@' => {
                let mut end = digits_end(b, at + 1)?;
                if matches!(b.get(end), Some(b's' | b'S')) {
                    return Some(end + 1);
                }
                let mut groups = 0;
                while groups < 2 && b.get(end) == Some(&b':') {
                    let Some(e) = digits_end(b, end + 1) else {
                        break;
                    };
                    end = e;
                    groups += 1;
                }
                (groups >= 1).then_some(end)
            }
            b'#' => {
                let n = b[at + 1..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(**c, b'_' | b'-'))
                    .count();
                (n >= 1).then_some(at + 1 + n)
            }
            _ => None,
        }
    }

    /// The end check: end of text, or a character that is not alphanumeric, `_`, `-`, `/`, `@` or
    /// `#`; and after a `.` or `:` not an alphanumeric.
    fn end_ok(&self, end: usize) -> bool {
        let mut chars = self.text[end..].chars();
        match chars.next() {
            None => true,
            Some(c) if c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '@' | '#') => false,
            Some('.' | ':') => !chars.next().is_some_and(char::is_alphanumeric),
            Some(_) => true,
        }
    }
}

/// The end of the ASCII digits starting at `at`, or `None` when there are none.
fn digits_end(b: &[u8], at: usize) -> Option<usize> {
    let n = b
        .get(at..)?
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count();
    (n >= 1).then_some(at + n)
}

/// The canonical `[[ref]]` / `[[ref|label]]` text.
#[must_use]
pub fn render(r: &TextRef) -> String {
    r.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::testgen::{arb_key_ref, arb_plain_text_ref, arb_text_ref};
    use proptest::prelude::*;
    use rstest::rstest;

    fn auto_tmnl(p: Prefix) -> bool {
        matches!(p.as_str(), "T" | "M" | "N" | "L")
    }

    fn none(_: Prefix) -> bool {
        false
    }

    fn sources(text: &str, auto: impl Fn(Prefix) -> bool) -> Vec<&str> {
        extract(text, auto)
            .into_iter()
            .map(|e| &text[e.span])
            .collect()
    }

    #[rstest]
    #[case("[[T-205]]", "T-205", None)]
    #[case("[[t-205]]", "T-205", None)]
    #[case("[[T-205|the PR comment task]]", "T-205", Some("the PR comment task"))]
    #[case("[[L-3/run-42]]", "L-3/run-42", None)]
    #[case("[[M-41@01:40]]", "M-41@01:40", None)]
    #[case("[[N-4#b7f3]]", "N-4#b7f3", None)]
    #[case("[[stripe:acme:cus_123]]", "stripe:acme:cus_123", None)]
    #[case("[[T-1|a|b]]", "T-1", Some("a|b"))]
    #[case("[[T-1|x]]]", "T-1", Some("x]"))]
    #[case("[[[T-1]]]", "T-1", None)]
    #[case("[[[[T-1]]", "T-1", None)]
    // an escaped backslash does not escape the brackets (CommonMark)
    #[case("\\\\[[T-1]]", "T-1", None)]
    #[case("\\\\\\\\[[T-1]]", "T-1", None)]
    #[case("[[QQ-9]]", "QQ-9", None)]
    fn explicit_refs(#[case] text: &str, #[case] reference: &str, #[case] label: Option<&str>) {
        let found = extract(text, none);
        assert_eq!(found.len(), 1, "{text:?}: {found:?}");
        let e = &found[0];
        assert_eq!(e.reference.to_string(), reference);
        assert_eq!(e.label.as_deref(), label);
        assert!(e.explicit);
        assert!(text[e.span.clone()].starts_with("[["));
    }

    // a backslash before any ASCII punctuation escapes it (CommonMark): no code span, autolink
    // or link destination opens, so the bare key is found
    #[rstest]
    #[case("\\`T-5\\`")]
    #[case("\\<ab:(T-5)>")]
    #[case("\\](T-5)")]
    #[case("a\\\\T-5")]
    fn an_escaped_punctuation_character_opens_nothing(#[case] text: &str) {
        assert_eq!(sources(text, auto_tmnl), vec!["T-5"], "{text:?}");
    }

    #[test]
    fn the_unescaped_forms_still_open_their_construct() {
        for text in ["`T-5`", "<ab:(T-5)>", "[x](T-5)"] {
            assert_eq!(sources(text, auto_tmnl), Vec::<&str>::new(), "{text:?}");
        }
        // a `:` before a key blocks a bare start, escaped or not
        assert_eq!(sources("\\<ab:T-5>", auto_tmnl), Vec::<&str>::new());
    }

    #[rstest]
    #[case("[[ T-1 ]]")]
    #[case("[[T-0]]")]
    #[case("\\[[T-1]]")]
    #[case("\\\\\\[[T-1]]")]
    #[case("[[T-1")]
    #[case("[[T-1\n]]")]
    #[case("[[T-1|a\nb]]")]
    #[case("[[nope]]")]
    #[case("[[T-1 |x]]")]
    #[case("[[T-1|]]")]
    #[case("[[]]")]
    #[case("`[[T-1]]`")]
    fn explicit_misses(#[case] text: &str) {
        assert_eq!(extract(text, none), vec![], "{text:?}");
    }

    #[rstest]
    #[case("T-205", &["T-205"])]
    #[case("see T-205 now", &["T-205"])]
    #[case("T-205.", &["T-205"])]
    #[case("(T-205)", &["T-205"])]
    #[case("T-205,", &["T-205"])]
    #[case("T-205:", &["T-205"])]
    #[case("T-205;", &["T-205"])]
    #[case("T-205\nT-206", &["T-205", "T-206"])]
    #[case("M-41@01:40.", &["M-41@01:40"])]
    #[case("M-41@100s", &["M-41@100s"])]
    #[case("M-41@100S", &["M-41@100S"])]
    #[case("M-41@1:02:03", &["M-41@1:02:03"])]
    #[case("M-41@01:40:", &["M-41@01:40"])]
    #[case("N-4#b7f3,", &["N-4#b7f3"])]
    #[case("L-3/run-42.", &["L-3/run-42"])]
    #[case("L-3/Run-42@00:05", &["L-3/Run-42@00:05"])]
    #[case("**T-5**", &["T-5"])]
    #[case("\"T-5\"", &["T-5"])]
    #[case("`T-5", &["T-5"])]
    #[case("é T-5", &["T-5"])]
    #[case("+T-5", &["T-5"])]
    #[case("T-1, M-2 and N-3.", &["T-1", "M-2", "N-3"])]
    #[case("[see T-5](https://x.example)", &["T-5"])]
    #[case("[a](https://x.example/T-6) T-7", &["T-7"])]
    #[case("[[T-1]] T-2 [[T-3|x]]", &["[[T-1]]", "T-2", "[[T-3|x]]"])]
    fn bare_refs_found(#[case] text: &str, #[case] expected: &[&str]) {
        assert_eq!(sources(text, auto_tmnl), expected, "{text:?}");
    }

    #[rstest]
    #[case("P-1")]
    #[case("[T-5]")]
    #[case("t-205")]
    #[case("T-5.1")]
    #[case("T-5:x")]
    #[case("AT-5")]
    #[case("x-T-5")]
    #[case("/T-5")]
    #[case(".T-5")]
    #[case("@T-5")]
    #[case("#T-5")]
    #[case(":T-5")]
    #[case("_T-5")]
    #[case("-T-5")]
    #[case("1T-5")]
    #[case("éT-5")]
    #[case("T-5x")]
    #[case("T-5_")]
    #[case("T-5-")]
    #[case("T-5@noon")]
    #[case("T-5/")]
    #[case("T-5/run-")]
    #[case("T-5/run")]
    #[case("T-5/1-2")]
    #[case("T-5@")]
    #[case("T-5#")]
    #[case("M-41@01:40x")]
    #[case("M-41@01:61")]
    #[case("M-41@01:40:50:60")]
    #[case("M-41@1:5")]
    #[case("N-4#b7f3é")]
    #[case("T-0")]
    #[case("T-0123")]
    #[case("T-1234567890123")]
    #[case("ABCDE-5")]
    #[case("TOOLONG-5")]
    #[case("T-")]
    #[case("stripe:acme:cus_123")]
    fn bare_misses(#[case] text: &str) {
        assert_eq!(sources(text, auto_tmnl), Vec::<&str>::new(), "{text:?}");
    }

    #[test]
    fn no_fallback_to_a_shorter_candidate() {
        // the candidate is `M-41@01:61`; it does not parse, and `M-41` alone is not taken
        assert_eq!(sources("M-41@01:61", auto_tmnl), Vec::<&str>::new());
        // a fragment over 64 characters does not fall back to `N-4`
        let long = format!("N-4#{}", "a".repeat(65));
        assert_eq!(sources(&long, auto_tmnl), Vec::<&str>::new());
        let ok = format!("N-4#{}", "a".repeat(64));
        assert_eq!(sources(&ok, auto_tmnl), vec![ok.as_str()]);
    }

    #[rstest]
    #[case("`T-5`")]
    #[case("a `T-5` b")]
    #[case("``a `T-5` b``")]
    #[case("```\nT-5\n```")]
    #[case("~~~\nT-5\n~~~")]
    #[case("```\nT-5\n`````")]
    #[case("~~~~\nT-5\n~~~~~~")]
    #[case("```\nT-5")]
    #[case("```rust\nT-5\n```\n")]
    #[case("  ```\nT-5\n  ```")]
    #[case("   ~~~\nT-5\n~~~")]
    #[case("text\n```\nT-5\n```")]
    #[case("```\nT-5\n``` trailing text keeps the fence open? no, it does not close\nT-6")]
    #[case("<https://x.example/T-5>")]
    #[case("<mailto:T-5@x.example>")]
    #[case("https://x.example/T-5")]
    #[case("HTTPS://x.example/T-5")]
    #[case("see https://x.example/a?b=T-5&c=1 now")]
    #[case("www.x.example/T-5")]
    #[case("[text](https://x.example/T-5)")]
    #[case("![T-5](https://x.example/T-5)")]
    #[case("[text](https://x.example/a_(T-5)_b)")]
    #[case("[text](/relative/T-5 \"title T-6\")")]
    fn skipped_regions(#[case] text: &str) {
        assert_eq!(sources(text, auto_tmnl), Vec::<&str>::new(), "{text:?}");
    }

    #[rstest]
    #[case("```\nT-5\n```\nT-6", "T-6")]
    #[case("~~~\nT-5\n~~~\n\nT-6 x", "T-6")]
    #[case("```\nT-5\n````\nT-6", "T-6")]
    #[case("`a` T-6", "T-6")]
    #[case("`` ` `` T-6", "T-6")]
    #[case("`a``b` T-6", "T-6")]
    #[case("    ```\nT-6", "T-6")]
    #[case("a ```\nT-6", "T-6")]
    #[case("```\nT-5\n~~~\nT-5\n```\nT-6", "T-6")]
    #[case("~~~\nT-5\n```\nT-5\n~~~\nT-6", "T-6")]
    #[case("<not an autolink> T-6", "T-6")]
    #[case("<a b:c> T-6", "T-6")]
    #[case("[x](unclosed T-6", "T-6")]
    #[case("a/b T-6", "T-6")]
    #[case("http:/x T-6", "T-6")]
    #[case("wwwx.example T-6", "T-6")]
    fn resumes_after_skipped_regions(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(sources(text, auto_tmnl), vec![expected], "{text:?}");
    }

    #[test]
    fn spans_are_byte_ranges_of_the_source() {
        let text = "é T-5, ü [[M-1|ö]] and L-3/run-42.";
        let found = extract(text, auto_tmnl);
        let spans: Vec<_> = found.iter().map(|e| e.span.clone()).collect();
        assert_eq!(spans, vec![3..6, 11..21, 26..36]);
        assert_eq!(&text[spans[0].clone()], "T-5");
        assert_eq!(&text[spans[1].clone()], "[[M-1|ö]]");
        assert_eq!(&text[spans[2].clone()], "L-3/run-42");
        assert!(!found[0].explicit && found[1].explicit && !found[2].explicit);
        assert_eq!(found[1].label.as_deref(), Some("ö"));
        assert_eq!(found[2].reference.to_string(), "L-3/run-42");
    }

    #[test]
    fn autodetect_decides_per_prefix() {
        assert_eq!(sources("T-1 P-2", |p| p.as_str() == "P"), vec!["P-2"]);
        assert_eq!(sources("T-1 P-2", none), Vec::<&str>::new());
        assert_eq!(sources("T-1 P-2", |_| true), vec!["T-1", "P-2"]);
    }

    #[test]
    fn explicit_refs_ignore_autodetect() {
        assert_eq!(sources("[[P-2]]", none), vec!["[[P-2]]"]);
    }

    #[test]
    fn render_is_the_canonical_text_ref() {
        let t: TextRef = "[[t-205|x]]".parse().unwrap();
        assert_eq!(render(&t), "[[T-205|x]]");
        let t: TextRef = "[[M-41@100s]]".parse().unwrap();
        assert_eq!(render(&t), "[[M-41@01:40]]");
    }

    #[test]
    fn pathological_inputs_stay_fast_and_do_not_panic() {
        for text in [
            "`".repeat(50_000),
            "[[".repeat(50_000),
            "](".repeat(50_000),
            "<a:".repeat(50_000),
            "T-1".repeat(50_000),
            "`a``b```c".repeat(10_000),
        ] {
            let _ = extract(&text, |_| true);
        }
    }

    fn any_prefix_set() -> impl Strategy<Value = Vec<String>> {
        proptest::collection::vec("[A-Z]{1,4}", 0..4)
    }

    proptest! {
        #[test]
        fn never_panics(text in "\\PC{0,200}", set in any_prefix_set()) {
            let found = extract(&text, |p| set.iter().any(|s| s == p.as_str()));
            for e in found {
                prop_assert!(text.get(e.span).is_some());
            }
        }

        #[test]
        fn never_panics_on_markdownish_input(
            text in "[A-Za-z0-9 \\n`~<>\\[\\]()|@#/:.,_*!\\\\-]{0,120}",
            all in any::<bool>(),
        ) {
            let found = extract(&text, |_| all);
            let mut last = 0;
            for e in found {
                prop_assert!(e.span.start >= last, "spans are ordered and disjoint");
                prop_assert!(text.get(e.span.clone()).is_some());
                last = e.span.end;
            }
        }

        #[test]
        fn render_then_extract_is_identity(t in arb_text_ref(), all in any::<bool>()) {
            let found = extract(&render(&t), |_| all);
            prop_assert_eq!(found.len(), 1);
            prop_assert_eq!(&found[0].reference, &t.reference);
            prop_assert_eq!(&found[0].label, &t.label);
            prop_assert!(found[0].explicit);
        }

        #[test]
        fn canonical_bare_key_is_found(k in arb_key_ref()) {
            let r = Ref::Key(k);
            let s = r.to_string();
            let prefix = match &r { Ref::Key(k) => k.key.prefix(), Ref::External(_) => unreachable!() };
            let auto = move |p: Prefix| p == prefix;
            for text in [
                s.clone(),
                format!(" {s} "),
                format!("see {s} now"),
                format!("{s}."),
                format!("{s},"),
                format!("({s})"),
                format!("{s} and more."),
            ] {
                let found = extract(&text, auto);
                prop_assert_eq!(found.len(), 1, "{:?}", text);
                prop_assert_eq!(&found[0].reference, &r);
                prop_assert!(!found[0].explicit);
                prop_assert_eq!(&text[found[0].span.clone()], s.as_str());
            }
        }

        #[test]
        fn bare_key_without_autodetect_is_never_found(k in arb_key_ref()) {
            let s = Ref::Key(k).to_string();
            let text = format!(" {s} ");
            prop_assert!(extract(&text, none).is_empty());
        }

        #[test]
        fn code_spans_and_fences_hide_refs(t in arb_plain_text_ref()) {
            let s = render(&t);
            let bare = t.reference.to_string();
            for text in [
                format!("`{s}`"),
                format!("``a {s} b``"),
                format!("```\n{s}\n```"),
                format!("~~~\n{s}\n~~~"),
                format!("```\n{s}"),
                format!("`{bare}`"),
                format!("```\n{bare}\n```"),
            ] {
                prop_assert!(extract(&text, |_| true).is_empty(), "{:?}", text);
            }
        }
    }
}
