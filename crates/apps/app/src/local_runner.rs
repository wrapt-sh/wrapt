//! The managed local runner's supervisor (OV2 items 6, 8, 10 and 11, ADR-0123 section 3).
//!
//! When the guarded setting `threads.local_runner` is on, one `serve` process (the holder of the
//! Postgres advisory lock `local_runner`) runs `wrapt-sandbox control --runner managed-local`
//! as a supervised child, on a loopback-only listener, with a fresh token for the recorded
//! service account at every start.
//!
//! * **Child.** Its own process group; the environment is cleared and only the allow-list of
//!   [`child_env`] is passed. The token travels in `WRAPT_SANDBOX_CORE_TOKEN` only: never in
//!   argv, never logged (output lines are redacted before they reach the log, target
//!   [`TARGET`]).
//! * **Restarts.** Backoff from 1 to 60 seconds; five failures in ten minutes give `failed` with
//!   the last error line.
//! * **Listener.** [`plan_listener`]: a configured `sandbox_listen` is reused only when it is
//!   loopback; otherwise [`ManagedListener`] binds `127.0.0.1:0` and serves the same sandbox
//!   router. The address goes only to the child.
//! * **Disable.** A disable is a phase of the guarded setting (`enabled`, `stopping`, off), asked
//!   from any process; the lock holder's supervisor sees it and runs the stop: (1) asks Threads to
//!   stop every active sandbox of the profile through the thread stop path, (2) waits (bounded:
//!   60 seconds) until none holds a process, keeping controller, listener and token alive,
//!   (3) SIGTERM to the child's process group, SIGKILL after the grace, (4) revokes the account's
//!   tokens, (5) writes the setting off and the `disabled` audit row. Shutdown does the same
//!   stop requests with a 20 second bound and skips the wait when nothing is active; it leaves
//!   the setting on.
//! * **Status.** The holder writes the runtime status (state, start of the child, last error) to
//!   the guarded key `threads.local_runner_status` through [`StatusStore`]; every process reports
//!   its state from that key.
//! * **Restart (ADR-0117 §5, amendment 2026-12-10).** For a launch that names a run root (the
//!   managed local runner), each child gets `--owner-id cp-<uuid>` and `--parent-pid <this
//!   process>`, and is recorded with its process group in `<run root>/controllers.json`. Before
//!   each spawn, in a stop once the child has exited, and on every tick while one is left, the
//!   holder releases the lease of a recorded controller that still holds it once its whole
//!   process group has ended ([`ProcessTable`]), so the next controller serves at once instead
//!   of after the lease plus `MAX_OPERATION`. Entries are kept until the live child holds the
//!   lease.
//!
//! * **Console gateway (LC1, ADR-0117).** With `[runners.managed] console_listen` and
//!   `tunnel_listen`, the local flavour also runs `wrapt-gateway` beside the controller
//!   ([`ConsoleLaunch`], [`ManagedConsole`]): started (with a token of the console's own service
//!   account, in `WRAPT__GATEWAY__CORE_TOKEN` only) before a controller start that finds none
//!   live, and the controller then gets the tunnel flags. A gateway that is not ready is stopped
//!   and the controller starts without them (chat only); a console failure never fails the
//!   runner. The gateway outlives controller restarts, is restarted alone when it exits, and is
//!   stopped after the controller by every stop and when the runner fails.
//!
//! Everything the supervisor touches is a trait ([`Spawner`], [`SettingSource`],
//! [`TokenIssuer`], [`Probe`], [`LockSource`], [`CoreUrl`]), so tests run it with a fake child
//! and never start a real control plane.

use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_threads_api::{
    LocalRunnerError, LocalRunnerFacts, LocalRunnerHost, LocalRunnerRefusal, LocalRunnerState,
    LocalRunnerStatus, ToolchainFacts,
};

/// The tracing target of the child's output and the supervisor's own lines.
pub const TARGET: &str = "local_runner";

/// The managed profile the child serves.
pub const PROFILE: &str = "managed-local";

/// The environment variable that carries the core token to the child.
pub const TOKEN_VAR: &str = "WRAPT_SANDBOX_CORE_TOKEN";

/// The environment variable that carries the console gateway's core token (LC1).
pub const GATEWAY_TOKEN_VAR: &str = "WRAPT__GATEWAY__CORE_TOKEN";

/// What the supervisor waits and how long (production values in [`Default`]).
#[derive(Debug, Clone, Copy)]
pub struct Timings {
    /// How often the holder re-reads the guarded setting (and non-holders try the lock).
    pub poll: Duration,
    /// The first restart delay.
    pub backoff_min: Duration,
    /// The longest restart delay.
    pub backoff_max: Duration,
    /// The window in which failures are counted.
    pub window: Duration,
    /// Failures inside the window that give `failed`.
    pub max_failures: usize,
    /// The bound on the drain after a disable.
    pub drain_disable: Duration,
    /// The bound on the drain at shutdown.
    pub drain_shutdown: Duration,
    /// How often the drain asks for the running sandboxes.
    pub drain_poll: Duration,
    /// How long the child has to leave after SIGTERM before SIGKILL.
    pub term_grace: Duration,
    /// The same at shutdown, shorter so the drain, the grace and the kill fit the task budget.
    pub term_grace_shutdown: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(5),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            window: Duration::from_secs(600),
            max_failures: 5,
            drain_disable: Duration::from_secs(60),
            drain_shutdown: Duration::from_secs(20),
            drain_poll: Duration::from_millis(500),
            term_grace: Duration::from_secs(10),
            term_grace_shutdown: Duration::from_secs(3),
        }
    }
}

// ---- The child command and its environment (G1) ----------------------------------------------

/// A process to start. `Debug` prints the environment's names, never its values.
#[derive(Clone)]
pub struct SpawnSpec {
    /// The program.
    pub program: PathBuf,
    /// Its arguments (never the token).
    pub args: Vec<String>,
    /// The whole environment (the process starts with nothing else).
    pub env: Vec<(String, String)>,
    /// Keep the process's standard input open until it is told to stop. A program that watches it
    /// then also ends when this server ends in any other way.
    pub hold_stdin: bool,
}

impl std::fmt::Debug for SpawnSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field(
                "env",
                &self.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// What [`child_env`] needs to know.
#[derive(Debug, Clone)]
pub struct EnvSpec {
    /// The `wrapt-sandbox` binary.
    pub sandbox_program: PathBuf,
    /// The server's own configuration file (`--server-config`).
    pub server_config: PathBuf,
    /// The absolute run root.
    pub run_root: PathBuf,
    /// The toolchain bundle directory, when one was found.
    pub toolchain_dir: Option<PathBuf>,
    /// The server's own environment, read for the pass-through variables only.
    pub parent_env: BTreeMap<String, String>,
    /// The server's data-holding directories beyond the configuration directory (the local
    /// files directory and the data directory): the child protects them as it protects its own
    /// configuration (`WRAPT_PROTECTED_DIRS`).
    pub protected_dirs: Vec<PathBuf>,
    /// `[runners.managed] extra_path`: a `:`-separated list the child's `PATH` starts with.
    /// Empty (the default) leaves the child's `PATH` as the server's own.
    pub extra_path: String,
    /// The server's `wrapt` binary, given to the child as `WRAPT_WP_BIN` when `extra_path` is set
    /// and the file exists beside the server binary.
    pub wp_bin: Option<PathBuf>,
    /// The identity the core recorded before the key identity, `host:<hostname>`
    /// (`--rebind-from`, OV3).
    pub rebind_from: String,
}

/// The variable that tells the agents where the bundled `wrapt` binary is.
pub const WP_BIN_VAR: &str = "WRAPT_WP_BIN";

/// Why the next start is refused before anything is spawned.
#[derive(Debug, Clone)]
pub struct LaunchRefusal {
    /// The stable code.
    pub code: &'static str,
    /// What to tell the person.
    pub message: String,
    /// Whether retrying cannot help until something changes (the supervisor goes `failed` at
    /// once instead of backing off).
    pub fatal: bool,
}

/// The whole command of the next start: the program, its arguments and its environment. It never
/// holds the core token: the supervisor adds `WRAPT_SANDBOX_CORE_TOKEN` itself, so the token stays
/// out of argv for every runner flavour.
#[derive(Clone)]
pub struct LaunchPlan {
    /// The program.
    pub program: PathBuf,
    /// Its arguments (never the token).
    pub args: Vec<String>,
    /// The environment, without the token (the process starts with nothing else).
    pub env: Vec<(String, String)>,
    /// The runner's run root, where the supervisor records the controllers it starts so that it
    /// can release the lease of one proven gone (ADR-0117 §5, amendment 2026-12-10). `None`: no
    /// record, no `--owner-id` or `--parent-pid`, today's lease rule (the Lima flavour).
    pub run_root: Option<PathBuf>,
}

impl std::fmt::Debug for LaunchPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchPlan")
            .field("program", &self.program)
            .field("args", &self.args)
            .field(
                "env",
                &self.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            )
            .field("run_root", &self.run_root)
            .finish()
    }
}

/// What the supervisor starts the controller with, asked for again before every spawn, so a
/// toolchain bundle or a binary that appears after boot is used by the next start. The Lima
/// flavour also does its pre-start here (VM, guard, mirror, image).
#[async_trait]
pub trait Launch: Send + Sync {
    /// The command for the next start. `core_url` is where the controller reaches the core.
    ///
    /// # Errors
    /// [`LaunchRefusal`] when the controller must not start now.
    async fn prepare(&self, core_url: &str) -> Result<LaunchPlan, LaunchRefusal>;
}

#[async_trait]
impl Launch for EnvSpec {
    async fn prepare(&self, core_url: &str) -> Result<LaunchPlan, LaunchRefusal> {
        Ok(self.plan(core_url))
    }
}

impl EnvSpec {
    /// The managed local runner's command: `wrapt-sandbox control --runner managed-local` with the
    /// host-runner environment, and no token.
    #[must_use]
    pub fn plan(&self, core_url: &str) -> LaunchPlan {
        LaunchPlan {
            program: self.sandbox_program.clone(),
            args: child_args(
                core_url,
                &self.server_config,
                &host_key_path(&self.run_root),
                &self.rebind_from,
            ),
            env: doctor_env(self),
            run_root: Some(self.run_root.clone()),
        }
    }
}

/// The variable that lists the server's extra protected directories for the host runner.
pub const PROTECTED_VAR: &str = "WRAPT_PROTECTED_DIRS";

/// The variables copied from the server's environment when it has them.
pub const PASS_THROUGH: [&str; 6] = [
    "WRAPT_DATA_DIR",
    "WRAPT_CONFIG_DIR",
    "PATH",
    "HOME",
    "USER",
    "LANG",
];

/// The child's whole environment: the five host settings, the token, and the pass-through
/// variables. Nothing else is inherited.
#[must_use]
pub fn child_env(spec: &EnvSpec, token: &str) -> Vec<(String, String)> {
    env_with(spec, Some(token))
}

/// The doctor's environment: [`child_env`] without the token.
#[must_use]
pub fn doctor_env(spec: &EnvSpec) -> Vec<(String, String)> {
    env_with(spec, None)
}

fn env_with(spec: &EnvSpec, token: Option<&str>) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "WRAPT__RUNNERS__HOST__ENABLED".to_owned(),
            "true".to_owned(),
        ),
        (
            "WRAPT__RUNNERS__HOST__ACKNOWLEDGE_SERVER_USER".to_owned(),
            "true".to_owned(),
        ),
        (
            "WRAPT__RUNNERS__HOST__ALLOW_HOST_DAEMON".to_owned(),
            "true".to_owned(),
        ),
        (
            "WRAPT__RUNNERS__HOST__ROOT".to_owned(),
            spec.run_root.display().to_string(),
        ),
    ];
    if let Some(dir) = &spec.toolchain_dir {
        env.push((
            "WRAPT__RUNNERS__HOST__TOOLCHAIN_DIR".to_owned(),
            dir.display().to_string(),
        ));
    }
    if !spec.protected_dirs.is_empty()
        && let Ok(list) = std::env::join_paths(&spec.protected_dirs)
    {
        env.push((
            PROTECTED_VAR.to_owned(),
            list.to_string_lossy().into_owned(),
        ));
    }
    if let Some(token) = token {
        env.push((TOKEN_VAR.to_owned(), token.to_owned()));
    }
    for name in PASS_THROUGH {
        // With `extra_path`, the child's `PATH` is built below.
        if name == "PATH" && !spec.extra_path.is_empty() {
            continue;
        }
        if let Some(value) = spec.parent_env.get(name) {
            env.push((name.to_owned(), value.clone()));
        }
    }
    if !spec.extra_path.is_empty() {
        let path = match spec.parent_env.get("PATH").filter(|p| !p.is_empty()) {
            Some(parent) => format!("{}:{parent}", spec.extra_path),
            None => spec.extra_path.clone(),
        };
        env.push(("PATH".to_owned(), path));
        if let Some(wp) = &spec.wp_bin {
            env.push((WP_BIN_VAR.to_owned(), wp.display().to_string()));
        }
    }
    env
}

/// The child's command line. The core URL and the configuration file are not secrets; the token
/// is not here. `host_key` is the managed runner's key file (`<run root>/host_key`) and
/// `rebind_from` the identity the core may have recorded before it, `host:<hostname>` (OV3, plan
/// D6).
#[must_use]
pub fn child_args(
    core_url: &str,
    server_config: &std::path::Path,
    host_key: &std::path::Path,
    rebind_from: &str,
) -> Vec<String> {
    vec![
        "control".to_owned(),
        "--runner".to_owned(),
        PROFILE.to_owned(),
        "--core-url".to_owned(),
        core_url.to_owned(),
        "--server-config".to_owned(),
        server_config.display().to_string(),
        "--host-key".to_owned(),
        host_key.display().to_string(),
        "--rebind-from".to_owned(),
        rebind_from.to_owned(),
    ]
}

/// `host:<hostname>`: the backend identity the managed runner announced before it had a key,
/// named the way the host provider names it (`hostname`, else `local`).
#[must_use]
pub fn hostname_identity() -> String {
    let name = std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "local".into());
    format!("host:{name}")
}

/// The managed runner's key file under its run root.
#[must_use]
pub fn host_key_path(run_root: &std::path::Path) -> PathBuf {
    run_root.join("host_key")
}

/// Replaces every occurrence of `token` in `line`.
#[must_use]
pub fn redact(line: &str, token: &str) -> String {
    if token.is_empty() {
        line.to_owned()
    } else {
        line.replace(token, "[redacted]")
    }
}

// ---- The seams -------------------------------------------------------------------------------

/// A started child and its output lines (stdout and stderr merged, as they come).
pub struct Spawned {
    /// The process.
    pub child: Box<dyn Child>,
    /// Its output; closes when the child's pipes close.
    pub lines: mpsc::UnboundedReceiver<String>,
}

/// Starts a child.
#[async_trait]
pub trait Spawner: Send + Sync {
    /// Starts `spec` in its own process group with exactly `spec.env`.
    ///
    /// # Errors
    /// The process could not be started.
    async fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Spawned>;
}

/// A running child.
#[async_trait]
pub trait Child: Send {
    /// Waits for the exit and describes it. Cancel safe; may be called again after the exit.
    async fn wait(&mut self) -> String;
    /// SIGTERM to the child's whole process group.
    fn terminate(&mut self);
    /// SIGKILL to the child's whole process group.
    fn kill(&mut self);
    /// The child's pid, which is also its process group's id (it leads its own group); `None`
    /// when it is not known.
    fn pid(&self) -> Option<u32> {
        None
    }
}

/// The guarded setting as the supervisor needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedSetting {
    /// Whether the managed local runner is on (it stays on while it is stopping).
    pub enabled: bool,
    /// A disable was requested and the lock holder has not finished it.
    pub stopping: bool,
    /// The service account the tokens are issued for.
    pub service_account_id: Option<Uuid>,
    /// A setup was requested and the lock holder runs its job (the Lima phase `setup`; always
    /// false for the managed local runner). The controller does not start meanwhile.
    pub setting_up: bool,
}

/// Reads the guarded setting, fresh.
#[async_trait]
pub trait SettingSource: Send + Sync {
    /// The current value.
    ///
    /// # Errors
    /// The setting could not be read.
    async fn read(&self) -> Result<ManagedSetting, String>;

    /// The lock holder's last step of a disable: the setting goes off and the `disabled` audit
    /// row is written. Does nothing when no disable is in progress.
    ///
    /// # Errors
    /// The setting or the audit row could not be written.
    async fn finish_disable(&self) -> Result<(), String>;

    /// The console gateway's service account (LC1), created and recorded the first time.
    ///
    /// # Errors
    /// There is none and none can be made (the runner has no console then).
    async fn ensure_console_account(&self) -> Result<Uuid, String> {
        Err("this runner has no console account".to_owned())
    }
}

/// Issues the child's core token.
#[async_trait]
pub trait TokenIssuer: Send + Sync {
    /// A new token for `account`, revoking the earlier ones.
    ///
    /// # Errors
    /// The token could not be issued.
    async fn issue(&self, account: Uuid) -> Result<String, String>;
    /// Revokes every token of `account` (the controller is gone).
    ///
    /// # Errors
    /// The tokens could not be revoked.
    async fn revoke(&self, account: Uuid) -> Result<(), String>;
}

/// What the supervisor asks the Threads module.
#[async_trait]
pub trait Probe: Send + Sync {
    /// How many sandboxes of the managed profile still run.
    ///
    /// # Errors
    /// The count could not be read.
    async fn active_sandboxes(&self) -> Result<u64, String>;
    /// Asks Threads to stop every active sandbox of the managed profile through the thread stop
    /// path (the desired state becomes stopped). Returns how many threads changed.
    ///
    /// # Errors
    /// The stop could not be recorded.
    async fn stop_sandboxes(&self) -> Result<u64, String>;
    /// Whether the controller announced the profile at or after `since`, the wall-clock start of
    /// the current child. An earlier announce is the previous child's and does not count.
    async fn announced_since(&self, since: wrapt_core::Timestamp) -> bool;
    /// The incarnation id that holds the managed profile's lease, when a lease exists. The
    /// default (a flavour without a record): none.
    ///
    /// # Errors
    /// The lease could not be read.
    async fn lease_holder(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Releases the managed profile's lease while `owner` holds it; the caller proved that
    /// incarnation's process group gone. Whether it was released. The default (a flavour without
    /// a record): never.
    ///
    /// # Errors
    /// The lease could not be written.
    async fn release_lease(&self, _owner: &str) -> Result<bool, String> {
        Ok(false)
    }
}

/// A held cluster-wide lock; dropping it releases it.
#[async_trait]
pub trait HeldLock: Send {
    /// Whether the lock is still held (its session is alive).
    async fn alive(&mut self) -> bool;
}

/// The cluster-wide lock only one supervisor holds.
#[async_trait]
pub trait LockSource: Send + Sync {
    /// Takes the lock when it is free.
    ///
    /// # Errors
    /// The lock could not be asked for.
    async fn try_acquire(&self) -> Result<Option<Box<dyn HeldLock>>, String>;
}

/// What the lock holder writes about the runner, and what every process reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeStatus {
    /// The state.
    pub state: LocalRunnerState,
    /// When the current (or last) child was started.
    pub child_started_at: Option<wrapt_core::Timestamp>,
    /// A controller child is running now; `child_started_at` is its start while it is.
    pub live: bool,
    /// The last error line; never a secret.
    pub last_error: Option<String>,
}

/// The runtime status shared by every process (the guarded key `threads.local_runner_status`).
/// Only the lock holder writes it; the announce time is written by the announce handler.
#[async_trait]
pub trait StatusStore: Send + Sync {
    /// Writes the holder's status.
    ///
    /// # Errors
    /// The status could not be written.
    async fn write(&self, status: &RuntimeStatus) -> Result<(), String>;
    /// The state every process reports: off while the setting is off, stopping from the moment
    /// a disable was requested, otherwise what the holder wrote.
    fn read(&self) -> LocalRunnerStatus;
}

/// A token that is cancelled once `stop` is cancelled and then `drained` is too. A listener the
/// controller reaches the core through serves on it, so it outlives the supervisor's drain.
#[must_use]
pub fn after_drain(stop: CancellationToken, drained: CancellationToken) -> CancellationToken {
    let out = CancellationToken::new();
    let done = out.clone();
    tokio::spawn(async move {
        stop.cancelled().await;
        drained.cancelled().await;
        done.cancel();
    });
    out
}

/// Where the child reaches the core: a loopback URL, binding the managed listener when needed.
#[async_trait]
pub trait CoreUrl: Send + Sync {
    /// `http://127.0.0.1:port` (or the configured loopback address).
    ///
    /// # Errors
    /// The listener could not be bound.
    async fn url(&self) -> Result<String, String>;
}

/// Everything the supervisor uses.
pub struct Deps {
    /// The child spawner.
    pub spawner: Arc<dyn Spawner>,
    /// The guarded setting.
    pub setting: Arc<dyn SettingSource>,
    /// The token issuer.
    pub tokens: Arc<dyn TokenIssuer>,
    /// The Threads probes.
    pub probe: Arc<dyn Probe>,
    /// The advisory lock.
    pub lock: Arc<dyn LockSource>,
    /// The listener.
    pub core: Arc<dyn CoreUrl>,
    /// The shared runtime status.
    pub status: Arc<dyn StatusStore>,
    /// The command and environment, asked for at every spawn.
    pub env: Arc<dyn Launch>,
    /// The wall clock the child's start is stamped with, the clock announces are stamped with.
    pub clock: Arc<dyn wrapt_core::time::Clock>,
}

// ---- The flavour: which runner this supervisor serves (OV4i) ----------------------------------

/// The tracing target of a supervisor's own lines and its child's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogTarget {
    /// `local_runner`, the managed local runner.
    Local,
    /// `lima_runner`, the Lima VM runner.
    Lima,
}

impl LogTarget {
    /// The target's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Local => TARGET,
            Self::Lima => "lima_runner",
        }
    }
}

macro_rules! log {
    ($target:expr, $level:ident, $($arg:tt)+) => {
        match $target {
            LogTarget::Local => tracing::$level!(target: "local_runner", $($arg)+),
            LogTarget::Lima => tracing::$level!(target: "lima_runner", $($arg)+),
        }
    };
}

/// A question the setup job asks the supervisor's loop.
type LivenessRequest = oneshot::Sender<bool>;

/// The setup job's handle on the supervisor's lock: a fresh liveness check right
/// before a step that must not run without the lock.
#[derive(Clone)]
pub struct Liveness {
    requests: mpsc::Sender<LivenessRequest>,
    cancel: CancellationToken,
}

impl Liveness {
    /// A liveness whose answers come from `answer` (asked at every [`Liveness::alive`]), for
    /// tests of a job without a supervisor. It answers false once `cancel` is cancelled, as the
    /// real one does.
    #[doc(hidden)]
    #[must_use]
    pub fn scripted(
        cancel: CancellationToken,
        answer: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        let (requests, mut inbox) = mpsc::channel::<LivenessRequest>(4);
        tokio::spawn(async move {
            while let Some(reply) = inbox.recv().await {
                let _ = reply.send(answer());
            }
        });
        Self { requests, cancel }
    }

    /// Whether the supervisor still holds the lock, asked of the lock itself just now. `false`
    /// once the job's token is cancelled (lock loss or shutdown), when the loop is gone, or when
    /// the check fails.
    pub async fn alive(&self) -> bool {
        if self.cancel.is_cancelled() {
            return false;
        }
        let (reply, answer) = oneshot::channel();
        tokio::select! {
            () = self.cancel.cancelled() => false,
            sent = self.requests.send(reply) => {
                if sent.is_err() {
                    return false;
                }
                tokio::select! {
                    () = self.cancel.cancelled() => false,
                    answer = answer => answer.unwrap_or(false) && !self.cancel.is_cancelled(),
                }
            }
        }
    }
}

/// The setup job of a flavour (the Lima setup, OV4i D2). The lock holder runs it as its own task
/// while the setting says `setting_up`, never inside the reconcile loop.
///
/// The job must stop (and kill what it started) when `cancel` is cancelled, which happens when the
/// lock is lost or the server shuts down. It re-checks [`Liveness::alive`] right before its final
/// step. When it returns, the supervisor looks at the setting at once: phase `enabled` starts the
/// controller, `off` leaves the runner idle.
#[async_trait]
pub trait SetupJob: Send + Sync {
    /// Runs the setup once.
    async fn run(&self, cancel: CancellationToken, liveness: Liveness);
}

/// What differs between runners: the profile, the log target and the optional setup job. The
/// setting, status, lock, launch and probes come with [`Deps`].
#[derive(Clone)]
pub struct Flavor {
    /// The managed profile the child serves (for log lines).
    pub profile: &'static str,
    /// The tracing target.
    pub target: LogTarget,
    /// The setup job, when the runner has one.
    pub setup: Option<Arc<dyn SetupJob>>,
    /// The console gateway beside the controller, when the runner has one (LC1).
    pub console: Option<Arc<dyn ConsoleLaunch>>,
}

impl Flavor {
    /// The managed local runner: no setup job, no console gateway.
    #[must_use]
    pub fn local() -> Self {
        Self {
            profile: PROFILE,
            target: LogTarget::Local,
            setup: None,
            console: None,
        }
    }

    /// The Lima runner, with its setup job.
    #[must_use]
    pub fn lima(setup: Option<Arc<dyn SetupJob>>) -> Self {
        Self {
            profile: "managed-lima",
            target: LogTarget::Lima,
            setup,
            console: None,
        }
    }

    /// This flavour with a console gateway beside its controller (LC1).
    #[must_use]
    pub fn with_console(mut self, console: Arc<dyn ConsoleLaunch>) -> Self {
        self.console = Some(console);
        self
    }
}

// ---- The console gateway beside the controller (LC1) --------------------------------------------

/// What the console gateway is started with, and what the controller then adds to its arguments.
#[derive(Clone, Debug)]
pub struct ConsolePlan {
    /// The gateway's command, without its token (the supervisor adds [`GATEWAY_TOKEN_VAR`]).
    pub gateway: LaunchPlan,
    /// The controller's tunnel flags (`--tunnel-ca-dir`, `--tunnel-addr`,
    /// `--tunnel-server-name`).
    pub controller_args: Vec<String>,
}

/// The console gateway of a flavour (LC1).
#[async_trait]
pub trait ConsoleLaunch: Send + Sync {
    /// The gateway's command and the controller's tunnel flags. `core_url` is where the gateway
    /// reaches the core (the controller's sandbox listener).
    ///
    /// # Errors
    /// Why there is no console now (no gateway binary, an unusable CA); the controller then
    /// starts without the tunnel flags.
    async fn prepare(&self, core_url: &str) -> Result<ConsolePlan, String>;

    /// Waits, bounded, until the gateway's browser listener answers.
    async fn ready(&self) -> bool;
}

// ---- The record of controllers and the process table (ADR-0117 §5, amendment 2026-12-10) ------

/// The file under the run root where the supervisor records the controllers it starts.
pub const RECORD_FILE: &str = "controllers.json";

/// How long apart the two reads of the process table are that must both miss a process group.
const GONE_CHECK_GAP: Duration = Duration::from_millis(250);

/// How many controllers the record keeps besides the live one.
const RECORD_LIMIT: usize = 16;

/// One controller the supervisor started: its incarnation id and its process group (its pid: it
/// leads its own group). `gone` once the whole group was seen ended: an incarnation proven gone
/// stays gone, so a later reuse of the group id cannot undo the proof.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordedController {
    /// The `--owner-id` it was started with.
    pub owner: String,
    /// Its process group; `None` when the spawn did not say.
    pub pgid: Option<u32>,
    /// Its whole process group has ended.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RecordFile {
    version: u32,
    controllers: Vec<RecordedController>,
}

/// The controllers recorded under `run_root`; none when there is no record yet.
///
/// # Errors
/// The record exists but cannot be read or parsed.
pub fn read_record(run_root: &std::path::Path) -> Result<Vec<RecordedController>, String> {
    let path = run_root.join(RECORD_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<RecordFile>(&text)
            .map(|r| r.controllers)
            .map_err(|e| format!("{} is not a record of controllers: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Writes the record under `run_root` (`0600`, through a temporary file and a rename), creating
/// the run root (`0700`) when it is missing.
///
/// # Errors
/// The run root or the file cannot be written.
pub fn write_record(
    run_root: &std::path::Path,
    controllers: &[RecordedController],
) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let failed =
        |what: &std::path::Path, e: std::io::Error| format!("cannot write {}: {e}", what.display());
    if !run_root.is_dir() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(run_root)
            .map_err(|e| failed(run_root, e))?;
    }
    let body = serde_json::to_vec(&RecordFile {
        version: 1,
        controllers: controllers.to_vec(),
    })
    .map_err(|e| e.to_string())?;
    let path = run_root.join(RECORD_FILE);
    let temporary = run_root.join(format!("{RECORD_FILE}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|e| failed(&temporary, e))?;
    file.write_all(&body)
        .and_then(|()| file.sync_all())
        .map_err(|e| failed(&temporary, e))?;
    std::fs::rename(&temporary, &path).map_err(|e| failed(&path, e))
}

/// The process table the supervisor proves a controller gone with.
#[async_trait]
pub trait ProcessTable: Send + Sync {
    /// The process group ids of every live process (zombies left out); `None` when the table
    /// cannot be read, which proves nothing.
    async fn groups(&self) -> Option<std::collections::BTreeSet<u32>>;
}

/// The real [`ProcessTable`]: `ps -A -o pgid=,stat=`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PsTable;

#[async_trait]
impl ProcessTable for PsTable {
    async fn groups(&self) -> Option<std::collections::BTreeSet<u32>> {
        let out = tokio::process::Command::new("ps")
            .args(["-A", "-o", "pgid=,stat="])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_groups(&String::from_utf8_lossy(&out.stdout))
    }
}

/// The groups of `ps -o pgid=,stat=` output, zombies left out; `None` (proves nothing) when a
/// line is not a group id and a state.
#[must_use]
pub fn parse_groups(text: &str) -> Option<std::collections::BTreeSet<u32>> {
    let mut groups = std::collections::BTreeSet::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut words = line.split_whitespace();
        let pgid: u32 = words.next()?.parse().ok()?;
        let stat = words.next()?;
        if !stat.starts_with('Z') {
            groups.insert(pgid);
        }
    }
    (!groups.is_empty()).then_some(groups)
}

// ---- The supervisor (G1, G5) -----------------------------------------------------------------

/// A command and the channel that acknowledges it.
type Request = (Command, oneshot::Sender<()>);

enum Command {
    Start,
    Stop,
}

struct Live {
    child: Box<dyn Child>,
    /// The incarnation id it was started with, when its launch names a run root.
    owner: Option<String>,
    token: String,
    started: Instant,
    /// The wall-clock start, the same clock the announce time is stored with.
    started_at: wrapt_core::Timestamp,
    pump: JoinHandle<()>,
}

/// The running console gateway (LC1).
struct Gateway {
    child: Box<dyn Child>,
    account: Uuid,
    started: Instant,
    pump: JoinHandle<()>,
    /// The tunnel flags every controller start gets while this gateway lives.
    controller_args: Vec<String>,
}

struct Core {
    held: Option<Box<dyn HeldLock>>,
    live: Option<Live>,
    /// The console gateway beside the controller (LC1); it outlives controller restarts.
    gateway: Option<Gateway>,
    /// When a gateway that exited is started again.
    gateway_retry_at: Option<Instant>,
    gateway_backoff: Duration,
    /// The console account the last gateway ran with, kept after the gateway exits until its
    /// tokens are revoked: a stop between a crash and the restart still revokes.
    gateway_account: Option<Uuid>,
    setting: ManagedSetting,
    failures: VecDeque<Instant>,
    backoff: Duration,
    retry_at: Option<Instant>,
    /// The start of the latest child (kept after it exits, for the status).
    last_started: Option<wrapt_core::Timestamp>,
    /// What this holder last wrote to the status key.
    written: Option<RuntimeStatus>,
    /// The server's shutdown token (set by `run`), watched while a start is being prepared.
    shutdown: CancellationToken,
    /// The running setup job.
    job: Option<Job>,
    /// The running job's liveness questions.
    liveness: Option<mpsc::Receiver<LivenessRequest>>,
    /// When the last job ended (a job that left the phase on `setup` is not rerun at once).
    job_ended: Option<Instant>,
    /// The run root of the latest launch plan, where the record of controllers is kept.
    record_dir: Option<PathBuf>,
    /// The record has an entry other than the live child's: the release step runs on each tick.
    pending: bool,
    /// The recorded controller last reported as maybe still running (reported once).
    waiting_on: Option<String>,
}

struct Job {
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

/// Why the controller is being stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopKind {
    /// A disable was requested: stop, drain, revoke, then finish it.
    Disable,
    /// The setting went off by another route: the same stop, nothing to finish.
    SettingOff,
    /// The server is shutting down: the setting stays as it is.
    Shutdown,
    /// The lock was lost: another process may run its own controller; touch nothing shared.
    LostLock,
}

/// How [`Supervisor::prepare_watched`] ended.
enum Prepared {
    Plan(LaunchPlan),
    Refused(LaunchRefusal),
    Shutdown,
    LockLost,
}

/// The supervisor of one managed runner (its [`Flavor`] says which).
pub struct Supervisor {
    deps: Deps,
    flavor: Flavor,
    timings: Timings,
    /// Where the release step looks for a recorded controller's process group.
    table: Arc<dyn ProcessTable>,
    status: Mutex<LocalRunnerStatus>,
    last_line: Arc<Mutex<Option<String>>>,
    /// The console gateway's last output line (LC1).
    gateway_line: Arc<Mutex<Option<String>>>,
    commands: mpsc::Sender<Request>,
    inbox: Mutex<Option<mpsc::Receiver<Request>>>,
}

impl Supervisor {
    /// The supervisor of the managed local runner; [`run`](Self::run) starts it.
    #[must_use]
    pub fn new(deps: Deps, timings: Timings) -> Arc<Self> {
        Self::with_flavor(deps, timings, Flavor::local())
    }

    /// A supervisor for the runner `flavor` describes.
    #[must_use]
    pub fn with_flavor(deps: Deps, timings: Timings, flavor: Flavor) -> Arc<Self> {
        Self::with_table(deps, timings, flavor, Arc::new(PsTable))
    }

    /// [`Supervisor::with_flavor`] that reads the process table through `table` (tests).
    #[must_use]
    pub fn with_table(
        deps: Deps,
        timings: Timings,
        flavor: Flavor,
        table: Arc<dyn ProcessTable>,
    ) -> Arc<Self> {
        let (commands, inbox) = mpsc::channel(8);
        Arc::new(Self {
            deps,
            flavor,
            timings,
            table,
            status: Mutex::new(LocalRunnerStatus::default()),
            last_line: Arc::new(Mutex::new(None)),
            gateway_line: Arc::new(Mutex::new(None)),
            commands,
            inbox: Mutex::new(Some(inbox)),
        })
    }

    /// The state now, as every process reports it: read from the shared status key, which the
    /// lock holder writes.
    #[must_use]
    pub fn state(&self) -> LocalRunnerStatus {
        self.deps.status.read()
    }

    /// This process's own view, for its decisions (the shared key is the report).
    fn local(&self) -> LocalRunnerStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn set_state(&self, state: LocalRunnerState, last_error: Option<String>) {
        if let Ok(mut s) = self.status.lock() {
            *s = LocalRunnerStatus { state, last_error };
        }
    }

    fn keep_error(&self) -> Option<String> {
        self.status.lock().ok().and_then(|s| s.last_error.clone())
    }

    /// Writes this process's view to the shared key, when it holds the lock and the view
    /// changed. Only the holder writes.
    async fn publish(&self, core: &mut Core) {
        if core.held.is_none() {
            return;
        }
        let local = self.local();
        let status = RuntimeStatus {
            state: local.state,
            child_started_at: core.last_started,
            live: core.live.is_some(),
            last_error: local.last_error,
        };
        if core.written.as_ref() == Some(&status) {
            return;
        }
        match self.deps.status.write(&status).await {
            Ok(()) => core.written = Some(status),
            Err(error) => {
                log!(self.flavor.target, warn, %error, "cannot write the local runner status");
            }
        }
    }

    /// Asks the loop to start (after the setting was written): clears earlier failures and
    /// starts the child when this process holds the lock. Returns when the loop has acted.
    ///
    /// # Errors
    /// The loop is not running.
    pub async fn start(&self) -> Result<(), LocalRunnerError> {
        self.send(Command::Start).await
    }

    /// Wakes the loop to look at the setting now (after a disable was requested). The stop itself
    /// is the loop's business and may take a minute: this returns as soon as the loop has the
    /// call, never when the stop is done (the loop serves the call during a disable drain and
    /// during the shutdown drain alike). A process that does not hold the lock has nothing to
    /// stop; the holder learns of the disable through the setting.
    ///
    /// # Errors
    /// The loop is not running.
    pub async fn stop(&self) -> Result<(), LocalRunnerError> {
        self.send(Command::Stop).await
    }

    async fn send(&self, command: Command) -> Result<(), LocalRunnerError> {
        let (ack, done) = oneshot::channel();
        let unavailable = || LocalRunnerError {
            code: "local_runner_unavailable".to_owned(),
            message: "The local runner supervisor is not running in this process.".to_owned(),
        };
        self.commands
            .send((command, ack))
            .await
            .map_err(|_| unavailable())?;
        done.await.map_err(|_| unavailable())
    }

    /// The supervisor loop; returns after `token` is cancelled and the child is stopped. The inbox
    /// is served during the shutdown too: a `stop` is acknowledged at once, a `start` learns the
    /// supervisor is not running. Call it once.
    pub async fn run(self: &Arc<Self>, token: CancellationToken) {
        let Some(mut inbox) = self.inbox.lock().ok().and_then(|mut i| i.take()) else {
            return;
        };
        let mut core = Core {
            held: None,
            live: None,
            gateway: None,
            gateway_retry_at: None,
            gateway_backoff: self.timings.backoff_min,
            gateway_account: None,
            setting: ManagedSetting::default(),
            failures: VecDeque::new(),
            backoff: self.timings.backoff_min,
            retry_at: None,
            last_started: None,
            written: None,
            shutdown: token.clone(),
            job: None,
            liveness: None,
            job_ended: None,
            record_dir: None,
            pending: false,
            waiting_on: None,
        };
        let mut tick = tokio::time::interval(self.timings.poll);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Starts that arrived while a reconcile ran: they run, in order, once it is done.
        let mut queued: VecDeque<oneshot::Sender<()>> = VecDeque::new();
        loop {
            let retry = match (core.retry_at, core.gateway_retry_at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            tokio::select! {
                () = token.cancelled() => {
                    self.shutdown_serving(&mut core, &mut inbox, &mut queued).await;
                    return;
                }
                _ = tick.tick() => self.reconcile_serving(&mut core, &mut inbox, &mut queued).await,
                Some((command, ack)) = inbox.recv() => {
                    match command {
                        Command::Start => queued.push_back(ack),
                        Command::Stop => {
                            // Acknowledged first: the caller never waits for the drain.
                            let _ = ack.send(());
                            self.reconcile_serving(&mut core, &mut inbox, &mut queued).await;
                        }
                    }
                }
                description = wait_child(&mut core.live) => self.child_exited(&mut core, &description).await,
                description = wait_gateway(&mut core.gateway) => self.gateway_exited(&mut core, &description).await,
                Some(reply) = next_liveness(&mut core.liveness) => {
                    self.answer_liveness(&mut core, reply).await;
                    self.reconcile_serving(&mut core, &mut inbox, &mut queued).await;
                }
                () = wait_job(&mut core.job) => {
                    // The job is over: look at the setting at once (enabled starts the
                    // controller, off leaves the runner idle).
                    core.job = None;
                    core.liveness = None;
                    core.job_ended = Some(Instant::now());
                    self.reconcile_serving(&mut core, &mut inbox, &mut queued).await;
                }
                () = sleep_until_opt(retry) => self.reconcile_serving(&mut core, &mut inbox, &mut queued).await,
            }
            // Once the shutdown began a queued start is not run or acknowledged: its ack stays in
            // `queued` and `shutdown_serving` drops it, so the caller gets an unavailable error.
            while !token.is_cancelled()
                && let Some(ack) = queued.pop_front()
            {
                core.failures.clear();
                core.backoff = self.timings.backoff_min;
                core.retry_at = None;
                if self.local().state == LocalRunnerState::Failed {
                    self.set_state(LocalRunnerState::Off, None);
                }
                self.reconcile_serving(&mut core, &mut inbox, &mut queued)
                    .await;
                if !token.is_cancelled() {
                    let _ = ack.send(());
                }
            }
        }
    }

    /// Runs the shutdown (which may hold the whole bounded drain) while the inbox is still served:
    /// a `stop` is acknowledged at once, a `start` (and every start still in `queued`) has its
    /// ack dropped, so the caller learns the supervisor is not running.
    async fn shutdown_serving(
        &self,
        core: &mut Core,
        inbox: &mut mpsc::Receiver<Request>,
        queued: &mut VecDeque<oneshot::Sender<()>>,
    ) {
        queued.clear();
        let work = self.shutdown(core);
        tokio::pin!(work);
        loop {
            tokio::select! {
                () = &mut work => break,
                Some((command, ack)) = inbox.recv() => {
                    if matches!(command, Command::Stop) {
                        let _ = ack.send(());
                    }
                }
            }
        }
    }

    /// Runs `reconcile` (which may hold the whole bounded drain) while the loop's inbox is still
    /// served: a `stop` is acknowledged at once and asks for one more look at the setting when
    /// the running one is done (unless the shutdown has begun: the loop's shutdown takes over),
    /// and a `start` waits in `queued` for its turn.
    async fn reconcile_serving(
        &self,
        core: &mut Core,
        inbox: &mut mpsc::Receiver<Request>,
        queued: &mut VecDeque<oneshot::Sender<()>>,
    ) {
        let shutdown = core.shutdown.clone();
        let mut again = true;
        while again && !shutdown.is_cancelled() {
            again = false;
            let work = self.reconcile(core);
            tokio::pin!(work);
            loop {
                tokio::select! {
                    () = &mut work => break,
                    Some((command, ack)) = inbox.recv() => match command {
                        Command::Start => queued.push_back(ack),
                        Command::Stop => {
                            let _ = ack.send(());
                            again = true;
                        }
                    },
                }
            }
        }
    }

    async fn reconcile(&self, core: &mut Core) {
        match self.deps.setting.read().await {
            Ok(setting) => core.setting = setting,
            Err(error) => {
                log!(self.flavor.target, warn, %error, "cannot read the local runner setting");
            }
        }
        if !core.setting.enabled && !core.setting.setting_up {
            // The disable finished (or never was): a later enable starts afresh.
            core.failures.clear();
            core.backoff = self.timings.backoff_min;
            core.retry_at = None;
        }
        // A lost lock means another process may start its own controller: stop ours at once.
        if let Some(held) = core.held.as_mut()
            && !held.alive().await
        {
            log!(
                self.flavor.target,
                warn,
                "the local runner lock was lost; stopping the controller"
            );
            self.cancel_job(core).await;
            self.stop_live(core, StopKind::LostLock).await;
        }
        // A recorded controller still holds the lease: look again whether its group has ended.
        if core.pending && core.held.is_some() {
            self.release_gone(core).await;
        }
        if core.setting.setting_up && self.flavor.setup.is_some() {
            self.reconcile_setup(core).await;
            return;
        }
        if core.job.is_some() {
            // The job is still returning (it wrote the phase and has not ended yet): the
            // controller never starts while a job runs.
            return;
        }
        if core.setting.enabled && core.setting.stopping {
            self.disable(core).await;
            return;
        }
        if !core.setting.enabled {
            if core.live.is_some() || core.held.is_some() {
                self.stop_live(core, StopKind::SettingOff).await;
            }
            self.set_state(LocalRunnerState::Off, None);
            return;
        }
        if core.live.is_none()
            && self.local().state != LocalRunnerState::Failed
            && core.retry_at.is_none_or(|at| Instant::now() >= at)
        {
            self.try_start(core).await;
        }
        let state = self.local().state;
        if core.live.is_some() || (core.held.is_none() && state != LocalRunnerState::Failed) {
            let announced = match core.live.as_ref() {
                Some(live) => self.deps.probe.announced_since(live.started_at).await,
                None => false,
            };
            let up = if announced {
                LocalRunnerState::Running
            } else {
                LocalRunnerState::Starting
            };
            // A controller that is not there yet is not running, announced or not.
            let up = if core.live.is_none() && core.held.is_some() {
                LocalRunnerState::Starting
            } else {
                up
            };
            self.set_state(up, self.keep_error());
        }
        self.reconcile_gateway(core).await;
        self.publish(core).await;
    }

    /// LC1: a runner that failed stops its gateway; a gateway that exited beside a live
    /// controller is started again when its backoff is over.
    async fn reconcile_gateway(&self, core: &mut Core) {
        if self.local().state == LocalRunnerState::Failed {
            core.gateway_retry_at = None;
            self.stop_gateway(core, true).await;
            return;
        }
        let due = core.gateway_retry_at.is_some_and(|at| Instant::now() >= at);
        if !due || core.gateway.is_some() || core.live.is_none() {
            return;
        }
        if !core.setting.enabled || core.setting.stopping {
            core.gateway_retry_at = None;
            return;
        }
        core.gateway_retry_at = None;
        let url = match self.deps.core.url().await {
            Ok(url) => url,
            Err(error) => {
                self.gateway_failed(core, &format!("no loopback listener: {error}"));
                return;
            }
        };
        if let Err(reason) = self.start_gateway(core, &url).await {
            self.gateway_failed(core, &reason);
        }
    }

    /// The tunnel flags of the next controller: the live gateway's, or a gateway started now.
    /// Empty when the flavour has no console or the gateway could not start (the controller's
    /// machines then have no console; the runner itself is unaffected).
    async fn console_args(&self, core: &mut Core, url: &str) -> Vec<String> {
        if self.flavor.console.is_none() {
            return Vec::new();
        }
        if let Some(gateway) = &core.gateway {
            return gateway.controller_args.clone();
        }
        core.gateway_retry_at = None;
        match self.start_gateway(core, url).await {
            Ok(args) => args,
            Err(reason) => {
                log!(
                    self.flavor.target,
                    warn,
                    "the console is unavailable: {reason}"
                );
                Vec::new()
            }
        }
    }

    /// Starts the gateway with a fresh token of the console account and waits until it is
    /// ready; one that is not is stopped and its tokens are revoked.
    async fn start_gateway(&self, core: &mut Core, url: &str) -> Result<Vec<String>, String> {
        let Some(console) = self.flavor.console.clone() else {
            return Err("no console gateway".to_owned());
        };
        let account = self.deps.setting.ensure_console_account().await?;
        let plan = console.prepare(url).await?;
        // Recorded before the token exists, so every later stop revokes it.
        core.gateway_account = Some(account);
        let token = self
            .deps
            .tokens
            .issue(account)
            .await
            .map_err(|e| format!("cannot issue the gateway's token: {e}"))?;
        let mut env = plan.gateway.env;
        env.push((GATEWAY_TOKEN_VAR.to_owned(), token.clone()));
        let spec = SpawnSpec {
            program: plan.gateway.program,
            args: plan.gateway.args,
            env,
            hold_stdin: false,
        };
        let spawned = match self.deps.spawner.spawn(&spec).await {
            Ok(spawned) => spawned,
            Err(error) => {
                if self.deps.tokens.revoke(account).await.is_ok() {
                    core.gateway_account = None;
                }
                return Err(redact(
                    &format!("cannot start the console gateway: {error}"),
                    &token,
                ));
            }
        };
        if let Ok(mut line) = self.gateway_line.lock() {
            *line = None;
        }
        let pump = spawn_pump(
            spawned.lines,
            token,
            self.gateway_line.clone(),
            self.flavor.target,
        );
        let mut gateway = Gateway {
            child: spawned.child,
            account,
            started: Instant::now(),
            pump,
            controller_args: plan.controller_args,
        };
        let ready = tokio::select! {
            ready = console.ready() => ready,
            _ = gateway.child.wait() => false,
        };
        if !ready {
            core.gateway = Some(gateway);
            self.stop_gateway(core, true).await;
            let last = self
                .gateway_line
                .lock()
                .ok()
                .and_then(|l| l.clone())
                .unwrap_or_default();
            return Err(format!("the console gateway did not become ready {last}")
                .trim_end()
                .to_owned());
        }
        log!(self.flavor.target, info, "the console gateway started");
        let args = gateway.controller_args.clone();
        gateway.started = Instant::now();
        core.gateway = Some(gateway);
        Ok(args)
    }

    /// The gateway exited: it is started again after its backoff (never the controller).
    async fn gateway_exited(&self, core: &mut Core, description: &str) {
        let Some(gateway) = core.gateway.take() else {
            return;
        };
        let _ = tokio::time::timeout(Duration::from_millis(200), gateway.pump).await;
        if gateway.started.elapsed() >= self.timings.backoff_max {
            core.gateway_backoff = self.timings.backoff_min;
        }
        let last = self
            .gateway_line
            .lock()
            .ok()
            .and_then(|l| l.clone())
            .unwrap_or_else(|| format!("the console gateway exited ({description})"));
        self.gateway_failed(core, &last);
    }

    fn gateway_failed(&self, core: &mut Core, message: &str) {
        log!(
            self.flavor.target,
            warn,
            "the console gateway is down: {message}"
        );
        core.gateway_retry_at = Some(Instant::now() + core.gateway_backoff);
        core.gateway_backoff = (core.gateway_backoff * 2).min(self.timings.backoff_max);
    }

    /// SIGTERM to the gateway's group, SIGKILL after the grace; its tokens are revoked when
    /// `revoke` (not after a lost lock).
    async fn stop_gateway(&self, core: &mut Core, revoke: bool) {
        if let Some(mut gateway) = core.gateway.take() {
            gateway.child.terminate();
            if tokio::time::timeout(self.timings.term_grace, gateway.child.wait())
                .await
                .is_err()
            {
                gateway.child.kill();
                let _ = tokio::time::timeout(self.timings.term_grace, gateway.child.wait()).await;
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), gateway.pump).await;
            core.gateway_account = core.gateway_account.or(Some(gateway.account));
        }
        // Also after the gateway exited by itself: its account still holds a live token.
        if !revoke {
            // Not ours to touch any more (a lost lock): the next holder's gateway replaces them.
            core.gateway_account = None;
            return;
        }
        if let Some(account) = core.gateway_account {
            match self.deps.tokens.revoke(account).await {
                Ok(()) => core.gateway_account = None,
                Err(error) => {
                    log!(self.flavor.target, warn, %error, "cannot revoke the console gateway's tokens");
                }
            }
        }
    }

    /// The phase is `setup`: only the lock holder runs the job, as its own task, and the loop
    /// keeps serving while it runs. The controller does not start.
    async fn reconcile_setup(&self, core: &mut Core) {
        let Some(setup) = self.flavor.setup.clone() else {
            return;
        };
        if core.live.is_some() {
            // A controller from before the setup (not reachable through the API) goes first.
            self.stop_live(core, StopKind::SettingOff).await;
        }
        self.set_state(LocalRunnerState::Off, None);
        if core.job.is_some() {
            return;
        }
        if core.held.is_none() {
            match self.deps.lock.try_acquire().await {
                Ok(Some(held)) => core.held = Some(held),
                // Another process runs the setup; every process reports it from the status key.
                Ok(None) => return,
                Err(error) => {
                    log!(self.flavor.target, warn, %error, "cannot ask for the runner lock");
                    return;
                }
            }
        }
        // A job that left the phase on `setup` (fenced, cancelled) is not rerun in a spin.
        if core
            .job_ended
            .is_some_and(|at| at.elapsed() < self.timings.poll)
        {
            return;
        }
        let cancel = core.shutdown.child_token();
        let (requests, inbox) = mpsc::channel(4);
        let liveness = Liveness {
            requests,
            cancel: cancel.clone(),
        };
        let handle = {
            let cancel = cancel.clone();
            tokio::spawn(async move { setup.run(cancel, liveness).await })
        };
        log!(self.flavor.target, info, "the setup job started");
        core.job = Some(Job { cancel, handle });
        core.liveness = Some(inbox);
    }

    /// Answers a job's liveness question from the lock itself, now.
    async fn answer_liveness(&self, core: &mut Core, reply: LivenessRequest) {
        let cancelled = core.job.as_ref().is_none_or(|j| j.cancel.is_cancelled());
        let alive = match core.held.as_mut() {
            Some(held) if !cancelled => held.alive().await,
            _ => false,
        };
        let _ = reply.send(alive);
    }

    /// Cancels the running job and waits (bounded) for it to stop what it started.
    async fn cancel_job(&self, core: &mut Core) {
        let Some(mut job) = core.job.take() else {
            return;
        };
        core.liveness = None;
        job.cancel.cancel();
        let wait = self.timings.term_grace.saturating_mul(2);
        if tokio::time::timeout(wait, &mut job.handle).await.is_err() {
            log!(
                self.flavor.target,
                warn,
                "the setup job did not stop in time"
            );
            job.handle.abort();
        }
        core.job_ended = Some(Instant::now());
    }

    /// A disable is in progress. Only the lock holder runs it; when nobody holds the lock (the
    /// server was down, or the controller failed) whoever takes it finishes the job, so the
    /// phase cannot stick.
    async fn disable(&self, core: &mut Core) {
        if core.held.is_none() {
            match self.deps.lock.try_acquire().await {
                Ok(Some(held)) => core.held = Some(held),
                // The holder is on it; it writes the setting off when it is done.
                Ok(None) => return,
                Err(error) => {
                    log!(self.flavor.target, warn, %error, "cannot ask for the local runner lock");
                    return;
                }
            }
        }
        self.stop_live(core, StopKind::Disable).await;
    }

    async fn try_start(&self, core: &mut Core) {
        if core.held.is_none() {
            match self.deps.lock.try_acquire().await {
                Ok(Some(held)) => core.held = Some(held),
                // Another process supervises; it learns of the change through the setting.
                Ok(None) => return,
                Err(error) => {
                    log!(self.flavor.target, warn, %error, "cannot ask for the local runner lock");
                    return;
                }
            }
        }
        self.set_state(LocalRunnerState::Starting, self.keep_error());
        let Some(account) = core.setting.service_account_id else {
            self.record_failure(core, "no service account is recorded for the local runner");
            return;
        };
        let url = match self.deps.core.url().await {
            Ok(url) => url,
            Err(error) => {
                self.record_failure(core, &format!("no loopback listener: {error}"));
                return;
            }
        };
        let token = match self.deps.tokens.issue(account).await {
            Ok(token) => token,
            Err(error) => {
                self.record_failure(core, &format!("cannot issue the core token: {error}"));
                return;
            }
        };
        let plan = match self.prepare_watched(core, &url).await {
            Prepared::Plan(plan) => plan,
            Prepared::Refused(refusal) => {
                // Nothing was started with this token; it is revoked with the controller.
                let message = format!("{}: {}", refusal.code, refusal.message);
                if refusal.fatal {
                    self.fail_now(core, &message);
                } else {
                    self.record_failure(core, &message);
                }
                return;
            }
            // The server is going down: `run` stops what is left.
            Prepared::Shutdown => return,
            Prepared::LockLost => {
                log!(
                    self.flavor.target,
                    warn,
                    "the lock was lost while the start was prepared"
                );
                self.stop_live(core, StopKind::LostLock).await;
                return;
            }
        };
        // The previous controller's lease, released once its process group has ended.
        if let Some(root) = &plan.run_root {
            core.record_dir = Some(root.clone());
            self.release_gone(core).await;
        }
        // A launch with a run root: the incarnation id is ours, recorded with the child's group.
        let owner = plan
            .run_root
            .as_ref()
            .map(|_| format!("cp-{}", Uuid::now_v7()));
        let console = self.console_args(core, &url).await;
        let started_at = self.deps.clock.now();
        let mut env = plan.env;
        env.push((TOKEN_VAR.to_owned(), token.clone()));
        let mut args = plan.args;
        if let Some(owner) = &owner {
            args.extend([
                "--owner-id".to_owned(),
                owner.clone(),
                "--parent-pid".to_owned(),
                std::process::id().to_string(),
            ]);
        }
        args.extend(console);
        let spec = SpawnSpec {
            program: plan.program,
            args,
            env,
            hold_stdin: false,
        };
        match self.deps.spawner.spawn(&spec).await {
            Ok(spawned) => {
                if let (Some(root), Some(owner)) = (&plan.run_root, &owner) {
                    self.record_started(root, owner, spawned.child.pid());
                }
                if let Ok(mut line) = self.last_line.lock() {
                    *line = None;
                }
                let pump = spawn_pump(
                    spawned.lines,
                    token.clone(),
                    self.last_line.clone(),
                    self.flavor.target,
                );
                log!(
                    self.flavor.target,
                    info,
                    "the local runner controller started"
                );
                core.last_started = Some(started_at);
                core.live = Some(Live {
                    child: spawned.child,
                    owner,
                    token,
                    started: Instant::now(),
                    started_at,
                    pump,
                });
            }
            Err(error) => {
                self.record_failure(
                    core,
                    &redact(&format!("cannot start the controller: {error}"), &token),
                );
            }
        }
    }

    /// Asks the launch for the next command while watching what the loop watches during a setup:
    /// the server's shutdown and the held lock (checked at the poll interval). A launch that
    /// outlasts either is dropped, which kills what it started (the Lima pre-start runs
    /// `limactl` and must not outlive the lock).
    async fn prepare_watched(&self, core: &mut Core, url: &str) -> Prepared {
        let prepare = self.deps.env.prepare(url);
        tokio::pin!(prepare);
        let mut tick =
            tokio::time::interval_at(Instant::now() + self.timings.poll, self.timings.poll);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                result = &mut prepare => {
                    return match result {
                        Ok(plan) => Prepared::Plan(plan),
                        Err(refusal) => Prepared::Refused(refusal),
                    };
                }
                () = core.shutdown.cancelled() => return Prepared::Shutdown,
                _ = tick.tick() => {
                    if let Some(held) = core.held.as_mut()
                        && !held.alive().await
                    {
                        return Prepared::LockLost;
                    }
                }
            }
        }
    }

    /// A start that cannot be retried until something changes: `failed` now.
    fn fail_now(&self, core: &mut Core, message: &str) {
        log!(self.flavor.target, warn, "{message}");
        core.retry_at = None;
        self.set_state(LocalRunnerState::Failed, Some(message.to_owned()));
    }

    fn record_failure(&self, core: &mut Core, message: &str) {
        let now = Instant::now();
        core.failures.push_back(now);
        while core
            .failures
            .front()
            .is_some_and(|at| now.duration_since(*at) > self.timings.window)
        {
            core.failures.pop_front();
        }
        log!(
            self.flavor.target,
            warn,
            failures = core.failures.len(),
            "{message}"
        );
        if core.failures.len() >= self.timings.max_failures {
            core.retry_at = None;
            self.set_state(LocalRunnerState::Failed, Some(message.to_owned()));
        } else {
            core.retry_at = Some(now + core.backoff);
            core.backoff = (core.backoff * 2).min(self.timings.backoff_max);
            self.set_state(LocalRunnerState::Starting, Some(message.to_owned()));
        }
    }

    async fn child_exited(&self, core: &mut Core, description: &str) {
        let Some(live) = core.live.take() else { return };
        // Let the pump deliver the last lines the child wrote.
        let _ = tokio::time::timeout(Duration::from_millis(200), live.pump).await;
        if live.started.elapsed() >= self.timings.backoff_max {
            core.backoff = self.timings.backoff_min;
        }
        let last = self
            .last_line
            .lock()
            .ok()
            .and_then(|l| l.clone())
            .unwrap_or_else(|| format!("the controller exited ({description})"));
        self.record_failure(core, &last);
        self.publish(core).await;
    }

    /// The stop, in order (see the module documentation): the sandboxes are asked to stop through
    /// Threads, the drain waits (bounded) for them with the controller, the listener and the
    /// token alive, SIGTERM to the child's group (SIGKILL after the grace), the account's tokens
    /// are revoked, and a disable is finished (the setting off, the audit row). Then the lock is
    /// released. A lost lock skips every shared step: another process may own them now. A
    /// disable drain that sees the shutdown begin is cut to the shutdown bound and grace, and the
    /// stop goes on to its end (the shutdown then finds nothing live or held).
    async fn stop_live(&self, core: &mut Core, kind: StopKind) {
        let holds = kind != StopKind::LostLock;
        let (bound, grace) = match kind {
            StopKind::Disable | StopKind::SettingOff => {
                (self.timings.drain_disable, self.timings.term_grace)
            }
            StopKind::Shutdown => (
                self.timings.drain_shutdown,
                self.timings.term_grace_shutdown,
            ),
            StopKind::LostLock => (Duration::ZERO, self.timings.term_grace),
        };
        if !holds {
            // Not ours to write any more.
            core.held = None;
            core.written = None;
        }
        self.set_state(LocalRunnerState::Stopping, self.keep_error());
        self.publish(core).await;
        if holds {
            match self.deps.probe.stop_sandboxes().await {
                Ok(n) => log!(
                    self.flavor.target,
                    info,
                    stopped = n,
                    "asked the sandboxes to stop"
                ),
                Err(error) => {
                    log!(self.flavor.target, warn, %error, "cannot ask the sandboxes to stop");
                }
            }
        }
        if let Some(mut live) = core.live.take() {
            let mut deadline = Instant::now() + bound;
            let mut grace = grace;
            // A shutdown drain is already at the shutdown bound; the others get cut when it begins.
            let mut cut = kind == StopKind::Shutdown;
            let mut exited = false;
            // Nothing active: no wait at all.
            while holds && Instant::now() < deadline {
                if matches!(self.deps.probe.active_sandboxes().await, Ok(0)) {
                    break;
                }
                tokio::select! {
                    () = tokio::time::sleep(self.timings.drain_poll) => {}
                    _ = live.child.wait() => { exited = true; break; }
                    () = core.shutdown.cancelled(), if !cut => {
                        cut = true;
                        deadline = deadline.min(Instant::now() + self.timings.drain_shutdown);
                        grace = self.timings.term_grace_shutdown;
                    }
                }
            }
            if !exited {
                live.child.terminate();
                let left = tokio::time::timeout(grace, live.child.wait()).await;
                if left.is_err() {
                    live.child.kill();
                    let _ = tokio::time::timeout(grace, live.child.wait()).await;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), live.pump).await;
            let _ = &live.token;
        }
        // The child has exited: its lease goes back once its whole group has ended.
        if holds && core.record_dir.is_some() {
            self.release_gone(core).await;
        }
        // The console gateway goes after the controller, so the drain could still reach consoles.
        core.gateway_retry_at = None;
        self.stop_gateway(core, holds).await;
        if holds
            && let Some(account) = core.setting.service_account_id
            && let Err(error) = self.deps.tokens.revoke(account).await
        {
            log!(self.flavor.target, warn, %error, "cannot revoke the local runner's tokens");
        }
        if kind == StopKind::Disable {
            if let Err(error) = self.deps.setting.finish_disable().await {
                // Still stopping, still holding the lock: the next poll runs the stop again.
                log!(self.flavor.target, warn, %error, "cannot finish the local runner disable");
                core.retry_at = None;
                return;
            }
            core.setting.enabled = false;
            core.setting.stopping = false;
        }
        core.retry_at = None;
        self.set_state(LocalRunnerState::Off, None);
        self.publish(core).await;
        core.held = None;
    }

    /// Adds the child just started to the record. A record that cannot be read or written only
    /// costs the early release of this child's lease (today's rule applies to it).
    fn record_started(&self, root: &std::path::Path, owner: &str, pgid: Option<u32>) {
        let mut record = read_record(root).unwrap_or_else(|error| {
            log!(self.flavor.target, warn, %error, "the record of controllers is unreadable; starting a new one");
            Vec::new()
        });
        record.push(RecordedController {
            owner: owner.to_owned(),
            pgid,
            gone: false,
        });
        if let Err(error) = write_record(root, &record) {
            log!(self.flavor.target, warn, %error, "cannot record the controller");
        }
    }

    /// The release step (ADR-0117 §5, amendment 2026-12-10). A recorded controller other than the
    /// live child that holds the lease is proven gone once its whole process group has ended (two
    /// reads of the process table apart), and then its lease is released, again on every call
    /// while it still holds it. Every other entry is kept until the live child itself holds the
    /// lease: a poll that a dead controller sent before it died, admitted and not yet at its
    /// renewal, may still take a free lease or renew its own.
    /// Only the lock holder calls this.
    async fn release_gone(&self, core: &mut Core) {
        let Some(root) = core.record_dir.clone() else {
            return;
        };
        let mut record = match read_record(&root) {
            Ok(record) => record,
            Err(error) => {
                log!(self.flavor.target, warn, %error, "cannot read the record of controllers; no lease is released");
                core.pending = false;
                return;
            }
        };
        let live = core.live.as_ref().and_then(|l| l.owner.clone());
        let is_live = |e: &RecordedController| live.as_deref() == Some(e.owner.as_str());
        if record.iter().all(is_live) {
            core.pending = false;
            return;
        }
        let holder = match self.deps.probe.lease_holder().await {
            Ok(holder) => holder,
            Err(error) => {
                log!(self.flavor.target, warn, %error, "cannot read the runner's lease; trying again later");
                core.pending = true;
                return;
            }
        };
        let before = record.clone();
        // Once the live child holds the lease, no earlier incarnation can take it from a live
        // lease: their entries are done with.
        if live.is_some() && holder == live {
            record.retain(is_live);
        }
        if let Some(entry) = record
            .iter_mut()
            .find(|e| !is_live(e) && holder.as_deref() == Some(e.owner.as_str()))
        {
            if !entry.gone
                && let Some(pgid) = entry.pgid
                && self.group_gone(pgid).await
            {
                entry.gone = true;
            }
            if entry.gone {
                match self.deps.probe.release_lease(&entry.owner).await {
                    Ok(true) => log!(
                        self.flavor.target,
                        info,
                        owner = %entry.owner,
                        "the previous controller's process group has ended; its lease is released"
                    ),
                    Ok(false) => {}
                    Err(error) => {
                        log!(self.flavor.target, warn, %error, "cannot release the previous controller's lease");
                    }
                }
            } else if core.waiting_on.as_deref() != Some(entry.owner.as_str()) {
                core.waiting_on = Some(entry.owner.clone());
                log!(
                    self.flavor.target,
                    info,
                    owner = %entry.owner,
                    pgid = ?entry.pgid,
                    "the previous controller may still be running; its lease is kept until its process group ends"
                );
            }
        }
        // A crash loop must not grow the record without bound: the oldest entries that do not hold
        // the lease go first (a poll of theirs that is still waiting is long overdue).
        let mut over = record
            .iter()
            .filter(|e| !is_live(e))
            .count()
            .saturating_sub(RECORD_LIMIT);
        record.retain(|e| {
            let drop = over > 0 && !is_live(e) && holder.as_deref() != Some(e.owner.as_str());
            if drop {
                over -= 1;
            }
            !drop
        });
        core.pending = record.iter().any(|e| !is_live(e));
        if record != before
            && let Err(error) = write_record(&root, &record)
        {
            log!(self.flavor.target, warn, %error, "cannot update the record of controllers");
        }
    }

    /// Whether no live process is in the group `pgid`, in two reads of the process table apart.
    /// A table that cannot be read proves nothing.
    async fn group_gone(&self, pgid: u32) -> bool {
        for read in 0..2 {
            if read > 0 {
                tokio::time::sleep(GONE_CHECK_GAP).await;
            }
            match self.table.groups().await {
                Some(groups) if !groups.contains(&pgid) => {}
                _ => return false,
            }
        }
        true
    }

    async fn shutdown(&self, core: &mut Core) {
        self.cancel_job(core).await;
        if core.live.is_some() || core.held.is_some() {
            self.stop_live(core, StopKind::Shutdown).await;
        }
    }
}

async fn wait_child(live: &mut Option<Live>) -> String {
    match live {
        Some(live) => live.child.wait().await,
        None => std::future::pending().await,
    }
}

async fn wait_gateway(gateway: &mut Option<Gateway>) -> String {
    match gateway {
        Some(gateway) => gateway.child.wait().await,
        None => std::future::pending().await,
    }
}

async fn wait_job(job: &mut Option<Job>) {
    match job {
        Some(job) => {
            let _ = (&mut job.handle).await;
        }
        None => std::future::pending().await,
    }
}

async fn next_liveness(
    requests: &mut Option<mpsc::Receiver<LivenessRequest>>,
) -> Option<LivenessRequest> {
    match requests {
        Some(requests) => match requests.recv().await {
            Some(request) => Some(request),
            // The job dropped its handle: nothing to answer, and nothing to wait for here.
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

async fn sleep_until_opt(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn spawn_pump(
    mut lines: mpsc::UnboundedReceiver<String>,
    token: String,
    last: Arc<Mutex<Option<String>>>,
    target: LogTarget,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(line) = lines.recv().await {
            let line = redact(&line, &token);
            log!(target, info, "{line}");
            if !line.trim().is_empty()
                && let Ok(mut last) = last.lock()
            {
                *last = Some(line);
            }
        }
    })
}

// ---- The real child (G1) ---------------------------------------------------------------------

/// The real [`Spawner`]: a tokio process in its own process group, environment cleared.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessSpawner;

#[async_trait]
impl Spawner for ProcessSpawner {
    async fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Spawned> {
        let mut command = tokio::process::Command::new(&spec.program);
        command
            .args(&spec.args)
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(if spec.hold_stdin {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn()?;
        let (tx, rx) = mpsc::unbounded_channel();
        if let Some(out) = child.stdout.take() {
            forward(out, tx.clone());
        }
        if let Some(err) = child.stderr.take() {
            forward(err, tx);
        }
        Ok(Spawned {
            child: Box::new(ProcessChild {
                pid: child.id(),
                stdin: child.stdin.take(),
                child,
            }),
            lines: rx,
        })
    }
}

fn forward<R>(reader: R, tx: mpsc::UnboundedSender<String>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
}

struct ProcessChild {
    pid: Option<u32>,
    /// Held open until the child is told to stop ([`SpawnSpec::hold_stdin`]).
    stdin: Option<tokio::process::ChildStdin>,
    child: tokio::process::Child,
}

impl ProcessChild {
    /// Sends `signal` to the process group of the child (the workspace forbids `unsafe`, so the
    /// system's `kill` does it, as the host runner does).
    fn signal_group(&self, signal: &str) {
        if let Some(pid) = self.pid {
            let _ = std::process::Command::new("kill")
                .args(["-s", signal, "--", &format!("-{pid}")])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[async_trait]
impl Child for ProcessChild {
    async fn wait(&mut self) -> String {
        match self.child.wait().await {
            Ok(status) => status.to_string(),
            Err(error) => format!("wait failed: {error}"),
        }
    }
    fn terminate(&mut self) {
        self.stdin = None;
        self.signal_group("TERM");
    }
    fn kill(&mut self) {
        self.signal_group("KILL");
        let _ = self.child.start_kill();
    }
    fn pid(&self) -> Option<u32> {
        self.pid
    }
}

impl Drop for ProcessChild {
    fn drop(&mut self) {
        // A supervisor that is aborted must not leave the controller's group behind.
        if matches!(self.child.try_wait(), Ok(None)) {
            self.signal_group("KILL");
        }
    }
}

// ---- The advisory lock ------------------------------------------------------------------------

/// The key of the advisory lock `local_runner`: the first eight bytes of the SHA-256 of
/// `"wrapt-local-runner"`, big endian, as an `i64`.
#[must_use]
pub fn lock_key() -> i64 {
    let digest = Sha256::digest(b"wrapt-local-runner");
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes)
}

/// The real [`LockSource`]: a session-level Postgres advisory lock on a connection of its own,
/// kept while the guard lives; dropping the guard closes the connection, which releases it.
pub struct PgLock {
    pool: sqlx::PgPool,
    key: i64,
}

impl PgLock {
    /// A lock over `pool` with [`lock_key`].
    #[must_use]
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self::with_key(pool, lock_key())
    }

    /// A lock with another key (tests).
    #[must_use]
    pub fn with_key(pool: sqlx::PgPool, key: i64) -> Self {
        Self { pool, key }
    }
}

struct PgHeld {
    conn: sqlx::PgConnection,
}

#[async_trait]
impl HeldLock for PgHeld {
    async fn alive(&mut self) -> bool {
        sqlx::query("SELECT 1")
            .execute(&mut self.conn)
            .await
            .is_ok()
    }
}

#[async_trait]
impl LockSource for PgLock {
    async fn try_acquire(&self) -> Result<Option<Box<dyn HeldLock>>, String> {
        let mut conn = self.pool.acquire().await.map_err(|e| e.to_string())?;
        let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(self.key)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
        if !got {
            return Ok(None);
        }
        // Detached: the connection leaves the pool and closes with the guard, so the lock
        // cannot outlive its holder and no pooled connection keeps it by accident.
        Ok(Some(Box::new(PgHeld {
            conn: conn.detach(),
        })))
    }
}

// ---- The listener (G2) ------------------------------------------------------------------------

/// Where the child reaches the sandbox router.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenerPlan {
    /// The configured `[server] sandbox_listen`, which is loopback.
    Reuse(SocketAddr),
    /// A separate managed listener on `127.0.0.1:0`.
    Separate,
}

/// Decides the listener: a configured address is reused only when it is a loopback address with
/// a port; unset, wildcard and LAN addresses get a separate loopback listener.
#[must_use]
pub fn plan_listener(configured: Option<SocketAddr>) -> ListenerPlan {
    match configured {
        Some(addr) if addr.ip().is_loopback() && addr.port() != 0 => ListenerPlan::Reuse(addr),
        _ => ListenerPlan::Separate,
    }
}

/// Binds the managed listener: loopback only, a port the system picks.
///
/// # Errors
/// The bind error.
pub async fn bind_managed() -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await
}

/// What the server's listener service does for the managed listener.
pub struct BindRequest {
    /// Answered with the bound address.
    pub reply: oneshot::Sender<Result<SocketAddr, String>>,
}

/// The managed listener's handle: answers [`CoreUrl`] from the plan, and asks the listener
/// service (which owns the router) to bind when the plan is `Separate`.
pub struct ManagedListener {
    plan: ListenerPlan,
    bound: tokio::sync::OnceCell<SocketAddr>,
    service: OnceLock<mpsc::Sender<BindRequest>>,
}

impl ManagedListener {
    /// A handle for the configured `sandbox_listen`.
    #[must_use]
    pub fn new(configured: Option<SocketAddr>) -> Self {
        Self {
            plan: plan_listener(configured),
            bound: tokio::sync::OnceCell::new(),
            service: OnceLock::new(),
        }
    }

    /// The plan.
    #[must_use]
    pub fn plan(&self) -> ListenerPlan {
        self.plan
    }

    /// Connects the service that binds and serves (the server calls this once).
    pub fn bind_service(&self, service: mpsc::Sender<BindRequest>) {
        let _ = self.service.set(service);
    }

    /// The address the child uses.
    ///
    /// # Errors
    /// No service is connected, or the bind failed.
    pub async fn address(&self) -> Result<SocketAddr, String> {
        match self.plan {
            ListenerPlan::Reuse(addr) => Ok(addr),
            ListenerPlan::Separate => self
                .bound
                .get_or_try_init(|| async {
                    let service = self
                        .service
                        .get()
                        .ok_or_else(|| "this process serves no sandbox listener".to_owned())?;
                    let (reply, answer) = oneshot::channel();
                    service
                        .send(BindRequest { reply })
                        .await
                        .map_err(|_| "the listener service stopped".to_owned())?;
                    answer
                        .await
                        .map_err(|_| "the listener service stopped".to_owned())?
                })
                .await
                .copied(),
        }
    }
}

#[async_trait]
impl CoreUrl for ManagedListener {
    async fn url(&self) -> Result<String, String> {
        self.address().await.map(|a| format!("http://{a}"))
    }
}

// ---- The seam the Threads module holds (G5) ----------------------------------------------------

/// What [`AppLocalRunner::facts`] reads from the server's own configuration.
#[derive(Debug, Clone, Default)]
pub struct FactsInput {
    /// Whether the configured public origin is loopback.
    pub public_origin_loopback: bool,
    /// `[runners.managed] root`.
    pub root: String,
    /// `[runners.managed] toolchain_dir`.
    pub toolchain_dir: Option<String>,
    /// `[runners.managed] extra_path`: tool lookups search it before `PATH` and the child's
    /// `PATH` starts with it. Empty by default.
    pub extra_path: String,
    /// The configuration directory the server loaded (`WRAPT_CONFIG_DIR`, `.env` included).
    pub config_dir: PathBuf,
    /// The environment name the server loaded (`WRAPT_ENV`).
    pub env_name: String,
    /// `[files.local] dir` when the local files store is configured.
    pub files_dir: Option<PathBuf>,
    /// `WRAPT_DATA_DIR` as the server loaded it.
    pub data_dir: Option<PathBuf>,
    /// The pass-through variables as the server loaded them (process environment and `.env`).
    pub vars: BTreeMap<String, String>,
}

// ---- The doctor (OV2 item 4) --------------------------------------------------------------------

/// The longest doctor output read.
pub const DOCTOR_MAX_OUTPUT: usize = 256 * 1024;
/// How long the doctor may run.
pub const DOCTOR_TIMEOUT: Duration = Duration::from_secs(15);

/// Runs `wrapt-sandbox host doctor` and returns what it printed on stdout, whatever the exit
/// status (exit 1 means something would be refused, and the report says what).
#[async_trait]
pub trait DoctorRunner: Send + Sync {
    /// Runs `program` with `args` and exactly `env`. `None` when it could not start, ran too
    /// long, or printed too much.
    async fn run(
        &self,
        program: &std::path::Path,
        args: &[String],
        env: &[(String, String)],
    ) -> Option<String>;
}

/// The real [`DoctorRunner`]: `tokio::process::Command`, never a shell, an environment cleared
/// to the given variables, no stdin, `kill_on_drop`, a timeout and an output limit.
#[derive(Debug, Clone)]
pub struct ProcessDoctor {
    timeout: Duration,
}

impl ProcessDoctor {
    /// With the production timeout.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            timeout: DOCTOR_TIMEOUT,
        }
    }
}

impl Default for ProcessDoctor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DoctorRunner for ProcessDoctor {
    async fn run(
        &self,
        program: &std::path::Path,
        args: &[String],
        env: &[(String, String)],
    ) -> Option<String> {
        use tokio::io::AsyncReadExt;
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().ok()?;
        let stdout = child.stdout.take()?;
        let work = async move {
            let mut buf = Vec::new();
            let mut limited = stdout.take(DOCTOR_MAX_OUTPUT as u64 + 1);
            limited.read_to_end(&mut buf).await.ok()?;
            if buf.len() > DOCTOR_MAX_OUTPUT {
                return None;
            }
            child.wait().await.ok()?;
            String::from_utf8(buf).ok()
        };
        // On a timeout the future, and with it the child, is dropped: `kill_on_drop` ends it.
        tokio::time::timeout(self.timeout, work)
            .await
            .ok()
            .flatten()
    }
}

#[derive(serde::Deserialize)]
struct DoctorReport {
    ok: bool,
    checks: Vec<DoctorCheck>,
    prohibitions: Vec<DoctorProhibition>,
}

#[derive(serde::Deserialize)]
struct DoctorCheck {
    id: String,
    status: String,
    #[serde(default)]
    detail: String,
}

#[derive(serde::Deserialize)]
struct DoctorProhibition {
    status: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    codes: Vec<String>,
}

fn doctor_unavailable(message: &str) -> Vec<LocalRunnerRefusal> {
    vec![LocalRunnerRefusal {
        code: "doctor_unavailable".to_owned(),
        message: message.to_owned(),
    }]
}

/// Maps the doctor's JSON to refusals: one per code of every `would_refuse` prohibition and one
/// `doctor_check_<id>` per failed check. Unparseable output, or a report that is not ok without
/// naming a reason, is one `doctor_unavailable` (fail closed).
fn doctor_refusals(stdout: &str) -> Vec<LocalRunnerRefusal> {
    let Ok(report) = serde_json::from_str::<DoctorReport>(stdout.trim()) else {
        return doctor_unavailable("The host doctor gave an answer this server cannot read.");
    };
    let mut refusals = Vec::new();
    for p in report
        .prohibitions
        .iter()
        .filter(|p| p.status == "would_refuse")
    {
        let message = p
            .reason
            .clone()
            .unwrap_or_else(|| "The host runner would refuse on this machine.".to_owned());
        if p.codes.is_empty() {
            refusals.push(LocalRunnerRefusal {
                code: "doctor_unavailable".to_owned(),
                message,
            });
        } else {
            refusals.extend(p.codes.iter().map(|code| LocalRunnerRefusal {
                code: code.clone(),
                message: message.clone(),
            }));
        }
    }
    refusals.extend(
        report
            .checks
            .iter()
            .filter(|c| c.status == "fail")
            .map(|c| LocalRunnerRefusal {
                code: format!("doctor_check_{}", c.id),
                message: c.detail.clone(),
            }),
    );
    if refusals.is_empty() && !report.ok {
        return doctor_unavailable("The host doctor reported a problem without a reason.");
    }
    refusals
}

/// The server's [`LocalRunnerHost`]: facts from the host facts, start, stop and state over the
/// supervisor (bound by `serve`; before that, and in a worker, they refuse).
pub struct AppLocalRunner {
    host_facts: Arc<crate::host_facts::HostFacts>,
    input: FactsInput,
    supervisor: OnceLock<Arc<Supervisor>>,
    doctor: Option<Arc<dyn DoctorRunner>>,
    locator: Locator,
}

/// Where the server looks for its sibling binaries and the toolchain; tests inject their own.
#[derive(Debug, Clone)]
pub struct Locator {
    /// The directory of the server binary.
    pub exe_dir: Option<PathBuf>,
    /// The `:`-separated `PATH` that `wrapt-sandbox` is looked up in when it is not beside
    /// the server binary.
    pub path_env: String,
}

impl Locator {
    /// The running server's binary directory and `PATH`.
    #[must_use]
    pub fn system() -> Self {
        Self {
            exe_dir: std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf)),
            path_env: std::env::var("PATH").unwrap_or_default(),
        }
    }

    /// `wrapt-sandbox` beside the server binary, else on the path.
    pub(crate) fn sandbox(&self) -> Option<PathBuf> {
        self.sibling("wrapt-sandbox")
    }

    /// `wrapt-gateway` beside the server binary, else on the path (LC1).
    #[must_use]
    pub fn gateway(&self) -> Option<PathBuf> {
        self.sibling("wrapt-gateway")
    }

    fn sibling(&self, name: &str) -> Option<PathBuf> {
        self.exe_dir
            .as_ref()
            .map(|d| d.join(name))
            .filter(|p| p.is_file())
            .or_else(|| wrapt_host_toolchain::toolchain::find_in_path(name, &self.path_env))
    }

    /// The directories the toolchain is looked up in, in order.
    fn toolchain_candidates(
        &self,
        configured: Option<&str>,
        run_root: &std::path::Path,
    ) -> Vec<PathBuf> {
        configured
            .map(absolute)
            .into_iter()
            .chain(self.exe_dir.as_ref().map(|d| d.join("toolchain")))
            .chain(std::iter::once(run_root.join("toolchain")))
            .collect()
    }
}

impl AppLocalRunner {
    /// The seam over the host facts and the configuration.
    #[must_use]
    pub fn new(host_facts: Arc<crate::host_facts::HostFacts>, input: FactsInput) -> Self {
        Self {
            host_facts,
            input,
            supervisor: OnceLock::new(),
            doctor: None,
            locator: Locator::system(),
        }
    }

    /// Replaces where the sibling binaries and the toolchain are looked up.
    #[must_use]
    pub fn with_locator(mut self, locator: Locator) -> Self {
        self.locator = locator;
        self
    }

    /// Wires the real doctor: it runs with the child's own configuration (no token).
    #[must_use]
    pub fn with_doctor(mut self, runner: Arc<dyn DoctorRunner>) -> Self {
        self.doctor = Some(runner);
        self
    }

    /// What the supervisor starts the controller with: resolved again at every spawn.
    #[must_use]
    pub fn launch(&self) -> Arc<dyn Launch> {
        Arc::new(LiveLaunch {
            host_facts: self.host_facts.clone(),
            input: self.input.clone(),
            locator: self.locator.clone(),
        })
    }

    /// Binds the supervisor `serve` runs. Returns whether it was bound.
    pub fn bind(&self, supervisor: Arc<Supervisor>) -> bool {
        self.supervisor.set(supervisor).is_ok()
    }

    fn supervisor(&self) -> Result<&Arc<Supervisor>, LocalRunnerError> {
        self.supervisor
            .get()
            .ok_or_else(LocalRunnerError::unavailable)
    }

    /// What the child runs with, resolved now: the same for the supervisor and the doctor.
    #[must_use]
    pub fn env_spec(&self) -> EnvSpec {
        live_env_spec(&self.input, &self.locator)
    }

    /// Whether `tool` is an executable file in `[runners.managed] extra_path`, which is searched
    /// before `PATH`.
    fn in_extra_path(&self, tool: &str) -> bool {
        !self.input.extra_path.is_empty()
            && wrapt_host_toolchain::toolchain::find_in_path(tool, &self.input.extra_path).is_some()
    }

    /// Whether `wrapt-sandbox` is found and `wrapt-threadd` sits beside it.
    fn sibling_tools(&self) -> (bool, bool) {
        let Some(sandbox) = self.locator.sandbox() else {
            return (false, false);
        };
        let threadd = sandbox
            .parent()
            .is_some_and(|d| d.join("wrapt-threadd").is_file());
        (true, threadd)
    }

    /// The toolchain bundle through the real resolver of the host runner.
    fn toolchain_facts(&self) -> ToolchainFacts {
        let candidates = self
            .locator
            .toolchain_candidates(self.input.toolchain_dir.as_deref(), &self.run_root());
        let Some(dir) = candidates.iter().find(|d| d.is_dir()) else {
            let searched: Vec<String> =
                candidates.iter().map(|d| d.display().to_string()).collect();
            return ToolchainFacts::Missing {
                detail: format!("no toolchain directory in {}", searched.join(", ")),
            };
        };
        match wrapt_host_toolchain::toolchain::resolve(dir) {
            Ok(tc) => {
                // The layout is not enough: the agent driver needs its installed dependencies.
                let missing = missing_runtime_dependencies(&tc.root);
                if missing.is_empty() {
                    ToolchainFacts::Verified {
                        dir: tc.root.display().to_string(),
                    }
                } else {
                    ToolchainFacts::Missing {
                        detail: format!(
                            "the toolchain bundle at {} lacks its installed dependencies ({}); \
                             run `cargo xtask host-toolchain --with-deps`",
                            tc.root.display(),
                            missing.join(", ")
                        ),
                    }
                }
            }
            Err(problems) => ToolchainFacts::Missing {
                detail: problems
                    .iter()
                    .map(wrapt_host_toolchain::toolchain::ToolchainProblem::message)
                    .collect::<Vec<_>>()
                    .join("; "),
            },
        }
    }

    /// The absolute run root: `[runners.managed] root` against the working directory.
    #[must_use]
    pub fn run_root(&self) -> PathBuf {
        absolute(&self.input.root)
    }
}

/// The runtime dependencies a verified bundle must have installed (`cargo xtask host-toolchain
/// --with-deps`): the Codex SDK of the agent driver and the pinned Claude Agent SDK beside it.
/// Returns what is missing, as bundle-relative paths.
fn missing_runtime_dependencies(root: &std::path::Path) -> Vec<&'static str> {
    [
        "agent-driver/node_modules/@openai/codex-sdk",
        "agent-sdk/node_modules/@anthropic-ai/claude-agent-sdk",
    ]
    .into_iter()
    .filter(|rel| !root.join(rel).is_dir())
    .collect()
}

/// The child's [`EnvSpec`] from the server's configuration (the directory, variables and
/// directories it loaded) and what is on disk now: the sandbox binary and the toolchain bundle
/// are looked up at every call, never remembered.
#[must_use]
pub fn live_env_spec(input: &FactsInput, locator: &Locator) -> EnvSpec {
    let run_root = absolute(&input.root);
    let config_dir = absolute(&input.config_dir.display().to_string());
    let mut parent_env: BTreeMap<String, String> = PASS_THROUGH
        .iter()
        .filter_map(|name| {
            input
                .vars
                .get(*name)
                .cloned()
                .or_else(|| std::env::var(name).ok())
                .map(|v| ((*name).to_owned(), v))
        })
        .collect();
    // The child must read the configuration directory the server loaded, and protect the data
    // directory the server uses, even when only a `.env` named them.
    parent_env.insert(
        "WRAPT_CONFIG_DIR".to_owned(),
        config_dir.display().to_string(),
    );
    let data_dir = effective_data_dir(input);
    if let Some(dir) = &data_dir {
        parent_env.insert("WRAPT_DATA_DIR".to_owned(), dir.display().to_string());
    }
    let protected_dirs = data_dir
        .into_iter()
        .chain(
            input
                .files_dir
                .as_ref()
                .map(|d| absolute(&d.display().to_string())),
        )
        .collect();
    EnvSpec {
        sandbox_program: locator
            .sandbox()
            .unwrap_or_else(|| PathBuf::from("wrapt-sandbox")),
        server_config: server_config_file(&config_dir, &input.env_name),
        toolchain_dir: locator
            .toolchain_candidates(input.toolchain_dir.as_deref(), &run_root)
            .into_iter()
            .find(|d| d.is_dir()),
        wp_bin: (!input.extra_path.is_empty())
            .then(|| locator.exe_dir.as_ref().map(|d| d.join("wrapt")))
            .flatten()
            .filter(|p| p.is_file()),
        extra_path: input.extra_path.clone(),
        rebind_from: hostname_identity(),
        run_root,
        parent_env,
        protected_dirs,
    }
}

/// The data directory the server uses: the loaded `WRAPT_DATA_DIR`, else the process's.
fn effective_data_dir(input: &FactsInput) -> Option<PathBuf> {
    input
        .data_dir
        .as_ref()
        .map(|d| d.display().to_string())
        .or_else(|| input.vars.get("WRAPT_DATA_DIR").cloned())
        .or_else(|| std::env::var("WRAPT_DATA_DIR").ok())
        .filter(|d| !d.is_empty())
        .map(|d| absolute(&d))
}

/// The [`Launch`] of the real server: the rules that hold at enable are asked again before every
/// spawn, and the command is built from what is on disk at that moment.
struct LiveLaunch {
    host_facts: Arc<crate::host_facts::HostFacts>,
    input: FactsInput,
    locator: Locator,
}

#[async_trait]
impl Launch for LiveLaunch {
    async fn prepare(&self, core_url: &str) -> Result<LaunchPlan, LaunchRefusal> {
        let fatal = |code: &'static str, message: &str| LaunchRefusal {
            code,
            message: message.to_owned(),
            fatal: true,
        };
        if !self.input.public_origin_loopback {
            return Err(fatal(
                "not_local_instance",
                "The configured public origin is not a loopback address.",
            ));
        }
        if self.host_facts.is_root().await {
            return Err(fatal("server_is_root", "The server runs as root."));
        }
        if self.host_facts.in_container() != Some(false) {
            return Err(fatal(
                "server_in_container",
                "The server runs in a container, or that cannot be told.",
            ));
        }
        let spec = live_env_spec(&self.input, &self.locator);
        if spec.toolchain_dir.is_none() {
            let searched: Vec<String> = self
                .locator
                .toolchain_candidates(self.input.toolchain_dir.as_deref(), &spec.run_root)
                .iter()
                .map(|d| d.display().to_string())
                .collect();
            return Err(LaunchRefusal {
                code: "toolchain_missing",
                message: format!(
                    "no toolchain directory in {}; run `cargo xtask host-toolchain`",
                    searched.join(", ")
                ),
                fatal: false,
            });
        }
        Ok(spec.plan(core_url))
    }
}

fn absolute(path: &str) -> PathBuf {
    let p = std::path::Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| p.to_path_buf(), |cwd| cwd.join(p))
    }
}

#[async_trait]
impl LocalRunnerHost for AppLocalRunner {
    async fn facts(&self) -> LocalRunnerFacts {
        let tools = self.host_facts.tools().await.tools;
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for (name, state) in [
            ("git", &tools.git),
            ("tmux", &tools.tmux),
            ("node", &tools.node),
        ] {
            if state.found || self.in_extra_path(name) {
                found.push(name.to_owned());
            } else {
                missing.push(name.to_owned());
            }
        }
        let mut agent = false;
        for (name, state) in [
            ("claude", &tools.claude),
            ("codex", &tools.codex),
            ("opencode", &tools.opencode),
        ] {
            if state.found || self.in_extra_path(name) {
                found.push(name.to_owned());
                agent = true;
            }
        }
        if !agent {
            missing.push("claude, codex or opencode".to_owned());
        }
        let (sandbox, threadd) = self.sibling_tools();
        for (name, present) in [("wrapt-sandbox", sandbox), ("wrapt-threadd", threadd)] {
            if present {
                found.push(name.to_owned());
            } else {
                missing.push(name.to_owned());
            }
        }
        LocalRunnerFacts {
            available: self.supervisor.get().is_some(),
            is_root: self.host_facts.is_root().await,
            in_container: self.host_facts.in_container(),
            tools_found: found,
            tools_missing: missing,
            toolchain: self.toolchain_facts(),
            public_origin_loopback: self.input.public_origin_loopback,
            run_root: Some(self.run_root().display().to_string()),
            protected_dirs: std::iter::once(absolute(&self.input.config_dir.display().to_string()))
                .chain(effective_data_dir(&self.input))
                .chain(
                    self.input
                        .files_dir
                        .as_ref()
                        .map(|d| absolute(&d.display().to_string())),
                )
                .map(|p| p.display().to_string())
                .collect(),
        }
    }

    async fn doctor(&self) -> Result<Vec<LocalRunnerRefusal>, LocalRunnerError> {
        let Some(runner) = &self.doctor else {
            return Ok(doctor_unavailable(
                "The host doctor is not wired into this server.",
            ));
        };
        // The configuration of this very moment, like the child's own.
        let spec = self.env_spec();
        let args = vec![
            "host".to_owned(),
            "doctor".to_owned(),
            "--json".to_owned(),
            "--config".to_owned(),
            spec.server_config.display().to_string(),
        ];
        let Some(stdout) = runner
            .run(&spec.sandbox_program, &args, &doctor_env(&spec))
            .await
        else {
            return Ok(doctor_unavailable("The host doctor could not be run."));
        };
        Ok(doctor_refusals(&stdout))
    }

    async fn start(&self) -> Result<(), LocalRunnerError> {
        self.supervisor()?.start().await
    }

    async fn stop(&self) -> Result<(), LocalRunnerError> {
        self.supervisor()?.stop().await
    }

    fn state(&self) -> LocalRunnerStatus {
        self.supervisor
            .get()
            .map_or_else(LocalRunnerStatus::default, |s| s.state())
    }
}

// ---- The real console gateway (LC1) --------------------------------------------------------------

/// The tunnel server name the managed console's gateway presents (`tunnel.<tunnel_domain>`).
pub const CONSOLE_TUNNEL_DOMAIN: &str = "sb.wrapt.example";

/// The managed local runner's console gateway: `wrapt-gateway` beside the server binary (else on
/// `PATH`), its tunnel CA and configuration in `<run root>/console/` (0700). The CA is made once
/// and kept, because running threads hold certificates it signed; one that cannot be loaded is
/// no console, never replaced. The configuration holds no secret; the token is added by the
/// supervisor. Previews are off (an unroutable preview domain; threadd refuses `tcp` streams on
/// this runner anyway).
#[derive(Debug, Clone)]
pub struct ManagedConsole {
    /// Its directory: `<run root>/console`.
    pub dir: PathBuf,
    /// The browser listener (`[runners.managed] console_listen`).
    pub console_listen: SocketAddr,
    /// The tunnel listener (`[runners.managed] tunnel_listen`).
    pub tunnel_listen: SocketAddr,
    /// The server's app origin: the gateway accepts WebSockets from it only.
    pub app_origin: String,
    /// Where `wrapt-gateway` is looked up.
    pub locator: Locator,
    /// The server's environment, read for `HOME` and `LANG` only.
    pub parent_env: BTreeMap<String, String>,
    /// How long [`ConsoleLaunch::ready`] waits.
    pub ready_timeout: Duration,
}

impl ManagedConsole {
    /// The tunnel CA's directory.
    #[must_use]
    pub fn ca_dir(&self) -> PathBuf {
        self.dir.join("tunnel-ca")
    }

    pub(crate) fn private_dir(path: &std::path::Path) -> Result<(), String> {
        std::fs::create_dir_all(path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("cannot protect {}: {e}", path.display()))?;
        }
        Ok(())
    }

    /// Makes the CA the first time; afterwards checks that it loads.
    fn ensure_ca(&self) -> Result<(), String> {
        let dir = self.ca_dir();
        let unusable = |e: &dyn std::fmt::Display| {
            format!("the tunnel CA in {} cannot be used: {e}", dir.display())
        };
        if dir.join("ca.pem").exists() || dir.join("ca.key").exists() {
            return wrapt_tunnel_api::TunnelCa::load_dir(&dir)
                .map(|_| ())
                .map_err(|e| unusable(&e));
        }
        // Both files appear at once: a server that stops in between must not leave half an
        // authority, which every later start would refuse.
        let new = self.dir.join("tunnel-ca.new");
        let _ = std::fs::remove_dir_all(&new);
        Self::private_dir(&new)?;
        let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
        wrapt_tunnel_api::TunnelCa::generate(now)
            .and_then(|ca| ca.write_dir(&new))
            .map_err(|e| unusable(&e))?;
        std::fs::rename(&new, &dir).map_err(|e| unusable(&e))
    }

    /// The gateway's `default.toml`: every `[gateway]` key but the token.
    #[must_use]
    pub fn config_text(&self, core_url: &str) -> String {
        let q = |v: &str| serde_json::to_string(v).unwrap_or_else(|_| "\"\"".to_owned());
        format!(
            "# Written by the Wrapt server for the managed local runner's console (LC1); not edited\n\
             # by hand. The core token comes in WRAPT__GATEWAY__CORE_TOKEN.\n\
             [gateway]\n\
             public_listen = {}\n\
             tunnel_listen = {}\n\
             app_origin = {}\n\
             environment = \"selfhost\"\n\
             core_url = {}\n\
             tunnel_ca_dir = {}\n\
             tunnel_domain = {}\n\
             preview_domain = \"preview.invalid\"\n\
             preview_scheme = \"https\"\n\
             \n\
             [telemetry]\n\
             service_name = \"wrapt-gateway\"\n\
             environment = \"selfhost\"\n\
             log_format = \"json\"\n\
             log_filter = \"info\"\n",
            q(&self.console_listen.to_string()),
            q(&self.tunnel_listen.to_string()),
            q(&self.app_origin),
            q(core_url),
            q(&self.ca_dir().display().to_string()),
            q(CONSOLE_TUNNEL_DOMAIN),
        )
    }
}

#[async_trait]
impl ConsoleLaunch for ManagedConsole {
    async fn prepare(&self, core_url: &str) -> Result<ConsolePlan, String> {
        let program = self
            .locator
            .gateway()
            .ok_or_else(|| "wrapt-gateway is not installed beside the server".to_owned())?;
        Self::private_dir(&self.dir)?;
        self.ensure_ca()?;
        let config_dir = self.dir.join("config");
        Self::private_dir(&config_dir)?;
        let file = config_dir.join("default.toml");
        std::fs::write(&file, self.config_text(core_url))
            .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        let mut env = vec![
            (
                "WRAPT_CONFIG_DIR".to_owned(),
                config_dir.display().to_string(),
            ),
            ("WRAPT_ENV".to_owned(), "selfhost".to_owned()),
        ];
        for name in ["HOME", "LANG"] {
            if let Some(value) = self.parent_env.get(name) {
                env.push((name.to_owned(), value.clone()));
            }
        }
        Ok(ConsolePlan {
            gateway: LaunchPlan {
                program,
                args: vec!["serve".to_owned()],
                env,
                // Not a controller: never recorded, and it holds no lease.
                run_root: None,
            },
            controller_args: vec![
                "--tunnel-ca-dir".to_owned(),
                self.ca_dir().display().to_string(),
                "--tunnel-addr".to_owned(),
                self.tunnel_listen.to_string(),
                "--tunnel-server-name".to_owned(),
                format!("tunnel.{CONSOLE_TUNNEL_DOMAIN}"),
            ],
        })
    }

    async fn ready(&self) -> bool {
        let deadline = Instant::now() + self.ready_timeout;
        loop {
            if healthz(self.console_listen).await {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Whether `GET /healthz` on the gateway's loopback browser listener answers 200 (plain
/// HTTP/1.1 over loopback, bounded at two seconds).
pub(crate) async fn healthz(addr: SocketAddr) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let probe = async {
        let mut stream = tokio::net::TcpStream::connect(addr).await.ok()?;
        let request = format!("GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut head = [0_u8; 16];
        let n = stream.read(&mut head).await.ok()?;
        Some(head[..n].starts_with(b"HTTP/1.1 200"))
    };
    tokio::time::timeout(Duration::from_secs(2), probe)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

// ---- The server's real seams --------------------------------------------------------------------

/// The guarded setting, re-read from the database at each poll.
struct SettingsSource(wrapt_threads::ThreadsDeps);

#[async_trait]
impl SettingSource for SettingsSource {
    async fn read(&self) -> Result<ManagedSetting, String> {
        self.0.settings.load().await.map_err(|e| e.to_string())?;
        let s = self
            .0
            .settings
            .get(&wrapt_threads::runner::local::LOCAL_RUNNER);
        Ok(ManagedSetting {
            enabled: s.enabled,
            stopping: s.stopping,
            service_account_id: s.service_account_id,
            setting_up: false,
        })
    }
    async fn finish_disable(&self) -> Result<(), String> {
        wrapt_threads::runner::local::complete_disable(&self.0)
            .await
            .map_err(|e| e.to_string())
    }
    async fn ensure_console_account(&self) -> Result<Uuid, String> {
        wrapt_threads::runner::local::ensure_console_account(&self.0)
            .await
            .map_err(|e| e.to_string())
    }
}

/// The runtime status in the guarded key `threads.local_runner_status`.
struct SettingsStatus(wrapt_threads::ThreadsDeps);

#[async_trait]
impl StatusStore for SettingsStatus {
    async fn write(&self, status: &RuntimeStatus) -> Result<(), String> {
        let cx = wrapt_core::Ctx::system("local_runner", self.0.clock.clone());
        let patch = serde_json::json!({
            "state": status.state,
            "child_started_at": status.child_started_at.map(|t| t.to_string()),
            "last_error": status.last_error,
        });
        wrapt_threads::runner::local::write_status(&self.0, &cx, patch)
            .await
            .map_err(|e| e.to_string())
    }
    fn read(&self) -> LocalRunnerStatus {
        wrapt_threads::runner::local::status_view(&self.0)
    }
}

/// Tokens from `ServiceAccounts::issue_replacing`: each issue revokes the earlier ones.
pub(crate) struct IdentityTokens {
    pub(crate) identity: wrapt_identity::Identity,
    pub(crate) clock: Arc<dyn wrapt_core::time::Clock>,
    /// Who the audit says did it.
    pub(crate) actor: &'static str,
}

#[async_trait]
impl TokenIssuer for IdentityTokens {
    async fn issue(&self, account: Uuid) -> Result<String, String> {
        let cx = wrapt_core::Ctx::system(self.actor, self.clock.clone());
        self.identity
            .service_accounts()
            .issue_replacing(&cx, account)
            .await
            .map(|created| created.token)
            .map_err(|e| e.to_string())
    }
    async fn revoke(&self, account: Uuid) -> Result<(), String> {
        let cx = wrapt_core::Ctx::system(self.actor, self.clock.clone());
        match self
            .identity
            .service_accounts()
            .revoke_tokens(&cx, account)
            .await
        {
            // An account an administrator revoked has no tokens left to revoke.
            Ok(()) | Err(wrapt_identity::IdentityError::NotFound) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// The Threads module's view of the managed profile (public so tests run the supervisor over the
/// real module).
pub struct ThreadsProbe(pub wrapt_threads::ThreadsDeps);

#[async_trait]
impl Probe for ThreadsProbe {
    async fn active_sandboxes(&self) -> Result<u64, String> {
        wrapt_threads::runner::local::active_sandboxes(&self.0)
            .await
            .map(|n| u64::try_from(n).unwrap_or(0))
            .map_err(|e| e.to_string())
    }
    async fn stop_sandboxes(&self) -> Result<u64, String> {
        wrapt_threads::runner::local::stop_managed_sandboxes(&self.0)
            .await
            .map(u64::from)
            .map_err(|e| e.to_string())
    }
    async fn announced_since(&self, since: wrapt_core::Timestamp) -> bool {
        wrapt_threads::runner::local::announced_since(&self.0, since)
    }
    async fn lease_holder(&self) -> Result<Option<String>, String> {
        wrapt_threads::runner::local::lease_holder(&self.0)
            .await
            .map_err(|e| e.to_string())
    }
    async fn release_lease(&self, owner: &str) -> Result<bool, String> {
        wrapt_threads::runner::local::release_lease(&self.0, owner)
            .await
            .map_err(|e| e.to_string())
    }
}

/// The server's own configuration file, as `wrapt-sandbox control --server-config` takes it.
/// The server layers `default.toml` with `<env>.toml` of the environment it loaded; the control
/// plane reads one file, so it is the environment's file when that sets `[runners.host]`, else
/// `default.toml`.
#[must_use]
pub fn server_config_file(config_dir: &std::path::Path, env_name: &str) -> PathBuf {
    let dir = absolute(&config_dir.display().to_string());
    if !env_name.is_empty() {
        let layered = dir.join(format!("{env_name}.toml"));
        if std::fs::read_to_string(&layered).is_ok_and(|text| text.contains("[runners.host]")) {
            return layered;
        }
    }
    dir.join("default.toml")
}

/// The real supervisor for `serve`: the real child, the guarded setting, identity tokens, the
/// Threads probes, the Postgres advisory lock and the managed listener.
#[must_use]
pub fn build_supervisor(app: &crate::App, listener: Arc<ManagedListener>) -> Arc<Supervisor> {
    let platform = &app.platform;
    let seam = &platform.threads.local_runner;
    let env = seam.launch();
    let threads = crate::modules::threads::deps(platform);
    // LC1: the console gateway beside the controller when both listeners are configured.
    let mut flavor = Flavor::local();
    if let Some((console_listen, tunnel_listen)) = platform.threads.runners.managed.console() {
        flavor = flavor.with_console(Arc::new(ManagedConsole {
            dir: seam.run_root().join("console"),
            console_listen,
            tunnel_listen,
            app_origin: platform.http.app_origin.clone(),
            locator: Locator::system(),
            parent_env: std::env::vars()
                .filter(|(k, _)| k == "HOME" || k == "LANG")
                .collect(),
            ready_timeout: Duration::from_secs(10),
        }));
    }
    Supervisor::with_flavor(
        Deps {
            spawner: Arc::new(ProcessSpawner),
            setting: Arc::new(SettingsSource(threads.clone())),
            status: Arc::new(SettingsStatus(threads.clone())),
            tokens: Arc::new(IdentityTokens {
                identity: platform.identity.clone(),
                clock: platform.clock.clone(),
                actor: "local_runner",
            }),
            probe: Arc::new(ThreadsProbe(threads)),
            lock: Arc::new(PgLock::new(platform.db.pool().clone())),
            core: listener,
            env,
            clock: platform.clock.clone(),
        },
        Timings::default(),
        flavor,
    )
}

/// Serves the managed listener when the supervisor asks for it: binds `127.0.0.1:0`, builds the
/// sandbox application for that address and serves it until `token` is cancelled. It never ends
/// by itself, so it can run beside the process supervisor.
pub async fn listener_service(
    app: &crate::App,
    mut requests: mpsc::Receiver<BindRequest>,
    token: CancellationToken,
) {
    while let Some(request) = requests.recv().await {
        let bound = async {
            let listener = bind_managed().await.map_err(|e| e.to_string())?;
            let address = listener.local_addr().map_err(|e| e.to_string())?;
            let router = crate::http::sandbox_app_for(app, address).map_err(|e| e.to_string())?;
            tracing::info!(target: TARGET, %address, "serving the managed sandbox listener");
            let token = token.clone();
            tokio::spawn(async move {
                if let Err(error) = crate::http::serve(listener, router, token).await {
                    tracing::warn!(target: TARGET, %error, "the managed sandbox listener ended");
                }
            });
            Ok::<_, String>(address)
        }
        .await;
        let _ = request.reply.send(bound);
    }
    std::future::pending::<()>().await;
}
