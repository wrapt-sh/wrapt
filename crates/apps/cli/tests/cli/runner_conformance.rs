//! `wrapt runner conformance` against real runner processes: the `wrapt` binary serving the fake,
//! shell-script runners that misbehave, and `--manifest`. No server, no login (OS4e D1).
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const WP: &str = env!("CARGO_BIN_EXE_wrapt");

/// What the fake reports in `initialize` (copied from a real run).
const CAPABILITIES: &str = r#"{"console":"tunnel","docker_in_thread":"privileged-vm","egress":"host-guard","guest_transport":"exec","image":"oci","isolation":"vm","max_limits":{"cpus":6,"memory_mib":6144},"max_running":3,"max_session_hours":null,"memory_suspend":false,"persistence":"volume","provider":"fake","reachability":"lan","runtime_files":true,"secrets":"tmpfs","sizes":["2x8","4x16","8x32","16x64"],"snapshot_kind":"copy","snapshots":true,"workspace_quota":false,"zones":["local"]}"#;

fn wp(args: &[&str]) -> Output {
    let mut cmd = Command::new(WP);
    for (name, _) in std::env::vars() {
        if name.starts_with("WRAPT_") {
            cmd.env_remove(name);
        }
    }
    cmd.args(args).output().unwrap()
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A runner that answers `initialize` with the fake's capabilities and fails every other call.
fn erroring_runner(dir: &Path) -> PathBuf {
    script(
        dir,
        "erroring.sh",
        &format!(
            r#"read line
[ -n "$1" ] && printf '%s\n' "$line" > "$1"
id=${{line#*\"id\":}}; id=${{id%%[,\}}]*}}
printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocol_version":1,"name":"broken","version":"0","capabilities":{CAPABILITIES},"conformance":true}}}}\n' "$id"
while read line; do
  id=${{line#*\"id\":}}; id=${{id%%[,\}}]*}}
  case "$id" in ''|*[!0-9]*) continue;; esac
  printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32021,"message":"broken on purpose"}}}}\n' "$id"
done
"#
        ),
    )
}

#[test]
fn the_fake_served_by_wp_passes_and_prints_every_case() {
    let out = wp(&[
        "runner",
        "conformance",
        WP,
        "--arg",
        "runner",
        "--arg",
        "serve-fake",
    ]);
    let stdout = text(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout}\n{}",
        text(&out.stderr)
    );
    assert!(stdout.contains("PASS"), "{stdout}");
    assert!(!stdout.contains("FAIL"), "{stdout}");
    let last = stdout.trim_end().lines().last().unwrap();
    assert!(last.contains("0 failed") && last.contains("PASS"), "{last}");
    let cases = stdout.lines().filter(|l| l.starts_with("PASS")).count();
    assert!(cases >= 19, "{stdout}");
}

#[test]
fn json_output_is_a_parseable_report() {
    let out = wp(&[
        "runner",
        "conformance",
        WP,
        "--arg",
        "runner",
        "--arg",
        "serve-fake",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["result"], "pass");
    assert_eq!(report["summary"]["failed"], 0);
    assert!(report["cases"].as_array().unwrap().len() >= 19);
}

#[test]
fn a_runner_that_errors_every_call_fails_and_the_report_names_the_cases() {
    let dir = tempfile::tempdir().unwrap();
    let runner = erroring_runner(dir.path());
    let out = wp(&["runner", "conformance", runner.to_str().unwrap()]);
    let stdout = text(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{stdout}\n{}",
        text(&out.stderr)
    );
    assert!(stdout.contains("FAIL"), "{stdout}");
    assert!(stdout.contains("broken on purpose"), "{stdout}");
    assert!(stdout.contains("capabilities_are_coherent") || stdout.contains("FAIL    "));
    assert!(stdout.trim_end().lines().last().unwrap().contains("FAILED"));

    let json = wp(&["runner", "conformance", runner.to_str().unwrap(), "--json"]);
    assert_eq!(json.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["result"], "failed");
    assert!(report["summary"]["failed"].as_u64().unwrap() > 0);
}

#[test]
fn the_config_file_reaches_initialize() {
    let dir = tempfile::tempdir().unwrap();
    let runner = erroring_runner(dir.path());
    let config = dir.path().join("config.json");
    fs::write(&config, r#"{"region":"zone-example"}"#).unwrap();
    let seen = dir.path().join("initialize.txt");
    let out = wp(&[
        "runner",
        "conformance",
        runner.to_str().unwrap(),
        "--arg",
        seen.to_str().unwrap(),
        "--config",
        config.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let line = fs::read_to_string(&seen).unwrap();
    assert!(line.contains("zone-example"), "{line}");

    let missing = wp(&[
        "runner",
        "conformance",
        runner.to_str().unwrap(),
        "--config",
        dir.path().join("nope.json").to_str().unwrap(),
    ]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(text(&missing.stderr).trim_end().lines().count(), 1);
}

#[test]
fn a_missing_binary_is_one_readable_line_and_exit_1() {
    let out = wp(&["runner", "conformance", "/nonexistent/acme-runner"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let err = text(&out.stderr);
    assert_eq!(err.trim_end().lines().count(), 1, "{err}");
    assert!(err.contains("acme-runner"), "{err}");
}

#[test]
fn an_unsupported_protocol_version_is_one_readable_line_and_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let runner = script(
        dir.path(),
        "v2.sh",
        r#"read line
id=${line#*\"id\":}; id=${id%%[,\}]*}
printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32001,"message":"unsupported protocol","data":{"supported":[2]}}}\n' "$id"
"#,
    );
    let out = wp(&["runner", "conformance", runner.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let err = text(&out.stderr);
    assert_eq!(err.trim_end().lines().count(), 1, "{err}");
    assert!(err.to_lowercase().contains("protocol"), "{err}");
}

#[test]
fn a_runner_without_probes_is_incomplete_and_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    // The host asks for probes; this shim tells the fake it did not.
    let runner = script(
        dir.path(),
        "no-probes.sh",
        &format!(
            r#"/usr/bin/awk '{{ sub(/"conformance":true/, "\"conformance\":false"); print; fflush() }}' | exec {WP} runner serve-fake
"#
        ),
    );
    let out = wp(&["runner", "conformance", runner.to_str().unwrap()]);
    let stdout = text(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{stdout}\n{}",
        text(&out.stderr)
    );
    assert!(stdout.contains("NOT-RUN"), "{stdout}");
    assert!(stdout.contains("INCOMPLETE"), "{stdout}");
}

fn manifest(dir: &Path, wrapper: &str, capabilities: &str) -> PathBuf {
    fs::create_dir_all(dir.join("bin")).unwrap();
    script(
        dir,
        "bin/runner.sh",
        &format!("exec {WP} runner serve-fake {wrapper}\n"),
    );
    let path = dir.join("wrapt-plugin.json");
    fs::write(
        &path,
        format!(
            r#"{{
  "plugin": {{"id": "acme-sandbox", "name": "Acme sandbox", "version": "1.0.0", "kind": "runner", "tier": "service", "license": "Apache-2.0"}},
  "compat": {{"wrapt": ">=1.0, <2", "plugin_api": "1"}},
  "runner": {{"id": "acme-sandbox", "binary": "bin/runner.sh", "capabilities": {capabilities}}}
}}"#
        ),
    )
    .unwrap();
    path
}

#[test]
fn a_manifest_resolves_the_binary_and_checks_the_declared_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let path = manifest(dir.path(), "", r#"{"isolation": "vm", "snapshots": true}"#);
    // Run from another directory: the binary resolves against the manifest, not the cwd.
    let out = Command::new(WP)
        .current_dir(std::env::temp_dir())
        .args([
            "runner",
            "conformance",
            "--manifest",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
}

#[test]
fn a_capability_mismatch_with_the_manifest_fails_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = manifest(dir.path(), "", r#"{"isolation": "container"}"#);
    let out = wp(&[
        "runner",
        "conformance",
        "--manifest",
        path.to_str().unwrap(),
    ]);
    let stdout = text(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{stdout}\n{}",
        text(&out.stderr)
    );
    assert!(stdout.contains("manifest declares isolation"), "{stdout}");
    assert!(stdout.contains("runner reports"), "{stdout}");

    let json = wp(&[
        "runner",
        "conformance",
        "--manifest",
        path.to_str().unwrap(),
        "--json",
    ]);
    let report: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["result"], "failed");
}

#[test]
fn a_manifest_and_a_binary_are_mutually_exclusive() {
    let dir = tempfile::tempdir().unwrap();
    let path = manifest(dir.path(), "", "{}");
    let out = wp(&[
        "runner",
        "conformance",
        WP,
        "--manifest",
        path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2));
    // Neither a binary nor a manifest is a usage error too.
    assert_eq!(wp(&["runner", "conformance"]).status.code(), Some(2));
}

#[test]
fn a_manifest_without_a_runner_table_is_refused_in_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wrapt-plugin.json");
    fs::write(
        &path,
        r#"{"plugin": {"id": "acme-sandbox", "name": "Acme", "version": "1.0.0", "kind": "runner", "tier": "service", "license": "Apache-2.0"},
            "compat": {"wrapt": ">=1.0, <2", "plugin_api": "1"}}"#,
    )
    .unwrap();
    let out = wp(&[
        "runner",
        "conformance",
        "--manifest",
        path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr).trim_end().lines().count(), 1);
}
