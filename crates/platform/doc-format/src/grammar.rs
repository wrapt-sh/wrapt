//! Small grammars shared by canonicalization, escaping and validation: JavaScript whitespace,
//! the `@handle` grammar of `crates/modules/shell/impl/src/comments/mentions.rs`, link destination
//! policy and UUIDs. They port WK0's `mention-grammar.ts` and `schema/href.ts` behaviour for
//! behaviour.

/// JavaScript's `\s` and `String.prototype.trim` whitespace.
pub(crate) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String.prototype.trim`.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `\p{L}` or `\p{N}` of a single UTF-16 unit, as the TypeScript escaper tests it: characters
/// outside the BMP are two units there, so they never count.
pub(crate) fn alnum_unit(c: char) -> bool {
    (c as u32) <= 0xffff && (c.is_alphabetic() || c.is_numeric())
}

/// `is_word` in `mentions.rs`: alphanumeric (Unicode) or one of `_ @ . / - + %`.
pub(crate) fn is_word_char(c: char) -> bool {
    c.is_alphabetic() || c.is_numeric() || "_@./-+%".contains(c)
}

const HANDLE_MAX: usize = 39;

fn is_handle_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// A valid handle in canonical form (no `@`, starts and ends with a letter or digit, at most 39
/// characters).
pub(crate) fn is_valid_handle(handle: &str) -> bool {
    let b = handle.as_bytes();
    !b.is_empty()
        && b.len() <= HANDLE_MAX
        && b.iter().copied().all(|c| is_handle_char(char::from(c)))
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
}

/// The handle of the mention that starts at `text[at]` (an `@`), or `None`. `prev` is the
/// character before the `@` in the Markdown source (`None` at the start). `text` is a slice of
/// characters.
pub(crate) fn match_mention(text: &[char], at: usize, prev: Option<char>) -> Option<String> {
    if text.get(at) != Some(&'@') {
        return None;
    }
    if prev.is_some_and(is_word_char) {
        return None;
    }
    let mut end = at + 1;
    while end < text.len() && is_handle_char(text[end]) {
        end += 1;
    }
    let mut handle: String = text[at + 1..end].iter().collect();
    while handle.ends_with(['.', '_', '-']) {
        handle.pop();
    }
    if !handle
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        || handle.len() > HANDLE_MAX
    {
        return None;
    }
    if let Some(&after) = text.get(end) {
        // `@maya@x` is not a mention; nor is a handle followed by a non-ASCII BMP letter or
        // digit (the TypeScript test looks at one UTF-16 unit)
        if after == '@' || ((after as u32) > 0x7f && alnum_unit(after)) {
            return None;
        }
    }
    Some(handle)
}

/// Link destination policy (plan 4.2): `http`, `https`, `mailto`, `harness-file` and app-relative
/// paths that start with a single `/`. No trimming.
pub(crate) fn is_allowed_href(href: &str) -> bool {
    if href.is_empty() {
        return false;
    }
    if href
        .chars()
        .any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
    {
        return false;
    }
    if href.chars().next().is_some_and(is_js_space) || href.chars().last().is_some_and(is_js_space)
    {
        return false;
    }
    let lower = href.to_ascii_lowercase();
    for scheme in ["http:", "https:", "mailto:", "harness-file:"] {
        if lower.starts_with(scheme) {
            return true;
        }
    }
    if let Some(rest) = href.strip_prefix('/') {
        return !rest.starts_with('/') && !rest.starts_with('\\');
    }
    false
}

/// A UUID in canonical hyphenated form (any version, any case).
pub(crate) fn is_uuid(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}
