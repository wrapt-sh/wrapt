//! Diagnostics built from the `config` crate's structured errors, without configuration values.
//!
//! Values may be secrets, so library text is copied only through an allow-list of serde shapes
//! that carry field names; otherwise a fixed phrase is used. The origin, the key path, the
//! expected type and (for TOML syntax errors) the line and column are kept; values and source
//! snippets never are.

use config::ConfigError as Raw;

/// Build a message that never contains a configuration value.
pub(crate) fn describe(error: &Raw) -> String {
    match error {
        Raw::FileParse { uri, cause } => {
            let position = cause.downcast_ref::<toml::de::Error>().and_then(|t| {
                let span = t.span()?;
                let text = std::fs::read_to_string(uri.as_deref()?).ok()?;
                Some(line_col(&text, span.start))
            });
            match (cause.is::<toml::de::Error>(), position, uri) {
                (true, Some((line, col)), Some(uri)) => {
                    format!("TOML syntax error at line {line}, column {col} in {uri}")
                }
                (true, Some((line, col)), None) => {
                    format!("TOML syntax error at line {line}, column {col}")
                }
                (true, None, Some(uri)) => format!("TOML syntax error in {uri}"),
                (true, None, None) => "TOML syntax error".to_owned(),
                (false, _, Some(uri)) => format!("could not parse {uri}"),
                (false, _, None) => "could not parse configuration file".to_owned(),
            }
        }
        Raw::Type {
            origin,
            unexpected,
            expected,
            key,
        } => {
            let shown = unexpected.to_string();
            let kind = shown.split(['`', '"']).next().unwrap_or("value").trim();
            let mut out = format!("invalid type: {kind}, expected {expected}");
            suffix(&mut out, key.as_deref(), origin.as_deref());
            out
        }
        Raw::At { error, origin, key } => {
            let mut out = describe(error);
            suffix(&mut out, key.as_deref(), origin.as_deref());
            out
        }
        Raw::NotFound(key) => format!("missing configuration field `{key}`"),
        Raw::Message(m) => redact_message(m),
        other => redact_message(&other.to_string()),
    }
}

fn suffix(out: &mut String, key: Option<&str>, origin: Option<&str>) {
    if let Some(key) = key {
        out.push_str(&format!(" for key `{key}`"));
    }
    if let Some(origin) = origin {
        out.push_str(&format!(" in {origin}"));
    }
}

/// 1-based line and column (in characters) of a byte offset.
fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let mut end = offset.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let before = &text[..end];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

/// Fixed phrase for every library message that is not one of the allow-listed shapes.
const INVALID: &str = "invalid value";

/// Allow-list for free-form serde messages. Only the shapes that carry field names (never
/// values) are copied: `unknown field `x`, expected ...`, `missing field `x``,
/// `duplicate field `x``. Everything else (including `unknown variant `X``, which puts the
/// value in backticks, and custom deserializer errors) becomes [`INVALID`].
pub(crate) fn redact_message(message: &str) -> String {
    if is_field_name_message(message) {
        message.to_owned()
    } else {
        INVALID.to_owned()
    }
}

/// A backtick-quoted name with no backtick inside; returns the rest after it.
fn take_quoted(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('`')?;
    let end = rest.find('`')?;
    Some(&rest[end + 1..])
}

fn is_field_name_message(message: &str) -> bool {
    for prefix in ["missing field ", "duplicate field "] {
        if let Some(rest) = message.strip_prefix(prefix) {
            return take_quoted(rest).is_some_and(str::is_empty);
        }
    }
    let Some(rest) = message.strip_prefix("unknown field ") else {
        return false;
    };
    let Some(rest) = take_quoted(rest) else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(expected) = rest.strip_prefix(", expected ") else {
        return false;
    };
    if expected == "there are no fields" {
        return true;
    }
    let list = expected.strip_prefix("one of ").unwrap_or(expected);
    let mut remaining = list;
    loop {
        let Some(after) = take_quoted(remaining) else {
            return false;
        };
        if after.is_empty() {
            return true;
        }
        let Some(next) = after
            .strip_prefix(", ")
            .or_else(|| after.strip_prefix(" or "))
        else {
            return false;
        };
        remaining = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_field_name_shapes_are_copied() {
        for ok in [
            "unknown field `pasword`, expected one of `a`, `b`",
            "unknown field `x`, expected `a`",
            "unknown field `x`, expected `a` or `b`",
            "unknown field `x`, expected there are no fields",
            "missing field `port`",
            "duplicate field `port`",
        ] {
            assert_eq!(redact_message(ok), ok);
        }
        for bad in [
            "unknown variant `SECRET`, expected `A` or `B`",
            "invalid type: string \"hunter2\", expected u16",
            "invalid value: integer `300`, expected u8",
            "enum LogFormat does not have variant constructor SECRET",
            "bad SECRET",
            "missing field `a` SECRET",
            "unknown field `a`, expected one of `b`, SECRET",
        ] {
            assert_eq!(redact_message(bad), INVALID, "{bad}");
        }
    }

    #[test]
    fn line_and_column_are_one_based() {
        assert_eq!(line_col("ab\ncd", 4), (2, 2));
        assert_eq!(line_col("ab", 99), (1, 3));
    }
}
