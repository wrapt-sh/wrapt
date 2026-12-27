//! `@handle` extraction from a comment's Markdown (plan D10, ADR-0027). A handle is `@` followed
//! by a letter or digit and up to 38 of `[A-Za-z0-9._-]`, preceded by the start of the text or a
//! character that cannot continue a word (so `maya@wrapt.example` is an address, not a
//! mention). Handles inside inline code spans, fenced code blocks, autolinks, bare URLs and link
//! destinations are not mentions. Trailing `.`, `-` and `_` belong to the sentence.

use std::collections::HashSet;

/// The longest handle without its `@` (identity's limit).
const HANDLE_MAX: usize = 39;

/// The handles mentioned in `markdown`, without `@`, in order of first appearance and without
/// duplicates (compared case-insensitively; the first spelling is kept).
#[must_use]
pub(crate) fn extract_handles(markdown: &str) -> Vec<String> {
    Scanner {
        bytes: markdown.as_bytes(),
        text: markdown,
        out: Vec::new(),
        seen: HashSet::new(),
        unclosable: HashSet::new(),
    }
    .run()
}

struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    out: Vec<String>,
    seen: HashSet<String>,
    /// Backtick run lengths known to have no closing run later in the text.
    unclosable: HashSet<usize>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '@' | '.' | '/' | '-' | '+' | '%')
}

fn is_handle_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

impl Scanner<'_> {
    fn run(mut self) -> Vec<String> {
        let mut i = 0;
        while i < self.bytes.len() {
            i = self.step(i);
        }
        self.out
    }

    fn char_len(&self, i: usize) -> usize {
        self.text[i..].chars().next().map_or(1, char::len_utf8)
    }

    fn step(&mut self, i: usize) -> usize {
        if (i == 0 || self.bytes[i - 1] == b'\n')
            && let Some(next) = self.fence(i)
        {
            return next;
        }
        match self.bytes[i] {
            b'\\' if self.bytes.get(i + 1).is_some_and(u8::is_ascii_punctuation) => i + 2,
            b'`' => self.code_span(i),
            b'<' => self.autolink(i).unwrap_or(i + 1),
            b']' if self.bytes.get(i + 1) == Some(&b'(') => {
                self.destination(i + 1).unwrap_or(i + 1)
            }
            b'@' => self.handle(i),
            b if b.is_ascii_alphabetic() => self.bare_url(i).unwrap_or(i + 1),
            _ => i + self.char_len(i),
        }
    }

    /// A fenced code block opening at the line start `i`; returns the line after its end.
    fn fence(&self, i: usize) -> Option<usize> {
        let (ch, len) = self.fence_line(i)?;
        let mut line = self.next_line(i);
        while line < self.bytes.len() {
            if let Some((c, n)) = self.fence_line(line)
                && c == ch
                && n >= len
                && self.blank_after_fence(line)
            {
                return Some(self.next_line(line));
            }
            line = self.next_line(line);
        }
        Some(self.bytes.len())
    }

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

    fn blank_after_fence(&self, line: usize) -> bool {
        let rest = &self.bytes[line..];
        let indent = rest.iter().take_while(|b| **b == b' ').count();
        let ch = rest[indent];
        rest[indent..]
            .iter()
            .skip_while(|b| **b == ch)
            .take_while(|b| **b != b'\n')
            .all(|b| matches!(*b, b' ' | b'\t' | b'\r'))
    }

    fn next_line(&self, i: usize) -> usize {
        self.bytes[i..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(self.bytes.len(), |p| i + p + 1)
    }

    /// An inline code span; an unclosed run of backticks is literal text.
    fn code_span(&mut self, i: usize) -> usize {
        let n = self.bytes[i..].iter().take_while(|b| **b == b'`').count();
        let after = i + n;
        if self.unclosable.contains(&n) {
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
        self.unclosable.insert(n);
        after
    }

    /// `<scheme:...>` or `<user@host>` with no whitespace inside.
    fn autolink(&self, i: usize) -> Option<usize> {
        let rest = &self.bytes[i + 1..];
        let end = rest
            .iter()
            .position(|b| matches!(*b, b'>' | b'<' | b' ' | b'\n' | b'\t'))?;
        if rest[end] != b'>' || end == 0 {
            return None;
        }
        let inner = &rest[..end];
        let scheme = inner.iter().position(|b| *b == b':');
        let looks_like_scheme = scheme.is_some_and(|p| {
            p >= 2
                && inner[..p]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(b))
        });
        (looks_like_scheme || inner.contains(&b'@')).then_some(i + 1 + end + 1)
    }

    /// The destination of `[label](dest)`; `i` is the `(`.
    fn destination(&self, i: usize) -> Option<usize> {
        let limit = (i + 4096).min(self.bytes.len());
        let mut depth = 0usize;
        for (k, b) in self.bytes[i..limit].iter().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + k + 1);
                    }
                }
                b'\n' => return None,
                _ => {}
            }
        }
        None
    }

    /// `http://`, `https://`, `ftp://`, `mailto:` and `www.` up to the next space, at a word
    /// start.
    fn bare_url(&self, i: usize) -> Option<usize> {
        if self.text[..i].chars().next_back().is_some_and(is_word) {
            return None;
        }
        let rest = &self.text[i..];
        let lower: String = rest
            .chars()
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        let hit = ["http://", "https://", "ftp://", "mailto:", "www."]
            .iter()
            .any(|p| lower.starts_with(p));
        if !hit {
            return None;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '<' || c == '>')
            .unwrap_or(rest.len());
        Some(i + end.max(1))
    }

    /// A handle at the `@` at `i`; returns the position after it.
    fn handle(&mut self, i: usize) -> usize {
        let after = i + 1;
        if self.text[..i].chars().next_back().is_some_and(is_word) {
            return after;
        }
        let len = self.bytes[after..]
            .iter()
            .take_while(|b| is_handle_char(**b))
            .count();
        let mut handle = &self.text[after..after + len];
        handle = handle.trim_end_matches(['.', '-', '_']);
        let starts_ok = handle
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric());
        // a handle is followed by a non-word character (or the end): `@maya@x` is not one
        let end = after + len;
        let followed_by_word = self.text[end..]
            .chars()
            .next()
            .is_some_and(|c| c == '@' || (c.is_alphanumeric() && !c.is_ascii()));
        if starts_ok && handle.len() <= HANDLE_MAX && !followed_by_word {
            let key = handle.to_ascii_lowercase();
            if self.seen.insert(key) {
                self.out.push(handle.to_owned());
            }
        }
        end.max(after)
    }
}

#[cfg(test)]
mod tests {
    use super::extract_handles as ex;

    #[test]
    fn plain_mentions_in_order_without_duplicates() {
        assert_eq!(
            ex("hi @maya and @Jo.Lee, then @maya again"),
            ["maya", "Jo.Lee"]
        );
        assert_eq!(ex("@maya"), ["maya"]);
        assert_eq!(ex("(@a1) [@b2] \"@c3\""), ["a1", "b2", "c3"]);
    }

    #[test]
    fn duplicates_ignore_case() {
        assert_eq!(ex("@Maya @maya @MAYA"), ["Maya"]);
    }

    #[test]
    fn sentence_punctuation_is_not_part_of_the_handle() {
        assert_eq!(ex("thanks @maya."), ["maya"]);
        assert_eq!(ex("thanks @maya-"), ["maya"]);
        assert_eq!(ex("@maya, @jo!"), ["maya", "jo"]);
        assert_eq!(ex("@a.b_c-d"), ["a.b_c-d"]);
    }

    #[test]
    fn email_addresses_and_words_are_not_mentions() {
        assert!(ex("write to maya@wrapt.example").is_empty());
        assert!(ex("a@b").is_empty());
        assert!(ex("@@maya").is_empty());
        assert!(ex("@").is_empty());
        assert!(ex("@-bad @.bad @_bad").is_empty());
        assert!(ex("@maya@wrapt.example").is_empty());
    }

    #[test]
    fn inline_code_is_skipped() {
        assert!(ex("use `@maya` here").is_empty());
        assert!(ex("use ``@maya`` here").is_empty());
        assert_eq!(ex("`x` @maya `y`"), ["maya"]);
        // an unclosed backtick is literal text
        assert_eq!(ex("a ` @maya"), ["maya"]);
        assert_eq!(ex("``a ` @maya"), ["maya"]);
    }

    #[test]
    fn fenced_code_blocks_are_skipped() {
        assert!(ex("```\n@maya\n```").is_empty());
        assert_eq!(ex("```\n@maya\n```\n@jo"), ["jo"]);
        assert!(ex("~~~rust\n@maya\n~~~").is_empty());
        // a longer fence is not closed by a shorter one; an unclosed fence runs to the end
        assert!(ex("````\n```\n@maya\n```\n````").is_empty());
        assert!(ex("```\n@maya").is_empty());
        // a different fence character does not close
        assert!(ex("```\n@maya\n~~~\n@jo\n```").is_empty());
        // four spaces of indent is not a fence
        assert_eq!(ex("    ```\n@maya"), ["maya"]);
        assert_eq!(ex("   ```\n@maya\n   ```\n@jo"), ["jo"]);
    }

    #[test]
    fn urls_and_link_destinations_are_skipped() {
        assert!(ex("see https://example.com/@maya now").is_empty());
        assert!(ex("see http://example.com/x?u=@maya").is_empty());
        assert!(ex("see www.example.com/@maya").is_empty());
        assert!(ex("<https://example.com/@maya>").is_empty());
        assert!(ex("[link](https://example.com/@maya)").is_empty());
        assert!(ex("[link](/people/@maya)").is_empty());
        assert!(ex("<maya@wrapt.example>").is_empty());
        assert_eq!(ex("see https://example.com/a then @jo"), ["jo"]);
        assert_eq!(ex("[@maya](https://example.com) @jo"), ["maya", "jo"]);
        assert_eq!(ex("[a](/x) @jo"), ["jo"]);
    }

    #[test]
    fn an_escaped_at_sign_is_literal_text() {
        assert!(ex("\\@maya").is_empty());
        assert_eq!(ex("\\@maya @jo"), ["jo"]);
    }

    #[test]
    fn handles_are_bounded_and_text_is_unicode_safe() {
        let long = format!("@{}", "a".repeat(40));
        assert!(ex(&long).is_empty());
        let ok = format!("@{}", "a".repeat(39));
        assert_eq!(ex(&ok).len(), 1);
        assert_eq!(ex("héllo @maya wörld @jo"), ["maya", "jo"]);
        assert!(ex("é@maya").is_empty());
        assert!(ex("日本@maya").is_empty());
        assert!(ex("`").is_empty());
        assert!(ex("<").is_empty());
        assert!(ex("](").is_empty());
        assert!(ex("[x](").is_empty());
    }
}
