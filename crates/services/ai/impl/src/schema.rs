//! Provider-compatible schema projection and full client validation (plan D6).

use std::collections::{BTreeMap, BTreeSet};

use schemars::Schema;
use serde_json::Value;

/// Safe schema errors never contain instance values or raw validator messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// A reference points back to an active schema.
    #[error("recursive JSON schema is unsupported")]
    Recursive,
    /// A reference is unresolved or requires an external schema.
    #[error("JSON schema reference must resolve within the schema")]
    InvalidReference,
    /// The full client schema could not be compiled.
    #[error("invalid JSON schema")]
    InvalidSchema,
}

/// Projects a nonrecursive full schema to the API's supported subset.
/// Literal JSON in annotations, enums and constants is preserved unchanged.
///
/// # Errors
/// A recursive or unresolved reference; external references are never fetched.
pub fn api_schema(schema: &Schema) -> Result<Value, SchemaError> {
    let mut value = schema.as_value().clone();
    let mut anchors = BTreeMap::new();
    collect_anchors(&value, "", &mut anchors);
    check_references(
        &value,
        &value,
        "",
        &anchors,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    )?;
    transform(&mut value);
    Ok(value)
}

/// A compiled full schema; only instance paths and keywords leave this wrapper.
pub struct Validator {
    inner: jsonschema::Validator,
}

impl std::fmt::Debug for Validator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Validator").finish_non_exhaustive()
    }
}

impl Validator {
    /// Compiles the original schema, retaining constraints removed from the API projection.
    ///
    /// # Errors
    /// An invalid schema or a nonlocal/unresolved reference, without raw diagnostics.
    pub fn compile(schema: &Schema) -> Result<Self, SchemaError> {
        // Check references before compilation so no resolver can make network requests.
        api_schema(schema)?;
        let inner = jsonschema::options()
            .should_validate_formats(true)
            .build(schema.as_value())
            .map_err(|_| SchemaError::InvalidSchema)?;
        Ok(Self { inner })
    }

    /// Checks a result using the original schema.
    ///
    /// # Errors
    /// Sorted, deduplicated `instance path: keyword` diagnostics, never rejected values.
    pub fn validate(&self, value: &Value) -> Result<(), Vec<String>> {
        let errors: BTreeSet<_> = self
            .inner
            .iter_errors(value)
            .map(|error| {
                let path = error.instance_path().as_str();
                format!(
                    "{}: {}",
                    if path.is_empty() { "/" } else { path },
                    error.kind().keyword()
                )
            })
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.into_iter().collect())
        }
    }
}

const REMOVED: &[&str] = &[
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "maxItems",
    "pattern",
];
const FORMATS: &[&str] = &[
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "uri",
    "ipv4",
    "ipv6",
    "uuid",
];

// Walk schema positions only: a property literally named `minimum` and a constant
// containing `type: object` must not be treated as schema keywords.
const MAP_SCHEMAS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
const SINGLE_SCHEMAS: &[&str] = &[
    "additionalProperties",
    "additionalItems",
    "contains",
    "not",
    "if",
    "then",
    "else",
    "propertyNames",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
];
const ARRAY_SCHEMAS: &[&str] = &["anyOf", "allOf", "oneOf", "prefixItems"];

fn children<'a>(schema: &'a Value, path: &str) -> Vec<(String, &'a Value)> {
    let mut children = Vec::new();
    for &keyword in MAP_SCHEMAS {
        if let Some(map) = schema.get(keyword).and_then(Value::as_object) {
            children.extend(
                map.iter().map(|(key, value)| {
                    (format!("{path}/{keyword}/{}", pointer_escape(key)), value)
                }),
            );
        }
    }
    for &keyword in SINGLE_SCHEMAS {
        if let Some(value) = schema.get(keyword) {
            children.push((format!("{path}/{keyword}"), value));
        }
    }
    for &keyword in ARRAY_SCHEMAS.iter().chain(["items"].iter()) {
        if let Some(value) = schema.get(keyword) {
            if let Some(array) = value.as_array() {
                children.extend(
                    array
                        .iter()
                        .enumerate()
                        .map(|(i, value)| (format!("{path}/{keyword}/{i}"), value)),
                );
            } else if keyword == "items" {
                children.push((format!("{path}/{keyword}"), value));
            }
        }
    }
    if let Some(map) = schema.get("dependencies").and_then(Value::as_object) {
        children.extend(
            map.iter()
                .filter(|(_, v)| !v.is_array())
                .map(|(key, value)| {
                    (
                        format!("{path}/dependencies/{}", pointer_escape(key)),
                        value,
                    )
                }),
        );
    }
    children
}

fn pointer_escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn collect_anchors(schema: &Value, path: &str, anchors: &mut BTreeMap<String, String>) {
    for keyword in ["$anchor", "$dynamicAnchor"] {
        if let Some(name) = schema.get(keyword).and_then(Value::as_str) {
            anchors.insert(format!("#{name}"), path.to_owned());
        }
    }
    for (path, child) in children(schema, path) {
        collect_anchors(child, &path, anchors);
    }
}

fn check_references(
    root: &Value,
    schema: &Value,
    path: &str,
    anchors: &BTreeMap<String, String>,
    active: &mut BTreeSet<String>,
    done: &mut BTreeSet<String>,
) -> Result<(), SchemaError> {
    if done.contains(path) {
        return Ok(());
    }
    if !active.insert(path.to_owned()) {
        return Err(SchemaError::Recursive);
    }
    for keyword in ["$ref", "$dynamicRef", "$recursiveRef"] {
        if let Some(reference) = schema.get(keyword) {
            let reference = reference.as_str().ok_or(SchemaError::InvalidReference)?;
            let target_path = if reference == "#" {
                ""
            } else if let Some(pointer) = reference.strip_prefix('#').filter(|s| s.starts_with('/'))
            {
                pointer
            } else {
                anchors
                    .get(reference)
                    .map(String::as_str)
                    .ok_or(SchemaError::InvalidReference)?
            };
            let target = root
                .pointer(target_path)
                .ok_or(SchemaError::InvalidReference)?;
            if !target.is_object() && !target.is_boolean() {
                return Err(SchemaError::InvalidReference);
            }
            check_references(root, target, target_path, anchors, active, done)?;
        }
    }
    for (path, child) in children(schema, path) {
        check_references(root, child, &path, anchors, active, done)?;
    }
    active.remove(path);
    done.insert(path.to_owned());
    Ok(())
}

fn transform(schema: &mut Value) {
    let Some(map) = schema.as_object_mut() else {
        return;
    };
    for &keyword in REMOVED {
        map.remove(keyword);
    }
    if map
        .get("minItems")
        .is_some_and(|v| v.as_u64().is_none_or(|n| n > 1))
    {
        map.remove("minItems");
    }
    if map
        .get("format")
        .is_some_and(|v| v.as_str().is_none_or(|f| !FORMATS.contains(&f)))
    {
        map.remove("format");
    }
    for &keyword in MAP_SCHEMAS {
        if let Some(children) = map.get_mut(keyword).and_then(Value::as_object_mut) {
            for child in children.values_mut() {
                transform(child);
            }
        }
    }
    for &keyword in SINGLE_SCHEMAS {
        if let Some(child) = map.get_mut(keyword) {
            transform(child);
        }
    }
    for &keyword in ARRAY_SCHEMAS.iter().chain(["items"].iter()) {
        if let Some(child) = map.get_mut(keyword) {
            if let Some(children) = child.as_array_mut() {
                for child in children {
                    transform(child);
                }
            } else if keyword == "items" {
                transform(child);
            }
        }
    }
    if let Some(dependencies) = map.get_mut("dependencies").and_then(Value::as_object_mut) {
        for child in dependencies.values_mut().filter(|v| !v.is_array()) {
            transform(child);
        }
    }
    let object_type = map.get("type").is_some_and(|v| {
        v == "object"
            || v.as_array()
                .is_some_and(|types| types.iter().any(|t| t == "object"))
    });
    if object_type
        || map.contains_key("properties")
        || map.contains_key("patternProperties")
        || map.contains_key("additionalProperties")
    {
        map.insert("additionalProperties".into(), Value::Bool(false));
    }
}
