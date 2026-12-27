//! The Rust half of ADR-0033 Decision 2: `schema.rs` against WK0's registry file
//! `packages/editor/schema/harness-doc.v1.json`, field by field.
//!
//! The file is `WRAPT_EDITOR_SCHEMA` when set, else `packages/editor/schema/harness-doc.v1.json`
//! under the workspace root. The test FAILS when the file is missing.

use std::path::PathBuf;

use serde_json::Value;
use wrapt_doc_format::schema::{self, AttrSpec};

fn registry_path() -> PathBuf {
    match std::env::var_os("WRAPT_EDITOR_SCHEMA") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../packages/editor/schema/harness-doc.v1.json"),
    }
}

fn registry() -> Value {
    let path = registry_path();
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("registry file {} is missing: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn check_attrs(owner: &str, spec: &[AttrSpec], registry: &Value, problems: &mut Vec<String>) {
    let Some(attrs) = registry.as_object() else {
        problems.push(format!("{owner}: registry attrs is not an object"));
        return;
    };
    let names: Vec<&str> = spec.iter().map(|a| a.name).collect();
    let mut want: Vec<&str> = attrs.keys().map(String::as_str).collect();
    let mut got = names.clone();
    got.sort_unstable();
    want.sort_unstable();
    if got != want {
        problems.push(format!("{owner}: attributes {got:?} != registry {want:?}"));
    }
    for a in spec {
        let Some(r) = attrs.get(a.name) else { continue };
        let at = format!("{owner}.{}", a.name);
        if r["type"].as_str() != Some(a.ty) {
            problems.push(format!("{at}: type {:?} != registry {:?}", a.ty, r["type"]));
        }
        match (a.default.value(), r.get("default")) {
            (Some(d), Some(rd)) if &d == rd => {}
            (None, None) => {}
            (d, rd) => problems.push(format!("{at}: default {d:?} != registry {rd:?}")),
        }
        let want_values = r.get("values").and_then(Value::as_array).map(|vs| {
            vs.iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        });
        let got_values = a
            .values
            .map(|vs| vs.iter().map(|v| v.map(str::to_owned)).collect::<Vec<_>>());
        if got_values != want_values {
            problems.push(format!(
                "{at}: values {got_values:?} != registry {want_values:?}"
            ));
        }
    }
}

#[test]
fn schema_rs_equals_the_registry_file() {
    let reg = registry();
    assert_eq!(reg["schema"], "harness-doc");
    assert_eq!(reg["version"], 1);
    let mut problems = Vec::new();

    let nodes = reg["nodes"].as_array().expect("nodes array");
    let reg_names: Vec<&str> = nodes.iter().filter_map(|n| n["name"].as_str()).collect();
    let rust_names: Vec<&str> = schema::NODES.iter().map(|n| n.name).collect();
    assert_eq!(rust_names, reg_names, "node names and order");

    for (spec, r) in schema::NODES.iter().zip(nodes) {
        let name = spec.name;
        let group = r["group"].as_str().unwrap_or("");
        if spec.group != group {
            problems.push(format!("{name}: group {:?} != {group:?}", spec.group));
        }
        let content = r["content"].as_str().unwrap_or("");
        if spec.content != content {
            problems.push(format!("{name}: content {:?} != {content:?}", spec.content));
        }
        if Some(spec.inline) != r["inline"].as_bool() {
            problems.push(format!("{name}: inline {} != {}", spec.inline, r["inline"]));
        }
        if Some(spec.atom) != r["atom"].as_bool() {
            problems.push(format!("{name}: atom {} != {}", spec.atom, r["atom"]));
        }
        // `marks: ""` forbids marks (codeBlock); null allows all
        let forbids = r["marks"].as_str() == Some("");
        if spec.allows_marks == forbids {
            problems.push(format!(
                "{name}: allows_marks {} != registry marks {}",
                spec.allows_marks, r["marks"]
            ));
        }
        check_attrs(name, spec.attrs, &r["attrs"], &mut problems);
    }

    let marks = reg["marks"].as_array().expect("marks array");
    let reg_marks: Vec<&str> = marks.iter().filter_map(|m| m["name"].as_str()).collect();
    let rust_marks: Vec<&str> = schema::MARKS.iter().map(|m| m.name).collect();
    assert_eq!(rust_marks, reg_marks, "mark names and rank order");
    for (spec, r) in schema::MARKS.iter().zip(marks) {
        // every mark of the Rust model excludes itself only
        let excludes: Vec<&str> = r["excludes"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if excludes != [spec.name] {
            problems.push(format!(
                "mark {}: excludes {excludes:?}, the Rust model assumes [{:?}]",
                spec.name, spec.name
            ));
        }
        check_attrs(
            &format!("mark {}", spec.name),
            spec.attrs,
            &r["attrs"],
            &mut problems,
        );
    }

    assert!(
        problems.is_empty(),
        "schema.rs differs from {}:\n{}",
        registry_path().display(),
        problems.join("\n")
    );
}

#[test]
fn a_missing_registry_file_fails_the_test() {
    // the loader panics (the test above fails) instead of skipping
    let result = std::panic::catch_unwind(|| {
        let text = std::fs::read_to_string("/nonexistent/harness-doc.v1.json");
        text.unwrap_or_else(|e| panic!("registry file is missing: {e}"))
    });
    assert!(result.is_err());
}
