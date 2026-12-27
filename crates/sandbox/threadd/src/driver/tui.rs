//! Native TUIs in tmux's agent window, one-use exec tickets and conservative idle detection.
mod opencode;
mod rollout;

use super::{TuiLauncher, TuiStart};
use crate::{
    ConsoleHandles, Error, Settings, agent, archive, exec_agent::ExecSpec, hooks::HookEvent,
};
use secrecy::SecretString;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, broadcast, watch},
    time::Instant,
};

/// Why a Codex thread cannot open in the console before its first chat turn: `codex resume`
/// needs the thread id and rollout that the first turn creates.
pub const CODEX_NO_CONVERSATION: &str =
    "Codex has no conversation to open in the console yet; send a message in chat first";

/// Native TUI timers. Production waits for two quiet seconds and five seconds for graceful exit.
#[derive(Clone, Debug)]
pub struct Config {
    /// Required output silence before the exit command.
    pub quiet: Duration,
    /// Time allowed for /exit or /quit before C-c twice and forced respawn.
    pub exit_timeout: Duration,
    /// Poll cadence for process death, rollout appends and pane activity.
    pub poll_interval: Duration,
    /// OpenCode says itself when it works; it must have been idle for this long.
    pub settled: Duration,
    /// Time for OpenCode's server to start and open the conversation.
    pub open_timeout: Duration,
    /// Timers of the driver behind OpenCode's terminal. It has to end within the supervisor's own
    /// limit for a stop (`stop_timeout + term_timeout` of the defaults).
    pub driver: super::Config,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            quiet: Duration::from_secs(2),
            exit_timeout: Duration::from_secs(5),
            poll_interval: Duration::from_millis(100),
            settled: Duration::from_millis(500),
            open_timeout: Duration::from_secs(90),
            driver: super::Config {
                stop_timeout: Duration::from_secs(8),
                term_timeout: Duration::from_secs(2),
                ..super::Config::default()
            },
        }
    }
}

/// Tmux/recorder boundary; fake implementations exercise exact argv without launching an agent.
pub trait Console: Send + Sync {
    /// Whether tmux and its output recorder are ready.
    fn available(&self) -> bool;
    /// Execute a literal tmux argv with the daemon's normal dev privilege boundary.
    fn run(
        &self,
        argv: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String, Error>> + Send + '_>>;
    /// Last recorded output for this pane. Input and audit markers do not count.
    fn last_activity(
        &self,
        pane: String,
    ) -> Pin<Box<dyn Future<Output = Option<Instant>> + Send + '_>>;
}
struct LiveConsole(watch::Receiver<Option<ConsoleHandles>>);
impl Console for LiveConsole {
    fn available(&self) -> bool {
        self.0.borrow().is_some()
    }
    fn run(
        &self,
        argv: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String, Error>> + Send + '_>> {
        Box::pin(async move {
            let console = self
                .0
                .borrow()
                .clone()
                .ok_or_else(|| Error::Message("console unavailable".into()))?;
            console.tmux.run(argv).await
        })
    }
    fn last_activity(
        &self,
        pane: String,
    ) -> Pin<Box<dyn Future<Output = Option<Instant>> + Send + '_>> {
        Box::pin(async move {
            let console = self.0.borrow().clone()?;
            console.recorder.last_activity(&pane).await
        })
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Pane {
    id: String,
    pid: String,
    dead: bool,
}
struct Active {
    session: String,
    agent: String,
    id: String,
    ticket: String,
    pane: Option<Pane>,
    began: Instant,
    stopped: bool,
    notified: bool,
    hooks: broadcast::Receiver<HookEvent>,
    rollout: Option<rollout::Rollout>,
    exit_sent: bool,
    /// OpenCode only: the driver that owns its server.
    helper: Option<opencode::Helper>,
}

struct Launch {
    session: String,
    agent: String,
    id: String,
    argv: Vec<String>,
    env: std::collections::BTreeMap<String, SecretString>,
    cwd: std::path::PathBuf,
    rollout: Option<rollout::Rollout>,
    helper: Option<opencode::Helper>,
}

/// Installed launcher. The supervisor remains the sole driver-lock and chat-queue owner.
pub struct TmuxTui {
    settings: Settings,
    agent: agent::Handle,
    console: Arc<dyn Console>,
    config: Config,
    active: Mutex<Option<Active>>,
    hooks: Mutex<Option<broadcast::Receiver<HookEvent>>>,
    placeholder: Mutex<Option<String>>,
}
impl TmuxTui {
    /// Use AG4's live tmux and recorder handles; available only after console bootstrap.
    #[must_use]
    pub fn new(
        settings: Settings,
        agent: agent::Handle,
        console: watch::Receiver<Option<ConsoleHandles>>,
    ) -> Self {
        Self::with_console(
            settings,
            agent,
            Arc::new(LiveConsole(console)),
            Config::default(),
        )
    }
    /// Supply a fake tmux/recorder boundary or different timers for offline tests.
    #[must_use]
    pub fn with_console(
        settings: Settings,
        agent: agent::Handle,
        console: Arc<dyn Console>,
        config: Config,
    ) -> Self {
        let hooks = agent.subscribe_hooks();
        Self {
            settings,
            agent,
            console,
            config,
            active: Mutex::new(None),
            hooks: Mutex::new(Some(hooks)),
            placeholder: Mutex::new(None),
        }
    }
    /// Start a TUI in the agent window, through a one-use ticket.
    async fn launch(&self, slot: &mut Option<Active>, launch: Launch) -> Result<(), Error> {
        let hooks = self
            .hooks
            .lock()
            .await
            .take()
            .unwrap_or_else(|| self.agent.subscribe_hooks());
        let ticket = self.agent.issue_exec(ExecSpec {
            argv: launch.argv,
            env: launch.env,
            cwd: launch.cwd,
        })?;
        let session = launch.session;
        *slot = Some(Active {
            session: session.clone(),
            agent: launch.agent,
            id: launch.id,
            ticket: ticket.clone(),
            pane: None,
            began: Instant::now(),
            // A TUI starts between turns: a resumed session's last turn ended before the
            // switch, and a fresh one has none. UserPromptSubmit opens a turn and Stop closes
            // it; the quiet-pane check still applies. Without this a console opened before
            // the first turn never handed back to chat.
            stopped: true,
            notified: false,
            hooks,
            rollout: launch.rollout,
            exit_sent: false,
            helper: launch.helper,
        });
        self.placeholder.lock().await.take();
        self.console
            .run(vec![
                "set-option".into(),
                "-w".into(),
                "-t".into(),
                Self::target(&session),
                "remain-on-exit".into(),
                "on".into(),
            ])
            .await?;
        self.console
            .run(self.respawn(&session, "exec-agent", Some(&ticket)))
            .await?;
        if let Some(active) = slot.as_mut() {
            active.pane = self.pane(&session).await?;
        }
        Ok(())
    }
    fn target(session: &str) -> String {
        format!("{session}:agent")
    }
    async fn pane(&self, session: &str) -> Result<Option<Pane>, Error> {
        let text = self
            .console
            .run(vec![
                "list-panes".into(),
                "-s".into(),
                "-t".into(),
                session.into(),
                "-F".into(),
                "#{window_name}\t#{pane_id}\t#{pane_pid}\t#{pane_dead}".into(),
            ])
            .await?;
        Ok(text.lines().find_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            match fields.as_slice() {
                ["agent", id, pid, dead] => Some(Pane {
                    id: (*id).into(),
                    pid: (*pid).into(),
                    dead: *dead == "1",
                }),
                _ => None,
            }
        }))
    }
    async fn ended(&self, active: &Active) -> Result<bool, Error> {
        let pane = self.pane(&active.session).await?;
        Ok(pane.as_ref().is_none_or(|p| {
            p.dead
                || active
                    .pane
                    .as_ref()
                    .is_some_and(|old| old.id != p.id || old.pid != p.pid)
        }))
    }
    async fn key(&self, session: &str, key: &str, literal: bool) -> Result<(), Error> {
        let mut argv = vec!["send-keys".into(), "-t".into(), Self::target(session)];
        if literal {
            argv.push("-l".into());
        }
        argv.extend(["--".into(), key.into()]);
        self.console.run(argv).await.map(|_| ())
    }
    async fn quit(&self, active: &mut Active) -> Result<(), Error> {
        if !active.exit_sent {
            self.key(
                &active.session,
                if active.agent == "claude" {
                    "/exit"
                } else {
                    "/quit"
                },
                true,
            )
            .await?;
            self.key(&active.session, "Enter", false).await?;
            active.exit_sent = true;
        }
        Ok(())
    }
    fn respawn(&self, session: &str, subcommand: &str, ticket: Option<&str>) -> Vec<String> {
        let mut argv = vec![
            "respawn-window".into(),
            "-k".into(),
            "-t".into(),
            Self::target(session),
            "--".into(),
            self.settings.threadd_binary.to_string_lossy().into_owned(),
            subcommand.into(),
        ];
        if let Some(ticket) = ticket {
            argv.push(ticket.into());
        }
        if self.settings.run_dir != std::path::Path::new("/run/wrapt/threadd") {
            argv.extend([
                "--run-dir".into(),
                self.settings.run_dir.to_string_lossy().into_owned(),
            ]);
        }
        argv
    }
    fn hooks(active: &mut Active) {
        loop {
            match active.hooks.try_recv() {
                Ok(hook) => {
                    let codex = active.agent == "codex";
                    if hook.payload[if codex { "thread-id" } else { "session_id" }].as_str()
                        != Some(&active.id)
                    {
                        continue;
                    }
                    match hook.event.as_str() {
                        "Stop" if !codex => active.stopped = true,
                        "UserPromptSubmit" if !codex => active.stopped = false,
                        "codex-notify"
                            if codex && hook.payload["type"] == "agent-turn-complete" =>
                        {
                            active.notified = true;
                        }
                        _ => {}
                    }
                }
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    active.stopped = false;
                    active.notified = false;
                }
                Err(_) => break,
            }
        }
    }
    async fn idle(&self, active: &mut Active) -> Result<bool, Error> {
        Self::hooks(active);
        let lifecycle = if active.agent == "claude" {
            active.stopped
        } else if let Some(rollout) = &mut active.rollout {
            rollout.refresh().await?;
            rollout.idle(active.notified)
        } else {
            false
        };
        if !lifecycle {
            return Ok(false);
        }
        let pane = active
            .pane
            .as_ref()
            .ok_or_else(|| Error::Message("agent pane unavailable".into()))?;
        let last = self
            .console
            .last_activity(pane.id.clone())
            .await
            .unwrap_or(active.began);
        Ok(last.elapsed() >= self.config.quiet)
    }
    fn placeholder_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.agent.state.status().driver,
            self.agent.state.console_waiting(),
            self.agent
                .binding()
                .map(|b| b.fields.agent)
                .unwrap_or_default()
        )
    }
    async fn show_placeholder(&self, session: &str) -> Result<(), Error> {
        self.console
            .run(vec![
                "set-option".into(),
                "-w".into(),
                "-t".into(),
                Self::target(session),
                "remain-on-exit".into(),
                "on".into(),
            ])
            .await?;
        self.console
            .run(self.respawn(session, "agent-window", None))
            .await?;
        *self.placeholder.lock().await = Some(self.placeholder_key());
        Ok(())
    }
}
/// The image's Codex policy (`/etc/codex/config.toml`) as `-c` overrides, for the host runner's
/// console (LC1). Values are TOML: the strings are JSON-quoted, which TOML reads the same way.
/// `project_root_markers` is the host's own: the workspace is the project root, so a git repository
/// that holds the run folder (a person's home kept in git) never gives the thread its files.
fn codex_policy(threadd_binary: &std::path::Path) -> Vec<String> {
    let quote = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    let notify = format!(
        "notify=[{},{},{}]",
        quote(&threadd_binary.to_string_lossy()),
        quote("hook"),
        quote("codex-notify")
    );
    [
        "sandbox_mode=\"danger-full-access\"".to_owned(),
        "approval_policy=\"never\"".to_owned(),
        "cli_auth_credentials_store=\"file\"".to_owned(),
        notify,
        "project_root_markers=[]".to_owned(),
    ]
    .into_iter()
    .flat_map(|value| ["-c".to_owned(), value])
    .collect()
}

impl TuiLauncher for TmuxTui {
    fn available(&self) -> bool {
        self.console.available()
    }
    fn start(
        &self,
        start: TuiStart,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async move {
            let mut slot = self.active.lock().await;
            if slot.is_some() {
                return Err(Error::Message("console already owns an agent".into()));
            }
            let session = start.binding.thread.to_ascii_lowercase();
            let mut env = start
                .environment
                .into_iter()
                .map(|(k, v)| (k, SecretString::from(v)))
                .collect::<std::collections::BTreeMap<_, _>>();
            if let Some(driver) = start.driver {
                // OpenCode's terminal: a client of the server that our driver owns. The account's
                // key goes to the driver only (ADR-0118), never into this window.
                let (helper, terminal) = opencode::open(opencode::Open {
                    settings: &self.settings,
                    agent: &self.agent,
                    binding: start.binding,
                    activation: start.activation,
                    secrets: start.secrets,
                    resumed: start.resume,
                    driver,
                    timers: &self.config.driver,
                    timeout: self.config.open_timeout,
                })
                .await?;
                env.remove("WRAPT_TOKEN");
                env.extend(
                    terminal
                        .env
                        .into_iter()
                        .map(|(k, v)| (k, SecretString::from(v))),
                );
                return self
                    .launch(
                        &mut slot,
                        Launch {
                            session,
                            agent: "opencode".into(),
                            id: String::new(),
                            argv: terminal.argv,
                            env,
                            cwd: terminal.cwd,
                            rollout: None,
                            helper: Some(helper),
                        },
                    )
                    .await;
            }
            let id = start
                .session_id
                .as_deref()
                .ok_or_else(|| Error::Message("console requires a session id".into()))?;
            let mut argv = if start.binding.agent == "claude" {
                // Before the first turn no conversation exists: start the thread's own session
                // id (ADR-0052 Decision 2), so chat resumes the same session afterwards.
                vec![
                    self.settings.claude_binary.to_string_lossy().into_owned(),
                    if start.resume {
                        "--resume"
                    } else {
                        "--session-id"
                    }
                    .into(),
                    id.into(),
                ]
            } else if start.binding.agent == "codex" {
                if !start.resume {
                    return Err(Error::Message(CODEX_NO_CONVERSATION.into()));
                }
                vec![
                    self.settings.codex_binary.to_string_lossy().into_owned(),
                    "resume".into(),
                    id.into(),
                    "--no-daemon".into(),
                    "-c".into(),
                    "check_for_update_on_startup=false".into(),
                ]
            } else {
                return Err(Error::Message("unknown native agent".into()));
            };
            if start.binding.agent == "claude" && !start.binding.model.is_empty() {
                argv.extend(["--model".into(), start.binding.model]);
            }
            // The host runner has no image (ADR-0117, LC1): Claude loads threadd's hooks from
            // the console settings file, and Codex gets the image's policy on its command line,
            // so a `config.toml` that already exists cannot miss it.
            if let Some(file) = self.settings.claude_console_settings() {
                if start.binding.agent == "claude" {
                    let repos = &start.binding.repos;
                    argv.extend(crate::claude_scope::console_args(&self.settings, repos));
                    argv.extend(["--settings".into(), file.to_string_lossy().into_owned()]);
                } else {
                    argv.extend(codex_policy(&self.settings.threadd_binary));
                }
            }
            let rollout = if start.binding.agent == "codex" {
                let path = archive::session_file(self.settings.data_root.clone(), "codex", id)
                    .await?
                    .ok_or_else(|| Error::Message("Codex rollout unavailable".into()))?;
                Some(rollout::Rollout::open(&path, id).await?)
            } else {
                None
            };
            env.extend(start.secrets);
            env.remove("WRAPT_TOKEN");
            // Hooks use this override in tests and alternate runtime layouts as well as the driver.
            env.insert(
                "WRAPT_THREADD_RUN_DIR".into(),
                SecretString::from(self.settings.run_dir.to_string_lossy().into_owned()),
            );
            // The `PreToolUse` hook reads the binding there (the image's path by default).
            env.insert(
                "WRAPT_THREADD_THREAD_JSON".into(),
                SecretString::from(self.settings.thread_json.to_string_lossy().into_owned()),
            );
            self.launch(
                &mut slot,
                Launch {
                    session,
                    agent: start.binding.agent,
                    id: id.into(),
                    argv,
                    env,
                    cwd: start.cwd,
                    rollout,
                    helper: None,
                },
            )
            .await
        })
    }
    fn wait_idle(
        &self,
        interrupt: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        self.wait_idle_committing(interrupt, Arc::new(AtomicBool::new(false)))
    }
    fn wait_idle_committing(
        &self,
        interrupt: bool,
        committed: Arc<AtomicBool>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async move {
            let mut slot = self.active.lock().await;
            let Some(active) = slot.as_mut() else {
                return Ok(());
            };
            if interrupt {
                match &active.helper {
                    Some(helper) => helper.interrupt(),
                    None => self.key(&active.session, "C-c", false).await?,
                }
            }
            loop {
                if self.ended(active).await? {
                    return Ok(());
                }
                if let Some(helper) = &active.helper {
                    if helper.ended() || helper.idle(self.config.settled) {
                        return Ok(());
                    }
                    tokio::time::sleep(self.config.poll_interval).await;
                    continue;
                }
                if self.idle(active).await? {
                    // The exit is sent under the same guard as the final quiet/lifecycle check.
                    // stop() then waits/reaps; emergency stop never depends on an idle proof.
                    // Committed first: a TUI told to exit is never reported running again.
                    committed.store(true, Ordering::SeqCst);
                    self.quit(active).await?;
                    return Ok(());
                }
                tokio::time::sleep(self.config.poll_interval).await;
            }
        })
    }
    fn stop(&self) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async move {
            let mut slot = self.active.lock().await;
            let Some(active) = slot.as_mut() else {
                return Ok(());
            };
            self.agent.revoke_exec(&active.ticket);
            if active.agent == "opencode" {
                // The terminal holds nothing of its own: replaced, not asked to exit, so what the
                // person has in its box is not sent. Then the driver reads the last messages and
                // ends the server.
                let shown = self.show_placeholder(&active.session).await;
                if let Some(helper) = active.helper.take() {
                    helper.close().await;
                }
                shown?;
                if let Some(active) = slot.take() {
                    *self.hooks.lock().await = Some(active.hooks);
                }
                return Ok(());
            }
            if !self.ended(active).await? {
                self.quit(active).await?;
                let until = Instant::now() + self.config.exit_timeout;
                while !self.ended(active).await? && Instant::now() < until {
                    tokio::time::sleep(self.config.poll_interval).await;
                }
                if !self.ended(active).await? {
                    self.key(&active.session, "C-c", false).await?;
                    self.key(&active.session, "C-c", false).await?;
                }
            }
            // respawn-window -k certifies the old pane process is gone even after escalation.
            self.show_placeholder(&active.session).await?;
            let active = slot.take();
            if let Some(active) = active {
                *self.hooks.lock().await = Some(active.hooks);
            }
            Ok(())
        })
    }
    fn exited(&self) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async move {
            let slot = self.active.lock().await;
            let Some(active) = slot.as_ref() else {
                return std::future::pending().await;
            };
            loop {
                if active.helper.as_ref().is_some_and(opencode::Helper::ended)
                    || self.ended(active).await?
                {
                    return Ok(());
                }
                tokio::time::sleep(self.config.poll_interval).await;
            }
        })
    }
    fn placeholder(&self) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async move {
            if !self.available()
                || self.placeholder.lock().await.as_ref() == Some(&self.placeholder_key())
            {
                return Ok(());
            }
            if let Some(binding) = self.agent.binding() {
                self.show_placeholder(&binding.fields.thread.to_ascii_lowercase())
                    .await?;
            }
            Ok(())
        })
    }
}
