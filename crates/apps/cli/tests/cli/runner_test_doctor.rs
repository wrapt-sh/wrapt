//! `wrapt runner test <name>` and `wrapt runner doctor` (OS4b-3 T2). Like `wrapt runner host doctor`
//! they run the sibling `wrapt-sandbox` binary (which `wrapt` may not link, ADR-0002) and
//! relay its output and exit code. Here the sandbox binary is a stand-in shell script that
//! records its arguments; the real checks are covered by the sandbox crate's tests.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const WP: &str = env!("CARGO_BIN_EXE_wrapt");

fn script(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("wrapt-sandbox");
    fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn wp(args: &[&str], sandbox: Option<&Path>) -> Output {
    let mut cmd = Command::new(WP);
    for (name, _) in std::env::vars() {
        if name.starts_with("WRAPT_") {
            cmd.env_remove(name);
        }
    }
    cmd.env("PATH", "/usr/bin:/bin");
    if let Some(s) = sandbox {
        cmd.env("WRAPT_SANDBOX_BIN", s);
    }
    cmd.args(args).output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// A stand-in that records its arguments, prints a line and exits with `code`.
fn recorder(dir: &Path, code: i32) -> (PathBuf, PathBuf) {
    let args_file = dir.join("args");
    let bin = script(
        dir,
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\necho 'report line'\nexit {code}\n",
            args_file.display()
        ),
    );
    (bin, args_file)
}

fn recorded(args_file: &Path) -> Vec<String> {
    fs::read_to_string(args_file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn runner_test_passes_the_name_and_flags_and_relays_output_and_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args_file) = recorder(dir.path(), 1);
    let out = wp(
        &["runner", "test", "team-docker", "--json", "--lifecycle"],
        Some(&bin),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("report line"));
    assert_eq!(
        recorded(&args_file),
        ["runner", "test", "team-docker", "--json", "--lifecycle"]
    );
}

#[test]
fn runner_test_adds_no_flags_and_relays_exit_zero() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args_file) = recorder(dir.path(), 0);
    let out = wp(&["runner", "test", "default"], Some(&bin));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(recorded(&args_file), ["runner", "test", "default"]);
}

#[test]
fn an_invalid_profile_name_is_refused_before_the_binary_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args_file) = recorder(dir.path(), 0);
    for name in ["Team Docker", "1abc", "a_b", "../escape", &"a".repeat(41)] {
        let out = wp(&["runner", "test", name], Some(&bin));
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert!(
            text(&out.stderr).contains("not a valid"),
            "{}",
            text(&out.stderr)
        );
        assert!(!args_file.exists(), "the binary must not run for {name}");
    }
}

#[test]
fn runner_doctor_passes_its_flags() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args_file) = recorder(dir.path(), 1);
    let out = wp(
        &[
            "runner",
            "doctor",
            "--json",
            "--config",
            "/tmp/selfhost.example.toml",
            "--runner",
            "team-docker",
            "--runner",
            "prod",
        ],
        Some(&bin),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("report line"));
    assert_eq!(
        recorded(&args_file),
        [
            "runner",
            "doctor",
            "--json",
            "--config",
            "/tmp/selfhost.example.toml",
            "--runner",
            "team-docker",
            "--runner",
            "prod"
        ]
    );
}

#[test]
fn runner_doctor_without_flags_adds_none() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args_file) = recorder(dir.path(), 0);
    let out = wp(&["runner", "doctor"], Some(&bin));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(recorded(&args_file), ["runner", "doctor"]);
}

#[test]
fn runner_doctor_refuses_an_invalid_runner_name_before_the_binary_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args_file) = recorder(dir.path(), 0);
    let out = wp(&["runner", "doctor", "--runner", "Bad Name"], Some(&bin));
    assert_eq!(out.status.code(), Some(2));
    assert!(!args_file.exists());
}

#[test]
fn host_doctor_stays_the_host_only_shortcut() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, args_file) = recorder(dir.path(), 0);
    let out = wp(&["runner", "host", "doctor", "--json"], Some(&bin));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(recorded(&args_file), ["host", "doctor", "--json"]);
}

#[test]
fn a_missing_binary_prints_the_install_hint_in_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent");
    for args in [
        &["runner", "test", "default"][..],
        &["runner", "doctor"][..],
    ] {
        let out = wp(args, Some(&absent));
        assert_eq!(out.status.code(), Some(1));
        let err = text(&out.stderr);
        assert!(err.contains("wrapt-sandbox"), "{err}");
        assert!(err.contains("WRAPT_SANDBOX_BIN"), "{err}");
        assert_eq!(err.trim().lines().count(), 1, "{err}");
    }
}

#[test]
fn they_need_no_server_and_no_login() {
    let dir = tempfile::tempdir().unwrap();
    let bin = script(dir.path(), "exit 0\n");
    assert!(
        wp(&["runner", "test", "default"], Some(&bin))
            .status
            .success()
    );
    assert!(wp(&["runner", "doctor"], Some(&bin)).status.success());
}
