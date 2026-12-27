//! `xtask ws-schema` (KR8 plan D4, T3): arguments, the invocation that prints the document, and
//! the write and drift check. No test needs a database or builds the example.

#![allow(clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use clap::Parser;
use tempfile::TempDir;
use xtask::db::Invocation;
use xtask::ws_schema::{self, PATH};
use xtask::{Cli, Command};

const DOC: &str = "{\n  \"title\": \"realtime\"\n}\n";

fn parse(args: &[&str]) -> Command {
    let mut full = vec!["xtask", "ws-schema"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).expect("parses").command
}

fn root_with(content: Option<&str>) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    if let Some(content) = content {
        let path = dir.path().join(PATH);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, content).expect("write");
    }
    dir
}

#[test]
fn arguments() {
    let Command::WsSchema {
        check,
        manifest_path,
    } = parse(&[])
    else {
        panic!("not ws-schema");
    };
    assert!(!check);
    assert_eq!(manifest_path, None);
    let Command::WsSchema { check, .. } = parse(&["--check"]) else {
        panic!("not ws-schema");
    };
    assert!(check);
}

#[test]
fn the_document_lives_next_to_the_crate() {
    assert_eq!(PATH, "crates/platform/realtime/ws-schema.json");
}

#[test]
fn the_invocation_runs_the_example_without_a_database() {
    let root = PathBuf::from("/some/root");
    assert_eq!(
        ws_schema::invocation(&root, "cargo"),
        Invocation {
            program: "cargo".to_string(),
            args: [
                "run",
                "--quiet",
                "--locked",
                "-p",
                "wrapt-realtime",
                "--example",
                "ws_schema"
            ]
            .map(str::to_string)
            .to_vec(),
            dir: root,
        }
    );
}

#[test]
fn the_build_uses_the_committed_query_data() {
    assert!(ws_schema::CHILD_ENV.contains(&("SQLX_OFFLINE", "true")));
    assert!(
        ws_schema::CHILD_ENV
            .iter()
            .all(|(k, _)| *k != "DATABASE_URL"),
        "the export never needs a database"
    );
}

#[test]
fn writing_creates_the_file_and_ends_it_with_a_newline() {
    let root = root_with(None);
    let code = ws_schema::run_with(root.path(), false, || Ok(DOC.to_string())).expect("runs");
    assert_eq!(code, 0);
    let written = fs::read_to_string(root.path().join(PATH)).expect("written");
    assert_eq!(written, DOC);
    assert!(written.ends_with('\n'));
}

#[test]
fn a_document_without_a_final_newline_gets_exactly_one() {
    let root = root_with(None);
    ws_schema::run_with(root.path(), false, || Ok("{}".to_string())).expect("runs");
    assert_eq!(
        fs::read_to_string(root.path().join(PATH)).expect("written"),
        "{}\n"
    );
    ws_schema::run_with(root.path(), false, || Ok("{}\n".to_string())).expect("runs");
    assert_eq!(
        fs::read_to_string(root.path().join(PATH)).expect("written"),
        "{}\n",
        "a document that already ends with a newline is written as is"
    );
}

#[test]
fn check_passes_when_the_file_is_fresh() {
    let root = root_with(Some(DOC));
    let code = ws_schema::run_with(root.path(), true, || Ok(DOC.to_string())).expect("runs");
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(root.path().join(PATH)).expect("read"),
        DOC,
        "--check never writes"
    );
}

#[test]
fn check_fails_after_a_one_byte_edit_and_names_the_fix() {
    let mut edited = DOC.to_string();
    edited.replace_range(5..6, "X");
    assert_ne!(edited, DOC);
    let root = root_with(Some(&edited));
    let err = ws_schema::check_text(Some(&edited), DOC).expect_err("stale");
    assert!(err.contains("cargo xtask ws-schema"), "{err}");
    assert!(err.contains(PATH), "{err}");
    let code = ws_schema::run_with(root.path(), true, || Ok(DOC.to_string())).expect("runs");
    assert_eq!(code, 1);
    assert_eq!(
        fs::read_to_string(root.path().join(PATH)).expect("read"),
        edited,
        "--check leaves the stale file alone"
    );
}

#[test]
fn check_fails_when_the_file_is_missing() {
    let root = root_with(None);
    let code = ws_schema::run_with(root.path(), true, || Ok(DOC.to_string())).expect("runs");
    assert_eq!(code, 1);
    let err = ws_schema::check_text(None, DOC).expect_err("missing");
    assert!(err.contains("cargo xtask ws-schema"), "{err}");
}

#[test]
fn check_fails_when_only_the_final_newline_differs() {
    let trimmed = DOC.trim_end();
    assert!(ws_schema::check_text(Some(trimmed), DOC).is_err());
}

#[test]
fn a_failing_generator_is_an_error_and_writes_nothing() {
    let root = root_with(None);
    let result = ws_schema::run_with(root.path(), false, || anyhow::bail!("build failed"));
    assert!(result.is_err());
    assert!(!root.path().join(PATH).exists());
}
