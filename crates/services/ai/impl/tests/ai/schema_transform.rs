#![allow(clippy::unwrap_used)]

use schemars::Schema;
use serde_json::{Value, json};
use wrapt_ai::schema::{Validator, api_schema};

fn schema(value: Value) -> Schema {
    serde_json::from_value(value).unwrap()
}

#[test]
fn strips_every_unsupported_keyword_at_all_schema_depths() {
    let constrained = json!({"type":"string", "minimum":0, "maximum":9, "exclusiveMinimum":0, "exclusiveMaximum":9, "multipleOf":2, "minLength":2, "maxLength":8, "minItems":2, "maxItems":8, "pattern":"^sample$", "format":"unsupported"});
    let original = schema(json!({
        "type":"object", "properties":{"sample":constrained},
        "$defs":{"sample":constrained},
        "anyOf":[constrained], "allOf":[constrained], "oneOf":[constrained],
        "items":constrained, "additionalProperties":true
    }));
    let transformed = api_schema(&original).unwrap();
    for pointer in [
        "/properties/sample",
        "/$defs/sample",
        "/anyOf/0",
        "/allOf/0",
        "/oneOf/0",
        "/items",
    ] {
        assert_eq!(
            transformed.pointer(pointer).unwrap(),
            &json!({"type":"string"}),
            "{pointer}"
        );
    }
    assert_eq!(transformed["additionalProperties"], false);
}

#[test]
fn keeps_only_supported_formats_and_small_min_items() {
    for format in [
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
    ] {
        assert_eq!(
            api_schema(&schema(json!({"type":"string", "format":format}))).unwrap()["format"],
            format
        );
    }
    for min_items in [0, 1, 2] {
        let output = api_schema(&schema(json!({"type":"array", "minItems":min_items}))).unwrap();
        if min_items < 2 {
            assert_eq!(output["minItems"], min_items);
        } else {
            assert!(output.get("minItems").is_none());
        }
    }
}

#[test]
fn every_nested_object_is_closed_without_corrupting_property_names_or_literal_data() {
    let original = schema(json!({
        "type":"object", "properties": {
            "minimum":{"type":"integer", "minimum":1},
            "child":{"properties":{"type":{"type":"string"}}},
            "array":{"type":"array", "items":{"type":["object","null"], "properties":{}}}
        }, "$defs":{"nested":{"type":"object", "additionalProperties":{"type":"string"}}},
        "anyOf":[{"type":"object"}], "allOf":[{"type":"object"}],
        "const":{"minimum":3, "type":"object"}, "default":{"pattern":"literal"}
    }));
    let output = api_schema(&original).unwrap();
    for pointer in [
        "",
        "/properties/child",
        "/properties/array/items",
        "/$defs/nested",
        "/anyOf/0",
        "/allOf/0",
    ] {
        assert_eq!(
            output.pointer(pointer).unwrap()["additionalProperties"],
            false,
            "{pointer}"
        );
    }
    assert_eq!(output["properties"]["minimum"], json!({"type":"integer"}));
    assert_eq!(output["const"], json!({"minimum":3, "type":"object"}));
    assert_eq!(output["default"], json!({"pattern":"literal"}));
}

#[test]
fn refuses_direct_indirect_and_nested_ref_cycles_but_allows_reuse() {
    for value in [
        json!({"$ref":"#"}),
        json!({"$defs":{"A":{"$ref":"#/$defs/B"}, "B":{"$ref":"#/$defs/A"}}}),
        json!({"type":"object", "properties":{"next":{"anyOf":[{"$ref":"#"}, {"type":"null"}]}}}),
        json!({"$defs":{"Node":{"type":"object", "properties":{"next":{"$ref":"#/$defs/Node"}}}}}),
    ] {
        assert!(api_schema(&schema(value)).is_err());
    }
    let reusable = schema(
        json!({"type":"object", "$defs":{"A":{"type":"string", "minLength":2}}, "properties":{"a":{"$ref":"#/$defs/A"}, "b":{"$ref":"#/$defs/A"}}}),
    );
    assert!(api_schema(&reusable).is_ok());
    let escaped = schema(json!({"$defs":{"a/b":{"type":"string"}}, "$ref":"#/$defs/a~1b"}));
    assert!(api_schema(&escaped).is_ok());
}

#[test]
fn full_client_validation_catches_stripped_constraints_with_safe_diagnostics() {
    let original = schema(
        json!({"type":"object", "properties":{"count":{"type":"integer", "minimum":5}, "answer":{"type":"string", "pattern":"^fictional$"}}, "required":["count","answer"]}),
    );
    let output = api_schema(&original).unwrap();
    let value = json!({"count":2,"answer":"PRIVATE_CANARY"});
    assert!(jsonschema::validator_for(&output).unwrap().is_valid(&value));
    let validator = Validator::compile(&original).unwrap();
    let errors = validator.validate(&value).unwrap_err();
    assert!(errors.contains(&"/count: minimum".to_string()));
    assert!(errors.contains(&"/answer: pattern".to_string()));
    assert!(!format!("{errors:?}").contains("PRIVATE_CANARY"));
    validator
        .validate(&json!({"count":5,"answer":"fictional"}))
        .unwrap();
}

#[test]
fn invalid_schema_and_unresolved_refs_fail_without_source_values() {
    let invalid = schema(json!({"type":"PRIVATE_CANARY"}));
    let error = Validator::compile(&invalid).err().unwrap();
    assert!(!format!("{error:?} {error}").contains("PRIVATE_CANARY"));
    assert!(api_schema(&schema(json!({"$ref":"#/$defs/missing"}))).is_err());
}

#[test]
fn client_validation_enforces_formats_that_were_stripped_for_the_api() {
    let original = schema(json!({"type":"string", "format":"regex"}));
    assert!(api_schema(&original).unwrap().get("format").is_none());
    let validator = Validator::compile(&original).unwrap();
    assert_eq!(
        validator.validate(&json!("[")),
        Err(vec!["/: format".into()])
    );
    validator.validate(&json!("^sample$")).unwrap();
}
