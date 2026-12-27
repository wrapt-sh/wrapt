//! Custom-field definitions and pure write validation (ADR-0003).
//!
//! Modules load their own definitions and pass the fields applicable to an entity
//! here. Hidden values are retained; validation never rewrites the supplied map.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::{Date, FieldError, refs::HumanKey};

/// The stored custom-field types shared by Tasks and CRM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    /// A string, optionally limited in characters and lines.
    Text,
    /// A JSON number; fractional values are allowed unless `integer` is set.
    Number,
    /// A calendar date in `YYYY-MM-DD` form.
    Date,
    /// One choice, represented as a string.
    Select,
    /// Zero or more choices, represented as an array of strings.
    MultiSelect,
    /// A user UUID, represented as a string.
    User,
    /// A plain `PREFIX-n` entity key.
    Ref,
    /// An absolute HTTP or HTTPS URL.
    Url,
    /// A JSON boolean.
    Checkbox,
}

/// A field is visible only when another non-null value equals an item in `in`, or, for an array
/// value, contains one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisibleIf {
    /// The controlling field's key.
    pub field: String,
    /// Values that make the dependent field visible.
    #[serde(rename = "in")]
    pub values: Vec<Value>,
}

impl VisibleIf {
    /// Whether the controlling value shows the dependent field: a scalar equals an item of
    /// `in`, and an array (a `multi_select`) contains at least one of them.
    fn matches(&self, value: &Value) -> bool {
        match value {
            Value::Array(items) => items.iter().any(|item| self.values.contains(item)),
            other => self.values.contains(other),
        }
    }
}

/// Options understood by the shared validator; unknown stored options are errors.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FieldOptions {
    /// Allowed strings for `select` and `multi_select`.
    pub choices: Vec<String>,
    /// Accept choices outside `choices`.
    pub allow_other: bool,
    /// Hidden fields are neither required nor validated.
    pub visible_if: Option<VisibleIf>,
    /// Require numbers without a fractional part.
    pub integer: bool,
    /// Inclusive numeric lower bound.
    pub min: Option<Number>,
    /// Inclusive numeric upper bound.
    pub max: Option<Number>,
    /// Maximum text length in Unicode scalar values, not UTF-8 bytes.
    pub max_len: Option<usize>,
    /// Maximum text lines; each newline starts a line, including a trailing one.
    pub max_lines: Option<usize>,
    /// Allowed ref prefixes; an empty list accepts any syntactically valid prefix.
    pub prefixes: Vec<String>,
}

/// The validation-relevant parts of a module's `custom_field_def` row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldDef {
    /// Key in the entity's `custom` object.
    pub key: String,
    /// Display label, never included in validation errors.
    pub label: String,
    /// Stored `type` value.
    #[serde(rename = "type")]
    pub field_type: FieldType,
    /// Type-specific rules, with defaults for omitted options.
    #[serde(default)]
    pub options: FieldOptions,
    /// Require a non-null value while the field is visible.
    pub required: bool,
}

impl FieldDef {
    /// Parses the stored row's key, label, type, JSON options and required flag.
    ///
    /// # Errors
    /// Refuses an unknown type, unknown option (including nested options), or an
    /// option with the wrong JSON type.
    pub fn parse(
        key: &str,
        label: &str,
        field_type: &str,
        options: Value,
        required: bool,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            key: key.to_owned(),
            label: label.to_owned(),
            field_type: serde_json::from_value(Value::String(field_type.to_owned()))?,
            options: serde_json::from_value(options)?,
            required,
        })
    }
}

/// Validates custom values against the definitions applicable to the entity.
///
/// Null means absent. Unknown keys are refused, even when their values are null.
/// A hidden value is kept and skipped, whether or not it would otherwise be valid.
///
/// # Errors
/// Returns one error per invalid field, with a JSON pointer under `/custom` and
/// a stable field-level code. Messages contain rules, never supplied content.
pub fn validate(defs: &[FieldDef], values: &Map<String, Value>) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    for key in values.keys() {
        if !defs.iter().any(|def| def.key == *key) {
            errors.push(field_error(
                key,
                "unknown_field",
                "The field is not defined for this entity.",
            ));
        }
    }
    for def in defs {
        if def.options.visible_if.as_ref().is_some_and(|condition| {
            !values
                .get(&condition.field)
                .filter(|value| !value.is_null())
                .is_some_and(|value| condition.matches(value))
        }) {
            continue;
        }
        match values.get(&def.key).filter(|value| !value.is_null()) {
            None if def.required => {
                errors.push(field_error(&def.key, "required", "A value is required."));
            }
            None => {}
            Some(value) => {
                if let Some((code, message)) = validate_value(def, value) {
                    errors.push(field_error(&def.key, code, message));
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn field_error(key: &str, code: &str, message: &str) -> FieldError {
    let key = key.replace('~', "~0").replace('/', "~1");
    FieldError::new(format!("/custom/{key}"), code, message)
}

fn validate_value(def: &FieldDef, value: &Value) -> Option<(&'static str, &'static str)> {
    let options = &def.options;
    let wrong_type = Some(("invalid_type", "The value does not match the field type."));
    match def.field_type {
        FieldType::Text => {
            let Some(text) = value.as_str() else {
                return wrong_type;
            };
            if options
                .max_len
                .is_some_and(|max| text.chars().count() > max)
            {
                return Some(("too_long", "The text exceeds the character limit."));
            }
            if options
                .max_lines
                .is_some_and(|max| text.bytes().filter(|&b| b == b'\n').count() + 1 > max)
            {
                return Some(("too_many_lines", "The text exceeds the line limit."));
            }
        }
        FieldType::Number => {
            let Some(number) = value.as_number() else {
                return wrong_type;
            };
            if options.integer && number.as_f64().is_some_and(|n| n.fract() != 0.0) {
                return Some(("not_an_integer", "The number must have no fractional part."));
            }
            if options
                .min
                .as_ref()
                .is_some_and(|min| compare_numbers(number, min).is_lt())
                || options
                    .max
                    .as_ref()
                    .is_some_and(|max| compare_numbers(number, max).is_gt())
            {
                return Some(("out_of_range", "The number is outside the allowed range."));
            }
        }
        FieldType::Date => {
            if !value.as_str().is_some_and(|s| s.parse::<Date>().is_ok()) {
                return wrong_type;
            }
        }
        FieldType::Select => {
            let Some(choice) = value.as_str() else {
                return wrong_type;
            };
            if !options.allow_other && !options.choices.iter().any(|s| s == choice) {
                return Some(("not_a_choice", "The value is not an allowed choice."));
            }
        }
        FieldType::MultiSelect => {
            let Some(choices) = value.as_array() else {
                return wrong_type;
            };
            if choices.iter().any(|v| !v.is_string()) {
                return wrong_type;
            }
            if !options.allow_other
                && choices.iter().any(|v| {
                    !options
                        .choices
                        .iter()
                        .any(|s| v.as_str() == Some(s.as_str()))
                })
            {
                return Some(("not_a_choice", "A value is not an allowed choice."));
            }
        }
        FieldType::User => {
            if !value
                .as_str()
                .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
            {
                return wrong_type;
            }
        }
        FieldType::Ref => {
            let Some(reference) = value.as_str() else {
                return wrong_type;
            };
            let valid = reference.parse::<HumanKey>().is_ok_and(|key| {
                options.prefixes.is_empty()
                    || options
                        .prefixes
                        .iter()
                        .any(|prefix| prefix == key.prefix().as_str())
            });
            if !valid {
                return Some((
                    "invalid_ref",
                    "Expected a plain entity key with an allowed prefix.",
                ));
            }
        }
        FieldType::Url => {
            let Some(url) = value.as_str() else {
                return wrong_type;
            };
            if !valid_url(url) {
                return Some(("invalid_url", "Expected an absolute HTTP or HTTPS URL."));
            }
        }
        FieldType::Checkbox => {
            if !value.is_boolean() {
                return wrong_type;
            }
        }
    }
    None
}

// Preserve JSON's full i64/u64 range, including when a bound uses floating-point notation.
fn compare_numbers(a: &Number, b: &Number) -> Ordering {
    let integer = |n: &Number| {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
    };
    match (integer(a), integer(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(a), None) => compare_integer_float(a, b.as_f64().unwrap_or_default()),
        (None, Some(b)) => compare_integer_float(b, a.as_f64().unwrap_or_default()).reverse(),
        (None, None) => a
            .as_f64()
            .partial_cmp(&b.as_f64())
            .unwrap_or(Ordering::Equal),
    }
}

#[allow(clippy::cast_possible_truncation)] // truncation and saturation are intentional (see below)
fn compare_integer_float(integer: i128, float: f64) -> Ordering {
    // JSON floats are finite. The integer fits in i64/u64; floats outside i128 saturate far
    // beyond that range. When their whole parts match, compare with the signed fraction.
    integer.cmp(&(float as i128)).then_with(|| {
        0.0f64
            .partial_cmp(&float.fract())
            .unwrap_or(Ordering::Equal)
    })
}

// Deliberately require a DNS/IPv4 host or bracketed IPv6 address, plus an optional
// numeric port. Paths may be Unicode; spaces, controls, backslashes and malformed
// percent escapes are refused instead of relying on a browser's URL repair.
fn valid_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        || url.as_bytes().iter().enumerate().any(|(i, &b)| {
            b == b'%'
                && !(url.as_bytes().get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                    && url.as_bytes().get(i + 2).is_some_and(u8::is_ascii_hexdigit))
        })
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = match authority.rsplit_once('@') {
        Some((user_info, host_port)) if !user_info.is_empty() && !user_info.contains('@') => {
            host_port
        }
        Some(_) => return false,
        None => authority,
    };
    let port = if let Some(ipv6) = host_port.strip_prefix('[') {
        let Some((host, tail)) = ipv6.split_once(']') else {
            return false;
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        tail
    } else {
        let (host, tail) = host_port
            .find(':')
            .map_or((host_port, ""), |i| host_port.split_at(i));
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.is_empty()
            || host.len() > 253
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return false;
        }
        tail
    };
    port.is_empty()
        || port.strip_prefix(':').is_some_and(|p| {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
        })
}
