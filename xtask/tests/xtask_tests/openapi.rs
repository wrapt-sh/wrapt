//! `xtask openapi` (KR7 plan D13, T18; KR10a D17): arguments, the invocations that print the two
//! documents (the widgets fixture's and the server's), and the write and drift check. No test
//! needs a database or builds anything.

#![allow(clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use clap::Parser;
use tempfile::TempDir;
use xtask::db::Invocation;
use xtask::openapi::{self, PATH, SERVER_PATH, Target};
use xtask::{Cli, Command};

const DOC: &str = "{\n  \"openapi\": \"3.1.0\"\n}\n";

fn parse(args: &[&str]) -> Command {
    let mut full = vec!["xtask", "openapi"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).expect("parses").command
}

fn put(root: &TempDir, path: &str, content: &str) {
    let path = root.path().join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, content).expect("write");
}

/// A root holding `content` at the fixture's path only.
fn root_with(content: Option<&str>) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    if let Some(content) = content {
        put(&dir, PATH, content);
    }
    dir
}

/// A root holding the same `content` at both paths.
fn root_with_both(content: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    put(&dir, PATH, content);
    put(&dir, SERVER_PATH, content);
    dir
}

/// Both documents read `text`, so a test that is not about the server's passes it through.
fn same(text: &'static str) -> impl FnMut(Target) -> anyhow::Result<String> {
    move |_| Ok(text.to_string())
}

#[test]
fn arguments() {
    let Command::Openapi {
        check,
        manifest_path,
    } = parse(&[])
    else {
        panic!("not openapi");
    };
    assert!(!check);
    assert_eq!(manifest_path, None);
    let Command::Openapi { check, .. } = parse(&["--check"]) else {
        panic!("not openapi");
    };
    assert!(check);
}

#[test]
fn the_documents_live_next_to_the_fixture_and_in_the_server_crate() {
    assert_eq!(PATH, "crates/fixtures/widgets/openapi.json");
    assert_eq!(SERVER_PATH, "crates/apps/server/openapi.json");
    assert_eq!(Target::ALL, [Target::Fixture, Target::Server]);
    assert_eq!(Target::Fixture.path(), PATH);
    assert_eq!(Target::Server.path(), SERVER_PATH);
}

#[test]
fn the_invocation_runs_the_example_without_a_database() {
    let root = PathBuf::from("/some/root");
    assert_eq!(
        openapi::invocation(&root, "cargo"),
        Invocation {
            program: "cargo".to_string(),
            args: [
                "run",
                "--quiet",
                "--locked",
                "-p",
                "wrapt-http",
                "--example",
                "openapi"
            ]
            .map(str::to_string)
            .to_vec(),
            dir: root,
        }
    );
}

#[test]
fn the_server_document_is_printed_by_the_server_binary_without_a_database() {
    let root = PathBuf::from("/some/root");
    assert_eq!(
        openapi::server_invocation(&root, "cargo"),
        Invocation {
            program: "cargo".to_string(),
            args: [
                "run",
                "--quiet",
                "--locked",
                "-p",
                "wrapt-server",
                "--",
                "openapi"
            ]
            .map(str::to_string)
            .to_vec(),
            dir: root,
        }
    );
}

#[test]
fn the_build_uses_the_committed_query_data() {
    assert!(openapi::CHILD_ENV.contains(&("SQLX_OFFLINE", "true")));
    assert!(
        openapi::CHILD_ENV.iter().all(|(k, _)| *k != "DATABASE_URL"),
        "the export never needs a database"
    );
}

#[test]
fn writing_creates_the_file_and_ends_it_with_a_newline() {
    let root = root_with(None);
    let code = openapi::run_with(root.path(), false, same(DOC)).expect("runs");
    assert_eq!(code, 0);
    for path in [PATH, SERVER_PATH] {
        let written = fs::read_to_string(root.path().join(path)).expect("written");
        assert_eq!(written, DOC, "{path}");
        assert!(written.ends_with('\n'));
    }
}

#[test]
fn a_document_without_a_final_newline_gets_exactly_one() {
    let root = root_with(None);
    openapi::run_with(root.path(), false, same("{}")).expect("runs");
    assert_eq!(
        fs::read_to_string(root.path().join(PATH)).expect("written"),
        "{}\n"
    );
    openapi::run_with(root.path(), false, same("{}\n")).expect("runs");
    assert_eq!(
        fs::read_to_string(root.path().join(PATH)).expect("written"),
        "{}\n",
        "a document that already ends with a newline is written as is"
    );
}

#[test]
fn check_passes_when_the_file_is_fresh() {
    let root = root_with_both(DOC);
    let code = openapi::run_with(root.path(), true, same(DOC)).expect("runs");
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
    let err = openapi::check_text(PATH, Some(&edited), DOC).expect_err("stale");
    assert!(err.contains("cargo xtask openapi"), "{err}");
    assert!(err.contains(PATH), "{err}");
    put(&root, SERVER_PATH, DOC);
    let code = openapi::run_with(root.path(), true, same(DOC)).expect("runs");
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
    let code = openapi::run_with(root.path(), true, same(DOC)).expect("runs");
    assert_eq!(code, 1);
    let err = openapi::check_text(PATH, None, DOC).expect_err("missing");
    assert!(err.contains("cargo xtask openapi"), "{err}");
}

#[test]
fn check_fails_when_only_the_final_newline_differs() {
    let trimmed = DOC.trim_end();
    assert!(openapi::check_text(PATH, Some(trimmed), DOC).is_err());
}

#[test]
fn a_failing_generator_is_an_error_and_writes_nothing() {
    let root = root_with(None);
    let result = openapi::run_with(root.path(), false, |_| anyhow::bail!("build failed"));
    assert!(result.is_err());
    assert!(!root.path().join(PATH).exists());
    assert!(!root.path().join(SERVER_PATH).exists());
}

#[test]
fn check_fails_when_only_the_servers_document_is_stale() {
    let root = root_with_both(DOC);
    put(&root, SERVER_PATH, "{\"stale\": true}\n");
    let code = openapi::run_with(root.path(), true, same(DOC)).expect("runs");
    assert_eq!(code, 1);
    let err = openapi::check_text(SERVER_PATH, Some("{}\n"), DOC).expect_err("stale");
    assert!(err.contains(SERVER_PATH), "{err}");
}

#[test]
fn check_fails_when_only_the_fixtures_document_is_stale() {
    let root = root_with_both(DOC);
    put(&root, PATH, "{\"stale\": true}\n");
    let code = openapi::run_with(root.path(), true, same(DOC)).expect("runs");
    assert_eq!(code, 1);
}

#[test]
fn each_document_is_generated_by_its_own_binary() {
    let root = root_with(None);
    let code = openapi::run_with(root.path(), false, |target| {
        Ok(match target {
            Target::Fixture => "{\"fixture\": true}\n".to_string(),
            Target::Server => "{\"server\": true}\n".to_string(),
        })
    })
    .expect("runs");
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(root.path().join(PATH)).expect("read"),
        "{\"fixture\": true}\n"
    );
    assert_eq!(
        fs::read_to_string(root.path().join(SERVER_PATH)).expect("read"),
        "{\"server\": true}\n"
    );
}
