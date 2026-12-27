//! `xtask marketplace-check` and `xtask marketplace-pin` (ADR-0115, PL3b): the template and the
//! official index pass, each bad case fails with a JSON pointer, and a pin equals what
//! `git archive | sha256` gives on a temporary repository.

#![allow(clippy::expect_used, clippy::print_stderr, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use clap::Parser;
use serde_json::Value;
use tempfile::TempDir;
use xtask::marketplace_check::{self, Problem, Reference};
use xtask::{Cli, Command};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for entry in fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// A scratch copy of the template.
fn template() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    copy_dir(&root().join("marketplace/template"), dir.path());
    dir
}

fn edit_index(dir: &Path, f: impl FnOnce(&mut Value)) {
    let path = dir.join("wrapt-marketplace.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    f(&mut doc);
    fs::write(path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
}

fn messages(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Process::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.example",
        ])
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A repository with `pkg/a.txt` and `pkg/sub/b.txt` at commit one, tagged `v0.1.0`.
fn repo() -> (TempDir, String) {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    fs::create_dir_all(dir.path().join("pkg/sub")).unwrap();
    fs::write(dir.path().join("pkg/a.txt"), "alpha\n").unwrap();
    fs::write(dir.path().join("pkg/sub/b.txt"), "beta\n").unwrap();
    fs::write(dir.path().join("other.txt"), "other\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-q", "-m", "one"]);
    git(dir.path(), &["tag", "-a", "v0.1.0", "-m", "v0.1.0"]);
    let commit = git(dir.path(), &["rev-parse", "HEAD"]);
    (dir, commit)
}

/// `git archive | sha256` as a shell computes it, the hand-made expectation.
fn shell_hash(repo: &Path, commit: &str, subdir: &str) -> String {
    let paths = if subdir.is_empty() {
        String::new()
    } else {
        format!("-- {subdir}")
    };
    let script = format!(
        "git -c tar.umask=0002 archive --format=tar {commit} {paths} | shasum -a 256 | cut -d' ' -f1"
    );
    let out = Process::new("sh")
        .current_dir(repo)
        .args(["-c", &script])
        .output()
        .expect("sh runs");
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn the_template_passes() {
    let problems = marketplace_check::check_dir(&root().join("marketplace/template")).unwrap();
    assert!(problems.is_empty(), "{}", messages(&problems));
}

#[test]
fn the_official_index_passes() {
    let problems = marketplace_check::check_dir(&root().join("marketplace")).unwrap();
    assert!(problems.is_empty(), "{}", messages(&problems));
}

#[test]
fn the_official_index_has_one_entry_per_first_party_plugin() {
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(root().join("plugins.lock")).unwrap()).unwrap();
    let index: Value = serde_json::from_str(
        &fs::read_to_string(root().join("marketplace/wrapt-marketplace.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(index["marketplace"]["id"], "wrapt-official");
    assert!(index["marketplace"].get("keys").is_none());
    let entries = index["plugins"].as_array().unwrap();
    for plugin in lock["plugins"].as_array().unwrap() {
        let id = plugin["id"].as_str().unwrap();
        let entry = entries
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("no entry for {id}"));
        assert_eq!(entry["subdir"], plugin["path"], "{id}");
        assert_eq!(entry["repository"], "https://github.com/wrapt-sh/wrapt");
        assert!(entry["versions"][0].get("tag").is_none(), "{id} is tagless");
    }
    assert_eq!(entries.len(), lock["plugins"].as_array().unwrap().len());
}

#[test]
fn the_official_pins_match_the_checkout_when_the_commit_exists() {
    let index = fs::read_to_string(root().join("marketplace/wrapt-marketplace.json")).unwrap();
    let index: Value = serde_json::from_str(&index).unwrap();
    let commit = index["plugins"][0]["versions"][0]["commit"]
        .as_str()
        .unwrap();
    let exists = Process::new("git")
        .current_dir(root())
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !exists {
        eprintln!("skipped: the pinned commit is not in this checkout (shallow history)");
        return;
    }
    let problems = marketplace_check::verify_pins(&root().join("marketplace"), &root()).unwrap();
    assert!(problems.is_empty(), "{}", messages(&problems));
}

#[test]
fn each_bad_case_fails_with_a_pointer() {
    type Mutation = fn(&mut Value);
    let cases: Vec<(&str, Mutation, &str)> = vec![
        (
            "short commit",
            |d| d["plugins"][0]["versions"][0]["commit"] = "abc".into(),
            "/plugins/0/versions/0/commit",
        ),
        (
            "upper-case hash",
            |d| d["plugins"][0]["versions"][0]["sha256"] = "A".repeat(64).into(),
            "/plugins/0/versions/0/sha256",
        ),
        (
            "wrong tag",
            |d| d["plugins"][0]["versions"][0]["tag"] = "1.0".into(),
            "/plugins/0/versions/0/tag",
        ),
        (
            "bad subdir",
            |d| d["plugins"][0]["subdir"] = "../x".into(),
            "/plugins/0/subdir",
        ),
        (
            "reserved marketplace id",
            |d| d["marketplace"]["id"] = "wrapt".into(),
            "/marketplace/id",
        ),
        (
            "unknown plugin field",
            |d| d["plugins"][0]["colour"] = "red".into(),
            "/plugins/0",
        ),
        (
            "bad key line",
            |d| d["marketplace"]["keys"] = serde_json::json!(["not a key"]),
            "/marketplace/keys/0",
        ),
        (
            "duplicate plugin id",
            |d| {
                let first = d["plugins"][0].clone();
                d["plugins"].as_array_mut().unwrap().push(first);
            },
            "/plugins/1/id",
        ),
    ];
    for (name, mutate, pointer) in cases {
        let dir = template();
        edit_index(dir.path(), mutate);
        let problems = marketplace_check::check_dir(dir.path()).unwrap();
        assert!(!problems.is_empty(), "{name} should fail");
        assert!(
            problems.iter().any(|p| p.pointer.starts_with(pointer)),
            "{name}: expected pointer {pointer}, got:\n{}",
            messages(&problems)
        );
    }
}

#[test]
fn a_missing_index_is_reported() {
    let dir = TempDir::new().unwrap();
    let problems = marketplace_check::check_dir(dir.path()).unwrap();
    assert_eq!(problems.len(), 1);
    assert!(problems[0].message.contains("wrapt-marketplace.json"));
}

#[test]
fn a_bad_sample_plugin_manifest_fails_with_a_pointer() {
    let dir = template();
    let path = dir.path().join("plugins/sample-pack/wrapt-plugin.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    doc["plugin"]["kind"] = "nonsense".into();
    fs::write(&path, doc.to_string()).unwrap();
    let problems = marketplace_check::check_dir(dir.path()).unwrap();
    assert!(
        problems
            .iter()
            .any(|p| p.file.ends_with("wrapt-plugin.json") && p.pointer == "/plugin/kind"),
        "{}",
        messages(&problems)
    );
}

#[test]
fn a_manifest_that_disagrees_with_its_entry_fails() {
    let dir = template();
    let path = dir.path().join("plugins/sample-pack/wrapt-plugin.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    doc["plugin"]["id"] = "other-pack".into();
    fs::write(&path, doc.to_string()).unwrap();
    let problems = marketplace_check::check_dir(dir.path()).unwrap();
    assert!(
        problems.iter().any(|p| p.pointer == "/plugin/id"),
        "{}",
        messages(&problems)
    );
}

#[test]
fn a_pin_equals_git_archive_sha256() {
    let (dir, commit) = repo();
    let got =
        marketplace_check::pin(dir.path(), &Reference::Commit(commit.clone()), "pkg").unwrap();
    assert_eq!(got.commit, commit);
    assert_eq!(got.sha256, shell_hash(dir.path(), &commit, "pkg"));

    let whole = marketplace_check::pin(dir.path(), &Reference::Commit(commit.clone()), "").unwrap();
    assert_eq!(whole.sha256, shell_hash(dir.path(), &commit, ""));
    assert_ne!(whole.sha256, got.sha256);
}

#[test]
fn a_tag_pin_peels_to_the_commit() {
    let (dir, commit) = repo();
    let got = marketplace_check::pin(dir.path(), &Reference::Tag("v0.1.0".into()), "pkg").unwrap();
    assert_eq!(got.commit, commit);
    assert_eq!(got.sha256, shell_hash(dir.path(), &commit, "pkg"));
}

#[test]
fn a_pin_of_an_unknown_reference_fails() {
    let (dir, _) = repo();
    assert!(marketplace_check::pin(dir.path(), &Reference::Tag("v9".into()), "").is_err());
    assert!(marketplace_check::pin(dir.path(), &Reference::Commit("deadbeef".into()), "").is_err());
}

#[test]
fn verify_pins_detects_a_wrong_hash_and_accepts_the_right_one() {
    let (repo_dir, commit) = repo();
    let hash = shell_hash(repo_dir.path(), &commit, "pkg");
    let dir = template();
    edit_index(dir.path(), |d| {
        d["plugins"][0]["subdir"] = "pkg".into();
        d["plugins"][0]["versions"][0]["commit"] = commit.clone().into();
        d["plugins"][0]["versions"][0]["sha256"] = hash.clone().into();
    });
    // The sample manifest no longer sits at `pkg`, so only the pins are checked here.
    let problems = marketplace_check::verify_pins(dir.path(), repo_dir.path()).unwrap();
    assert!(problems.is_empty(), "{}", messages(&problems));

    edit_index(dir.path(), |d| {
        d["plugins"][0]["versions"][0]["sha256"] = "1".repeat(64).into();
    });
    let problems = marketplace_check::verify_pins(dir.path(), repo_dir.path()).unwrap();
    assert!(
        problems
            .iter()
            .any(|p| p.pointer == "/plugins/0/versions/0/sha256"),
        "{}",
        messages(&problems)
    );
}

#[test]
fn parser_accepts_the_marketplace_commands() {
    let c = Cli::try_parse_from([
        "xtask",
        "marketplace-check",
        "marketplace",
        "marketplace/template",
    ])
    .expect("marketplace-check");
    assert!(
        matches!(c.command, Command::MarketplaceCheck { ref dirs, verify: false, .. } if dirs.len() == 2)
    );
    let c = Cli::try_parse_from(["xtask", "marketplace-check", "m", "--verify", "--repo", "r"])
        .expect("verify");
    assert!(matches!(
        c.command,
        Command::MarketplaceCheck { verify: true, .. }
    ));

    let c = Cli::try_parse_from(["xtask", "marketplace-pin", "--repo", "r", "--tag", "v1.0.0"])
        .expect("pin by tag");
    assert!(matches!(c.command, Command::MarketplacePin { .. }));
    assert!(
        Cli::try_parse_from([
            "xtask",
            "marketplace-pin",
            "--repo",
            "r",
            "--tag",
            "t",
            "--commit",
            "c"
        ])
        .is_err(),
        "tag and commit conflict"
    );
    assert!(Cli::try_parse_from(["xtask", "marketplace-pin", "--repo", "r"]).is_err());
}
