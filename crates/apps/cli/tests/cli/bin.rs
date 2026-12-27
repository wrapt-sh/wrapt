//! The real binary (plan E5): `--help`, `--version`, a usage error, and `WRAPT_TOKEN` against
//! the in-process server. Needs `WRAPT_TEST_DATABASE_URL` for the last case.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::process::Command;

use support::TestServer;

fn wrapt() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrapt"));
    // Nothing from the developer's shell leaks in.
    for (name, _) in std::env::vars() {
        if name.starts_with("WRAPT_") {
            cmd.env_remove(name);
        }
    }
    cmd
}

#[test]
fn help_and_version() {
    let out = wrapt().arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("Usage: wrapt") && text.contains("whoami"),
        "{text}"
    );
    let out = wrapt().arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.trim(), format!("wrapt {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn a_usage_error_exits_2() {
    let out = wrapt().arg("nonsense").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8(out.stderr).unwrap().contains("Usage"));
}

#[test]
fn a_refused_connection_exits_1() {
    let out = wrapt()
        .args(["--server", "http://127.0.0.1:1", "whoami"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let e: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(e["code"], "network_error");
}

#[tokio::test]
async fn wrapt_token_works_against_a_server() {
    let s = TestServer::start().await;
    let pat = s.pat(None).await;
    let url = s.url();
    let token = pat.token.clone();
    // The child blocks; the server runs on this runtime's other threads.
    let (ok, no_token) = tokio::task::spawn_blocking(move || {
        let ok = wrapt()
            .env("WRAPT_URL", &url)
            .env("WRAPT_TOKEN", &token)
            .args(["--format", "json", "whoami"])
            .output()
            .unwrap();
        let no_token = wrapt()
            .env("WRAPT_URL", &url)
            .arg("whoami")
            .output()
            .unwrap();
        (ok, no_token)
    })
    .await
    .unwrap();
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(v["kind"], "pat");
    assert!(!String::from_utf8_lossy(&ok.stderr).contains(&pat.token));
    assert_eq!(no_token.status.code(), Some(3));
    s.shutdown().await;
}
