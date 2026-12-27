//! The one place a value becomes ClickHouse text (plan DT5 D6). Every channel value, channel name
//! and goal value in the session SQL goes through [`ch_string_literal`], on top of the character
//! rules that validation already enforces.

/// `value` as a single-quoted ClickHouse string literal: `\` becomes `\\` and `'` becomes `\'`.
/// Control characters other than the escapes are written as `\xNN` so a literal never spans lines.
#[must_use]
pub(crate) fn ch_string_literal(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            c if c.is_control() => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    let _ = write!(out, "\\x{b:02X}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::ch_string_literal as lit;

    #[test]
    fn quotes_and_backslashes_are_escaped() {
        assert_eq!(lit("plain"), "'plain'");
        assert_eq!(lit("it's"), r"'it\'s'");
        assert_eq!(lit(r"a\b"), r"'a\\b'");
        assert_eq!(lit(r"\'"), r"'\\\''");
        assert_eq!(lit("100%_--"), "'100%_--'");
        assert_eq!(lit("a\nb"), r"'a\x0Ab'");
    }
}
