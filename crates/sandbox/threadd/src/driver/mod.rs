//! G5a single-driver owner: authenticated headless processes, command routing and supervision.
//! Console process mechanics are supplied by G5b through [`TuiLauncher`].

mod console_events;
mod lock;
mod process;
pub mod tui;

pub use lock::{DriverMode, LockState, Request, Transition, transition};
pub(crate) use process::{dev_command, dev_std_command, public_environment};

use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};

use crate::{
    ConsoleHandles, Error, Settings, agent,
    archive::RestoreResult,
    credentials::Environment,
    hooks::HookEvent,
    outbox::Delivery,
    protocol::{CommandResult, DriverCommand, DriverCommandBody, ThreadBinding},
    seat::{self, Activation},
    socket,
};

/// Testable protocol/supervision timers. Defaults are D4's production values.
#[derive(Clone, Debug)]
pub struct Config {
    /// Wait for a seat delivery.
    pub seat_timeout: Duration,
    /// Best-effort credential readiness; failure does not prevent agent startup.
    pub credentials_timeout: Duration,
    /// Bound session archive restoration.
    pub restore_timeout: Duration,
    /// Bound the delivery of one library skill (`need_skill` to `skill`).
    pub skill_timeout: Duration,
    /// Bound the first authenticated hello.
    pub hello_timeout: Duration,
    /// Bound a socket write, including stop.
    pub write_timeout: Duration,
    /// Grace after stop before SIGTERM (10 seconds).
    pub stop_timeout: Duration,
    /// Grace after SIGTERM before SIGKILL (5 seconds).
    pub term_timeout: Duration,
    /// Credential release budget.
    pub scrub_timeout: Duration,
    /// First crash retry (1 second).
    pub restart_initial: Duration,
    /// Maximum crash retry (30 seconds).
    pub restart_max: Duration,
    /// Rolling crash window (10 minutes).
    pub crash_window: Duration,
    /// Crash threshold (5).
    pub max_crashes: usize,
    /// Retry queued writes and a disconnected driver_failed report.
    pub retry_interval: Duration,
    /// How long a switch to the console waits for the console to be ready (a machine's first
    /// seconds) before it is refused (15 seconds, OS5c-3 D5).
    pub console_wait: Duration,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            seat_timeout: Duration::from_secs(120),
            credentials_timeout: Duration::from_secs(10),
            restore_timeout: Duration::from_secs(10),
            skill_timeout: Duration::from_secs(30),
            hello_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(5),
            stop_timeout: Duration::from_secs(10),
            term_timeout: Duration::from_secs(5),
            scrub_timeout: Duration::from_secs(30),
            restart_initial: Duration::from_secs(1),
            restart_max: Duration::from_secs(30),
            crash_window: Duration::from_secs(600),
            max_crashes: 5,
            retry_interval: Duration::from_millis(100),
            console_wait: Duration::from_secs(15),
        }
    }
}

/// Start failures are typed, credential-free and suitable for G6's failed step detail.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StartError {
    /// Binding has not arrived.
    #[error("binding unavailable")]
    NoBinding,
    /// A typed G4b seat error.
    #[error("{0}")]
    Seat(#[from] seat::AcquireError),
    /// Agent, autonomy or session identity is invalid.
    #[error("invalid agent binding")]
    InvalidBinding,
    /// A skill the binding names is not bundled in the image (or its name is invalid); the
    /// detail is the user-facing step text and never retried.
    #[error("{0}")]
    Skills(String),
    /// Binding changed during startup.
    #[error("binding changed during agent startup")]
    BindingChanged,
    /// A missing local conversation could not be restored; never replace it with a fresh one.
    #[error("session archive restore failed")]
    RestoreFailed,
    /// Agent environment or dev identity could not be read.
    #[error("agent environment unavailable")]
    Environment,
    /// The child could not be spawned.
    #[error("driver spawn failed")]
    Spawn,
    /// No authenticated driver hello in time.
    #[error("driver hello timed out")]
    HelloTimeout,
    /// Child exited or failed its handshake/start write.
    #[error("driver handshake failed")]
    Handshake,
    /// Console mechanics have not been installed.
    #[error("console switch not available")]
    ConsoleUnavailable,
    /// Codex has no conversation before its first chat turn (no thread id or rollout), and
    /// `codex resume` needs one; Claude's console starts the thread's session id instead.
    #[error("{}", tui::CODEX_NO_CONVERSATION)]
    ConsoleNeedsConversation,
    /// OpenCode's console could not be opened, and the window was not touched yet (OS5c-2). The
    /// detail is for the person.
    #[error("{0}")]
    ConsoleNotOpened(String),
    /// Console mechanics failed (no error payload is copied).
    #[error("console operation failed")]
    Console,
    /// Another transfer owns the lock.
    #[error("driver lock busy")]
    Busy,
    /// Explicit stop superseded the operation.
    #[error("driver operation cancelled")]
    Cancelled,
    /// Supervisor has shut down.
    #[error("driver supervisor unavailable")]
    Unavailable,
    /// Atomic driver.json publication failed.
    #[error("driver state publication failed")]
    Storage,
    /// A stopped driver's credential release failed.
    #[error("{0}")]
    Scrub(&'static str),
    /// Crash budget exhausted.
    #[error("driver_failed")]
    DriverFailed,
    /// The agent cannot run on this machine: it is not installed, or this computer's Claude Code
    /// cannot be kept out of the person's own setup. The detail is for the person; never retried.
    #[error("{0}")]
    AgentUnavailable(String),
}

impl StartError {
    fn retryable(&self) -> bool {
        matches!(
            self,
            Self::NoBinding
                | Self::Seat(_)
                | Self::BindingChanged
                | Self::RestoreFailed
                | Self::Environment
                | Self::Spawn
                | Self::HelloTimeout
                | Self::Handshake
                | Self::Unavailable
                | Self::Storage
        )
    }
}

/// G6 maps success to `done` (`already_running` to `skipped`) and errors to `failed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartOutcome {
    /// Running agent.
    pub agent: String,
    /// Known agent-native session; Codex may report one after the first prompt.
    pub session_id: Option<String>,
    /// Local or restored session evidence selected resume.
    pub resumed: bool,
    /// Idempotent start found the agent running, in the chat or in the console.
    pub already_running: bool,
}

/// Long-lived start step health, including exhaustion after an initially successful start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentStatus {
    /// Explicitly stopped or not started yet.
    Stopped,
    /// Acquiring, switching or recovering from a crash.
    Starting,
    /// A chat driver or console TUI owns the lock.
    Running,
    /// Startup or the crash budget failed.
    Failed,
}

/// Highest signal needed to reap the child we spawned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escalation {
    /// Graceful stop/exit.
    None,
    /// SIGTERM was sent.
    Term,
    /// SIGKILL was sent.
    Kill,
}

/// Non-secret process termination evidence for callers and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopReport {
    /// The owner requested this exit.
    pub expected: bool,
    /// A stopped envelope was received before exit.
    pub clean: bool,
    /// Signal escalation used.
    pub escalation: Escalation,
    /// Child was successfully reaped (independent of its exit code).
    pub success: bool,
}

/// Live lock, queue and turn signals; does not contain credentials or message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Current lock owner or transfer target.
    pub mode: LockState,
    /// Driver-reported busy state; console hooks are observations, not a TUI idle proof.
    pub busy: bool,
    /// Agent-native tracked identity.
    pub session_id: Option<String>,
    /// Accepted sends waiting for chat ownership or socket queue capacity.
    pub queued: usize,
    /// G6 start step health.
    pub status: AgentStatus,
    /// Last typed failure.
    pub error: Option<StartError>,
    /// Latest reaped headless instance.
    pub last_stop: Option<StopReport>,
}

/// G5b observations remain available in chat as well as console. A Codex notify alone
/// never asserts idleness: G5b must also inspect its rollout and recorder pane activity.
#[derive(Clone)]
pub enum Activity {
    /// A headless state message.
    ChatState {
        /// SDK turn busy state.
        busy: bool,
    },
    /// An unmodified hook, including hooks suppressed from the event stream in chat.
    Hook(HookEvent),
}

/// Secret-bearing launch input, consumed by G5b's one-use exec-agent ticket. No Debug.
pub struct TuiStart {
    /// Agent selection and model/autonomy from the captured binding.
    pub binding: ThreadBinding,
    /// Session selected from local/restored evidence.
    pub session_id: Option<String>,
    /// Whether the selected session has local or restored resume evidence.
    pub resume: bool,
    /// Agent workspace.
    pub cwd: std::path::PathBuf,
    /// Activation retained for all of this TUI's fenced reports; `None` for a model that needs
    /// no account (OS5d-1 D5).
    pub activation: Option<Activation>,
    /// Clean public environment (image base, agent.env, dev identity and homes).
    pub environment: std::collections::BTreeMap<String, String>,
    /// Seat and credential additions; only pass to the eventual child environment.
    pub secrets: Environment,
    /// OpenCode only: its terminal runs on a server that our agent driver owns (OS5c-2 D1).
    pub driver: Option<ConsoleDriver>,
}

/// The agent driver behind OpenCode's terminal.
pub struct ConsoleDriver {
    /// The driver's `start` command; `console` in it names this opening.
    pub start: Value,
    /// Where the driver's lines go, as the chat driver's do.
    pub lines: mpsc::UnboundedSender<Value>,
}

/// G5b supplies TUI launching, its full idle proof and graceful/forced TUI stopping.
pub trait TuiLauncher: Send + Sync {
    /// Refuse console switches before touching a running chat process unless installed.
    fn available(&self) -> bool;
    /// Start exactly one TUI while the actor holds switching-to-console.
    fn start(
        &self,
        start: TuiStart,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>>;
    /// Wait for the console turn lifecycle AND quiet pane; optionally request interruption.
    /// This is called only when switching back to chat, never for emergency scrub/stop.
    fn wait_idle(
        &self,
        interrupt: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>>;
    /// [`Self::wait_idle`], setting `committed` before anything that cannot be taken back (the
    /// TUI told to exit): from then on the switch back to chat completes, and a later request
    /// runs after it instead of cancelling it. The default sends nothing
    /// irreversible while it waits, so it commits once the wait is over.
    fn wait_idle_committing(
        &self,
        interrupt: bool,
        committed: Arc<AtomicBool>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async move {
            self.wait_idle(interrupt).await?;
            committed.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
    /// Observe a TUI exiting on its own; a launcher without exit monitoring never resolves.
    fn exited(&self) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(std::future::pending())
    }
    /// Install the idle window on initial chat start, or after console bootstrap.
    fn placeholder(&self) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }
    /// Stop/reap the TUI; returning Ok certifies that chat may acquire the lock.
    fn stop(&self) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>>;
}

/// Default seam: chat works, console switches fail without disturbing its ownership.
pub struct UnavailableTui;
impl TuiLauncher for UnavailableTui {
    fn available(&self) -> bool {
        false
    }
    fn start(&self, _: TuiStart) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async { Err(Error::Message("console switch not available".into())) })
    }
    fn wait_idle(&self, _: bool) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async { Err(Error::Message("console switch not available".into())) })
    }
    fn stop(&self) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }
}

enum Input {
    Start(oneshot::Sender<Result<StartOutcome, StartError>>),
    Switch(DriverMode, bool, oneshot::Sender<CommandResult>),
    Command(DriverCommand, oneshot::Sender<CommandResult>),
    Stop(oneshot::Sender<CommandResult>),
    Drain(oneshot::Sender<CommandResult>),
    RestartAcknowledged(u64, u64),
}

/// Cloneable G5b/G6 entry points; only the owner task changes the lock or send queue.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Input>,
    snapshot: watch::Receiver<Snapshot>,
    activity: broadcast::Sender<Activity>,
    seats: seat::Handle,
    credentials: crate::credentials::Handle,
    binding: watch::Receiver<Option<crate::binding::Binding>>,
    scrub_timeout: Duration,
    agent: agent::Handle,
    uploads: crate::uploads::Downloader,
}
impl Handle {
    /// Start chat after seat/credential readiness and session recovery. Safe to call twice.
    ///
    /// # Errors
    /// Returns a typed acquisition, handshake, lock or storage failure.
    pub async fn start_agent(&self) -> Result<StartOutcome, StartError> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Input::Start(tx))
            .await
            .map_err(|_| StartError::Unavailable)?;
        rx.await.unwrap_or(Err(StartError::Unavailable))
    }
    /// Request a transfer after the active turn reaches its boundary.
    pub async fn request_switch(&self, to: DriverMode) -> CommandResult {
        self.request_switch_with_interrupt(to, false).await
    }
    /// Same transfer with an explicit interruption request.
    pub async fn request_switch_with_interrupt(
        &self,
        to: DriverMode,
        interrupt: bool,
    ) -> CommandResult {
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(Input::Switch(to, interrupt, tx))
            .await
            .is_err()
        {
            return unavailable();
        }
        rx.await.unwrap_or_else(|_| unavailable())
    }
    /// Current mode, read without asking or blocking the actor.
    #[must_use]
    pub fn mode(&self) -> LockState {
        self.snapshot.borrow().mode
    }
    /// Non-secret queue/turn/start health snapshot.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.borrow().clone()
    }
    /// Subscribe before reading a snapshot to avoid missing a change.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Snapshot> {
        self.snapshot.clone()
    }
    /// Observe SDK busy state and all hooks for G5b's idle detection.
    #[must_use]
    pub fn subscribe_activity(&self) -> broadcast::Receiver<Activity> {
        self.activity.subscribe()
    }
    /// Ask the actor to drain accepted sends in FIFO order. Also done automatically on chat
    /// settlement and when socket queue capacity becomes available.
    pub async fn drain_queue(&self) -> CommandResult {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Input::Drain(tx)).await.is_err() {
            return unavailable();
        }
        rx.await.unwrap_or_else(|_| unavailable())
    }
    /// The same command path used by the relay handler; stop/scrub await G4b's release barrier.
    pub async fn command(&self, command: DriverCommand) -> CommandResult {
        let restart = matches!(command.body, DriverCommandBody::RestartDriver { .. });
        let (seq, generation) = (command.seq, command.generation);
        let result = self.command_before_ack(command).await;
        // Direct callers consume the returned outcome as their acknowledgement. The relay
        // handler instead invokes this continuation after journaling and queuing its ack.
        if restart && result.outcome == crate::protocol::CommandOutcome::Ok {
            self.restart_acknowledged(seq, generation).await;
        }
        result
    }
    async fn restart_acknowledged(&self, seq: u64, generation: u64) {
        let _ = self
            .tx
            .send(Input::RestartAcknowledged(seq, generation))
            .await;
    }
    async fn command_before_ack(&self, command: DriverCommand) -> CommandResult {
        match self.submit(command).await {
            Ok(outcome) => outcome.await.unwrap_or_else(|_| unavailable()),
            Err(result) => result,
        }
    }
    /// Hands a command to the actor and returns the receiver of its outcome, or the outcome
    /// itself when it is decided before the actor (stale, barrier, credentials, attachments).
    async fn submit(
        &self,
        command: DriverCommand,
    ) -> Result<oneshot::Receiver<CommandResult>, CommandResult> {
        if self.binding.borrow().as_ref().map(|b| b.fields.generation) != Some(command.generation) {
            return Err(CommandResult::failed("stale generation"));
        }
        if matches!(
            command.body,
            DriverCommandBody::ScrubCredentials | DriverCommandBody::Stop
        ) {
            // Preserve a failed TUI/driver stop as this command's first outcome. StopHook's
            // legacy () result cannot convey a launcher failure to the scrub service.
            let stopped = self.stop_agents().await;
            if stopped.outcome != crate::protocol::CommandOutcome::Ok {
                return Err(stopped);
            }
            let result = self.seats.scrub(self.scrub_timeout).await;
            return Err(result
                .error
                .map_or_else(CommandResult::ok, CommandResult::failed));
        }
        if matches!(command.body, DriverCommandBody::RefreshCredentials) {
            // Not a barrier and not the actor's business: no agent is stopped, no seat scrubbed.
            self.credentials.refresh().await;
            return Err(CommandResult::ok());
        }
        let command = self.download_attachments(command).await?;
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Input::Command(command, tx)).await.is_err() {
            return Err(unavailable());
        }
        Ok(rx)
    }
    /// A `send` that names uploaded files (`attachments_v1`): download each before the actor
    /// sees the command and give it its `path`. Entity refs pass through. Any failure fails the
    /// command and tells the thread why with a system event.
    async fn download_attachments(
        &self,
        mut command: DriverCommand,
    ) -> Result<DriverCommand, CommandResult> {
        let DriverCommandBody::Send { attachments, .. } = &mut command.body else {
            return Ok(command);
        };
        for attachment in attachments.iter_mut() {
            let Some(file_id) = attachment.file_id.as_deref() else {
                continue;
            };
            match self.uploads.download(file_id, &attachment.name).await {
                Ok(path) => attachment.path = Some(path.to_string_lossy().into_owned()),
                Err(error) => {
                    tracing::warn!(%error, "attachment download failed");
                    let name: String = attachment
                        .name
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(200)
                        .collect();
                    let text = format!(
                        "The attached file \u{201c}{name}\u{201d} could not be downloaded, so the message was not sent to the agent."
                    );
                    let _ = self.agent.outbox.push(json!({"event_id":uuid::Uuid::new_v4(),"at":crate::now().to_string(),"origin":"system","kind":"system","data":{"code":"attachments.failed","text":text}}));
                    return Err(CommandResult::failed("attachment download failed"));
                }
            }
        }
        Ok(command)
    }
    async fn stop_agents(&self) -> CommandResult {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Input::Stop(tx)).await.is_err() {
            return unavailable();
        }
        rx.await.unwrap_or_else(|_| unavailable())
    }
}
impl agent::CommandHandler for Handle {
    fn handle(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = CommandResult> + Send + '_>> {
        Box::pin(self.command_before_ack(command))
    }
    // Two stages on purpose: the handover is awaited in order, the outcome apart.
    #[allow(clippy::async_yields_async)]
    fn dispatch(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = agent::Outcome> + Send + '_>> {
        Box::pin(async move {
            match self.submit(command).await {
                Ok(outcome) => {
                    Box::pin(async move { outcome.await.unwrap_or_else(|_| unavailable()) })
                        as agent::Outcome
                }
                Err(result) => Box::pin(std::future::ready(result)),
            }
        })
    }
    fn acknowledged(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if matches!(command.body, DriverCommandBody::RestartDriver { .. }) {
                self.restart_acknowledged(command.seq, command.generation)
                    .await;
            }
        })
    }
}
struct StopBridge(mpsc::Sender<Input>);
impl seat::StopHook for StopBridge {
    fn stop(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            if self.0.send(Input::Stop(tx)).await.is_ok() {
                let _ = rx.await;
            }
        })
    }
}
fn unavailable() -> CommandResult {
    CommandResult::failed("driver supervisor unavailable")
}

/// Owns the supervisor lifetime. Drop signals orderly child reaping; shutdown awaits it.
pub struct Service {
    /// Start, switch, command, queue and activity APIs.
    pub handle: Handle,
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl Service {
    /// Install the chat supervisor and native tmux launcher without starting an agent yet.
    ///
    /// # Errors
    /// Returns an error when driver.json cannot be published.
    pub async fn start(
        settings: Settings,
        agent: agent::Handle,
        console: watch::Receiver<Option<ConsoleHandles>>,
    ) -> Result<Self, Error> {
        let launcher = Arc::new(tui::TmuxTui::new(
            settings.clone(),
            agent.clone(),
            console.clone(),
        ));
        Self::start_with_config(settings, agent, console, launcher, Config::default()).await
    }
    /// Install G5b's launcher and optionally shorten protocol timers for tests.
    ///
    /// # Errors
    /// Returns invalid timer/threshold settings or driver.json publication failures.
    pub async fn start_with_config(
        settings: Settings,
        agent: agent::Handle,
        console: watch::Receiver<Option<ConsoleHandles>>,
        launcher: Arc<dyn TuiLauncher>,
        config: Config,
    ) -> Result<Self, Error> {
        if config.retry_interval.is_zero()
            || config.max_crashes == 0
            || config.restart_initial.is_zero()
        {
            return Err(Error::Message(
                "invalid driver supervisor configuration".into(),
            ));
        }
        let initial = Snapshot {
            mode: LockState::None,
            busy: false,
            session_id: None,
            queued: 0,
            status: AgentStatus::Stopped,
            error: None,
            last_stop: None,
        };
        let (snapshot, view) = watch::channel(initial.clone());
        let (activity, _) = broadcast::channel(512);
        let (tx, rx) = mpsc::channel(128);
        let (notice_tx, notice_rx) = mpsc::channel(512);
        let (lines, line_rx) = mpsc::unbounded_channel();
        let (stop, stopping) = watch::channel(false);
        let handle = Handle {
            agent: agent.clone(),
            uploads: crate::uploads::Downloader::new(
                agent.clone(),
                settings.workdir.clone(),
                settings.agent_env_file.clone(),
            ),
            tx,
            snapshot: view,
            activity: activity.clone(),
            seats: agent.seats(),
            credentials: agent.credentials(),
            binding: agent.subscribe_binding(),
            scrub_timeout: config.scrub_timeout,
        };
        let mut actor = Actor {
            settings,
            agent: agent.clone(),
            launcher,
            config,
            console,
            console_open: true,
            snapshot,
            view: initial,
            activity,
            queue: VecDeque::new(),
            current: None,
            last_start: None,
            pending: None,
            stop_waiters: Vec::new(),
            work: None,
            work_cancel: None,
            tui_owned: false,
            identity: None,
            notice_tx,
            next_id: 0,
            crashes: VecDeque::new(),
            restart_at: None,
            failure_report: None,
            console_turn: None,
            released: None,
            lines,
            opencode: OpenCode::default(),
            halted: false,
            driver_failed: false,
            tui_idle: None,
            deferred: None,
            next: None,
            waiting: false,
            latest_switch: None,
        };
        actor
            .settle(DriverMode::None)
            .await
            .map_err(|e| Error::Message(e.to_string()))?;
        agent.set_command_handler(Arc::new(handle.clone()));
        agent
            .seats()
            .set_stop_hook(Arc::new(StopBridge(handle.tx.clone())));
        let task = tokio::spawn(actor.run(rx, notice_rx, line_rx, stopping));
        Ok(Self {
            handle,
            stop,
            task: Some(task),
        })
    }
    /// Stop both agent owners before ending the owner task; credentials are G4b's concern.
    pub async fn shutdown(mut self) {
        let _ = self.handle.stop_agents().await;
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

struct Prepared {
    binding: ThreadBinding,
    /// `None`: the model needs no account (OS5d-1 D5).
    activation: Option<Activation>,
    environment: Environment,
    start: Value,
    resumed: bool,
}
impl Prepared {
    fn session(&self) -> Option<&str> {
        self.start["session"].as_str()
    }
    fn outcome(&self) -> StartOutcome {
        StartOutcome {
            agent: self.binding.agent.clone(),
            session_id: self.session().map(str::to_owned),
            resumed: self.resumed,
            already_running: false,
        }
    }
}
struct Instance {
    id: u64,
    process: process::Process,
    /// `None`: the model needs no account (OS5d-1 D5).
    activation: Option<Activation>,
    agent: String,
    session_id: Option<String>,
    busy: bool,
    turn: Option<String>,
    stopping: bool,
    /// Approval ids this driver instance raised and has not resolved (AG6a contract: a decision
    /// for any other id is dropped, never applied).
    approvals: HashSet<String>,
}
enum Reply {
    Start(oneshot::Sender<Result<StartOutcome, StartError>>),
    Command(oneshot::Sender<CommandResult>),
    Auto,
    Restart {
        reply: oneshot::Sender<CommandResult>,
        seq: u64,
        generation: u64,
    },
}
impl Reply {
    /// A later switch took this one's place.
    fn replaced(self) {
        match self {
            Self::Command(tx) | Self::Restart { reply: tx, .. } => {
                let _ = tx.send(CommandResult::skipped(REPLACED));
            }
            Self::Start(tx) => {
                let _ = tx.send(Err(StartError::Cancelled));
            }
            Self::Auto => {}
        }
    }
    fn complete(self, result: Result<StartOutcome, StartError>) {
        match self {
            Self::Start(tx) => {
                let _ = tx.send(result);
            }
            Self::Command(tx) | Self::Restart { reply: tx, .. } => {
                let _ = tx.send(result.map_or_else(
                    |e| CommandResult::failed(&e.to_string()),
                    |_| CommandResult::ok(),
                ));
            }
            Self::Auto => {}
        }
    }
}
struct Pending {
    to: DriverMode,
    /// The settled driver the transfer started from; a failed console switch returns to it.
    from: DriverMode,
    reply: Reply,
    interrupt: bool,
}
struct Released {
    to: DriverMode,
    seq: u64,
    generation: u64,
}
enum Work {
    Chat(Box<process::Spawned>),
    Console(Box<Prepared>),
    TuiStopped,
    Released,
}
struct Actor {
    settings: Settings,
    agent: agent::Handle,
    launcher: Arc<dyn TuiLauncher>,
    config: Config,
    console: watch::Receiver<Option<ConsoleHandles>>,
    console_open: bool,
    snapshot: watch::Sender<Snapshot>,
    view: Snapshot,
    activity: broadcast::Sender<Activity>,
    queue: VecDeque<Value>,
    current: Option<Instance>,
    last_start: Option<StartOutcome>,
    pending: Option<Pending>,
    stop_waiters: Vec<oneshot::Sender<CommandResult>>,
    work: Option<tokio::task::JoinHandle<Result<Work, StartError>>>,
    work_cancel: Option<watch::Sender<bool>>,
    tui_owned: bool,
    identity: Option<(String, Option<String>)>,
    notice_tx: mpsc::Sender<process::Notice>,
    next_id: u64,
    crashes: VecDeque<Instant>,
    restart_at: Option<Instant>,
    failure_report: Option<Value>,
    console_turn: Option<String>,
    released: Option<Released>,
    /// The lines of the driver behind OpenCode's terminal.
    lines: mpsc::UnboundedSender<Value>,
    opencode: OpenCode,
    /// The release barrier (stop, scrub, handover, shutdown) stopped the agent; only an explicit
    /// start, switch or restart runs it again, never a chat message.
    halted: bool,
    /// `driver_failed` was reported; a chat message does not restart past it.
    driver_failed: bool,
    /// Set by a console-to-chat transfer once the console's turn has ended and its TUI is being
    /// stopped; until then the transfer only waits and a switch back to the console cancels it.
    tui_idle: Option<Arc<AtomicBool>>,
    /// A switch to the console that waits for the console to be ready (OS5c-3 D5).
    deferred: Option<Deferred>,
    /// A switch that came while another transfer was being carried out; it runs once that one
    /// settles (OS5c-3 D1: the last click wins).
    next: Option<Requested>,
    /// The agent window says that a switch to the console waits for the chat's turn.
    waiting: bool,
    /// The thread and relay `seq` of the latest switch command taken (`seq` counts per thread).
    latest_switch: Option<(Option<String>, u64)>,
}

/// A person's switch request held by the supervisor.
struct Requested {
    to: DriverMode,
    interrupt: bool,
    reply: oneshot::Sender<CommandResult>,
}
struct Deferred {
    request: Requested,
    until: Instant,
}
/// The reply to a switch request that a later one took the place of.
const REPLACED: &str = "replaced by a later switch";

/// What threadd keeps about an OpenCode thread between its starts (OS5c-2 D4, D5).
#[derive(Default)]
struct OpenCode {
    /// The openings of the console this process has seen, by their id.
    openings: HashMap<String, Opening>,
    /// The model in force, when it was changed since the binding named one.
    model: Option<ModelInForce>,
    /// The terminal's agent works.
    busy: bool,
    activation: Option<Activation>,
}
#[derive(Default)]
struct Opening {
    events: HashSet<String>,
    /// The driver said that it has sent everything.
    closed: bool,
}
struct ModelInForce {
    /// The binding's generation, model and effort when the change came: a later binding wins.
    over: (u64, String, Option<String>),
    model: String,
    effort: Option<String>,
}
impl OpenCode {
    /// Keep what a driver line says about an opening of the console.
    fn note(&mut self, message: &Value, binding: Option<&ThreadBinding>) {
        if let Some(id) = message["console"].as_str() {
            let opening = self.openings.entry(id.to_owned()).or_default();
            if message["t"] == "console_closed" {
                opening.closed = true;
            } else if let Some(event) = message["event"]["event_id"].as_str() {
                opening.events.insert(event.to_owned());
            }
        }
        let event = &message["event"];
        if event["kind"] == "system"
            && matches!(
                event["data"]["code"].as_str(),
                Some("model.changed" | "model.refused")
            )
            && let Some(model) = event["data"]["model"].as_str()
            && let Some(binding) = binding.filter(|b| b.agent == "opencode")
        {
            let effort = event["data"]["effort"].as_str().map(str::to_owned);
            self.choose(binding, model.to_owned(), effort);
        }
    }
    fn choose(&mut self, binding: &ThreadBinding, model: String, effort: Option<String>) {
        self.model = Some(ModelInForce {
            over: (
                binding.generation,
                binding.model.clone(),
                binding.effort.clone(),
            ),
            model,
            effort,
        });
    }
    /// For the driver's `start`: the openings whose events wait here for the core, and those the core
    /// has. The driver reads every other one it finds in the thread's home again.
    fn consoles(&self, outbox: &crate::outbox::Outbox) -> Value {
        let of = |wanted: Delivery| -> Vec<&String> {
            self.openings
                .iter()
                .filter(|(_, o)| o.closed && outbox.delivery(&o.events) == wanted)
                .map(|(id, _)| id)
                .collect()
        };
        json!({"held":of(Delivery::Waiting),"delivered":of(Delivery::Done)})
    }
    fn model(&self, binding: &ThreadBinding) -> (String, Option<String>) {
        self.model
            .as_ref()
            .filter(|m| {
                m.over.0 == binding.generation
                    && m.over.1 == binding.model
                    && m.over.2 == binding.effort
            })
            .map_or_else(
                || (binding.model.clone(), binding.effort.clone()),
                |m| (m.model.clone(), m.effort.clone()),
            )
    }
}

impl Actor {
    async fn run(
        mut self,
        mut input: mpsc::Receiver<Input>,
        mut notices: mpsc::Receiver<process::Notice>,
        mut lines: mpsc::UnboundedReceiver<Value>,
        mut stopping: watch::Receiver<bool>,
    ) {
        let mut hooks = self.agent.subscribe_hooks();
        let mut ticker = tokio::time::interval(self.config.retry_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut exiting = false;
        loop {
            let launcher = self.launcher.clone();
            tokio::select! {
                biased;
                ()=crate::cancelled(&mut stopping),if !exiting=>{exiting=true;self.halted=true;self.stop(Reply::Auto).await;},
                Some(request)=input.recv(),if !exiting=>self.input(request).await,
                Some(notice)=notices.recv()=>self.notice(notice).await,
                Some(line)=lines.recv()=>self.console_line(line).await,
                result=finish_work(&mut self.work),if self.work.is_some()=>{
                    // A console that has ended sent its last lines before: the chat starts after them.
                    while let Ok(line)=lines.try_recv() {self.console_line(line).await;}
                    if matches!(result,Ok(Work::TuiStopped)) {
                        while let Ok(hook)=hooks.try_recv() {self.hook(&hook);}
                    }
                    self.work.take();self.work_cancel.take();self.work_finished(result).await;
                },
                ended=launcher.exited(),if self.view.mode==LockState::Console && self.work.is_none()=> {
                    if ended.is_ok() {self.begin(DriverMode::Chat,Reply::Auto,false).await;}
                    else {tracing::warn!("console process observation failed");tokio::time::sleep(self.config.retry_interval).await;}
                },
                hook=hooks.recv()=>match hook {
                    Ok(hook)=>self.hook(&hook),
                    Err(broadcast::error::RecvError::Lagged(_))=>tracing::warn!("supervisor hook subscriber lagged"),
                    Err(broadcast::error::RecvError::Closed)=>{},
                },
                change=self.console.changed(),if self.console_open=>{
                    if change.is_err(){self.console_open=false;}
                    else {
                        self.mark().await;
                        if matches!(self.view.mode,LockState::None|LockState::Chat) {let _=self.launcher.placeholder().await;}
                    }
                },
                _=ticker.tick()=>{
                    self.drain();self.advance().await;
                    if let Some(report)=self.failure_report.clone()
                        && self.agent.send_relay(report).is_ok(){self.failure_report=None;}
                },
            }
            if !exiting {
                self.follow_up().await;
            }
            self.publish();
            if exiting && self.current.is_none() && self.work.is_none() {
                return;
            }
        }
    }
    fn publish(&mut self) {
        self.view.queued = self.queue.len();
        self.view.busy = self.current.as_ref().is_some_and(|c| c.busy) || self.opencode.busy;
        self.view.session_id = self.agent.archive().tracked().map(|s| s.session_id);
        self.snapshot.send_replace(self.view.clone());
    }
    async fn input(&mut self, request: Input) {
        match request {
            Input::Start(reply) => match transition(self.view.mode, Request::Start) {
                Transition::Stay => {
                    if let Some(mut result) = self.last_start.clone() {
                        result.already_running = true;
                        let _ = reply.send(Ok(result));
                    } else {
                        let _ = reply.send(Err(StartError::Busy));
                    }
                }
                Transition::Busy => {
                    let _ = reply.send(Err(StartError::Busy));
                }
                Transition::Begin(to) => {
                    self.crashes.clear();
                    self.failure_report = None;
                    self.begin(to, Reply::Start(reply), false).await;
                }
            },
            Input::Switch(to, interrupt, reply) => self.switch(to, interrupt, reply).await,
            Input::Stop(reply) => {
                self.halted = true;
                self.stop(Reply::Command(reply)).await;
            }
            Input::Drain(reply) => {
                self.drain();
                let _ = reply.send(CommandResult::ok());
            }
            Input::Command(command, reply) => self.command(command, reply).await,
            Input::RestartAcknowledged(seq, generation) => {
                if self
                    .released
                    .as_ref()
                    .is_some_and(|r| r.seq == seq && r.generation == generation)
                    && let Some(released) = self.released.take()
                {
                    if let Some(binding) = self.agent.binding() {
                        self.agent
                            .credentials()
                            .input(crate::credentials::Input::Binding(
                                binding.fields.generation,
                            ))
                            .await;
                    }
                    self.begin(released.to, Reply::Auto, false).await;
                }
            }
        }
    }
    /// The current binding is a loop run (unattended, always autonomous, no console).
    fn is_loop_run(&self) -> bool {
        self.agent
            .binding()
            .is_some_and(|binding| binding.fields.is_loop_run())
    }
    async fn switch(
        &mut self,
        to: DriverMode,
        interrupt: bool,
        reply: oneshot::Sender<CommandResult>,
    ) {
        // A newer switch takes the place of one that waits for the console or for a transfer.
        if let Some(deferred) = self.deferred.take() {
            let _ = deferred
                .request
                .reply
                .send(CommandResult::skipped(REPLACED));
        }
        if let Some(next) = self.next.take() {
            let _ = next.reply.send(CommandResult::skipped(REPLACED));
        }
        if to == DriverMode::Console && self.is_loop_run() {
            self.refuse(
                to,
                "a loop run has no console; its run drives the agent",
                reply,
            );
            return;
        }
        if to == DriverMode::Console && !self.launcher.available() {
            // A machine's first seconds: the console comes up shortly (OS5c-3 D5).
            self.deferred = Some(Deferred {
                request: Requested {
                    to,
                    interrupt,
                    reply,
                },
                until: Instant::now() + self.config.console_wait,
            });
            return;
        }
        if let LockState::Switching { to: target } = self.view.mode {
            if self.waits_for_turn() {
                if target == to {
                    self.replace_waiting(interrupt, reply);
                    return;
                }
                if self.pending.as_ref().is_some_and(|p| p.from == to)
                    && (target == DriverMode::Console || self.queue.is_empty())
                {
                    self.cancel_waiting(to, interrupt, reply).await;
                    return;
                }
            }
            // Another transfer is being carried out: this one runs once it settles. (A console
            // turn's transfer back to chat for a queued message delivers it first.)
            self.next = Some(Requested {
                to,
                interrupt,
                reply,
            });
            return;
        }
        match transition(self.view.mode, Request::Switch(to)) {
            Transition::Stay => {
                let _ = reply.send(CommandResult::ok());
            }
            Transition::Busy => self.refuse(to, "driver lock busy", reply),
            Transition::Begin(DriverMode::None) => self.stop(Reply::Command(reply)).await,
            Transition::Begin(to) => self.begin(to, Reply::Command(reply), interrupt).await,
        }
    }
    /// A switch someone asked for and threadd refused says why in the chat (OS5c-3 D5), as one
    /// that failed later does.
    fn refuse(&self, to: DriverMode, reason: &str, reply: oneshot::Sender<CommandResult>) {
        let from = match self.view.mode {
            LockState::None => DriverMode::None,
            LockState::Chat => DriverMode::Chat,
            LockState::Console => DriverMode::Console,
            LockState::Switching { .. } => {
                self.pending.as_ref().map_or(DriverMode::None, |p| p.from)
            }
        };
        let text = format!("Could not switch to {}: {reason}.", to.as_str());
        self.event(
            "system",
            "system",
            json!({"code":"driver.switch.failed","to":to,"from":from,"reason":reason,"text":text}),
            None,
        );
        let _ = reply.send(CommandResult::failed(reason));
    }
    /// The transfer under way only waits for a turn to end: a chat-to-console switch for the
    /// chat's turn, or a console-to-chat switch for the console's. Nothing has been stopped yet.
    fn waits_for_turn(&self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        if !matches!(pending.reply, Reply::Command(_) | Reply::Auto) {
            return false;
        }
        match (pending.from, pending.to) {
            (DriverMode::Chat, DriverMode::Console) => self.waits_for_chat_turn(),
            (DriverMode::Console, DriverMode::Chat) => {
                self.work.is_some()
                    && self
                        .tui_idle
                        .as_ref()
                        .is_some_and(|idle| !idle.load(Ordering::SeqCst))
            }
            _ => false,
        }
    }
    /// A switch to the console waits for the chat driver's turn to end.
    fn waits_for_chat_turn(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| {
            p.to == DriverMode::Console && matches!(p.reply, Reply::Command(_) | Reply::Auto)
        }) && self.work.is_none()
            && self.current.as_ref().is_some_and(|c| c.busy && !c.stopping)
    }
    /// The same switch again while it waits for the turn: the newer request takes its place.
    fn replace_waiting(&mut self, interrupt: bool, reply: oneshot::Sender<CommandResult>) {
        let Some(pending) = &mut self.pending else {
            let _ = reply.send(CommandResult::ok());
            return;
        };
        std::mem::replace(&mut pending.reply, Reply::Command(reply)).replaced();
        if interrupt && !pending.interrupt {
            pending.interrupt = true;
            if let Some(c) = &self.current
                && c.busy
            {
                let _ = c.process.send(json!({"t":"interrupt"}));
            }
        }
    }
    /// A switch back to where the agent is, while a transfer away only waits for the turn: the
    /// transfer is cancelled and the agent stays (OS5c-3 D1).
    async fn cancel_waiting(
        &mut self,
        to: DriverMode,
        interrupt: bool,
        reply: oneshot::Sender<CommandResult>,
    ) {
        if to == DriverMode::Console {
            if let Some(cancel) = self.work_cancel.take() {
                cancel.send_replace(true);
            }
            let result = match self.work.take() {
                Some(work) => work.await.unwrap_or(Err(StartError::Unavailable)),
                None => Err(StartError::Cancelled),
            };
            self.tui_idle = None;
            if !matches!(result, Err(StartError::Cancelled)) {
                // The console's turn ended as the request came and its TUI has stopped: the
                // transfer goes on, and this switch runs after it.
                self.work_finished(result).await;
                self.next = Some(Requested {
                    to,
                    interrupt,
                    reply,
                });
                return;
            }
        }
        if let Some(pending) = self.pending.take() {
            pending.reply.replaced();
        }
        self.view.mode = to.into();
        self.view.status = AgentStatus::Running;
        self.view.error = None;
        let _ = reply.send(CommandResult::ok());
        self.drain();
    }
    /// After every input: a switch that waited for the console goes on (or is refused after
    /// the wait), a switch held behind a transfer runs once it settles, and the agent window says
    /// whether a switch waits for the chat's turn.
    async fn follow_up(&mut self) {
        if let Some(deferred) = self.deferred.take() {
            if self.launcher.available() {
                let Requested {
                    to,
                    interrupt,
                    reply,
                } = deferred.request;
                self.switch(to, interrupt, reply).await;
            } else if Instant::now() >= deferred.until {
                self.refuse(
                    deferred.request.to,
                    "console switch not available",
                    deferred.request.reply,
                );
            } else {
                self.deferred = Some(deferred);
            }
        }
        if self.pending.is_none()
            && self.work.is_none()
            && !matches!(self.view.mode, LockState::Switching { .. })
            && let Some(next) = self.next.take()
        {
            self.switch(next.to, next.interrupt, next.reply).await;
        }
        let waiting = self.waits_for_chat_turn();
        if waiting != self.waiting {
            self.waiting = waiting;
            self.agent.state.set_console_waiting(waiting);
            // Once the turn has ended the console starts in the window: leave it to the launch.
            if waiting
                || self
                    .pending
                    .as_ref()
                    .is_none_or(|p| p.to != DriverMode::Console)
            {
                let _ = self.launcher.placeholder().await;
            }
        }
    }
    async fn command(&mut self, command: DriverCommand, reply: oneshot::Sender<CommandResult>) {
        let wire = match command.body {
            DriverCommandBody::Send {
                text,
                refs,
                attachments,
                interrupt,
                plan,
            } => {
                if plan && self.is_loop_run() {
                    let _ = reply.send(CommandResult::failed("a loop run does not plan"));
                    return;
                }
                if plan
                    && self
                        .identity
                        .as_ref()
                        .is_some_and(|(agent, _)| agent != "claude")
                {
                    let _ = reply.send(CommandResult::failed("unsupported"));
                    return;
                }
                let mut attachments: Vec<_> = attachments
                    .into_iter()
                    .map(|a| serde_json::to_value(a).unwrap_or(Value::Null))
                    .collect();
                attachments.extend(refs.into_iter().map(|name| json!({"name":name})));
                let mut wire =
                    json!({"t":"send","text":text,"attachments":attachments,"interrupt":interrupt});
                if plan {
                    wire["plan"] = true.into();
                }
                // No driver runs (the user chose none, or a switch fell through): the message
                // starts chat rather than being dropped. Before the first start it waits for G6's
                // start. The release barrier and a reported driver_failed keep the agent stopped.
                if self.view.mode == LockState::None && !self.halted && !self.driver_failed {
                    self.queue.push_back(wire);
                    let _ = reply.send(CommandResult::ok());
                    if self.last_start.is_some() {
                        self.begin(DriverMode::Chat, Reply::Auto, false).await;
                    }
                    return;
                }
                if matches!(
                    self.view.mode,
                    LockState::Console | LockState::Switching { .. }
                ) || self.view.mode == LockState::Chat && !self.queue.is_empty()
                {
                    self.queue.push_back(wire);
                    let _ = reply.send(CommandResult::ok());
                    if self.view.mode == LockState::Console {
                        self.begin(DriverMode::Chat, Reply::Auto, false).await;
                    }
                    self.drain();
                    return;
                }
                wire
            }
            DriverCommandBody::SwitchDriver { to, interrupt } => {
                // A switch older than one already taken (a lower relay `seq`; local requests
                // have none) lost to it: the last click wins.
                if command.seq != 0 {
                    let thread = self.agent.binding().map(|b| b.fields.thread.clone());
                    if let Some((last_thread, last)) = &self.latest_switch
                        && *last_thread == thread
                        && command.seq < *last
                    {
                        let _ = reply.send(CommandResult::skipped(REPLACED));
                        return;
                    }
                    self.latest_switch = Some((thread, command.seq));
                }
                let to = match to.as_str() {
                    "chat" => DriverMode::Chat,
                    "console" => DriverMode::Console,
                    "none" => DriverMode::None,
                    _ => {
                        let _ = reply.send(CommandResult::failed("invalid driver mode"));
                        return;
                    }
                };
                self.switch(to, interrupt, reply).await;
                return;
            }
            DriverCommandBody::RestartDriver { .. } => {
                let to = match self.view.mode {
                    LockState::None | LockState::Chat => DriverMode::Chat,
                    LockState::Console => DriverMode::Console,
                    LockState::Switching { .. } => {
                        let _ = reply.send(CommandResult::failed("driver lock busy"));
                        return;
                    }
                };
                self.begin(
                    to,
                    Reply::Restart {
                        reply,
                        seq: command.seq,
                        generation: command.generation,
                    },
                    false,
                )
                .await;
                return;
            }
            DriverCommandBody::SetPermissionMode { mode } => {
                if mode != "autonomous" && self.is_loop_run() {
                    let _ = reply.send(CommandResult::failed("a loop run is always autonomous"));
                    return;
                }
                if self
                    .identity
                    .as_ref()
                    .is_some_and(|(agent, _)| agent != "claude")
                {
                    let _ = reply.send(CommandResult::failed("unsupported"));
                    return;
                }
                if !matches!(mode.as_str(), "ask" | "autonomous" | "auto") {
                    let _ = reply.send(CommandResult::failed("invalid permission mode"));
                    return;
                }
                json!({"t":"set_permission_mode","mode":mode})
            }
            DriverCommandBody::SetModel {
                model,
                effort,
                fast,
            } => {
                if self.is_loop_run() {
                    let _ = reply.send(CommandResult::failed(
                        "a loop run's model is fixed by its run",
                    ));
                    return;
                }
                if model.trim().is_empty() || effort.as_deref().is_some_and(|e| !valid_effort(e)) {
                    let _ = reply.send(CommandResult::failed("invalid model"));
                    return;
                }
                if fast
                    && self
                        .identity
                        .as_ref()
                        .is_some_and(|(agent, _)| agent != "claude")
                {
                    let _ = reply.send(CommandResult::failed("unsupported"));
                    return;
                }
                if self.view.mode == LockState::Console
                    && let Some(binding) = self.agent.binding().map(|b| b.fields)
                    && binding.agent == "opencode"
                {
                    // Chosen on the thread while the terminal has the agent: the chat starts with it.
                    self.opencode.choose(&binding, model, effort);
                    let _ = reply.send(CommandResult::ok());
                    return;
                }
                let mut wire = json!({"t":"set_model","model":model,"fast":fast});
                if let Some(effort) = effort {
                    wire["effort"] = effort.into();
                }
                wire
            }
            DriverCommandBody::Interrupt => json!({"t":"interrupt"}),
            DriverCommandBody::Approve {
                approval_id,
                decision,
                message,
            } => {
                if !matches!(decision.as_str(), "allow_once" | "allow_thread" | "deny") {
                    let _ = reply.send(CommandResult::failed("invalid approval decision"));
                    return;
                }
                // Only an approval the current driver instance raised and has not resolved is
                // applied, and only once; any other id is dropped.
                if !self
                    .current
                    .as_mut()
                    .is_some_and(|c| c.approvals.remove(&approval_id))
                {
                    let _ = reply.send(CommandResult::skipped("unknown approval"));
                    return;
                }
                let mut wire = json!({"t":"approve","approval_id":approval_id,"decision":decision});
                if let Some(message) = message {
                    wire["message"] = message.into();
                }
                wire
            }
            DriverCommandBody::ScrubCredentials | DriverCommandBody::Stop => {
                let _ = reply.send(CommandResult::failed("release barrier required"));
                return;
            }
            DriverCommandBody::RefreshCredentials => {
                // Answered before the actor (`command_before_ack`); never queued here.
                let _ = reply.send(CommandResult::ok());
                return;
            }
        };
        let sending = wire["t"] == "send";
        // A Stop or an approval decision also reaches the chat's driver while a switch waits for
        // its turn to end: they help the turn end (OS5c-3 D1).
        let helps_turn = matches!(wire["t"].as_str(), Some("interrupt" | "approve"))
            && matches!(self.view.mode, LockState::Switching { .. })
            && self.current.as_ref().is_some_and(|c| !c.stopping);
        let result = if (self.view.mode == LockState::Chat || helps_turn)
            && self.current.as_mut().is_some_and(|c| {
                if c.process.send(wire).is_err() {
                    return false;
                }
                if sending {
                    c.busy = true;
                }
                true
            }) {
            CommandResult::ok()
        } else {
            CommandResult::failed("chat driver not available")
        };
        let _ = reply.send(result);
    }
    async fn begin(&mut self, to: DriverMode, reply: Reply, interrupt: bool) {
        if to != DriverMode::None && !matches!(reply, Reply::Auto) {
            // An explicit start, switch or restart lifts the barrier and the failure stop.
            self.halted = false;
            self.driver_failed = false;
        }
        let from = match self.view.mode {
            LockState::None => DriverMode::None,
            LockState::Chat => DriverMode::Chat,
            LockState::Console => DriverMode::Console,
            LockState::Switching { .. } => {
                self.pending.as_ref().map_or(DriverMode::None, |p| p.from)
            }
        };
        self.view.mode = LockState::Switching { to };
        self.view.status = AgentStatus::Starting;
        self.view.error = None;
        self.pending = Some(Pending {
            to,
            from,
            reply,
            interrupt,
        });
        if interrupt
            && let Some(c) = &self.current
            && c.busy
        {
            let _ = c.process.send(json!({"t":"interrupt"}));
        }
        self.advance().await;
    }
    async fn stop(&mut self, reply: Reply) {
        if let Some(deferred) = self.deferred.take() {
            let _ = deferred
                .request
                .reply
                .send(CommandResult::skipped("the agent was stopped"));
        }
        if let Some(next) = self.next.take() {
            let _ = next
                .reply
                .send(CommandResult::skipped("the agent was stopped"));
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.to == DriverMode::None)
        {
            if let Reply::Command(tx) = reply {
                self.stop_waiters.push(tx);
            }
            return;
        }
        if let Some(cancel) = self.work_cancel.take() {
            cancel.send_replace(true);
        }
        if let Some(work) = self.work.take()
            && let Ok(Ok(Work::Chat(mut spawned))) = work.await
        {
            let _ = spawned.child.kill().await;
        }
        if let Some(pending) = self.pending.take() {
            pending.reply.complete(Err(StartError::Cancelled));
        }
        self.restart_at = None;
        self.released = None;
        self.failure_report = None;
        if self.current.is_none() && !self.tui_owned {
            self.queue.clear();
            self.view.status = AgentStatus::Stopped;
            self.view.error = None;
            let result = if self.view.mode != LockState::None {
                self.settle(DriverMode::None)
                    .await
                    .map(|()| self.empty_outcome())
            } else {
                Ok(self.empty_outcome())
            };
            reply.complete(result);
            return;
        }
        self.begin(DriverMode::None, reply, true).await;
    }
    async fn advance(&mut self) {
        let Some(pending) = &self.pending else {
            return;
        };
        if self.work.is_some() || self.restart_at.is_some_and(|at| at > Instant::now()) {
            return;
        }
        self.restart_at = None;
        if let Some(current) = &mut self.current {
            if !current.stopping && (!current.busy || pending.to == DriverMode::None) {
                current.stopping = true;
                current.process.stop();
            }
            return;
        }
        let to = pending.to;
        let release = matches!(pending.reply, Reply::Restart { .. });
        if to == DriverMode::None && !self.tui_owned {
            self.finished_none().await;
            return;
        }
        let settings = self.settings.clone();
        let agent = self.agent.clone();
        let config = self.config.clone();
        let launcher = self.launcher.clone();
        let stop_tui = self.tui_owned;
        let interrupt = pending.interrupt;
        let consoles = self.opencode.consoles(&self.agent.outbox);
        let model = self.agent.binding().map(|b| self.opencode.model(&b.fields));
        let lines = self.lines.clone();
        if to == DriverMode::Console && !release {
            self.tui_owned = true;
        }
        let idle = Arc::new(AtomicBool::new(false));
        self.tui_idle = (stop_tui && to == DriverMode::Chat && !release).then(|| idle.clone());
        self.view.error = None;
        let (cancel, mut cancelled) = watch::channel(false);
        self.work_cancel = Some(cancel);
        self.work = Some(tokio::spawn(async move {
            if stop_tui {
                // Once the TUI has been told to exit (`idle`), a cancel no longer stops the
                // transfer: it completes, and the request behind the cancel runs after it.
                let committed = idle.clone();
                let cancel = async {
                    crate::cancelled(&mut cancelled).await;
                    if committed.load(Ordering::SeqCst) {
                        std::future::pending::<()>().await;
                    }
                };
                tokio::select! {
                    ()=cancel=>return Err(StartError::Cancelled),
                    result=async {
                        if to==DriverMode::Chat || release {launcher.wait_idle_committing(interrupt,idle.clone()).await.map_err(|_|StartError::Console)?;}
                        idle.store(true,Ordering::SeqCst);
                        tokio::time::timeout(config.stop_timeout+config.term_timeout,launcher.stop()).await
                            .map_err(|_|StartError::Console)?.map_err(|_|StartError::Console)
                    }=>result?,
                }
                return Ok(Work::TuiStopped);
            }
            if to == DriverMode::None {
                return Ok(Work::TuiStopped);
            }
            if release {
                let seats = agent.seats();
                let result = tokio::select! {
                    ()=crate::cancelled(&mut cancelled)=>return Err(StartError::Cancelled),
                    result=seats.scrub_stopped(config.scrub_timeout)=>result,
                };
                if let Some(error) = result.error {
                    return Err(StartError::Scrub(error));
                }
                return Ok(Work::Released);
            }
            let prepared = tokio::select! {
                ()=crate::cancelled(&mut cancelled)=>return Err(StartError::Cancelled),
                prepared=prepare(&settings,&agent,&config)=>prepared?,
            };
            let mut prepared = prepared;
            let opencode = prepared.binding.agent == "opencode";
            if opencode {
                prepared.start["consoles"] = consoles;
                if let Some((model, effort)) = model {
                    prepared.start["model"] = model.into();
                    prepared.start["effort"] = effort.into();
                }
                if prepared.start["effort"].is_null()
                    && let Some(start) = prepared.start.as_object_mut()
                {
                    start.remove("effort");
                }
            }
            if to == DriverMode::Console {
                // Claude starts the thread's own session id when nothing exists to resume yet
                // (a switch before the first turn), and OpenCode's driver creates one; Codex has
                // no id until its first chat turn.
                if prepared.binding.agent == "codex" && !prepared.resumed {
                    return Err(StartError::ConsoleNeedsConversation);
                }
                // Only OpenCode starts without a conversation, and without an account.
                if !opencode
                    && (prepared.outcome().session_id.is_none() || prepared.activation.is_none())
                {
                    return Err(StartError::InvalidBinding);
                }
                let driver = opencode.then(|| {
                    prepared.start["console"] = uuid::Uuid::new_v4().to_string().into();
                    ConsoleDriver {
                        start: prepared.start.clone(),
                        lines,
                    }
                });
                let start = TuiStart {
                    binding: prepared.binding.clone(),
                    session_id: prepared.outcome().session_id,
                    resume: prepared.resumed,
                    cwd: settings.data_root.join("workspace"),
                    activation: prepared.activation.clone(),
                    environment: process::public_environment(&settings)?,
                    secrets: prepared.environment.clone(),
                    driver,
                };
                tokio::select! {
                    ()=crate::cancelled(&mut cancelled)=>return Err(StartError::Cancelled),
                    result=launcher.start(start)=>result.map_err(|error| match error {
                        Error::ConsoleNotOpened(why)=>StartError::ConsoleNotOpened(why),
                        _=>StartError::Console,
                    })?,
                }
                Ok(Work::Console(Box::new(prepared)))
            } else {
                process::spawn(&settings, &agent, prepared, &config, cancelled)
                    .await
                    .map(|s| Work::Chat(Box::new(s)))
            }
        }));
    }
    async fn work_finished(&mut self, result: Result<Work, StartError>) {
        match result {
            Ok(Work::Chat(mut spawned)) => {
                self.tui_owned = false;
                if !binding_matches(
                    &self.agent,
                    &spawned.prepared.binding,
                    spawned.prepared.activation.as_ref(),
                    spawned.prepared.session(),
                ) {
                    // Dropping an unadopted Spawned kills only its owned child.
                    let _ = spawned.child.kill().await;
                    self.failed(StartError::BindingChanged).await;
                    return;
                }
                self.next_id += 1;
                let (process, mut prepared) = process::supervise(
                    self.next_id,
                    *spawned,
                    self.notice_tx.clone(),
                    self.config.clone(),
                );
                prepared.environment.clear();
                let outcome = prepared.outcome();
                self.identity = Some((outcome.agent.clone(), outcome.session_id.clone()));
                self.last_start = Some(outcome.clone());
                self.current = Some(Instance {
                    id: self.next_id,
                    process,
                    activation: prepared.activation,
                    agent: outcome.agent.clone(),
                    session_id: outcome.session_id.clone(),
                    busy: false,
                    turn: None,
                    stopping: false,
                    approvals: HashSet::new(),
                });
                self.view.status = AgentStatus::Running;
                self.view.error = None;
                self.halted = false;
                self.driver_failed = false;
                let result = self.settle(DriverMode::Chat).await.map(|()| outcome);
                if let Some(p) = self.pending.take() {
                    p.reply.complete(result);
                }
                self.drain();
            }
            Ok(Work::Console(mut prepared)) => {
                if !binding_matches(
                    &self.agent,
                    &prepared.binding,
                    prepared.activation.as_ref(),
                    prepared.session(),
                ) {
                    let stopped = tokio::time::timeout(
                        self.config.stop_timeout + self.config.term_timeout,
                        self.launcher.stop(),
                    )
                    .await;
                    if matches!(stopped, Ok(Ok(()))) {
                        self.tui_owned = false;
                        self.failed(StartError::BindingChanged).await;
                    } else {
                        self.failed(StartError::Console).await;
                    }
                    return;
                }
                prepared.environment.clear();
                self.tui_owned = true;
                let mut outcome = prepared.outcome();
                if outcome.agent == "opencode" {
                    // Its driver named the conversation while it opened (`session`).
                    outcome.session_id = self.agent.archive().tracked().map(|s| s.session_id);
                }
                self.opencode.activation = prepared.activation.take();
                self.identity = Some((outcome.agent.clone(), outcome.session_id.clone()));
                self.last_start = Some(outcome.clone());
                self.view.status = AgentStatus::Running;
                self.view.error = None;
                self.halted = false;
                self.driver_failed = false;
                let result = self.settle(DriverMode::Console).await.map(|()| outcome);
                if let Some(p) = self.pending.take() {
                    p.reply.complete(result);
                }
            }
            Ok(Work::TuiStopped) => {
                self.tui_owned = false;
                self.opencode.busy = false;
                self.opencode.activation = None;
                self.advance().await;
            }
            Ok(Work::Released) => {
                if let Err(error) = self.settle(DriverMode::None).await {
                    self.failed(error).await;
                    return;
                }
                if let Some(pending) = self.pending.take() {
                    if let Reply::Restart {
                        seq, generation, ..
                    } = &pending.reply
                    {
                        self.released = Some(Released {
                            to: pending.to,
                            seq: *seq,
                            generation: *generation,
                        });
                    }
                    self.view.mode = LockState::Switching { to: pending.to };
                    pending.reply.complete(Ok(self.empty_outcome()));
                }
            }
            Err(error) => self.failed(error).await,
        }
    }
    async fn failed(&mut self, error: StartError) {
        // These errors precede launcher.start, so there is no TUI to retain or stop.
        if matches!(
            error,
            StartError::NoBinding
                | StartError::Seat(_)
                | StartError::InvalidBinding
                | StartError::Skills(_)
                | StartError::AgentUnavailable(_)
                | StartError::BindingChanged
                | StartError::RestoreFailed
                | StartError::Environment
                | StartError::ConsoleNeedsConversation
                | StartError::ConsoleNotOpened(_)
        ) {
            self.tui_owned = false;
        }
        let supervised = self
            .pending
            .as_ref()
            .is_some_and(|p| matches!(p.reply, Reply::Auto | Reply::Start(_)))
            && !self.tui_owned;
        if supervised && error.retryable() {
            self.view.error = Some(error);
            self.crashed().await;
            return;
        }
        // A switch someone asked for says why it failed in the chat. A console switch that
        // never reached a TUI returns to chat, so the thread is not left without a driver.
        if let Some((from, to)) = self
            .pending
            .as_ref()
            .filter(|p| {
                (matches!(p.reply, Reply::Command(_))
                    || matches!(error, StartError::ConsoleNotOpened(_)))
                    && p.to != DriverMode::None
                    && error != StartError::Cancelled
            })
            .map(|p| (p.from, p.to))
        {
            // A console that should come back by itself after a release (`Auto`) did not: chat too.
            let alone = self
                .pending
                .as_ref()
                .is_some_and(|p| matches!(p.reply, Reply::Auto));
            let back =
                to == DriverMode::Console && (from == DriverMode::Chat || alone) && !self.tui_owned;
            let text = format!(
                "Could not switch to {}: {error}{}",
                to.as_str(),
                if back { ". Chat keeps the agent." } else { "." }
            );
            self.event("system","system",json!({"code":"driver.switch.failed","to":to,"from":from,"reason":error.to_string(),"text":text}),None);
            if back {
                if let Some(p) = self.pending.take() {
                    p.reply.complete(Err(error));
                }
                self.begin(DriverMode::Chat, Reply::Auto, false).await;
                return;
            }
        }
        self.view.status = AgentStatus::Failed;
        self.view.error = Some(error.clone());
        // A launcher error cannot certify that a TUI has stopped. Retain console ownership;
        // G5b can retry stop, and no headless child may overlap it.
        let mode = if self.tui_owned {
            DriverMode::Console
        } else {
            DriverMode::None
        };
        let _ = self.settle(mode).await;
        if supervised && error != StartError::Cancelled {
            self.report_driver_failure(&error.to_string());
        }
        if let Some(p) = self.pending.take() {
            p.reply.complete(Err(error.clone()));
        }
        for tx in self.stop_waiters.drain(..) {
            let _ = tx.send(CommandResult::failed(&error.to_string()));
        }
    }
    async fn finished_none(&mut self) {
        self.queue.clear();
        self.console_turn = None;
        self.view.status = AgentStatus::Stopped;
        self.view.error = None;
        let result = self
            .settle(DriverMode::None)
            .await
            .map(|()| self.empty_outcome());
        if let Some(p) = self.pending.take() {
            p.reply.complete(result.clone());
        }
        for tx in self.stop_waiters.drain(..) {
            let _ = tx.send(result.clone().map_or_else(
                |e| CommandResult::failed(&e.to_string()),
                |_| CommandResult::ok(),
            ));
        }
    }
    fn empty_outcome(&self) -> StartOutcome {
        self.last_start.clone().unwrap_or(StartOutcome {
            agent: String::new(),
            session_id: None,
            resumed: false,
            already_running: false,
        })
    }
    async fn notice(&mut self, notice: process::Notice) {
        match notice {
            process::Notice::Line(id, message) => {
                if self.current.as_ref().is_none_or(|c| c.id != id) {
                    return;
                }
                self.line(message).await;
            }
            process::Notice::Exit(id, report) => {
                if self.current.as_ref().is_none_or(|c| c.id != id) {
                    return;
                }
                let Some(current) = self.current.take() else {
                    return;
                };
                let _ = current.process.task.await;
                self.view.last_stop = Some(report);
                if !report.expected && !current.stopping {
                    if current.turn.is_some() || current.busy {
                        self.event(
                            "chat",
                            "turn.completed",
                            json!({"status":"failed","error":"Agent process restarted"}),
                            current.turn.as_deref(),
                        );
                    }
                    self.crashed().await;
                } else {
                    self.advance().await;
                }
            }
        }
    }
    /// A line of the driver behind OpenCode's terminal: the same lines as the chat driver's, without
    /// the chat's turn, approvals and start.
    async fn console_line(&mut self, message: Value) {
        match message["t"].as_str() {
            Some("event") => self.driver_event(&message),
            Some("console_closed") => self.opencode.note(&message, None),
            Some("session") => {
                if let Some(id) = message["session_id"].as_str() {
                    self.track("opencode", id).await;
                }
            }
            Some("state") => self.opencode.busy = message["busy"] == true,
            Some("limit") => self.limit(&message, self.opencode.activation.as_ref()),
            Some("error") if message["code"] == "console_ended" => {
                tracing::warn!("OpenCode's console ended by itself");
                self.event("system","system",json!({"code":"console.ended","text":"OpenCode's console ended by itself. Chat has the agent."}),None);
            }
            _ => {}
        }
    }
    /// Queue a driver's event for the core.
    fn driver_event(&mut self, message: &Value) {
        let mut event = message["event"].clone();
        let Some(object) = event.as_object_mut() else {
            return;
        };
        object.entry("origin").or_insert(json!("chat"));
        let file_changed = event["kind"] == "file.changed";
        if self.agent.outbox.push(event).is_err() {
            tracing::warn!("driver event refused");
        }
        let binding = self.agent.binding().map(|b| b.fields);
        self.opencode.note(message, binding.as_ref());
        if file_changed {
            self.agent.state.poke_git(crate::GitPoke::Debounced);
        }
    }
    /// The agent named its conversation.
    async fn track(&mut self, agent: &str, id: &str) {
        if self.agent.archive().track(agent, id).await.is_err() {
            tracing::warn!("driver session identity refused");
            return;
        }
        self.identity = Some((agent.to_owned(), Some(id.into())));
        if let Some(start) = &mut self.last_start {
            start.session_id = Some(id.into());
        }
        if self.write_record().is_err() {
            tracing::warn!("driver session publication failed");
        }
    }
    fn limit(&self, message: &Value, activation: Option<&Activation>) {
        let Some(signal) = message["signal"]
            .as_str()
            .filter(|signal| matches!(*signal, "limit_hit" | "window_report"))
        else {
            return;
        };
        let Some(activation) = activation else {
            return;
        };
        let limit = seat::Limit {
            signal: signal.into(),
            resets_at: message["resets_at"].as_str().and_then(|t| t.parse().ok()),
            five_hour_pct: message["five_hour_pct"].as_f64(),
            weekly_pct: message["weekly_pct"].as_f64(),
        };
        let _ = activation.report_limit(&self.agent, limit);
    }
    async fn line(&mut self, message: Value) {
        match message["t"].as_str() {
            Some("event") => {
                let event = &message["event"];
                // What the driver recovers of a console is no turn of the chat.
                if let Some(c) = &mut self.current
                    && event["origin"] != "console"
                {
                    match event["kind"].as_str() {
                        Some("turn.started") => {
                            c.turn = event["turn"].as_str().map(str::to_owned);
                            c.busy = true;
                        }
                        Some("turn.completed") => {
                            c.turn = None;
                        }
                        Some("approval.requested") => {
                            if let Some(id) = event["data"]["approval_id"].as_str() {
                                c.approvals.insert(id.to_owned());
                            }
                        }
                        Some("approval.resolved") => {
                            if let Some(id) = event["data"]["approval_id"].as_str() {
                                c.approvals.remove(id);
                            }
                        }
                        _ => {}
                    }
                }
                self.driver_event(&message);
            }
            Some("console_closed") => self.opencode.note(&message, None),
            Some("session") => {
                if let Some(id) = message["session_id"].as_str()
                    && let Some(c) = &mut self.current
                {
                    let agent = c.agent.clone();
                    c.session_id = Some(id.into());
                    self.track(&agent, id).await;
                }
            }
            Some("state") => {
                if let Some(busy) = message["busy"].as_bool() {
                    if let Some(c) = &mut self.current {
                        c.busy = busy;
                    }
                    let _ = self.activity.send(Activity::ChatState { busy });
                    self.advance().await;
                }
            }
            Some("limit") => self.limit(
                &message,
                self.current.as_ref().and_then(|c| c.activation.as_ref()),
            ),
            Some("error") => {
                // Keep diagnostics useful without logging the arbitrary message (or an
                // arbitrary value smuggled into code). These are the driver's static codes.
                let code = message["code"]
                    .as_str()
                    .filter(|code| {
                        matches!(
                            *code,
                            "unsupported"
                                | "driver_error"
                                | "agent_unavailable"
                                | "agent_error"
                                | "agent_stopped"
                                | "unknown_approval"
                                | "already_started"
                                | "not_started"
                                | "line_too_large"
                                | "bad_line"
                                | "bad_command"
                                | "unknown_command"
                        )
                    })
                    .unwrap_or("unknown");
                tracing::warn!(code, "driver reported an error");
                if code == "agent_unavailable" {
                    self.agent_unavailable().await;
                }
            }
            Some("stopped") => {}
            _ => tracing::debug!("unknown driver message ignored"),
        }
    }
    /// The driver found no Claude SDK in this image. It can say so after the start completed, so
    /// this acts on the current process: fail for good, stop it, and schedule no restart.
    async fn agent_unavailable(&mut self) {
        let Some(current) = &mut self.current else {
            return;
        };
        // `stopping` keeps the coming exit from counting as a crash.
        current.stopping = true;
        current.process.stop();
        let text = if self
            .identity
            .as_ref()
            .is_some_and(|(agent, _)| agent == "opencode")
        {
            "opencode is not installed on this machine (install OpenCode, or rebuild the thread image)"
        } else {
            "claude is not installed in this image (the Anthropic agent fragment is missing)"
        };
        let error = StartError::AgentUnavailable(text.to_owned());
        self.queue.clear();
        self.restart_at = None;
        self.view.status = AgentStatus::Failed;
        self.view.error = Some(error.clone());
        if let Some(p) = self.pending.take() {
            p.reply.complete(Err(error));
        }
        let _ = self.settle(DriverMode::None).await;
        self.report_driver_failure(text);
    }
    async fn crashed(&mut self) {
        let now = Instant::now();
        while self
            .crashes
            .front()
            .is_some_and(|at| now.duration_since(*at) >= self.config.crash_window)
        {
            self.crashes.pop_front();
        }
        self.crashes.push_back(now);
        let _ = self.settle(DriverMode::None).await;
        if self.crashes.len() >= self.config.max_crashes {
            let detail = self.view.error.as_ref().map_or_else(
                || "Agent process crashed five times within ten minutes".to_owned(),
                |error| format!("Agent process failed five times within ten minutes: {error}"),
            );
            self.view.status = AgentStatus::Failed;
            self.view.error = Some(StartError::DriverFailed);
            self.restart_at = None;
            if let Some(p) = self.pending.take() {
                p.reply.complete(Err(StartError::DriverFailed));
            }
            self.report_driver_failure(&detail);
            return;
        }
        let exponent = u32::try_from(self.crashes.len().saturating_sub(1))
            .unwrap_or(31)
            .min(31);
        let delay = self
            .config
            .restart_initial
            .saturating_mul(1_u32 << exponent)
            .min(self.config.restart_max);
        self.restart_at = Some(now + delay);
        if self.pending.is_none() {
            self.pending = Some(Pending {
                to: DriverMode::Chat,
                from: DriverMode::None,
                reply: Reply::Auto,
                interrupt: false,
            });
        }
        self.view.mode = LockState::Switching {
            to: self.pending.as_ref().map_or(DriverMode::Chat, |p| p.to),
        };
        self.view.status = AgentStatus::Starting;
    }
    fn report_driver_failure(&mut self, detail: &str) {
        self.driver_failed = true;
        self.failure_report = Some(json!({"t":"driver_failed","detail":detail}));
        if let Some(report) = self.failure_report.clone()
            && self.agent.send_relay(report).is_ok()
        {
            self.failure_report = None;
        }
    }
    fn drain(&mut self) {
        if self.view.mode != LockState::Chat {
            return;
        }
        let Some(current) = &mut self.current else {
            return;
        };
        while let Some(value) = self.queue.pop_front() {
            if let Err(value) = current.process.send(value) {
                self.queue.push_front(value);
                break;
            }
            current.busy = true;
        }
    }
    async fn settle(&mut self, mode: DriverMode) -> Result<(), StartError> {
        self.view.mode = mode.into();
        self.write_record()?;
        self.agent.state.set_driver(mode.as_str());
        self.mark().await;
        if mode != DriverMode::Console {
            let _ = self.launcher.placeholder().await;
        }
        self.event("system","system",json!({"code":"driver.switched","to":mode,"text":format!("Driver switched to {}",mode.as_str())}),None);
        Ok(())
    }
    fn write_record(&self) -> Result<(), StartError> {
        let (agent, session) = self
            .identity
            .clone()
            .or_else(|| {
                self.agent
                    .binding()
                    .map(|b| (b.fields.agent, b.fields.session_id))
            })
            .map_or((None, None), |(a, s)| (Some(a), s));
        let driver = match self.view.mode {
            LockState::None => "none",
            LockState::Chat => "chat",
            LockState::Console => "console",
            LockState::Switching { .. } => return Ok(()),
        };
        let record = json!({"driver":driver,"agent":agent,"session_id":session});
        socket::atomic_write(
            &self.settings.run_dir.join("driver.json"),
            record.to_string().as_bytes(),
            0o644,
        )
        .map_err(|_| StartError::Storage)
    }
    async fn mark(&mut self) {
        let mode = match self.view.mode {
            LockState::None => "none",
            LockState::Chat => "chat",
            LockState::Console => "console",
            LockState::Switching { .. } => return,
        };
        let console = self.console.borrow_and_update().clone();
        if let Some(console) = console
            && console
                .recorder
                .mark(None, &format!("driver: {mode}"))
                .await
                .is_err()
        {
            tracing::warn!("driver recorder marker failed");
        }
    }
    fn event(&self, origin: &str, kind: &str, data: Value, turn: Option<&str>) {
        let mut event = json!({"event_id":uuid::Uuid::new_v4(),"at":crate::now().to_string(),"turn":turn,"origin":origin,"kind":kind});
        event["data"] = data;
        if self.agent.outbox.push(event).is_err() {
            tracing::warn!("supervisor event refused");
        }
    }
}

async fn finish_work(
    work: &mut Option<tokio::task::JoinHandle<Result<Work, StartError>>>,
) -> Result<Work, StartError> {
    match work {
        Some(work) => work.await.unwrap_or(Err(StartError::Unavailable)),
        None => std::future::pending().await,
    }
}

/// Announced in `hello`: the guest understands `set_model` and a binding's `effort`, `fast`
/// and `auto` autonomy.
pub const CAPABILITY_MODEL_CONTROLS: &str = "model_controls_v1";

/// Announced in `hello`: the guest runs OpenCode threads (ADR-0118 OS5c-1): the `opencode`
/// agent, the API-key seat types and the OpenCode driver adapter.
pub const CAPABILITY_OPENCODE: &str = "opencode_v1";

/// Announced in `hello`: the guest opens OpenCode's terminal as the console of an OpenCode thread
/// (OS5c-2 D8). Mirrors `wrapt_threads_api::internal::CAPABILITY_OPENCODE_CONSOLE`.
pub const CAPABILITY_OPENCODE_CONSOLE: &str = "opencode_console_v1";

/// Announced in `hello`: the guest understands `plan: true` on a `send` command.
pub const CAPABILITY_PLAN_MODE: &str = "plan_mode_v1";

/// Announced in `hello`: the driver of this image reports `context.report` events (the context
/// in use, once per turn; TC10).
pub const CAPABILITY_CONTEXT: &str = "context_v1";

/// Announced in `hello`: the driver of this image treats a `set_model` without `effort` as the
/// model's own default effort, so Claude Code drops an earlier level (OS5b-1, ADR-0052 amendment
/// 2026-12-10). Mirrors `wrapt_threads_api::internal::CAPABILITY_EFFORT_DEFAULT_V1`.
pub const CAPABILITY_EFFORT_DEFAULT: &str = "effort_default_v1";

fn valid_effort(effort: &str) -> bool {
    matches!(effort, "low" | "medium" | "high" | "xhigh" | "max")
}

/// Whether the binding is still the one this start was prepared for. `session` is the conversation the
/// start opens: a new one reaches the core as an event and comes back in the next binding, which is
/// no change.
fn binding_matches(
    agent: &agent::Handle,
    binding: &ThreadBinding,
    activation: Option<&Activation>,
    session: Option<&str>,
) -> bool {
    agent.binding().is_some_and(|b| {
        b.fields.generation == binding.generation
            && b.fields.agent == binding.agent
            && (b.fields.session_id == binding.session_id
                || session.is_some() && b.fields.session_id.as_deref() == session)
            && match activation {
                Some(activation) => b.fields.seat.is_some_and(|s| {
                    s.fence == activation.fence
                        && binding
                            .seat
                            .as_ref()
                            .is_some_and(|old| old.lease_id == s.lease_id)
                }),
                None => b.fields.needs_no_account(),
            }
    })
}

async fn prepare(
    settings: &Settings,
    agent: &agent::Handle,
    config: &Config,
) -> Result<Prepared, StartError> {
    let binding = agent.binding().ok_or(StartError::NoBinding)?.fields;
    if !matches!(binding.agent.as_str(), "claude" | "codex" | "opencode")
        || !matches!(binding.autonomy.as_str(), "autonomous" | "ask" | "auto")
        || (binding.autonomy == "auto" && (binding.agent != "claude" || binding.is_loop_run()))
        || binding.effort.as_deref().is_some_and(|e| !valid_effort(e))
        || (binding.fast && binding.agent != "claude")
    {
        return Err(StartError::InvalidBinding);
    }
    // The host runner's agent home (LC1, `--seed-agent-home`): first, in this task, so it never
    // runs beside the harness and skill installs that write the same files.
    if settings.seed_agent_home {
        crate::host_home::seed(settings);
    }
    let scope =
        crate::claude_scope::prepare(settings, &binding).map_err(StartError::AgentUnavailable)?;
    // Plugin harnesses (PL6): best effort, a no-op without any. Installed first, so a loop
    // template that names its plugin's own skill finds it installed when the names are checked.
    let from_harness =
        crate::harness::install(settings, agent, &binding, config.skill_timeout).await;
    // Bundled skills the binding names must exist before the agent starts (no-op without any).
    let image_skills: Vec<String> = binding
        .skills
        .iter()
        .filter(|n| !from_harness.contains(n.as_str()))
        .cloned()
        .collect();
    crate::skills::ensure(settings, &binding.agent, &image_skills)
        .await
        .map_err(StartError::Skills)?;
    // Library skills (ADR-0094): fetched, verified and installed before the agent starts.
    crate::library_skills::install(settings, agent, &binding, config.skill_timeout)
        .await
        .map_err(StartError::Skills)?;
    // A model of this computer's own model server needs no account (OS5d-1 D5). Any other binding
    // without a seat fails in `acquire`, so a lost lease is never taken for one.
    let (activation, seat) = if binding.needs_no_account() {
        (None, Environment::new())
    } else {
        let activation = agent.seats().acquire(config.seat_timeout).await?;
        let seat = agent
            .seats()
            .environment(&activation)
            .await
            .ok_or(StartError::BindingChanged)?;
        (Some(activation), seat)
    };
    let credentials = agent
        .credentials()
        .ensure(config.credentials_timeout)
        .await
        .inspect_err(|_| tracing::warn!("agent starting without Wrapt credentials"))
        .ok();
    let environment = agent_secrets(seat, credentials);
    let session = agent
        .archive()
        .tracked()
        .filter(|s| s.agent == binding.agent)
        .map(|s| s.session_id)
        .or_else(|| binding.session_id.clone());
    let resumed = if let Some(session) = &session {
        if session.is_empty()
            || session.len() > 256
            || !session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(StartError::InvalidBinding);
        }
        match agent
            .archive()
            .restore_if_missing(&binding.agent, session, config.restore_timeout)
            .await
        {
            RestoreResult::Present | RestoreResult::Restored => true,
            RestoreResult::NotFound => false,
            RestoreResult::TimedOut | RestoreResult::Failed => {
                return Err(StartError::RestoreFailed);
            }
        }
    } else {
        false
    };
    // Codex and OpenCode create their session on start; only Claude starts the thread's own id.
    let session = if binding.agent != "claude" && !resumed {
        None
    } else {
        session
    };
    // A loop run is always autonomous and nobody answers the agent (ADR-0052): the driver must
    // never ask a person a question or wait on an approval.
    let loop_run = binding.is_loop_run();
    let mut start = json!({"t":"start","agent":binding.agent,"session":session,"resume":resumed,
        "cwd":settings.data_root.join("workspace"),"model":binding.model,
        "permission_mode":if loop_run {"autonomous"} else {binding.autonomy.as_str()}});
    if let Some(effort) = &binding.effort {
        start["effort"] = effort.as_str().into();
    }
    if binding.fast {
        start["fast"] = true.into();
    }
    if loop_run {
        start["unattended"] = true.into();
    }
    if let Some(scope) = scope {
        start["scope"] = scope;
    }
    if !binding_matches(agent, &binding, activation.as_ref(), session.as_deref()) {
        return Err(StartError::BindingChanged);
    }
    Ok(Prepared {
        binding,
        activation,
        environment,
        start,
        resumed,
    })
}

/// The agent's secret environment: the Wrapt credentials' variables, then the seat's, which win.
/// A harness credential may declare the variable the seat's key goes in (`ANTHROPIC_API_KEY` or
/// `OPENAI_API_KEY` for OpenCode, ADR-0118 OS5c-1): the agent still runs on its account's key.
fn agent_secrets(seat: Environment, credentials: Option<Environment>) -> Environment {
    let mut environment = credentials.unwrap_or_default();
    environment.extend(seat);
    environment
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::{ExposeSecret, SecretString};

    fn env(pairs: &[(&str, &str)]) -> Environment {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), SecretString::from((*v).to_owned())))
            .collect()
    }

    #[test]
    fn the_seat_key_wins_over_a_harness_credential_of_the_same_name() {
        // OpenCode reads its account's key from `ANTHROPIC_API_KEY` (ADR-0118 OS5c-1). A harness
        // credential may declare the same variable for a plugin: the agent must still run on its
        // account's key, never on the plugin's.
        let seat = env(&[("ANTHROPIC_API_KEY", "fictional-seat-key")]);
        let credentials = env(&[
            ("ANTHROPIC_API_KEY", "fictional-plugin-key"),
            ("ACME_API_TOKEN", "fictional-acme-token"),
        ]);
        let merged = agent_secrets(seat.clone(), Some(credentials));
        assert_eq!(
            merged["ANTHROPIC_API_KEY"].expose_secret(),
            "fictional-seat-key"
        );
        assert_eq!(
            merged["ACME_API_TOKEN"].expose_secret(),
            "fictional-acme-token"
        );
        assert_eq!(merged.len(), 2);
        // Without Wrapt credentials the seat's variables are all there is.
        let alone = agent_secrets(seat, None);
        assert_eq!(alone.len(), 1);
        assert_eq!(
            alone["ANTHROPIC_API_KEY"].expose_secret(),
            "fictional-seat-key"
        );
    }
}
