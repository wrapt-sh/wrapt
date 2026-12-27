//! A small RFC 4180 writer with spreadsheet-formula escaping (CC4 D7). The module cannot import
//! the admin writer in `wrapt-app`, so this one is modelled on it: a cell that starts with `=`,
//! `+`, `-`, `@`, a tab or a carriage return gets a leading apostrophe, escaped before quoting so
//! the protective apostrophe is never mistaken for CSV syntax.

fn formula(text: &str) -> bool {
    text.starts_with(['=', '+', '-', '@', '\t', '\r'])
}

/// Appends one record, always ending in CRLF.
pub(crate) fn record(output: &mut String, fields: &[String]) {
    for (index, field) in fields.iter().enumerate() {
        if index != 0 {
            output.push(',');
        }
        let quote = field.contains([',', '"', '\r', '\n']);
        if quote {
            output.push('"');
        }
        if formula(field) {
            output.push('\'');
        }
        for c in field.chars() {
            if c == '"' {
                output.push('"');
            }
            output.push(c);
        }
        if quote {
            output.push('"');
        }
    }
    output.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::record;

    #[test]
    fn quotes_commas_quotes_and_line_breaks_and_keeps_empty_cells() {
        let mut text = String::new();
        record(
            &mut text,
            &[
                "a,b".into(),
                "a\"b".into(),
                "a\rb".into(),
                "a\nb".into(),
                String::new(),
            ],
        );
        assert_eq!(text, "\"a,b\",\"a\"\"b\",\"a\rb\",\"a\nb\",\r\n");
    }

    #[test]
    fn every_formula_prefix_is_escaped_before_quoting() {
        let mut text = String::new();
        record(
            &mut text,
            &[
                "=SUM(1)".into(),
                "+1".into(),
                "-1".into(),
                "@x".into(),
                "\tx".into(),
                "\rx".into(),
                "=1,2".into(),
            ],
        );
        assert_eq!(text, "'=SUM(1),'+1,'-1,'@x,'\tx,\"'\rx\",\"'=1,2\"\r\n");
    }
}
