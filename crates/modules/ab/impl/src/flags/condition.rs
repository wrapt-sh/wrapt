//! Targeting conditions in GrowthBook's MongoDB-style language (plan D9, ADR-0071 section 3).
//! Validation is pure: it takes the catalogue and returns field errors with JSON pointers.

use std::collections::BTreeMap;

use regex::RegexBuilder;
use serde_json::{Map, Value};
use wrapt_ab_api::AttributeType;
use wrapt_core::FieldError;

/// Operators the language allows.
pub(crate) const OPERATORS: &[&str] = &[
    "$eq",
    "$ne",
    "$lt",
    "$lte",
    "$gt",
    "$gte",
    "$in",
    "$nin",
    "$exists",
    "$regex",
    "$vgt",
    "$vgte",
    "$vlt",
    "$vlte",
    "$veq",
    "$vne",
    "$elemMatch",
    "$all",
    "$size",
    "$and",
    "$or",
    "$nor",
    "$not",
    "$type",
];

const MAX_DEPTH: usize = 8;
const MAX_BYTES: usize = 16 * 1024;
/// Compiled-program size limit of a `$regex`, in bytes.
const REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// The attributes every property has (plan D9), with their types.
pub(crate) const BUILTINS: &[(&str, AttributeType)] = &[
    ("property", AttributeType::String),
    ("path", AttributeType::String),
    ("url", AttributeType::String),
    ("country", AttributeType::String),
    ("device", AttributeType::String),
    ("browser", AttributeType::String),
    ("utm_source", AttributeType::String),
    ("utm_medium", AttributeType::String),
    ("utm_campaign", AttributeType::String),
    ("returning", AttributeType::Boolean),
    ("plan", AttributeType::String),
    ("account_age_days", AttributeType::Number),
    ("app_version", AttributeType::Version),
    ("visitor_id", AttributeType::String),
    ("user_id", AttributeType::String),
    ("account_id", AttributeType::String),
];

/// One attribute as the validator needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttrInfo {
    pub(crate) ty: AttributeType,
    pub(crate) pii: bool,
}

/// The attributes a condition may name.
#[derive(Debug, Clone, Default)]
pub(crate) struct Catalogue(BTreeMap<String, AttrInfo>);

impl Catalogue {
    /// The built-ins only.
    pub(crate) fn builtin() -> Self {
        Self(
            BUILTINS
                .iter()
                .map(|(name, ty)| {
                    (
                        (*name).to_owned(),
                        AttrInfo {
                            ty: *ty,
                            pii: false,
                        },
                    )
                })
                .collect(),
        )
    }

    /// Adds or replaces one attribute; built-ins win over a custom attribute of the same name.
    pub(crate) fn add_custom(&mut self, name: String, info: AttrInfo) {
        self.0.entry(name).or_insert(info);
    }

    fn get(&self, name: &str) -> Option<AttrInfo> {
        self.0.get(name).copied()
    }
}

/// What the payload that carries the condition allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    /// The condition reaches browsers: no PII attribute at all.
    pub(crate) browser_visible: bool,
}

fn pointer(base: &str, key: &str) -> String {
    format!("{base}/{}", key.replace('~', "~0").replace('/', "~1"))
}

struct Checker<'a> {
    catalogue: &'a Catalogue,
    policy: Policy,
    errors: &'a mut Vec<FieldError>,
}

impl Checker<'_> {
    fn err(&mut self, pointer: &str, code: &str, message: &str) {
        self.errors.push(FieldError::new(pointer, code, message));
    }

    fn condition(&mut self, value: &Value, base: &str, depth: usize) {
        let Some(object) = value.as_object() else {
            self.err(base, "type_mismatch", "A condition is a JSON object.");
            return;
        };
        if depth > MAX_DEPTH {
            self.err(base, "too_deep", "The condition is nested too deeply.");
            return;
        }
        for (key, inner) in object {
            let at = pointer(base, key);
            match key.as_str() {
                "$and" | "$or" | "$nor" => match inner.as_array() {
                    Some(items) => {
                        for (i, item) in items.iter().enumerate() {
                            self.condition(item, &format!("{at}/{i}"), depth + 1);
                        }
                    }
                    None => self.err(&at, "type_mismatch", "Give a list of conditions."),
                },
                "$not" => self.condition(inner, &at, depth + 1),
                k if OPERATORS.contains(&k) => {
                    self.err(
                        &at,
                        "misplaced_operator",
                        "This operator belongs to an attribute.",
                    );
                }
                k if k.starts_with('$') => {
                    self.err(&at, "unknown_operator", "This operator is not supported.");
                }
                name => self.attribute(name, inner, &at, depth),
            }
        }
    }

    fn attribute(&mut self, name: &str, value: &Value, at: &str, depth: usize) {
        let Some(info) = self.catalogue.get(name) else {
            self.err(
                at,
                "unknown_attribute",
                "The attribute is not in the catalogue.",
            );
            return;
        };
        if info.pii && self.policy.browser_visible {
            self.err(
                at,
                "pii_in_browser_payload",
                "A personal-data attribute cannot be used where the payload reaches browsers.",
            );
            return;
        }
        match value {
            Value::Object(ops) if ops.keys().any(|k| k.starts_with('$')) => {
                if ops.keys().any(|k| !k.starts_with('$')) {
                    self.err(at, "type_mismatch", "Mix of operators and plain keys.");
                    return;
                }
                self.operators(info, ops, at, depth);
            }
            literal => {
                if !matches_type(info.ty, literal) {
                    self.err(
                        at,
                        "type_mismatch",
                        "The value does not match the attribute type.",
                    );
                }
            }
        }
    }

    fn operators(&mut self, info: AttrInfo, ops: &Map<String, Value>, at: &str, depth: usize) {
        for (op, arg) in ops {
            let p = pointer(at, op);
            if info.pii && !matches!(op.as_str(), "$eq" | "$in") {
                self.err(
                    &p,
                    "pii_operator",
                    "A personal-data attribute allows only $eq and $in over hashed values.",
                );
                continue;
            }
            self.operator(info.ty, op, arg, &p, depth);
        }
    }

    fn operator(&mut self, ty: AttributeType, op: &str, arg: &Value, p: &str, depth: usize) {
        let elem = element_type(ty);
        match op {
            "$eq" | "$ne" => {
                if !matches_type(ty, arg) {
                    self.err(
                        p,
                        "type_mismatch",
                        "The value does not match the attribute type.",
                    );
                }
            }
            "$lt" | "$lte" | "$gt" | "$gte" => {
                let ok = match ty {
                    AttributeType::Number => arg.is_number(),
                    AttributeType::String => arg.is_string(),
                    _ => {
                        self.err(
                            p,
                            "type_mismatch",
                            "This operator needs a number or text attribute.",
                        );
                        return;
                    }
                };
                if !ok {
                    self.err(
                        p,
                        "type_mismatch",
                        "The value does not match the attribute type.",
                    );
                }
            }
            "$in" | "$nin" | "$all" => {
                if op == "$all" && elem.is_none() {
                    self.err(p, "type_mismatch", "This operator needs a list attribute.");
                    return;
                }
                let scalar = elem.unwrap_or(ty);
                match arg.as_array() {
                    Some(items) => {
                        for (i, item) in items.iter().enumerate() {
                            if !matches_type(scalar, item) {
                                self.err(
                                    &format!("{p}/{i}"),
                                    "type_mismatch",
                                    "The value does not match the attribute type.",
                                );
                            }
                        }
                    }
                    None => self.err(p, "type_mismatch", "Give a list of values."),
                }
            }
            "$exists" => {
                if !arg.is_boolean() {
                    self.err(p, "type_mismatch", "Give true or false.");
                }
            }
            "$regex" => {
                if !matches!(ty, AttributeType::String | AttributeType::Version) {
                    self.err(p, "type_mismatch", "This operator needs a text attribute.");
                    return;
                }
                match arg.as_str() {
                    Some(pattern) => {
                        if RegexBuilder::new(pattern)
                            .size_limit(REGEX_SIZE_LIMIT)
                            .dfa_size_limit(REGEX_SIZE_LIMIT)
                            .build()
                            .is_err()
                        {
                            self.err(
                                p,
                                "invalid_regex",
                                "The pattern does not compile or is too large.",
                            );
                        }
                    }
                    None => self.err(p, "type_mismatch", "Give the pattern as text."),
                }
            }
            "$vgt" | "$vgte" | "$vlt" | "$vlte" | "$veq" | "$vne" => {
                if !matches!(ty, AttributeType::Version | AttributeType::String) {
                    self.err(
                        p,
                        "type_mismatch",
                        "This operator needs a version attribute.",
                    );
                    return;
                }
                if !arg.as_str().is_some_and(is_version) {
                    self.err(p, "type_mismatch", "Give a version such as 2.4.1.");
                }
            }
            "$elemMatch" => {
                let Some(scalar) = elem else {
                    self.err(p, "type_mismatch", "This operator needs a list attribute.");
                    return;
                };
                match arg.as_object() {
                    Some(inner) if inner.keys().all(|k| k.starts_with('$')) => {
                        for (inner_op, inner_arg) in inner {
                            self.operator(
                                scalar,
                                inner_op,
                                inner_arg,
                                &pointer(p, inner_op),
                                depth + 1,
                            );
                        }
                    }
                    _ => self.err(
                        p,
                        "type_mismatch",
                        "Give operators over the list's elements.",
                    ),
                }
            }
            "$size" => {
                if elem.is_none() {
                    self.err(p, "type_mismatch", "This operator needs a list attribute.");
                    return;
                }
                match arg {
                    Value::Number(n) if n.as_u64().is_some() => {}
                    Value::Object(inner) if inner.keys().all(|k| k.starts_with('$')) => {
                        for (inner_op, inner_arg) in inner {
                            self.operator(
                                AttributeType::Number,
                                inner_op,
                                inner_arg,
                                &pointer(p, inner_op),
                                depth + 1,
                            );
                        }
                    }
                    _ => self.err(
                        p,
                        "type_mismatch",
                        "Give a whole number or number operators.",
                    ),
                }
            }
            "$not" => match arg.as_object() {
                Some(inner) if inner.keys().all(|k| k.starts_with('$')) && depth < MAX_DEPTH => {
                    for (inner_op, inner_arg) in inner {
                        self.operator(ty, inner_op, inner_arg, &pointer(p, inner_op), depth + 1);
                    }
                }
                _ => self.err(p, "type_mismatch", "Give operators to negate."),
            },
            "$type" => {
                let ok = arg.as_str().is_some_and(|t| {
                    matches!(
                        t,
                        "string" | "number" | "boolean" | "array" | "object" | "null" | "undefined"
                    )
                });
                if !ok {
                    self.err(p, "type_mismatch", "Give a JSON type name.");
                }
            }
            _ => self.err(p, "unknown_operator", "This operator is not supported."),
        }
    }
}

/// The element type of a list attribute.
fn element_type(ty: AttributeType) -> Option<AttributeType> {
    match ty {
        AttributeType::StringArray => Some(AttributeType::String),
        AttributeType::NumberArray => Some(AttributeType::Number),
        _ => None,
    }
}

fn matches_type(ty: AttributeType, value: &Value) -> bool {
    match ty {
        AttributeType::String => value.is_string(),
        AttributeType::Version => value.as_str().is_some_and(is_version),
        AttributeType::Number => value.is_number(),
        AttributeType::Boolean => value.is_boolean(),
        AttributeType::StringArray => value
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string)),
        AttributeType::NumberArray => value
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_number)),
    }
}

/// `1`, `2.4`, `2.4.1`, with an optional `-pre` or `+build` tail.
fn is_version(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or("");
    !core.is_empty()
        && core.len() < 64
        && core
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// Validates `condition` against `catalogue`; every problem is a field error under `base`.
pub(crate) fn validate(
    condition: &Value,
    base: &str,
    catalogue: &Catalogue,
    policy: Policy,
    errors: &mut Vec<FieldError>,
) {
    if condition.to_string().len() > MAX_BYTES {
        errors.push(FieldError::new(
            base,
            "too_large",
            "The condition is larger than 16 KiB.",
        ));
        return;
    }
    Checker {
        catalogue,
        policy,
        errors,
    }
    .condition(condition, base, 0);
}

/// Whether `condition` names any PII attribute of the catalogue (at any depth).
pub(crate) fn uses_pii(condition: &Value, catalogue: &Catalogue) -> bool {
    match condition {
        Value::Object(map) => map.iter().any(|(k, v)| match k.as_str() {
            "$and" | "$or" | "$nor" | "$not" => uses_pii(v, catalogue),
            k if k.starts_with('$') => false,
            name => catalogue.get(name).is_some_and(|i| i.pii),
        }),
        Value::Array(items) => items.iter().any(|v| uses_pii(v, catalogue)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(c: &Value) -> Vec<(String, String)> {
        let mut e = Vec::new();
        validate(
            c,
            "/condition",
            &Catalogue::builtin(),
            Policy {
                browser_visible: false,
            },
            &mut e,
        );
        e.into_iter().map(|f| (f.pointer, f.code)).collect()
    }

    #[test]
    fn every_listed_operator_is_known() {
        for op in OPERATORS {
            assert!(op.starts_with('$'));
        }
        assert_eq!(OPERATORS.len(), 24);
    }

    #[test]
    fn versions_and_pointers() {
        assert!(is_version("2.4.1"));
        assert!(is_version("2.4.1-beta+7"));
        assert!(!is_version("v2"));
        assert!(!is_version(""));
        assert_eq!(pointer("/c", "a/b~"), "/c/a~1b~0");
    }

    #[test]
    fn size_and_elem_match_need_lists() {
        assert_eq!(
            run(&json!({"country": {"$size": 1}})),
            vec![("/condition/country/$size".into(), "type_mismatch".into())]
        );
        assert!(run(&json!({"app_version": {"$veq": "1.2"}})).is_empty());
    }

    #[test]
    fn deep_conditions_are_refused() {
        let mut c = json!({"country": "DE"});
        for _ in 0..12 {
            c = json!({"$not": c});
        }
        assert_eq!(run(&c).len(), 1);
    }
}
