//! Hook policy and the image-compatible socket-first transport.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

// The hook's own budget is 200 ms (plan D5), a design goal measured in CI, never gated (owner rule
// 2026-10-25): these tests prove the hook is not held up by a blocked stdin or socket, with a bound
// generous enough for a loaded machine.
const NOT_BLOCKED: Duration = Duration::from_secs(2);

fn warm_binary() {
    // macOS validates a newly linked executable on first launch. Exclude that OS work from
    // the hook's I/O deadline, while still measuring a complete subsequent process invocation.
    assert!(
        Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
            .arg("version")
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
}

fn hook(dir: &std::path::Path, event: &str, payload: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args(["hook", event])
        .env("WRAPT_THREADD_RUN_DIR", dir)
        .env("WRAPT_THREADD_THREAD_JSON", dir.join("thread.json"))
        .env("WRAPT_THREADD_STUB_SPOOL", dir.join("spool"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn pretooluse_policy_table() {
    let dir = tempfile::tempdir().unwrap();
    // A configured default branch supplements main/master, including multiple repositories.
    std::fs::write(
        dir.path().join("thread.json"),
        r#"{"repos":[{"base_branch":"release"}]}"#,
    )
    .unwrap();
    let rows = [
        (
            "Write",
            json!({"file_path":"/etc/claude-code/settings.json"}),
            true,
        ),
        ("Edit", json!({"file_path":"/etc/claude-code/a"}), true),
        ("MultiEdit", json!({"file_path":"/etc/claude-code/a"}), true),
        (
            "Write",
            json!({"file_path":"/etc/claude-code-extra/a"}),
            false,
        ),
        (
            "Write",
            json!({"file_path":"/data/workspace/file.rs"}),
            false,
        ),
        (
            "Write",
            json!({"file_path":"/etc/other/../claude-code/a"}),
            true,
        ),
        (
            "Read",
            json!({"file_path":"/etc/claude-code/settings.json"}),
            false,
        ),
        ("WebSearch", json!({"query":"fictional example"}), false),
        (
            "Bash",
            json!({"command":"cat /etc/claude-code/settings.json"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"echo x > /etc/claude-code/a"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"echo x >>'/etc/claude-code/a'"}),
            true,
        ),
        ("Bash", json!({"command":"tee -a /etc/claude-code/a"}), true),
        (
            "Bash",
            json!({"command":"cp safe /etc/claude-code/a"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"cp /etc/claude-code/a safe"}),
            false,
        ),
        ("Bash", json!({"command":"mv safe /etc/claude-code/"}), true),
        (
            "Bash",
            json!({"command":"install -m 644 safe /etc/claude-code/a"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"sed -i 's/a/b/' /etc/claude-code/a"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"sed -i.bak 's/a/b/' /etc/claude-code/a"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"sed 's/a/b/' /etc/claude-code/a"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"cp -t /etc/claude-code safe"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"git push --force origin main"}),
            true,
        ),
        ("Bash", json!({"command":"git push -f origin master"}), true),
        (
            "Bash",
            json!({"command":"git push --force-with-lease origin main"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"git push --force-with-lease=refs/heads/main:abc origin HEAD:main"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"git push origin +HEAD:refs/heads/master"}),
            true,
        ),
        ("Bash", json!({"command":"git push origin +release"}), true),
        (
            "Bash",
            json!({"command":"git push -f origin feature:release"}),
            true,
        ),
        ("Bash", json!({"command":"git push origin main"}), false),
        (
            "Bash",
            json!({"command":"git push -f origin feature"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"git push origin +HEAD:feature"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"git push origin feature:main"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"git -C /data/workspace/repo push --force origin main"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"echo ok && git push origin +HEAD:main"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"git push --force --all origin"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"git push --force origin :feature"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"echo 'git push --force origin main'"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"echo /etc/claude-code/a > /data/workspace/output"}),
            false,
        ),
    ];
    for (tool, input, denied) in rows {
        let payload = json!({"tool_name":tool,"tool_input":input});
        let out = hook(dir.path(), "PreToolUse", &payload.to_string());
        assert!(out.stderr.is_empty(), "{tool} {input}");
        let actual = if out.stdout.is_empty() {
            false
        } else {
            let v: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PreToolUse");
            assert!(
                v["hookSpecificOutput"]["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
                    .len()
                    > 5
            );
            v["hookSpecificOutput"]["permissionDecision"] == "deny"
        };
        assert_eq!(actual, denied, "{tool} {input}");
    }
}

#[test]
fn hook_delivers_to_socket_before_spool_within_budget() {
    warm_binary();
    let dir = tempfile::Builder::new()
        .prefix("hk")
        .tempdir_in("/tmp")
        .unwrap();
    let listener = UnixListener::bind(dir.path().join("threadd.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let began = Instant::now();
    let output = hook(dir.path(), "Stop", r#"{"session_id":"fictional"}"#);
    assert!(began.elapsed() < NOT_BLOCKED);
    assert!(output.status.success());
    let (stream, _) = listener
        .accept()
        .expect("hook must try the live daemon first");
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"t":"hook","event":"Stop","payload":{"session_id":"fictional"}})
    );
    assert!(!dir.path().join("spool/hooks.jsonl").exists());
}

#[test]
fn hook_spools_when_daemon_is_absent_within_budget() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let began = Instant::now();
    let out = hook(dir.path(), "Stop", "{}");
    assert!(began.elapsed() < NOT_BLOCKED);
    assert!(out.status.success());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("spool/hooks.jsonl")).unwrap(),
        "{\"event\":\"Stop\",\"payload\":{}}\n"
    );
}

#[test]
fn blocked_stdin_cannot_hold_up_hook() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args(["hook", "Stop"])
        .env("WRAPT_THREADD_RUN_DIR", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let began = Instant::now();
    while child.try_wait().unwrap().is_none() && began.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(2));
    }
    let exited = child.try_wait().unwrap().is_some();
    if !exited {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(exited && began.elapsed() < NOT_BLOCKED);
}

#[test]
fn hook_spools_if_socket_stops_accepting_payload() {
    warm_binary();
    let dir = tempfile::Builder::new()
        .prefix("hk")
        .tempdir_in("/tmp")
        .unwrap();
    let _listener = UnixListener::bind(dir.path().join("threadd.sock")).unwrap();
    // Exceeds the socket send buffer; the listener deliberately never reads or accepts.
    let payload = json!({"text":"x".repeat(512*1024)}).to_string();
    let began = Instant::now();
    let output = hook(dir.path(), "Stop", &payload);
    assert!(began.elapsed() < NOT_BLOCKED);
    assert!(output.status.success());
    let line = std::fs::read(dir.path().join("spool/hooks.jsonl")).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&line).unwrap()["payload"],
        serde_json::from_str::<Value>(&payload).unwrap()
    );
}

#[test]
fn shell_rule_edge_cases() {
    let rows = [
        ("echo '>' '/etc/claude-code/a'", false),
        ("echo 'tee /etc/claude-code/a'", false),
        ("cp -t/etc/claude-code safe", true),
        ("cp --target-directory=/etc/claude-code safe", true),
        ("bash -c 'echo x >/etc/claude-code/a'", true),
        ("sudo tee /etc/claude-code/a", true),
        ("git push --force --tags origin", false),
        (
            "git push --force origin refs/heads/main:refs/heads/feature",
            false,
        ),
        ("git push --force origin feature:refs/heads/main", true),
        ("git push origin +refs/heads/*:refs/heads/*", true),
        ("git push --force-with-lease origin", true),
        (
            "git push --force origin feature --push-option example",
            false,
        ),
    ];
    for (command, denied) in rows {
        assert_eq!(
            wrapt_threadd::hooks::denial(
                &json!({"tool_name":"Bash","tool_input":{"command":command}}),
                &Value::Null
            )
            .is_some(),
            denied,
            "{command}"
        );
    }
}
