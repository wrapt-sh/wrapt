//! Validation of a document against `harness-doc` v1 (the Rust twin of WK0's `validateDoc`):
//! the root is a `doc`; every node, mark and attribute is known and of its registered type;
//! `file_id` is a UUID; every node sits where the content expressions allow it. Unknown content is
//! rejected, never dropped.

use serde_json::{Map, Value};

use crate::grammar::is_uuid;
use crate::model::Node;
use crate::schema::{self, AttrSpec, NodeSpec};

/// Why a document is not valid `harness-doc` v1. The message names the offending node type, mark
/// or attribute and where it is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ValidationError(pub String);

fn fail<T>(message: String) -> Result<T, ValidationError> {
    Err(ValidationError(message))
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn check_attrs(
    place: &str,
    attrs: &Map<String, Value>,
    spec: &[AttrSpec],
) -> Result<(), ValidationError> {
    for key in attrs.keys() {
        if !spec.iter().any(|a| a.name == key) {
            return fail(format!("{place}: unknown attribute \"{key}\""));
        }
    }
    for def in spec {
        let Some(value) = attrs.get(def.name) else {
            if def.default.value().is_none() {
                return fail(format!(
                    "{place}: missing required attribute \"{}\"",
                    def.name
                ));
            }
            continue;
        };
        if !def.ty.split('|').any(|t| t == kind_of(value)) {
            return fail(format!(
                "{place}: attribute \"{}\" must be {}, got {value}",
                def.name, def.ty
            ));
        }
        if let Some(values) = def.values {
            let ok = values.iter().any(|allowed| match (allowed, value) {
                (None, Value::Null) => true,
                (Some(a), Value::String(s)) => a == s,
                _ => false,
            });
            if !ok {
                return fail(format!(
                    "{place}: attribute \"{}\" must be one of {:?}, got {value}",
                    def.name,
                    values.iter().flatten().collect::<Vec<_>>()
                ));
            }
        }
        if def.name == "file_id" && !value.as_str().is_some_and(is_uuid) {
            return fail(format!(
                "{place}: attribute \"file_id\" must be a UUID, got {value}"
            ));
        }
    }
    Ok(())
}

fn check_shape(
    node: &Node,
    path: &str,
    parent: Option<&NodeSpec>,
) -> Result<&'static NodeSpec, ValidationError> {
    let Some(spec) = schema::node_spec(&node.r#type) else {
        return fail(format!("{path}: unknown node type \"{}\"", node.r#type));
    };
    let place = format!("{path} ({})", node.r#type);
    check_attrs(&place, &node.attrs, spec.attrs)?;
    if !node.marks.is_empty() {
        if !spec.inline {
            return fail(format!("{place}: marks are only allowed on inline nodes"));
        }
        if parent.is_some_and(|p| !p.allows_marks) {
            return fail(format!(
                "{place}: marks are not allowed inside {}",
                parent.map_or("", |p| p.name)
            ));
        }
    }
    for mark in &node.marks {
        let Some(mark_spec) = schema::mark_spec(&mark.r#type) else {
            return fail(format!("{place}: unknown mark \"{}\"", mark.r#type));
        };
        check_attrs(
            &format!("{place} mark \"{}\"", mark.r#type),
            &mark.attrs,
            mark_spec.attrs,
        )?;
    }
    if spec.name == "text" {
        if node.text.as_deref().is_none_or(str::is_empty) {
            return fail(format!("{place}: a text node needs non-empty text"));
        }
        if !node.content.is_empty() {
            return fail(format!("{place}: a text node has no content"));
        }
    } else if node.text.is_some() {
        return fail(format!("{place}: only text nodes carry text"));
    }
    for (i, child) in node.content.iter().enumerate() {
        check_shape(child, &format!("{path}/{}[{i}]", node.r#type), Some(spec))?;
    }
    Ok(spec)
}

fn check_content(node: &Node, path: &str) -> Result<(), ValidationError> {
    let Some(spec) = schema::node_spec(&node.r#type) else {
        return Ok(());
    };
    let children: Vec<&'static NodeSpec> = node
        .content
        .iter()
        .filter_map(|c| schema::node_spec(&c.r#type))
        .collect();
    if let Err(at) = schema::match_content(spec, &children) {
        return match node.content.get(at) {
            Some(child) => fail(format!(
                "{path} ({}): {} is not allowed at position {at}; content must be \"{}\"",
                node.r#type, child.r#type, spec.content
            )),
            None => fail(format!(
                "{path} ({}): content is incomplete; it must be \"{}\"",
                node.r#type, spec.content
            )),
        };
    }
    for (i, child) in node.content.iter().enumerate() {
        check_content(child, &format!("{path}/{}[{i}]", node.r#type))?;
    }
    Ok(())
}

/// Validates `doc` against `harness-doc` v1.
///
/// # Errors
/// The first problem found, naming the unknown node, mark or attribute, the misplaced node or the
/// invalid `file_id`.
pub fn validate(doc: &Node) -> Result<(), ValidationError> {
    if doc.r#type != "doc" {
        return fail("the root node must have type \"doc\"".to_owned());
    }
    check_shape(doc, "doc", None)?;
    check_content(doc, "doc")
}
