//! `wrapt runner host doctor` (OS4d). The `wrapt` binary may not depend on the sandbox crate (arch
//! rules), so it runs the `wrapt-sandbox` binary's `host doctor` and relays its output and
//! exit code. Offline: no server, no login. Here the sandbox binary is a stand-in shell script
//! in a temp dir that records its arguments; the real doctor is covered by the sandbox crate's
//! tests. Nothing reads real machine state.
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

#[test]
fn the_arguments_are_passed_through_and_the_report_and_exit_code_are_relayed() {
    let dir = tempfile::tempdir().unwrap();
    let args_file = dir.path().join("args");
    let bin = script(
        dir.path(),
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\necho 'would refuse: something'\nexit 1\n",
            args_file.display()
        ),
    );
    let out = wp(
        &[
            "runner",
            "host",
            "doctor",
            "--json",
            "--config",
            "/tmp/selfhost.example.toml",
        ],
        Some(&bin),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("would refuse: something"));
    let args = fs::read_to_string(args_file).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        [
            "host",
            "doctor",
            "--json",
            "--config",
            "/tmp/selfhost.example.toml"
        ]
    );
}

#[test]
fn exit_zero_is_relayed_and_no_flags_are_added() {
    let dir = tempfile::tempdir().unwrap();
    let args_file = dir.path().join("args");
    let bin = script(
        dir.path(),
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            args_file.display()
        ),
    );
    let out = wp(&["runner", "host", "doctor"], Some(&bin));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(args_file)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["host", "doctor"]
    );
}

#[test]
fn a_missing_sandbox_binary_is_a_plain_one_line_error() {
    let dir = tempfile::tempdir().unwrap();
    let out = wp(
        &["runner", "host", "doctor"],
        Some(&dir.path().join("absent")),
    );
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("wrapt-sandbox"), "{err}");
    assert_eq!(err.trim().lines().count(), 1, "{err}");
}

#[test]
fn it_needs_no_server_and_no_login() {
    let dir = tempfile::tempdir().unwrap();
    let bin = script(dir.path(), "exit 0\n");
    let out = wp(&["runner", "host", "doctor"], Some(&bin));
    assert!(out.status.success(), "{}", text(&out.stderr));
}
