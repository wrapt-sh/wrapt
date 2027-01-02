//! The JSON Schema and the typed parser must accept and reject the same documents.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use serde_json::Value;
use wrapt_plugin_sdk::SCHEMA_JSON;
use wrapt_plugin_sdk::manifest::{self, Options};

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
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
    out
}

fn validator() -> jsonschema::Validator {
    let schema: Value = serde_json::from_str(SCHEMA_JSON).unwrap();
    jsonschema::validator_for(&schema).unwrap()
}

/// Rules the schema cannot express: the reservation of first-party ids depends on a flag the
/// validator gets, not on the document. The parser refuses these; the schema accepts them.
const PARSER_ONLY: &[&str] = &[
    "reserved-id",
    "reserved-id-wrapt",
    "harness-duplicate-step-id",
    "harness-duplicate-hook",
    "harness-secret-literal",
    "harness-secret-name",
    "harness-dangling-credential",
    "harness-dangling-repository-key",
    // Whether a manifest is first-party depends on a flag the validator gets, not the document.
    "foundation-third-party",
    // They compare a declaration with the plugin's id, tier, dependencies or permissions, or
    // with another declaration.
    "directory-foreign-kind",
    "directory-foreign-attribute",
    "directory-foreign-section",
    "directory-no-edge",
    "directory-section-not-extended",
    "directory-kind-on-service",
    "directory-class-not-requested",
    "directory-duplicate-key",
    "directory-select-without-choices",
    "directory-format-without-part",
    "directory-foreign-source",
    "directory-source-on-service",
    "directory-source-class-not-requested",
    // They compare a name or a version with the plugin's own.
    "process-oldest-program-newer",
    "process-foreign-link-kind",
    "process-websocket-elsewhere",
    "process-foreign-event",
    "process-foreign-job",
    "process-foreign-tool",
    "process-foreign-toolset",
    "process-tool-without-own-scope",
    "process-tool-foreign-scope",
    "process-tool-foreign-class",
    "process-tool-writes-without-right",
    "process-tool-no-agent-has",
    "service-tool-scopes",
    "process-foreign-setting",
    "process-foreign-contract",
    "process-uses-own-setting",
    "process-foreign-admin-scope",
    "process-plugins-scope",
];

#[test]
fn the_schema_is_draft_2020_12_and_closed() {
    let schema: Value = serde_json::from_str(SCHEMA_JSON).unwrap();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(schema["additionalProperties"], false);
    let on_disk = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("schema/wrapt-plugin.schema.json"),
    )
    .unwrap();
    assert_eq!(on_disk, SCHEMA_JSON);
}

#[test]
fn good_fixtures_pass_both() {
    let v = validator();
    for (name, text) in fixtures("good") {
        let doc: Value = serde_json::from_str(&text).unwrap();
        let errs: Vec<String> = v.iter_errors(&doc).map(|e| e.to_string()).collect();
        assert!(errs.is_empty(), "schema rejects good/{name}: {errs:?}");
        manifest::parse(&text).unwrap_or_else(|e| panic!("parser rejects good/{name}: {e}"));
    }
}

#[test]
fn first_party_fixtures_pass_the_schema_and_the_flagged_parser() {
    let v = validator();
    for (name, text) in fixtures("first-party") {
        let doc: Value = serde_json::from_str(&text).unwrap();
        assert!(v.is_valid(&doc), "schema rejects first-party/{name}");
        manifest::parse_with(&text, &Options { first_party: true }).unwrap();
    }
}

#[test]
fn bad_fixtures_fail_both_except_the_documented_parser_only_rules() {
    let v = validator();
    for (name, text) in fixtures("bad") {
        let doc: Value = serde_json::from_str(&text).unwrap();
        let parser_rejects = manifest::parse(&text).is_err();
        let schema_rejects = !v.is_valid(&doc);
        assert!(parser_rejects, "parser accepts bad/{name}");
        if PARSER_ONLY.contains(&name.as_str()) {
            assert!(
                !schema_rejects,
                "bad/{name} is listed as parser-only but the schema rejects it"
            );
        } else {
            assert!(schema_rejects, "schema accepts bad/{name}");
        }
    }
}

/// ADR-0115 section 4: absent fields are omitted, never written as `null`. What the typed model
/// writes must pass the schema and read back to the same manifest.
#[test]
fn serialised_good_fixtures_validate_and_round_trip() {
    let v = validator();
    for (name, text) in fixtures("good") {
        let m = manifest::parse_with(&text, &Options { first_party: false }).unwrap();
        let out = serde_json::to_value(&m).unwrap();
        let errors: Vec<String> = v.iter_errors(&out).map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "{name}: {errors:?}\n{out}");
        assert!(!out.to_string().contains("null"), "{name}: {out}");
        let again =
            manifest::parse_with(&out.to_string(), &Options { first_party: false }).unwrap();
        assert_eq!(m, again, "{name}: round trip");
    }
}

#[test]
fn serialised_first_party_fixtures_validate_and_round_trip() {
    let v = validator();
    for (name, text) in fixtures("first-party") {
        let m = manifest::parse_with(&text, &Options { first_party: true }).unwrap();
        let out = serde_json::to_value(&m).unwrap();
        let errors: Vec<String> = v.iter_errors(&out).map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "{name}: {errors:?}\n{out}");
        let again = manifest::parse_with(&out.to_string(), &Options { first_party: true }).unwrap();
        assert_eq!(m, again, "{name}: round trip");
    }
}
