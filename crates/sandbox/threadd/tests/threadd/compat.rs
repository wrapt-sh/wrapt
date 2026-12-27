//! The AG1 image calls these before the agent driver is installed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run(args: &[&str], input: &str, spool: &std::path::Path) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args(args)
        .env("WRAPT_THREADD_STUB_SPOOL", spool)
        .env("WRAPT_THREADD_RUN_DIR", spool.join("absent-daemon"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn hook_stop_codex_and_raw_payloads_match_the_image_contract() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("new-spool");
    let cases = [
        (vec!["hook", "Stop"], "{\"session_id\":\"fictional\"}\n"),
        (
            vec![
                "hook",
                "codex-notify",
                "ignored",
                "{\"type\":\"agent-turn-complete\"}",
            ],
            "",
        ),
        (vec!["hook", "Stop"], "not JSON\n"),
        (vec!["hook", "codex-notify"], ""),
        (vec!["hook"], "null"),
    ];
    for (args, input) in cases {
        let output = run(&args, input, &spool);
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(spool.join("hooks.jsonl"))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        lines,
        vec![
            serde_json::json!({"event":"Stop","payload":{"session_id":"fictional"}}),
            serde_json::json!({"event":"codex-notify","payload":{"type":"agent-turn-complete"}}),
            serde_json::json!({"event":"Stop","payload":"not JSON"}),
            serde_json::json!({"event":"codex-notify","payload":""}),
            serde_json::json!({"event":"unknown","payload":null}),
        ]
    );
}

#[test]
fn hook_spool_failure_is_silent_and_successful() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let output = run(&["hook", "Stop"], "{}", file.path());
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

#[test]
fn credential_version_and_unknown_commands_match_the_image_contract() {
    let dir = tempfile::tempdir().unwrap();
    let credentials = run(
        &["git-credential", "get"],
        "protocol=https\nhost=git.wrapt.example\n\n",
        dir.path(),
    );
    assert!(credentials.status.success());
    assert!(credentials.stdout.is_empty());
    assert!(credentials.stderr.is_empty());
    for args in [&["--version"][..], &["version"][..]] {
        let output = run(args, "", dir.path());
        assert!(output.status.success());
        assert_eq!(output.stdout, b"0.1.0\n");
        assert!(output.stderr.is_empty());
    }
    let output = run(&["unrecognised"], "", dir.path());
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"wrapt-threadd: unknown command unrecognised\n"
    );
}

fn git_credential(op: &str, input: &str, file: &std::path::Path) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args(["git-credential", op])
        .env("WRAPT_THREADD_GITHUB_CREDENTIAL", file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn credential_file(dir: &std::path::Path, expires_at: &str) -> std::path::PathBuf {
    let file = dir.join("github-credential.json");
    std::fs::write(
        &file,
        serde_json::json!({
            "token": "ghs_fictional_installation",
            "expires_at": expires_at,
            "repositories": ["wrapt-example/shop"],
            "denied": [],
        })
        .to_string(),
    )
    .unwrap();
    file
}

#[test]
fn git_credential_get_prints_token_for_github_https() {
    let dir = tempfile::tempdir().unwrap();
    let file = credential_file(dir.path(), "2099-01-01T00:00:00Z");
    let output = git_credential(
        "get",
        "protocol=https\nhost=github.com\npath=wrapt-example/shop.git\n\n",
        &file,
    );
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "username=x-access-token\npassword=ghs_fictional_installation\n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn git_credential_prints_nothing_for_other_hosts_or_expired() {
    let dir = tempfile::tempdir().unwrap();
    let live = credential_file(dir.path(), "2099-01-01T00:00:00Z");
    for input in [
        "protocol=https\nhost=git.wrapt.example\n\n",
        "protocol=https\nhost=github.com.evil.example\n\n",
        "protocol=http\nhost=github.com\n\n",
        "host=github.com\n\n",
        "",
    ] {
        let output = git_credential("get", input, &live);
        assert!(output.status.success(), "{input:?}");
        assert!(output.stdout.is_empty(), "{input:?}");
        assert!(output.stderr.is_empty(), "{input:?}");
    }
    let expired = credential_file(dir.path(), "2000-01-01T00:00:00Z");
    let output = git_credential("get", "protocol=https\nhost=github.com\n\n", &expired);
    assert!(output.status.success());
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    // No file, an unreadable one: still nothing, still success.
    for file in [dir.path().join("absent.json"), {
        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, "not JSON").unwrap();
        broken
    }] {
        let output = git_credential("get", "protocol=https\nhost=github.com\n\n", &file);
        assert!(output.status.success());
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
}

#[test]
fn git_credential_store_and_erase_are_silent() {
    let dir = tempfile::tempdir().unwrap();
    let file = credential_file(dir.path(), "2099-01-01T00:00:00Z");
    for op in ["store", "erase"] {
        let output = git_credential(
            op,
            "protocol=https\nhost=github.com\nusername=x-access-token\npassword=fictional\n\n",
            &file,
        );
        assert!(output.status.success());
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
    // Neither changed the file.
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("ghs_fictional_installation")
    );
}

const NOTICE: &str = "wrapt: this thread's grant carries restricted data, so GitHub writes to public repositories are blocked (read-only: acme/docs, acme/site)\n";

fn restricted_file(dir: &std::path::Path, token: &str, read_only: &[&str]) -> std::path::PathBuf {
    let file = dir.join("github-credential.json");
    std::fs::write(
        &file,
        serde_json::json!({
            "token": token,
            "expires_at": "2099-01-01T00:00:00Z",
            "repositories": [],
            "denied": [],
            "public_read_only": read_only,
        })
        .to_string(),
    )
    .unwrap();
    file
}

#[test]
fn git_credential_mixed_delivery_returns_the_token_and_prints_the_notice() {
    let dir = tempfile::tempdir().unwrap();
    let file = restricted_file(
        dir.path(),
        "ghs_fictional_private",
        &["acme/docs", "acme/site"],
    );
    let output = git_credential("get", "protocol=https\nhost=github.com\n\n", &file);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "username=x-access-token\npassword=ghs_fictional_private\n"
    );
    assert_eq!(String::from_utf8(output.stderr).unwrap(), NOTICE);
}

#[test]
fn git_credential_public_only_delivery_returns_nothing_and_prints_the_notice() {
    let dir = tempfile::tempdir().unwrap();
    let file = restricted_file(dir.path(), "", &["acme/docs", "acme/site"]);
    let output = git_credential("get", "protocol=https\nhost=github.com\n\n", &file);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(String::from_utf8(output.stderr).unwrap(), NOTICE);
}

#[test]
fn git_credential_notice_only_for_github_https_with_a_list() {
    let dir = tempfile::tempdir().unwrap();
    let none = restricted_file(dir.path(), "ghs_fictional_private", &[]);
    let output = git_credential("get", "protocol=https\nhost=github.com\n\n", &none);
    assert!(output.stderr.is_empty());
    assert!(!output.stdout.is_empty());
    let listed = restricted_file(dir.path(), "", &["acme/docs", "acme/site"]);
    for input in [
        "protocol=https\nhost=git.wrapt.example\n\n",
        "protocol=http\nhost=github.com\n\n",
    ] {
        let output = git_credential("get", input, &listed);
        assert!(
            output.stdout.is_empty() && output.stderr.is_empty(),
            "{input:?}"
        );
    }
    // The token never appears on stderr.
    let mixed = restricted_file(
        dir.path(),
        "ghs_fictional_private",
        &["acme/docs", "acme/site"],
    );
    let output = git_credential("get", "protocol=https\nhost=github.com\n\n", &mixed);
    assert!(!String::from_utf8(output.stderr).unwrap().contains("ghs_"));
}
