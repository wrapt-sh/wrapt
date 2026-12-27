//! The marketplace JSON Schema and the typed parser must accept and reject the same documents.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use serde_json::Value;
use wrapt_plugin_sdk::MARKETPLACE_SCHEMA_JSON;
use wrapt_plugin_sdk::marketplace;

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/marketplace")
        .join(name)
}

fn fixtures(name: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = fs::read_dir(dir(name))
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (
                p.file_stem().unwrap().to_string_lossy().into_owned(),
                fs::read_to_string(&p).unwrap(),
            )
        })
        .collect();
    out.sort();
    assert!(!out.is_empty(), "no fixtures in {name}");
    out
}

fn validator() -> jsonschema::Validator {
    let schema: Value = serde_json::from_str(MARKETPLACE_SCHEMA_JSON).unwrap();
    jsonschema::validator_for(&schema).unwrap()
}

#[test]
fn the_schema_is_draft_2020_12_closed_and_on_disk() {
    let schema: Value = serde_json::from_str(MARKETPLACE_SCHEMA_JSON).unwrap();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(schema["additionalProperties"], false);
    let on_disk = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("schema/wrapt-marketplace.schema.json"),
    )
    .unwrap();
    assert_eq!(on_disk, MARKETPLACE_SCHEMA_JSON);
}

#[test]
fn good_fixtures_pass_both() {
    let v = validator();
    for (name, text) in fixtures("good") {
        let doc: Value = serde_json::from_str(&text).unwrap();
        let errs: Vec<String> = v.iter_errors(&doc).map(|e| e.to_string()).collect();
        assert!(errs.is_empty(), "schema rejects good/{name}: {errs:?}");
        marketplace::parse(&text).unwrap_or_else(|e| panic!("parser rejects good/{name}: {e}"));
    }
}

#[test]
fn bad_schema_fixtures_fail_both() {
    let v = validator();
    for (name, text) in fixtures("bad/schema") {
        let doc: Value = serde_json::from_str(&text).unwrap();
        assert!(!v.is_valid(&doc), "schema accepts bad/schema/{name}");
        assert!(
            marketplace::parse(&text).is_err(),
            "parser accepts bad/schema/{name}"
        );
    }
}

#[test]
fn bad_semantic_fixtures_pass_the_schema_and_fail_the_parser() {
    let v = validator();
    for (name, text) in fixtures("bad/semantic") {
        let doc: Value = serde_json::from_str(&text).unwrap();
        let errs: Vec<String> = v.iter_errors(&doc).map(|e| e.to_string()).collect();
        assert!(
            errs.is_empty(),
            "bad/semantic/{name} must be schema-valid: {errs:?}"
        );
        assert!(
            marketplace::parse(&text).is_err(),
            "parser accepts bad/semantic/{name}"
        );
    }
}

/// Absent fields are omitted, never written as `null`; what the model writes passes the schema
/// and reads back to the same index.
#[test]
fn serialised_good_fixtures_validate_and_round_trip() {
    let v = validator();
    for (name, text) in fixtures("good") {
        let m = marketplace::parse(&text).unwrap();
        let out = serde_json::to_value(&m).unwrap();
        let errors: Vec<String> = v.iter_errors(&out).map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "{name}: {errors:?}\n{out}");
        assert!(!out.to_string().contains("null"), "{name}: {out}");
        assert_eq!(m, marketplace::parse(&out.to_string()).unwrap(), "{name}");
    }
}
