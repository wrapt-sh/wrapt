use crate::common::*;
use secrecy::SecretString;
use serde_json::json;
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tokio::{io::AsyncWriteExt, process::Command};
use wrapt_threadd::{
    agent, agent_window,
    exec_agent::ExecSpec,
    protocol::{CommandResult, DriverCommand, DriverCommandBody},
};

#[derive(Default)]
struct Capture(Mutex<Vec<DriverCommand>>);
impl agent::CommandHandler for Capture {
    fn handle(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = CommandResult> + Send + '_>> {
        Box::pin(async {
            self.0.lock().unwrap().push(command);
            CommandResult::ok()
        })
    }
}

#[tokio::test]
async fn agent_window_prints_agent_names_and_enter_requests_console_at_current_generation() {
    for (name, label) in [("claude", "Claude Code"), ("codex", "Codex")] {
        let dir = temp();
        let cfg = settings(dir.path());
        let service = agent::Service::start(cfg.clone(), wrapt_threadd::State::default())
            .await
            .unwrap();
        let mut peer = Peer::connect(&cfg).await;
        peer.kind("hello").await;
        let mut binding = fixture("thread_binding");
        binding["agent"] = name.into();
        peer.send(json!({"t":"binding","binding":binding})).await;
        peer.send(json!({"t":"ping"})).await;
        peer.kind("pong").await;
        let capture = Arc::new(Capture::default());
        service.handle.set_command_handler(capture.clone());
        service.handle.state.set_driver("chat");
        let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
            .args(["agent-window", "--run-dir", cfg.run_dir.to_str().unwrap()])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"\n").await.unwrap();
        let result = child.wait_with_output().await.unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout).unwrap(),
            format!("Chat has the agent ({label}). Press Enter to continue in console.\n")
        );
        {
            let commands = capture.0.lock().unwrap();
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].generation, 3);
            assert_eq!(
                commands[0].body,
                DriverCommandBody::SwitchDriver {
                    to: "console".into(),
                    interrupt: false
                }
            );
        }
        service.handle.state.set_driver("none");
        let result = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
            .args(["agent-window", "--run-dir", cfg.run_dir.to_str().unwrap()])
            .output()
            .await
            .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, b"No agent is running.\n");
        assert_eq!(capture.0.lock().unwrap().len(), 1);
        service.shutdown().await;
    }
}

#[test]
fn placeholder_texts_are_stable() {
    assert_eq!(agent_window::text("none", "claude"), "No agent is running.");
    assert_eq!(
        agent_window::text("chat", "claude"),
        "Chat has the agent (Claude Code). Press Enter to continue in console."
    );
    assert_eq!(
        agent_window::text("chat", "codex"),
        "Chat has the agent (Codex). Press Enter to continue in console."
    );
    assert_eq!(
        agent_window::text("chat", "opencode"),
        "Chat has the agent (OpenCode). Press Enter to continue in console."
    );
    for (agent, name) in [
        ("claude", "Claude Code"),
        ("codex", "Codex"),
        ("opencode", "OpenCode"),
    ] {
        assert_eq!(
            agent_window::waiting_text(agent),
            format!("{name} is finishing its turn in chat. It continues here when the turn ends.")
        );
    }
}

/// Records the order in which commands reach it; it is slow to take the first one.
#[derive(Default)]
struct SlowFirst(Mutex<Vec<u64>>);
impl agent::CommandHandler for SlowFirst {
    fn handle(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = CommandResult> + Send + '_>> {
        Box::pin(async move {
            if command.seq == 1 {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            self.0.lock().unwrap().push(command.seq);
            CommandResult::ok()
        })
    }
}

/// Switches of one batch reach the supervisor in their order, even when
/// handing one over takes a while; otherwise "Console, then Chat" could end in the console.
#[tokio::test]
async fn switches_of_one_batch_reach_the_handler_in_their_order() {
    let dir = temp();
    let cfg = settings(dir.path());
    let service = agent::Service::start(cfg.clone(), wrapt_threadd::State::default())
        .await
        .unwrap();
    let mut peer = Peer::connect(&cfg).await;
    peer.kind("hello").await;
    peer.send(json!({"t":"binding","binding":fixture("thread_binding")}))
        .await;
    peer.send(json!({"t":"ping"})).await;
    peer.kind("pong").await;
    let handler = Arc::new(SlowFirst::default());
    service.handle.set_command_handler(handler.clone());
    peer.send(json!({"t":"commands","commands":[
        {"seq":1,"generation":3,"kind":"switch_driver","to":"console","interrupt":false},
        {"seq":2,"generation":3,"kind":"switch_driver","to":"chat","interrupt":false}]}))
        .await;
    let first = peer.kind("ack").await;
    let second = peer.kind("ack").await;
    assert_eq!(
        (first["seq"].clone(), second["seq"].clone()),
        (json!(1), json!(2))
    );
    assert_eq!(handler.0.lock().unwrap().clone(), [1, 2]);
    service.shutdown().await;
}

/// OS5c-3 D1: while a switch to the console waits for the chat's turn, the agent window says so
/// and asks for nothing (no Enter, no second switch).
#[tokio::test]
async fn agent_window_says_the_agent_finishes_its_turn_while_a_switch_waits() {
    let dir = temp();
    let cfg = settings(dir.path());
    let service = agent::Service::start(cfg.clone(), wrapt_threadd::State::default())
        .await
        .unwrap();
    let mut peer = Peer::connect(&cfg).await;
    peer.kind("hello").await;
    let mut binding = fixture("thread_binding");
    binding["agent"] = "opencode".into();
    peer.send(json!({"t":"binding","binding":binding})).await;
    peer.send(json!({"t":"ping"})).await;
    peer.kind("pong").await;
    let capture = Arc::new(Capture::default());
    service.handle.set_command_handler(capture.clone());
    service.handle.state.set_driver("chat");
    service.handle.state.set_console_waiting(true);
    let reply = agent_window::request(&cfg.run_dir, json!({"t":"agent_window"}))
        .await
        .unwrap();
    assert_eq!(reply["waiting"], true);
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args(["agent-window", "--run-dir", cfg.run_dir.to_str().unwrap()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // It stays in the pane until threadd replaces it (tmux would print "Pane is dead" under the
    // text), and Enter does not ask for a second switch.
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"\n").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        child.try_wait().unwrap().is_none(),
        "the waiting placeholder left its pane"
    );
    drop(stdin);
    let result = child.wait_with_output().await.unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "OpenCode is finishing its turn in chat. It continues here when the turn ends.\n"
    );
    assert!(capture.0.lock().unwrap().is_empty());
    service.handle.state.set_console_waiting(false);
    let reply = agent_window::request(&cfg.run_dir, json!({"t":"agent_window"}))
        .await
        .unwrap();
    assert_eq!(reply["waiting"], false);
    service.shutdown().await;
}

#[tokio::test]
async fn exec_agent_cli_fetches_secret_environment_execs_and_removes_inherited_credentials() {
    // Load the newly linked binary before starting the real thirty-second capability clock.
    // macOS can defer first execution while validating a rebuilt executable.
    let loaded = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .arg("--version")
        .output()
        .await
        .unwrap();
    assert!(loaded.status.success());
    let dir = temp();
    let cfg = settings(dir.path());
    let service = agent::Service::start(cfg.clone(), wrapt_threadd::State::default())
        .await
        .unwrap();
    let ticket = service
        .handle
        .issue_exec(ExecSpec {
            argv: vec!["/usr/bin/env".into()],
            cwd: dir.path().into(),
            env: BTreeMap::from([
                (
                    "CLAUDE_CODE_OAUTH_TOKEN".into(),
                    SecretString::from("fictional-seat"),
                ),
                (
                    "ACME_API_TOKEN".into(),
                    SecretString::from("fictional-acme"),
                ),
                ("WRAPT_TOKEN".into(), SecretString::from("fictional-wrapt")),
            ]),
        })
        .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args([
            "exec-agent",
            &ticket,
            "--run-dir",
            cfg.run_dir.to_str().unwrap(),
        ])
        .env("WRAPT_TOKEN", "fictional-parent-token")
        .env("FICTIONAL_PARENT_SECRET", "fictional-parent")
        .env("TERM", "xterm-256color")
        .output()
        .await
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let environment = String::from_utf8(result.stdout).unwrap();
    assert!(
        environment
            .lines()
            .any(|l| l == "CLAUDE_CODE_OAUTH_TOKEN=fictional-seat")
    );
    assert!(
        environment
            .lines()
            .any(|l| l == "ACME_API_TOKEN=fictional-acme")
    );
    assert!(environment.lines().any(|l| l == "TERM=xterm-256color"));
    assert!(!environment.contains("WRAPT_TOKEN"));
    assert!(!environment.contains("FICTIONAL_PARENT_SECRET"));
    assert!(result.stderr.is_empty());
    let result = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args([
            "exec-agent",
            &ticket,
            "--run-dir",
            cfg.run_dir.to_str().unwrap(),
        ])
        .output()
        .await
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("fictional-seat"));
    service.shutdown().await;
}

#[tokio::test]
async fn pending_exec_survives_binding_replay_but_is_revoked_when_the_fence_changes() {
    let dir = temp();
    let cfg = settings(dir.path());
    let service = agent::Service::start(cfg.clone(), wrapt_threadd::State::default())
        .await
        .unwrap();
    let mut peer = Peer::connect(&cfg).await;
    peer.kind("hello").await;
    peer.bind(3).await;
    let issue = || {
        service
            .handle
            .issue_exec(ExecSpec {
                argv: vec!["/usr/bin/true".into()],
                env: BTreeMap::new(),
                cwd: dir.path().into(),
            })
            .unwrap()
    };
    let first = issue();
    peer.bind(3).await;
    assert!(
        wrapt_threadd::exec_agent::fetch(&cfg.run_dir, &first)
            .await
            .is_ok()
    );
    let second = issue();
    peer.bind(4).await;
    assert!(
        wrapt_threadd::exec_agent::fetch(&cfg.run_dir, &second)
            .await
            .is_err()
    );
    service.shutdown().await;
}

#[test]
fn loop_run_window_text_is_stable() {
    assert_eq!(
        agent_window::loop_run_text(),
        "This thread is a loop run: its agent works unattended in chat."
    );
}

#[tokio::test]
async fn loop_run_window_shows_a_note_and_a_local_console_switch_is_refused() {
    let dir = temp();
    let cfg = settings(dir.path());
    let service = agent::Service::start(cfg.clone(), wrapt_threadd::State::default())
        .await
        .unwrap();
    let mut peer = Peer::connect(&cfg).await;
    peer.kind("hello").await;
    let mut binding = fixture("thread_binding_loop_run");
    binding["generation"] = 3.into();
    peer.send(json!({"t":"binding","binding":binding})).await;
    peer.send(json!({"t":"ping"})).await;
    peer.kind("pong").await;
    let capture = Arc::new(Capture::default());
    service.handle.set_command_handler(capture.clone());
    service.handle.state.set_driver("chat");

    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-threadd"))
        .args(["agent-window", "--run-dir", cfg.run_dir.to_str().unwrap()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"\n").await.unwrap();
    let result = child.wait_with_output().await.unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "This thread is a loop run: its agent works unattended in chat.\n"
    );

    let response = agent_window::request(
        &cfg.run_dir,
        json!({"t":"switch_driver","to":"console","interrupt":false}),
    )
    .await
    .unwrap();
    assert_eq!(response["outcome"], "failed");
    assert_eq!(
        response["detail"],
        "a loop run has no console; its run drives the agent"
    );
    assert!(
        capture.0.lock().unwrap().is_empty(),
        "the supervisor was never asked"
    );
    service.shutdown().await;
}
