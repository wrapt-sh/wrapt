use super::*;
use std::sync::Mutex;
use tokio::time::Instant;
use wrapt_threadd::driver::tui::{Config, Console, TmuxTui};

#[derive(Default)]
struct NativeTmux {
    calls: Mutex<Vec<Vec<String>>>,
    dead: std::sync::atomic::AtomicBool,
    /// The first exit command (`/exit`, `/quit`) is held until `release_exit` once it has
    /// reached tmux (`exit_entered`): tmux has the keys, the launcher still waits.
    hold_exit: std::sync::atomic::AtomicBool,
    exit_entered: std::sync::atomic::AtomicBool,
    release_exit: tokio::sync::Notify,
}
impl NativeTmux {
    fn has(&self, key: &str) -> bool {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.iter().any(|s| s == key))
    }
}
impl Console for NativeTmux {
    fn available(&self) -> bool {
        true
    }
    fn run(
        &self,
        argv: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String, wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(argv.clone());
            if argv[0] == "list-panes" {
                return Ok(format!(
                    "agent\t%1\t42\t{}\n",
                    u8::from(self.dead.load(Ordering::SeqCst))
                ));
            }
            if argv[0] == "send-keys" && argv.iter().any(|a| a == "/exit" || a == "/quit") {
                if self.hold_exit.swap(false, Ordering::SeqCst) {
                    self.exit_entered.store(true, Ordering::SeqCst);
                    self.release_exit.notified().await;
                }
                self.dead.store(true, Ordering::SeqCst);
            }
            if argv[0] == "respawn-window" {
                self.dead.store(false, Ordering::SeqCst);
            }
            Ok(String::new())
        })
    }
    fn last_activity(
        &self,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Option<Instant>> + Send + '_>> {
        Box::pin(async { Some(Instant::now() - Duration::from_secs(3)) })
    }
}
async fn native(name: &str, behavior: Value) -> (Wrapt, Arc<NativeTmux>) {
    let tmux = Arc::new(NativeTmux::default());
    let backend = tmux.clone();
    let h = Wrapt::with_launcher_factory(name, behavior, move |settings, agent| {
        Arc::new(TmuxTui::with_console(
            settings,
            agent,
            backend,
            Config {
                quiet: Duration::from_secs(2),
                exit_timeout: Duration::from_millis(30),
                poll_interval: Duration::from_millis(5),
                ..Config::default()
            },
        ))
    })
    .await;
    (h, tmux)
}

#[tokio::test]
async fn native_switch_waits_for_chat_idle_and_publishes_console_ownership() {
    let (mut h, tmux) = native("claude", json!({"busy_on_start":true})).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    wait_for(|| {
        matches!(
            h.driver.handle.mode(),
            LockState::Switching {
                to: DriverMode::Console
            }
        )
    })
    .await;
    assert!(!h.logs().iter().any(|v| v["t"] == "stop"));
    assert!(!tmux.has("exec-agent"));
    h.action(json!({"t":"state","busy":false})).await;
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Ok);
    assert!(h.logs().iter().any(|v| v["t"] == "stop"));
    assert!(tmux.has("exec-agent"));
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(h.service.handle.state.status().driver, "console");
    assert!(
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|e| e["data"]["code"] == "driver.switched" && e["data"]["to"] == "console")
    );
    h.finish().await;
}

fn placeholders(tmux: &NativeTmux) -> usize {
    tmux.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a.iter().any(|s| s == "agent-window"))
        .count()
}

/// OS5c-3 D1: while a switch to the console waits for the chat's turn, the agent window is
/// replaced to say so; a switch back to chat puts its usual text back.
#[tokio::test]
async fn the_agent_window_says_a_switch_waits_and_its_cancel_restores_the_usual_text() {
    let (mut h, tmux) = native("claude", json!({"busy_on_start":true})).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    let initial = placeholders(&tmux);
    let window = |h: &Wrapt| {
        let run_dir = h.cfg.run_dir.clone();
        async move {
            wrapt_threadd::agent_window::request(&run_dir, json!({"t":"agent_window"}))
                .await
                .unwrap()
        }
    };
    assert_eq!(window(&h).await["waiting"], false);
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    wait_for(|| placeholders(&tmux) > initial).await;
    assert_eq!(window(&h).await["waiting"], true);
    assert!(!tmux.has("exec-agent"));
    let waiting = placeholders(&tmux);
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Chat)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Skipped);
    wait_for(|| placeholders(&tmux) > waiting).await;
    assert_eq!(window(&h).await["waiting"], false);
    assert!(!tmux.has("exec-agent"));
    h.finish().await;
}

fn launches(tmux: &NativeTmux) -> usize {
    tmux.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a.iter().any(|s| s == "exec-agent"))
        .count()
}

/// Once the console has been told to exit, a switch back cannot cancel
/// the transfer (the console would be reported running while it quits). The transfer to chat
/// completes, then the switch back runs: a new console starts.
#[tokio::test]
async fn a_switch_back_while_the_console_quits_does_not_report_the_quitting_console_running() {
    let (mut h, tmux) = native("claude", json!({})).await;
    h.start().await;
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    assert_eq!(launches(&tmux), 1);
    tmux.hold_exit.store(true, Ordering::SeqCst);
    let driver = h.driver.handle.clone();
    let to_chat = tokio::spawn(async move { driver.request_switch(DriverMode::Chat).await });
    wait_for(|| tmux.exit_entered.load(Ordering::SeqCst)).await;
    let driver = h.driver.handle.clone();
    let back = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    tmux.release_exit.notify_one();
    let to_chat = to_chat.await.unwrap();
    let back = back.await.unwrap();
    assert_eq!(back.outcome, CommandOutcome::Ok, "{:?}", back.detail);
    assert_eq!(
        to_chat.outcome,
        CommandOutcome::Ok,
        "the transfer that told the console to exit completes: {:?}",
        to_chat.detail
    );
    wait_for(|| h.driver.handle.mode() == LockState::Console).await;
    assert_eq!(
        launches(&tmux),
        2,
        "the console in charge is a new one, not the one told to exit"
    );
    h.finish().await;
}

#[tokio::test]
async fn native_switch_interrupts_on_request_before_waiting_for_driver_idle() {
    let (mut h, tmux) = native("claude", json!({"busy_on_start":true})).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move {
        driver
            .request_switch_with_interrupt(DriverMode::Console, true)
            .await
    });
    wait_for(|| h.logs().iter().any(|v| v["t"] == "interrupt")).await;
    assert!(!tmux.has("exec-agent"));
    h.action(json!({"t":"state","busy":false})).await;
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Ok);
    let commands = h.logs();
    let interrupt = commands.iter().position(|v| v["t"] == "interrupt").unwrap();
    let stop = commands.iter().position(|v| v["t"] == "stop").unwrap();
    assert!(interrupt < stop);
    h.finish().await;
}

#[tokio::test]
async fn queued_chat_returns_on_matching_claude_stop_and_delivers_fifo_with_resume() {
    let (mut h, tmux) = native("claude", json!({})).await;
    h.start().await;
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    // A turn is running in the console (a TUI starts idle, like Codex's rollout lifecycle).
    let mut delivered = h.service.handle.subscribe_hooks();
    hook(
        &h,
        "UserPromptSubmit",
        SESSION,
        json!({"prompt":"fictional console prompt"}),
    )
    .await;
    delivered.recv().await.unwrap();
    h.command(send("first queued")).await;
    h.command(send("second queued")).await;
    wait_for(|| h.driver.handle.snapshot().queued == 2).await;
    hook(&h, "Stop", "another-session", json!({})).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!tmux.has("/exit"));
    hook(
        &h,
        "Stop",
        SESSION,
        json!({"last_assistant_message":"fictional answer"}),
    )
    .await;
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    wait_for(|| h.logs().iter().filter(|v| v["t"] == "send").count() == 2).await;
    let sends: Vec<_> = h
        .logs()
        .into_iter()
        .filter(|v| v["t"] == "send")
        .map(|v| v["text"].clone())
        .collect();
    assert_eq!(sends, vec![json!("first queued"), json!("second queued")]);
    assert_eq!(h.starts().last().unwrap()["resume"], true);
    assert_eq!(h.starts().last().unwrap()["session"], SESSION);
    assert!(tmux.has("/exit"));
    assert!(
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|e| e["origin"] == "console" && e["kind"] == "turn.completed")
    );
    h.finish().await;
}

/// Waits until the fake driver has written its session file (a Codex rollout or a Claude
/// transcript) and reported the session. `start()` returns once the fake has logged `start`, but
/// the fake creates the file and its directory only after that: a test that replaces or removes the
/// file earlier races it (the directory may not exist yet, or the fake's own write lands after the
/// test's change). Under load CI lost that race on every retry.
async fn wait_for_fake_session(h: &Wrapt, agent: &str, sid: &str) {
    wait_for(|| {
        h.service
            .handle
            .archive()
            .tracked()
            .is_some_and(|s| s.agent == agent && s.session_id == sid)
    })
    .await;
}

#[tokio::test]
async fn queued_chat_does_not_quit_codex_when_notify_precedes_a_newer_open_turn() {
    use std::io::Write;
    let (mut h, tmux) = native("codex", json!({})).await;
    h.start().await;
    let sid = "fictional-codex-thread";
    wait_for_fake_session(&h, "codex", sid).await;
    let path = h.cfg.data_root.join(format!(
        "home/.codex/sessions/2026/10/25/rollout-example-{sid}.jsonl"
    ));
    let record = |payload: Value| format!("{}\n", json!({"type":"event_msg","payload":payload}));
    std::fs::write(
        &path,
        record(json!({"type":"task_complete","turn_id":"old"})),
    )
    .unwrap();
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(record(json!({"type":"item_completed","turn_id":"new","item":{"type":"UserMessage","content":[{"text":"new turn"}]}})).as_bytes()).unwrap();
    h.command(send("queued")).await;
    hook(
        &h,
        "codex-notify",
        "title-subthread",
        json!({"type":"agent-turn-complete"}),
    )
    .await;
    hook(
        &h,
        "codex-notify",
        sid,
        json!({"type":"agent-turn-complete","turn-id":"old"}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!tmux.has("/quit"));
    assert_eq!(h.driver.handle.snapshot().queued, 1);
    file.write_all(record(json!({"type":"task_complete","turn_id":"new"})).as_bytes())
        .unwrap();
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    wait_for(|| {
        h.logs()
            .iter()
            .any(|v| v["t"] == "send" && v["text"] == "queued")
    })
    .await;
    assert!(tmux.has("/quit"));
    assert_eq!(h.starts().last().unwrap()["resume"], true);
    h.finish().await;
}

#[tokio::test]
async fn tui_exiting_itself_resumes_chat_without_a_quit_command() {
    let (mut h, tmux) = native("claude", json!({})).await;
    h.start().await;
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    tmux.dead.store(true, Ordering::SeqCst);
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    assert_eq!(h.starts().last().unwrap()["resume"], true);
    assert!(!tmux.has("/exit"));
    assert!(tmux.has("agent-window"));
    h.finish().await;
}

#[tokio::test]
async fn idle_reader_failure_retains_console_lock_and_never_starts_an_overlapping_driver() {
    let (mut h, tmux) = native("codex", json!({})).await;
    h.start().await;
    wait_for_fake_session(&h, "codex", "fictional-codex-thread").await;
    let path = h
        .cfg
        .data_root
        .join("home/.codex/sessions/2026/10/25/rollout-example-fictional-codex-thread.jsonl");
    std::fs::write(&path, "invalid fixture record\n").unwrap();
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    h.command(send("wait safely")).await;
    wait_for(|| h.driver.handle.snapshot().error == Some(driver::StartError::Console)).await;
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(h.driver.handle.snapshot().queued, 1);
    assert_eq!(h.starts().len(), 1);
    assert!(!tmux.has("/quit"));
    h.finish().await;
}

#[tokio::test]
async fn console_restores_a_missing_session_archive_before_launching_a_resume() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let (mut h, tmux) = native("claude", json!({})).await;
    h.start().await;
    wait_for_fake_session(&h, "claude", SESSION).await;
    let path = h
        .cfg
        .data_root
        .join(format!("home/.claude/projects/-workspace/{SESSION}.jsonl"));
    std::fs::remove_file(path).unwrap();
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    let request = h.peer.kind("need_restore").await;
    assert_eq!(request["session_id"], SESSION);
    assert!(!tmux.has("exec-agent"));
    let bytes = b"fictional restored transcript\n";
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(bytes).unwrap();
    h.peer.send(json!({"t":"restore_session","agent":"claude","session_id":SESSION,
        "path":format!("projects/-restored/{SESSION}.jsonl"),"sha256":format!("{:x}",Sha256::digest(bytes)),"part":0,"parts":1,
        "content_b64":base64::engine::general_purpose::STANDARD.encode(gzip.finish().unwrap())})).await;
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Ok);
    let calls = tmux.calls.lock().unwrap().clone();
    let launch = calls
        .iter()
        .find(|a| a.iter().any(|v| v == "exec-agent"))
        .unwrap();
    let spec = wrapt_threadd::exec_agent::fetch(&h.cfg.run_dir, &launch[7])
        .await
        .unwrap();
    assert_eq!(&spec.argv[1..3], ["--resume", SESSION]);
    assert!(!spec.argv.iter().any(|s| s == "--disallowedTools"));
    h.finish().await;
}

#[tokio::test]
async fn placeholder_is_retained_and_refreshes_from_chat_to_none() {
    let (mut h, tmux) = native("claude", json!({})).await;
    h.start().await;
    assert!(tmux.has("agent-window"));
    assert!(tmux.has("remain-on-exit"));
    let initial = tmux
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a.iter().any(|s| s == "agent-window"))
        .count();
    h.command(DriverCommandBody::Stop).await;
    assert_eq!(h.service.handle.state.status().driver, "none");
    let stopped = tmux
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a.iter().any(|s| s == "agent-window"))
        .count();
    assert!(
        stopped > initial,
        "the placeholder must replace its chat text when the agent stops"
    );
    h.finish().await;
}

/// Without session evidence Claude's console starts the thread's own session id (TH-6,
/// 2026-10-26: a switch before the first turn used to fail and leave no driver).
#[tokio::test]
async fn console_without_session_evidence_starts_claude_on_the_thread_session() {
    let (mut h, tmux) = native("claude", json!({})).await;
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    h.peer.kind("need_seat").await;
    h.deliver_seat().await;
    let restore = h.peer.kind("need_restore").await;
    h.peer.send(json!({"t":"restore_unavailable","agent":restore["agent"],"session_id":restore["session_id"],"reason":"none"})).await;
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Ok);
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert!(tmux.has("exec-agent"));
    h.finish().await;
}

/// A console opened before the first turn hands back to chat for the first
/// message. No Stop hook ever arrives (no turn ran), so the TUI must start idle; the quiet pane
/// is still required.
#[tokio::test]
async fn fresh_claude_console_hands_back_for_the_first_chat_message() {
    let (mut h, tmux) = native("claude", json!({"no_session_file":true})).await;
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    h.peer.kind("need_seat").await;
    h.deliver_seat().await;
    let restore = h.peer.kind("need_restore").await;
    h.peer.send(json!({"t":"restore_unavailable","agent":restore["agent"],"session_id":restore["session_id"],"reason":"none"})).await;
    assert_eq!(switch.await.unwrap().outcome, CommandOutcome::Ok);
    assert!(tmux.has("exec-agent"));
    assert_eq!(
        h.command(send("first message")).await.outcome,
        CommandOutcome::Ok
    );
    h.serve_until(|h| {
        h.logs()
            .iter()
            .any(|v| v["t"] == "send" && v["text"] == "first message")
    })
    .await;
    assert!(tmux.has("/exit"));
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    h.finish().await;
}

/// Codex has no thread id before its first chat turn, so it cannot open in the console yet.
#[tokio::test]
async fn codex_console_without_session_evidence_fails_without_claiming_the_console_lock() {
    let (mut h, tmux) = native("codex", json!({})).await;
    let driver = h.driver.handle.clone();
    let switch = tokio::spawn(async move { driver.request_switch(DriverMode::Console).await });
    h.peer.kind("need_seat").await;
    h.deliver_seat().await;
    let result = switch.await.unwrap();
    assert_eq!(result.outcome, CommandOutcome::Failed);
    assert!(result.detail.unwrap().contains("Codex"));
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert!(!tmux.has("exec-agent"));
    h.finish().await;
}
