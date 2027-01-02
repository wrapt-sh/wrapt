use crate::{common::*, fake};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use wrapt_threadd::{
    Settings, State, agent,
    driver::{self, DriverMode, LockState, Request, Transition, TuiLauncher},
    protocol::{CommandOutcome, DriverCommand, DriverCommandBody, SeatUnavailableReason},
    seat::AcquireError,
};

const SESSION: &str = "0190a1b2-0000-7000-8000-00000000000b";

fn timing() -> driver::Config {
    driver::Config {
        seat_timeout: Duration::from_secs(3),
        credentials_timeout: Duration::from_millis(60),
        restore_timeout: Duration::from_secs(3),
        hello_timeout: Duration::from_secs(3),
        stop_timeout: Duration::from_millis(100),
        term_timeout: Duration::from_millis(500),
        restart_initial: Duration::from_millis(20),
        restart_max: Duration::from_millis(80),
        retry_interval: Duration::from_millis(10),
        console_wait: Duration::from_secs(1),
        ..Default::default()
    }
}

struct Wrapt {
    dir: tempfile::TempDir,
    cfg: Settings,
    service: agent::Service,
    driver: driver::Service,
    peer: Peer,
    console: tokio::sync::watch::Sender<Option<wrapt_threadd::ConsoleHandles>>,
    /// The binding the thread was given, to send a changed one.
    binding: Value,
}
impl Wrapt {
    async fn new(agent: &str, behavior: Value) -> Self {
        Self::with_launcher(agent, behavior, Arc::new(driver::UnavailableTui)).await
    }
    async fn with_launcher(agent: &str, behavior: Value, launcher: Arc<dyn TuiLauncher>) -> Self {
        Self::with_launcher_factory(agent, behavior, |_, _| launcher).await
    }
    async fn with_launcher_factory(
        agent: &str,
        behavior: Value,
        make: impl FnOnce(Settings, agent::Handle) -> Arc<dyn TuiLauncher>,
    ) -> Self {
        Self::with_binding(agent, behavior, json!({}), make).await
    }
    /// `patch` overrides top-level binding fields (`kind`, `autonomy`, ...).
    async fn with_binding(
        agent: &str,
        behavior: Value,
        patch: Value,
        make: impl FnOnce(Settings, agent::Handle) -> Arc<dyn TuiLauncher>,
    ) -> Self {
        let dir = temp();
        let mut cfg = settings(dir.path());
        #[cfg(target_os = "linux")]
        if std::fs::read_to_string("/proc/self/status")
            .is_ok_and(|s| wrapt_threadd::cli::user_from_status(&s).is_some())
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            let passwd = std::fs::read_to_string("/etc/passwd").unwrap();
            cfg.socket_group = passwd
                .lines()
                .find(|l| l.starts_with("dev:"))
                .expect("Linux root CI needs the image's dev user")
                .split(':')
                .nth(3)
                .unwrap()
                .into();
        }
        cfg.seed_agent_home = behavior["host_runner"] == true;
        cfg.claude_unusable = behavior["claude_unusable"].as_str().map(str::to_owned);
        cfg.workdir = cfg.data_root.join("workspace");
        cfg.driver_command = fake::child_command(&super::fake_driver_entry());
        std::fs::create_dir_all(cfg.data_root.join("workspace/.wrapt")).unwrap();
        std::fs::write(
            cfg.data_root.join("workspace/.wrapt/fake.json"),
            behavior.to_string(),
        )
        .unwrap();
        if behavior["seed_codex_session"] == true {
            let path = cfg.data_root.join("home/.wrapt/session.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                json!({"agent":"codex","session_id":SESSION}).to_string(),
            )
            .unwrap();
        }
        if behavior["no_hello"] == true {
            let path = cfg
                .data_root
                .join(format!("home/.claude/projects/-workspace/{SESSION}.jsonl"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "fictional existing session").unwrap();
        }
        std::fs::write(
            &cfg.agent_env_file,
            format!(
                "# fixture\nFICTIONAL_ENDPOINT=http://localhost:1234\nWRAPT_TOKEN=fictional-stale-file-token\nFAKE_CREDENTIAL_FILE={}\nFAKE_CODEX_AUTH_FILE={}\n",
                cfg.credentials_file.display(), cfg.codex_auth_path.display()
            ),
        )
        .unwrap();
        let service = agent::Service::start(cfg.clone(), State::default())
            .await
            .unwrap();
        let mut peer = Peer::connect(&cfg).await;
        peer.kind("hello").await;
        let (console_tx, console) = tokio::sync::watch::channel(None);
        let launcher = make(cfg.clone(), service.handle.clone());
        let driver = driver::Service::start_with_config(
            cfg.clone(),
            service.handle.clone(),
            console,
            launcher,
            driver::Config {
                restore_timeout: behavior["restore_timeout_ms"]
                    .as_u64()
                    .map_or(timing().restore_timeout, Duration::from_millis),
                stop_timeout: behavior["stop_timeout_ms"]
                    .as_u64()
                    .map_or(timing().stop_timeout, Duration::from_millis),
                restart_initial: behavior["restart_initial_ms"]
                    .as_u64()
                    .map_or(timing().restart_initial, Duration::from_millis),
                ..timing()
            },
        )
        .await
        .unwrap();
        let mut b = fixture("thread_binding");
        b["agent"] = agent.into();
        b["generation"] = 3.into();
        b["seat"]["fence"] = 3.into();
        b["seat"]["credential_type"] = if agent == "claude" {
            "claude_oauth_token"
        } else {
            "codex_auth_json"
        }
        .into();
        b["resume"] = true.into();
        b["session_id"] = if agent == "claude" {
            json!(SESSION)
        } else {
            Value::Null
        };
        for (key, value) in patch.as_object().unwrap() {
            b[key] = value.clone();
        }
        peer.send(json!({"t":"binding","binding":b})).await;
        let binding = b;
        peer.kind("need_credentials").await;
        // `hold_credentials`: the test answers the request itself, later.
        if behavior["hold_credentials"] != true {
            peer.send(credentials()).await;
        }
        barrier(&mut peer).await;
        Self {
            dir,
            cfg,
            service,
            driver,
            peer,
            console: console_tx,
            binding,
        }
    }
    async fn start(&mut self) -> driver::StartOutcome {
        let h = self.driver.handle.clone();
        let mut task = tokio::spawn(async move { h.start_agent().await });
        self.peer.kind("need_seat").await;
        self.deliver_seat().await;
        let result = loop {
            tokio::select! {
                result=&mut task=>break result.unwrap().unwrap(),
                message=self.peer.next()=>if message["t"]=="need_restore" {
                    self.peer.send(json!({"t":"restore_unavailable","agent":message["agent"],"session_id":message["session_id"],"reason":"none"})).await;
                },
            }
        };
        wait_for(|| self.logs().iter().any(|v| v["t"] == "start")).await;
        result
    }
    async fn deliver_seat(&mut self) {
        let mut d = fixture("seat_delivery");
        d["fence"] = 3.into();
        let claude = self.service.handle.binding().unwrap().fields.agent == "claude";
        d["credential_type"] = if claude {
            "claude_oauth_token"
        } else {
            "codex_auth_json"
        }
        .into();
        d["secret"] = if claude {
            "fictional-claude-seat"
        } else {
            r#"{"token":"fictional-codex-seat"}"#
        }
        .into();
        self.peer.send(json!({"t":"seat","delivery":d})).await;
    }
    fn logs(&self) -> Vec<Value> {
        std::fs::read_to_string(self.cfg.data_root.join("workspace/.wrapt/fake-log.jsonl"))
            .unwrap_or_default()
            .split_inclusive('\n')
            .filter(|s| s.ends_with('\n'))
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }
    fn starts(&self) -> Vec<Value> {
        self.logs()
            .into_iter()
            .filter(|v| v["t"] == "start")
            .collect()
    }
    async fn action(&self, v: Value) {
        use tokio::io::AsyncWriteExt;
        let mut s =
            tokio::net::UnixStream::connect(self.cfg.data_root.join("workspace/.wrapt/fake.sock"))
                .await
                .unwrap();
        s.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    /// A switch that answers the control plane's restore requests ("no archive exists").
    async fn switch(&mut self, to: DriverMode) -> wrapt_threadd::protocol::CommandResult {
        let h = self.driver.handle.clone();
        let mut task = tokio::spawn(async move { h.request_switch(to).await });
        loop {
            tokio::select! {
                result=&mut task=>return result.unwrap(),
                message=self.peer.next()=>self.answer_restore(&message).await,
            }
        }
    }
    /// Keeps answering restore requests until `done` holds.
    async fn serve_until(&mut self, mut done: impl FnMut(&Self) -> bool) {
        tokio::time::timeout(Duration::from_secs(6), async {
            while !done(self) {
                tokio::select! {
                    Ok(Some(bytes))=self.peer.read.next_line()=>{
                        let message: Value = serde_json::from_slice(&bytes).unwrap();
                        self.answer_restore(&message).await;
                    },
                    ()=tokio::time::sleep(Duration::from_millis(5))=>{},
                }
            }
        })
        .await
        .unwrap();
    }
    async fn answer_restore(&mut self, message: &Value) {
        if message["t"] == "need_restore" {
            self.peer.send(json!({"t":"restore_unavailable","agent":message["agent"],"session_id":message["session_id"],"reason":"none"})).await;
        }
    }
    fn system_events(&self, code: &str) -> Vec<Value> {
        self.service
            .handle
            .outbox
            .pending()
            .into_iter()
            .filter(|v| v["kind"] == "system" && v["data"]["code"] == code)
            .collect()
    }
    async fn command(&self, body: DriverCommandBody) -> wrapt_threadd::protocol::CommandResult {
        self.driver
            .handle
            .command(DriverCommand {
                seq: 1,
                generation: 3,
                body,
            })
            .await
    }
    async fn finish(self) {
        // These tests exercise shutdown ordering, not archive delivery (covered in G4c).
        // Keep the relay reader alive to acknowledge the final session archive.
        let mut peer = self.peer;
        let relay = tokio::spawn(async move {
            loop {
                let v = peer.next().await;
                if v["t"] == "archive" {
                    peer.send(json!({"t":"archive_ack","id":v["id"],"result":"stored"}))
                        .await;
                }
            }
        });
        self.service.shutdown().await;
        self.driver.shutdown().await;
        relay.abort();
        let _ = relay.await;
        drop(self.dir);
    }
}

fn credentials() -> Value {
    let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
    json!({"t":"credentials","agent":{"grant_id":"fictional-grant","token":"fictional-wrapt-token","expires_at":now.checked_add(Duration::from_secs(300)).unwrap(),"refresh_after":now.checked_add(Duration::from_secs(150)).unwrap()},"credentials":{"acme-harness.acme":{"provider":"acme","token":"fictional-acme-token","base_url":"https://acme.example","env":{"ACME_API_TOKEN":"token","ACME_BASE_URL":"base_url"}}}})
}
async fn barrier(p: &mut Peer) {
    p.send(json!({"t":"ping"})).await;
    p.kind("pong").await;
}
async fn wait_for(mut test: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(6), async {
        while !test() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
fn send(text: &str) -> DriverCommandBody {
    DriverCommandBody::Send {
        text: text.into(),
        refs: vec!["N-1".into()],
        attachments: vec![],
        interrupt: false,
        plan: false,
    }
}

fn plan_send(text: &str) -> DriverCommandBody {
    match send(text) {
        DriverCommandBody::Send {
            text,
            refs,
            attachments,
            interrupt,
            ..
        } => DriverCommandBody::Send {
            text,
            refs,
            attachments,
            interrupt,
            plan: true,
        },
        other => other,
    }
}

#[test]
fn exhaustive_lock_transition_table() {
    use DriverMode::{Chat, Console, None};
    use Transition::{Begin, Busy, Stay};
    let states = [
        LockState::None,
        LockState::Chat,
        LockState::Console,
        LockState::Switching { to: Chat },
        LockState::Switching { to: Console },
        LockState::Switching { to: None },
    ];
    let requests = [
        Request::Start,
        Request::Switch(None),
        Request::Switch(Chat),
        Request::Switch(Console),
        Request::Stop,
    ];
    let expected = [
        [Begin(Chat), Stay, Begin(Chat), Begin(Console), Stay],
        [Stay, Begin(None), Stay, Begin(Console), Begin(None)],
        [Stay, Begin(None), Begin(Chat), Stay, Begin(None)],
        [Busy, Busy, Busy, Busy, Begin(None)],
        [Busy, Busy, Busy, Busy, Begin(None)],
        [Busy, Busy, Busy, Busy, Begin(None)],
    ];
    for (i, state) in states.into_iter().enumerate() {
        for (j, request) in requests.into_iter().enumerate() {
            assert_eq!(
                driver::transition(state, request),
                expected[i][j],
                "{state:?}, {request:?}"
            );
        }
    }
}

#[tokio::test]
async fn start_waits_for_seat_and_unavailable_is_typed() {
    let mut h = Wrapt::new("claude", json!({})).await;
    let handle = h.driver.handle.clone();
    let t = tokio::spawn(async move { handle.start_agent().await });
    h.peer.kind("need_seat").await;
    assert!(!t.is_finished());
    assert!(h.starts().is_empty());
    h.peer
        .send(json!({"t":"seat_unavailable","reason":"lease_moved"}))
        .await;
    wait_for(|| h.driver.handle.snapshot().error.is_some()).await;
    assert!(matches!(
        h.driver.handle.snapshot().error,
        Some(driver::StartError::Seat(AcquireError::Unavailable(
            SeatUnavailableReason::LeaseMoved
        )))
    ));
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Starting
    );
    assert!(!t.is_finished());
    h.command(DriverCommandBody::Stop).await;
    assert_eq!(t.await.unwrap(), Err(driver::StartError::Cancelled));
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert_eq!(h.service.handle.state.status().driver, "none");
    h.finish().await;
}

#[tokio::test]
async fn binding_resume_is_not_session_evidence() {
    let mut h = Wrapt::new("claude", json!({})).await;
    assert!(!h.start().await.resumed);
    let start = h.starts().remove(0);
    assert_eq!(
        start,
        json!({"t":"start","agent":"claude","session":SESSION,"resume":false,"cwd":h.cfg.data_root.join("workspace"),"model":h.service.handle.binding().unwrap().fields.model,"permission_mode":"autonomous"})
    );
    h.finish().await;
}

/// ADR-0118, amendment 2026-12-20: on the host runner the folders above the thread are the person's
/// own, so Claude is told where to look and what to skip. A container's start message has no scope
/// (`binding_resume_is_not_session_evidence`).
#[tokio::test]
async fn a_host_thread_starts_claude_with_its_scope() {
    let mut h = Wrapt::new("claude", json!({"host_runner": true})).await;
    h.start().await;
    let scope = h.starts().remove(0)["scope"].clone();
    assert_eq!(scope["config_root"], "/");
    let repo = h.service.handle.binding().unwrap().fields.repos[0]
        .repo
        .clone();
    let name = repo.split_once('/').unwrap().1;
    let links = h
        .cfg
        .data_root
        .join("home/.wrapt/repository-skills")
        .join(name);
    assert_eq!(scope["skill_dirs"], json!([links]));
    assert_eq!(
        std::fs::read_link(links.join(".claude/skills")).unwrap(),
        h.cfg
            .data_root
            .join("workspace")
            .join(name)
            .join(".claude/skills")
    );
    let excludes = scope["instruction_excludes"].as_array().unwrap();
    for file in ["CLAUDE.md", "AGENTS.md", ".claude/rules/**"] {
        assert!(
            excludes.contains(&json!(h.cfg.data_root.join(file))),
            "{file}"
        );
    }
    h.finish().await;
}

/// A computer whose Claude Code cannot be kept out of the person's own setup runs no Claude thread:
/// not in chat, not in the console, and without asking for an account or trying again.
#[tokio::test]
async fn a_host_thread_refuses_a_claude_that_cannot_be_scoped() {
    let reason = "Claude Code 2.1.200 on this computer is too old (fictional)";
    let console = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher(
        "claude",
        json!({"host_runner": true, "claude_unusable": reason}),
        console.clone(),
    )
    .await;
    let refused = Err(driver::StartError::AgentUnavailable(reason.into()));
    assert_eq!(h.driver.handle.start_agent().await, refused);
    let switched = h.switch(DriverMode::Console).await;
    assert_eq!(switched.outcome, CommandOutcome::Failed);
    assert_eq!(switched.detail.as_deref(), Some(reason));
    assert_eq!(console.starts.load(Ordering::SeqCst), 0);
    assert!(h.starts().is_empty());
    h.finish().await;

    // Another agent on the same computer is not concerned.
    let mut h = Wrapt::new(
        "codex",
        json!({"host_runner": true, "claude_unusable": reason}),
    )
    .await;
    h.start().await;
    assert!(h.starts()[0].get("scope").is_none());
    h.finish().await;
}

/// Without its scope Claude would read the person's own setup, so it does not start.
#[tokio::test]
async fn a_host_thread_does_not_start_claude_when_the_scope_cannot_be_written() {
    let h = Wrapt::new("claude", json!({"host_runner": true})).await;
    let home = h.cfg.data_root.join("home/.wrapt");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("repository-skills"), "not a folder").unwrap();
    let Err(driver::StartError::AgentUnavailable(text)) = h.driver.handle.start_agent().await
    else {
        panic!("Claude must not start");
    };
    assert!(text.contains("did not start"), "{text}");
    assert!(h.starts().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn existing_claude_file_resumes() {
    let mut h = Wrapt::new("claude", json!({})).await;
    let file = h
        .cfg
        .data_root
        .join(format!("home/.claude/projects/-fictional/{SESSION}.jsonl"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, "fictional").unwrap();
    assert!(h.start().await.resumed);
    assert_eq!(h.starts()[0]["resume"], true);
    h.finish().await;
}

#[tokio::test]
async fn missing_claude_file_restored_before_start() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mut h = Wrapt::new("claude", json!({})).await;
    let handle = h.driver.handle.clone();
    let t = tokio::spawn(async move { handle.start_agent().await });
    h.peer.kind("need_seat").await;
    h.deliver_seat().await;
    h.peer.kind("need_restore").await;
    let bytes = b"fictional archive";
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(bytes).unwrap();
    h.peer.send(json!({"t":"restore_session","agent":"claude","session_id":SESSION,"path":format!("projects/-fictional/{SESSION}.jsonl"),"sha256":format!("{:x}",Sha256::digest(bytes)),"part":0,"parts":1,"content_b64":base64::engine::general_purpose::STANDARD.encode(z.finish().unwrap())})).await;
    assert!(t.await.unwrap().unwrap().resumed);
    wait_for(|| !h.starts().is_empty()).await;
    assert_eq!(h.starts()[0]["resume"], true);
    h.finish().await;
}

#[tokio::test]
async fn codex_id_from_archive_record_resumes_and_permission_mode_is_unsupported() {
    let mut h = Wrapt::new("codex", json!({"seed_codex_session":true})).await;
    assert_eq!(
        h.service.handle.archive().tracked().unwrap().session_id,
        SESSION
    );
    let file = h.cfg.data_root.join(format!(
        "home/.codex/sessions/2026/10/25/rollout-fictional-{SESSION}.jsonl"
    ));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, "fictional").unwrap();
    assert!(h.start().await.resumed);
    assert_eq!(h.starts()[0]["session"], SESSION);
    let r = h
        .command(DriverCommandBody::SetPermissionMode { mode: "ask".into() })
        .await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert_eq!(r.detail.as_deref(), Some("unsupported"));
    h.finish().await;
}

#[tokio::test]
async fn codex_without_rollout_starts_new_thread() {
    let mut h = Wrapt::new("codex", json!({})).await;
    h.service
        .handle
        .archive()
        .track("codex", SESSION)
        .await
        .unwrap();
    assert!(!h.start().await.resumed);
    assert!(h.starts()[0]["session"].is_null());
    h.finish().await;
}

#[tokio::test]
async fn opencode_starts_without_a_session_and_refuses_claude_only_controls() {
    // ADR-0118 OS5c-1: OpenCode creates its session on start and runs with full access only.
    let mut h = chat_wrapt("opencode", json!({})).await;
    assert!(!h.start().await.resumed);
    let start = h.starts().remove(0);
    assert_eq!(start["agent"], "opencode");
    assert!(start["session"].is_null());
    assert_eq!(start["resume"], false);
    for body in [
        DriverCommandBody::SetPermissionMode { mode: "ask".into() },
        plan_send("fictional plan"),
        set_model("anthropic/claude-sonnet-5-5", None, true),
    ] {
        let r = h.command(body).await;
        assert_eq!(r.outcome, CommandOutcome::Failed);
        assert_eq!(r.detail.as_deref(), Some("unsupported"));
    }
    h.finish().await;
}

/// OS5d-1 D5: a model of this computer's own model server needs no account, and the binding says so.
#[tokio::test]
async fn opencode_on_a_local_model_starts_without_a_seat() {
    let local = json!({"model": "ollama/qwen3.8:27b", "account": "none", "seat": null});
    let h = chat_wrapt("opencode", local.clone()).await;
    h.driver.handle.start_agent().await.unwrap();
    wait_for(|| !h.starts().is_empty()).await;
    assert_eq!(h.starts()[0]["model"], "ollama/qwen3.8:27b");
    let e = fake_environment(&h).await;
    assert_eq!(e["claude_seat"], false, "no account's secret reaches it");
    // A driver that ends is started again, still without a seat.
    h.command(DriverCommandBody::Stop).await;
    h.driver.handle.start_agent().await.unwrap();
    h.finish().await;
}

/// A lost lease is never taken for a local model: without the mark, or with one this version does
/// not know, a binding without a seat does not start the agent.
#[tokio::test]
async fn a_binding_without_a_seat_and_without_the_mark_does_not_start() {
    for patch in [
        json!({"model": "ollama/qwen3.8:27b", "seat": null}),
        json!({"model": "ollama/qwen3.8:27b", "seat": null, "account": "fictional"}),
    ] {
        let h = chat_wrapt("opencode", patch).await;
        let handle = h.driver.handle.clone();
        let t = tokio::spawn(async move { handle.start_agent().await });
        wait_for(|| h.driver.handle.snapshot().error.is_some()).await;
        assert!(matches!(
            h.driver.handle.snapshot().error,
            Some(driver::StartError::Seat(AcquireError::NoSeat))
        ));
        assert!(h.starts().is_empty());
        h.command(DriverCommandBody::Stop).await;
        assert!(t.await.unwrap().is_err());
        h.finish().await;
    }
}

#[tokio::test]
async fn opencode_resumes_a_tracked_session_or_the_bindings_without_an_archive() {
    // A session tracked on this machine resumes; OpenCode's own database decides (no archive).
    let mut h = chat_wrapt("opencode", json!({})).await;
    h.service
        .handle
        .archive()
        .track("opencode", "ses_fictional0001")
        .await
        .unwrap();
    assert!(h.start().await.resumed);
    assert_eq!(h.starts()[0]["session"], "ses_fictional0001");
    assert_eq!(h.starts()[0]["resume"], true);
    h.finish().await;
    // A machine that lost its volume has only the core's id: it still tries, so the
    // driver can say the conversation was lost.
    let mut h = chat_wrapt("opencode", json!({"session_id": "ses_fictional0002"})).await;
    assert!(h.start().await.resumed);
    assert_eq!(h.starts()[0]["session"], "ses_fictional0002");
    assert_eq!(h.starts()[0]["resume"], true);
    h.finish().await;
}

#[tokio::test]
async fn missing_hello_fails_without_leaving_a_driver() {
    let mut h = Wrapt::new("claude", json!({"no_hello":true})).await;
    let d = h.driver.handle.clone();
    let t = tokio::spawn(async move { d.start_agent().await });
    h.peer.kind("need_seat").await;
    h.deliver_seat().await;
    assert_eq!(t.await.unwrap(), Err(driver::StartError::DriverFailed));
    assert_eq!(h.driver.handle.mode(), LockState::None);
    h.finish().await;
}

#[tokio::test]
async fn stop_cancels_startup_before_the_scrub_barrier() {
    let mut h = Wrapt::new("claude", json!({"no_hello":true})).await;
    let d = h.driver.handle.clone();
    let t = tokio::spawn(async move { d.start_agent().await });
    h.peer.kind("need_seat").await;
    h.deliver_seat().await;
    wait_for(|| h.cfg.data_root.join("workspace/.wrapt/fake.sock").exists()).await;
    assert_eq!(
        h.command(DriverCommandBody::Stop).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(t.await.unwrap(), Err(driver::StartError::Cancelled));
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert!(!h.cfg.credentials_file.exists());
    h.finish().await;
}

#[tokio::test]
async fn unavailable_wrapt_credentials_do_not_block_chat() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.peer
        .send(json!({"t":"credentials_unavailable","reason":"grant_revoked"}))
        .await;
    barrier(&mut h.peer).await;
    h.start().await;
    wait_for(|| {
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["data"]["code"] == "fake.environment")
    })
    .await;
    let events = h.service.handle.outbox.pending();
    let env = events
        .iter()
        .find(|v| v["data"]["code"] == "fake.environment")
        .unwrap();
    assert_eq!(env["data"]["harness"], false);
    h.finish().await;
}

#[tokio::test]
async fn final_socket_events_are_drained_before_stop_is_acknowledged() {
    let mut h = Wrapt::new("claude", json!({"final_events":true})).await;
    h.start().await;
    assert_eq!(
        h.command(DriverCommandBody::Stop).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .filter(|e| e["data"]["code"] == "fake.final")
            .count(),
        32
    );
    assert!(h.driver.handle.snapshot().last_stop.unwrap().clean);
    h.finish().await;
}

#[tokio::test]
async fn send_preserves_named_attachments_and_approval_fields() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let body=serde_json::from_value(json!({"kind":"send","text":"fictional file","attachments":[{"name":"T-205"}],"interrupt":true})).unwrap();
    assert_eq!(h.command(body).await.outcome, CommandOutcome::Ok);
    raise_approval(&h, "fictional-approval").await;
    assert_eq!(
        h.command(DriverCommandBody::Approve {
            approval_id: "fictional-approval".into(),
            decision: "deny".into(),
            message: Some("fictional reason".into())
        })
        .await
        .outcome,
        CommandOutcome::Ok
    );
    assert_eq!(
        h.command(DriverCommandBody::Interrupt).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(
        h.command(DriverCommandBody::SetPermissionMode { mode: "ask".into() })
            .await
            .outcome,
        CommandOutcome::Ok
    );
    wait_for(|| h.logs().iter().any(|v| v["t"] == "set_permission_mode")).await;
    let log = h.logs();
    assert!(log.contains(&json!({"t":"send","text":"fictional file","attachments":[{"name":"T-205"}],"interrupt":true})));
    assert!(log.contains(&json!({"t":"approve","approval_id":"fictional-approval","decision":"deny","message":"fictional reason"})));
    assert!(log.contains(&json!({"t":"interrupt"})));
    h.finish().await;
}

/// A fake core serving the sandbox file route; every request is recorded.
struct Core {
    address: std::net::SocketAddr,
    requests: Arc<std::sync::Mutex<Vec<(String, axum::http::HeaderMap)>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Core {
    fn drop(&mut self) {
        self.task.abort();
    }
}
#[derive(Clone, Copy)]
enum Answer {
    Bytes(&'static [u8]),
    Status(u16),
    /// This many bytes with a content-length.
    Sized(usize),
    /// This many bytes streamed without a content-length.
    Streamed(usize),
}
async fn core(answer: Answer) -> Core {
    use axum::{body::Body, extract::Request, response::Response, routing::any};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let app = axum::Router::new().fallback(any(move |r: Request| {
        let seen = seen.clone();
        async move {
            seen.lock()
                .unwrap()
                .push((r.uri().path().to_owned(), r.headers().clone()));
            let ok = |body: Body| Response::builder().status(200).body(body).unwrap();
            match answer {
                Answer::Bytes(b) => ok(Body::from(b)),
                Answer::Status(code) => Response::builder()
                    .status(code)
                    .body(Body::empty())
                    .unwrap(),
                Answer::Sized(n) => ok(Body::from(vec![b'x'; n])),
                Answer::Streamed(n) => ok(Body::from_stream(futures_util::stream::iter(
                    (0..n / 65536 + 1).map(move |i| {
                        let len = 65536.min(n - i * 65536);
                        Ok::<_, std::convert::Infallible>(bytes::Bytes::from(vec![b'x'; len]))
                    }),
                ))),
            }
        }
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Core {
        address,
        requests,
        task,
    }
}
fn point_at(h: &Wrapt, core: &Core) {
    let mut env = std::fs::read_to_string(&h.cfg.agent_env_file).unwrap();
    env.push_str(&format!("WRAPT_URL=http://{}\n", core.address));
    std::fs::write(&h.cfg.agent_env_file, env).unwrap();
}
const FILE: &str = "0190a1b2-0000-7000-8000-0000000000f1";
fn send_file(name: &str) -> DriverCommandBody {
    serde_json::from_value(json!({"kind":"send","text":"look","attachments":[{"name":name,"file_id":FILE},{"name":"T-205"}],"interrupt":false})).unwrap()
}
fn failures(h: &Wrapt) -> Vec<Value> {
    h.service
        .handle
        .outbox
        .pending()
        .into_iter()
        .filter(|v| v["data"]["code"] == "attachments.failed")
        .collect()
}

#[tokio::test]
async fn a_send_with_a_file_downloads_it_and_the_driver_receives_its_path() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let core = core(Answer::Bytes(b"fictional bytes")).await;
    point_at(&h, &core);
    let result = h.command(send_file("../../etc/report.txt")).await;
    assert_eq!(result.outcome, CommandOutcome::Ok, "{result:?}");
    let path = h
        .cfg
        .workdir
        .join(format!(".harness/uploads/{FILE}/report.txt"));
    assert_eq!(std::fs::read(&path).unwrap(), b"fictional bytes");
    assert!(!h.cfg.workdir.join("etc").exists());
    let requests = core.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].0,
        format!("/api/internal/sandbox/th-12/files/{FILE}")
    );
    assert_eq!(
        requests[0].1["authorization"],
        "Bearer fictional-wrapt-token"
    );
    assert_eq!(requests[0].1["x-wrapt-sandbox"], "th-12");
    wait_for(|| h.logs().iter().any(|v| v["t"] == "send")).await;
    let sent = h.logs().into_iter().find(|v| v["t"] == "send").unwrap();
    assert_eq!(
        sent["attachments"],
        json!([{"name":"../../etc/report.txt","file_id":FILE,"path":path.to_str().unwrap()},{"name":"T-205"}])
    );
    assert!(failures(&h).is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_failed_download_fails_the_send_and_leaves_a_system_note() {
    for answer in [
        Answer::Status(404),
        Answer::Status(500),
        Answer::Sized(25 * 1024 * 1024 + 1),
        Answer::Streamed(25 * 1024 * 1024 + 1),
    ] {
        let mut h = Wrapt::new("claude", json!({})).await;
        h.start().await;
        let core = core(answer).await;
        point_at(&h, &core);
        let result = h.command(send_file("plan.pdf")).await;
        assert_eq!(result.outcome, CommandOutcome::Failed);
        assert_eq!(result.detail.as_deref(), Some("attachment download failed"));
        let notes = failures(&h);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0]["origin"], "system");
        assert_eq!(notes[0]["kind"], "system");
        assert_eq!(
            notes[0]["data"]["text"],
            "The attached file \u{201c}plan.pdf\u{201d} could not be downloaded, so the message was not sent to the agent."
        );
        let dir = h.cfg.workdir.join(format!(".harness/uploads/{FILE}"));
        assert!(
            std::fs::read_dir(&dir).map_or(true, |mut d| d.next().is_none()),
            "no file or partial file is left"
        );
        assert!(!h.logs().iter().any(|v| v["t"] == "send"));
        h.finish().await;
    }
}

#[tokio::test]
async fn a_send_with_a_file_before_the_credentials_waits_for_them() {
    // A first input is queued at admission, so its `send` can follow the binding before the
    // credentials the binding asked for (review).
    let mut h = Wrapt::new("claude", json!({"hold_credentials": true})).await;
    let core = core(Answer::Bytes(b"fictional bytes")).await;
    point_at(&h, &core);
    let handle = h.driver.handle.clone();
    let sent = tokio::spawn(async move {
        handle
            .command(DriverCommand {
                seq: 1,
                generation: 3,
                body: send_file("first.txt"),
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!sent.is_finished(), "the send waits for the credentials");
    assert!(core.requests.lock().unwrap().is_empty());
    h.peer.send(credentials()).await;
    h.start().await;
    let result = tokio::time::timeout(Duration::from_secs(6), sent)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.outcome, CommandOutcome::Ok, "{result:?}");
    let path = h
        .cfg
        .workdir
        .join(format!(".harness/uploads/{FILE}/first.txt"));
    assert_eq!(std::fs::read(&path).unwrap(), b"fictional bytes");
    wait_for(|| h.logs().iter().any(|v| v["t"] == "send")).await;
    assert!(failures(&h).is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_file_id_that_is_not_a_uuid_fails_without_asking_the_core() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let core = core(Answer::Bytes(b"x")).await;
    point_at(&h, &core);
    let body = serde_json::from_value(json!({"kind":"send","text":"look","attachments":[{"name":"a.txt","file_id":"../escape"}],"interrupt":false})).unwrap();
    assert_eq!(h.command(body).await.outcome, CommandOutcome::Failed);
    assert!(core.requests.lock().unwrap().is_empty());
    assert_eq!(failures(&h).len(), 1);
    h.finish().await;
}

async fn raise_approval(h: &Wrapt, id: &str) {
    h.action(json!({"t":"event","event":{"event_id":uuid::Uuid::new_v4(),"kind":"approval.requested","turn":null,
        "data":{"approval_id":id,"kind":"tool","details":{"tool":"Bash"}}}}))
        .await;
    wait_for(|| {
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|e| e["kind"] == "approval.requested" && e["data"]["approval_id"] == id)
    })
    .await;
}

fn approve(id: &str) -> DriverCommandBody {
    DriverCommandBody::Approve {
        approval_id: id.into(),
        decision: "allow_once".into(),
        message: None,
    }
}

// AG6a contract: a decision relayed for an approval id this driver instance never
// raised (or already resolved) is dropped, never applied.
#[tokio::test]
async fn approvals_threadd_never_raised_are_dropped() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let unknown = h.command(approve("fictional-never-raised")).await;
    assert_eq!(unknown.outcome, CommandOutcome::Skipped);
    raise_approval(&h, "fictional-raised").await;
    assert_eq!(
        h.command(approve("fictional-raised")).await.outcome,
        CommandOutcome::Ok
    );
    // Applied once: a repeated decision for the same id is dropped too.
    assert_eq!(
        h.command(approve("fictional-raised")).await.outcome,
        CommandOutcome::Skipped
    );
    // Resolved by the driver itself (e.g. cancelled): a late decision is dropped.
    raise_approval(&h, "fictional-cancelled").await;
    h.action(json!({"t":"event","event":{"event_id":uuid::Uuid::new_v4(),"kind":"approval.resolved","turn":null,
        "data":{"approval_id":"fictional-cancelled","decision":"deny","message":"Approval cancelled"}}}))
        .await;
    wait_for(|| {
        h.service.handle.outbox.pending().iter().any(|e| {
            e["kind"] == "approval.resolved" && e["data"]["approval_id"] == "fictional-cancelled"
        })
    })
    .await;
    assert_eq!(
        h.command(approve("fictional-cancelled")).await.outcome,
        CommandOutcome::Skipped
    );
    wait_for(|| h.logs().iter().any(|v| v["t"] == "approve")).await;
    let approvals: Vec<Value> = h
        .logs()
        .into_iter()
        .filter(|v| v["t"] == "approve")
        .collect();
    assert_eq!(
        approvals,
        vec![json!({"t":"approve","approval_id":"fictional-raised","decision":"allow_once"})]
    );
    h.finish().await;
}

#[test]
fn clean_environment_has_no_parent_secrets() {
    fake::isolated_probe(&fake::qualified(module_path!(), "environment_probe"));
}

#[tokio::test]
async fn environment_probe() {
    if std::env::var_os("WRAPT_TEST_PARENT_SECRET").is_none() {
        return;
    }
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    wait_for(|| {
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["data"]["code"] == "fake.environment")
    })
    .await;
    let event = h
        .service
        .handle
        .outbox
        .pending()
        .into_iter()
        .find(|v| v["data"]["code"] == "fake.environment")
        .unwrap();
    assert_eq!(event["origin"], "chat");
    assert_eq!(event["event_id"], "0190a1b2-0000-7000-8000-000000000aaa");
    let e = &event["data"];
    for k in ["claude_seat", "acme", "nonce_valid", "endpoints"] {
        assert_eq!(e[k], true, "{k}");
    }
    assert_eq!(e["harness"], false);
    assert_eq!(e["parent_leak"], false);
    assert_eq!(e["home"], json!(h.cfg.data_root.join("home")));
    assert_eq!(e["user"], "dev");
    assert_eq!(e["logname"], "dev");
    assert!(e["path"].as_str().unwrap().contains("/usr/local/bin"));
    assert_eq!(
        e["claude_home"],
        json!(h.cfg.data_root.join("home/.claude"))
    );
    assert_eq!(e["codex_home"], json!(h.cfg.data_root.join("home/.codex")));
    h.finish().await;
}

/// The image's /etc/wrapt/environment.base, as provision.d writes it: PATH quoted (fictional
/// values). The names after LANG are also set by a later layer (agent.env, threadd's dev identity,
/// the secrets) that must win.
const BASE_ENV: &str = "PATH=\"/opt/fictional-mise/shims:/usr/local/bin:/usr/bin:/bin\"\n\
MISE_DATA_DIR=/opt/fictional-mise\n\
CARGO_HOME=/opt/fictional-cargo\n\
LANG=C.UTF-8\n\
FICTIONAL_ENDPOINT=http://base.example\n\
HOME=/home/fictional-image-home\n\
USER=fictional-image-user\n\
SHELL=/bin/fictional-shell\n\
WRAPT_TOKEN=fictional-base-wrapt-token\n\
CLAUDE_CODE_OAUTH_TOKEN=fictional-base-seat\n\
ACME_API_TOKEN=fictional-base-acme-token\n";

async fn fake_environment(h: &Wrapt) -> Value {
    let found = || {
        h.service
            .handle
            .outbox
            .pending()
            .into_iter()
            .find(|v| v["data"]["code"] == "fake.environment")
    };
    wait_for(|| found().is_some()).await;
    found().unwrap()["data"].clone()
}

/// First real thread (2026-10-26): without the image's MISE_DATA_DIR the mise `node` shim installed
/// Node into an empty home and the driver missed its hello timeout five times.
#[tokio::test]
async fn driver_starts_with_the_image_base_environment_under_agent_env_and_secrets() {
    let mut h = Wrapt::new("claude", json!({})).await;
    std::fs::write(&h.cfg.environment_base_file, BASE_ENV).unwrap();
    h.start().await;
    let e = fake_environment(&h).await;
    assert_eq!(e["mise_data_dir"], "/opt/fictional-mise");
    assert_eq!(
        e["path"],
        "/opt/fictional-mise/shims:/usr/local/bin:/usr/bin:/bin"
    );
    assert_eq!(e["shell"], "/bin/bash");
    assert_eq!(e["lang"], "C.UTF-8");
    assert_eq!(e["endpoints"], true, "agent.env wins over the base");
    assert_eq!(e["home"], json!(h.cfg.data_root.join("home")));
    assert_eq!(e["user"], "dev");
    assert_eq!(e["logname"], "dev");
    assert_eq!(e["claude_seat"], true, "the seat wins over the base");
    assert_eq!(e["acme"], true, "the harness credential wins over the base");
    assert_eq!(e["harness"], false, "WRAPT_TOKEN never reaches the driver");
    h.finish().await;
}

#[tokio::test]
async fn console_agent_starts_with_the_image_base_environment() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    std::fs::write(&h.cfg.environment_base_file, BASE_ENV).unwrap();
    h.start().await;
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    let env = tui.environments.lock().unwrap()[0].clone();
    assert_eq!(env["MISE_DATA_DIR"], "/opt/fictional-mise");
    assert_eq!(env["CARGO_HOME"], "/opt/fictional-cargo");
    assert_eq!(
        env["PATH"],
        "/opt/fictional-mise/shims:/usr/local/bin:/usr/bin:/bin"
    );
    assert_eq!(env["SHELL"], "/bin/bash");
    assert_eq!(env["LANG"], "C.UTF-8");
    assert_eq!(env["FICTIONAL_ENDPOINT"], "http://localhost:1234");
    assert_eq!(env["HOME"], h.cfg.data_root.join("home").to_string_lossy());
    assert_eq!(env["USER"], "dev");
    assert!(!env.contains_key("WRAPT_TOKEN"));
    h.finish().await;
}

#[tokio::test]
async fn session_messages_update_record_and_limits_keep_original_activation() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    h.action(json!({"t":"session","session_id":"fictional-new-session"}))
        .await;
    wait_for(|| {
        h.service
            .handle
            .archive()
            .tracked()
            .is_some_and(|s| s.session_id == "fictional-new-session")
    })
    .await;
    let record: Value = serde_json::from_slice(
        &std::fs::read(h.cfg.data_root.join("home/.wrapt/session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["session_id"], "fictional-new-session");
    let mut b = h.service.handle.binding().unwrap().raw;
    b["generation"] = 4.into();
    b["seat"]["fence"] = 4.into();
    h.peer.send(json!({"t":"binding","binding":b})).await;
    barrier(&mut h.peer).await;
    h.action(json!({"t":"limit","signal":"limit_hit","five_hour_pct":99.0}))
        .await;
    let limit = h.peer.kind("limit").await;
    assert_eq!(limit["generation"], 3);
    assert_eq!(limit["lease_fence"], 3);
    h.finish().await;
}

#[tokio::test]
async fn restart_waits_for_turn_boundary() {
    let mut h = Wrapt::new("claude", json!({"busy_on_start":true})).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    let d = h.driver.handle.clone();
    let t = tokio::spawn(async move {
        d.command(DriverCommand {
            seq: 2,
            generation: 3,
            body: DriverCommandBody::RestartDriver {
                reason: "seat_rotation".into(),
            },
        })
        .await
    });
    wait_for(|| matches!(h.driver.handle.mode(), LockState::Switching { .. })).await;
    assert!(!t.is_finished());
    assert!(!h.logs().iter().any(|v| v["t"] == "stop"));
    assert_eq!(
        h.command(send("queued at the boundary")).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(h.driver.handle.snapshot().queued, 1);
    assert!(!h.logs().iter().any(|v| v["t"] == "send"));
    h.action(json!({"t":"state","busy":false})).await;
    assert_eq!(t.await.unwrap().outcome, CommandOutcome::Ok);
    finish_reactivation(&mut h, 3, false).await;
    wait_for(|| h.starts().len() == 2).await;
    assert_eq!(h.starts()[1]["resume"], true);
    wait_for(|| {
        h.logs()
            .iter()
            .any(|v| v["t"] == "send" && v["text"] == "queued at the boundary")
    })
    .await;
    h.finish().await;
}

async fn relay_command(h: &mut Wrapt, seq: u64, kind: &str, reason: &str) {
    h.peer
        .send(json!({"t":"commands","commands":[{
            "seq":seq,"generation":3,"kind":kind,"reason":reason
        }]}))
        .await;
}

async fn finish_reactivation(h: &mut Wrapt, fence: u64, reject_old: bool) {
    let mut rejected = false;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            tokio::select! {
                v=h.peer.next()=>match v["t"].as_str() {
                    Some("need_seat") => {
                        if reject_old && (!rejected || v["fence"] != fence) {
                            h.peer.send(json!({"t":"seat_unavailable","reason":if fence==3 {"scrub_pending"} else {"lease_moved"}})).await;
                            if !rejected {
                                let mut binding = h.service.handle.binding().unwrap().raw;
                                binding["seat"]["fence"] = fence.into();
                                if fence != 3 {
                                    binding["seat"]["lease_id"] = "0190a1b2-0000-7000-8000-00000000000d".into();
                                }
                                h.peer.send(json!({"t":"binding","binding":binding})).await;
                                wait_for(|| h.service.handle.binding().unwrap().fields.seat.unwrap().fence==fence).await;
                            }
                            rejected = true;
                            continue;
                        }
                        assert_eq!(v["fence"], fence);
                        let mut seat = fixture("seat_delivery");
                        let binding = h.service.handle.binding().unwrap();
                        seat["fence"] = fence.into();
                        seat["lease_id"] = binding.raw["seat"]["lease_id"].clone();
                        if fence != 3 {
                            seat["credential_id"] = "fictional-credential-b".into();
                        }
                        let codex = binding.fields.agent == "codex";
                        seat["credential_type"] = if codex {"codex_auth_json"} else {"claude_oauth_token"}.into();
                        seat["secret"] = if codex {r#"{"token":"fictional-seat-b"}"#} else {"fictional-seat-b"}.into();
                        h.peer.send(json!({"t":"seat","delivery":seat})).await;
                    }
                    Some("need_credentials") => {
                        let mut c = credentials();
                        c["agent"]["grant_id"] = "fictional-new-owner-grant".into();
                        c["credentials"]["acme-harness.acme"]["token"] = "fictional-owner-b".into();
                        h.peer.send(c).await;
                    }
                    Some("archive") => h.peer.send(json!({"t":"archive_ack","id":v["id"],"result":"stored"})).await,
                    Some("driver_failed") => panic!("reactivation exhausted its budget: {v}"),
                    _ => {}
                },
                ()=tokio::time::sleep(Duration::from_millis(5))=>{
                    if h.driver.handle.snapshot().status==driver::AgentStatus::Running {
                        break;
                    }
                },
            }
        }
    }).await.expect("released driver must restart on a fresh activation");
}

#[rstest::rstest]
#[case("claude", 4)]
#[case("codex", 4)]
#[case("codex", 3)]
#[tokio::test]
async fn restart_releases_activation_before_ack_and_reacquires_after_ack(
    #[case] agent: &str,
    #[case] new_fence: u64,
) {
    let mut h = Wrapt::new(agent, json!({})).await;
    h.start().await;
    let old = h
        .service
        .handle
        .seats()
        .acquire(Duration::from_secs(1))
        .await
        .unwrap();
    if agent == "codex" {
        std::fs::write(
            &h.cfg.codex_auth_path,
            r#"{"token":"fictional-refreshed-a"}"#,
        )
        .unwrap();
    }
    relay_command(
        &mut h,
        1,
        "restart_driver",
        if new_fence == 3 {
            "capacity_back"
        } else {
            "seat_rotation"
        },
    )
    .await;
    let mut flushed = false;
    loop {
        let v = h.peer.next().await;
        match v["t"].as_str() {
            Some("write_back") => {
                assert_eq!(v["fence"], 3);
                assert_eq!(v["credential_id"], old.credential_id);
                assert!(h.cfg.codex_auth_path.exists());
                assert_eq!(h.starts().len(), 1, "replacement must not use credential A");
                h.peer
                    .send(json!({"t":"write_back_ack","id":v["id"],"result":"stored"}))
                    .await;
                flushed = true;
            }
            Some("need_seat") => panic!("fresh acquisition preceded the release acknowledgement"),
            Some("ack") => {
                assert_eq!(v["outcome"], "ok");
                break;
            }
            _ => {}
        }
    }
    assert!(
        agent != "codex" || flushed,
        "restart acknowledged before final Codex write-back"
    );
    assert!(
        h.service.handle.seats().environment(&old).await.is_none(),
        "restart acknowledged with credential A still in memory"
    );
    assert!(
        !h.cfg.codex_auth_path.exists(),
        "restart acknowledged with auth.json still present"
    );
    assert!(!h.cfg.credentials_file.exists());
    assert_eq!(
        h.starts().len(),
        1,
        "restart reused credential A before the new binding"
    );
    finish_reactivation(&mut h, new_fence, true).await;
    wait_for(|| h.logs().iter().filter(|v| v["launch"] == true).count() == 2).await;
    let launches: Vec<_> = h
        .logs()
        .into_iter()
        .filter(|v| v["launch"] == true)
        .collect();
    assert_eq!(launches[1]["seat_a"], false);
    assert_eq!(launches[1]["seat_b"], true);
    h.finish().await;
}

#[tokio::test]
async fn restart_reports_scrub_failure_without_starting_a_replacement() {
    let mut h = Wrapt::new("codex", json!({})).await;
    h.start().await;
    std::fs::remove_file(&h.cfg.codex_auth_path).unwrap();
    std::fs::create_dir(&h.cfg.codex_auth_path).unwrap();
    relay_command(&mut h, 1, "restart_driver", "capacity_back").await;
    let ack = h.peer.kind("ack").await;
    assert_eq!(
        ack["outcome"], "failed",
        "scrub failure must not release the lease"
    );
    assert_eq!(ack["detail"], "Codex credential file could not be removed");
    assert_eq!(h.starts().len(), 1);
    std::fs::remove_dir(&h.cfg.codex_auth_path).unwrap();
    h.finish().await;
}

#[tokio::test]
async fn refresh_credentials_with_a_running_driver_is_acknowledged_and_stops_nothing() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let mode = h.driver.handle.mode();
    h.peer
        .send(json!({"t":"commands","commands":[{"seq":1,"generation":3,"kind":"refresh_credentials"}]}))
        .await;
    assert_eq!(
        h.peer.kind("ack").await,
        json!({"t":"ack","seq":1,"outcome":"ok"})
    );
    assert_eq!(h.driver.handle.mode(), mode);
    assert_eq!(h.starts().len(), 1);
    h.finish().await;
}

#[tokio::test]
async fn handover_scrubs_then_restarts_chat_with_new_owner_and_accepts_send() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let old = h
        .service
        .handle
        .seats()
        .acquire(Duration::from_secs(1))
        .await
        .unwrap();
    relay_command(&mut h, 1, "scrub_credentials", "handover").await;
    assert_eq!(h.peer.kind("ack").await["outcome"], "ok");
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert!(h.service.handle.seats().environment(&old).await.is_none());
    let mut binding = h.service.handle.binding().unwrap().raw;
    binding["owner"] = json!({"id":"0190a1b2-0000-7000-8000-00000000000e","display_name":"New Example Owner","handle":"new-example","git_email":"new-owner@wrapt.example"});
    binding["seat"]["fence"] = 4.into();
    binding["seat"]["lease_id"] = "0190a1b2-0000-7000-8000-00000000000d".into();
    h.peer.send(json!({"t":"binding","binding":binding})).await;
    barrier(&mut h.peer).await;
    relay_command(&mut h, 2, "restart_driver", "handover").await;
    assert_eq!(
        h.peer.kind("ack").await["outcome"],
        "ok",
        "handover must restart from mode none"
    );
    finish_reactivation(&mut h, 4, false).await;
    wait_for(|| h.logs().iter().filter(|v| v["launch"] == true).count() == 2).await;
    let launch = h.logs().into_iter().rfind(|v| v["launch"] == true).unwrap();
    assert_eq!(launch["seat_b"], true);
    assert_eq!(launch["owner_b"], true);
    assert_eq!(
        h.command(send("new owner prompt")).await.outcome,
        CommandOutcome::Ok
    );
    wait_for(|| {
        h.logs()
            .iter()
            .any(|v| v["t"] == "send" && v["text"] == "new owner prompt")
    })
    .await;
    assert_eq!(h.starts()[1]["session"], SESSION);
    assert_eq!(h.starts()[1]["resume"], true);
    h.finish().await;
}

#[tokio::test]
async fn console_restart_releases_activation_and_resumes_same_session() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    let old = h
        .service
        .handle
        .seats()
        .acquire(Duration::from_secs(1))
        .await
        .unwrap();
    relay_command(&mut h, 1, "restart_driver", "grant_changed").await;
    assert_eq!(
        h.peer.kind("ack").await["outcome"],
        "ok",
        "console restart must pass the release barrier"
    );
    assert!(h.service.handle.seats().environment(&old).await.is_none());
    finish_reactivation(&mut h, 3, false).await;
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 2);
    assert_eq!(tui.stops.load(Ordering::SeqCst), 1);
    assert_eq!(
        tui.inputs.lock().unwrap()[1],
        json!({"session":SESSION,"resume":true,"seat_b":true})
    );
    assert_eq!(
        h.driver.handle.snapshot().session_id.as_deref(),
        Some(SESSION)
    );
    h.finish().await;
}

#[rstest::rstest]
#[case("claude", true)]
#[case("claude", false)]
#[case("codex", true)]
#[case("codex", false)]
#[tokio::test]
async fn restore_failure_retries_without_replacing_original_session(
    #[case] agent: &str,
    #[case] answered: bool,
) {
    let mut h = Wrapt::new(agent, json!({"seed_codex_session":agent=="codex","restore_timeout_ms":1000,"restart_initial_ms":80})).await;
    let driver = h.driver.handle.clone();
    let task = tokio::spawn(async move { driver.start_agent().await });
    h.peer.kind("need_seat").await;
    h.deliver_seat().await;
    h.peer.kind("need_restore").await;
    if answered {
        h.peer.send(json!({"t":"restore_unavailable","agent":agent,"session_id":SESSION,"reason":"failed"})).await;
    }
    wait_for(|| h.driver.handle.snapshot().error.is_some() || task.is_finished()).await;
    assert!(
        !task.is_finished(),
        "restore failure must keep startup pending for retry"
    );
    assert_eq!(
        h.driver
            .handle
            .snapshot()
            .error
            .map(|e| e.to_string())
            .as_deref(),
        Some("session archive restore failed")
    );
    assert!(
        h.starts().is_empty(),
        "restore failure must never send a fresh start"
    );
    h.peer.kind("need_restore").await;
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let content = b"fictional original conversation\n";
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(content).unwrap();
    let path = if agent == "claude" {
        format!("projects/-workspace/{SESSION}.jsonl")
    } else {
        format!("sessions/2026/10/25/rollout-example-{SESSION}.jsonl")
    };
    h.peer
        .send(
            json!({"t":"restore_session","agent":agent,"session_id":SESSION,"path":path,
        "sha256":format!("{:x}",Sha256::digest(content)),"part":0,"parts":1,
        "content_b64":base64::engine::general_purpose::STANDARD.encode(gz.finish().unwrap())}),
        )
        .await;
    let outcome = task.await.unwrap().unwrap();
    assert!(outcome.resumed);
    assert_eq!(outcome.session_id.as_deref(), Some(SESSION));
    wait_for(|| h.starts().len() == 1).await;
    assert_eq!(h.starts()[0]["session"], SESSION);
    assert_eq!(h.starts()[0]["resume"], true);
    h.peer.send(json!({"t":"ping"})).await;
    loop {
        let report = h.peer.next().await;
        assert_ne!(report["t"], "driver_failed");
        if report["t"] == "pong" {
            break;
        }
    }
    h.finish().await;
}

#[rstest::rstest]
#[case("claude")]
#[case("codex")]
#[tokio::test]
async fn confirmed_archive_absence_starts_fresh(#[case] agent: &str) {
    let mut h = Wrapt::new(agent, json!({"seed_codex_session":agent=="codex"})).await;
    let outcome = h.start().await;
    assert!(!outcome.resumed);
    assert_eq!(h.starts()[0]["resume"], false);
    assert_eq!(
        h.starts()[0]["session"],
        if agent == "claude" {
            json!(SESSION)
        } else {
            Value::Null
        }
    );
    h.finish().await;
}

#[tokio::test]
async fn missing_binding_seat_fails_without_spawning() {
    let mut h = Wrapt::new("claude", json!({})).await;
    let mut binding = h.service.handle.binding().unwrap().raw;
    binding["seat"] = Value::Null;
    h.peer.send(json!({"t":"binding","binding":binding})).await;
    barrier(&mut h.peer).await;
    assert_eq!(
        h.driver.handle.start_agent().await,
        Err(driver::StartError::DriverFailed)
    );
    assert!(h.starts().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn concurrent_start_requests_keep_one_owner_and_repeated_start_is_skipped() {
    let mut h = Wrapt::new("claude", json!({})).await;
    let d = h.driver.handle.clone();
    let first = tokio::spawn(async move { d.start_agent().await });
    h.peer.kind("need_seat").await;
    assert_eq!(
        h.driver.handle.start_agent().await,
        Err(driver::StartError::Busy)
    );
    h.deliver_seat().await;
    let restore = h.peer.kind("need_restore").await;
    h.peer.send(json!({"t":"restore_unavailable","agent":restore["agent"],"session_id":restore["session_id"],"reason":"none"})).await;
    assert!(!first.await.unwrap().unwrap().already_running);
    assert!(h.driver.handle.start_agent().await.unwrap().already_running);
    wait_for(|| h.starts().len() == 1).await;
    h.finish().await;
}

#[tokio::test]
async fn relay_commands_use_supervisor_and_journal_the_first_result() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let command = json!({"seq":1,"generation":3,"kind":"send","text":"fictional relay prompt","refs":[],"interrupt":false});
    h.peer
        .send(json!({"t":"commands","commands":[command.clone()]}))
        .await;
    let ack = h.peer.kind("ack").await;
    assert_eq!(ack, json!({"t":"ack","seq":1,"outcome":"ok"}));
    let mut duplicate = command;
    duplicate["text"] = "must not be delivered".into();
    h.peer
        .send(json!({"t":"commands","commands":[duplicate]}))
        .await;
    assert_eq!(h.peer.kind("ack").await, ack);
    wait_for(|| h.logs().iter().any(|v| v["t"] == "send")).await;
    let sends: Vec<_> = h.logs().into_iter().filter(|v| v["t"] == "send").collect();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0]["text"], "fictional relay prompt");
    h.finish().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn root_launch_uses_dev_uid_gid_and_supplementary_membership() {
    if !std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| wrapt_threadd::cli::user_from_status(&s).is_some())
    {
        return;
    }
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap();
    let fields: Vec<_> = passwd
        .lines()
        .find(|l| l.starts_with("dev:"))
        .unwrap()
        .split(':')
        .collect();
    let uid = fields[2];
    let gid = fields[3];
    let mut groups = vec![gid.to_owned()];
    for line in std::fs::read_to_string("/etc/group").unwrap().lines() {
        let f: Vec<_> = line.split(':').collect();
        if f.len() == 4 && f[3].split(',').any(|m| m == "dev") && !groups.contains(&f[2].to_owned())
        {
            groups.push(f[2].into());
        }
    }
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    wait_for(|| {
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["data"]["code"] == "fake.environment")
    })
    .await;
    let events = h.service.handle.outbox.pending();
    let identity = events
        .iter()
        .find(|v| v["data"]["code"] == "fake.environment")
        .unwrap()["data"]["identity"]
        .as_str()
        .unwrap();
    let actual = |prefix: &str| {
        identity
            .lines()
            .find_map(|l| l.strip_prefix(prefix))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
    };
    assert!(actual("Uid:").iter().all(|u| *u == uid));
    assert!(actual("Gid:").iter().all(|g| *g == gid));
    let mut expected: Vec<_> = groups.iter().map(String::as_str).collect();
    let mut got = actual("Groups:");
    expected.sort_unstable();
    got.sort_unstable();
    assert_eq!(got, expected);
    h.finish().await;
}

struct FailingStopTui;
impl TuiLauncher for FailingStopTui {
    fn available(&self) -> bool {
        true
    }
    fn start(
        &self,
        _: driver::TuiStart,
    ) -> Pin<Box<dyn Future<Output = Result<(), wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }
    fn wait_idle(
        &self,
        _: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }
    fn stop(&self) -> Pin<Box<dyn Future<Output = Result<(), wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async { Err(wrapt_threadd::Error::Message("fictional failure".into())) })
    }
}

#[tokio::test]
async fn failed_tui_stop_is_not_acknowledged_as_a_successful_scrub() {
    let mut h = Wrapt::with_launcher("claude", json!({}), Arc::new(FailingStopTui)).await;
    h.start().await;
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    assert_eq!(
        h.command(DriverCommandBody::ScrubCredentials).await.outcome,
        CommandOutcome::Failed
    );
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert!(h.cfg.credentials_file.exists());
    h.finish().await;
}

#[tokio::test]
async fn queued_sends_do_not_accept_new_messages_without_an_owner_after_start_failure() {
    let tui = Arc::new(FakeTui::default());
    tui.hold.store(true, Ordering::SeqCst);
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    h.driver.handle.request_switch(DriverMode::Console).await;
    assert_eq!(
        h.command(send("queued before failure")).await.outcome,
        CommandOutcome::Ok
    );
    let mut binding = h.service.handle.binding().unwrap().raw;
    binding["seat"] = Value::Null;
    h.peer.send(json!({"t":"binding","binding":binding})).await;
    barrier(&mut h.peer).await;
    tui.idle.notify_one();
    wait_for(|| h.driver.handle.mode() == LockState::None).await;
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Failed
    );
    assert_eq!(
        h.command(send("no owner")).await.outcome,
        CommandOutcome::Failed
    );
    h.finish().await;
}

#[tokio::test]
async fn settled_changes_mark_the_real_console_recorder() {
    use crate::g5a::console_fixture::{self, Stack};
    use flate2::read::MultiGzDecoder;
    use std::io::Read;
    use wrapt_tunnel_api::proto::{self, control_msg};
    if !console_fixture::tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let control = stack.ready().await;
    let recorder = stack.running().recorder.clone();
    let mut h = Wrapt::with_launcher("claude", json!({}), Arc::new(FakeTui::default())).await;
    h.start().await;
    h.console.send_replace(Some(wrapt_threadd::ConsoleHandles {
        tmux: stack.running().tmux.clone(),
        state: h.service.handle.state.clone(),
        tunnel: stack.running().tunnel.clone(),
        recorder: recorder.clone(),
    }));
    async fn recording_text(recorder: &wrapt_threadd::recording::RecorderHandle) -> String {
        recorder.flush().await.unwrap();
        let mut text = String::new();
        for chunk in recorder.pending().await {
            let bytes = std::fs::read(chunk.path).unwrap();
            MultiGzDecoder::new(bytes.as_slice())
                .read_to_string(&mut text)
                .unwrap();
        }
        text
    }
    tokio::time::timeout(Duration::from_secs(6), async {
        while !recording_text(&recorder).await.contains("driver: chat") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::None)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    let text = recording_text(&recorder).await;
    assert!(text.contains("driver: console"));
    assert!(text.contains("driver: none"));
    h.finish().await;
    recorder.flush().await.unwrap();
    for chunk in recorder.pending().await {
        control
            .send(control_msg::Msg::RecordingAck(proto::RecordingAck {
                recording_id: chunk.meta.recording_id,
                seq: chunk.meta.seq,
                ok: true,
                retry: false,
            }))
            .await;
    }
    tokio::time::timeout(Duration::from_secs(6), async {
        while !recorder.pending().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(control);
    stack.shutdown().await;
}

#[tokio::test]
async fn stop_escalates_to_term() {
    stop_case(json!({"ignore_stop":true}), driver::Escalation::Term).await;
}
#[tokio::test]
async fn stop_escalates_to_kill() {
    stop_case(
        json!({"ignore_stop":true,"ignore_term":true}),
        driver::Escalation::Kill,
    )
    .await;
}
async fn stop_case(behavior: Value, expected: driver::Escalation) {
    let mut h = Wrapt::new("claude", behavior).await;
    h.start().await;
    assert_eq!(
        h.command(DriverCommandBody::Stop).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(
        h.driver.handle.snapshot().last_stop.unwrap().escalation,
        expected
    );
    assert!(h.logs().iter().any(|v| v["signal"] == "SIGTERM"));
    assert_eq!(h.driver.handle.mode(), LockState::None);
    h.finish().await;
}

#[tokio::test]
async fn crash_fails_open_turn_then_resumes() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    h.action(json!({"t":"event","event":{"event_id":uuid::Uuid::new_v4(),"kind":"turn.started","turn":"tu_fictional","data":{}}})).await;
    wait_for(|| {
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["kind"] == "turn.started")
    })
    .await;
    h.action(json!({"crash":true})).await;
    wait_for(|| h.starts().len() == 2).await;
    assert!(
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|e| e["kind"] == "turn.completed"
                && e["turn"] == "tu_fictional"
                && e["data"] == json!({"status":"failed","error":"Agent process restarted"}))
    );
    assert_eq!(h.starts()[1]["resume"], true);
    h.finish().await;
}

#[tokio::test]
async fn five_crashes_report_driver_failed_and_release_lock() {
    let mut h = Wrapt::new("claude", json!({"crash_on_start":true})).await;
    h.start().await;
    wait_for(|| matches!(h.driver.handle.mode(), LockState::Switching { .. })).await;
    assert_eq!(
        h.command(send("queued during recovery")).await.outcome,
        CommandOutcome::Ok
    );
    let failure = h.peer.kind("driver_failed").await;
    assert!(failure["detail"].is_string());
    assert_eq!(h.starts().len(), 5);
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Failed
    );
    assert_eq!(
        h.command(send("no owner after failure")).await.outcome,
        CommandOutcome::Failed
    );
    h.finish().await;
}

#[tokio::test]
async fn agent_unavailable_after_start_fails_without_restart() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    assert_eq!(h.starts().len(), 1);
    // The driver reports a missing Anthropic fragment after the start already completed.
    h.action(json!({"t":"error","code":"agent_unavailable","message":"ignored driver text"}))
        .await;
    let failure = h.peer.kind("driver_failed").await;
    let detail = failure["detail"].as_str().unwrap();
    assert!(
        detail.contains("claude") && detail.contains("Anthropic"),
        "{detail}"
    );
    assert!(!detail.contains("ignored driver text"));
    let snapshot = h.driver.handle.snapshot();
    assert_eq!(snapshot.status, driver::AgentStatus::Failed);
    assert!(matches!(
        snapshot.error,
        Some(driver::StartError::AgentUnavailable(ref text)) if text == detail
    ));
    assert_eq!(h.driver.handle.mode(), LockState::None);
    // The stopped process is not a crash: no restart arrives, even after the retry delay.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(h.starts().len(), 1);
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Failed
    );
    h.finish().await;
}

#[tokio::test]
async fn scrub_stops_driver_before_removing_credentials() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    assert_eq!(
        h.command(DriverCommandBody::ScrubCredentials).await.outcome,
        CommandOutcome::Ok
    );
    assert!(
        h.logs()
            .iter()
            .any(|v| v["credential_present_at_stop"] == true)
    );
    assert!(!h.cfg.credentials_file.exists());
    h.finish().await;
}

#[derive(Default)]
struct FakeTui {
    starts: AtomicUsize,
    stops: AtomicUsize,
    hold: std::sync::atomic::AtomicBool,
    idle: tokio::sync::Notify,
    inputs: std::sync::Mutex<Vec<Value>>,
    environments: std::sync::Mutex<Vec<std::collections::BTreeMap<String, String>>>,
    /// The console is not ready before this moment (a machine's first second).
    unavailable_until: std::sync::Mutex<Option<std::time::Instant>>,
    /// `start` waits for `release_start` once it has begun (`start_entered`).
    hold_start: std::sync::atomic::AtomicBool,
    start_entered: std::sync::atomic::AtomicBool,
    release_start: tokio::sync::Notify,
}
impl TuiLauncher for FakeTui {
    fn available(&self) -> bool {
        self.unavailable_until
            .lock()
            .unwrap()
            .is_none_or(|until| std::time::Instant::now() >= until)
    }
    fn start(
        &self,
        start: driver::TuiStart,
    ) -> Pin<Box<dyn Future<Output = Result<(), wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async move {
            self.start_entered.store(true, Ordering::SeqCst);
            if self.hold_start.load(Ordering::SeqCst) {
                self.release_start.notified().await;
            }
            use secrecy::ExposeSecret;
            self.inputs.lock().unwrap().push(json!({"session":start.session_id,"resume":start.resume,
                "seat_b":start.secrets.get("CLAUDE_CODE_OAUTH_TOKEN").is_some_and(|s|s.expose_secret()=="fictional-seat-b")}));
            self.environments.lock().unwrap().push(start.environment);
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
    fn wait_idle(
        &self,
        _interrupt: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async {
            if self.hold.load(Ordering::SeqCst) {
                self.idle.notified().await;
            }
            Ok(())
        })
    }
    fn stop(&self) -> Pin<Box<dyn Future<Output = Result<(), wrapt_threadd::Error>> + Send + '_>> {
        Box::pin(async move {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

/// OS5c-3 D5: in a machine's first second or so the console is not ready yet. A switch then
/// waits for it (up to 15 seconds) instead of being refused.
#[tokio::test]
async fn a_console_switch_before_the_console_is_ready_waits_for_it() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    *tui.unavailable_until.lock().unwrap() =
        Some(std::time::Instant::now() + Duration::from_millis(300));
    let result = h.switch(DriverMode::Console).await;
    assert_eq!(result.outcome, CommandOutcome::Ok, "{:?}", result.detail);
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 1);
    assert!(h.system_events("driver.switch.failed").is_empty());
    h.finish().await;
}

/// A new generation of the binding starts the agent again, for example when the control plane
/// restarted and suspends the thread. The agent that works in the console runs already: nothing
/// fails, and the console keeps it.
#[tokio::test]
async fn a_start_while_the_console_has_the_agent_finds_it_running() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    let result = h.switch(DriverMode::Console).await;
    assert_eq!(result.outcome, CommandOutcome::Ok, "{:?}", result.detail);
    let again = h.driver.handle.start_agent().await;
    assert!(again.unwrap().already_running);
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 1);
    assert_eq!(tui.stops.load(Ordering::SeqCst), 0);
    h.finish().await;
}

/// A console still not ready after the wait refuses the switch, and the chat says why (D5: a
/// failed switch is never silent).
#[tokio::test]
async fn a_console_switch_refused_after_the_wait_says_why_in_the_chat() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let r = h.driver.handle.request_switch(DriverMode::Console).await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert_eq!(r.detail.as_deref(), Some("console switch not available"));
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    let failed = h.system_events("driver.switch.failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["data"]["to"], "console");
    assert_eq!(failed[0]["data"]["reason"], "console switch not available");
    assert!(
        failed[0]["data"]["text"]
            .as_str()
            .unwrap()
            .contains("console switch not available")
    );
    h.finish().await;
}

/// D1, the last click wins: Console, then Chat, before the chat's turn ends. The agent stays in
/// the chat, no console opens and the chat's driver keeps running; the first switch is skipped.
#[tokio::test]
async fn a_switch_back_to_chat_cancels_a_console_switch_that_waits_for_the_turn() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"busy_on_start":true}), tui.clone()).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    let d = h.driver.handle.clone();
    let first = tokio::spawn(async move { d.request_switch(DriverMode::Console).await });
    wait_for(|| h.service.handle.state.console_waiting()).await;
    assert_eq!(
        h.driver.handle.mode(),
        LockState::Switching {
            to: DriverMode::Console
        }
    );
    let back = h.driver.handle.request_switch(DriverMode::Chat).await;
    assert_eq!(back.outcome, CommandOutcome::Ok, "{:?}", back.detail);
    let first = first.await.unwrap();
    assert_eq!(first.outcome, CommandOutcome::Skipped, "{:?}", first.detail);
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    assert!(!h.service.handle.state.console_waiting());
    h.action(json!({"t":"state","busy":false})).await;
    wait_for(|| !h.driver.handle.snapshot().busy).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 0);
    assert!(
        !h.logs().iter().any(|v| v["t"] == "stop"),
        "the chat's driver keeps running"
    );
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Running
    );
    assert_eq!(
        h.command(send("still chat")).await.outcome,
        CommandOutcome::Ok
    );
    h.finish().await;
}

/// The same target again while a switch waits for the turn: the newer request takes its place.
#[tokio::test]
async fn a_second_console_switch_replaces_the_one_that_waits_for_the_turn() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"busy_on_start":true}), tui.clone()).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    let d = h.driver.handle.clone();
    let first = tokio::spawn(async move { d.request_switch(DriverMode::Console).await });
    wait_for(|| h.service.handle.state.console_waiting()).await;
    let d = h.driver.handle.clone();
    let second = tokio::spawn(async move { d.request_switch(DriverMode::Console).await });
    let first = first.await.unwrap();
    assert_eq!(first.outcome, CommandOutcome::Skipped, "{:?}", first.detail);
    assert!(!second.is_finished());
    h.action(json!({"t":"state","busy":false})).await;
    h.serve_until(|h| h.driver.handle.mode() == LockState::Console)
        .await;
    assert_eq!(second.await.unwrap().outcome, CommandOutcome::Ok);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 1);
    assert!(!h.service.handle.state.console_waiting());
    h.finish().await;
}

/// The reverse in a console turn: Chat, then Console, before the console's turn ends. The agent
/// stays in the console and its TUI is never stopped.
#[tokio::test]
async fn a_switch_back_to_console_cancels_a_chat_switch_that_waits_for_the_console_turn() {
    let tui = Arc::new(FakeTui::default());
    tui.hold.store(true, Ordering::SeqCst);
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    assert_eq!(
        h.switch(DriverMode::Console).await.outcome,
        CommandOutcome::Ok
    );
    let d = h.driver.handle.clone();
    let first = tokio::spawn(async move { d.request_switch(DriverMode::Chat).await });
    wait_for(|| {
        h.driver.handle.mode()
            == LockState::Switching {
                to: DriverMode::Chat,
            }
    })
    .await;
    let back = h.driver.handle.request_switch(DriverMode::Console).await;
    assert_eq!(back.outcome, CommandOutcome::Ok, "{:?}", back.detail);
    let first = first.await.unwrap();
    assert_eq!(first.outcome, CommandOutcome::Skipped, "{:?}", first.detail);
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    tui.idle.notify_waiters();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(
        tui.stops.load(Ordering::SeqCst),
        0,
        "the console keeps its TUI"
    );
    assert_eq!(
        h.driver.handle.snapshot().status,
        driver::AgentStatus::Running
    );
    h.finish().await;
}

/// A switch that arrives while another one is carried out (not waiting for a turn: its TUI is
/// starting) is not refused as busy: it runs once the first settles.
#[tokio::test]
async fn a_switch_during_a_transfer_runs_once_the_transfer_settles() {
    let tui = Arc::new(FakeTui::default());
    tui.hold_start.store(true, Ordering::SeqCst);
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    let d = h.driver.handle.clone();
    let first = tokio::spawn(async move { d.request_switch(DriverMode::Console).await });
    let entered = tui.clone();
    h.serve_until(move |_| entered.start_entered.load(Ordering::SeqCst))
        .await;
    let d = h.driver.handle.clone();
    let second = tokio::spawn(async move { d.request_switch(DriverMode::Chat).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !second.is_finished(),
        "it waits for the transfer instead of being refused"
    );
    tui.release_start.notify_one();
    assert_eq!(first.await.unwrap().outcome, CommandOutcome::Ok);
    h.serve_until(|h| h.driver.handle.mode() == LockState::Chat)
        .await;
    let second = second.await.unwrap();
    assert_eq!(second.outcome, CommandOutcome::Ok, "{:?}", second.detail);
    assert_eq!(tui.stops.load(Ordering::SeqCst), 1);
    h.finish().await;
}

/// Over the relay: a second switch command reaches the supervisor while the first one still
/// waits for the turn (it is not stuck behind it), replaces it, and both are acknowledged.
#[tokio::test]
async fn relay_switch_commands_do_not_wait_behind_an_earlier_switch() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"busy_on_start":true}), tui.clone()).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    h.peer
        .send(json!({"t":"commands","commands":[{"seq":1,"generation":3,"kind":"switch_driver","to":"console","interrupt":false}]}))
        .await;
    wait_for(|| h.service.handle.state.console_waiting()).await;
    h.peer
        .send(json!({"t":"commands","commands":[{"seq":2,"generation":3,"kind":"switch_driver","to":"chat","interrupt":false}]}))
        .await;
    let mut acks = [h.peer.kind("ack").await, h.peer.kind("ack").await];
    acks.sort_by_key(|a| a["seq"].as_u64());
    assert_eq!(acks[0]["seq"], 1);
    assert_eq!(acks[0]["outcome"], "skipped");
    assert_eq!(acks[1]["seq"], 2);
    assert_eq!(acks[1]["outcome"], "ok");
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 0);
    h.finish().await;
}

/// A switch that reaches the supervisor after a later one (a higher
/// `seq`) is older: it is skipped, never applied over the later one.
#[tokio::test]
async fn an_older_switch_arriving_after_a_later_one_is_skipped() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    let switch = |seq: u64, to: &str| DriverCommand {
        seq,
        generation: 3,
        body: DriverCommandBody::SwitchDriver {
            to: to.into(),
            interrupt: false,
        },
    };
    assert_eq!(
        h.driver.handle.command(switch(7, "chat")).await.outcome,
        CommandOutcome::Ok
    );
    let older = h.driver.handle.command(switch(6, "console")).await;
    assert_eq!(older.outcome, CommandOutcome::Skipped, "{:?}", older.detail);
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 0);
    // A later one still applies.
    let later = h.driver.handle.command(switch(8, "console")).await;
    assert_eq!(later.outcome, CommandOutcome::Ok, "{:?}", later.detail);
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    h.finish().await;
}

/// Both clicks in one batch while the chat's turn runs, Console then
/// Chat: the agent stays in the chat, the first is skipped and no console starts.
#[tokio::test]
async fn console_then_chat_in_one_relay_batch_leaves_the_agent_in_the_chat() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"busy_on_start":true}), tui.clone()).await;
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    h.peer
        .send(json!({"t":"commands","commands":[
            {"seq":1,"generation":3,"kind":"switch_driver","to":"console","interrupt":false},
            {"seq":2,"generation":3,"kind":"switch_driver","to":"chat","interrupt":false}]}))
        .await;
    let mut acks = Vec::new();
    relay_until(&mut h, &mut acks, |acks| {
        acked(acks, 1).is_some() && acked(acks, 2).is_some()
    })
    .await;
    assert_eq!(acked(&acks, 1).unwrap()["outcome"], "skipped", "{acks:?}");
    assert_eq!(acked(&acks, 2).unwrap()["outcome"], "ok", "{acks:?}");
    h.action(json!({"t":"state","busy":false})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 0);
    h.finish().await;
}

/// Serves the relay (restore requests) and collects acknowledgements until `done` holds.
async fn relay_until(h: &mut Wrapt, acks: &mut Vec<Value>, done: impl Fn(&[Value]) -> bool) {
    tokio::time::timeout(Duration::from_secs(6), async {
        while !done(acks) {
            tokio::select! {
                Ok(Some(bytes))=h.peer.read.next_line()=>{
                    let message: Value = serde_json::from_slice(&bytes).unwrap();
                    if message["t"] == "ack" {
                        acks.push(message);
                    } else {
                        h.answer_restore(&message).await;
                    }
                },
                ()=tokio::time::sleep(Duration::from_millis(5))=>{},
            }
        }
    })
    .await
    .expect("acknowledgements did not arrive");
}

fn acked(acks: &[Value], seq: u64) -> Option<&Value> {
    acks.iter().find(|a| a["seq"] == seq)
}

/// A console switch over the relay that waits for the chat's turn (OS5c-3 D1).
async fn console_switch_waiting_for_the_turn(h: &mut Wrapt) {
    h.start().await;
    wait_for(|| h.driver.handle.snapshot().busy).await;
    h.peer
        .send(json!({"t":"commands","commands":[{"seq":1,"generation":3,"kind":"switch_driver","to":"console","interrupt":false}]}))
        .await;
    wait_for(|| h.service.handle.state.console_waiting()).await;
}

/// A Stop (interrupt) from the relay is not held behind a switch that waits for the turn: it
/// reaches the chat's driver, the turn ends, and the switch goes on.
#[tokio::test]
async fn a_relay_interrupt_ends_the_turn_a_console_switch_waits_for() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"busy_on_start":true}), tui.clone()).await;
    console_switch_waiting_for_the_turn(&mut h).await;
    h.peer
        .send(json!({"t":"commands","commands":[{"seq":2,"generation":3,"kind":"interrupt"}]}))
        .await;
    let mut acks = Vec::new();
    relay_until(&mut h, &mut acks, |acks| acked(acks, 2).is_some()).await;
    assert_eq!(acked(&acks, 2).unwrap()["outcome"], "ok", "{acks:?}");
    assert!(h.logs().iter().any(|v| v["t"] == "interrupt"));
    assert!(acked(&acks, 1).is_none(), "the switch still waits");
    // The driver ends the interrupted turn.
    h.action(json!({"t":"state","busy":false})).await;
    relay_until(&mut h, &mut acks, |acks| acked(acks, 1).is_some()).await;
    assert_eq!(acked(&acks, 1).unwrap()["outcome"], "ok", "{acks:?}");
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 1);
    h.finish().await;
}

/// A turn that asks for an approval while a console switch waits for it gets the decision from
/// the relay (no deadlock), ends, and the switch goes on.
#[tokio::test]
async fn a_relay_approval_reaches_the_turn_a_console_switch_waits_for() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"busy_on_start":true}), tui.clone()).await;
    console_switch_waiting_for_the_turn(&mut h).await;
    raise_approval(&h, "fictional-turn-approval").await;
    h.peer
        .send(
            json!({"t":"commands","commands":[{"seq":2,"generation":3,"kind":"approve",
            "approval_id":"fictional-turn-approval","decision":"allow_once"}]}),
        )
        .await;
    let mut acks = Vec::new();
    relay_until(&mut h, &mut acks, |acks| acked(acks, 2).is_some()).await;
    assert_eq!(acked(&acks, 2).unwrap()["outcome"], "ok", "{acks:?}");
    assert!(
        h.logs()
            .iter()
            .any(|v| v["t"] == "approve" && v["approval_id"] == "fictional-turn-approval")
    );
    assert!(acked(&acks, 1).is_none(), "the switch still waits");
    h.action(json!({"t":"state","busy":false})).await;
    relay_until(&mut h, &mut acks, |acks| acked(acks, 1).is_some()).await;
    assert_eq!(acked(&acks, 1).unwrap()["outcome"], "ok", "{acks:?}");
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(tui.starts.load(Ordering::SeqCst), 1);
    h.finish().await;
}

/// A message sent from the chat while the switch waits still waits behind it (it is the
/// console's once the switch settles).
#[tokio::test]
async fn a_relay_send_still_waits_behind_a_switch_that_waits_for_the_turn() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"busy_on_start":true}), tui.clone()).await;
    console_switch_waiting_for_the_turn(&mut h).await;
    h.peer
        .send(json!({"t":"commands","commands":[{"seq":2,"generation":3,"kind":"send","text":"later","refs":[],"interrupt":false}]}))
        .await;
    let mut acks = Vec::new();
    let waited = tokio::time::timeout(
        Duration::from_millis(300),
        relay_until(&mut h, &mut acks, |acks| acked(acks, 2).is_some()),
    )
    .await;
    assert!(waited.is_err(), "the send waits for the switch: {acks:?}");
    h.action(json!({"t":"state","busy":false})).await;
    relay_until(&mut h, &mut acks, |acks| {
        acked(acks, 1).is_some() && acked(acks, 2).is_some()
    })
    .await;
    assert_eq!(acked(&acks, 1).unwrap()["outcome"], "ok", "{acks:?}");
    assert_eq!(acked(&acks, 2).unwrap()["outcome"], "ok", "{acks:?}");
    h.finish().await;
}

/// TH-6 (2026-10-26): the owner switched to the console ten seconds after start, before any
/// message, so no conversation file existed yet. The console must start on the thread's session id.
#[tokio::test]
async fn console_switch_before_the_first_claude_turn_starts_the_tui_on_the_thread_session() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("claude", json!({"no_session_file":true}), tui.clone()).await;
    assert!(!h.start().await.resumed);
    let result = h.switch(DriverMode::Console).await;
    assert_eq!(result.outcome, CommandOutcome::Ok, "{:?}", result.detail);
    assert_eq!(h.driver.handle.mode(), LockState::Console);
    assert_eq!(
        tui.inputs.lock().unwrap().clone(),
        vec![json!({"session":SESSION,"resume":false,"seat_b":false})]
    );
    assert!(h.system_events("driver.switch.failed").is_empty());
    h.finish().await;
}

/// TH-6: a failed console switch left the thread on driver `none` with only "Driver switched to
/// none" in the chat, and the next message started no turn.
#[tokio::test]
async fn failed_console_switch_explains_why_and_returns_to_chat() {
    let tui = Arc::new(FakeTui::default());
    let mut h = Wrapt::with_launcher("codex", json!({"no_session_file":true}), tui.clone()).await;
    h.start().await;
    let to_none = |h: &Wrapt| {
        h.system_events("driver.switched")
            .iter()
            .filter(|e| e["data"]["to"] == "none")
            .count()
    };
    let none_before = to_none(&h);
    let result = h.switch(DriverMode::Console).await;
    assert_eq!(result.outcome, CommandOutcome::Failed);
    let reason = result.detail.unwrap();
    assert!(reason.contains("Codex"), "{reason}");
    h.serve_until(|h| h.driver.handle.mode() == LockState::Chat)
        .await;
    let failed = h.system_events("driver.switch.failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["origin"], "system");
    assert_eq!(failed[0]["data"]["to"], "console");
    assert_eq!(failed[0]["data"]["reason"], reason.as_str());
    assert!(
        failed[0]["data"]["text"]
            .as_str()
            .unwrap()
            .contains(&reason)
    );
    assert_eq!(
        to_none(&h),
        none_before,
        "the thread never settles on no driver"
    );
    assert_eq!(tui.starts.load(Ordering::SeqCst), 0);
    assert_eq!(h.starts().len(), 2, "chat restarted on the same thread");
    assert_eq!(h.command(send("Hi")).await.outcome, CommandOutcome::Ok);
    wait_for(|| {
        h.logs()
            .iter()
            .any(|v| v["t"] == "send" && v["text"] == "Hi")
    })
    .await;
    h.finish().await;
}

/// A message while no driver runs (after the user switched to `none`) starts chat and is
/// delivered, rather than being dropped.
#[tokio::test]
async fn a_message_while_no_driver_runs_starts_chat_and_is_delivered() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    assert_eq!(h.switch(DriverMode::None).await.outcome, CommandOutcome::Ok);
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert_eq!(h.command(send("Hi")).await.outcome, CommandOutcome::Ok);
    h.serve_until(|h| {
        h.logs()
            .iter()
            .any(|v| v["t"] == "send" && v["text"] == "Hi")
    })
    .await;
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    assert_eq!(h.starts().len(), 2);
    h.finish().await;
}

/// The release barrier (stop, scrub, handover) keeps the agent stopped: a message then neither
/// starts a driver nor acquires a seat.
#[tokio::test]
async fn a_message_after_the_release_barrier_does_not_restart_the_agent() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    assert_eq!(
        h.command(DriverCommandBody::Stop).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert_eq!(
        h.command(send("after stop")).await.outcome,
        CommandOutcome::Failed
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.driver.handle.mode(), LockState::None);
    assert_eq!(h.starts().len(), 1);
    h.finish().await;
}

#[tokio::test]
async fn default_console_switch_refuses_without_releasing_chat() {
    let mut h = Wrapt::new("claude", json!({})).await;
    h.start().await;
    let r = h.driver.handle.request_switch(DriverMode::Console).await;
    assert_eq!(r.detail.as_deref(), Some("console switch not available"));
    assert_eq!(h.driver.handle.mode(), LockState::Chat);
    h.finish().await;
}

#[tokio::test]
async fn console_send_is_queued_and_drained_in_order_and_changes_are_published() {
    use std::os::unix::fs::PermissionsExt;
    let tui = Arc::new(FakeTui::default());
    tui.hold.store(true, Ordering::SeqCst);
    let mut h = Wrapt::with_launcher("claude", json!({}), tui.clone()).await;
    h.start().await;
    assert_eq!(
        h.driver
            .handle
            .request_switch(DriverMode::Console)
            .await
            .outcome,
        CommandOutcome::Ok
    );
    assert_eq!(h.service.handle.state.status().driver, "console");
    assert_eq!(h.command(send("first")).await.outcome, CommandOutcome::Ok);
    assert_eq!(h.command(send("second")).await.outcome, CommandOutcome::Ok);
    assert_eq!(h.driver.handle.snapshot().queued, 2);
    assert!(!h.logs().iter().any(|v| v["t"] == "send"));
    let record: Value =
        serde_json::from_slice(&std::fs::read(h.cfg.run_dir.join("driver.json")).unwrap()).unwrap();
    assert_eq!(
        record,
        json!({"driver":"console","agent":"claude","session_id":SESSION})
    );
    assert_eq!(
        std::fs::metadata(h.cfg.run_dir.join("driver.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    tui.idle.notify_one();
    wait_for(|| h.driver.handle.mode() == LockState::Chat).await;
    wait_for(|| h.logs().iter().filter(|v| v["t"] == "send").count() == 2).await;
    let sends: Vec<_> = h.logs().into_iter().filter(|v| v["t"] == "send").collect();
    assert_eq!(
        sends[0],
        json!({"t":"send","text":"first","attachments":[{"name":"N-1"}],"interrupt":false})
    );
    assert_eq!(sends[1]["text"], "second");
    assert_eq!(tui.starts.load(Ordering::SeqCst), 1);
    assert_eq!(tui.stops.load(Ordering::SeqCst), 1);
    assert_eq!(
        h.command(DriverCommandBody::Stop).await.outcome,
        CommandOutcome::Ok
    );
    let modes: Vec<_> = h
        .service
        .handle
        .outbox
        .pending()
        .into_iter()
        .filter(|v| v["data"]["code"] == "driver.switched")
        .map(|v| v["data"]["to"].clone())
        .collect();
    assert_eq!(
        modes,
        vec![
            json!("none"),
            json!("chat"),
            json!("console"),
            json!("chat"),
            json!("none")
        ]
    );
    h.finish().await;
}

async fn hook(h: &Wrapt, event: &str, session: &str, payload: Value) {
    use tokio::io::AsyncWriteExt;
    let mut p = payload;
    p[if event == "codex-notify" {
        "thread-id"
    } else {
        "session_id"
    }] = session.into();
    let mut s = tokio::net::UnixStream::connect(h.cfg.run_dir.join("threadd.sock"))
        .await
        .unwrap();
    s.write_all(format!("{}\n", json!({"t":"hook","event":event,"payload":p})).as_bytes())
        .await
        .unwrap();
}
#[tokio::test]
async fn console_hooks_map_events_and_ignore_other_sessions_and_chat() {
    let mut h = Wrapt::with_launcher("claude", json!({}), Arc::new(FakeTui::default())).await;
    h.start().await;
    let mut signals = h.driver.handle.subscribe_activity();
    hook(
        &h,
        "UserPromptSubmit",
        SESSION,
        json!({"prompt":"chat ignored"}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), signals.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["origin"] == "console")
    );
    h.driver.handle.request_switch(DriverMode::Console).await;
    hook(
        &h,
        "UserPromptSubmit",
        "other-session",
        json!({"prompt":"wrong"}),
    )
    .await;
    hook(
        &h,
        "UserPromptSubmit",
        SESSION,
        json!({"prompt":"fictional question"}),
    )
    .await;
    hook(
        &h,
        "PreToolUse",
        SESSION,
        json!({"tool_use_id":"call_example","tool_name":"Bash","tool_input":{"command":"true"}}),
    )
    .await;
    hook(
        &h,
        "PostToolUse",
        SESSION,
        json!({"tool_use_id":"call_example","tool_name":"Bash","tool_response":"fictional output"}),
    )
    .await;
    hook(
        &h,
        "Stop",
        SESSION,
        json!({"last_assistant_message":"fictional answer"}),
    )
    .await;
    wait_for(|| {
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["kind"] == "turn.completed" && v["origin"] == "console")
    })
    .await;
    let events: Vec<_> = h
        .service
        .handle
        .outbox
        .pending()
        .into_iter()
        .filter(|v| v["origin"] == "console")
        .collect();
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "message.user",
            "turn.started",
            "tool.started",
            "tool.completed",
            "message.agent",
            "turn.completed"
        ]
    );
    assert_eq!(events[0]["data"]["text"], "fictional question");
    assert_eq!(events[2]["data"]["family"], "shell");
    assert_eq!(events[4]["data"]["text"], "fictional answer");
    assert_eq!(events[5]["data"]["status"], "done");
    for event in &events {
        assert!(uuid::Uuid::parse_str(event["event_id"].as_str().unwrap()).is_ok());
        assert_eq!(event["turn"], events[0]["turn"]);
    }
    h.finish().await;
}

#[tokio::test]
async fn codex_notify_only_maps_matching_thread() {
    let mut h = Wrapt::with_launcher("codex", json!({}), Arc::new(FakeTui::default())).await;
    h.start().await;
    wait_for(|| h.service.handle.archive().tracked().is_some()).await;
    let id = h.service.handle.archive().tracked().unwrap().session_id;
    h.driver.handle.request_switch(DriverMode::Console).await;
    hook(
        &h,
        "codex-notify",
        "title-subthread",
        json!({"last-assistant-message":"wrong"}),
    )
    .await;
    hook(
        &h,
        "codex-notify",
        &id,
        json!({"last-assistant-message":"fictional codex answer"}),
    )
    .await;
    wait_for(|| {
        h.service
            .handle
            .outbox
            .pending()
            .iter()
            .any(|v| v["origin"] == "console" && v["kind"] == "turn.completed")
    })
    .await;
    let events: Vec<_> = h
        .service
        .handle
        .outbox
        .pending()
        .into_iter()
        .filter(|v| v["origin"] == "console")
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["data"]["text"], "fictional codex answer");
    h.finish().await;
}

#[path = "../g5b/supervisor.rs"]
mod native_switch;
#[path = "../g5b/opencode.rs"]
mod opencode_console;

// Loop runs (AG6e): unattended, always autonomous, no console; the run prompt may arrive first.

fn loop_run() -> Value {
    json!({"kind":"loop_run","skills":[],"autonomy":"ask"})
}

async fn loop_run_wrapt(agent: &str, tui: Arc<FakeTui>) -> Wrapt {
    Wrapt::with_binding(agent, json!({}), loop_run(), move |_, _| tui).await
}

#[tokio::test]
async fn loop_run_start_line_is_autonomous_and_unattended_whatever_the_binding_says() {
    let mut h = loop_run_wrapt("claude", Arc::new(FakeTui::default())).await;
    h.start().await;
    let start = h.starts().remove(0);
    assert_eq!(start["permission_mode"], "autonomous");
    assert_eq!(start["unattended"], true);
    h.finish().await;
}

#[tokio::test]
async fn interactive_start_line_keeps_the_binding_autonomy_and_has_no_unattended_field() {
    let mut h = Wrapt::with_binding("claude", json!({}), json!({"autonomy":"ask"}), |_, _| {
        Arc::new(FakeTui::default())
    })
    .await;
    h.start().await;
    let start = h.starts().remove(0);
    assert_eq!(start["permission_mode"], "ask");
    assert!(start.get("unattended").is_none(), "{start}");
    h.finish().await;
}

#[tokio::test]
async fn loop_run_refuses_ask_mode_and_accepts_autonomous() {
    let mut h = loop_run_wrapt("claude", Arc::new(FakeTui::default())).await;
    h.start().await;
    let r = h
        .command(DriverCommandBody::SetPermissionMode { mode: "ask".into() })
        .await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert_eq!(r.detail.as_deref(), Some("a loop run is always autonomous"));
    assert!(h.logs().iter().all(|v| v["t"] != "set_permission_mode"));
    let r = h
        .command(DriverCommandBody::SetPermissionMode {
            mode: "autonomous".into(),
        })
        .await;
    assert_eq!(r.outcome, CommandOutcome::Ok);
    wait_for(|| h.logs().iter().any(|v| v["t"] == "set_permission_mode")).await;
    h.finish().await;
}

async fn chat_wrapt(agent: &str, patch: Value) -> Wrapt {
    Wrapt::with_binding(agent, json!({}), patch, |_, _| Arc::new(FakeTui::default())).await
}

fn set_model(model: &str, effort: Option<&str>, fast: bool) -> DriverCommandBody {
    DriverCommandBody::SetModel {
        model: model.into(),
        effort: effort.map(Into::into),
        fast,
    }
}

#[tokio::test]
async fn set_model_reaches_the_chat_driver_with_effort_only_when_present() {
    let mut h = chat_wrapt("claude", json!({})).await;
    h.start().await;
    let r = h
        .command(set_model("example-model-2", Some("high"), true))
        .await;
    assert_eq!(r.outcome, CommandOutcome::Ok);
    let r = h.command(set_model("example-model-3", None, false)).await;
    assert_eq!(r.outcome, CommandOutcome::Ok);
    wait_for(|| h.logs().iter().filter(|v| v["t"] == "set_model").count() == 2).await;
    let lines: Vec<Value> = h
        .logs()
        .into_iter()
        .filter(|v| v["t"] == "set_model")
        .collect();
    assert_eq!(
        lines[0],
        json!({"t":"set_model","model":"example-model-2","effort":"high","fast":true})
    );
    assert_eq!(
        lines[1],
        json!({"t":"set_model","model":"example-model-3","fast":false})
    );
    h.finish().await;
}

#[tokio::test]
async fn set_model_refusals_never_reach_the_driver() {
    let mut h = chat_wrapt("claude", json!({})).await;
    h.start().await;
    assert_eq!(
        h.command(set_model("m", Some("extreme"), false))
            .await
            .outcome,
        CommandOutcome::Failed
    );
    assert_eq!(
        h.command(set_model(" ", None, false)).await.outcome,
        CommandOutcome::Failed
    );
    assert!(h.logs().iter().all(|v| v["t"] != "set_model"));
    h.finish().await;

    let mut h = loop_run_wrapt("claude", Arc::new(FakeTui::default())).await;
    h.start().await;
    let r = h.command(set_model("m", None, false)).await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert_eq!(
        r.detail.as_deref(),
        Some("a loop run's model is fixed by its run")
    );
    assert!(h.logs().iter().all(|v| v["t"] != "set_model"));
    h.finish().await;

    let mut h = chat_wrapt("codex", json!({})).await;
    h.start().await;
    let r = h.command(set_model("m", Some("low"), true)).await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert_eq!(r.detail.as_deref(), Some("unsupported"));
    assert_eq!(
        h.command(set_model("m", Some("low"), false)).await.outcome,
        CommandOutcome::Ok
    );
    h.finish().await;
}

#[tokio::test]
async fn auto_permission_mode_reaches_claude_and_is_refused_for_codex_and_loop_runs() {
    let mut h = chat_wrapt("claude", json!({})).await;
    h.start().await;
    let r = h
        .command(DriverCommandBody::SetPermissionMode {
            mode: "auto".into(),
        })
        .await;
    assert_eq!(r.outcome, CommandOutcome::Ok);
    wait_for(|| {
        h.logs()
            .iter()
            .any(|v| v["t"] == "set_permission_mode" && v["mode"] == "auto")
    })
    .await;
    h.finish().await;

    let mut h = chat_wrapt("codex", json!({})).await;
    h.start().await;
    let r = h
        .command(DriverCommandBody::SetPermissionMode {
            mode: "auto".into(),
        })
        .await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    h.finish().await;

    let mut h = loop_run_wrapt("claude", Arc::new(FakeTui::default())).await;
    h.start().await;
    let r = h
        .command(DriverCommandBody::SetPermissionMode {
            mode: "auto".into(),
        })
        .await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert!(h.logs().iter().all(|v| v["t"] != "set_permission_mode"));
    h.finish().await;
}

#[tokio::test]
async fn a_plan_send_reaches_claude_with_the_flag_and_a_plain_send_has_none() {
    let mut h = chat_wrapt("claude", json!({})).await;
    h.start().await;
    assert_eq!(
        h.command(plan_send("fictional plan")).await.outcome,
        CommandOutcome::Ok
    );
    assert_eq!(
        h.command(send("fictional plain")).await.outcome,
        CommandOutcome::Ok
    );
    wait_for(|| h.logs().iter().filter(|v| v["t"] == "send").count() == 2).await;
    let sends: Vec<Value> = h.logs().into_iter().filter(|v| v["t"] == "send").collect();
    assert_eq!(sends[0]["plan"], true);
    assert!(sends[1].get("plan").is_none(), "{}", sends[1]);
    h.finish().await;
}

#[tokio::test]
async fn a_queued_plan_send_keeps_the_flag() {
    // No driver runs yet: the send waits in the queue and keeps `plan` when it is drained.
    let mut h = chat_wrapt("claude", json!({})).await;
    assert_eq!(
        h.command(plan_send("fictional early")).await.outcome,
        CommandOutcome::Ok
    );
    h.start().await;
    wait_for(|| h.logs().iter().any(|v| v["t"] == "send")).await;
    let sent = h.logs().into_iter().find(|v| v["t"] == "send").unwrap();
    assert_eq!(sent["plan"], true);
    h.finish().await;
}

#[tokio::test]
async fn a_plan_send_is_refused_for_codex_and_loop_runs() {
    let mut h = chat_wrapt("codex", json!({})).await;
    h.start().await;
    let r = h.command(plan_send("fictional plan")).await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert_eq!(r.detail.as_deref(), Some("unsupported"));
    assert!(h.logs().iter().all(|v| v["t"] != "send"));
    h.finish().await;

    let mut h = loop_run_wrapt("claude", Arc::new(FakeTui::default())).await;
    h.start().await;
    let r = h.command(plan_send("fictional plan")).await;
    assert_eq!(r.outcome, CommandOutcome::Failed);
    assert_eq!(r.detail.as_deref(), Some("a loop run does not plan"));
    assert!(h.logs().iter().all(|v| v["t"] != "send"));
    h.finish().await;
}

#[tokio::test]
async fn binding_auto_effort_and_fast_reach_the_start_line() {
    let mut h = chat_wrapt(
        "claude",
        json!({"autonomy":"auto","effort":"xhigh","fast":true}),
    )
    .await;
    h.start().await;
    let start = h.starts().remove(0);
    assert_eq!(start["permission_mode"], "auto");
    assert_eq!(start["effort"], "xhigh");
    assert_eq!(start["fast"], true);
    h.finish().await;

    let mut h = chat_wrapt("claude", json!({})).await;
    h.start().await;
    let start = h.starts().remove(0);
    assert!(
        start.get("effort").is_none() && start.get("fast").is_none(),
        "{start}"
    );
    h.finish().await;
}

#[tokio::test]
async fn loop_run_has_no_console_and_stays_in_chat() {
    for agent in ["claude", "codex"] {
        let tui = Arc::new(FakeTui::default());
        let mut h = loop_run_wrapt(agent, tui.clone()).await;
        h.start().await;
        let r = h
            .command(DriverCommandBody::SwitchDriver {
                to: "console".into(),
                interrupt: false,
            })
            .await;
        assert_eq!(r.outcome, CommandOutcome::Failed, "{agent}");
        assert_eq!(
            r.detail.as_deref(),
            Some("a loop run has no console; its run drives the agent")
        );
        assert_eq!(
            h.switch(DriverMode::Console).await.outcome,
            CommandOutcome::Failed
        );
        assert_eq!(h.driver.handle.mode(), LockState::Chat);
        assert_eq!(tui.starts.load(Ordering::SeqCst), 0);
        assert_eq!(tui.stops.load(Ordering::SeqCst), 0);
        assert_eq!(
            h.starts().len(),
            1,
            "chat driver neither stopped nor restarted"
        );
        h.finish().await;
    }
}

/// The run prompt is an ordinary `send` the core enqueues; it can beat `start_agent` (the repo
/// steps run first). It is acknowledged, held, and delivered exactly once after `start`.
#[rstest::rstest]
#[case("claude", "loop_run")]
#[case("codex", "loop_run")]
#[case("claude", "interactive")]
#[case("codex", "interactive")]
#[tokio::test]
async fn a_send_before_the_first_start_is_delivered_once_after_start(
    #[case] agent: &str,
    #[case] kind: &str,
) {
    let mut h = Wrapt::with_binding(agent, json!({}), json!({"kind":kind}), |_, _| {
        Arc::new(FakeTui::default())
    })
    .await;
    let r = h.command(send("run the weekly digest")).await;
    assert_eq!(r.outcome, CommandOutcome::Ok);
    assert!(h.logs().is_empty(), "nothing runs before start_agent");
    h.start().await;
    wait_for(|| h.logs().iter().any(|v| v["t"] == "send")).await;
    // Give a duplicate time to show itself.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let log = h.logs();
    let position = |t: &str| log.iter().position(|v| v["t"] == t).unwrap();
    assert!(position("start") < position("send"));
    let sends: Vec<_> = log.iter().filter(|v| v["t"] == "send").collect();
    assert_eq!(sends.len(), 1, "{log:?}");
    assert_eq!(sends[0]["text"], "run the weekly digest");
    let start = &h.starts()[0];
    assert_eq!(start["resume"], false);
    if agent == "codex" {
        assert!(start["session"].is_null());
    }
    h.finish().await;
}
