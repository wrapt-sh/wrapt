//! Statement splitter for migration files (plan D2).

/// Splits a migration file into statements on `;` that are outside single-quoted strings,
/// double-quoted and back-quoted identifiers (each with `\x` and doubled-quote escapes) and
/// `--`, `#` and `/* */` comments. Statements are trimmed; empty and comment-only ones are
/// dropped. `{condition}` and `{p:String}` are plain text to the splitter.
#[must_use]
pub fn split_statements(sql: &str) -> Vec<String> {
    #[derive(Clone, Copy)]
    enum State {
        Code,
        Quoted(char),
        LineComment,
        BlockComment,
    }

    let mut out = Vec::new();
    let mut current = String::new();
    let mut has_code = false;
    let mut state = State::Code;
    let mut chars = sql.chars().peekable();

    let mut finish = |current: &mut String, has_code: &mut bool| {
        if *has_code {
            out.push(current.trim().to_owned());
        }
        current.clear();
        *has_code = false;
    };

    while let Some(c) = chars.next() {
        match state {
            State::Code => match c {
                ';' => finish(&mut current, &mut has_code),
                '\'' | '"' | '`' => {
                    current.push(c);
                    has_code = true;
                    state = State::Quoted(c);
                }
                '-' if chars.peek() == Some(&'-') => {
                    current.push(c);
                    state = State::LineComment;
                }
                '#' => {
                    current.push(c);
                    state = State::LineComment;
                }
                '/' if chars.peek() == Some(&'*') => {
                    current.push(c);
                    current.extend(chars.next());
                    state = State::BlockComment;
                }
                _ => {
                    current.push(c);
                    has_code |= !c.is_whitespace();
                }
            },
            State::Quoted(q) => {
                current.push(c);
                if c == '\\' {
                    current.extend(chars.next());
                } else if c == q {
                    if chars.peek() == Some(&q) {
                        current.extend(chars.next());
                    } else {
                        state = State::Code;
                    }
                }
            }
            State::LineComment => {
                current.push(c);
                if c == '\n' {
                    state = State::Code;
                }
            }
            State::BlockComment => {
                current.push(c);
                if c == '*' && chars.peek() == Some(&'/') {
                    current.extend(chars.next());
                    state = State::Code;
                }
            }
        }
    }
    finish(&mut current, &mut has_code);
    out
}

#[cfg(test)]
mod tests {
    use super::split_statements as split;

    #[test]
    fn splits_on_semicolons_and_trims() {
        assert_eq!(split("SELECT 1;\n  SELECT 2 ;\n"), ["SELECT 1", "SELECT 2"]);
        assert_eq!(split("SELECT 1"), ["SELECT 1"]);
    }

    #[test]
    fn semicolons_in_single_quoted_strings() {
        assert_eq!(
            split("SELECT 'a;b'; SELECT 2"),
            ["SELECT 'a;b'", "SELECT 2"]
        );
        // Backslash and doubled-quote escapes do not end the string.
        assert_eq!(
            split(r"SELECT 'a\';b'; SELECT 2"),
            [r"SELECT 'a\';b'", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT 'a'';b'; SELECT 2"),
            ["SELECT 'a'';b'", "SELECT 2"]
        );
        assert_eq!(
            split(r"SELECT 'a\\'; SELECT 2"),
            [r"SELECT 'a\\'", "SELECT 2"]
        );
    }

    #[test]
    fn semicolons_in_quoted_identifiers() {
        assert_eq!(
            split(r#"SELECT "a;b"; SELECT 2"#),
            [r#"SELECT "a;b""#, "SELECT 2"]
        );
        assert_eq!(
            split("SELECT `a;b`; SELECT 2"),
            ["SELECT `a;b`", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT `a``;b`; SELECT 2"),
            ["SELECT `a``;b`", "SELECT 2"]
        );
    }

    #[test]
    fn semicolons_in_comments() {
        assert_eq!(
            split("SELECT 1 -- a; b\n; SELECT 2"),
            ["SELECT 1 -- a; b", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT 1 # a; b\n; SELECT 2"),
            ["SELECT 1 # a; b", "SELECT 2"]
        );
        assert_eq!(
            split("SELECT 1 /* a; 'b */; SELECT 2"),
            ["SELECT 1 /* a; 'b */", "SELECT 2"]
        );
        // A quote inside a comment does not open a string.
        assert_eq!(
            split("-- it's\nSELECT 1; SELECT 2"),
            ["-- it's\nSELECT 1", "SELECT 2"]
        );
    }

    #[test]
    fn quote_characters_inside_other_quotes_are_text() {
        assert_eq!(
            split(r#"SELECT '"'; SELECT 2"#),
            [r#"SELECT '"'"#, "SELECT 2"]
        );
        assert_eq!(
            split(r#"SELECT "'"; SELECT 2"#),
            [r#"SELECT "'""#, "SELECT 2"]
        );
    }

    #[test]
    fn braces_and_parameters_are_untouched() {
        let sql = "SELECT a FROM t WHERE {condition}; SELECT {p:String}";
        assert_eq!(
            split(sql),
            ["SELECT a FROM t WHERE {condition}", "SELECT {p:String}"]
        );
    }

    #[test]
    fn empty_and_comment_only_statements_are_dropped() {
        assert!(split("").is_empty());
        assert!(split(" ;; \n ; ").is_empty());
        assert!(split("-- only\n;/* x */;# y\n").is_empty());
        assert_eq!(split("-- c\n;SELECT 1;/* c */"), ["SELECT 1"]);
    }

    #[test]
    fn unterminated_string_runs_to_the_end() {
        assert_eq!(split("SELECT 'a; SELECT 2"), ["SELECT 'a; SELECT 2"]);
    }
}
