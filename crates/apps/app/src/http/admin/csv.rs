//! Small RFC 4180 writer with spreadsheet-formula escaping (PH1 D5).

use serde_json::Value;

fn formula(text: &str) -> bool {
    text.starts_with(['=', '+', '-', '@', '\t', '\r'])
}

/// Keeps details valid JSON while escaping formula prefixes in their string values for CSV.
pub(super) fn details(value: &Value) -> String {
    fn escape(value: &mut Value) {
        match value {
            Value::String(text) if formula(text) => text.insert(0, '\''),
            Value::Array(items) => items.iter_mut().for_each(escape),
            Value::Object(fields) => fields.values_mut().for_each(escape),
            _ => {}
        }
    }
    let mut value = value.clone();
    escape(&mut value);
    value.to_string()
}

/// Appends one record, always ending in CRLF. Escape before quoting so the protective
/// apostrophe cannot be mistaken for part of the CSV syntax.
pub(super) fn record(output: &mut String, fields: &[String]) {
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
    use super::{details, record};
    use serde_json::json;

    #[test]
    fn details_escape_nested_formula_strings_and_preserve_json_values() {
        let original = json!({"formula":"=SUM(1)", "nested":["+1", "-1", "@x", "\tx", "\rx", "ordinary", 3, true, null]});
        assert_eq!(details(&original), json!({"formula":"'=SUM(1)", "nested":["'+1", "'-1", "'@x", "'\tx", "'\rx", "ordinary", 3, true, null]}).to_string());
        assert_eq!(original["formula"], "=SUM(1)");
    }

    #[test]
    fn rfc4180_quotes_commas_quotes_cr_lf_and_preserves_empty_cells() {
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
    fn all_six_formula_prefixes_are_escaped_before_rfc4180_quoting() {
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
            ],
        );
        assert_eq!(text, "'=SUM(1),'+1,'-1,'@x,'\tx,\"'\rx\"\r\n");
    }
}
