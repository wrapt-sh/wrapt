//! One-release shims for manifests and indexes written before the Wrapt rename (ADR-0124): the
//! wire key `compat.workplace` still validates next to `compat.wrapt`, the serializer keeps the
//! old key, and the old reserved id stays reserved.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use serde_json::{Value, json};
use wrapt_plugin_sdk::manifest::{self, ManifestError};
use wrapt_plugin_sdk::{MARKETPLACE_SCHEMA_JSON, SCHEMA_JSON, marketplace};

fn pre_sweep(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pre-sweep")
        .join(name)
}

fn plugin_schema() -> jsonschema::Validator {
    jsonschema::validator_for(&serde_json::from_str::<Value>(SCHEMA_JSON).unwrap()).unwrap()
}

fn market_schema() -> jsonschema::Validator {
    jsonschema::validator_for(&serde_json::from_str::<Value>(MARKETPLACE_SCHEMA_JSON).unwrap())
        .unwrap()
}

/// The pre-sweep manifest bytes with the `compat` object replaced.
fn with_compat(compat: &Value) -> Value {
    let mut doc: Value =
        serde_json::from_str(&std::fs::read_to_string(pre_sweep("native.json")).unwrap()).unwrap();
    doc["compat"] = compat.clone();
    doc
}

#[test]
fn a_manifest_written_before_the_sweep_parses_and_validates() {
    let bytes = std::fs::read_to_string(pre_sweep("native.json")).unwrap();
    assert!(bytes.contains("\"workplace\": \">=1.0, <2\""), "old bytes");
    let m = manifest::parse(&bytes).unwrap();
    assert!(m.compat.wrapt.matches(&"1.5.0".parse().unwrap()));
    let doc: Value = serde_json::from_str(&bytes).unwrap();
    assert!(plugin_schema().is_valid(&doc), "the published schema too");
}

#[test]
fn the_wrapt_compat_key_is_accepted_too() {
    let doc = with_compat(&json!({"wrapt": ">=1.0, <2", "plugin_api": "1"}));
    assert!(plugin_schema().is_valid(&doc));
    let m = manifest::parse(&doc.to_string()).unwrap();
    assert!(m.compat.wrapt.matches(&"1.5.0".parse().unwrap()));
}

#[test]
fn exactly_one_compat_key_is_required() {
    let both = with_compat(&json!({"wrapt": ">=1", "workplace": ">=1", "plugin_api": "1"}));
    assert!(!plugin_schema().is_valid(&both));
    assert!(manifest::parse(&both.to_string()).is_err());
    let neither = with_compat(&json!({"plugin_api": "1"}));
    assert!(!plugin_schema().is_valid(&neither));
    assert!(manifest::parse(&neither.to_string()).is_err());
}

#[test]
fn the_serializer_keeps_the_old_wire_key() {
    let bytes = std::fs::read_to_string(pre_sweep("native.json")).unwrap();
    let m = manifest::parse(&bytes).unwrap();
    let out = serde_json::to_value(&m).unwrap();
    assert_eq!(out["compat"]["workplace"], ">=1.0, <2");
    assert!(out["compat"].get("wrapt").is_none());
    assert!(manifest::parse(&out.to_string()).is_ok());
}

#[test]
fn the_old_reserved_plugin_id_stays_reserved() {
    for id in ["wrapt", "workplace"] {
        let mut doc: Value =
            serde_json::from_str(&std::fs::read_to_string(pre_sweep("native.json")).unwrap())
                .unwrap();
        doc["plugin"]["id"] = json!(id);
        assert!(
            matches!(manifest::parse(&doc.to_string()), Err(ManifestError::ReservedId(r)) if r == id),
            "{id}"
        );
    }
}

#[test]
fn an_index_written_before_the_sweep_parses_and_validates() {
    let text = std::fs::read_to_string(pre_sweep("marketplace-full.json")).unwrap();
    assert!(text.contains("\"workplace\": \">=1.0, <2\""), "old bytes");
    assert!(marketplace::parse(&text).is_ok());
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert!(market_schema().is_valid(&doc));
}

#[test]
fn the_old_marketplace_id_stays_reserved_and_the_old_file_names_are_looked_up_second() {
    let mut doc: Value =
        serde_json::from_str(&std::fs::read_to_string(pre_sweep("marketplace-full.json")).unwrap())
            .unwrap();
    for id in ["wrapt", "workplace"] {
        doc["marketplace"]["id"] = json!(id);
        assert!(marketplace::parse(&doc.to_string()).is_err(), "{id}");
    }
    assert_eq!(
        marketplace::LOOKUP_FILE_NAMES,
        ["wrapt-marketplace.json", "workplace-marketplace.json"]
    );
    assert_eq!(
        marketplace::LOOKUP_SIGNATURE_FILE_NAMES,
        [
            "wrapt-marketplace.json.sig",
            "workplace-marketplace.json.sig"
        ]
    );
    assert_eq!(
        manifest::LOOKUP_FILE_NAMES,
        ["wrapt-plugin.json", "workplace-plugin.json"]
    );
}
