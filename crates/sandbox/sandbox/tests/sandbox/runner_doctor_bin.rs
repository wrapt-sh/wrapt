//! The `wrapt-sandbox runner doctor` binary: the host section is the `host doctor` report
//! unchanged, and it is skipped, not failed, when the host runner is absent or disabled.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Output};

use serde_json::Value;

fn sandbox(args: &[&str], home: &std::path::Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrapt-sandbox"));
    for (name, _) in std::env::vars() {
        if name.starts_with("WRAPT_") || name == "DOCKER_HOST" || name.starts_with("KUBERNETES") {
            cmd.env_remove(name);
        }
    }
    cmd.env("HOME", home).args(args).output().unwrap()
}

fn host_section(report: &Value) -> &Value {
    report["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "host")
        .unwrap()
}

#[test]
fn the_host_section_equals_the_host_doctor_report() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("selfhost.toml");
    // Enabled but misconfigured: the host doctor reports it, and so must the runner doctor.
    std::fs::write(&cfg, "[runners.host]\nenabled = true\n").unwrap();
    let cfg = cfg.to_str().unwrap();
    let host = sandbox(&["host", "doctor", "--json", "--config", cfg], dir.path());
    let host: Value = serde_json::from_slice(&host.stdout).unwrap();
    let all = sandbox(&["runner", "doctor", "--json", "--config", cfg], dir.path());
    let all: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(host_section(&all)["report"], host);
    assert_ne!(host_section(&all)["status"], "skipped");
}

#[test]
fn an_absent_or_disabled_host_is_skipped_not_failed() {
    let dir = tempfile::tempdir().unwrap();
    for body in [None, Some("[runners.host]\nenabled = false\n")] {
        let cfg = dir.path().join("selfhost.toml");
        let _ = std::fs::remove_file(&cfg);
        if let Some(body) = body {
            std::fs::write(&cfg, body).unwrap();
        }
        let out = sandbox(
            &[
                "runner",
                "doctor",
                "--json",
                "--config",
                cfg.to_str().unwrap(),
            ],
            dir.path(),
        );
        let all: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(host_section(&all)["status"], "skipped", "{all}");
    }
}

#[test]
fn the_existing_host_doctor_subcommand_keeps_working() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("selfhost.toml");
    std::fs::write(&cfg, "[runners.host]\nenabled = false\n").unwrap();
    let out = sandbox(
        &["host", "doctor", "--config", cfg.to_str().unwrap()],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("1. Shared server: would refuse"));
}

#[test]
fn the_implicit_default_with_no_docker_host_fails_with_a_docker_line() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("core.token");
    std::fs::write(&token, "token.example\n").unwrap();
    let cfg = dir.path().join("selfhost.toml");
    let out = sandbox(
        &[
            "runner",
            "doctor",
            "--json",
            "--config",
            cfg.to_str().unwrap(),
            "--core-token-file",
            token.to_str().unwrap(),
        ],
        dir.path(),
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let all: Value = serde_json::from_slice(&out.stdout).unwrap();
    let default = all["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "profile:default")
        .unwrap_or_else(|| panic!("no default profile section: {all}"));
    assert_eq!(default["status"], "fail");
    assert!(
        default.to_string().to_lowercase().contains("docker"),
        "{default}"
    );
}
