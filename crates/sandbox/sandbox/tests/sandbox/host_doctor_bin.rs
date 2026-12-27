//! The `wrapt-sandbox host doctor` command that `wrapt runner host doctor` runs: arguments,
//! output and exit code. It reads only a temp config file (and the process environment, with a
//! temp HOME); it creates nothing and never needs a Docker host.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Output};

use serde_json::Value;

fn doctor(args: &[&str], home: &std::path::Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrapt-sandbox"));
    for (name, _) in std::env::vars() {
        if name.starts_with("WRAPT_") || name == "DOCKER_HOST" {
            cmd.env_remove(name);
        }
    }
    cmd.env("HOME", home)
        .args(["host", "doctor"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn a_disabled_section_prints_would_refuse_and_exits_one() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("selfhost.toml");
    std::fs::write(&cfg, "[runners.host]\nenabled = false\n").unwrap();
    let out = doctor(&["--config", cfg.to_str().unwrap()], dir.path());
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("1. Shared server: would refuse"), "{text}");
    assert!(text.contains("7. Skipping the audit"), "{text}");
}

#[test]
fn json_output_has_the_documented_shape() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("selfhost.toml");
    std::fs::write(&cfg, "[runners.host]\nenabled = false\n").unwrap();
    let out = doctor(&["--json", "--config", cfg.to_str().unwrap()], dir.path());
    assert_eq!(out.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["prohibitions"].as_array().unwrap().len(), 7);
    assert_eq!(v["prohibitions"][0]["status"], "would_refuse");
    assert_eq!(v["prohibitions"][0]["codes"][0], "host_not_enabled");
}

#[test]
fn a_missing_file_fails_closed_and_still_reports() {
    let dir = tempfile::tempdir().unwrap();
    let out = doctor(
        &["--config", dir.path().join("absent.toml").to_str().unwrap()],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("cannot read"));
}
