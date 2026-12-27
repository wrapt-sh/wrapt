//! B1: a panic raised while a request is handled never reaches stderr with its payload, and a
//! panic anywhere else still prints through the hook that was installed before ours.
//!
//! The hook writes to the real stderr, so each case runs in a child process: the test binary
//! re-runs itself with `WRAPT_PANIC_CHILD=1` and one child test name. Without the variable the
//! child tests return at once.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::process::Command;

use axum::Router;
use axum::routing::get;
use support::{assert_problem, get as get_request, send, wrapt};

const CHILD: &str = "WRAPT_PANIC_CHILD";
const SECRET: &str = "secret.person@wrapt.example";
const MARKER: &str = "marker-outside-request-7f3a";

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// Re-runs this binary for the child test `name`; returns (success, stdout, stderr).
fn run_child(name: &str) -> (bool, String, String) {
    // The libtest name of a test is its module path without the crate root, then the function name.
    let qualified = match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    };
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            qualified.as_str(),
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        stdout.contains("running 1 test\n") && stdout.contains("1 passed"),
        "the child did not run exactly one test (`{name}`):\n{stdout}"
    );
    (
        out.status.success(),
        stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[tokio::test]
async fn child_request_panic() {
    if !is_child() {
        return;
    }
    async fn boom() -> &'static str {
        panic!("failure for {SECRET}");
    }
    let h = wrapt(Router::new().route("/boom", get(boom)));
    let res = send(&h.app, get_request("/boom")).await;
    assert_problem(500, "internal", &res);
}

#[test]
fn child_outside_request_panic() {
    if !is_child() {
        return;
    }
    wrapt_http::install_panic_hook();
    let caught = std::panic::catch_unwind(|| panic!("{MARKER}"));
    assert!(caught.is_err());
}

#[tokio::test]
async fn child_guarded_panic_after_an_await() {
    if !is_child() {
        return;
    }
    let result = wrapt_http::layers::guard_panics(async {
        tokio::task::yield_now().await;
        panic!("failure for {SECRET}");
    })
    .await;
    assert_eq!(result, Err(wrapt_http::layers::Panicked));
}

#[tokio::test]
async fn guard_panics_passes_a_value_through() {
    let out = wrapt_http::layers::guard_panics(async {
        tokio::task::yield_now().await;
        41 + 1
    })
    .await;
    assert_eq!(out, Ok(42));
}

#[test]
fn a_guarded_panic_is_an_error_and_prints_no_payload() {
    if is_child() {
        return;
    }
    let (ok, stdout, stderr) = run_child("child_guarded_panic_after_an_await");
    assert!(ok, "the child failed:\n{stdout}\n{stderr}");
    assert!(
        stdout.contains("1 passed"),
        "the child did not run:\n{stdout}"
    );
    assert!(
        !stdout.contains(SECRET) && !stderr.contains(SECRET),
        "the payload leaked:\n{stdout}\n{stderr}"
    );
}

#[test]
fn a_panic_inside_a_request_prints_no_payload() {
    if is_child() {
        return;
    }
    let (ok, stdout, stderr) = run_child("child_request_panic");
    assert!(ok, "the child failed:\n{stdout}\n{stderr}");
    assert!(
        stdout.contains("1 passed"),
        "the child did not run:\n{stdout}"
    );
    assert!(
        !stdout.contains(SECRET) && !stderr.contains(SECRET),
        "the payload leaked:\n{stdout}\n{stderr}"
    );
}

#[test]
fn a_panic_outside_a_request_still_uses_the_previous_hook() {
    if is_child() {
        return;
    }
    let (ok, stdout, stderr) = run_child("child_outside_request_panic");
    assert!(ok, "the child failed:\n{stdout}\n{stderr}");
    assert!(
        stdout.contains("1 passed"),
        "the child did not run:\n{stdout}"
    );
    assert!(
        stderr.contains(MARKER),
        "the previous hook was lost:\n{stderr}"
    );
}
