use crate::common::*;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use wrapt_threadd::{
    Error, agent,
    driver::{
        TuiLauncher, TuiStart,
        tui::{Config, Console, TmuxTui},
    },
    exec_agent::{ExecSpec, Tickets},
};

const SID: &str = "fictional-session";

#[tokio::test(start_paused = true)]
async fn tickets_are_random_single_use_and_expire_at_thirty_seconds() {
    let tickets = Tickets::default();
    let spec = || ExecSpec {
        argv: vec![
            "/usr/local/bin/claude".into(),
            "--resume".into(),
            SID.into(),
        ],
        env: BTreeMap::from([(
            "CLAUDE_CODE_OAUTH_TOKEN".into(),
            SecretString::from("fictional-seat"),
        )]),
        cwd: "/data/workspace".into(),
    };
    let first = tickets.issue(spec()).unwrap();
    let second = tickets.issue(spec()).unwrap();
    assert_ne!(first, second);
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(tickets.take("wrong").is_none());
    let launch = tickets.take(&first).unwrap();
    assert!(!launch.argv.join(" ").contains("fictional-seat"));
    assert_eq!(
        launch.env["CLAUDE_CODE_OAUTH_TOKEN"].expose_secret(),
        "fictional-seat"
    );
    assert!(tickets.take(&first).is_none());
    tokio::time::advance(Duration::from_secs(30)).await;
    assert!(tickets.take(&second).is_none());
}

#[derive(Default)]
struct FakeTmux {
    calls: Mutex<Vec<Vec<String>>>,
    dead: Mutex<bool>,
    exit_on_quit: Mutex<bool>,
    activity: Mutex<Option<Instant>>,
}
impl FakeTmux {
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
    fn has(&self, key: &str) -> bool {
        self.calls().iter().any(|a| a.iter().any(|s| s == key))
    }
}
impl Console for FakeTmux {
    fn available(&self) -> bool {
        true
    }
    fn run(
        &self,
        argv: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String, Error>> + Send + '_>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(argv.clone());
            if argv[0] == "list-panes" {
                return Ok(format!(
                    "agent\t%1\t42\t{}\n",
                    u8::from(*self.dead.lock().unwrap())
                ));
            }
            if argv[0] == "send-keys"
                && argv.iter().any(|a| a == "/exit" || a == "/quit")
                && *self.exit_on_quit.lock().unwrap()
            {
                *self.dead.lock().unwrap() = true;
            }
            if argv[0] == "respawn-window" {
                *self.dead.lock().unwrap() = false;
            }
            Ok(String::new())
        })
    }
    fn last_activity(
        &self,
        _: String,
    ) -> Pin<Box<dyn Future<Output = Option<Instant>> + Send + '_>> {
        Box::pin(async { *self.activity.lock().unwrap() })
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    settings: wrapt_threadd::Settings,
    service: agent::Service,
    tui: Arc<TmuxTui>,
    tmux: Arc<FakeTmux>,
    _peer: Peer,
    rollout: std::path::PathBuf,
}
impl Fixture {
    async fn new(name: &str) -> Self {
        Self::start(name, true).await.unwrap()
    }
    /// `resume: false`: no conversation exists yet (a console switch before the first turn).
    async fn start(name: &str, resume: bool) -> Result<Self, Error> {
        Self::start_with(name, resume, |_| {}).await
    }
    /// As `start`, with the daemon's settings adjusted first.
    async fn start_with(
        name: &str,
        resume: bool,
        adjust: impl FnOnce(&mut wrapt_threadd::Settings),
    ) -> Result<Self, Error> {
        let dir = temp();
        let mut cfg = settings(dir.path());
        adjust(&mut cfg);
        let service = agent::Service::start(cfg.clone(), wrapt_threadd::State::default())
            .await
            .unwrap();
        let mut peer = Peer::connect(&cfg).await;
        peer.kind("hello").await;
        let mut binding = fixture("thread_binding");
        binding["agent"] = name.into();
        binding["session_id"] = SID.into();
        binding["model"] = "fictional-model".into();
        peer.send(json!({"t":"binding","binding":binding})).await;
        peer.send(json!({"t":"ping"})).await;
        peer.kind("pong").await;
        let tmux = Arc::new(FakeTmux::default());
        let tui = Arc::new(TmuxTui::with_console(
            cfg.clone(),
            service.handle.clone(),
            tmux.clone(),
            Config {
                quiet: Duration::from_secs(2),
                exit_timeout: Duration::from_millis(80),
                poll_interval: Duration::from_millis(10),
                ..Config::default()
            },
        ));
        let rollout = cfg.data_root.join(format!(
            "home/.codex/sessions/2026/10/25/rollout-example-{SID}.jsonl"
        ));
        if name == "codex" {
            std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
            std::fs::write(&rollout, "").unwrap();
        }
        let binding = service.handle.binding().unwrap().fields;
        let activation = wrapt_threadd::seat::Activation {
            generation: binding.generation,
            fence: binding.seat.as_ref().unwrap().fence,
            credential_id: "fictional-credential".into(),
            credential_type: wrapt_threadd::protocol::CredentialType::ClaudeOauthToken,
            login_revision: 0,
        };
        let mut secrets = BTreeMap::from([(
            "WRAPT_TOKEN".to_owned(),
            SecretString::from("fictional-wrapt"),
        )]);
        if name == "claude" {
            secrets.insert(
                "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
                SecretString::from("fictional-seat"),
            );
        }
        tui.start(TuiStart {
            binding,
            session_id: Some(SID.into()),
            resume,
            cwd: cfg.data_root.join("workspace"),
            activation: Some(activation),
            environment: BTreeMap::from([
                ("HOME".into(), "/data/home".into()),
                ("WRAPT_TOKEN".into(), "fictional-stale".into()),
            ]),
            secrets,
            driver: None,
        })
        .await?;
        Ok(Self {
            _dir: dir,
            settings: cfg,
            service,
            tui,
            tmux,
            _peer: peer,
            rollout,
        })
    }
    async fn hook(&self, event: &str, id: &str) {
        use tokio::io::AsyncWriteExt;
        let mut hooks = self.service.handle.subscribe_hooks();
        let mut s = tokio::net::UnixStream::connect(self.settings.run_dir.join("threadd.sock"))
            .await
            .unwrap();
        s.write_all(format!("{}\n",json!({"t":"hook","event":event,"payload":{"session_id":id,"thread-id":id,"type":"agent-turn-complete"}})).as_bytes()).await.unwrap();
        hooks.recv().await.unwrap();
    }
    fn append(&self, payload: &Value) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.rollout)
            .unwrap();
        writeln!(f, "{}", json!({"type":"event_msg","payload":payload})).unwrap();
    }
    async fn finish(self) {
        self.tui.stop().await.unwrap();
        let mut peer = self._peer;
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
        relay.abort();
        let _ = relay.await;
    }
}

#[tokio::test]
async fn tmux_argv_contains_only_exec_agent_ticket_and_ticket_yields_native_argv_and_environment() {
    for name in ["claude", "codex"] {
        let f = Fixture::new(name).await;
        let calls = f.tmux.calls();
        let launch = calls.iter().find(|a| a[0] == "respawn-window").unwrap();
        assert_eq!(
            &launch[..6],
            [
                "respawn-window",
                "-k",
                "-t",
                "th-12:agent",
                "--",
                "/usr/local/bin/wrapt-threadd"
            ]
        );
        assert_eq!(launch[6], "exec-agent");
        assert!(!launch.join(" ").contains("fictional-seat"));
        let spec = wrapt_threadd::exec_agent::fetch(&f.settings.run_dir, &launch[7])
            .await
            .unwrap();
        let expected = if name == "claude" {
            vec![
                "/usr/local/bin/claude",
                "--resume",
                SID,
                "--model",
                "fictional-model",
            ]
        } else {
            vec![
                "/usr/local/bin/codex",
                "resume",
                SID,
                "--no-daemon",
                "-c",
                "check_for_update_on_startup=false",
            ]
        };
        assert_eq!(spec.argv, expected);
        assert!(!spec.env.contains_key("WRAPT_TOKEN"));
        if name == "claude" {
            assert_eq!(
                spec.env["CLAUDE_CODE_OAUTH_TOKEN"].expose_secret(),
                "fictional-seat"
            );
        } else {
            assert!(!spec.env.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));
        }
        assert_eq!(spec.cwd, f.settings.data_root.join("workspace"));
        assert!(
            wrapt_threadd::exec_agent::fetch(&f.settings.run_dir, &launch[7])
                .await
                .is_err()
        );
        f.finish().await;
    }
}

/// The host runner (LC1, `--seed-agent-home`): the image's `/etc` configuration does not exist
/// there, so Claude's console loads the hooks file threadd writes and Codex gets the image's
/// policy on its command line (an existing `config.toml` cannot miss it). The hooks find the
/// binding file through the environment.
#[tokio::test]
async fn seeded_home_adds_the_console_settings_and_the_codex_policy_at_launch() {
    for name in ["claude", "codex"] {
        let f = Fixture::start_with(name, true, |s| s.seed_agent_home = true)
            .await
            .unwrap();
        let calls = f.tmux.calls();
        let launch = calls.iter().find(|a| a[0] == "respawn-window").unwrap();
        let spec = wrapt_threadd::exec_agent::fetch(&f.settings.run_dir, &launch[7])
            .await
            .unwrap();
        let console_settings = f
            .settings
            .run_dir
            .join("claude-console-settings.json")
            .display()
            .to_string();
        let repos = f.service.handle.binding().unwrap().fields.repos;
        assert_eq!(repos.len(), 1);
        let skills = f
            .settings
            .data_root
            .join("home/.wrapt/repository-skills")
            .join(repos[0].repo.split_once('/').unwrap().1)
            .display()
            .to_string();
        let expected: Vec<String> = if name == "claude" {
            [
                "/usr/local/bin/claude",
                "--resume",
                SID,
                "--model",
                "fictional-model",
                "--project-config-root",
                "/",
                "--add-dir",
                &skills,
                "--settings",
                &console_settings,
            ]
            .map(str::to_owned)
            .to_vec()
        } else {
            [
                "/usr/local/bin/codex",
                "resume",
                SID,
                "--no-daemon",
                "-c",
                "check_for_update_on_startup=false",
                "-c",
                "sandbox_mode=\"danger-full-access\"",
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "cli_auth_credentials_store=\"file\"",
                "-c",
                "notify=[\"/usr/local/bin/wrapt-threadd\",\"hook\",\"codex-notify\"]",
                "-c",
                "project_root_markers=[]",
            ]
            .map(str::to_owned)
            .to_vec()
        };
        assert_eq!(spec.argv, expected);
        assert_eq!(
            spec.env["WRAPT_THREADD_THREAD_JSON"].expose_secret(),
            f.settings.thread_json.display().to_string()
        );
        f.finish().await;
    }
}

/// TH-6: before the first turn there is no conversation to resume; Claude's console starts the
/// thread's own session id (ADR-0052 Decision 2), so chat resumes the same session afterwards.
#[tokio::test]
async fn fresh_claude_console_starts_the_thread_session_id() {
    let f = Fixture::start("claude", false).await.unwrap();
    let calls = f.tmux.calls();
    let launch = calls.iter().find(|a| a[0] == "respawn-window").unwrap();
    let spec = wrapt_threadd::exec_agent::fetch(&f.settings.run_dir, &launch[7])
        .await
        .unwrap();
    assert_eq!(
        spec.argv,
        [
            "/usr/local/bin/claude",
            "--session-id",
            SID,
            "--model",
            "fictional-model"
        ]
    );
    f.finish().await;
}

#[tokio::test]
async fn fresh_codex_console_is_refused_with_a_reason() {
    let Err(error) = Fixture::start("codex", false).await else {
        panic!("Codex has no session to open in the console yet");
    };
    assert!(error.to_string().contains("Codex"), "{error}");
}

#[tokio::test]
async fn claude_requires_matching_stop_and_quiet_pane_and_later_prompt_revokes_idle() {
    let f = Fixture::new("claude").await;
    *f.tmux.exit_on_quit.lock().unwrap() = true;
    let tui = f.tui.clone();
    let wait = tokio::spawn(async move { tui.wait_idle(false).await });
    f.hook("Stop", "other-session").await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!f.tmux.has("/exit"));
    f.hook("Stop", SID).await;
    f.hook("UserPromptSubmit", SID).await;
    *f.tmux.activity.lock().unwrap() = Some(Instant::now() - Duration::from_secs(3));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!f.tmux.has("/exit"));
    *f.tmux.activity.lock().unwrap() = Some(Instant::now());
    f.hook("Stop", SID).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !f.tmux.has("/exit"),
        "a completion is insufficient while the pane has recent output"
    );
    *f.tmux.activity.lock().unwrap() = Some(Instant::now() - Duration::from_secs(3));
    tokio::time::timeout(Duration::from_secs(3), wait)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(f.tmux.has("/exit"));
    f.finish().await;
}

#[tokio::test]
async fn codex_title_notify_is_ignored_and_newer_rollout_turn_blocks_notify_until_completion() {
    let f = Fixture::new("codex").await;
    *f.tmux.exit_on_quit.lock().unwrap() = true;
    let tui = f.tui.clone();
    let wait = tokio::spawn(async move { tui.wait_idle(false).await });
    f.hook("codex-notify", "title-subthread").await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!f.tmux.has("/quit"));
    f.append(&json!({"type":"task_started","turn_id":"turn-1"}));
    f.append(&json!({"type":"task_complete","turn_id":"turn-1"}));
    f.append(&json!({"type":"item_completed","turn_id":"turn-2","item":{"type":"UserMessage","content":[{"text":"another question"}]}}));
    f.hook("codex-notify", SID).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!f.tmux.has("/quit"));
    f.append(&json!({"type":"task_complete","turn_id":"turn-1"}));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !f.tmux.has("/quit"),
        "an old completion cannot close the newer open turn"
    );
    f.append(&json!({"type":"task_complete","turn_id":"turn-2"}));
    tokio::time::timeout(Duration::from_secs(3), wait)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(f.tmux.has("/quit"));
    f.finish().await;
}

#[tokio::test]
async fn codex_matching_notify_is_a_second_signal_without_open_rollout_turn() {
    let f = Fixture::new("codex").await;
    let tui = f.tui.clone();
    let wait = tokio::spawn(async move { tui.wait_idle(false).await });
    f.hook("codex-notify", SID).await;
    tokio::time::timeout(Duration::from_secs(3), wait)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(f.tmux.has("/quit"));
    f.finish().await;
}

#[tokio::test]
async fn stop_escalates_to_two_control_cs_and_restores_placeholder() {
    let f = Fixture::new("claude").await;
    f.tui.stop().await.unwrap();
    let calls = f.tmux.calls();
    let keys: Vec<_> = calls.iter().filter(|a| a[0] == "send-keys").collect();
    assert!(keys[0].iter().any(|s| s == "/exit"));
    assert_eq!(
        keys.iter()
            .filter(|a| a.last().is_some_and(|k| k == "C-c"))
            .count(),
        2
    );
    assert!(calls.last().unwrap().iter().any(|s| s == "agent-window"));
    f.service.shutdown().await;
}

#[tokio::test]
async fn own_exit_completes_exit_monitor_without_sending_quit() {
    let f = Fixture::new("claude").await;
    *f.tmux.dead.lock().unwrap() = true;
    f.tui.exited().await.unwrap();
    f.tui.wait_idle(false).await.unwrap();
    f.tui.stop().await.unwrap();
    assert!(!f.tmux.has("/exit"));
    f.service.shutdown().await;
}

#[tokio::test]
async fn partial_rollout_user_record_and_agent_message_cannot_satisfy_idle() {
    use std::io::Write;
    let f = Fixture::new("codex").await;
    *f.tmux.activity.lock().unwrap() = Some(Instant::now() - Duration::from_secs(3));
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&f.rollout)
        .unwrap();
    let user=json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"second","item":{"type":"UserMessage","content":[{"text":"fictional prompt"}]}}}).to_string();
    file.write_all(user.as_bytes()).unwrap(); // A writer has not completed the record yet.
    let tui = f.tui.clone();
    let wait = tokio::spawn(async move { tui.wait_idle(false).await });
    f.hook("codex-notify", SID).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!f.tmux.has("/quit"));
    file.write_all(b"\n").unwrap();
    f.append(&json!({"type":"item_completed","turn_id":"second","item":{"type":"AgentMessage","phase":"final_answer","content":[{"text":"fictional answer"}]}}));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!f.tmux.has("/quit"));
    f.append(&json!({"type":"task_complete","turn_id":"second"}));
    tokio::time::timeout(Duration::from_secs(3), wait)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(f.tmux.has("/quit"));
    f.finish().await;
}
