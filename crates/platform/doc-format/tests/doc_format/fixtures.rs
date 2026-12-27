//! WK0's golden fixtures, the parse half of the contract (`packages/editor/fixtures/README.md`):
//! per case `parse(input.md ?? canonical.md) = expected`, `parse(canonical.md) = expected`,
//! `serialize(expected) = canonical.md`, `read(write(expected)) = expected` and, for `input.json`
//! cases, `canonicalize(input.json) = expected` and `serialize(input.json) = canonical.md`.
//! Documents are compared modulo the attributes Markdown does not carry (`id`, `width`, `size`,
//! `colwidth`). `serialize_fixtures` keeps its own byte-for-byte run of the serializer half.
//!
//! The directory is `WRAPT_EDITOR_FIXTURES` when set, else `packages/editor/fixtures/markdown`
//! under the workspace root. The test fails when it is missing or has no cases.
#![allow(clippy::print_stdout)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use wrapt_doc_format::{Node, SerializeOptions, canonicalize, parse, serialize, validate};

pub fn fixtures_dir() -> PathBuf {
    match std::env::var_os("WRAPT_EDITOR_FIXTURES") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../packages/editor/fixtures/markdown"),
    }
}

/// The case directories, sorted; panics when the directory is missing or empty.
pub fn cases() -> Vec<PathBuf> {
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
    cases
}

pub fn case_name(case: &Path) -> String {
    case.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

pub fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

pub fn load_json(path: &Path) -> Node {
    Node::from_json(&read(path)).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The document without the attributes Markdown does not carry.
pub fn strip(node: &Node) -> Node {
    let mut out = node.clone();
    for key in ["id", "width", "size", "colwidth"] {
        out.attrs.remove(key);
    }
    out.content = node.content.iter().map(strip).collect();
    out
}

#[test]
fn every_golden_case_parses_and_round_trips() {
    let mut failures = Vec::new();
    let mut ran = 0;
    for case in cases() {
        let name = case_name(&case);
        let expected = strip(&load_json(&case.join("expected.json")));
        let canonical_md = read(&case.join("canonical.md"));
        let input_md = case.join("input.md");
        let input = if input_md.exists() {
            read(&input_md)
        } else {
            canonical_md.clone()
        };
        let mut problems = Vec::new();

        let parsed = strip(&parse(&input));
        if !parsed.json_eq(&expected) {
            problems.push(format!(
                "parse(input) != expected\n--- input {input:?}\n--- got\n{}\n--- want\n{}",
                parsed.to_json().unwrap(),
                expected.to_json().unwrap()
            ));
        }
        let parsed_canonical = strip(&parse(&canonical_md));
        if !parsed_canonical.json_eq(&expected) {
            problems.push(format!(
                "parse(canonical) != expected\n--- got\n{}",
                parsed_canonical.to_json().unwrap()
            ));
        }
        let out = serialize(&expected, &SerializeOptions::default()).markdown;
        if out != canonical_md {
            problems.push(format!("serialize(expected) != canonical\n--- got {out:?}"));
        }
        if validate(&parsed).is_err() || !canonicalize(&parsed).json_eq(&parsed) {
            problems.push("parse output is not canonical and valid".to_owned());
        }
        let input_json = case.join("input.json");
        if input_json.exists() {
            let input = load_json(&input_json);
            if !strip(&canonicalize(&input)).json_eq(&expected) {
                problems.push("canonicalize(input.json) != expected".to_owned());
            }
            if serialize(&input, &SerializeOptions::default()).markdown != canonical_md {
                problems.push("serialize(input.json) != canonical".to_owned());
            }
        }
        ran += 1;
        if !problems.is_empty() {
            failures.push(format!("{name}:\n  {}", problems.join("\n  ")));
        }
    }
    println!("fixture cases run: {ran}");
    assert!(
        failures.is_empty(),
        "{} case(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn expected_documents_carry_no_block_ids() {
    for case in cases() {
        let expected = load_json(&case.join("expected.json"));
        let json: Value = serde_json::to_value(&expected).unwrap();
        assert!(
            !json.to_string().contains("\"id\":"),
            "{} has a block id",
            case_name(&case)
        );
    }
}
