//! The exported protocol schema (KR8 plan D4).
//!
//! `cargo xtask ws-schema` writes [`render`]'s output to `crates/platform/realtime/ws-schema.json`.
//! The SPA's realtime client is checked against that file by a drift test in `@wrapt/api-client`.
//!
//! Shape: a JSON Schema 2020-12 document whose `$defs` hold `ClientFrame` and `ServerFrame` (a
//! `oneOf` with one branch per `t`; the `system` branch refers to `SystemBody`, a `oneOf` with
//! one branch per `kind`) and their parts. Optional fields are absent from `required` and are
//! never `null`, because the server omits them. The `x-` keys carry what JSON Schema cannot:
//! close codes, error codes, resync reasons and limits.

use schemars::{SchemaGenerator, generate::SchemaSettings};
use serde_json::{Map, Value, json};

use crate::protocol::{
    ClientFrame, CloseCode, ErrorCode, MAX_SUBSCRIPTIONS, ResyncReason, ServerFrame,
};

/// The `$schema` of the document.
pub const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// The root document.
#[must_use]
pub fn document() -> Value {
    let mut generator = SchemaGenerator::new(SchemaSettings::draft2020_12());
    // Both are referenceable, so they land in the definitions.
    let _ = generator.subschema_for::<ClientFrame>();
    let _ = generator.subschema_for::<ServerFrame>();
    let mut defs = Value::Object(generator.take_definitions(true));
    drop_optional_null(&mut defs);

    let close_codes: Map<String, Value> = CloseCode::ALL
        .iter()
        .map(|c| (c.name().to_owned(), json!(c.code())))
        .collect();
    let mut root = Map::new();
    root.insert("$schema".into(), json!(DIALECT));
    root.insert("title".into(), json!("Wrapt realtime protocol (ADR-0005)"));
    root.insert("$defs".into(), defs);
    root.insert("x-close-codes".into(), Value::Object(close_codes));
    root.insert(
        "x-error-codes".into(),
        json!(ErrorCode::ALL.map(ErrorCode::as_str)),
    );
    root.insert(
        "x-resync-reasons".into(),
        json!(ResyncReason::ALL.map(ResyncReason::as_str)),
    );
    root.insert(
        "x-limits".into(),
        json!({ "max_subscriptions": MAX_SUBSCRIPTIONS }),
    );
    sorted(Value::Object(root))
}

/// The document as committed: pretty-printed, keys sorted, one final newline.
///
/// # Panics
/// Never in practice: the document is built from valid JSON values.
#[must_use]
#[allow(clippy::expect_used)] // serializing a `Value` cannot fail
pub fn render() -> String {
    let mut text = serde_json::to_string_pretty(&document()).expect("a Value serializes");
    text.push('\n');
    text
}

/// Rebuilds every object with its keys in sorted order, whatever `serde_json`'s map is.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// `schemars` writes an `Option<T>` as `T or null`; the server never sends `null`, it omits the
/// field. Removes `null` from every property that is not required.
fn drop_optional_null(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let required: Vec<String> = map
                .get("required")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(Value::Object(props)) = map.get_mut("properties") {
                for (name, schema) in props.iter_mut() {
                    if !required.contains(name) {
                        strip_null(schema);
                    }
                }
            }
            map.values_mut().for_each(drop_optional_null);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_optional_null),
        _ => {}
    }
}

/// Removes the `null` alternative from one property schema.
fn strip_null(schema: &mut Value) {
    let Value::Object(map) = schema else { return };
    if let Some(Value::Array(types)) = map.get_mut("type") {
        types.retain(|t| t != "null");
        if types.len() == 1 {
            let only = types.remove(0);
            map.insert("type".into(), only);
        }
    }
    if let Some(Value::Array(alternatives)) = map.get_mut("anyOf") {
        alternatives.retain(|a| a != &json!({"type": "null"}));
        if alternatives.len() == 1 {
            let Value::Object(only) = alternatives.remove(0) else {
                return;
            };
            map.remove("anyOf");
            map.extend(only);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn branches<'a>(doc: &'a Value, name: &str) -> &'a Vec<Value> {
        doc["$defs"][name]["oneOf"].as_array().expect("a oneOf")
    }

    fn tags(branches: &[Value]) -> Vec<&str> {
        branches
            .iter()
            .map(|b| b["properties"]["t"]["const"].as_str().expect("a t const"))
            .collect()
    }

    fn assert_sorted(value: &Value) {
        match value {
            Value::Object(map) => {
                let keys: Vec<&String> = map.keys().collect();
                let mut sorted = keys.clone();
                sorted.sort();
                assert_eq!(keys, sorted, "object keys are sorted");
                map.values().for_each(assert_sorted);
            }
            Value::Array(items) => items.iter().for_each(assert_sorted),
            _ => {}
        }
    }

    #[test]
    fn the_root_names_the_dialect_and_the_definitions() {
        let doc = document();
        assert_eq!(
            doc["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        assert!(
            doc["title"]
                .as_str()
                .is_some_and(|t| t.contains("ADR-0005"))
        );
        for name in [
            "ClientFrame",
            "ServerFrame",
            "ChangeFrame",
            "ChangeOp",
            "SystemBody",
            "WireActor",
            "SubSpec",
            "Resume",
            "ResyncReason",
            "ErrorCode",
        ] {
            assert!(doc["$defs"][name].is_object(), "$defs/{name}");
        }
    }

    #[test]
    fn every_frame_type_has_one_branch() {
        let doc = document();
        assert_eq!(
            tags(branches(&doc, "ClientFrame")),
            ["hello", "sub", "unsub", "presence", "ping"]
        );
        assert_eq!(
            tags(branches(&doc, "ServerFrame")),
            [
                "welcome",
                "change",
                "notify",
                "chunk",
                "gap",
                "presence",
                "resync",
                "system",
                "reconnect",
                "error",
                "pong"
            ]
        );
    }

    #[test]
    fn system_frames_have_a_branch_per_kind() {
        let doc = document();
        let kinds: Vec<&str> = doc["$defs"]["SystemBody"]["oneOf"]
            .as_array()
            .expect("oneOf")
            .iter()
            .map(|b| b["properties"]["kind"]["const"].as_str().expect("kind"))
            .collect();
        assert_eq!(kinds, ["release", "maintenance", "move"]);
    }

    #[test]
    fn the_tables_list_codes_reasons_and_limits() {
        let doc = document();
        assert_eq!(
            doc["x-close-codes"],
            json!({
                "auth_ended": 4401, "slow_consumer": 4008, "restart": 1012,
                "unsupported_data": 1003, "policy": 1008, "try_again_later": 1013,
                "going_away": 1001
            })
        );
        assert_eq!(
            doc["x-error-codes"],
            json!([
                "forbidden",
                "invalid_topic",
                "invalid_frame",
                "too_many_subscriptions",
                "duplicate_subscription",
                "unsupported",
                "hello_required"
            ])
        );
        assert_eq!(
            doc["x-resync-reasons"],
            json!([
                "acl_changed",
                "resume_too_old",
                "resume_invalid",
                "notify_lost",
                "graph_changed"
            ])
        );
        assert_eq!(doc["x-limits"], json!({"max_subscriptions": 200}));
    }

    #[test]
    fn the_enum_definitions_match_the_tables() {
        let doc = document();
        let consts = |name: &str| -> Vec<String> {
            doc["$defs"][name]["oneOf"]
                .as_array()
                .expect("oneOf")
                .iter()
                .map(|b| b["const"].as_str().expect("const").to_owned())
                .collect()
        };
        let table = |key: &str| -> Vec<String> {
            doc[key]
                .as_array()
                .expect("array")
                .iter()
                .map(|v| v.as_str().expect("string").to_owned())
                .collect()
        };
        assert_eq!(consts("ErrorCode"), table("x-error-codes"));
        assert_eq!(consts("ResyncReason"), table("x-resync-reasons"));
    }

    #[test]
    fn optional_fields_are_neither_required_nor_nullable() {
        let doc = document();
        let change = &doc["$defs"]["ChangeFrame"];
        let required: Vec<&str> = change["required"]
            .as_array()
            .expect("required")
            .iter()
            .map(|v| v.as_str().expect("string"))
            .collect();
        for optional in ["version", "fields", "causation_id", "client_key", "data"] {
            assert!(!required.contains(&optional), "{optional} is optional");
            assert!(
                !change["properties"][optional].to_string().contains("null"),
                "{optional} is never null on the wire"
            );
        }
        for always in [
            "subs",
            "ref",
            "event_type",
            "op",
            "actor",
            "at",
            "feed_seq",
            "event_id",
        ] {
            assert!(required.contains(&always), "{always} is required");
        }
        assert_eq!(change["properties"]["client_key"]["type"], "string");
        assert_eq!(change["properties"]["fields"]["type"], "array");
        // An optional `$ref` property keeps its reference once `null` is gone.
        let hello = &doc["$defs"]["ClientFrame"]["oneOf"][0];
        assert_eq!(hello["properties"]["resume"]["$ref"], "#/$defs/Resume");
        assert!(!hello["properties"]["resume"].to_string().contains("null"));
    }

    #[test]
    fn the_output_is_deterministic_with_sorted_keys() {
        assert_eq!(render(), render());
        let text = render();
        assert!(text.ends_with("}\n") && !text.ends_with("\n\n"));
        let parsed: Value = serde_json::from_str(&text).expect("valid json");
        assert_sorted(&parsed);
        assert_eq!(parsed, document());
    }
}
