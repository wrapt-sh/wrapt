//! Escaping of text outside code (WK0 plan 4.3 "Escaping"; port of `escape.ts`): a backslash goes
//! exactly where a character would otherwise change the parse. Unmarked text must come back as the
//! same unmarked text.

use crate::grammar::{alnum_unit, is_word_char, match_mention};

/// Where a piece of text sits.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct EscapeContext {
    /// Inside a table cell: `|` is escaped and line-start rules do not apply.
    pub cell: bool,
    /// Nothing has been written on this line yet (after the container prefix or a hard break).
    pub line_start: bool,
    /// The character before this text in the source, when the previous node shares its marks.
    pub prev: Option<char>,
    /// Another inline node follows this text.
    pub has_next: bool,
}

/// One character of the output: itself, or preceded by a backslash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Piece {
    pub ch: char,
    pub escaped: bool,
}

fn entity_at(text: &[char], i: usize) -> bool {
    // `&(?:#[0-9]+|#[xX][0-9a-fA-F]+|[A-Za-z][A-Za-z0-9]*);`
    let mut j = i + 1;
    let rest = |j: usize| text.get(j).copied();
    let all_of = |mut j: usize, ok: &dyn Fn(char) -> bool| -> Option<usize> {
        let start = j;
        while text.get(j).copied().is_some_and(ok) {
            j += 1;
        }
        (j > start).then_some(j)
    };
    match rest(j) {
        Some('#') => {
            j += 1;
            let end = if matches!(rest(j), Some('x' | 'X')) {
                all_of(j + 1, &|c| c.is_ascii_hexdigit())
            } else {
                all_of(j, &|c| c.is_ascii_digit())
            };
            end.is_some_and(|e| text.get(e) == Some(&';'))
        }
        Some(c) if c.is_ascii_alphabetic() => {
            let end = all_of(j, &|c| c.is_ascii_alphanumeric());
            end.is_some_and(|e| text.get(e) == Some(&';'))
        }
        _ => false,
    }
}

fn ends_with_scheme(prefix: &[char]) -> bool {
    let lower: String = prefix.iter().map(char::to_ascii_lowercase).collect();
    lower.ends_with("ftp") || lower.ends_with("http") || lower.ends_with("https")
}

/// Escapes `text` for Markdown; each output character says whether a backslash precedes it.
pub(crate) fn escape_text(text: &str, ctx: EscapeContext) -> Vec<Piece> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let ch = chars[i];
        let prev: Option<char> = if i > 0 { Some(chars[i - 1]) } else { ctx.prev };
        let next: Option<char> = chars.get(i + 1).copied();
        let at_node_end = i == n - 1;
        let mut escape = match ch {
            '\\' | '`' | '*' | '[' | ']' | '~' => true,
            '_' => !(i > 0 && alnum_unit(chars[i - 1]) && next.is_some_and(alnum_unit)),
            '=' => next == Some('=') || prev == Some('=') || i == 0 || at_node_end,
            '|' => ctx.cell || (ctx.line_start && i == 0),
            '<' => match next {
                None => ctx.has_next,
                Some(c) => c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'),
            },
            '&' => entity_at(&chars, i),
            '!' => match next {
                None => ctx.has_next,
                Some(c) => c == '[',
            },
            '@' => prev.is_some_and(is_word_char) || match_mention(&chars, i, prev).is_some(),
            ':' => {
                chars.get(i + 1) == Some(&'/')
                    && chars.get(i + 2) == Some(&'/')
                    && ends_with_scheme(&chars[..i])
            }
            '.' => chars[i.saturating_sub(3)..i] == ['w', 'w', 'w'],
            _ => false,
        };
        if !escape && ctx.line_start && !ctx.cell && i == 0 {
            escape = escapes_at_line_start(&chars, ctx);
        }
        if !escape && !ctx.cell && ctx.line_start {
            escape = digit_marker(&chars, i);
        }
        out.push(Piece {
            ch,
            escaped: escape,
        });
    }
    out
}

/// Escapes to a string (for text that is written whole, such as an image alt).
pub(crate) fn escape_to_string(text: &str, ctx: EscapeContext) -> String {
    let mut out = String::new();
    for piece in escape_text(text, ctx) {
        if piece.escaped {
            out.push('\\');
        }
        out.push(piece.ch);
    }
    out
}

/// `/^:?-+:?[ \t]*(?:\||$)/`: the end of the match and whether it ends with a pipe.
fn delimiter_row(text: &[char]) -> Option<bool> {
    let mut i = 0;
    if text.first() == Some(&':') {
        i += 1;
    }
    let dashes = text[i..].iter().take_while(|c| **c == '-').count();
    if dashes == 0 {
        return None;
    }
    i += dashes;
    if text.get(i) == Some(&':') {
        i += 1;
    }
    while matches!(text.get(i), Some(' ' | '\t')) {
        i += 1;
    }
    match text.get(i) {
        Some('|') => Some(true),
        None => Some(false),
        Some(_) => None,
    }
}

fn only(rest: &[char], first: char) -> bool {
    // `/^X*[ \t]*$/`
    let mut i = 0;
    while rest.get(i) == Some(&first) {
        i += 1;
    }
    while matches!(rest.get(i), Some(' ' | '\t')) {
        i += 1;
    }
    i == rest.len()
}

/// The first character of a line, when it would start a block: a heading, quote, list item,
/// thematic break, setext underline, or the delimiter row of a table (`--- | ---`, or just `-:`,
/// since a GFM table needs no pipes).
fn escapes_at_line_start(text: &[char], ctx: EscapeContext) -> bool {
    let ch = text[0];
    let rest = &text[1..];
    let line_ends = !ctx.has_next;
    let is_delimiter_row = delimiter_row(text).is_some_and(|pipe| pipe || line_ends);
    match ch {
        '#' | '>' => true,
        '+' | '-' => {
            let marker = if rest.is_empty() {
                line_ends
            } else {
                matches!(rest[0], ' ' | '\t')
            };
            marker || (only(rest, '-') && line_ends) || is_delimiter_row
        }
        '=' => only(rest, '=') && line_ends,
        ':' => is_delimiter_row,
        _ => false,
    }
}

/// `1.` or `1)` at the start of a line followed by a space or the end: escape the delimiter.
fn digit_marker(text: &[char], i: usize) -> bool {
    let digits = text.iter().take_while(|c| c.is_ascii_digit()).count();
    if !(1..=9).contains(&digits) || i != digits {
        return false;
    }
    if !matches!(text.get(digits), Some('.' | ')')) {
        return false;
    }
    matches!(text.get(digits + 1), None | Some(' ' | '\t'))
}

/// Text inside `<summary>`: plain HTML text, not Markdown.
pub(crate) fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
