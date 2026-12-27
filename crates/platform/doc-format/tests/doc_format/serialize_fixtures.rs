//! WK0's golden fixtures (`packages/editor/fixtures/markdown`): the contract of Wrapt Markdown
//! that the TypeScript and Rust converters both run. Here: `canonicalize(expected) = expected`,
//! `serialize(expected) = canonical.md` byte for byte and, for cases with an `input.json`,
//! `canonicalize(input) = expected` and `serialize(input) = canonical.md`.
//!
//! The directory is `WRAPT_EDITOR_FIXTURES` when set, else `packages/editor/fixtures/markdown`
//! under the workspace root. The test fails when the directory is missing or has no cases.
#![allow(clippy::print_stdout)]

use std::fs;
use std::path::PathBuf;

use wrapt_doc_format::{Node, SerializeOptions, canonicalize, serialize, validate};

fn fixtures_dir() -> PathBuf {
    match std::env::var_os("WRAPT_EDITOR_FIXTURES") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../packages/editor/fixtures/markdown"),
    }
}

fn read(path: &PathBuf) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn parse(path: &PathBuf) -> Node {
    Node::from_json(&read(path)).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn every_golden_case_canonicalizes_and_serializes_byte_for_byte() {
    let dir = fixtures_dir();
    let entries = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("fixtures directory {} is missing: {e}", dir.display()));
    let mut cases: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no fixture cases in {}", dir.display());

    let mut ran = Vec::new();
    let mut failures = Vec::new();
    for case in &cases {
        let name = case
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let expected = parse(&case.join("expected.json"));
        let canonical_md = read(&case.join("canonical.md"));
        let mut problems = Vec::new();
        if let Err(e) = validate(&expected) {
            problems.push(format!("expected.json is not valid: {e}"));
        }
        if !canonicalize(&expected).json_eq(&expected) {
            problems.push("canonicalize(expected) != expected".to_owned());
        }
        let out = serialize(&expected, &SerializeOptions::default()).markdown;
        if out != canonical_md {
            problems.push(format!(
                "serialize(expected) differs\n--- got\n{out:?}\n--- want\n{canonical_md:?}"
            ));
        }
        let input_json = case.join("input.json");
        if input_json.exists() {
            let input = parse(&input_json);
            if !canonicalize(&input).json_eq(&expected) {
                problems.push(format!(
                    "canonicalize(input.json) != expected\n--- got\n{}",
                    canonicalize(&input).to_json().unwrap_or_default()
                ));
            }
            let out = serialize(&input, &SerializeOptions::default()).markdown;
            if out != canonical_md {
                problems.push(format!("serialize(input.json) differs\n--- got\n{out:?}"));
            }
        }
        ran.push(name.clone());
        if !problems.is_empty() {
            failures.push(format!("{name}:\n  {}", problems.join("\n  ")));
        }
    }
    println!("fixture cases run ({}): {}", ran.len(), ran.join(", "));
    assert!(
        failures.is_empty(),
        "{} case(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
